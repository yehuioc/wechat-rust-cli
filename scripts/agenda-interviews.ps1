# 仅由 update-agenda 对单独订阅的私聊调用。项目私聊不会自动加入面试日程。
function Get-AgendaInterviewBindings([string]$Path) {
    if (-not [IO.File]::Exists($Path)) { return }
    $doc=ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($Path)) -DateKind String -Depth 8
    if ($doc.schema_version -ne 1 -or $doc.interviews -isnot [array]) { throw 'E_INTERVIEW_CONFIG: 面试订阅格式错误。' }
    $chats=[Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($target in $doc.interviews) {
        if ($target.kind -cne 'direct' -or $target.account -isnot [string] -or [string]::IsNullOrWhiteSpace($target.account) -or
            $target.account -cne $doc.interviews[0].account -or $target.chat -isnot [string] -or
            [string]::IsNullOrWhiteSpace($target.chat) -or -not $chats.Add($target.chat)) {
            throw 'E_INTERVIEW_CONFIG: 面试订阅须为同一账号下不同的私聊。'
        }
        $target
    }
}

function Read-InterviewRoster($Cli) {
    $reply=Invoke-AgendaCliRead $Cli @('list','--cached')
    if ($reply.exit_code -ne 0) { throw 'E_INTERVIEW_ROSTER: 无法读取本机会话名单。' }
    (ConvertFrom-Json -InputObject $reply.stdout -DateKind String).conversation
}

function Get-VerifiedInterviewPeer($Roster,[string]$Account,[string]$ChatId) {
    $matches=@($Roster | Where-Object { $_.account_id -ceq $Account -and $_.id -ceq $ChatId })
    if ($matches.Count -ne 1 -or $matches[0].kind -cnotin 'friend','direct' -or
        $matches[0].identity_verified -isnot [bool] -or -not $matches[0].identity_verified) {
        throw 'E_INTERVIEW_IDENTITY: 请选择同一账号下身份已经唯一核实的招聘私聊。'
    }
    [pscustomobject]@{account=$Account;chat=$ChatId;kind='direct'
        configured_name=if ($matches[0].display_name) { $matches[0].display_name } else { $ChatId }}
}

function Clear-InterviewView($Payload,[string]$Account,[string]$ChatId) {
    # 只移出这次订阅的日程展示和派生缓存，保留原始归档、项目来源及班群安排。
    $removed=@($Payload.events | Where-Object {
        $_.interview -and $_.origins.Count -and $_.origins[0].account -ceq $Account -and $_.origins[0].conversation_id -ceq $ChatId
    })
    $cache=@($Payload.source_cache | Where-Object {
        $_.scope -ceq 'interview' -and $_.account -ceq $Account -and $_.conversation_id -ceq $ChatId
    })
    if (-not $removed.Count -and -not $cache.Count) { return $false }
    $ids=@($removed.id)+@($cache.notices.id)
    $Payload.events=@($Payload.events | Where-Object { $_ -and $_.id -cnotin $ids })
    foreach ($field in 'sources','source_cache') {
        if ($Payload.PSObject.Properties[$field]) {
            $Payload.$field=@($Payload.$field | Where-Object {
                $_ -and ($_.scope -cne 'interview' -or $_.account -cne $Account -or $_.conversation_id -cne $ChatId)
            })
        }
    }
    if ($Payload.briefing) {
        foreach ($field in 'events_today','events_tomorrow','events_review') {
            Set-TrackingField $Payload.briefing $field @($Payload.briefing.$field | Where-Object { $_ -and $_ -cnotin $ids })
        }
        Set-TrackingField $Payload.briefing 'event_changes' @($Payload.briefing.event_changes | Where-Object { $_ -and $_.event_id -cnotin $ids })
    }
    $true
}

