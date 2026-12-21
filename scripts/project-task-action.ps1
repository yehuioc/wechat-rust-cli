[CmdletBinding()]
param(
    [ValidateLength(1,160)][string]$TaskId,
    [Parameter(Mandatory)][ValidateSet('today','tomorrow','plan','claim','submit','work','complete','cancel','reopen','defer','deadline','clear-deadline','wait','received','create')][string]$Action,
    [string]$Date,
    [switch]$PrepareOnly,
    [string]$AgendaDirectory=(Join-Path (Split-Path -Parent $PSScriptRoot) 'data/agenda'),
    [ValidatePattern('^[a-f0-9]{64}$')][string]$ExpectedTaskHash,
    [ValidatePattern('^(none|[a-f0-9]{64})$')][string]$ExpectedActionsHash,
    [ValidatePattern('^(?:[01]\d|2[0-3]):[0-5]\d$')][string]$Time,
    [string]$Person,[string]$Material,[string]$MaterialKey,
    [switch]$PassThru,
    [string]$Project,[string]$Title
)
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot 'project-tracking-store.ps1')
. (Join-Path $PSScriptRoot 'project-changes.ps1')
. (Join-Path $PSScriptRoot 'project-work.ps1')
$dir=(Get-Item -LiteralPath $AgendaDirectory).FullName
$actionPath=Join-Path $dir 'project-task-actions.json'
$agendaPath=Join-Path $dir 'agenda.json'
function Get-ActionHash([byte[]]$Bytes) {
    if ($null -eq $Bytes) { return 'none' }
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($Bytes)).ToLowerInvariant()
}
function New-SelectedTaskDefinition {
    if ($TaskId -or [string]::IsNullOrWhiteSpace($Project) -or [string]::IsNullOrWhiteSpace($Title) -or
        $Title -match '[\r\n]' -or $Title.Trim().Length -gt 160 -or $MaterialKey -notmatch '^[0-9a-f]{64}\z') {
        throw 'E_PROJECT_INPUT: 创建待办请指定已有项目、材料清单摘要和不超过 160 字的单行标题，无需指定任务编号。'
    }
    if ($Date) {
        $day=[datetime]::MinValue
        if (-not [datetime]::TryParseExact($Date,'yyyy-MM-dd',[Globalization.CultureInfo]::InvariantCulture,'None',[ref]$day)) {
            throw 'E_PROJECT_DATE: 动手日请用 yyyy-MM-dd。'
        }
    }
    if ((Split-Path -Leaf $dir) -ine 'agenda') { throw 'E_PROJECT_INPUT: 请指定本机数据目录中的 agenda 目录。' }
    # list 已核对项目、账号和保存的选择证据。附件核验不占用日程短写锁。
    $json=& (Join-Path $PSScriptRoot 'selected-material.ps1') -Action list -Project $Project -DataDirectory (Split-Path -Parent $dir)
    $list=ConvertFrom-Json -InputObject $json -Depth 96 -DateKind String
    $rows=@($list.materials | Where-Object { $_.account -ceq $list.account -and $_.id -ceq $MaterialKey })
    if ($list.project -cne $Project -or -not $list.account -or $rows.Count -ne 1 -or -not $rows[0].origins.Count) {
        throw 'E_PROJECT_MATERIAL: 未在当前项目和账号中找到唯一的已保存材料，请重新选择。'
    }
    $row=$rows[0]
    if ($row.state -cnotin 'ready','partial' -or -not $row.directory) {
        throw 'E_PROJECT_MATERIAL: 导出已变化或移除，请重新核对材料。已建待办保留选取时的依据。'
    }
    $origin=$row.origins[0]
    $clues=@(
        "本次选取自「$($row.display_name)」，共 $($row.count) 条。"
        if ($row.state -eq 'partial') { '选取时有附件或条目缺失，详见本次材料。' }
    )
    [ordered]@{
        id=Get-ProjectTaskKey @('selected',$list.account,$Project,$row.id)
        account=$list.account;project=$Project;title=$Title.Trim();source_kind='selected';material_id=$row.id
        selection_mode=$row.selection_mode;selection_id=$row.selection_id;snapshot_sha256=$row.snapshot_sha256
        conversation_id=$row.conversation_id;group=$row.display_name;message_id=$origin.message_id
        sent_at=$origin.sent_at;source=$origin.source;origins=@($row.origins)
        category='我的待办';ownership='mine';evidence_status='open';date=$null;time=$null
        requirements=@();work_notes=@();material_clues=$clues;next_step='核对本次选取的材料，继续处理。'
    }
}
if ($Action -eq 'create') {
    . (Join-Path $PSScriptRoot 'project-tasks.ps1')
    $MaterialKey=$MaterialKey.ToLowerInvariant()
    $definition=New-SelectedTaskDefinition
    $TaskId=$definition.id
} elseif ([string]::IsNullOrWhiteSpace($TaskId)) { throw 'E_PROJECT_TASK: 请选择一项待办。' }
$lock=Enter-AgendaWriteLock $dir
try {
    $manualLock=Enter-AgendaWriteLock $dir 5 'project-task-actions.lock'
    try {
        $agendaBytes=$null
        if ($Action -ne 'create' -or [IO.File]::Exists($agendaPath)) { $agendaBytes=[IO.File]::ReadAllBytes($agendaPath) }
        $oldBytes=$null
        if ([IO.File]::Exists($actionPath)) { $oldBytes=[IO.File]::ReadAllBytes($actionPath) }
        if (($ExpectedTaskHash -and $ExpectedTaskHash -cne (Get-ActionHash $agendaBytes)) -or
            ($ExpectedActionsHash -and $ExpectedActionsHash -cne (Get-ActionHash $oldBytes))) {
            throw 'E_PROJECT_STALE: 日程或人工操作已更新，本次未执行。请重新读取并选中事项。'
        }
        $now=[DateTimeOffset]::UtcNow.ToOffset([TimeSpan]::FromHours(8))
        $agenda=if ($null -ne $agendaBytes) {
            ConvertFrom-Json -InputObject ([Text.Encoding]::UTF8.GetString($agendaBytes).TrimStart([char]0xfeff)) -Depth 64 -DateKind String
        } else {
            @{updated=$now.ToString('yyyy-MM-dd HH:mm');today=$now.ToString('yyyy-MM-dd');events=@();sources=@();source_cache=@()}
        }
        $target=@($agenda.project_tasks | Where-Object id -CEQ $TaskId)
        $actions=Read-AgendaActions $dir
        $bindings=@()
        if ($Action -eq 'create' -or $actions.Values.created_task -or 'selected' -in $agenda.project_tasks.source_kind) {
            $bindings=@(Get-AgendaProjectBindings (Join-Path $dir 'project-sources.json'))
        }
        $task=$target[0]
        $retry=$false
        if ($Action -eq 'create') {
            $binding=@($bindings | Where-Object { $_.name -ceq $Project -and $_.account -ceq $definition.account })
            if ($binding.Count -ne 1) { throw 'E_PROJECT_CHANGED: 项目或账号已变化，请重新选择材料。' }
            $retry=$actions.Contains($TaskId)
            $saved=$actions[$TaskId].created_task
            if (($retry -and ($saved.id -cne $TaskId -or $saved.source_kind -cne 'selected' -or $saved.project -cne $Project -or
                $saved.account -cne $definition.account -or $saved.material_id -cne $MaterialKey)) -or
                ($target.Count -and (-not $retry -or $target.Count -ne 1 -or $task.source_kind -cne 'selected' -or $task.material_id -cne $MaterialKey))) {
                throw 'E_PROJECT_TASK: 任务编号与已保存的材料不符，请重新核对。'
            }
            if (-not $retry) {
                $actions[$TaskId]=@{created_task=$definition;claimed=$true;submitted=$false;planned_date=if ($Date) {$Date}}
            }
            $task=$actions[$TaskId].created_task
            if (-not @(Get-AgendaProjectSnapshots $agenda | Where-Object project -CEQ $Project).Count) {
                Update-AgendaProjectConfiguration $agenda $binding[0]
            }
        } elseif ($target.Count -ne 1) { throw 'E_PROJECT_TASK: 日程已更新，请重新选中事项' }
        elseif ($task.source_kind -eq 'selected' -or $actions[$TaskId].created_task) {
            $saved=@(Get-AgendaCreatedTasks $actions $bindings | Where-Object id -CEQ $TaskId)
            if ($saved.Count -ne 1 -or $task.source_kind -cne 'selected' -or $task.account -cne $saved[0].account -or
                $task.project -cne $saved[0].project -or $task.material_id -cne $saved[0].material_id) {
                throw 'E_PROJECT_CHANGED: 项目或材料已更新，请重新选中事项。'
            }
            $task=$saved[0]
        }
        if (-not $actions.Contains($TaskId)) { $actions[$TaskId]=@{submitted=$false;planned_date=$null} }
        $entry=$actions[$TaskId]
        $state=Get-ProjectPersonalState $task $entry
        $timestamp=$now.ToString('o')
        $notePath=$null
        if ($Action -eq 'work') {
            if ($TaskId -cnotmatch '^[a-fA-F0-9]{64}$') { throw 'E_PROJECT_TASK: 任务标识不合法' }
            $notePath=Update-ProjectWorkDraft $dir $task $state $now
        } elseif (-not $retry) {
            if ($Action -ne 'claim' -and $state.ownership -ne 'mine') { throw 'E_PROJECT_OWNER: 请先核对该事项是否由你负责' }
            if ($Action -notin 'claim','complete','cancel','reopen','deadline','clear-deadline' -and $state.status -ne 'open') {
                if ($Action -eq 'submit' -and $state.status -eq 'submitted' -and $entry.submitted) { return }
                throw 'E_PROJECT_CLOSED: 这项交付已收起，如需继续请先重开。'
            }
            if ($Action -in 'plan','deadline' -or ($Date -and $Action -in 'defer','wait')) {
                $day=[DateTime]::ParseExact($Date,'yyyy-MM-dd',[Globalization.CultureInfo]::InvariantCulture)
            }
            switch ($Action) {
                create { $entry.status='open' }
                claim { $entry.claimed=$true; $entry.assignment_key=$task.assignment_key }
                {$_ -in 'submit','complete','cancel','reopen'} {
                    $entry.status=@{submit='submitted';complete='completed';cancel='cancelled';reopen='open'}[$Action]
                    $entry.status_at=$timestamp
                    $entry.status_key=$task.status_key
                    $entry.rework_key=$task.rework_key
                    $entry.submitted=$Action -eq 'submit'
                }
                deadline { $entry.deadline=$Date; $entry.deadline_time=if ($Time) { $Time } }
                clear-deadline { $entry.deadline=$null; $entry.deadline_time=$null }
                wait {
                    if ([string]::IsNullOrWhiteSpace($Person) -or [string]::IsNullOrWhiteSpace($Material)) {
                        throw 'E_PROJECT_WAIT: 请指定材料和提供人。'
                    }
                    $key=Get-ActionHash ([Text.Encoding]::UTF8.GetBytes((ConvertTo-Json -InputObject @($Person,$Material) -Compress)))
                    $entry.waiting_for=@($entry.waiting_for | Where-Object { $_ -and $_.key -cne $key })+@(
                        @{key=$key;person=$Person;material=$Material;date=$Date;source='manual';added_at=$timestamp})
                    $entry.received=@($entry.received | Where-Object { $_ -and $_ -cne $key })
                }
                received {
                    if (-not $MaterialKey -or $MaterialKey -cnotin $state.waiting_for.key) { throw 'E_PROJECT_WAIT: 未找到待收材料。' }
                    $entry.received=@($entry.received | Where-Object { $_ })+@($MaterialKey)
                }
                default {
                    if ($Action -eq 'today') { $day=$now.Date }
                    if ($Action -eq 'tomorrow') { $day=$now.Date.AddDays(1) }
                    if ($Action -eq 'defer') {
                        $from=$now.Date
                        if ($entry.planned_date -gt $from.ToString('yyyy-MM-dd')) { $from=[datetime]$entry.planned_date }
                        if (-not $Date) { $day=$from.AddDays(1) }
                        if ($day -le $from) { throw 'E_PROJECT_DATE: 延后日期必须晚于今天和当前安排。' }
                    }
                    $entry.planned_date=$day.ToString('yyyy-MM-dd')
                }
            }
            $entry.updated_at=$timestamp
            $entry.history=@($entry.history | Where-Object { $_ })+@([ordered]@{
                action=$Action;at=$timestamp;source='manual';status=$entry.status;planned_date=$entry.planned_date
                deadline=$entry.deadline;deadline_time=$entry.deadline_time;material_key=if ($Action -eq 'wait') {$key} else {$MaterialKey}
            })
        }
        if ($Action -ne 'work' -and (-not $retry -or -not $target.Count)) {
            Update-AgendaPersonalView $agenda $actions $now -Bindings $bindings -PreserveChanges
            $updated=@($agenda.project_tasks | Where-Object id -CEQ $TaskId)
            if ($updated.Count -ne 1) { throw 'E_PROJECT_CHANGED: 任务与当前项目范围不符，请刷新后再操作。' }
            $newActions=ConvertTo-Json -InputObject $actions -Depth 32 -Compress
            $newAgenda=ConvertTo-Json -InputObject $agenda -Depth 64 -Compress
            Write-AgendaCheckedFile $actionPath $newActions
            try { Write-AgendaCheckedFile $agendaPath $newAgenda }
            catch {
                # 快照未能替换时恢复同一把锁下的旧操作，不能让失败的动作在下轮突然生效。
                if ($null -eq $oldBytes) { [IO.File]::Delete($actionPath) }
                else {
                    $rollback=Join-Path $dir ('.rollback-'+[guid]::NewGuid().ToString('N'))
                    try { [IO.File]::WriteAllBytes($rollback,$oldBytes); [IO.File]::Move($rollback,$actionPath,$true) }
                    finally { [IO.File]::Delete($rollback) }
                }
                throw
            }
            $state=$updated[0].personal
        }
        if ($Action -eq 'create') {
            [pscustomobject]@{task_id=$TaskId;action=$Action;created=(-not $retry);project=$Project;account=$task.account
                material_id=$task.material_id;title=$task.title;planned_date=$state.planned_date;personal=$state} | ConvertTo-Json -Depth 12 -Compress
        } elseif ($PassThru) {
            [pscustomobject]@{task_id=$TaskId;action=$Action;personal=$state;path=$notePath} | ConvertTo-Json -Depth 12 -Compress
        }
    } finally { $manualLock.Dispose() }
} finally { $lock.Dispose() }
if ($Action -eq 'work' -and -not $PrepareOnly) { Start-Process -FilePath 'notepad.exe' -ArgumentList ('"'+$notePath+'"') }
