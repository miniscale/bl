[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [switch]$PortableOnly,
    [switch]$VersionOnly,
    [string]$IsccPath = $env:BILI_ISCC_EXE
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = Split-Path -Parent $PSScriptRoot
$dist = Join-Path $root 'dist'
$stage = $null

function Get-PackageVersion {
    # Both local packaging and CI call this single Cargo metadata interface.
    $versionScript = Join-Path $root 'scripts\get-cargo-package-version.ps1'
    if (-not (Test-Path -LiteralPath $versionScript -PathType Leaf)) {
        throw "Shared Cargo version resolver is missing: $versionScript"
    }
    $versionOutput = & $versionScript -ManifestPath (Join-Path $root 'Cargo.toml') -PackageName 'bili-lottery-desktop'
    if ($LASTEXITCODE -ne 0) { throw "Cargo version resolver failed ($LASTEXITCODE)." }
    $version = ($versionOutput | Out-String).Trim()
    if (-not $version) { throw 'Cargo version resolver returned an empty package version.' }
    return $version
}

try {
    if ($VersionOnly) {
        Get-PackageVersion
        return
    }

    # 缺少安装编译器时尽早失败；只打免安装包不需要 Inno Setup。
    if (-not $PortableOnly) {
        if ($IsccPath) {
            if (-not (Test-Path -LiteralPath $IsccPath -PathType Leaf)) {
                throw "Inno Setup compiler does not exist: $IsccPath"
            }
            $IsccPath = (Resolve-Path -LiteralPath $IsccPath).Path
        } else {
            $command = Get-Command ISCC.exe -ErrorAction SilentlyContinue
            $candidates = @(
                $(if ($command) { $command.Source }),
                $(if (${env:ProgramFiles(x86)}) { Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe' }),
                $(if ($env:ProgramFiles) { Join-Path $env:ProgramFiles 'Inno Setup 7\ISCC.exe' }),
                $(if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe' }),
                (Join-Path $root '.build-temp\inno\compiler\ISCC.exe')
            )
            $IsccPath = $candidates | Where-Object { $_ -and (Test-Path -LiteralPath $_ -PathType Leaf) } | Select-Object -First 1
            if (-not $IsccPath) {
                throw 'Install Inno Setup 6.5+ (https://jrsoftware.org/isdl.php), set BILI_ISCC_EXE, or use -PortableOnly.'
            }
        }
    }

    Push-Location $root
    try {
        if (-not $SkipBuild) {
            & $env:ComSpec /d /c ('"' + (Join-Path $root 'build.cmd') + '"')
            if ($LASTEXITCODE -ne 0) { throw "build.cmd failed ($LASTEXITCODE)." }
        }
    } finally { Pop-Location }

    $exe = Join-Path $dist 'bili-lottery-desktop.exe'
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
        throw 'dist\bili-lottery-desktop.exe is missing. Run build.cmd first or omit -SkipBuild.'
    }
    $exeVersion = [Diagnostics.FileVersionInfo]::GetVersionInfo($exe)
    $version = Get-PackageVersion
    if ($exeVersion.ProductVersion -ne "$version.0") {
        throw "EXE version ($($exeVersion.ProductVersion)) does not match Cargo ($version). Rebuild before packaging."
    }
    # 旧版仓库尚无日志库源码时跳过迁移标记检查；源码存在时必须校验。
    $logSchemaSource = Join-Path $root 'src\log_db.rs'
    if (Test-Path -LiteralPath $logSchemaSource -PathType Leaf) {
        & (Join-Path $PSScriptRoot 'assert-log-schema.ps1') -Executable $exe -SchemaSource $logSchemaSource
    } else {
        Write-Warning 'src\log_db.rs not found; skipping log schema marker check.'
    }

    # 两种包均使用独立快照，不把 dist 中其他程序、日志或用户数据打进去。
    New-Item -ItemType Directory -Force -Path $dist | Out-Null
    $stage = Join-Path $dist ('.package-' + [guid]::NewGuid().ToString('N'))
    $bundleName = "bili-lottery-desktop-$version-windows-x64-portable"
    $bundle = Join-Path $stage $bundleName
    New-Item -ItemType Directory -Path $bundle -Force | Out-Null
    Copy-Item -LiteralPath $exe -Destination (Join-Path $bundle 'bili-lottery-desktop.exe')
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot '使用说明.txt') -Destination $bundle
    $zipName = "$bundleName.zip"
    Compress-Archive -LiteralPath $bundle -DestinationPath (Join-Path $stage $zipName) -CompressionLevel Optimal
    $artifacts = @($zipName)

    if (-not $PortableOnly) {
        $setupName = "bili-lottery-desktop-$version-windows-x64-setup.exe"
        & $IsccPath '/Qp' "/DAppVersion=$version" "/DSourceDir=$bundle" "/DOutputDir=$stage" (Join-Path $PSScriptRoot 'windows.iss')
        if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed ($LASTEXITCODE)." }
        if (-not (Test-Path -LiteralPath (Join-Path $stage $setupName) -PathType Leaf)) { throw 'Installer output is missing.' }
        $artifacts += $setupName
    }

    $hashLines = foreach ($name in $artifacts) {
        $stream = [IO.File]::OpenRead((Join-Path $stage $name))
        $sha = [Security.Cryptography.SHA256]::Create()
        try { $hash = ([BitConverter]::ToString($sha.ComputeHash($stream))).Replace('-', '').ToLowerInvariant() }
        finally { $sha.Dispose(); $stream.Dispose() }
        "$hash  $name"
    }
    $hashName = "bili-lottery-desktop-$version-windows-x64$(if ($PortableOnly) { '-portable' })-SHA256SUMS.txt"
    [IO.File]::WriteAllLines((Join-Path $stage $hashName), [string[]]$hashLines, [Text.UTF8Encoding]::new($false))
    $artifacts += $hashName
    # 所有编译步骤通过后才发布，失败保留上一套产物。
    foreach ($name in $artifacts) {
        $source = Join-Path $stage $name
        $destination = Join-Path $dist $name
        # 源和目标均由固定 dist 及已校验的版本号组成。
        Move-Item -LiteralPath $source -Destination $destination -Force
        Write-Host "Packaged: $destination"
    }
    if ($SkipBuild) { Write-Warning 'Packaged the existing dist EXE without rebuilding. Confirm its version and freshness before release.' }
} catch {
    Write-Error -ErrorAction Continue $_
    exit 1
} finally {
    if ($stage -and (Test-Path -LiteralPath $stage)) {
        $resolvedStage = (Resolve-Path -LiteralPath $stage).Path
        if ((Split-Path -Parent $resolvedStage) -eq $dist -and (Split-Path -Leaf $resolvedStage) -match '^\.package-[a-f0-9]{32}$') {
            Remove-Item -LiteralPath $resolvedStage -Recurse -Force
        }
    }
}
