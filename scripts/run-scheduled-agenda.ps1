[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$agendaDirectory = Join-Path (Split-Path -Parent $PSScriptRoot) 'data\agenda'
$receipt = [ordered]@{
    started_at = [DateTimeOffset]::Now.ToString('o')
    finished_at = $null
    status = 'failed'
    sources = @()
    projects = @()
    error = $null
}

$resultCode = 1
try {
    $update = (& (Join-Path $PSScriptRoot 'update-agenda.ps1')) | ConvertFrom-Json -Depth 32 -DateKind String
    $receipt.briefing_period=$update.briefing_period
    $receipt.briefing_date=$update.briefing_date
    $receipt.sources = @($update.sources | Select-Object name, project, refresh_state, state, diagnostic_code, read_diagnostic, last_fresh_at, last_read_at, read_completed, read_evidence, error)
    $receipt.projects = @(foreach ($snapshot in $update.project_snapshots) {
        [ordered]@{name=$snapshot.project; enabled=$snapshot.enabled; refresh_state=$snapshot.refresh_state
            last_sample=$snapshot.updated; change_count=if ($snapshot.changes_current) { @($snapshot.changes | Where-Object { $_ }).Count }}
    })
    $active = @($receipt.sources | Where-Object refresh_state -NotIn @('paused','retained'))
    if ($active.Count -gt 0 -and
        @($active | Where-Object { $_.state -ne '已读取' -or $_.read_completed -ne $true }).Count -eq 0 -and
        @($receipt.projects | Where-Object { $_.refresh_state -eq 'failed' -or ($_.enabled -and $_.refresh_state -eq 'retained') }).Count -eq 0) {
        $receipt.status = 'updated'
        $resultCode = 0
    } else {
        $receipt.status = 'partial'
        $resultCode = 2
    }
} catch {
    $receipt.error = $_.Exception.Message
}

$receipt.finished_at = [DateTimeOffset]::Now.ToString('o')
[void][IO.Directory]::CreateDirectory($agendaDirectory)
$temporary = Join-Path $agendaDirectory ('.run-' + [Guid]::NewGuid().ToString('N'))
try {
    [IO.File]::WriteAllText($temporary, ($receipt | ConvertTo-Json -Depth 12))
    [IO.File]::Move($temporary, (Join-Path $agendaDirectory 'last-run.json'), $true)
} finally {
    [IO.File]::Delete($temporary)
}
exit $resultCode
