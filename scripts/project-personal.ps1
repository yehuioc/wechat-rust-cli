# 消息字段始终留在原处，人工安排独立存储。刷新、操作和底稿共用同一套解释。
function Get-ProjectPersonalState($Task,$Entry) {
    $status=if ($Task.evidence_status -in 'submitted','cancelled') { $Task.evidence_status } else { 'open' }
    if ($Task.delivery_status -eq 'accepted') { $status='accepted' }
    $manual=if ($Entry.status) { $Entry.status } elseif ($Entry.submitted) { 'submitted' }
    # 只让本次本地提交之后新出现的重交要求重新打开交付，保留历史操作和主动取消/完成。
    $newRework=$Task.delivery_status -eq 'resubmit' -and $Task.rework_key -and $Task.rework_key -cne $Entry.rework_key
    if ($manual -in 'completed','cancelled') { $status=$manual }
    elseif ($manual -eq 'open' -and [string]$Task.status_key -ceq [string]$Entry.status_key) { $status='open' }
    elseif ($manual -eq 'submitted' -and $status -eq 'open' -and -not $newRework) { $status='submitted' }
    $mine=$Entry.claimed -or $Task.ownership -eq 'mine'
    $due=if ($Entry.deadline) { $Entry.deadline } else { $Task.date }
    $time=if ($Entry.deadline) { $Entry.deadline_time } else { $Task.time }
    $waiting=@()
    if ($status -eq 'open' -and $mine) {
        $waiting=@($Task.waiting_for | Where-Object { $_ -and $_.key -cnotin $Entry.received })
        $waiting+=@($Entry.waiting_for | Where-Object { $_ -and $_.key -cnotin $Entry.received })
    }
    [pscustomobject]@{
        status=$status; ownership=if ($mine) {'mine'} else {'review'}
        needs_review=[bool]($Task.tracking_missing -or (-not $Entry.claimed -and (-not $mine -or $Task.category -eq '待确认')) -or
            ($Entry.claimed -and $Task.reassigned -and $Task.ownership -ne 'mine' -and $Task.assignment_key -cne $Entry.assignment_key))
        date=$due; time=$time; deadline_source=if ($Entry.deadline) {'manual'} elseif ($due) {'message'}
        planned_date=$Entry.planned_date; waiting_for=$waiting
        next_step=switch ($status) {
            completed {'本人已标记完成。'}
            cancelled {'已取消，不再安排。'}
            submitted {if ($Task.evidence_status -eq 'submitted') {$Task.next_step} else {'本人已标记提交，待核对回执与验收。'}}
            accepted {'已有明确验收依据。'}
            default {
                if ($manual -eq 'open' -and $Task.evidence_status -ne 'open') {'本人已重开，继续处理并核对原交付。'}
                elseif ($waiting.Count) { '核对待收材料，再继续整理。' }
                elseif ($Entry.claimed -and $Task.ownership -ne 'mine') {'本人已确认负责，按要求准备交付。'}
                else { $Task.next_step }
            }
        }
    }
}

function Get-ProjectPersonalSummary([object[]]$Tasks,$Actions) {
    $counts=[ordered]@{open=0;mine=0;review=0;submitted=0;cancelled=0;completed=0;accepted=0}
    foreach ($task in $Tasks) {
        $entry=if ($Actions) { $Actions[$task.id] }
        $state=Get-ProjectPersonalState $task $entry
        Set-TrackingField $task 'personal' $state
        $counts[$state.status]++
        if ($state.status -eq 'open') {
            if ($state.needs_review) { $counts.review++ } else { $counts.mine++ }
        }
    }
    $counts
}

