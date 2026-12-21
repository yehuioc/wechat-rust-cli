[CmdletBinding()]
param(
    [string[]]$Watch, [switch]$UseArchive,
    [string]$ProjectName, [string[]]$ProjectGroups, [string]$ProjectContact,
    [DateTimeOffset]$ProjectSince, [switch]$SubscribeProject, [switch]$ProjectOnly,
    [string]$AgendaDirectory, [string]$CliPath,
    [ValidateSet('list','bind','unbind')][string]$InterviewAction, [string]$Account, [string]$ChatId
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
. (Join-Path $PSScriptRoot 'agenda-cli-read.ps1')
. (Join-Path $PSScriptRoot 'project-tasks.ps1')
. (Join-Path $PSScriptRoot 'agenda-interviews.ps1')
. (Join-Path $PSScriptRoot 'project-agenda-source.ps1')
. (Join-Path $PSScriptRoot 'project-tracking-store.ps1')
. (Join-Path $PSScriptRoot 'project-changes.ps1')

$project = Split-Path -Parent $PSScriptRoot
$cli = if ($CliPath) { $CliPath } else { Join-Path $project 'target\x86_64-pc-windows-msvc\release\wechat-cli.exe' }
$root = if ($AgendaDirectory) { $AgendaDirectory } else { Join-Path $project 'data\agenda' }
$subscriptions = Join-Path $root 'subscriptions.json'
$agendaPath = Join-Path $root 'agenda.json'
$utf8 = [Text.UTF8Encoding]::new($false)
$now = [DateTimeOffset]::UtcNow.ToOffset($agendaChina)
$since = [DateTimeOffset]::new($now.Date.AddDays(-21),$agendaChina)
$today = $now.ToString('yyyy-MM-dd')
$horizon = $now.AddDays(90).ToString('yyyy-MM-dd')
$recent = $now.AddDays(-7).ToUnixTimeMilliseconds()

function Write-AtomicFile([string]$Destination, [string]$Contents) {
    Write-AgendaCheckedFile $Destination $Contents
}

function Get-AgendaHtml($Payload) {
    $template=[IO.File]::ReadAllText((Join-Path $PSScriptRoot 'agenda.html'),$utf8)
    $view=[ordered]@{updated=$Payload.updated;today=$Payload.today;sources=$Payload.sources;events=$Payload.events}
    $viewJson=ConvertTo-Json -InputObject $view -Depth 18 -Compress
    $template.Replace('/* AGENDA_DATA */',$viewJson.Replace('<','\u003c'))
}

function Publish-AgendaSnapshot($Payload,$Result) {
    $writeLock=Enter-AgendaWriteLock $root
    try {
        $current=@(Get-AgendaProjectBindings $bindingPath)
        $latest=if (Test-Path -LiteralPath $agendaPath -PathType Leaf) {
            ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($agendaPath)) -Depth 64 -DateKind String
        }
        if ((ConvertTo-Json -InputObject $originalBindings -Depth 12 -Compress) -cne (ConvertTo-Json -InputObject $current -Depth 12 -Compress)) {
            if ($SubscribeProject) { throw 'E_PROJECT_CHANGED: 取样期间项目配置已更新，未覆盖新选择。请核对后重试。' }
            Sync-AgendaRefreshScope $Result $originalBindings $current $latest
        }
        Set-AgendaProjectPayload $Payload $Result
        if ($SubscribeProject) { $current=$bindings }
        Update-AgendaPersonalView $Payload (Read-AgendaActions $root) $now -Previous $latest -Bindings $current
        $Result.tasks=@($Payload.project_tasks)
        Write-AtomicFile $agendaPath (ConvertTo-Json -InputObject $Payload -Depth 64 -Compress)
        if ($SubscribeProject) { Write-AgendaProjectBindings $bindingPath $bindings }
    } finally { $writeLock.Dispose() }
}

