# The build job cannot use needs: test without serializing the two compiles.
# Only accept the test job and step from this exact workflow attempt.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($env:GITHUB_RUN_ATTEMPT -cne '1' -or $env:GITHUB_RUN_ID -notmatch '^[1-9][0-9]*$' -or
    $env:GITHUB_SHA -cnotmatch '^[a-f0-9]{40}$') {
    throw 'Invalid release run, attempt or commit.'
}
$endpoint = "repos/$env:GITHUB_REPOSITORY/actions/runs/$env:GITHUB_RUN_ID/attempts/$env:GITHUB_RUN_ATTEMPT/jobs?per_page=100"
$failures = 0
# The build job's existing 110-minute timeout also bounds this wait.
while ($true) {
    $raw = & gh api $endpoint
    if ($LASTEXITCODE -ne 0) {
        $failures++
        if ($failures -ge 3) { throw 'Could not verify the Windows test job.' }
        Start-Sleep -Seconds 10
        continue
    }
    $failures = 0
    $response = $raw | ConvertFrom-Json
    $tests = @($response.jobs | Where-Object { $_.name -ceq 'Windows x64 Tests' })
    if ($tests.Count -ne 1) { throw 'Expected exactly one Windows test job.' }
    $job = $tests[0]
    if ([string]$job.run_id -cne $env:GITHUB_RUN_ID -or [string]$job.run_attempt -cne $env:GITHUB_RUN_ATTEMPT -or
        $job.head_sha -cne $env:GITHUB_SHA) {
        throw 'Windows test job does not match this run, attempt and commit.'
    }
    if ($job.status -cin @('queued', 'waiting', 'pending', 'requested', 'in_progress')) {
        Write-Host "Waiting for Windows tests ($($job.status))..."
        Start-Sleep -Seconds 15
        continue
    }
    if ($job.status -cne 'completed' -or $job.conclusion -cne 'success') {
        throw "Windows tests did not succeed: $($job.status) / $($job.conclusion)."
    }
    $steps = @($job.steps | Where-Object { $_.name -ceq 'Run locked tests' })
    if ($steps.Count -ne 1 -or $steps[0].status -cne 'completed' -or $steps[0].conclusion -cne 'success') {
        throw 'The locked test step did not complete successfully.'
    }
    Write-Host "Windows tests passed for $env:GITHUB_SHA (run $env:GITHUB_RUN_ID)."
    break
}
