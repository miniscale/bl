[CmdletBinding()]
param(
    [string]$ProjectRoot,
    [string]$TargetDir,
    [string]$LogPath,
    [ValidateRange(1, 240)]
    [int]$TimeoutMinutes = 20,
    [switch]$DryRun,
    [switch]$ValidateOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$TestName = 'hidden_webdav_controls_draw_input_save_test_and_upload'
$CargoArguments = "test --locked $TestName -- --ignored --nocapture --test-threads=1"

function Resolve-FullPath {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path,
        [Parameter(Mandatory = $true)]
        [string]$BasePath
    )

    if ([System.IO.Path]::IsPathRooted($Path)) {
        return [System.IO.Path]::GetFullPath($Path)
    }
    return [System.IO.Path]::GetFullPath((Join-Path -Path $BasePath -ChildPath $Path))
}

function Get-ExistingFile {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path,
        [Parameter(Mandatory = $true)]
        [string]$Description
    )

    try {
        $item = Get-Item -LiteralPath $Path -ErrorAction Stop
    } catch {
        throw "$Description not found: $Path"
    }
    if ($item.PSIsContainer) {
        throw "$Description is a directory, expected a file: $Path"
    }
    return $item.FullName
}

function Assert-InteractiveDesktopSession {
    if (-not [Environment]::UserInteractive) {
        throw 'No interactive Windows desktop session is available (Environment.UserInteractive is false); refusing to run the GUI test.'
    }

    try {
        $sessionId = (Get-Process -Id $PID -ErrorAction Stop).SessionId
    } catch {
        throw "Unable to determine the current Windows session: $($_.Exception.Message)"
    }
    if ($sessionId -eq 0) {
        throw 'The current process is in session 0, which is not a reliable interactive desktop for a GUI test; refusing to run.'
    }
    return [int]$sessionId
}

function Get-CommandPath {
    param(
        [Parameter(Mandatory = $true)]
        [string[]]$Names,
        [Parameter(Mandatory = $true)]
        [string]$Description
    )

    $command = Get-Command -Name $Names -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($null -eq $command) {
        throw "$Description was not found on PATH."
    }
    return $command.Source
}

function Protect-TestOutput {
    param(
        [AllowEmptyString()]
        [string]$Text
    )

    if ($null -eq $Text) {
        return ''
    }

    $safe = $Text
    foreach ($literal in @(
        'secret-not-in-errors',
        'fixture-secret',
        'unique-password-credential',
        'old-secret',
        'new-password'
    )) {
        $safe = $safe.Replace($literal, '<redacted>')
    }

    $safe = [regex]::Replace(
        $safe,
        '(?im)(authorization\s*:\s*basic\s+)[A-Za-z0-9+/=]+',
        '$1<redacted>'
    )
    $safe = [regex]::Replace(
        $safe,
        '(?im)((?:password|passwd|secret|token|credential|username|user|account)\s*[:=]\s*)("[^"]*"|''[^'']*''|[^\s,;}]+)',
        '$1<redacted>'
    )
    return $safe
}

