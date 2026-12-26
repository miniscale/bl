# Exercise the actual packaging gate without contacting GitHub or sleeping.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$gate = Join-Path $PSScriptRoot 'wait-release-tests.ps1'
$workflow = Get-Content (Join-Path $PSScriptRoot '..\.github\workflows\release.yml') -Raw
foreach ($marker in @('name: Windows x64 Tests', 'name: Run locked tests', 'call .\build.cmd --test',
        'call .\build.cmd --ci-release', 'run: ./packaging/wait-release-tests.ps1', 'package.cmd -SkipBuild',
        'name: Create or update GitHub Release')) {
    $position = $workflow.IndexOf($marker, [StringComparison]::Ordinal)
    if ($position -lt 0) { throw "Missing or misordered workflow step: $marker" }
    $workflow = $workflow.Substring($position + $marker.Length)
}

function Start-Sleep { param([int]$Seconds) }
function gh {
    param($Verb, $Endpoint)
    if ($Verb -cne 'api' -or $Endpoint -cne 'repos/offline/example/actions/runs/51920623878/attempts/1/jobs?per_page=100') {
        throw "Unexpected API request: $Verb $Endpoint"
    }
    $mock.calls++
    if ($mock.calls -gt 4) { throw 'Unexpected polling loop.' }
    $global:LASTEXITCODE = 0
    $step = @{ name = 'Run locked tests'; status = 'completed'; conclusion = 'success' }
    $job = @{ name = 'Windows x64 Tests'; status = 'completed'; conclusion = 'success'; steps = @($step)
        run_id = 51920623878; run_attempt = 1; head_sha = $env:GITHUB_SHA }
    $jobs = @($job, @{ name = 'Windows x64 Build, Package and Release' })
    switch ($scenario) {
        'wait' { if ($mock.calls -lt 3) { $job.status = @('queued', 'in_progress')[$mock.calls - 1]; $job.conclusion = $null } }
        'recover' { if ($mock.calls -eq 1) { $global:LASTEXITCODE = 1; return } }
        'outage' { $global:LASTEXITCODE = 1; return }
        'missing' { $jobs = @() }
        'duplicate' { $jobs += $job }
        'other run' { $job.run_id++ }
        'other attempt' { $job.run_attempt++ }
        'other commit' { $job.head_sha = 'b' * 40 }
        'no test step' { $job.steps = @() }
        'skipped step' { $step.conclusion = 'skipped' }
        'failed step' { $step.conclusion = 'failure' }
        'running step' { $step.status = 'in_progress' }
        { $_ -in @('failure', 'cancelled', 'skipped', 'timed_out') } { $job.conclusion = $_ }
    }
    @{ jobs = $jobs } | ConvertTo-Json -Depth 6 -Compress
}

function Test-Gate([string]$scenario, [int]$expectedCalls, [string]$expectedError = '') {
    $mock = @{ calls = 0 }
    $message = ''
    try { & $gate } catch { $message = $_.Exception.Message }
    $matchesError = if ($expectedError) { $message.StartsWith($expectedError) } else { !$message }
    if ($mock.calls -ne $expectedCalls -or !$matchesError) {
        throw "Unexpected result for ${scenario}: $($mock.calls) request(s), '$message'"
    }
    Write-Output "PASS: $scenario"
}

$saved = $env:GITHUB_REPOSITORY, $env:GITHUB_RUN_ID, $env:GITHUB_RUN_ATTEMPT, $env:GITHUB_SHA
try {
    $env:GITHUB_REPOSITORY = 'offline/example'
    $env:GITHUB_RUN_ID = '51920623878'
    $env:GITHUB_RUN_ATTEMPT = '1'
    $env:GITHUB_SHA = 'a' * 40
    Test-Gate 'success' 1
    Test-Gate 'wait' 3
    Test-Gate 'recover' 2
    Test-Gate 'outage' 3 'Could not verify'
    foreach ($case in 'missing', 'duplicate') { Test-Gate $case 1 'Expected exactly one' }
    foreach ($case in 'other run', 'other attempt', 'other commit') { Test-Gate $case 1 'Windows test job does not match' }
    foreach ($case in 'failure', 'cancelled', 'skipped', 'timed_out') { Test-Gate $case 1 'Windows tests did not succeed' }
    foreach ($case in 'no test step', 'skipped step', 'failed step', 'running step') { Test-Gate $case 1 'The locked test step' }
    $env:GITHUB_RUN_ATTEMPT = '2'
    Test-Gate 'rerun' 0 'Invalid release run'
} finally {
    $env:GITHUB_REPOSITORY, $env:GITHUB_RUN_ID, $env:GITHUB_RUN_ATTEMPT, $env:GITHUB_SHA = $saved
}
