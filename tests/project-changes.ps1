$ErrorActionPreference='Stop'
. (Join-Path (Split-Path -Parent $PSScriptRoot) 'scripts/project-changes.ps1')
function New-Row($Id,[string[]]$OriginIds) {
    [pscustomobject]@{id=$Id;account='one';project='示例';title='注册页原型';date='2026-12-04';time=$null;period=$null
        evidence_status='open';ownership='review';next_step='核对负责人';requirements=@('支持注册');material_clues=@()
        origins=@(foreach($mid in $OriginIds){@{account='one';conversation_id='dev';message_id=$mid}})}
}
function Compare-Rows($New,$Old,$Prev,$Actions) {
    Merge-ProjectTrackingSnapshot -Tasks $New -PreviousTasks $Old -PreviousSnapshot $Prev -Snapshot ([ordered]@{project='示例';updated='2026-12-02T09:00:00+08:00'}) -Actions $Actions
}
$a=New-Row 'A' @('m')
$base=Compare-Rows @($a) @() $null
if (-not $base.snapshot.baseline -or $base.snapshot.changes.Count -or $base.snapshot.summary.review -ne 1) {throw '首次快照被误作今日新增'}
$b=New-Row 'B' @('older','m','follow')
$b.date='2026-12-07'; $b.ownership='mine'; $b.requirements+=@('能查收验证码'); $b.material_clues=@('以交互稿为准')
$r=Compare-Rows @($b) $base.tasks $base.snapshot
if ($r.tasks[0].id -cne 'A' -or ((@($r.snapshot.changes.kind|Sort-Object) -join ',') -cne 'deadline,materials,ownership,requirements')) {throw '早期补录后日期、材料或原任务身份丢失'}
$b=$b | ConvertTo-Json -Depth 12 | ConvertFrom-Json -DateKind String
$b.requirements=@('能查收验证码','支持注册','支持注册')
$same=Compare-Rows @($b) $r.tasks $r.snapshot @{'A'=@{submitted=$true}}
if ($same.snapshot.changes.Count -or $same.snapshot.summary.submitted -ne 1) {throw '同一要求重复通知或人工提交计数错误'}
$withNotes=$b | ConvertTo-Json -Depth 12 | ConvertFrom-Json -DateKind String
$withNotes | Add-Member work_notes @(@{account='one';conversation_id='group';message_id='update'})
$noted=Compare-Rows @($withNotes) $same.tasks $same.snapshot
if ($noted.snapshot.changes.Count -ne 1 -or $noted.snapshot.changes[0].detail -ne '新增 1 条群内进展摘录') {throw '新群内进展没有进入材料变更'}
$lost=Compare-Rows @() $r.tasks $r.snapshot
if ($lost.tasks.Count -ne 1 -or -not $lost.tasks[0].tracking_missing -or $lost.snapshot.changes[0].kind -cne 'review') {throw '读取缺口被当作取消'}
$reopen=New-Row 'A' @('m','back'); $reopen.evidence_status='cancelled'
$recovered=Compare-Rows @($reopen) $lost.tasks $lost.snapshot
if ('recovered' -notin $recovered.snapshot.changes.kind -or 'cancelled' -notin $recovered.snapshot.changes.kind) {throw '恢复或撤销没有记录'}
$other=New-Row 'Z' @('m'); $other.project='另一项目'
$pending=Compare-Rows @($a) @() @{updated=$null}
if (-not $pending.snapshot.baseline -or $pending.snapshot.changes.Count) { throw '首次成功读取被占位快照误报新增' }
$legacy=Compare-Rows @($b) @($a) @{updated='2026-12-01'}
if (-not $legacy.snapshot.baseline -or $legacy.snapshot.changes.Count) {throw '旧版一次取样升级产生虚假的业务变更'}
$empty=Compare-Rows @() @() $null
$afterEmpty=Compare-Rows @($a) @() $empty.snapshot
if ($afterEmpty.snapshot.baseline -or $afterEmpty.snapshot.changes[0].kind -ne 'new') { throw '上次成功读取零事项，本次新增被吞掉' }
$result=Compare-Rows @($a) @($other) $null
if ($result.tasks.Count -ne 1 -or $result.tasks[0].id -cne 'A') {throw '误用另一项目的旧卡'}
'通过：首次建档、重复通知、改期、补要求和材料、迟到证据、人工状态、来源缺口与项目隔离'