function Invoke-InterviewSubscription([string]$Action,[string]$Account,[string]$ChatId,[string]$Root,$Cli) {
    $path=Join-Path $Root 'interview-subscriptions.json'
    if ($Action -eq 'list') {
        $targets=@(Get-AgendaInterviewBindings $path | Where-Object { -not $Account -or $_.account -ceq $Account })
        return [pscustomobject]@{action=$Action;interviews=$targets;changed=$false}
    }
    if ([string]::IsNullOrWhiteSpace($Account) -or [string]::IsNullOrWhiteSpace($ChatId)) {
        throw 'E_INTERVIEW_INPUT: 绑定或解除面试私聊请同时指定 Account 和 ChatId。'
    }
    if ($Action -eq 'bind') { $peer=Get-VerifiedInterviewPeer @(Read-InterviewRoster $Cli) $Account $ChatId }
    [void][IO.Directory]::CreateDirectory($Root)
    # 解除前等待已在途的读取发布，避免旧读取在解除后把私聊重新写进快照。
    $runLock=if ($Action -eq 'unbind') { Enter-AgendaWriteLock $Root 30 'refresh-run.lock' }
    try {
        $writeLock=Enter-AgendaWriteLock $Root
        try {
            $targets=@(Get-AgendaInterviewBindings $path)
            if ($targets.Count -and $targets[0].account -cne $Account) {
                throw 'E_INTERVIEW_ACCOUNT: 当前账号与已保存的面试订阅不符。'
            }
            $existing=@($targets | Where-Object { $_.account -ceq $Account -and $_.chat -ceq $ChatId })
            $changed=$false
            if ($Action -eq 'bind') {
                $classes=Join-Path $Root 'subscriptions.json'
                $groups=if ([IO.File]::Exists($classes)) { ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($classes)) }
                if (@($groups | Where-Object { $_ -and $_.account -cne $Account }).Count) {
                    throw 'E_INTERVIEW_ACCOUNT: 请使用已有日程订阅的账号。'
                }
                if (-not $existing.Count) { $targets+=@($peer); $changed=$true }
            } elseif ($existing.Count) {
                $targets=@($targets | Where-Object { $_.chat -cne $ChatId })
                $changed=$true
            }
            if ($changed) {
                Write-AgendaCheckedFile $path (ConvertTo-Json -InputObject @{schema_version=1;interviews=$targets} -Depth 8 -Compress)
            }
            # 先停止继续读取。展示文件损坏、占用等情况不得阻止解除；恢复后重复解除即可清理该来源。
            $snapshotPath=Join-Path $Root 'agenda.json'
            if ($Action -eq 'unbind' -and [IO.File]::Exists($snapshotPath)) {
                try {
                    $snapshot=ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($snapshotPath)) -DateKind String -Depth 64
                    if (Clear-InterviewView $snapshot $Account $ChatId) {
                        $htmlPath=Join-Path $Root '日程.html'
                        if ([IO.File]::Exists($htmlPath)) { Write-AgendaCheckedFile $htmlPath (Get-AgendaHtml $snapshot) }
                        Write-AgendaCheckedFile $snapshotPath (ConvertTo-Json -InputObject $snapshot -Depth 64 -Compress)
                    }
                } catch { throw 'E_INTERVIEW_UNBOUND_VIEW: 已停止面试监控，旧日程未清理。请修复日程文件后重试解除。' }
            }
            $visible=@(Get-AgendaInterviewBindings $path | Where-Object account -CEQ $Account)
            [pscustomobject]@{action=$Action;interviews=$visible;changed=$changed}
        } finally { $writeLock.Dispose() }
    } finally { if ($runLock) { $runLock.Dispose() } }
}

function Get-InterviewCompany([string]$Text) {
    if ($Text -match '(?:^|[，。；,;\s])(?:公司名称|公司|单位)\s*[:：]\s*(?<name>[\p{L}\p{N}·_-]{2,40})') { return $Matches.name }
    if ($Text -match '(?:^|[，。；,;\s：:]|这里是|我们是|我是|来自)(?<name>[\p{L}\p{N}·_-]{2,32}?公司)') {
        $name=$Matches.name -replace '^(?:这里是|我们是|我是|来自)',''
        if ($name -notmatch '^(?:我们|他们|你们|这家|那家|贵|本|某|哪家|一个|一家)?公司$|同学|朋友|转发|举例|别人的') { return $name }
    }
}