function Set-ProcessArguments {
    param(
        [Parameter(Mandatory = $true)]
        [System.Diagnostics.ProcessStartInfo]$StartInfo,
        [Parameter(Mandatory = $true)]
        [string]$CommandLine
    )

    # Use the raw command-line property on every supported .NET runtime. The
    # modern ArgumentList serializer escapes the embedded quotes in a /c
    # command with backslashes. cmd.exe does not treat those backslashes as
    # quote escapes, so a quoted batch path can be parsed as the command name
    # (for example: '"D:\path\msvc-env.cmd"' is not recognized). Keeping the
    # canonical cmd.exe /s /c quoting here preserves the inner quotes on both
    # Windows PowerShell 5.1/.NET Framework and PowerShell 7/.NET.
    $StartInfo.Arguments = "/d /s /c `"$CommandLine`""
}

function Set-ProcessEnvironmentVariable {
    param(
        [Parameter(Mandatory = $true)]
        [System.Diagnostics.ProcessStartInfo]$StartInfo,
        [Parameter(Mandatory = $true)]
        [string]$Name,
        [Parameter(Mandatory = $true)]
        [string]$Value
    )

    # .NET Core exposes the mutable Environment dictionary. Windows PowerShell
    # 5.1/.NET Framework exposes the equivalent EnvironmentVariables collection.
    $environmentProperty = $StartInfo.PSObject.Properties['Environment']
    if ($null -ne $environmentProperty) {
        $StartInfo.Environment[$Name] = $Value
    } else {
        $StartInfo.EnvironmentVariables[$Name] = $Value
    }
}

function Stop-ProcessTreeSafely {
    param(
        [Parameter(Mandatory = $true)]
        [System.Diagnostics.Process]$Process
    )

    $cleanupProblems = New-Object System.Collections.Generic.List[string]
    $taskKill = Join-Path -Path $env:SystemRoot -ChildPath 'System32\taskkill.exe'
    if (Test-Path -LiteralPath $taskKill -PathType Leaf) {
        $killInfo = [System.Diagnostics.ProcessStartInfo]::new()
        $killInfo.FileName = $taskKill
        $killInfo.UseShellExecute = $false
        $killInfo.CreateNoWindow = $true
        $killInfo.Arguments = "/PID $($Process.Id) /T /F"
        try {
            $killer = [System.Diagnostics.Process]::Start($killInfo)
            if ($null -eq $killer) {
                [void]$cleanupProblems.Add('taskkill did not start')
            } else {
                try {
                    if (-not $killer.WaitForExit(10000)) {
                        [void]$cleanupProblems.Add('taskkill did not exit within 10 seconds')
                        try {
                            $killer.Kill()
                            if (-not $killer.WaitForExit(5000)) {
                                [void]$cleanupProblems.Add('taskkill was still running after termination was requested')
                            }
                        } catch {
                            [void]$cleanupProblems.Add("could not stop timed-out taskkill: $($_.Exception.Message)")
                        }
                    } elseif ($killer.ExitCode -ne 0) {
                        [void]$cleanupProblems.Add("taskkill exited with code $($killer.ExitCode)")
                    }
                } finally {
                    $killer.Dispose()
                }
            }
        } catch {
            [void]$cleanupProblems.Add("taskkill failed: $($_.Exception.Message)")
        }
    } else {
        [void]$cleanupProblems.Add("taskkill executable was not found: $taskKill")
    }

    # If tree termination was not confirmed, make a narrow attempt against the
    # exact cmd.exe handle. This cannot prove descendants exited, so retain the
    # cleanup failure even when the parent process subsequently stops.
    if (-not $Process.HasExited) {
        try {
            $Process.Kill()
        } catch {
            [void]$cleanupProblems.Add("could not stop cmd.exe PID $($Process.Id): $($_.Exception.Message)")
        }
    }

    try {
        if (-not $Process.WaitForExit(5000)) {
            [void]$cleanupProblems.Add("cmd.exe PID $($Process.Id) was still running after cleanup")
        }
    } catch {
        [void]$cleanupProblems.Add("could not verify cmd.exe exit: $($_.Exception.Message)")
    }

    return ($cleanupProblems -join '; ')
}

function Read-CompletedTask {
    param(
        [Parameter(Mandatory = $true)]
        [System.Threading.Tasks.Task[string]]$Task,
        [int]$WaitMilliseconds = 5000
    )

    if (-not $Task.Wait($WaitMilliseconds)) {
        return '<runner: output stream did not close before the cleanup deadline>'
    }
    return $Task.GetAwaiter().GetResult()
}

function Get-TestResult {
    param(
        [AllowEmptyString()]
        [string]$Stdout,
        [AllowEmptyString()]
        [string]$Stderr
    )

    $combined = "$Stdout`n$Stderr"
    $targetPattern = "(?m)^\s*test\s+\S*$([regex]::Escape($TestName))\s+\.\.\.\s+ok\s*$"
    $targetMatches = [regex]::Matches($combined, $targetPattern)
    $summaryMatches = [regex]::Matches(
        $combined,
        '(?m)^\s*test result:\s*ok\.\s*(\d+)\s+passed;\s*(\d+)\s+failed;'
    )

    $passed = 0
    $failed = 0
    foreach ($summary in $summaryMatches) {
        $passed += [int]$summary.Groups[1].Value
        $failed += [int]$summary.Groups[2].Value
    }

    [pscustomobject]@{
        TargetPassedLineCount = $targetMatches.Count
        SummaryCount = $summaryMatches.Count
        TotalPassed = $passed
        TotalFailed = $failed
        Passed = ($targetMatches.Count -eq 1 -and $summaryMatches.Count -ge 1 -and $passed -eq 1 -and $failed -eq 0)
    }
}

