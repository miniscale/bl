$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$sandbox = Join-Path ([IO.Path]::GetTempPath()) ('log-schema-guard-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $sandbox -Force | Out-Null
try {
    $source = Join-Path $PSScriptRoot '..\src\log_db.rs'
    $spacedSource = Join-Path $sandbox 'spaced-log-db.rs'
    $currentExe = Join-Path $sandbox 'current.exe'
    $oldExe = Join-Path $sandbox 'old.exe'
    [IO.File]::WriteAllText($currentExe, 'embedded BILI_LOG_SCHEMA=4; marker')
    [IO.File]::WriteAllText($oldExe, 'embedded BILI_LOG_SCHEMA=3; marker')
    & (Join-Path $PSScriptRoot 'assert-log-schema.ps1') -Executable $currentExe -SchemaSource $source

    $spaced = [IO.File]::ReadAllText($source).Replace('PRAGMA user_version=4;', 'PRAGMA   user_version = 4 ;')
    [IO.File]::WriteAllText($spacedSource, $spaced)
    & (Join-Path $PSScriptRoot 'assert-log-schema.ps1') -Executable $currentExe -SchemaSource $spacedSource

    $rejected = $false
    try {
        & (Join-Path $PSScriptRoot 'assert-log-schema.ps1') -Executable $oldExe -SchemaSource $source
    } catch {
        $rejected = $_.Exception.Message.Contains('Refusing to package an older program')
    }
    if (-not $rejected) { throw 'The schema guard did not reject the older binary marker.' }
    [IO.File]::WriteAllText($oldExe, 'PRAGMA user_version=4;')
    try { & (Join-Path $PSScriptRoot 'assert-log-schema.ps1') -Executable $oldExe -SchemaSource $source; throw 'Accepted missing marker' }
    catch { if ($_.Exception.Message -notlike '*Refusing to package*') { throw } }
    Write-Output 'PASS: schema 4 independent of SQL formatting; rejected old and missing markers.'
} finally {
    Remove-Item -LiteralPath $sandbox -Recurse -Force
}
