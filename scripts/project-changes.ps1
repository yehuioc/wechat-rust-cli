# 同一项目相邻两次成功取样之间的业务变化。消息时间、读取时间和排列次序不计入变化。
. (Join-Path $PSScriptRoot 'project-personal.ps1')
function Set-TrackingField($Object, [string]$Name, $Value) {
    if ($Object -is [Collections.IDictionary]) { $Object[$Name]=$Value }
    elseif ($Object.PSObject.Properties[$Name]) { $Object.$Name=$Value }
    else { $Object | Add-Member -NotePropertyName $Name -NotePropertyValue $Value -Force }
}

function Get-TrackingOriginKeys($Origins) {
    foreach ($o in $Origins) {
        if ($o.account -and $o.conversation_id -and $o.message_id) {
            ConvertTo-Json -InputObject @($o.account,$o.conversation_id,$o.message_id,[string]$o.nested_path) -Compress
        }
    }
}

function Get-TrackingTaskTitle($Task) {
    # 新版标题写全了交付动作。仍需同项目、同周期和唯一的原消息与内层路径才沿用旧标识。
    ([string]$Task.title -replace ' · 打包提交((?:源|代)码)$',' · $1') -replace ' · 整理问题清单$',' · 清单'
}

# 改范围后可以复用本地处理标识，不能复用旧正文、期限或负责人。
function Get-TrackingTaskKeys($Task) {
    foreach ($key in (Get-TrackingOriginKeys @($Task.origins | Where-Object evidence_role -NE 'context'))) {
        $identity=ConvertTo-Json -InputObject @($Task.project,(Get-TrackingTaskTitle $Task),$Task.period,$key) -Compress
        [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($identity)))
    }
}

function Get-TrackingStrings($Values) {
    @($Values | ForEach-Object { if ($_ -is [string]) { ($_.Trim() -replace '\s+',' ') } } |
        Where-Object { $_ } | Sort-Object -Unique -CaseSensitive)
}

function Get-TrackingDateLabel($Task) {
    if (-not $Task.date) { return '待核对' }
    $date=if ($Task.date -is [DateTime]) { $Task.date.ToString('yyyy-MM-dd') } else { [string]$Task.date }
    "$date $($Task.time)".TrimEnd()
}

