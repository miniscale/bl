[CmdletBinding()]
param(
  [string]$WorkflowPath = (Join-Path $PSScriptRoot '..\.github\workflows\release.yml')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not (Test-Path -LiteralPath $WorkflowPath -PathType Leaf)) {
  throw "Workflow file not found: $WorkflowPath"
}

$workflowLines = Get-Content -LiteralPath $WorkflowPath -Encoding UTF8
$stepIndex = [Array]::IndexOf($workflowLines, '      - name: Create or update GitHub Release')
if ($stepIndex -lt 0) { throw 'Release publish step was not found.' }
$runIndex = [Array]::IndexOf($workflowLines, '        run: |', $stepIndex)
if ($runIndex -lt 0) { throw 'Release publish run block was not found.' }
$runEnd = $workflowLines.Count
for ($index = $runIndex + 1; $index -lt $workflowLines.Count; $index++) {
  if ($workflowLines[$index] -match '^      - name:') {
    $runEnd = $index
    break
  }
}
$runLines = @($workflowLines[($runIndex + 1)..($runEnd - 1)] | ForEach-Object {
  if ($_.Length -ge 10) { $_.Substring(10) } else { '' }
})
$releaseGuardScript = $runLines -join "`n"
$parseErrors = $null
[System.Management.Automation.Language.Parser]::ParseInput($releaseGuardScript, [ref]$null, [ref]$parseErrors) | Out-Null
if ($parseErrors.Count -gt 0) {
  throw ('Extracted release run block has PowerShell syntax errors: ' + ($parseErrors | Out-String))
}

$targetSha = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
$otherSha = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'
$annotatedTagSha = 'cccccccccccccccccccccccccccccccccccccccc'

function gh {
  param([Parameter(ValueFromRemainingArguments = $true)][string[]]$Args)

  if ($Args.Count -ge 1 -and $Args[0] -eq 'api') {
    $endpoint = if ($Args.Count -ge 2) { $Args[1] } else { '' }
    if ($global:ReleaseGuardMockScenario -eq 'missing' -or ($global:ReleaseGuardMockScenario -like 'tag-only-*' -and $endpoint -like '*/releases/tags/*')) {
      Write-Output 'HTTP/2 404'
      Write-Output '{"message":"Not Found"}'
      $global:LASTEXITCODE = 1
      return
    } elseif ($global:ReleaseGuardMockScenario -eq 'other-error') {
      Write-Output 'HTTP/2 503'
      Write-Output '{"message":"Service Unavailable"}'
    } elseif ($global:ReleaseGuardMockScenario -eq 'timeout') {
      Write-Output 'mock network timeout'
      $global:LASTEXITCODE = 28
      return
    } elseif ($global:ReleaseGuardMockScenario -eq 'multi') {
      Write-Output 'HTTP/1.1 100 Continue'
      Write-Output 'HTTP/2 200'
      Write-Output ('{"object":{"type":"commit","sha":"' + $targetSha + '"}}')
    } elseif ($global:ReleaseGuardMockScenario -eq 'annotated' -and $endpoint -like '*/git/ref/tags/*') {
      Write-Output 'HTTP/2 200'
      Write-Output ('{"object":{"type":"tag","sha":"' + $annotatedTagSha + '"}}')
    } elseif ($global:ReleaseGuardMockScenario -eq 'annotated' -and $endpoint -like '*/git/tags/*') {
      Write-Output 'HTTP/2 200'
      Write-Output ('{"object":{"type":"commit","sha":"' + $targetSha + '"}}')
    } elseif ($global:ReleaseGuardMockScenario -in @('different','tag-only-different')) {
      Write-Output 'HTTP/2 200'
      Write-Output ('{"object":{"type":"commit","sha":"' + $otherSha + '"}}')
    } else {
      Write-Output 'HTTP/2 200'
      Write-Output ('{"object":{"type":"commit","sha":"' + $targetSha + '"}}')
    }
    $global:LASTEXITCODE = 0
    return
  }

  if ($Args.Count -ge 2 -and $Args[0] -eq 'release' -and $Args[1] -in @('create', 'upload', 'edit')) {
    $global:ReleaseGuardMockCalls += ($Args -join ' ')
    $global:LASTEXITCODE = 0
    return
  }

  throw ('Unexpected mock gh invocation: ' + ($Args -join ' '))
}