function New-InterviewReference($Target,$Message,[DateTimeOffset]$Stamp,[string]$Action) {
    [pscustomobject]@{
        account=$Target.account; conversation_id=$Target.chat; group=$Target.configured_name
        message_id=$Message.id; sent_at=$Stamp.ToString('yyyy-MM-dd HH:mm zzz'); outer_timestamp_ms=$Message.timestamp_ms
        outer_sender_id=$Message.sender_id; outer_sender_name=$Message.sender_name; outer_direction=$Message.direction
        source_sender_name=$Message.sender_name; excerpt=$Message.text; nested_path=''; action=$Action
    }
}

function Get-InterviewDetails([string]$Text) {
    $role=if ($Text -match '(?:应聘岗位|面试岗位|岗位|职位|应聘)\s*[:：为是]?\s*(?<role>[^，,。；;！!？?\r\n]{1,40})') {
        ($Matches.role -replace '(?:第[一二三四五\d]轮|[一二三四五终初]面|面试).*','').Trim()
    }
    $round=if ($Text -match '第(?<n>[一二三四五\d])轮|(?<!周|期)(?<n>[一二三四五初终])面(?!试)|(?<n>初|复|终)试') {
        $n=$Matches.n
        if ($n -match '^[1-5]$') { $n='一二三四五'[[int]$n-1] }
        if ($n -eq '复') { '复试' } else { "$($n)面" }
    }
    $contact=if ($Text -match '(?:联系人|面试官|对接人|HR)\s*[:：]\s*(?<name>[^，,。；;！!？?\r\n]{1,40})') { $Matches.name.Trim() }
    $materials=if ($Text -match '(?:所需材料|携带材料|面试材料|请(?:准备|带上|携带)|需(?:要)?携带|材料)\s*[:：]?\s*(?<items>[^。；;！!？?\r\n]{1,100})') { $Matches.items.Trim() }
    $link=if ($Text -match 'https?://[^\s，。；！、）<>]+') { $Matches[0] }
    $meetingId=if ($Text -match '(?:会议号|会议ID|腾讯会议)\s*[:：]\s*(?<number>\d[\d -]{4,25}\d)') { $Matches.number }
    [ordered]@{position=$role;round=$round;contact=$contact;materials=$materials;meeting_link=$link;meeting_id=$meetingId}
}

function Set-InterviewDetails($Meeting,$Details) {
    foreach ($field in $Details.Keys) {
        if ($Details[$field]) { $Meeting.$field=$Details[$field] }
    }
    $Meeting.title=(@($Meeting.company,$Meeting.position,$Meeting.round,'面试') | Where-Object { $_ }) -join ' · '
}

