param(
    [Parameter(Mandatory = $true)][string]$Executable,
    [Parameter(Mandatory = $true)][string]$SchemaSource
)
$ErrorActionPreference = 'Stop'
$declarations = [regex]::Matches([IO.File]::ReadAllText($SchemaSource), '(?m)^\s*log_schema!\s*\(\s*([1-9]\d*)\s*\)\s*;')
if ($declarations.Count -ne 1) { throw 'Expected exactly one log_schema! declaration.' }
$required = $declarations[0].Groups[1].Value
$image = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Executable))
if (-not $image.Contains("BILI_LOG_SCHEMA=$required;")) {
    throw "Executable lacks log schema $required marker. Refusing to package an older program; rebuild first."
}