function Read-AgendaSourceState($Target, [switch]$ArchiveOnly) {
    $result = [pscustomobject]@{state='仅使用已有归档'; code=$null; read_completed=$false; read_evidence=$null; read_diagnostic=$null}
    if ($ArchiveOnly) { return $result }
    for ($attempt=0; $attempt -lt 2; $attempt++) {
        try { $historyReply=Invoke-AgendaCliRead $cli @('history','--account',$Target.account,'--chat',$Target.chat) }
        catch {
            $result.state='同步命令未能执行，使用已有归档'
            $result.code='E_AGENDA_HISTORY_PROCESS'
            $result.read_diagnostic=@{stage='history';code=$result.code;exception_type=$_.Exception.GetType().FullName}
            return $result
        }
        $exitCode = $historyReply.exit_code
        $reply=if($exitCode -ne 0 -and $historyReply.stderr){$historyReply.stderr}else{$historyReply.stdout}
        $outcome = try { $reply | ConvertFrom-Json -Depth 64 -DateKind String -ErrorAction Stop } catch { $null }
        if(-not $outcome) {
            $result.state='同步返回值无法核对，使用已有归档'
            $result.code='E_AGENDA_HISTORY_JSON'
            $result.read_diagnostic=@{stage='history';code=$result.code;exit_code=$exitCode;stdout_present=[bool]$historyReply.stdout;stderr_present=[bool]$historyReply.stderr}
            return $result
        }
        $code = if ($exitCode -ne 0) { $outcome.code }
        $result.code = $code
        # Only this terminal core/history diagnostic follows a completed source
        # traversal. An old checkpoint or a matching word in an error is not proof.
        $endedWithCoverageGap = $code -eq 'E_HISTORY_INCOMPLETE' -and
            $outcome.module -eq 'core' -and $outcome.stage -eq 'history'
        if ($exitCode -eq 0 -or $endedWithCoverageGap) {
            $result.state = '读取已结束，覆盖结果未核实'
            try { $coverageReply=Invoke-AgendaCliRead $cli @('coverage','--account',$Target.account,'--chat',$Target.chat) }
            catch {
                $result.state='读取已结束，覆盖命令未能执行'
                $result.read_diagnostic=@{stage='coverage';code='E_AGENDA_COVERAGE_PROCESS';exception_type=$_.Exception.GetType().FullName}
                return $result
            }
            if ($coverageReply.exit_code -ne 0) {
                $diagnostic=try{$coverageReply.stderr | ConvertFrom-Json -ErrorAction Stop}catch{$null}
                $result.state='读取已结束，覆盖命令失败'
                $result.read_diagnostic=@{stage='coverage';code='E_AGENDA_COVERAGE_EXIT';exit_code=$coverageReply.exit_code;cli_code=$diagnostic.code}
                return $result
            }
            $coverage = try { $coverageReply.stdout | ConvertFrom-Json -Depth 64 -DateKind String -ErrorAction Stop } catch { $null }
            if(-not $coverage.history.coverage) {
                $result.state='读取已结束，覆盖返回值无法解析'
                $result.read_diagnostic=@{stage='coverage';code='E_AGENDA_COVERAGE_JSON';exit_code=$coverageReply.exit_code;stdout_present=[bool]$coverageReply.stdout;stderr_present=[bool]$coverageReply.stderr}
                return $result
            }
            $history = $coverage.history
            $incremental = $coverage.incremental
            $gaps = @(@($history.coverage.gaps) + @($incremental.coverage.gaps) | Where-Object { $_ } | Sort-Object -Unique)
            $result.read_evidence = [pscustomobject]@{
                history_traversed_end = $history.traversed_end -eq $true
                incremental_traversed_end = $incremental.traversed_end -eq $true
                newest_archived_timestamp_ms = @($history.coverage.newest_timestamp_ms,$incremental.coverage.newest_timestamp_ms | Where-Object { $null -ne $_ } | Measure-Object -Maximum).Maximum
                gaps = $gaps
            }
            $tailRead = $history.traversed_end -eq $true -and $history.coverage.reached_end -eq $true -and
                (-not $incremental.cursor -or ($incremental.traversed_end -eq $true -and $incremental.coverage.reached_end -eq $true))
            if (-not $tailRead) { return $result }
            # These two boundaries do not assert missing decoded messages in the
            # current local snapshot. All other gaps still withhold freshness.
            $messageGaps = @($gaps | Where-Object { $_ -notmatch '^SOURCE_(CLIENT_LOAD_UNVERIFIED|CAPTURE_NONATOMIC)(:|$)' })
            if ($messageGaps.Count) {
                $result.state = '读取已结束，消息覆盖仍有缺口'
                return $result
            }
            $result.read_completed = $true
            $result.state = if ($exitCode -eq 0 -and $history.complete -eq $true -and $gaps.Count -eq 0) { '已读取' }
                else { '本机可读记录已更新，完整范围未验证' }
            return $result
        }
        if ($attempt -eq 0 -and $code -in 'SOURCE_CHANGED','E_INSTANCE_RUNNING','SOURCE_CACHE_IN_USE') {
            Start-Sleep -Seconds 2
            continue
        }
        $result.state = '同步失败，使用已有归档'
        return $result
    }
}

