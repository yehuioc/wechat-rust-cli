# refresh-run.lock 串行化来源读取。refresh.lock 只保护配置、操作和快照的短事务。
function Enter-AgendaWriteLock([string]$Directory,[int]$WaitSeconds=30,[string]$File='refresh.lock') {
    $path=Join-Path $Directory $File
    $timer=[Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        try { return [IO.File]::Open($path,'OpenOrCreate','ReadWrite','None') }
        catch [IO.IOException] {
            $errorCode=$_.Exception.GetBaseException().HResult -band 0xffff
            if ($errorCode -notin 32,33) { throw }
            if ($timer.Elapsed.TotalSeconds -ge $WaitSeconds) {
                throw "E_PROJECT_BUSY: $File 仍在使用，等待 $WaitSeconds 秒后未写入。请保留当前选择并重试。"
            }
            Start-Sleep -Milliseconds 80
        }
    }
}

function Write-AgendaCheckedFile([string]$Destination,[string]$Contents) {
    $temp = Join-Path (Split-Path -Parent $Destination) ('.write-' + [Guid]::NewGuid().ToString('N'))
    try {
        [IO.File]::WriteAllText($temp,$Contents,[Text.UTF8Encoding]::new($false))
        [IO.File]::Move($temp,$Destination,$true)
        if (-not [string]::Equals([IO.File]::ReadAllText($Destination),$Contents,[StringComparison]::Ordinal)) {
            throw 'E_PROJECT_READBACK: 已写入但回读内容不一致，请刷新后核对。'
        }
    } finally { [IO.File]::Delete($temp) }
}

function Read-AgendaActions([string]$Directory) {
    $path=Join-Path $Directory 'project-task-actions.json'
    if (-not [IO.File]::Exists($path)) { return @{} }
    $actions=ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($path)) -AsHashtable -Depth 32 -DateKind String
    if ($actions -isnot [Collections.IDictionary]) { throw 'E_PROJECT_ACTIONS: 本地任务操作记录不可读，未覆盖原文件。' }
    return $actions
}

# 读取期间可以保存。提交时逐项目重新核对配置，变过范围的结果不得写回新范围。
function Sync-AgendaRefreshScope($Result,$Original,$Current,$Latest) {
    $names=@($Original.name)+@($Current.name) | Where-Object { $_ } | Sort-Object -Unique -CaseSensitive
    $latestSnapshots=@(Get-AgendaProjectSnapshots $Latest)
    foreach ($name in $names) {
        $before=@($Original | Where-Object name -CEQ $name)[0]
        $after=@($Current | Where-Object name -CEQ $name)[0]
        if ($before -and $after -and (ConvertTo-Json $before -Depth 10 -Compress) -ceq (ConvertTo-Json $after -Depth 10 -Compress)) { continue }
        $Result.snapshots=@($Result.snapshots | Where-Object project -CNE $name)
        $Result.sources=@($Result.sources | Where-Object project -CNE $name)
        $Result.tasks=@($Result.tasks | Where-Object project -CNE $name)
        if (-not $after) { continue }
        $retained=Invoke-AgendaProjectRefresh -Bindings @($after) -Previous @{
            project_snapshots=@($latestSnapshots | Where-Object project -CEQ $name)
            project_tasks=@($Latest.project_tasks | Where-Object project -CEQ $name)
        } -RetainOnly
        $Result.snapshots+=@($retained.snapshots)
        $Result.sources+=@($retained.sources)
        $Result.tasks+=@($retained.tasks)
    }
}

function Get-AgendaProjectBindings([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return }
    $document = Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json -Depth 64 -DateKind String
    $entries = if ($document.PSObject.Properties['projects']) { @($document.projects) } else { @($document) }
    $names = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($entry in $entries) {
        if (-not $entry -or [string]::IsNullOrWhiteSpace($entry.name) -or -not $names.Add($entry.name)) { throw 'E_PROJECT_CONFIG: 项目名为空或重复' }
        $targets = @($entry.targets | Where-Object { $_ })
        if (-not $targets.Count) { throw 'E_PROJECT_CONFIG: 项目至少需要一个来源' }
        $account = if ($entry.account) { [string]$entry.account } else { [string]$targets[0].account }
        $ids = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        $normalized = @(foreach ($target in $targets) {
            $owner = if ($target.account) { [string]$target.account } else { $account }
            if (-not $account -or $owner -cne $account -or -not $target.chat -or -not $ids.Add($target.chat)) { throw 'E_PROJECT_CONFIG: 来源须为同一账号下不同会话' }
            if ($target.kind -notin 'group','direct','friend') { throw 'E_PROJECT_CONFIG: 来源须为群聊或私聊' }
            [pscustomobject]@{chat=[string]$target.chat; account=$account; configured_name=[string]$target.configured_name; kind=if ($target.kind -eq 'group') {'group'} else {'direct'}}
        })
        $start = [DateTimeOffset]::MinValue
        if (-not [DateTimeOffset]::TryParse([string]$entry.since,[ref]$start)) { throw 'E_PROJECT_CONFIG: 项目起始时间不合法' }
        [pscustomobject]@{name=[string]$entry.name; enabled=($entry.enabled -ne $false); account=$account; since=$start.ToString('o'); targets=$normalized}
    }
}