function Read-AgendaInterviews($Target,[object[]]$Messages) {
    if ($Target.kind -ne 'direct' -or -not $Target.chat -or -not $Target.account) { return }
    $meetings=[Collections.Generic.List[object]]::new()
    $seen=[Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $last=$null
    foreach ($message in ($Messages | Sort-Object timestamp_ms -Stable)) {
        if (-not $message.id -or -not $seen.Add($message.id)) { continue }
        $previous=$last
        $last=$null
        if ($message.kind -notin 'text','quote' -or -not $message.text -or -not $message.timestamp_ms) { continue }
        $text=$message.text.Trim()
        if ($text -match '^(?:转发|引用|举例|例如|[“「『>])|(?:模拟面试|面试题|面试经验|面试技巧|转发案例|面试案例|朋友的面试|同学的面试|别人的面试)') { continue }
        $stamp=[DateTimeOffset]::FromUnixTimeMilliseconds($message.timestamp_ms).ToOffset($agendaChina)
        $details=Get-InterviewDetails $text
        $topic=$text -match '面试' -or [bool]$details.round
        $bareProposal=$text -match "^($agendaDate)" -and $text -match $agendaClock -and $text -match '方便吗|有空吗'
        if (-not $topic -and -not $previous -and -not $bareProposal) { continue }
        $company=Get-InterviewCompany $text
        $active=@($meetings | Where-Object {
            $_.status -eq 'active' -and (-not $company -or -not $_.company -or $_.company -ceq $company) -and
            (-not $details.position -or -not $_.position -or $_.position -ceq $details.position) -and
            (-not $details.round -or -not $_.round -or $_.round -ceq $details.round) -and
            (($_.date -and $_.date -ge $stamp.ToString('yyyy-MM-dd')) -or (-not $_.date -and $message.timestamp_ms-$_.timestamp_ms -le 86400000))
        })
        $one=if ($active.Count -eq 1) { $active[0] }
        if (-not $one -and $previous -and $previous -in $active -and $active.Count -gt 1) {
            $same=@($active | Where-Object { $_.company -ceq $previous.company -and $_.round -ceq $previous.round -and $_.position -ceq $previous.position })
            if ($same.Count -eq 1) { $one=$previous }
        }
        $adjacent=$one -and $previous -eq $one -and $message.timestamp_ms -gt $one.origins[-1].outer_timestamp_ms -and
            $message.timestamp_ms-$one.origins[-1].outer_timestamp_ms -le 86400000
        $move=$text -match '改到|改为|改至|改成|改期|调整到|调整为|推迟到|提前到|延后到'
        $cancel=$text -match '取消|撤销|不用来了|不再安排'
        # 只接受整句确认。不能把“可以，我不确定”或“可以，先发资料”的前半句当成承诺。
        $answer=$text -replace $agendaDate,'' -replace $agendaClock,'' -replace '(?:北京时间|[。！!，,\s])',''
        $affirm=$answer -match '^(?:(?:好的?|可以|方便|没问题|行|确认(?:参加|可以|面试|时间)?|我(?:可以|方便|确认参加|会准时参加|确认|接受)|就这么定|准时参加|到时见|见)){1,3}$'
        if (-not $topic -and -not $adjacent -and -not $bareProposal) { continue }
        if ($message.quote.text -and $message.quote.text -notmatch '面试' -and -not $topic) { continue }
        $zoneConflict=$text -match '当地时间|纽约|东京|伦敦|美东|美西|太平洋时间|(?:UTC|GMT)\s*(?!\+0?8\b)[+-]\d'
        $china=$text -match '北京时间|中国时间|东八区|(?:UTC|GMT)\s*\+0?8\b'
        $when=if ($move) { ($text -split '改到|改为|改至|改成|改期|调整到|调整为|推迟到|提前到|延后到')[-1] } else { $text }
        $slots=@(Get-AgendaSlots $when $stamp)
        $clocks=@([regex]::Matches($when,$agendaClock))
        $date=if ($slots.Count -eq 1) { $slots[0].date }
        $clock=if ($clocks.Count -eq 1) { Get-AgendaClock $when }
        $specificTime=$clock -and ($clocks[0].Groups['part'].Success -or $clock -ge '13:00' -or $clocks[0].Value -match '^\s*\d{2}[:：]')
        if ($one -and ($affirm -or $move) -and $clock -and -not $specificTime -and $clock -ge '01:00' -and $clock -lt '07:00' -and
            $one.time -ge '13:00' -and $one.time -lt '19:00' -and (-not $slots.Count -or $date -eq $one.date)) {
            # “下午三点”之后的同日“改到四点”沿用已明确的下午，仍需另一方确认。
            $clock=Get-AgendaClock ('下午'+$clocks[0].Value)
            $specificTime=$true
        }
        if ($affirm -and $one -and $one.pending -and ($adjacent -or $topic)) {
            $pending=$one.pending
            if ($message.direction -notin 'incoming','outgoing' -or $pending.direction -notin 'incoming','outgoing' -or
                $message.direction -eq $pending.direction -or $message.timestamp_ms -le $pending.timestamp_ms -or
                $zoneConflict -or $slots.Count -gt 1 -or $clocks.Count -gt 1 -or
                ($slots.Count -and $date -ne $pending.date) -or ($clocks.Count -and $clock -ne $pending.time)) { continue }
            $one.origins+=New-InterviewReference $Target $message $stamp 'confirm'
            if ($company) { $one.company=$company }
            if ($china) { $one.china=$true }
            if ($one.company -and $one.china -and $pending.date -and $pending.time -and $pending.unambiguous) {
                if ($one.confirmed) { $one.revision++ }
                $one.date=$pending.date; $one.time=$pending.time; $one.location=$pending.location
                $one.confirmed=$true; $one.category='安排'; $one.pending=$null
                Set-InterviewDetails $one $details
            }
            $last=$one
            continue
        }
        if ($cancel -and ($topic -or ($adjacent -and $text -match '^(?:这次|这场)?取消(?:了)?[。！!]?$'))) {
            if ($one -and $message.direction -eq 'incoming' -and $text -notmatch '不取消|没有取消|未取消|是否|如果|可能|暂定|[？?]|吗|考虑|要不要|除非|若|待定|他|她|同学|朋友' -and
                (-not $slots.Count -or ($date -and $date -eq $one.date)) -and (-not $clocks.Count -or ($clock -and $clock -eq $one.time))) {
                $one.origins+=New-InterviewReference $Target $message $stamp 'cancel'
                $one.status='cancelled'; $one.revision++
            }
            continue
        }
        $place=Get-AgendaLocation $text
        if ($adjacent -and -not $move -and -not $slots.Count -and -not $clocks.Count -and
            ($place -or $details.position -or $details.contact -or $details.materials -or $details.meeting_link -or $details.meeting_id) -and
            $message.direction -eq 'incoming' -and $text -notmatch '如果|或许|暂定|可能|[？?]') {
            Set-InterviewDetails $one $details
            if ($place) {
                if ($one.pending) { $one.pending.location=$place }
                if (-not $one.confirmed -or -not $one.pending) { $one.location=$place }
            }
            $one.origins+=New-InterviewReference $Target $message $stamp 'details'
            $last=$one
            continue
        }
        if (-not $topic -and -not ($move -and $adjacent) -and -not ($slots.Count -and $clocks.Count -and $text -match '方便吗|有空吗|可以吗')) { continue }
        if (-not $move -and -not $slots.Count -and -not $clocks.Count -and -not ($company -or $china -or $text -match '待定|另约')) { continue }
        $contextOnly=$one -and -not $one.pending -and -not $one.confirmed
        if ($one -and (($move -and ($topic -or $adjacent)) -or ($contextOnly -and $adjacent))) {
            $meeting=$one
            if ($move -and -not $slots.Count -and $when -notmatch $agendaDate) { $date=$meeting.date }
        } else {
            $id=Get-AgendaKey @($Target.account,$Target.chat,$message.id,'interview')
            $meeting=[pscustomobject]@{
                id=$id; key=$id; action='interview'; status='active'; revision=0; confirmed=$false; category='待确认'
                account=$Target.account; conversation_id=$Target.chat; group=$Target.configured_name
                message_id=$message.id; timestamp_ms=$message.timestamp_ms; outer_timestamp_ms=$message.timestamp_ms
                company=$null; china=$false; date=$null; time=$null; title='面试'; location=$null; pending=$null
                position=$null;round=$null;contact=$Target.configured_name;materials=$null;meeting_link=$null;meeting_id=$null
                origins=@(); sent_at=$stamp.ToString('yyyy-MM-dd HH:mm zzz'); excerpt=$text
            }
            $meetings.Add($meeting)
        }
        if ($company) { $meeting.company=$company }
        if ($china) { $meeting.china=$true }
        if ($zoneConflict) { $meeting.china=$false }
        $meeting.origins+=New-InterviewReference $Target $message $stamp $(if ($move) {'move'} else {'propose'})
        $location=$place
        if (-not $location) { $location=$meeting.location }
        if ($slots.Count -or $clocks.Count -or $move) {
            $meeting.pending=[pscustomobject]@{date=$date;time=$clock;location=$location;direction=$message.direction
                timestamp_ms=$message.timestamp_ms;unambiguous=($specificTime -and -not $zoneConflict -and $text -notmatch '或者|还是|待定|另行通知|同学的|朋友的|别人的|如果|可能|尚未确定|不确定|暂定')}
        }
        if (-not $meeting.confirmed) { $meeting.date=$date; $meeting.time=$clock; $meeting.location=$location }
        $meeting.category='待确认'
        Set-InterviewDetails $meeting $details
        if ($meeting.confirmed) { $meeting.title+="（拟改至 $date $clock，原约定待核对）" }
        $last=$meeting
    }
    $meetings
}