function Invoke-ReleaseGuardScenario {
  param(
    [Parameter(Mandatory)][string]$Name,
    [Parameter(Mandatory)][bool]$ShouldSucceed,
    [AllowEmptyString()][string]$ExpectedMessage,
    [AllowEmptyCollection()][string[]]$ExpectedCalls
  )

  $global:ReleaseGuardMockScenario = $Name
  $global:ReleaseGuardMockCalls = @()
  $env:VERSION = '1.2.3'
  $env:TARGET_SHA = $targetSha
  $env:GH_REPO = 'offline/example'
  $env:GH_TOKEN = 'offline-test-token'
  $caught = $null

  try {
    & ([scriptblock]::Create($releaseGuardScript)) | Out-Null
  } catch {
    $caught = $_.Exception.Message
  }

  if ($ShouldSucceed -and $null -ne $caught) {
    throw "$Name failed unexpectedly: $caught"
  }
  if (-not $ShouldSucceed) {
    if ($null -eq $caught) { throw "$Name succeeded unexpectedly." }
    if ($caught -notmatch $ExpectedMessage) {
      throw "$Name produced the wrong diagnostic: $caught"
    }
  }

  $actualCalls = @($global:ReleaseGuardMockCalls)
  if ($actualCalls.Count -ne $ExpectedCalls.Count) {
    throw "$Name expected $($ExpectedCalls.Count) release calls, got $($actualCalls.Count): $($actualCalls -join ' | ')"
  }
  for ($index = 0; $index -lt $ExpectedCalls.Count; $index++) {
    if ($actualCalls[$index] -notlike $ExpectedCalls[$index]) {
      throw "$Name call $index did not match '$($ExpectedCalls[$index])': $($actualCalls[$index])"
    }
  }
  Write-Output ("PASS {0}: {1}" -f $Name, $(if ($ShouldSucceed) { 'completed expected path' } else { 'rejected with expected diagnostic' }))
}

$updateCalls = @('release upload *', 'release edit *')
$createCalls = @('release create *')
Invoke-ReleaseGuardScenario -Name 'missing' -ShouldSucceed $true -ExpectedMessage '' -ExpectedCalls $createCalls
Invoke-ReleaseGuardScenario -Name 'tag-only-same' -ShouldSucceed $true -ExpectedMessage '' -ExpectedCalls $createCalls
Invoke-ReleaseGuardScenario -Name 'tag-only-different' -ShouldSucceed $false -ExpectedMessage 'refusing to create release' -ExpectedCalls @()
Invoke-ReleaseGuardScenario -Name 'other-error' -ShouldSucceed $false -ExpectedMessage 'Unable to determine whether release' -ExpectedCalls @()
Invoke-ReleaseGuardScenario -Name 'timeout' -ShouldSucceed $false -ExpectedMessage 'gh api query failed' -ExpectedCalls @()
Invoke-ReleaseGuardScenario -Name 'multi' -ShouldSucceed $true -ExpectedMessage '' -ExpectedCalls $updateCalls
Invoke-ReleaseGuardScenario -Name 'lightweight-same-commit' -ShouldSucceed $true -ExpectedMessage '' -ExpectedCalls $updateCalls
Invoke-ReleaseGuardScenario -Name 'annotated' -ShouldSucceed $true -ExpectedMessage '' -ExpectedCalls $updateCalls
Invoke-ReleaseGuardScenario -Name 'different' -ShouldSucceed $false -ExpectedMessage 'refusing to overwrite assets' -ExpectedCalls @()

Write-Output 'Release guard offline regression: PASS'
