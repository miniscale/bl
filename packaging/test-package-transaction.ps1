$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$packagePath = Join-Path $PSScriptRoot 'package.ps1'
$scriptBytes = [IO.File]::ReadAllBytes($packagePath)
if ($scriptBytes.Length -lt 3 -or $scriptBytes[0] -ne 0xEF -or $scriptBytes[1] -ne 0xBB -or $scriptBytes[2] -ne 0xBF) {
    throw 'package.ps1 must use a UTF-8 BOM because package.cmd invokes Windows PowerShell 5.1.'
}
$tokens = $null
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($packagePath, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors.Count) { throw "package.ps1 parse errors: $($parseErrors -join '; ')" }
$publisher = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Publish-PackageArtifacts' }, $true)
if (-not $publisher) { throw 'Publish-PackageArtifacts was not found in package.ps1.' }
Invoke-Expression $publisher.Extent.Text

$sandbox = Join-Path ([IO.Path]::GetTempPath()) ('package-transaction-' + [guid]::NewGuid().ToString('N'))
$dist = Join-Path $sandbox 'dist'
$stage = Join-Path $sandbox 'stage'
New-Item -ItemType Directory -Path $dist, $stage -Force | Out-Null
try {
    $names = @('portable.zip', 'setup.exe', 'SHA256SUMS.txt')
    foreach ($name in $names) {
        [IO.File]::WriteAllText((Join-Path $dist $name), "old-$name")
        [IO.File]::WriteAllText((Join-Path $stage $name), "new-$name")
    }

    $failed = $false
    try {
        Publish-PackageArtifacts -Dist $dist -Stage $stage -Names $names -FailMoveAt 2
    } catch {
        $failed = $_.Exception.Message.Contains('Injected artifact move failure at item 2.')
    }
    if (-not $failed) { throw 'Expected the injected second item move to fail.' }

    foreach ($name in $names) {
        $actual = [IO.File]::ReadAllText((Join-Path $dist $name))
        if ($actual -ne "old-$name") { throw "Rollback did not preserve prior artifact: $name" }
    }
    if (Test-Path -LiteralPath (Join-Path $stage '.rollback')) {
        $leftovers = @(Get-ChildItem -LiteralPath (Join-Path $stage '.rollback') -Force)
        if ($leftovers.Count -ne 0) { throw 'Rollback left backup files behind.' }
    }
    Write-Output 'PASS: injected second move failure restored the complete previous artifact set.'
    $empty = Join-Path $sandbox 'empty'
    New-Item -ItemType Directory -Path $empty | Out-Null
    foreach ($round in 1..3) {
        $batch = Join-Path $sandbox "stage-$round"
        New-Item -ItemType Directory -Path $batch | Out-Null
        foreach ($name in $names) { [IO.File]::WriteAllText((Join-Path $batch $name), "$round-$name") }
        if ($round -eq 1) {
            try { Publish-PackageArtifacts -Dist $empty -Stage $batch -Names $names -FailMoveAt 3; throw 'Expected failure' }
            catch { if ($_.Exception.Message -notlike '*Injected artifact move failure at item 3*') { throw } }
            if (Get-ChildItem -LiteralPath $empty -Force) { throw 'First publish left partial artifacts' }
            continue
        }
        Publish-PackageArtifacts -Dist $empty -Stage $batch -Names $names
        foreach ($name in $names) {
            if ([IO.File]::ReadAllText((Join-Path $empty $name)) -ne "$round-$name") { throw "Incorrect artifact: $name" }
        }
    }
    Write-Output 'PASS: first publish failure, successful publish and replacement.'
} finally {
    Remove-Item -LiteralPath $sandbox -Recurse -Force
}