function Read-MessageNotices($Target,$Message) {
    $stamp = if ($null -ne $Message.timestamp_ms) {
        [DateTimeOffset]::FromUnixTimeMilliseconds($Message.timestamp_ms).ToOffset($agendaChina)
    }
    $origin = @{
        account=$Target.account; conversation_id=$Target.chat; group=$Target.configured_name
        message_id=$Message.id; timestamp_ms=$Message.timestamp_ms
        nested_path=''; forward_id=$null
        sent_at=if ($stamp) { $stamp.ToString('yyyy-MM-dd HH:mm zzz') }
        outer_sender_id=$Message.sender_id; outer_sender_name=$Message.sender_name
        outer_direction=$Message.direction; source_sender_name=$Message.sender_name
    }
    if ($Message.kind -eq 'forwarded') {
        Read-AgendaForward $Message.forwarded $origin
    } elseif ($Message.text -and $stamp) {
        Read-AgendaNotice $Message.text $stamp $origin $Message.quote.text
    }
}

function Read-LegacyNotices($Previous,$Target) {
    foreach ($entry in @($Previous.events | Where-Object group -CEQ $Target.configured_name)) {
        $when = [DateTimeOffset]::MinValue
        $sent = if ([DateTimeOffset]::TryParse($entry.sent_at,[ref]$when)) { $when.ToUnixTimeMilliseconds() }
        $key = ((Get-AgendaSubject $entry.title) -replace '[^\p{L}\p{N}]','').ToLowerInvariant()
        [pscustomobject]@{
            id=Get-AgendaKey @($Target.account,$Target.chat,$entry.message_id,$entry.date,$entry.time,$entry.title)
            key=$key; nested_path=''; ordinal=0; title=$entry.title
            date=$entry.date; time=$entry.time; category=$entry.category; action='announce'
            end_date=$entry.end_date; end_time=$entry.end_time; location=$entry.location
            phase=$entry.phase; conditions=$entry.conditions
            old_date=$null; old_time=$null; group=$Target.configured_name; message_id=$entry.message_id
            sent_at=$entry.sent_at; timestamp_ms=$sent; account=$Target.account; conversation_id=$Target.chat
            forward_id=$null; excerpt=$entry.source; outer_timestamp_ms=$sent
        }
    }
}

function Select-AgendaNotices([object[]]$Notices) {
    # 先找仍相关的主题，再保留同一来源内的整段修订。单独筛掉早期改期或无日期取消会让原安排重现。
    $cutoff=$since.ToUnixTimeMilliseconds()
    $newest = @($Notices | Where-Object {
        $_.outer_timestamp_ms -ge $cutoff -or $_.date -ge $today -or $_.end_date -ge $today -or
        $_.old_date -ge $today -or $_.old_end_date -ge $today
    })
    $keys = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($item in $newest) { [void]$keys.Add($item.key) }
    $Notices | Where-Object { $keys.Contains($_.key) }
}