function Merge-ProjectTrackingSnapshot {
    param([object[]]$Tasks, [object[]]$PreviousTasks, $PreviousSnapshot, [Parameter(Mandatory)]$Snapshot, $Actions)
    $changes=[Collections.Generic.List[object]]::new()
    $rows=[Collections.Generic.List[object]]::new()
    $oldById=@{}
    $newIds=@{}
    $candidates=@{}
    $matches=@{}
    $taken=@{}
    # scope filtering, including scope reductions, is applied by the caller before comparing.
    $prior=@($PreviousTasks | Where-Object { $_ -and $_.project -ceq $Snapshot.project -and $_.id })
    $current=@($Tasks | Where-Object { $_ -and $_.project -ceq $Snapshot.project -and $_.id })
    foreach ($item in $prior) { $oldById[$item.id]=$item }
    foreach ($item in $current) {
        if ($newIds.ContainsKey($item.id)) { throw '项目本轮出现重复的事项标识' }
        $newIds[$item.id]=$true
        if ($oldById.ContainsKey($item.id)) {
            $matches[$item.id]=$oldById[$item.id]
            $taken[$item.id]=$true
        }
    }
    foreach ($item in $current) {
        if ($matches.ContainsKey($item.id)) { continue }
        if ($PreviousSnapshot.identity_hints) {
            $keys=@(Get-TrackingTaskKeys $item)
            $same=@($PreviousSnapshot.identity_hints | Where-Object {
                -not $newIds.ContainsKey($_.id) -and @($_.keys | Where-Object { $_ -cin $keys }).Count -gt 0
            })
        } else {
            $keys=@(Get-TrackingOriginKeys @($item.origins | Where-Object evidence_role -NE 'context'))
            $currentTitle=Get-TrackingTaskTitle $item
            $same=@($prior | Where-Object {
                -not $taken.ContainsKey($_.id) -and $_.account -ceq $item.account -and
                (Get-TrackingTaskTitle $_) -ceq $currentTitle -and $_.period -ceq $item.period -and
                @(Get-TrackingOriginKeys @($_.origins | Where-Object evidence_role -NE 'context') | Where-Object { $_ -cin $keys }).Count -gt 0
            })
        }
        if ($same.Count -eq 1) {
            $candidates[$item.id]=$same[0]
        }
    }
    foreach ($candidate in $candidates.GetEnumerator()) {
        if (@($candidates.Values | Where-Object id -CEQ $candidate.Value.id).Count -eq 1) {
            $matches[$candidate.Key]=$candidate.Value
            $taken[$candidate.Value.id]=$true
        }
    }
    function Add-TrackingChange($Task,$Kind,$Label,$Detail) {
        if ($baseline) { return }
        $changes.Add([pscustomobject]@{task_id=$Task.id;title=$Task.title;kind=$Kind;label=$Label;detail=$Detail})
    }
    # A legacy one-off sample can preserve identity but did not record comparable fields.
    $baseline = -not $PreviousSnapshot.updated -or $PreviousSnapshot.comparison_version -ne 1
    foreach ($item in $current) {
        $old=$matches[$item.id]
        if ($old) {
            Set-TrackingField $item 'id' $old.id
            if ($baseline) { $rows.Add($item); continue }
            if ($item.evidence_status -cne $old.evidence_status) {
                switch ($item.evidence_status) {
                    submitted { Add-TrackingChange $item 'submitted' '已交' $item.next_step }
                    cancelled { Add-TrackingChange $item 'cancelled' '已取消' $item.next_step }
                    open { Add-TrackingChange $item 'reopened' '重新打开' '新的消息表明这项交付仍需处理' }
                }
            }
            if ($item.delivery_status -and $item.delivery_status -cne $old.delivery_status) {
                switch ($item.delivery_status) {
                    accepted { Add-TrackingChange $item 'accepted' '已验收' $item.next_step }
                    feedback { Add-TrackingChange $item 'feedback' '收到反馈' $item.next_step }
                    resubmit { Add-TrackingChange $item 'resubmit' '要求重交' $item.next_step }
                }
            }
            $prevDue=Get-TrackingDateLabel $old
            $due=Get-TrackingDateLabel $item
            if ($prevDue -cne $due) { Add-TrackingChange $item 'deadline' '期限更新' "$prevDue → $due" }
            if ($old.ownership -cne $item.ownership) {
                Add-TrackingChange $item 'ownership' '归属更新' $(if ($item.ownership -eq 'mine') {'已明确由我负责'} else {'负责人待核对'})
            } elseif ($old.assignee -and $item.assignee -and $old.assignee -cne $item.assignee) {
                Add-TrackingChange $item 'ownership' '归属更新' "$($old.assignee) → $($item.assignee)"
            }
            if ($item.category -ceq '待确认' -and $old.category -ceq '我的待办' -and $item.evidence_status -eq 'open') {
                Add-TrackingChange $item 'review' '待确认' $item.next_step
            }
            $before=@(Get-TrackingStrings $old.requirements)
            $after=@(Get-TrackingStrings $item.requirements)
            $added=@($after | Where-Object { $_ -cnotin $before })
            $removed=@($before | Where-Object { $_ -cnotin $after })
            if ($added.Count -or $removed.Count) {
                $detail=@(if ($added.Count) { '现行要求：'+($added -join '；') }; if ($removed.Count) { '已调整：'+($removed -join '；') }) -join '。'
                Add-TrackingChange $item 'requirements' '要求更新' $detail
            }
            $beforeMaterials=@(Get-TrackingStrings $old.material_clues)
            $newMaterials=@(Get-TrackingStrings $item.material_clues | Where-Object { $_ -cnotin $beforeMaterials })
            $oldNotes=@(Get-TrackingOriginKeys $old.work_notes)
            $addedNotes=@(Get-TrackingOriginKeys $item.work_notes | Sort-Object -Unique | Where-Object { $_ -cnotin $oldNotes })
            if ($newMaterials.Count -or $addedNotes.Count) {
                $details=@($newMaterials) + @(if ($addedNotes.Count) { "新增 $($addedNotes.Count) 条群内进展摘录" })
                Add-TrackingChange $item 'materials' '补充材料' ($details -join '；')
            }
            if ($old.tracking_missing) { Add-TrackingChange $item 'recovered' '已重新匹配' '本次读取再次核实了来源' }
        } elseif (-not $baseline) {
            Add-TrackingChange $item 'new' '新增事项' $item.next_step
        }
        $rows.Add($item)
    }
    foreach ($item in $prior) {
        if ($taken.ContainsKey($item.id)) { continue }
        # 只消除可证实来自同一条因果句的旧误拆。其他来源丢失时仍须沿用原卡并标记待复核。
        if ($item.title -match '(?:代码|源码)$' -and $item.origins.Count -eq 1 -and
            $item.origins[0].source -match '(?:因为|由于|鉴于|既然|考虑到|无法|改不了|没有权限).{0,36}(?:代码|源码)[，,。；;].{0,32}整理(?:出|一份|一下)?问题清单') {
            $originKey=@(Get-TrackingOriginKeys $item.origins)[0]
            if ($originKey -and @($current | Where-Object {
                $_.title -match '整理问题清单$' -and $originKey -cin @(Get-TrackingOriginKeys $_.origins)
            }).Count -eq 1) { continue }
        }
        if (-not $item.tracking_missing) {
            Add-TrackingChange $item 'review' '来源待复核' '本次未重新匹配，沿用上次记录'
        }
        Set-TrackingField $item 'tracking_missing' $true
        $rows.Add($item)
    }
    Set-TrackingField $Snapshot 'summary' (Get-ProjectPersonalSummary $rows.ToArray() $Actions)
    Set-TrackingField $Snapshot 'changes' $changes.ToArray()
    Set-TrackingField $Snapshot 'baseline' $baseline
    Set-TrackingField $Snapshot 'comparison_version' 1
    [pscustomobject]@{tasks=$rows.ToArray();snapshot=$Snapshot}
}