try {
    $scriptDirectory = Split-Path -Parent $MyInvocation.MyCommand.Path
    if ([string]::IsNullOrWhiteSpace($ProjectRoot)) {
        $ProjectRoot = (Get-Item -LiteralPath (Join-Path -Path $scriptDirectory -ChildPath '..') -ErrorAction Stop).FullName
    } else {
        $ProjectRoot = Resolve-FullPath -Path $ProjectRoot -BasePath (Get-Location).Path
    }
    $ProjectRoot = (Get-Item -LiteralPath $ProjectRoot -ErrorAction Stop).FullName

    $cargoToml = Get-ExistingFile -Path (Join-Path $ProjectRoot 'Cargo.toml') -Description 'Cargo.toml'
    $msvcEnv = Get-ExistingFile -Path (Join-Path $ProjectRoot 'msvc-env.cmd') -Description 'MSVC setup script'
    $renderTests = Get-ExistingFile -Path (Join-Path $ProjectRoot 'src\ui_render_tests.rs') -Description 'UI render test source'
    if (-not (Select-String -LiteralPath $renderTests -Pattern $TestName -SimpleMatch -Quiet)) {
        throw "The expected ignored test name was not found in $renderTests"
    }

    $comSpec = if ([string]::IsNullOrWhiteSpace($env:ComSpec)) {
        Join-Path -Path $env:SystemRoot -ChildPath 'System32\cmd.exe'
    } else {
        $env:ComSpec
    }
    $comSpec = Get-ExistingFile -Path $comSpec -Description 'cmd.exe'
    $cargoPath = Get-CommandPath -Names @('cargo.exe', 'cargo') -Description 'Cargo'

    $tempRoot = Join-Path -Path $ProjectRoot -ChildPath 'target\tmp'
    $targetDirPath = $null
    if (-not [string]::IsNullOrWhiteSpace($TargetDir)) {
        $targetDirPath = Resolve-FullPath -Path $TargetDir -BasePath $ProjectRoot
        if (Test-Path -LiteralPath $targetDirPath -PathType Leaf) {
            throw "TargetDir points to a file, expected a directory: $targetDirPath"
        }
    }

    if ([string]::IsNullOrWhiteSpace($LogPath)) {
        $stamp = [DateTime]::Now.ToString('yyyyMMdd-HHmmss', [Globalization.CultureInfo]::InvariantCulture)
        $LogPath = Join-Path -Path $tempRoot -ChildPath "webdav-gui-test-$stamp.log"
    } else {
        $LogPath = Resolve-FullPath -Path $LogPath -BasePath $ProjectRoot
        if (Test-Path -LiteralPath $LogPath -PathType Container) {
            throw "LogPath points to a directory, expected a file: $LogPath"
        }
    }

    $shellCommand = 'call "' + $msvcEnv + '" && cargo ' + $CargoArguments
    $displayTarget = if ($null -eq $targetDirPath) { '<inherited; runner does not set an independent target>' } else { $targetDirPath }

    if ($DryRun -or $ValidateOnly) {
        if ($ValidateOnly) {
            [void](Assert-InteractiveDesktopSession)
        }
        Write-Output 'Validation succeeded; Cargo was not started.'
        Write-Output "ProjectRoot: $ProjectRoot"
        Write-Output "MSVC setup: $msvcEnv"
        Write-Output "Working directory: $ProjectRoot"
        Write-Output "Target directory: $displayTarget"
        Write-Output "Temporary directory: $tempRoot"
        Write-Output "Log path: $LogPath"
        Write-Output "Command: $comSpec /d /s /c `"$shellCommand`""
        exit 0
    }

    [void](Assert-InteractiveDesktopSession)
    New-Item -ItemType Directory -Path $tempRoot -Force | Out-Null
    $logParent = Split-Path -Parent $LogPath
    if (-not [string]::IsNullOrWhiteSpace($logParent)) {
        New-Item -ItemType Directory -Path $logParent -Force | Out-Null
    }

    $startInfo = [System.Diagnostics.ProcessStartInfo]::new()
    $startInfo.FileName = $comSpec
    $startInfo.WorkingDirectory = $ProjectRoot
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    Set-ProcessEnvironmentVariable -StartInfo $startInfo -Name 'TEMP' -Value $tempRoot
    Set-ProcessEnvironmentVariable -StartInfo $startInfo -Name 'TMP' -Value $tempRoot
    Set-ProcessEnvironmentVariable -StartInfo $startInfo -Name 'CARGO_TERM_COLOR' -Value 'never'
    if ($null -ne $targetDirPath) {
        Set-ProcessEnvironmentVariable -StartInfo $startInfo -Name 'CARGO_TARGET_DIR' -Value $targetDirPath
    }
    Set-ProcessArguments -StartInfo $startInfo -CommandLine $shellCommand

    $process = [System.Diagnostics.Process]::new()
    $process.StartInfo = $startInfo
    $cleanupFailure = ''
    try {
        if (-not $process.Start()) {
            throw 'cmd.exe did not start.'
        }
        $stdoutTask = $process.StandardOutput.ReadToEndAsync()
        $stderrTask = $process.StandardError.ReadToEndAsync()
        $timedOut = -not $process.WaitForExit($TimeoutMinutes * 60 * 1000)
        if ($timedOut) {
            try {
                $cleanupFailure = Stop-ProcessTreeSafely -Process $process
            } catch {
                $cleanupFailure = "could not verify process-tree cleanup: $($_.Exception.Message)"
            }
        }
        $stdout = Read-CompletedTask -Task $stdoutTask
        $stderr = Read-CompletedTask -Task $stderrTask
        $nativeExitCode = if ($timedOut) { 124 } else { $process.ExitCode }
    } finally {
        $process.Dispose()
    }

    $safeStdout = Protect-TestOutput -Text $stdout
    $safeStderr = Protect-TestOutput -Text $stderr
    $logParts = New-Object System.Collections.Generic.List[string]
    if (-not [string]::IsNullOrEmpty($safeStdout)) {
        $trimmedStdout = $safeStdout.TrimEnd()
        [void]$logParts.Add("[stdout]`r`n$trimmedStdout")
    }
    if (-not [string]::IsNullOrEmpty($safeStderr)) {
        $trimmedStderr = $safeStderr.TrimEnd()
        [void]$logParts.Add("[stderr]`r`n$trimmedStderr")
    }
    if ($timedOut) {
        if ([string]::IsNullOrWhiteSpace($cleanupFailure)) {
            [void]$logParts.Add('[timeout-cleanup] verified: taskkill exited with code 0 and cmd.exe exited')
        } else {
            [void]$logParts.Add("[timeout-cleanup] failure: $cleanupFailure")
        }
    }
    [System.IO.File]::WriteAllText(
        $LogPath,
        ($logParts -join "`r`n"),
        [System.Text.UTF8Encoding]::new($false)
    )

    # Preserve Cargo's stdout/stderr as separate streams; stderr is normal build
    # and test output and is not treated as failure by itself.
    if (-not [string]::IsNullOrEmpty($stdout)) {
        [Console]::Out.Write($stdout)
    }
    if (-not [string]::IsNullOrEmpty($stderr)) {
        [Console]::Error.Write($stderr)
    }

    if ($timedOut) {
        $timeoutMessage = "WebDAV GUI test timed out after $TimeoutMinutes minute(s). Evidence log: $LogPath"
        if ([string]::IsNullOrWhiteSpace($cleanupFailure)) {
            [Console]::Error.WriteLine("$timeoutMessage Process-tree cleanup was verified: taskkill exited with code 0 and cmd.exe exited.")
        } else {
            [Console]::Error.WriteLine("$timeoutMessage Process-tree cleanup failure: $cleanupFailure")
        }
        exit 124
    }
    if ($nativeExitCode -ne 0) {
        # Write-Error under ErrorActionPreference=Stop jumps to catch and turns -1073740791 into 1.
        [Console]::Error.WriteLine("Cargo exited with native code $nativeExitCode. Evidence log: $LogPath")
        exit $nativeExitCode
    }

    $result = Get-TestResult -Stdout $stdout -Stderr $stderr
    if (-not $result.Passed) {
        [Console]::Error.WriteLine("Cargo exited 0, but the exact GUI test result was not verified as 1 passed / 0 failed (target lines=$($result.TargetPassedLineCount), summaries=$($result.SummaryCount), passed=$($result.TotalPassed), failed=$($result.TotalFailed)). Evidence log: $LogPath")
        exit 1
    }

    Write-Output "WebDAV GUI test passed: exact target result verified as 1 passed / 0 failed. Evidence log: $LogPath"
    exit 0
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}
