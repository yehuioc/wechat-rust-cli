# 这些函数由 update-agenda.ps1 在同一刷新锁内调用。
. (Join-Path $PSScriptRoot 'project-work.ps1')
function Resolve-AgendaProjectSources($Name, [string[]]$Groups, [string]$Contact, [DateTimeOffset]$Start) {
    $targets = @(foreach ($label in @($Groups) + @($Contact)) {
        if ([string]::IsNullOrWhiteSpace($label)) { continue }
        $reply=Invoke-AgendaCliRead $cli @('list','--cached','--search',$label)
        if ($reply.exit_code -ne 0) { throw '无法读取已核实的会话名单' }
        $rows=$reply.stdout
        $kind = if ($label -cin $Groups) { 'group' } else { 'friend' }
        $matched = @((ConvertFrom-Json $rows).conversation | Where-Object {
            $_.display_name -ceq $label -and $_.kind -ceq $kind -and $_.identity_verified
        })
        if ($matched.Count -ne 1) { throw "会话未唯一核实：$label" }
        [pscustomobject]@{
            configured_name=$label; account=$matched[0].account_id; chat=$matched[0].id
            kind=if ($kind -eq 'group') { 'group' } else { 'direct' }
        }
    })
    if (@($targets.account | Sort-Object -Unique).Count -ne 1 -or
        @($targets.chat | Sort-Object -Unique).Count -ne $targets.Count) { throw '项目来源须为同一账号下不同会话' }
    [pscustomobject]@{ name=$Name; enabled=$true; account=$targets[0].account; since=$Start.ToString('o'); targets=$targets }
}

function Read-AgendaProjectSnapshot($Binding, [switch]$ArchiveOnly) {
    $messages = [Collections.Generic.List[object]]::new()
    $success = $true
    $stats = @(foreach ($target in $Binding.targets) {
        $sync = Read-AgendaSourceState $target -ArchiveOnly:$ArchiveOnly
        if (-not $ArchiveOnly -and -not $sync.read_completed) { $success=$false }
        $history = @(& (Join-Path $PSScriptRoot 'export-chat.ps1') -Account $target.account -ConversationId $target.chat -Since ([DateTimeOffset]$Binding.since) -RecordsOnly)
        foreach ($item in $history) {
            # 私聊中的转发、语音等也可能另起话题。仅在内存中保留其时序，不把无正文记录当作要求。
            if ($target.kind -eq 'direct' -and (-not $item.text -or $item.kind -notin 'text','quote','file','other')) {
                $messages.Add([pscustomobject]@{
                    project=$Binding.name; account=$target.account; conversation_id=$target.chat; kind=$target.kind
                    message_id=$item.id; message_kind=$item.kind; timestamp_ms=$item.timestamp_ms
                    direction=$item.direction; sender_id=$item.sender_id; text=$null
                })
                if ($item.kind -ne 'forwarded') { continue }
            }
            if ($item.kind -eq 'forwarded') {
                foreach ($entry in (Get-AgendaForwardEntries $item.forwarded @{})) {
                    $messages.Add([pscustomobject]@{
                        project=$Binding.name; account=$target.account; conversation_id=$target.chat; group=$target.configured_name
                        message_id=$item.id; message_kind='forwarded'; kind=$target.kind; text=$entry.text; quote_text=$entry.quoted
                        nested_path=$entry.origin.nested_path; forward_id=$entry.origin.forward_id; sender=$entry.origin.source_sender_name
                        timestamp_ms=if ($entry.sent) { $entry.sent.ToUnixTimeMilliseconds() }
                        time_precision=$entry.time_precision
                        outer_timestamp_ms=$item.timestamp_ms; outer_sender_name=$item.sender_name; sender_id=$item.sender_id; direction=$item.direction
                    })
                }
                continue
            }
            # 图片记录没有正文。只保留本人直接在项目群发出的图片身份，供核对跨会话交付。
            if ($item.kind -eq 'image') {
                if ($target.kind -ne 'group' -or $item.direction -ne 'outgoing' -or -not $item.id) { continue }
            } elseif (-not $item.text -or $item.kind -notin 'text','quote','file','other') { continue }
            $messages.Add([pscustomobject]@{
                project=$Binding.name; account=$target.account; conversation_id=$target.chat; group=$target.configured_name
                message_id=$item.id; sender=$item.sender_name; sender_id=$item.sender_id; direction=$item.direction; timestamp_ms=$item.timestamp_ms
                kind=$target.kind; text=$item.text; message_kind=$item.kind; quote_text=$item.quote.text
                attachment_name=if ($item.kind -eq 'file') { $item.text }
            })
        }
        [pscustomobject]@{
            name=$target.configured_name; kind=$target.kind; records=$history.Count; state=$sync.state
            account=$target.account; conversation_id=$target.chat
            diagnostic_code=$sync.code; read_completed=$sync.read_completed
            read_evidence=$sync.read_evidence
            read_diagnostic=$sync.read_diagnostic
        }
    })
    $tasks = @(Resolve-ProjectTasks -Messages $messages.ToArray() -Today $today -ProjectTargets $Binding.targets)
    foreach ($task in $tasks) {
        if ($task.title -notmatch '周报' -or $task.period -notmatch '^week:(\d{4}-\d{2}-\d{2})$') { continue }
        $from = [DateTimeOffset]::ParseExact(
            ($Matches[1]+'T00:00:00+08:00'), 'yyyy-MM-ddTHH:mm:sszzz', [Globalization.CultureInfo]::InvariantCulture)
        # 工作底稿只摘本项目群中当周明确的进展与计划。原话保留发言人，不把别人进展写成我的。
        $notes = @(foreach ($msg in $messages) {
            if ($msg.kind -ne 'group' -or $msg.timestamp_ms -lt $from.ToUnixTimeMilliseconds() -or
                $msg.timestamp_ms -ge $from.AddDays(7).ToUnixTimeMilliseconds() -or $msg.message_kind -notin 'text','quote') { continue }
            $t = $msg.text.Trim()
            if (-not @(Get-WeeklyEvidence $t).Count) { continue }
            [pscustomobject]@{ account=$msg.account; conversation_id=$msg.conversation_id; message_id=$msg.message_id
                sender=$msg.sender; group=$msg.group; text=$t; direction=$msg.direction; timestamp_ms=$msg.timestamp_ms
                sent_at=[DateTimeOffset]::FromUnixTimeMilliseconds($msg.timestamp_ms).ToOffset($agendaChina).ToString('MM-dd HH:mm') }
        })
        $task | Add-Member -NotePropertyName work_notes -NotePropertyValue $notes
    }
    [pscustomobject]@{
        success=$success
        tasks=$tasks
        snapshot=[pscustomobject]@{project=$Binding.name; updated=$now.ToString('o'); since=$Binding.since; sources=$stats; targets=@($Binding.targets); enabled=$Binding.enabled}
    }
}