function Write-AgendaProjectBindings([string]$Path,[object[]]$Projects) {
    Write-AtomicFile $Path (ConvertTo-Json -InputObject @{schema_version=2;projects=@($Projects)} -Depth 12)
}

function Get-AgendaProjectSnapshots($Payload) {
    $snapshots = @($Payload.project_snapshots | Where-Object { $_ })
    if (-not $snapshots.Count -and $Payload.project_snapshot) { $snapshots = @($Payload.project_snapshot) }
    $snapshots
}

function Get-AgendaProjectScopeKey($Binding) {
    # 名称只用于展示。身份和起始时间才决定可沿用的证据范围。
    $parts = @($Binding.targets | ForEach-Object { "$($_.account)`t$($_.chat)" } | Sort-Object -CaseSensitive)
    "$(([DateTimeOffset]$Binding.since).ToUniversalTime().ToString('o'))`n$($parts -join "`n")"
}

function Get-AgendaScopedProjectPrior($Binding,$Snapshot,[object[]]$Tasks) {
    # 一次性资料的消息编号可能只在这次选择内有效，不能用作持续取样的身份线索。
    $rows = @($Tasks | Where-Object { $_.project -ceq $Binding.name -and $_.source_kind -ne 'selected' })
    if (-not $Snapshot) { return [pscustomobject]@{tasks=@();snapshot=$null} }
    $same = $false
    if ($Snapshot.targets) {
        $same = (Get-AgendaProjectScopeKey $Binding) -ceq (Get-AgendaProjectScopeKey $Snapshot)
    } else {
        # 旧快照没有稳定来源列表。只有全部旧来源与现有配置吻合才迁移。
        $oldNames = @($Snapshot.sources.name | Sort-Object -CaseSensitive -Unique)
        $newNames = @($Binding.targets.configured_name | Sort-Object -CaseSensitive -Unique)
        $same = ($oldNames.Count -eq $newNames.Count) -and ($oldNames -join "`t") -ceq ($newNames -join "`t") -and
            ([DateTimeOffset]$Snapshot.since -eq [DateTimeOffset]$Binding.since)
        foreach ($task in $rows) {
            foreach ($origin in @($task.origins)+@($task.work_notes)) {
                if (-not $origin) { continue }
                if (-not @($Binding.targets | Where-Object { $_.account -ceq $origin.account -and $_.chat -ceq $origin.conversation_id }).Count) { $same=$false }
            }
        }
    }
    if (-not $same -or -not $Snapshot.updated) {
        # 仅暂存不含原文的身份摘要。新范围首轮必须从新证据重建，且双向唯一才沿用 ID。
        $hints = if ($Snapshot.updated) {
            foreach ($row in $rows) {
                if ($row.account -ceq $Binding.account -and $row.id) {
                    [pscustomobject]@{id=$row.id;keys=@(Get-TrackingTaskKeys $row)}
                }
            }
        } else { $Snapshot.identity_hints }
        return [pscustomobject]@{tasks=@();snapshot=$null;identity_hints=@($hints | Where-Object { $_ })}
    }
    [pscustomobject]@{tasks=$rows;snapshot=$Snapshot}
}

function Set-AgendaProjectProperty($Object,[string]$Name,$Value) {
    if ($Object -is [Collections.IDictionary]) { $Object[$Name]=$Value }
    else { $Object | Add-Member -NotePropertyName $Name -NotePropertyValue $Value -Force }
}

function Update-AgendaProjectConfiguration($Payload,$Binding) {
    # 编辑配置只改变本项目；其他项目的读取结果和变化仍属于各自的最后一次运行。
    $snapshots=@(Get-AgendaProjectSnapshots $Payload)
    $old=@($snapshots | Where-Object project -CEQ $Binding.name) | Select-Object -First 1
    $scoped=Get-AgendaScopedProjectPrior $Binding $old @($Payload.project_tasks)
    $snapshot=$scoped.snapshot
    $unchanged=$snapshot -and ($snapshot.enabled -ne $false) -eq [bool]$Binding.enabled
    if (-not $snapshot) { $snapshot=[pscustomobject]@{project=$Binding.name;updated=$null;since=$Binding.since;sources=@();changes=$null} }
    if ($scoped.identity_hints) { Set-AgendaProjectProperty $snapshot 'identity_hints' $scoped.identity_hints }
    Set-AgendaProjectProperty $snapshot 'enabled' ([bool]$Binding.enabled)
    Set-AgendaProjectProperty $snapshot 'tracking_mode' 'continuous'
    Set-AgendaProjectProperty $snapshot 'targets' @($Binding.targets)
    if (-not $unchanged) {
        $state=if($Binding.enabled){'retained'}else{'paused'}
        Set-AgendaProjectProperty $snapshot 'refresh_state' $state
        Set-AgendaProjectProperty $snapshot 'changes_current' $false
        $projectSources=@(foreach($target in $Binding.targets) {
            [pscustomobject]@{project=$Binding.name;name=$target.configured_name;account=$target.account;conversation_id=$target.chat;kind=$target.kind
                state=if($Binding.enabled){'范围或配置已更新，等待下次读取'}else{'项目已暂停，沿用已有快照'}
                diagnostic_code=$null;read_completed=$false;refresh_state=$state;error=$null}
        })
    } else { $projectSources=@($Payload.project_sources | Where-Object project -CEQ $Binding.name) }
    $nextSnapshots=@(foreach($entry in $snapshots){if($entry.project -ceq $Binding.name){$snapshot}else{$entry}})
    if(-not $old){$nextSnapshots+=@($snapshot)}
    Set-AgendaProjectPayload $Payload ([pscustomobject]@{
        snapshots=$nextSnapshots
        tasks=@($Payload.project_tasks | Where-Object project -CNE $Binding.name)+@($scoped.tasks)
        sources=@($Payload.project_sources | Where-Object project -CNE $Binding.name)+$projectSources
    })
}

function Invoke-AgendaProjectRefresh([object[]]$Bindings,$Previous,[object[]]$OnlyNames,[switch]$ArchiveOnly,[switch]$RetainOnly,$Actions) {
    $snapshots = [Collections.Generic.List[object]]::new()
    $rows = [Collections.Generic.List[object]]::new()
    $sources = [Collections.Generic.List[object]]::new()
    $priorSnapshots = @(Get-AgendaProjectSnapshots $Previous)
    $allTasks = @($Previous.project_tasks | Where-Object { $_ -and $_.source_kind -ne 'selected' })
    $names = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($binding in @($Bindings)) {
        [void]$names.Add($binding.name)
        $old = @($priorSnapshots | Where-Object project -CEQ $binding.name) | Select-Object -First 1
        $scoped = Get-AgendaScopedProjectPrior $binding $old $allTasks
        $snapshot = $scoped.snapshot
        if ($scoped.identity_hints) {
            $snapshot=[pscustomobject]@{project=$binding.name;updated=$null;since=$binding.since;sources=@();changes=$null;identity_hints=$scoped.identity_hints}
        }
        $tasks = @($scoped.tasks)
        $runState = if (-not $binding.enabled) {'paused'} elseif ($RetainOnly -or ($OnlyNames.Count -and $binding.name -cnotin $OnlyNames)) {'retained'} else {'updated'}
        $errorText = $null
        $attemptSources = @()
        if ($runState -eq 'updated') {
            try {
                $result = Read-AgendaProjectSnapshot $binding -ArchiveOnly:$ArchiveOnly
                $attemptSources = @($result.snapshot.sources)
                if ($result.PSObject.Properties['success'] -and -not $result.success) { throw '项目来源尚未读完，本轮沿用已核实快照' }
                Set-AgendaProjectProperty $result.snapshot 'targets' @($binding.targets)
                Set-AgendaProjectProperty $result.snapshot 'enabled' ([bool]$binding.enabled)
                $merged = Merge-ProjectTrackingSnapshot -Tasks @($result.tasks) -PreviousTasks $tasks -PreviousSnapshot $snapshot -Snapshot $result.snapshot -Actions $Actions
                $tasks = @($merged.tasks)
                $snapshot = $merged.snapshot
                if ($ArchiveOnly) { $runState='archive' }
            } catch {
                $runState='failed'
                $errorText=$_.Exception.Message
            }
        }
        if (-not $snapshot) { $snapshot=[pscustomobject]@{project=$binding.name;updated=$null;since=$binding.since;sources=@();changes=$null} }
        $oldSources=@($old.attempt_sources)+@($old.sources)
        foreach ($attempt in $attemptSources) {
            $previousSource=$oldSources | Where-Object { $_.account -ceq $attempt.account -and $_.conversation_id -ceq $attempt.conversation_id } | Select-Object -First 1
            $read=if ($attempt.read_completed) { $now.ToString('o') } else { $previousSource.last_read_at }
            $fresh=if ($attempt.read_completed -and $attempt.state -eq '已读取') { $read } else { $previousSource.last_fresh_at }
            Set-AgendaProjectProperty $attempt 'last_read_at' $read
            Set-AgendaProjectProperty $attempt 'last_fresh_at' $fresh
        }
        Set-AgendaProjectProperty $snapshot 'enabled' ([bool]$binding.enabled)
        Set-AgendaProjectProperty $snapshot 'tracking_mode' 'continuous'
        Set-AgendaProjectProperty $snapshot 'targets' @($binding.targets)
        Set-AgendaProjectProperty $snapshot 'refresh_state' $runState
        if ($runState -in 'updated','archive','failed') {
            Set-AgendaProjectProperty $snapshot 'attempted_at' $now.ToString('o')
            Set-AgendaProjectProperty $snapshot 'error' $errorText
            Set-AgendaProjectProperty $snapshot 'attempt_sources' $attemptSources
        }
        # 失败不是“无变化”；旧 changes 仍留在旧 updated 下，并显式标明不是本轮比较。
        Set-AgendaProjectProperty $snapshot 'changes_current' ($runState -in 'updated','archive')
        $snapshots.Add($snapshot)
        foreach ($task in $tasks) { $rows.Add($task) }
        if ($runState -in 'updated','archive' -or ($runState -eq 'failed' -and $attemptSources.Count)) {
            $runSources=if($runState -eq 'failed'){$attemptSources}else{@($snapshot.sources)}
            foreach ($source in @($runSources)) {
                Set-AgendaProjectProperty $source 'project' $binding.name
                Set-AgendaProjectProperty $source 'refresh_state' $runState
                if($runState -eq 'failed') { Set-AgendaProjectProperty $source 'error' $errorText }
                $sources.Add($source)
            }
        } else {
            foreach ($target in $binding.targets) {
                $previousSource=$oldSources | Where-Object { $_.account -ceq $target.account -and $_.conversation_id -ceq $target.chat } | Select-Object -First 1
                $sources.Add([pscustomobject]@{project=$binding.name;name=$target.configured_name;account=$target.account;conversation_id=$target.chat;kind=$target.kind
                    last_read_at=$previousSource.last_read_at;last_fresh_at=$previousSource.last_fresh_at
                    state=switch($runState){'paused' {'项目已暂停，沿用已有快照'} 'failed' {'项目读取失败，沿用已有快照'} default {'本轮未读取，沿用已有快照'}}
                    diagnostic_code=if($runState -eq 'failed'){'PROJECT_READ_FAILED'};read_completed=$false;refresh_state=$runState;error=$errorText})
            }
        }
    }
    foreach ($snapshot in $priorSnapshots) {
        if (-not $snapshot -or $names.Contains($snapshot.project)) { continue }
        Set-AgendaProjectProperty $snapshot 'enabled' $false
        Set-AgendaProjectProperty $snapshot 'tracking_mode' 'snapshot'
        Set-AgendaProjectProperty $snapshot 'refresh_state' 'retained'
        Set-AgendaProjectProperty $snapshot 'changes_current' $false
        $snapshots.Add($snapshot)
        foreach ($task in @($allTasks | Where-Object project -CEQ $snapshot.project)) { $rows.Add($task) }
    }
    [pscustomobject]@{snapshots=@($snapshots.ToArray());tasks=@($rows.ToArray());sources=@($sources.ToArray())}
}

function Set-AgendaProjectPayload($Payload,$Result) {
    Set-AgendaProjectProperty $Payload 'project_snapshots' @($Result.snapshots)
    Set-AgendaProjectProperty $Payload 'project_snapshot' (@($Result.snapshots) | Select-Object -First 1)
    Set-AgendaProjectProperty $Payload 'project_tasks' @($Result.tasks)
    Set-AgendaProjectProperty $Payload 'project_sources' @($Result.sources)
}