function Get-AgendaCreatedTasks($Actions,[object[]]$Bindings) {
    foreach ($id in $Actions.Keys) {
        $definition=$Actions[$id].created_task
        if (-not $definition) { continue }
        if ($definition.source_kind -cne 'selected' -or $definition.id -cne $id -or
            $definition.material_id -cnotmatch '^[0-9a-f]{64}\z' -or -not $definition.origins.Count -or
            $definition.selection_mode -cnotin 'message_ids','server_ids','snapshot' -or
            ($definition.selection_mode -eq 'snapshot' -and [string]::IsNullOrWhiteSpace($definition.selection_id))) {
            throw 'E_PROJECT_ACTIONS: 一次性资料的任务定义不完整，未覆盖原文件。'
        }
        # 换掉跟踪会话、暂停或尚未成功取样时仍可工作。变更账号不能沿用旧账号的材料。
        $match=@($Bindings | Where-Object {
            $_.name -ceq $definition.project -and $_.account -ceq $definition.account
        })
        if ($match.Count -ne 1) { continue }
        foreach ($origin in $definition.origins) {
            if ($origin.account -cne $definition.account -or $origin.conversation_id -cne $definition.conversation_id -or
                $origin.selection_id -cne $definition.selection_id -or $origin.selection_mode -cne $definition.selection_mode) {
                throw 'E_PROJECT_ACTIONS: 一次性资料的来源与任务不符，未覆盖原文件。'
            }
        }
        # 从字典复制顶层字段，personal 只存在于可重建的视图。
        [pscustomobject]$definition
    }
}

function Test-AgendaEventExpired($Event,[DateTimeOffset]$At) {
    # 开始时刻不能当结束时刻。没有明确结束时间时保留到最后一天结束。
    $last=if ($Event.end_date) { $Event.end_date } else { $Event.date }
    if (-not $last) {
        # 手动处理任务不会触发来源回查，仍沿用待定通知七天的可见期。
        $latest=0L
        foreach ($origin in $Event.origins) {
            if ($origin.outer_timestamp_ms -gt $latest) { $latest=$origin.outer_timestamp_ms }
        }
        return $latest -gt 0 -and $latest -lt $At.AddDays(-7).ToUnixTimeMilliseconds()
    }
    $day=$At.ToString('yyyy-MM-dd')
    $last -lt $day -or ($last -eq $day -and $Event.end_time -and $Event.end_time -le $At.ToString('HH:mm'))
}

function New-AgendaEventChange($Event,[string]$Kind) {
    [ordered]@{
        event_id=$Event.id; kind=$Kind; title=$Event.title; category=$Event.category
        review_reason=$Event.review_reason
        date=$Event.date; time=$Event.time; end_date=$Event.end_date; end_time=$Event.end_time
        phase=$Event.phase; conditions=@($Event.conditions | Where-Object { $_ }); location=$Event.location
    }
}

