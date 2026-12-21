[CmdletBinding()]
param(
    [Parameter(Mandatory = $false)]
    [string]$ManifestPath = (Join-Path (Get-Location) 'Cargo.toml'),
    [Parameter(Mandatory = $false)]
    [string]$PackageName = 'bili-lottery-desktop'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$manifest = (Resolve-Path -LiteralPath $ManifestPath -ErrorAction Stop).Path
$cargoCommand = Get-Command cargo.exe -CommandType Application -ErrorAction SilentlyContinue
if (-not $cargoCommand) {
    $cargoCommand = Get-Command cargo -CommandType Application -ErrorAction SilentlyContinue
}
if (-not $cargoCommand) {
    throw 'cargo executable was not found; cannot resolve the package version.'
}

# PowerShell 5.1 redirects native stdout to UTF-16LE by default. Read Cargo's
# UTF-8 pipes directly instead; drain both concurrently to avoid pipe deadlocks.
$startInfo = New-Object Diagnostics.ProcessStartInfo
$startInfo.FileName = $cargoCommand.Source
# Resolve-Path yields an existing Windows filename: quotes cannot be part of it.
$startInfo.Arguments = 'metadata --no-deps --format-version 1 --locked --manifest-path "' + $manifest + '"'
$startInfo.WorkingDirectory = Split-Path -Parent $manifest
$startInfo.UseShellExecute = $false
$startInfo.CreateNoWindow = $true
$startInfo.RedirectStandardOutput = $true
$startInfo.RedirectStandardError = $true
$startInfo.StandardOutputEncoding = New-Object Text.UTF8Encoding($false, $true)
$startInfo.StandardErrorEncoding = New-Object Text.UTF8Encoding($false, $true)
$process = New-Object Diagnostics.Process
$process.StartInfo = $startInfo
try {
    if (-not $process.Start()) { throw 'cargo metadata process did not start.' }
    $stdoutTask = $process.StandardOutput.ReadToEndAsync()
    $stderrTask = $process.StandardError.ReadToEndAsync()
    $process.WaitForExit()
    $metadataText = $stdoutTask.GetAwaiter().GetResult()
    $errorText = $stderrTask.GetAwaiter().GetResult()
    $exitCode = $process.ExitCode
} finally {
    $process.Dispose()
}
# Keep existing callers' native-exit checks valid even though Process was used.
$global:LASTEXITCODE = $exitCode
if ($exitCode -ne 0) {
    $errorText = $errorText.Trim()
    if (-not $errorText) { $errorText = 'no stderr output' }
    throw "cargo metadata failed ($exitCode): $errorText"
}
if ([string]::IsNullOrWhiteSpace($metadataText)) {
    throw 'cargo metadata returned no JSON output.'
}
try {
    $metadata = $metadataText | ConvertFrom-Json -ErrorAction Stop
} catch {
    throw "cargo metadata returned invalid JSON: $($_.Exception.Message)"
}

# Match the requested root manifest as well as the package name; never select a
# different workspace package merely because it is listed first in metadata.
$packages = @($metadata.packages | Where-Object {
    $_.name -ceq $PackageName -and [IO.Path]::GetFullPath($_.manifest_path) -eq $manifest
})
if ($packages.Count -ne 1) {
    throw "cargo metadata did not identify exactly one root package named '$PackageName'."
}
$version = $packages[0].version
if ($version -isnot [string] -or $version -cnotmatch '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') {
    throw "Package '$PackageName' version '$version' is not MAJOR.MINOR.PATCH."
}
foreach ($part in $version.Split('.')) {
    [uint64]$number = 0
    if (-not [uint64]::TryParse($part, [Globalization.NumberStyles]::None, [Globalization.CultureInfo]::InvariantCulture, [ref]$number)) {
        throw "Package '$PackageName' version '$version' is not MAJOR.MINOR.PATCH."
    }
}
Write-Output $version