if ($InterviewAction -or $PSBoundParameters.ContainsKey('Account') -or $PSBoundParameters.ContainsKey('ChatId')) {
    if (-not $InterviewAction -or ($InterviewAction -eq 'list' -and $PSBoundParameters.ContainsKey('ChatId')) -or
        @($PSBoundParameters.Keys | Where-Object { $_ -in 'Watch','UseArchive','ProjectName','ProjectGroups','ProjectContact','ProjectSince','SubscribeProject','ProjectOnly' }).Count) {
        throw 'E_INTERVIEW_INPUT: 请单独使用 InterviewAction 管理面试订阅，不同时触发其他读取。'
    }
    Invoke-InterviewSubscription $InterviewAction $Account $ChatId $root $cli | ConvertTo-Json -Depth 8 -Compress
    return
}
if (-not (Test-Path -LiteralPath $cli -PathType Leaf)) { throw '无法找到微信正式程序' }
[void][IO.Directory]::CreateDirectory($root)
$lock=Enter-AgendaWriteLock $root 30 'refresh-run.lock'
try {
    $bindingPath = Join-Path $root 'project-sources.json'
    $readLock=Enter-AgendaWriteLock $root
    try {
        $originalBindings = @(Get-AgendaProjectBindings $bindingPath)
        $bindings = $originalBindings
        $previous = if (Test-Path -LiteralPath $agendaPath -PathType Leaf) {
            Get-Content -LiteralPath $agendaPath -Raw | ConvertFrom-Json -Depth 64 -DateKind String
        }
        $actions=Read-AgendaActions $root
    } finally { $readLock.Dispose() }
    $existingSubscription = $null
    $binding = $null
    if ($ProjectName -or $ProjectGroups -or $ProjectContact -or $SubscribeProject -or $PSBoundParameters.ContainsKey('ProjectSince')) {
        if (-not $ProjectName -or -not $ProjectGroups) { throw '请同时指定项目名、项目群准确名称；私聊可选' }
        $start = if ($PSBoundParameters.ContainsKey('ProjectSince')) { $ProjectSince } else { $now.Date.AddDays(-42).ToString('yyyy-MM-dd') + 'T00:00:00+08:00' }
        $binding = Resolve-AgendaProjectSources $ProjectName $ProjectGroups $ProjectContact ([DateTimeOffset]$start)
    }
    $explicitNames = @()
    if ($binding) {
        $existingSubscription = @($bindings | Where-Object name -CEQ $binding.name) | Select-Object -First 1
        $bindings = @($bindings | Where-Object name -CNE $binding.name)+@($binding)
        $explicitNames = @($binding.name)
    }
    if ($ProjectOnly) {
        if (-not $bindings.Count -or $Watch) { throw '仅刷新项目时需要项目来源，不能同时更换班群' }
        $payload = if ($previous) { $previous } else { @{updated=$now.ToString('yyyy-MM-dd HH:mm'); today=$today; events=@(); sources=@(); source_cache=@()} }
        $result = Invoke-AgendaProjectRefresh -Bindings $bindings -Previous $previous -OnlyNames $explicitNames -ArchiveOnly:$UseArchive -Actions $actions
        if ($binding -and -not $SubscribeProject) {
            $one = @($result.snapshots | Where-Object project -CEQ $binding.name)[0]
            Set-AgendaProjectProperty $one 'enabled' ([bool]($existingSubscription -and $existingSubscription.enabled))
            Set-AgendaProjectProperty $one 'tracking_mode' $(if ($existingSubscription) {'continuous'} else {'snapshot'})
        }
        Publish-AgendaSnapshot $payload $result
        [pscustomobject]@{sources=@($result.sources);project_tasks=$result.tasks.Count; project_snapshots=@($result.snapshots);project_snapshot=$payload.project_snapshot} | ConvertTo-Json -Depth 16 -Compress
        return
    }
    if ($Watch) {
        $listReply=Invoke-AgendaCliRead $cli @('list','--cached')
        if ($listReply.exit_code -ne 0) { throw '无法读取本地会话名单' }
        $list=$listReply.stdout | ConvertFrom-Json
        $targets = @(foreach ($name in $Watch) {
            $found = @($list | ForEach-Object { $_.conversation } | Where-Object { $_.display_name -ceq $name -and $_.identity_verified -is [bool] -and $_.identity_verified -and $_.id -and $_.account_id })
            if ($found.Count -ne 1) { throw "会话名没有唯一核实结果：$name" }
            if ($found[0].kind -ne 'group') { throw 'E_INTERVIEW_INPUT: Watch 仅配置班群，招聘私聊请按账号和会话标识单独绑定。' }
            [pscustomobject]@{configured_name=$name; account=$found[0].account_id; chat=$found[0].id; kind='group'}
        })
        if (@($targets | ForEach-Object { Get-AgendaKey @($_.account,$_.chat) } | Sort-Object -Unique).Count -ne $targets.Count) { throw '不能重复订阅同一会话' }
        Write-AtomicFile $subscriptions (ConvertTo-Json -InputObject $targets -Depth 6)
    } else {
        $targets = if (Test-Path -LiteralPath $subscriptions -PathType Leaf) { @(Get-Content -LiteralPath $subscriptions -Raw | ConvertFrom-Json) } else { @() }
    }
    # 班群配置仍供本人指令的班级范围核对。不能把项目私聊或旧名单里未单独授权的私聊当作面试来源。
    $groups=@($targets | Where-Object { $_ -and (-not $_.kind -or $_.kind -eq 'group') })
    $interviews=@()
    $roster=$null
    $interviewError=$null
    try {
        $interviews=@(Get-AgendaInterviewBindings (Join-Path $root 'interview-subscriptions.json'))
        if ($interviews.Count -and @($groups | Where-Object account -CNE $interviews[0].account).Count) {
            $interviews=@()
            $interviewError='面试订阅与当前班群账号不符，未读取或展示该私聊。'
        } elseif ($interviews.Count) { $roster=@(Read-InterviewRoster $cli) }
    } catch { $interviewError='面试名单或身份未核实，本轮未读取招聘私聊。' }
    $targets=@($groups)+@($interviews)
    if ($targets.Count -eq 0 -and -not $bindings.Count -and -not $previous) { throw '请先指定班群、面试私聊或项目来源' }
    $sources = [Collections.Generic.List[object]]::new()
    if ($interviewError -and -not $interviews.Count) {
        $sources.Add([pscustomobject]@{name='面试订阅';state=$interviewError;diagnostic_code='E_INTERVIEW_CONFIG';read_completed=$false})
    }
    $cache = [Collections.Generic.List[object]]::new()
    $byGroup = [Collections.Generic.List[object]]::new()
    foreach ($target in $targets) {
        $isInterview=$target.kind -eq 'direct'
        $old = @($previous.source_cache | Where-Object { $_.account -ceq $target.account -and $_.conversation_id -ceq $target.chat -and ($_.scope -eq 'interview') -eq $isInterview }) | Select-Object -First 1
        $source = [ordered]@{ name=$target.configured_name; account=$target.account; conversation_id=$target.chat; state='读取失败'; last_fresh_at=$old.last_fresh_at; last_read_at=$old.last_read_at; read_completed=$false; read_evidence=$null; records=0; candidates=0 }
        if ($isInterview) { $source.scope='interview' }
        $notices = if ($old) { @($old.notices) } elseif (-not $isInterview -and $previous -and -not $previous.source_cache) { @(Read-LegacyNotices $previous $target) }
        try {
            if ($isInterview) {
                if ($interviewError) {
                    throw 'E_INTERVIEW_ACCOUNT: 面试名单与当前日程账号未核实，本轮未读取。'
                }
                $target=Get-VerifiedInterviewPeer $roster $target.account $target.chat
                $source.name=$target.configured_name
            }
            $sync = Read-AgendaSourceState $target -ArchiveOnly:$UseArchive
            $source.state = $sync.state
            $source.diagnostic_code = $sync.code
            $source.read_evidence = $sync.read_evidence
            $source.read_diagnostic = $sync.read_diagnostic
            if (-not $UseArchive -and -not $sync.read_completed -and $old) {
                throw '本轮来源未读完，保留上一次日程'
            }
            $readSince=$since
            if ($isInterview) {
                # 已约定的面试可能早于常规回查窗口，保留原提议才能判断后续改约和取消。
                foreach ($prior in $notices) {
                    if ($prior.action -eq 'interview' -and $prior.status -eq 'active' -and $prior.date -ge $today -and $prior.timestamp_ms -lt $readSince.ToUnixTimeMilliseconds()) {
                        $readSince=[DateTimeOffset]::FromUnixTimeMilliseconds($prior.timestamp_ms)
                    }
                }
            }
            $history = @(& (Join-Path $PSScriptRoot 'export-chat.ps1') -Account $target.account -ConversationId $target.chat -Since $readSince -RecordsOnly)
            $fresh = @(
                if ($isInterview) { Read-AgendaInterviews $target $history }
                else { foreach ($message in $history) { Read-MessageNotices $target $message } }
            )
            $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
            foreach ($message in $history) { [void]$seen.Add($message.id) }
            $notices = @($notices | Where-Object { -not $seen.Contains($_.message_id) }) + $fresh
            $source.records = $history.Count
            $source.read_completed = $sync.read_completed
            $readAt = [DateTimeOffset]::UtcNow.ToOffset($agendaChina).ToString('o')
            if ($source.read_completed) { $source.last_read_at = $readAt }
            if ($source.state -eq '已读取') { $source.last_fresh_at = $readAt }
        } catch {
            $source.state = '读取失败，沿用上次日程'
            $source.error = $_.Exception.Message
        }
        $notices = @(Select-AgendaNotices @($notices))
        $source.candidates = $notices.Count
        $sources.Add([pscustomobject]$source)
        $savedCache=[pscustomobject]@{
            account=$target.account; conversation_id=$target.chat
            last_fresh_at=$source.last_fresh_at; last_read_at=$source.last_read_at; notices=$notices
        }
        if ($isInterview) { $savedCache | Add-Member scope 'interview' }
        $cache.Add($savedCache)
        foreach ($event in (Resolve-AgendaNotices $notices $today $horizon $recent)) { $byGroup.Add($event) }
    }
    if (-not $previous -and -not $bindings.Count -and @($sources | Where-Object { $_.state -like '读取失败*' }).Count -eq $sources.Count) {
        throw '所有订阅会话读取失败，尚无可用日程'
    }
    $events = @(if ($targets.Count) { Merge-AgendaEvents @($byGroup.ToArray()) } else { $previous.events | Where-Object { $_ -and -not $_.interview } })
    $events = @($events | Where-Object { -not (Test-AgendaEventExpired $_ $now) })
    if (-not $targets.Count -and $previous) {
        foreach ($oldSource in @($previous.sources | Where-Object { $_ -and $_.scope -ne 'interview' })) { $sources.Add($oldSource) }
        foreach ($oldCache in @($previous.source_cache | Where-Object { $_ -and $_.scope -ne 'interview' })) { $cache.Add($oldCache) }
    }
    $projectResult = Invoke-AgendaProjectRefresh -Bindings $bindings -Previous $previous -OnlyNames $explicitNames -ArchiveOnly:$UseArchive -Actions $actions
    if ($binding -and -not $SubscribeProject) {
        $one = @($projectResult.snapshots | Where-Object project -CEQ $binding.name)[0]
        Set-AgendaProjectProperty $one 'enabled' ([bool]($existingSubscription -and $existingSubscription.enabled))
        Set-AgendaProjectProperty $one 'tracking_mode' $(if ($existingSubscription) {'continuous'} else {'snapshot'})
    }
    $payload = [ordered]@{
        updated = $now.ToString('yyyy-MM-dd HH:mm'); today=$today
        sources = @($sources.ToArray()); events=$events
        source_cache = @($cache.ToArray())
    }
    $html=Get-AgendaHtml $payload
    Publish-AgendaSnapshot $payload $projectResult
    Write-AtomicFile (Join-Path $root '日程.html') $html
    [pscustomobject]@{output=(Join-Path $root '日程.html');events=$events.Count;sources=@($payload.sources)+@($projectResult.sources); project_tasks=$projectResult.tasks.Count; project_snapshot=$payload.project_snapshot;project_snapshots=@($projectResult.snapshots);briefing_period=$payload.briefing.period;briefing_date=$payload.briefing.date} | ConvertTo-Json -Depth 16 -Compress
} finally {
    $lock.Dispose()
}