function Update-AgendaPersonalView($Payload,$Actions,[DateTimeOffset]$At,$Previous,[switch]$PreserveChanges,[object[]]$Bindings) {
    $day=$At.ToString('yyyy-MM-dd')
    $next=$At.AddDays(1).ToString('yyyy-MM-dd')
    $soon=$At.AddDays(3).ToString('yyyy-MM-dd')
    $view=[ordered]@{
        period=if ($At.Hour -ge 18) {'evening'} else {'morning'}
        date=$day; as_of=$At.ToString('o')
        overdue=@(); today=@(); upcoming=@(); tomorrow=@(); waiting=@(); remaining=@(); review=@()
        events_today=@(); events_tomorrow=@(); events_review=@(); event_changes=@(); changes=@(); stale_projects=@()
    }
    $prior=if ($PreserveChanges) { $Payload.briefing } else { $Previous.briefing }
    $snapshots=@(Get-AgendaProjectSnapshots $Payload)
    $tasks=@($Payload.project_tasks | Where-Object { $_ -and $_.source_kind -ne 'selected' })
    foreach ($created in (Get-AgendaCreatedTasks $Actions $Bindings)) {
        $snapshot=@($snapshots | Where-Object project -CEQ $created.project)[0]
        if ($snapshot.targets -and $created.account -cnotin $snapshot.targets.account) { continue }
        if ($created.id -cin $tasks.id) { throw 'E_PROJECT_TASK: 人工任务与取样任务编号冲突，未覆盖原文件。' }
        $tasks+=@($created)
    }
    Set-TrackingField $Payload 'project_tasks' $tasks
    foreach ($s in $snapshots) {
        $rows=@($tasks | Where-Object project -CEQ $s.project)
        if ($s.updated -or $rows.Count -or $s.summary) { Set-TrackingField $s 'summary' (Get-ProjectPersonalSummary $rows $Actions) }
        if ($s.refresh_state -in 'retained','failed','paused' -or -not $s.updated) { $view.stale_projects+=@($s.project) }
        if (-not $s.updated) { continue }
        if ($prior.date -eq $day) {
            $view.changes+=@($prior.changes | Where-Object { $_.project -ceq $s.project -and $_.task_id -cin $rows.id })
        }
        if (-not $PreserveChanges -and $s.changes_current) {
            foreach ($change in @($s.changes | Where-Object { $_ })) {
                $view.changes+=@([ordered]@{project=$s.project;at=$s.updated;task_id=$change.task_id;kind=$change.kind;label=$change.label;detail=$change.detail})
            }
        }
    }
    if ($snapshots.Count) { Set-TrackingField $Payload 'project_snapshot' $snapshots[0] }
    foreach ($task in $tasks) {
        $state=Get-ProjectPersonalState $task $Actions[$task.id]
        Set-TrackingField $task 'personal' $state
        if ($state.status -ne 'open') { continue }
        if ($state.needs_review) { $view.review+=@($task.id); continue }
        $view.remaining+=@($task.id)
        if ($state.waiting_for.Count) { $view.waiting+=@($task.id) }
        if ($state.date -and ($state.date -lt $day -or ($state.date -eq $day -and $state.time -and $state.time -lt $At.ToString('HH:mm')))) {
            $view.overdue+=@($task.id)
        }
        if ($state.date -eq $day -or ($state.planned_date -and $state.planned_date -le $day) -or
            (-not $state.planned_date -and -not $state.date -and -not $state.waiting_for.Count)) { $view.today+=@($task.id) }
        if ($state.date -gt $day -and $state.date -le $soon) { $view.upcoming+=@($task.id) }
        if ($state.date -eq $next -or $state.planned_date -eq $next) { $view.tomorrow+=@($task.id) }
    }
    $oldEvents=@{}
    $visible=@{}
    # 当日变化按事项保留最新有效版本，晚间和手动回读都不能带回已被替代的安排。
    $eventChanges=[ordered]@{}
    if ($prior.date -eq $day) {
        foreach ($entry in $prior.event_changes) {
            if ($entry.event_id -and -not (Test-AgendaEventExpired $entry $At)) { $eventChanges[$entry.event_id]=$entry }
        }
    }
    if ($Previous -and -not $PreserveChanges) {
        foreach ($old in $Previous.events) { if ($old.id) { $oldEvents[$old.id]=$old } }
    }
    foreach ($event in $Payload.events) {
        if (-not $event.id -or (Test-AgendaEventExpired $event $At)) { continue }
        $visible[$event.id]=$true
        if ($Previous -and -not $PreserveChanges) {
            $old=$oldEvents[$event.id]
            $kind=if (-not $old) { 'new' } elseif ($old.date -ne $event.date -or $old.time -ne $event.time -or
                $old.end_date -ne $event.end_date -or $old.end_time -ne $event.end_time -or
                # 首次升级只精简标题或增加解释，不当作来自群里的新修订。
                ($old.PSObject.Properties['review_reason'] -and ($old.title -cne $event.title -or $old.review_reason -cne $event.review_reason)) -or
                $old.phase -ne $event.phase -or ($old.conditions -join [char]0) -cne ($event.conditions -join [char]0) -or
                $old.category -ne $event.category -or $old.location -ne $event.location -or $old.revision -ne $event.revision) { 'changed' }
            if ($kind) { $eventChanges[$event.id]=New-AgendaEventChange $event $kind }
        }
        if ($event.category -eq '待确认') { $view.events_review+=@($event.id); continue }
        if ($event.category -notin '安排','截止') { continue }
        if (-not $event.date) { continue }
        $last=if ($event.end_date) { $event.end_date } else { $event.date }
        if ($event.date -le $day -and $day -le $last) { $view.events_today+=@($event.id) }
        if ($event.date -le $next -and $next -le $last) { $view.events_tomorrow+=@($event.id) }
    }
    foreach ($old in $oldEvents.Values) {
        if ($visible[$old.id] -or -not $old.date -or (Test-AgendaEventExpired $old $At)) { continue }
        # 消失也可能是范围或证据变化，不推断为正式取消。
        $eventChanges[$old.id]=New-AgendaEventChange $old 'removed'
    }
    $view.event_changes=@($eventChanges.Values | Where-Object { $_.kind -eq 'removed' -or $visible[$_.event_id] })
    Set-TrackingField $Payload 'briefing' $view
}
