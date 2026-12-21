$ErrorActionPreference='Stop'
. (Join-Path (Split-Path -Parent $PSScriptRoot) 'scripts/project-tasks.ps1')

function New-TaskMessage([string]$Id,[string]$Text,[string]$When='2026-11-23T10:00:00+08:00',[string]$Kind='group',[string]$Direction='incoming',[string]$Conversation='project-group',[string]$Project='小管家',[string]$Account='test-account',[string]$Sender='同学甲') {
    [pscustomobject]@{ project=$Project; account=$Account; conversation_id=$Conversation; group=$Conversation; message_id=$Id; sender=$Sender; direction=$Direction; timestamp_ms=([DateTimeOffset]::Parse($When)).ToUnixTimeMilliseconds(); text=$Text; kind=$Kind }
}
function Assert-Task([bool]$Condition,[string]$Reason) { if (-not $Condition) { throw $Reason } }
function Resolve-Fixture([object[]]$InputMessages) { @(Resolve-ProjectTasks -Messages $InputMessages -Today '2026-12-02') }

$group=New-TaskMessage 'g1' '请各位同学提交本周周报，周四26号提交，内容包括本周完成、当前进展和下周计划。'
$mine=New-TaskMessage 'd1' '小管家本周周报你负责汇总，26号提交。' '2026-11-23T11:00:00+08:00' direct incoming peer
$reply=New-TaskMessage 'd2' '我来负责本周周报的汇总。' '2026-11-23T11:05:00+08:00' direct outgoing peer 小管家 test-account 我
$first=Resolve-Fixture @($group,$mine,$reply)
Assert-Task ($first.Count -eq 1) '同项目同周的群通知和私聊分工没有合并'
Assert-Task ($first[0].ownership -eq 'mine' -and $first[0].category -eq '我的待办') '明确本人分工仍处于未归属状态'
Assert-Task ($first[0].date -eq '2026-11-26' -and -not $first[0].time) '26号未按历史发送月份解析'
Assert-Task ($first[0].origins.Count -eq 3 -and $first[0].requirements.Count -ge 2) '跨群/私聊证据或材料要求丢失'
Assert-Task ($first[0].next_step -match '尚无已证实提交') '没有提交证据却暗示已交'
$template=New-TaskMessage 'template' '本周周报模板在共享盘，参考附件格式。' '2026-11-23T12:00:00+08:00'
$withMaterials=Resolve-Fixture @($group,$mine,$reply,$template)
Assert-Task ($withMaterials.Count -eq 1 -and $withMaterials[0].material_clues.Count -eq 1 -and $withMaterials[0].origins.Count -eq 4) '已确认交付的明确模板线索没有附入同一任务'
$stableId=$first[0].id
$submitted=New-TaskMessage 'd3' '本周周报已提交，发给负责人了。' '2026-11-26T15:00:00+08:00' direct outgoing peer 小管家 test-account 我
$done=Resolve-Fixture @($group,$mine,$reply,$submitted)
Assert-Task ($done.Count -eq 1 -and $done[0].evidence_status -eq 'submitted' -and $done[0].id -eq $stableId) '追加提交证据改变任务身份或没有更新状态'
Assert-Task ($done[0].next_step -match '不代表交付已验收') '提交表述被冒充最终验收'

$newWeek=New-TaskMessage 'next-week' '我来负责本周周报。' '2026-11-30T09:00:00+08:00' group outgoing project-group 小管家 test-account 我
$different=Resolve-Fixture @($group,$mine,$reply,$newWeek)
Assert-Task ($different.Count -eq 2 -and @($different.period | Sort-Object -Unique).Count -eq 2) '不同周的周报错误合并'
$sunday=New-TaskMessage 'sunday' '我来负责本周周报。' '2026-11-29T23:00:00+08:00' group outgoing project-group 小管家 test-account 我
Assert-Task ((Resolve-Fixture @($sunday,$newWeek)).Count -eq 2) '相邻周末与周一因会话上下文误并'

$move=New-TaskMessage 'move' '小管家本周周报从26号改为27号下午3点提交。' '2026-11-24T10:00:00+08:00' direct incoming peer
$moved=Resolve-Fixture @($group,$mine,$reply,$move)
Assert-Task ($moved.Count -eq 1 -and $moved[0].date -eq '2026-11-27' -and $moved[0].time -eq '15:00' -and $moved[0].id -eq $stableId) '改期没有更新同一任务的个人期限'
$cancel=New-TaskMessage 'cancel' '小管家本周周报你不用交了，取消本轮。' '2026-11-25T10:00:00+08:00' direct incoming peer
$cancelled=Resolve-Fixture @($group,$mine,$reply,$move,$cancel)
Assert-Task ($cancelled.Count -eq 1 -and $cancelled[0].evidence_status -eq 'cancelled') '明确取消仍显示开放提交'
$conditional=New-TaskMessage 'conditional' '小管家本周周报如果来不及就取消。' '2026-11-25T09:00:00+08:00' direct incoming peer
$unresolved=Resolve-Fixture @($group,$mine,$reply,$conditional)
Assert-Task ($unresolved[0].evidence_status -eq 'open' -and $unresolved[0].category -eq '待确认') '有条件取消被当成真实取消'

$other=New-TaskMessage 'other' '@小李 本周周报你负责提交。'
$broadcast=New-TaskMessage 'all' '大家本周周报周五提交。'
$otherPromise=New-TaskMessage 'other-promise' '我负责本周周报，周五提交。'
$unclear=Resolve-Fixture @($other,$broadcast,$otherPromise)
Assert-Task ($unclear.Count -eq 1 -and $unclear[0].ownership -eq 'review') '第三者分工、他人承诺或广播被认成本人待办'
$selfProof=New-TaskMessage 'self-proof' '与项目无关的闲聊。' '2026-11-23T09:00:00+08:00' group outgoing project-group 小管家 test-account 本人昵称
$mention=New-TaskMessage 'mention' '@本人昵称 本周周报你负责提交。'
Assert-Task ((Resolve-Fixture @($selfProof,$mention))[0].ownership -eq 'mine') '由账号本人昵称确认的群@分工未识别'

$unrelated=New-TaskMessage 'private-unrelated' '你帮我完成简历。' '2026-11-23T12:00:00+08:00' direct incoming peer
$unrelatedReport=New-TaskMessage 'private-unrelated-report' '请你完成调研报告。' '2026-11-23T12:01:00+08:00' direct incoming unrelated-peer
Assert-Task ((Resolve-Fixture @($unrelated,$unrelatedReport)).Count -eq 0) '无项目出处的无关私聊进入项目待办'
$specific=New-TaskMessage 'specific' '做组员的周报，26号提交。' '2026-11-23T11:00:00+08:00' direct incoming new-peer
$specificTask=Resolve-Fixture @($group,$specific)
Assert-Task ($specificTask.Count -eq 1 -and $specificTask[0].ownership -eq 'mine') '同轮明确期限的私聊任务未关联群证据'
$weak=New-TaskMessage 'weak' '请你写周报。' '2026-11-23T11:00:00+08:00' direct incoming new-peer
Assert-Task ((Resolve-Fixture @($group,$weak))[0].ownership -eq 'review') '私聊仅同词就被确认为项目任务'

$m11=New-TaskMessage 'm11' '我负责11月月报，12月3日前提交。' '2026-11-29T10:00:00+08:00' group outgoing project-group 小管家 test-account 我
$m12=New-TaskMessage 'm12' '我负责12月月报，1月3日前提交。' '2026-12-01T10:00:00+08:00' group outgoing project-group 小管家 test-account 我
$monthly=Resolve-Fixture @($m11,$m12)
Assert-Task ($monthly.Count -eq 2 -and $monthly[0].month -eq '2026-11' -and $monthly[1].date -eq '2027-01-03') '月份/跨年期限错误或不同月份误并'
$design=New-TaskMessage 'design' '我负责接口设计文档，12月4日下午3点前提交。' '2026-12-01T11:00:00+08:00' group outgoing project-group 小管家 test-account 我
$designTask=Resolve-Fixture @($design)
Assert-Task ($designTask.Count -eq 1 -and $designTask[0].title -match '接口设计文档' -and $designTask[0].time -eq '15:00') '非周报项目交付不受支持'
$custom=New-TaskMessage 'custom' '我会制作渠道运营路线图。' '2026-12-01T12:00:00+08:00' group outgoing project-group 小管家 test-account 我
Assert-Task ((Resolve-Fixture @($custom))[0].title -match '渠道运营路线图') '自定义交付物被周报词典限制'

# 脱敏真实模式：会议、收组员材料、本人最终交件是不同层次的时间。
$notice=New-TaskMessage 'real-pattern-1' '我们明天找时间开周例会。每个同学写个周报（只需要写做了哪些事情、做到哪了和下周要做什么）。请把周报发给组长，组长汇总每个人的周报并发给我。周例会暂定晚上7点15。' '2026-11-23T12:00:00+08:00' group incoming group-one
$collect=New-TaskMessage 'real-pattern-2' '今晚记得写完周报发给我噢' '2026-11-23T13:00:00+08:00' group outgoing group-two 小管家 test-account 我
$real=Resolve-Fixture @($notice,$collect)
Assert-Task ($real.Count -eq 1 -and $real[0].origins.Count -eq 2) '真实模式的同周跨群来源没有聚合'
Assert-Task (-not $real[0].date -and -not $real[0].time -and $real[0].ownership -eq 'review') '会议时间/收材料时间被当成本人最终提交期限，或误认本人组长'
Assert-Task (($real[0].requirements -join ';') -match '做了哪些事情.*做到哪了.*下周要做什么') '真实周报内容要求没有保留'
Assert-Task ($real[0].collection_deadlines.Count -ge 1 -and @($real[0].collection_deadlines | Where-Object date -eq '2026-11-23').Count -eq 1) '本人收组员材料的今晚期限没有单列'
Assert-Task ($real[0].title.Length -lt 30) '整段通知被当成待办标题'

$otherProject=New-TaskMessage 'other-project' '我负责本周周报。' '2026-11-23T14:00:00+08:00' group outgoing project-group 另一个项目 test-account 我
$otherAccount=New-TaskMessage 'other-account' '我负责本周周报。' '2026-11-23T14:00:00+08:00' group outgoing project-group 小管家 another-account 我
Assert-Task ((Resolve-Fixture @($group,$reply,$otherProject,$otherAccount)).Count -eq 3) '不同项目或账号被合并'
Assert-Task ((Resolve-Fixture @($group,$mine,$reply,$reply)).origins.Count -eq 3) '重复来源未去重'
Assert-Task ((Resolve-Fixture @()).Count -eq 0) '空输入错误地产生待办'
$unknown=New-TaskMessage 'unknown-time' '我负责本周周报，明天交。' '2026-11-23T10:00:00+08:00' group outgoing project-group 小管家 test-account 我
$unknown.timestamp_ms=$null
Assert-Task (-not (Resolve-Fixture @($unknown))[0].date) '缺失发送时刻的相对期限被锚定成今天'
$unknown.timestamp_ms='invalid'
Assert-Task (-not (Resolve-Fixture @($unknown))[0].date) '无效时间戳未保守处理'

$remind=New-TaskMessage 'remind-1130' '组长交周报啦' '2026-11-30T09:07:00+08:00' direct incoming teacher 示例大学小管家 test-account 老师
$file=New-TaskMessage 'file-1130' '2026-11-26-校园小管家小组周报.docx' '2026-11-30T13:27:00+08:00' direct outgoing teacher 示例大学小管家 test-account 本人
$file | Add-Member attachment_name '2026-11-26-校园小管家小组周报.docx'
$file | Add-Member message_kind file
$fileTask=Resolve-Fixture @($remind,$file)
Assert-Task ($fileTask.Count -eq 1 -and $fileTask[0].origins.Count -eq 2) '催交和发送的项目文件没有合并'
Assert-Task ($fileTask[0].period -eq 'week:2026-11-23' -and -not $fileTask[0].date -and -not $fileTask[0].time) '文件命名日期被当作提交期限或按发送日拆成新一周'
Assert-Task ($fileTask[0].evidence_status -eq 'submitted' -and $fileTask[0].ownership -eq 'mine') '本人明确发送项目文件未成为提交表述证据'
Assert-Task ($fileTask[0].next_step -match '不代表交付已验收') '发送文件被当作对方验收'
$gNotice=New-TaskMessage 'weekly' $notice.text '2026-11-26T09:00:00+08:00' group incoming g1 示例大学星辰桥
$gCollect=New-TaskMessage 'request' '今晚记得写完周报发给我噢' '2026-11-26T10:00:00+08:00' group outgoing g2 示例大学星辰桥 test-account 我
$directAsk=New-TaskMessage 'nudge' '组长交周报啦' '2026-11-30T09:07:00+08:00' direct incoming teacher 示例大学星辰桥 test-account Example
$directFile=New-TaskMessage 'doc' '2026-11-26-示例大学星辰桥小组周报.docx' '2026-11-30T13:27:00+08:00' direct outgoing teacher 示例大学星辰桥 test-account 本人
$directFile | Add-Member message_kind file
$directFile | Add-Member attachment_name $directFile.text
$four=Resolve-Fixture @($directFile,$gNotice,$gCollect,$directAsk)
Assert-Task ($four.Count -eq 1 -and $four.origins.Count -eq 4 -and $four.ownership -eq 'mine' -and $four.category -eq '我的待办' -and
    $four.submitted_at -like '2026-11-30*' -and -not $four.date -and $four.delivery_status -eq 'submitted' -and -not $four.accepted_at -and
    $four.waiting_for[0].date -ceq '2026-11-26') '四条依据没有区分收材料、本人责任、交件和验收'
$scope=Resolve-Fixture @((New-TaskMessage scope '先做移动端，本周交查询页，后台以后增加。'))
Assert-Task ($scope.Count -eq 1 -and $scope.title -like '*查询页' -and $scope.ownership -eq 'review' -and
    '先做移动端' -in $scope.requirements -and '后台以后增加' -in $scope.future_scope) '产品方向、本周交付、未来设想或个人归属混淆'
$collectBoth=New-TaskMessage 'collect-both' '@组员甲 明晚七点前把进展发给我，我27号下午三点提交本周周报。' -Direction outgoing -Sender 我
$dates=Resolve-Fixture @($collectBoth)
Assert-Task ($dates.date -eq '2026-11-27' -and $dates.time -eq '15:00' -and $dates.waiting_for[0].person -eq '组员甲' -and
    $dates.waiting_for[0].material -eq '进展' -and $dates.waiting_for[0].date -eq '2026-11-24' -and $dates.waiting_for[0].time -eq '19:00') '同一条消息里收材料和最终交付时间混淆'
$suggest=New-TaskMessage 'tentative' '小管家本周周报建议你负责。' -Kind direct -Conversation peer
Assert-Task ((Resolve-Fixture @($suggest)).ownership -eq 'review') '尚未确认的建议误记为本人分工'
$received=New-TaskMessage got '已收到。' '2026-11-26T15:10:00+08:00' direct incoming peer
$accept=New-TaskMessage accept '你交的周报验收通过。' '2026-11-26T15:15:00+08:00' direct incoming peer
$rework=New-TaskMessage rework '请修改后重交，27号下午四点截止。' '2026-11-26T15:20:00+08:00' direct incoming peer
$history=@($group,$mine,$reply,$submitted)
$afterReceipt=Resolve-Fixture ($history+@($received))
Assert-Task ($afterReceipt.delivery_status -eq 'feedback' -and -not $afterReceipt.accepted_at) '收到回执误判为验收通过或反馈丢失'
$passed=Resolve-Fixture ($history+@($received,$accept))
Assert-Task ($passed.delivery_status -eq 'accepted' -and $passed.accepted_at -like '*15:15*' -and $passed.submitted_at -like '*15:00*') '本人已提交的当轮周报缺少明确验收时点'
$returned=Resolve-Fixture ($history+@($received,$accept,$rework))
Assert-Task ($returned.id -ceq $stableId -and $returned.evidence_status -eq 'open' -and $returned.delivery_status -eq 'resubmit' -and
    $returned.date -eq '2026-11-27' -and $returned.time -eq '16:00' -and -not $returned.accepted_at -and
    ($returned.delivery_events.status -join ',') -eq 'submitted,feedback,accepted,resubmit') '重交要求未重新打开原项或丢失提交与验收历史'
foreach ($question in @('你的周报验收通过了吗？','如果验收通过就不用重交。','小李的周报验收通过。','周报验收条件：必须能复现。','周报不用重交了。','转发：请重交周报。')) {
    $check=New-TaskMessage no $question '2026-11-26T15:10:00+08:00' direct incoming peer
    $keep=Resolve-Fixture ($history+@($check))
    Assert-Task ($keep.Count -eq 1 -and $keep.evidence_status -eq 'submitted' -and -not $keep.accepted_at) "无依据的验收或重交：$question"
}
$incomingFile=New-TaskMessage 'incoming-file' '2026-11-26-校园小管家小组周报.docx' '2026-11-30T13:27:00+08:00' direct incoming teacher 示例大学小管家 test-account 老师
$incomingFile | Add-Member attachment_name '2026-11-26-校园小管家小组周报.docx'
$incomingFile | Add-Member message_kind file
$incomingOnly=Resolve-Fixture @($incomingFile)
Assert-Task ($incomingOnly.Count -eq 0) '没有分工证据的收到附件被当作本人待办或已交'
$question=New-TaskMessage 'question' '你本周周报交了没？' '2026-11-24T12:00:00+08:00' group outgoing project-group 小管家 test-account 我
$questionTasks=Resolve-Fixture @($question)
Assert-Task (-not @($questionTasks | Where-Object { $_.evidence_status -eq 'submitted' -or $_.ownership -eq 'mine' }).Count) '向组员催交的问题被当作本人已提交'
$refusal=New-TaskMessage 'refusal' '我来不了，你负责本周周报吧。' '2026-11-24T12:00:00+08:00' group outgoing project-group 小管家 test-account 我
Assert-Task ((Resolve-Fixture @($refusal))[0].ownership -eq 'review') '否定本人参与被当作本人承诺'
$thirdCancel=New-TaskMessage 'third-cancel' '小王你本周周报不用交了。' '2026-11-24T12:00:00+08:00' group outgoing project-group 小管家 test-account 我
Assert-Task ((Resolve-Fixture @($group,$mine,$reply,$thirdCancel))[0].evidence_status -eq 'open') '用户给第三者取消任务错误关闭本人的交付'

# 动作、交付对象、分工必须在同一语义上下文，不能从长消息各处凑成任务。
$noise=@(
    (New-TaskMessage 'noise-own-promise' '大家先约个开会时间，晚些我会把功能模块清单第一版发出。'),
    (New-TaskMessage 'noise-project-development' '大家先看看案例，后续一起完成小管家的开发。'),
    (New-TaskMessage 'noise-mechanism-question' '老师，知识库导入文档就会自动完成分块，存库吗？'),
    (New-TaskMessage 'noise-meeting' "各位同学今晚准备一下。`n会议时间：2026/11/27 19:00-19:45"),
    (New-TaskMessage 'noise-suggestion' '我感觉附上解决方案，尽量写清楚点，方便维护。'),
    (New-TaskMessage 'noise-code-review' '工作流做得不错，业务知识散在代码里，以后内容更换就得改代码。')
)
Assert-Task ((Resolve-Fixture $noise).Count -eq 0) '普通名词、他人承诺、机制问题或会议准备成为交付任务'
$cause=New-TaskMessage 'single-cause' '由于你们无法调整源码，接下来请整理出问题清单。'
$oneDeliverable=Resolve-Fixture @($cause)
Assert-Task ($oneDeliverable.Count -eq 1 -and $oneDeliverable.title -ceq '小管家 · 整理问题清单' -and
    $oneDeliverable.id -ceq (Get-ProjectTaskKey @('test-account','小管家','project-group','single-cause','清单'))) '约束被当作独立交付或更正后丢失原清单身份'
$both=Resolve-Fixture @((New-TaskMessage 'two-actions' '请你提交代码，并整理问题清单。'))
Assert-Task ($both.Count -eq 2 -and '小管家 · 代码' -cin $both.title -and '小管家 · 整理问题清单' -cin $both.title) '独立的并列交付被误删'
. (Join-Path (Split-Path -Parent $PSScriptRoot) 'scripts/project-changes.ps1')
$badRow=$oneDeliverable.PSObject.Copy()
$badRow.id='legacy-noise'; $badRow.title='小管家 · 由于你们无法调整源码'
$priorList=$oneDeliverable.PSObject.Copy()
$priorList.title='小管家 · 清单'
$rebuilt=Merge-ProjectTrackingSnapshot @($oneDeliverable) @($badRow,$priorList) @{updated='2026-11-23';comparison_version=1} @{project='小管家'} @{}
Assert-Task ($rebuilt.tasks.Count -eq 1 -and $rebuilt.tasks[0].title -ceq '小管家 · 整理问题清单') '刷新时旧的因果误拆又以来源缺失状态复活'
$minutes=New-TaskMessage 'minutes' "今天19:30开个会，确定分工。`n@同学甲 麻烦组长整理会议纪要，如果有同学没参会，把信息同步给其它同学。" '2026-11-20T09:00:00+08:00'
$minutesTask=Resolve-Fixture @($minutes)
Assert-Task ($minutesTask.Count -eq 1 -and $minutesTask[0].ownership -eq 'review' -and -not $minutesTask[0].date -and -not $minutesTask[0].time) '明确组长整理的会议纪要被删掉，或会议时刻成为纪要交付期限'
# 开发交付的分工、范围、验收、参考材料、改期和发送可以分散在连续消息中。
$dev=New-TaskMessage 'dev-1' '小管家本周的注册页交互原型你负责，周五交。' '2026-11-23T10:00:00+08:00' direct incoming developer
$devScope=New-TaskMessage 'dev-2' '只需要手机端，验收要能完成手机号校验、错误提示和成功跳转。' '2026-11-23T10:02:00+08:00' direct incoming developer
$devMaterial=New-TaskMessage 'dev-3' '这个原型的参考材料：https://example.invalid/register-spec' '2026-11-23T10:03:00+08:00' direct incoming developer
$devMove=New-TaskMessage 'dev-4' '由周五改成下周一下午3点交。' '2026-11-24T10:00:00+08:00' direct incoming developer
$devSent=New-TaskMessage 'dev-5' '已发送新版本。' '2026-11-30T10:00:00+08:00' direct outgoing developer 小管家 test-account 我
$devInitial=Resolve-Fixture @($dev)
Assert-Task ($devInitial[0].id -ceq (Get-ProjectTaskKey @('test-account','小管家','developer','dev-1','原型'))) '具体开发对象升级破坏旧版任务的人工状态身份'
$devMessages=@($dev,$devScope,$devMaterial,$devMove,$devSent)
$developed=Resolve-Fixture $devMessages
Assert-Task ($developed.Count -eq 1 -and $developed[0].title -match '注册页交互原型') '开发任务的实际对象丢失或补充消息被拆成新任务'
Assert-Task ($developed[0].id -eq $devInitial[0].id -and $developed[0].origins.Count -eq 5) '跨消息补充改变稳定身份或遗漏原始来源'
Assert-Task (($developed[0].requirements -join ';') -match '手机端.*验收.*手机号校验.*错误提示.*成功跳转') '开发范围与验收条件没有附入同一交付'
Assert-Task ($developed[0].material_clues.Count -eq 1) '开发参考材料没有附入交付'
Assert-Task ($developed[0].date -eq '2026-11-30' -and $developed[0].time -eq '15:00') '由旧日期改成新日期没有替换原期限'
Assert-Task ($developed[0].evidence_status -eq 'submitted' -and $developed[0].next_step -match '不代表交付已验收') '发送新版本未保留提交与验收的区别'
$devFile=New-TaskMessage 'dev-file' '注册页交互原型-v2.fig' '2026-11-30T10:00:00+08:00' direct outgoing developer 小管家 test-account 我
$devFile | Add-Member attachment_name '注册页交互原型-v2.fig'
$devFile | Add-Member message_kind file
$sentDevFile=Resolve-Fixture @($dev,$devMove,$devFile)
Assert-Task ($sentDevFile.Count -eq 1 -and $sentDevFile[0].evidence_status -eq 'submitted' -and $sentDevFile[0].origins.Count -eq 3 -and $sentDevFile[0].date -eq '2026-11-30') '在明确交付期限发送同一具体对象的原型文件未关联，或文件改变最终期限'
Assert-Task (($developed[0].requirements -join ';') -notmatch '由周五改成') '日期变更原话污染当前开发要求'
$repeated=Resolve-Fixture @($devMessages+$devMessages)
Assert-Task (($repeated | ConvertTo-Json -Depth 20 -Compress) -ceq ($developed | ConvertTo-Json -Depth 20 -Compress)) '重复采集改变任务、细节或来源'
$reverse=Resolve-Fixture @($devMessages[4..0])
Assert-Task (($reverse | ConvertTo-Json -Depth 20 -Compress) -ceq ($developed | ConvertTo-Json -Depth 20 -Compress)) '输入倒序改变提取结果'
$realRepeated=Resolve-Fixture @($notice,$collect,$notice,$collect)
Assert-Task ($realRepeated[0].collection_deadlines.Count -eq $real[0].collection_deadlines.Count) '重复采集叠加收材料期限'

$devMaybe=New-TaskMessage 'dev-maybe' '可能改成下周二吧。' '2026-11-24T11:00:00+08:00' direct incoming developer
$devTentative=Resolve-Fixture @($dev,$devScope,$devMove,$devMaybe)
Assert-Task ($devTentative.Count -eq 1 -and $devTentative[0].date -eq '2026-11-30' -and $devTentative[0].time -eq '15:00' -and $devTentative[0].ownership -eq 'mine' -and $devTentative[0].category -eq '待确认') '含糊改期覆盖明确期限/承诺，或未保留待核对边界'
$devTentativeTail=New-TaskMessage 'dev-maybe-tail' '小管家本周的注册页交互原型由周五改成下周二。可能还没定。' '2026-11-24T11:00:00+08:00' direct incoming developer
Assert-Task ((Resolve-Fixture @($dev,$devMove,$devTentativeTail))[0].date -eq '2026-11-30') '同一对象的后句不确定限定没有约束前句改期'
$scopeChange=New-TaskMessage 'dev-scope-change' '交付范围改成桌面端，验收标准改为能完成邮箱校验和成功跳转。' '2026-11-24T11:30:00+08:00' direct incoming developer
$scopeChanged=Resolve-Fixture @($dev,$devScope,$scopeChange)
Assert-Task ($scopeChanged.Count -eq 1 -and $scopeChanged[0].category -eq '我的待办' -and $scopeChanged[0].origins.Count -eq 3) '明确功能要求变更变成无日期改期或丢失变更出处'
Assert-Task (($scopeChanged[0].requirements -join ';') -match '桌面端.*邮箱校验' -and ($scopeChanged[0].requirements -join ';') -notmatch '只需要手机端|手机号校验') '明确替代后的开发要求仍混有失效旧要求'
Assert-Task ($scopeChanged[0].origins[1].source -match '只需要手机端') '旧要求没有留在原始来源供核对'
$scopeMaybe=New-TaskMessage 'dev-scope-maybe' '可能交付范围改成桌面端吧。' '2026-11-24T11:30:00+08:00' direct incoming developer
$scopeUncertain=Resolve-Fixture @($dev,$devScope,$scopeMaybe)
Assert-Task (($scopeUncertain[0].requirements -join ';') -match '只需要手机端' -and ($scopeUncertain[0].requirements -join ';') -match '待确认.*桌面端') '含糊功能新说法覆盖明确范围或没有标成待确认'
$scopeQuestion=New-TaskMessage 'dev-scope-question' '交付范围改成桌面端吗？' '2026-11-24T11:30:00+08:00' direct incoming developer
Assert-Task (((Resolve-Fixture @($dev,$devScope,$scopeQuestion))[0].requirements -join ';') -match '只需要手机端.*待确认.*桌面端') '询问改范围被认作明确替代'
$devNoChange=New-TaskMessage 'dev-nochange' '不用改成下周二，保持原期限。' '2026-11-24T11:00:00+08:00' direct incoming developer
$devKept=Resolve-Fixture @($dev,$devMove,$devNoChange)
Assert-Task ($devKept.Count -eq 1 -and $devKept[0].date -eq '2026-11-30' -and $devKept[0].category -eq '我的待办') '否定改期指令被当作新期限'
$devSecond=New-TaskMessage 'dev-second' '小管家下周的注册页交互原型你负责，周二交。' '2026-11-24T10:00:00+08:00' direct incoming developer
$devLogin=New-TaskMessage 'dev-login' '小管家本周的登录页交互原型你负责，周五交。' '2026-11-23T11:00:00+08:00' direct incoming developer
Assert-Task ((Resolve-Fixture @($dev,$devSecond,$devLogin)).Count -eq 3) '同类不同对象或同对象不同周次错误合并'
$parallel=New-TaskMessage 'parallel' '我负责注册页交互原型和登录页交互原型。' '2026-11-23T10:00:00+08:00' group outgoing development 小管家 test-account 我
$parallelTasks=Resolve-Fixture @($parallel)
Assert-Task ($parallelTasks.Count -eq 2 -and @($parallelTasks.id | Sort-Object -Unique).Count -eq 2 -and @($parallelTasks | Where-Object title -match '登录页交互原型').Count -eq 1) '同一消息的多个同类开发对象遗漏或共用人工状态身份'
$round1=New-TaskMessage 'round-1' '小管家第一轮注册页交互原型你负责。' '2026-11-23T10:00:00+08:00' direct incoming developer
$round2=New-TaskMessage 'round-2' '小管家第二轮注册页交互原型你负责。' '2026-11-23T11:00:00+08:00' direct incoming developer
Assert-Task ((Resolve-Fixture @($round1,$round2)).Count -eq 2) '明确不同轮次的同主题交付错误合并'
$name1=New-TaskMessage 'same-name' '我负责本周周报。' '2026-11-23T10:00:00+08:00' group outgoing group-a 同名项目 test-account 我
$name2=New-TaskMessage 'same-name' '我负责本周周报。' '2026-11-23T10:00:00+08:00' group outgoing group-b 同名项目 test-account 我
# 项目订阅名由入口保证唯一，分别提取；不同会话的首条来源不能碰撞人工状态身份。
Assert-Task ((Resolve-Fixture @($name1))[0].id -cne (Resolve-Fixture @($name2))[0].id) '独立提取的同名交付来源身份碰撞'

$devGroup=New-TaskMessage 'dev-group' '本周的注册页交互原型你负责，周五交。' '2026-11-23T10:00:00+08:00' group outgoing development 小管家 test-account 我
$groupDetail=New-TaskMessage 'dev-group-detail' '验收标准：空手机号不能继续，成功后显示欢迎页。' '2026-11-23T10:01:00+08:00' group incoming development
Assert-Task (((Resolve-Fixture @($devGroup,$groupDetail))[0].requirements -join ';') -match '空手机号不能继续') '同群连续的明确验收补充丢失'
$devGroupAnchor=New-TaskMessage 'dev-group-anchor' '本周的注册页交互原型请组长负责，周五交。' '2026-11-23T10:00:00+08:00' group incoming development
$devPrivateCommit=New-TaskMessage 'dev-private-commit' '小管家注册页交互原型我来做。' '2026-11-23T10:01:00+08:00' direct outgoing developer 小管家 test-account 我
$devCross=Resolve-Fixture @($devGroupAnchor,$devPrivateCommit)
Assert-Task ($devCross.Count -eq 1 -and $devCross[0].ownership -eq 'mine' -and $devCross[0].origins.Count -eq 2) '有明确项目及具体对象的私聊承诺没有合入群交付'
$undatedGroup=New-TaskMessage 'dev-undated' '本项目的注册页交互原型由我负责。' '2026-11-23T10:00:00+08:00' group outgoing development 星辰桥 test-account 我
$datedPrivate=New-TaskMessage 'dev-dated-private' '星辰桥的注册页交互原型，交付范围改为只做手机端，周五交。' '2026-11-23T10:01:00+08:00' direct incoming developer 星辰桥
$undatedJoined=Resolve-Fixture @($undatedGroup,$datedPrivate)
Assert-Task ($undatedJoined.Count -eq 1 -and $undatedJoined[0].origins.Count -eq 2 -and $undatedJoined[0].date -eq '2026-11-27' -and ($undatedJoined[0].requirements -join ';') -match '手机端') '未定期群分工与明确项目对象的首次私聊要求/期限未合并'
Assert-Task ((Resolve-Fixture @($datedPrivate)).Count -eq 1) '没有任何群来源时明确项目的单独私聊不能提取'
$datedOtherGroup=New-TaskMessage 'dev-dated-group' '注册页交互原型，交付范围改为只做手机端，周五交。' '2026-11-23T10:01:00+08:00' group incoming development-two 星辰桥
$groupJoined=Resolve-Fixture @($undatedGroup,$datedOtherGroup)
Assert-Task ($groupJoined.Count -eq 1 -and $groupJoined[0].origins.Count -eq 2 -and $groupJoined[0].date -eq '2026-11-27') '同项目另一群的具体同一对象要求没有合入未定期交付'
$genericPrivate=New-TaskMessage 'dev-generic-private' '星辰桥的原型，交付范围改为只做手机端，周五交。' '2026-11-23T10:01:00+08:00' direct incoming developer 星辰桥
$genericResult=Resolve-Fixture @($undatedGroup,$genericPrivate)
Assert-Task (@($genericResult | Where-Object { $_.id -ceq (Resolve-Fixture @($undatedGroup))[0].id -and $_.origins.Count -eq 1 -and -not $_.date }).Count -eq 1) '跨会话只有泛称原型的私聊被强合到具体开发对象'
$multiRoundPrivate=New-TaskMessage 'dev-multi-round' '小管家注册页交互原型，交付范围改为只做手机端，周五交。' '2026-11-23T12:00:00+08:00' direct incoming developer
$multiRoundResult=Resolve-Fixture @($round1,$round2,$multiRoundPrivate)
Assert-Task (@($multiRoundResult | Where-Object { $_.period -match '^round:' -and $_.origins.Count -eq 1 -and -not $_.date }).Count -eq 2) '多轮同一对象时无轮次私聊被任意合入一轮'
$ambiguousDetail=New-TaskMessage 'dev-ambiguous' '只需要手机端，验收要能点击按钮。' '2026-11-23T11:01:00+08:00' direct incoming developer
$ambiguousTasks=Resolve-Fixture @($dev,$devLogin,$ambiguousDetail)
Assert-Task (@($ambiguousTasks | Where-Object { ($_.requirements -join ';') -match '点击按钮' }).Count -eq 0) '多个并行对象时把无对象要求任意附入一个交付'
$chatter=@(
    (New-TaskMessage 'dev-chat-1' '周五去吃饭吧，周一见。' '2026-11-23T10:03:00+08:00' direct incoming developer),
    (New-TaskMessage 'dev-chat-2' '只需要一份晚餐，电影票参考这个链接。' '2026-11-23T10:04:00+08:00' direct incoming developer),
    (New-TaskMessage 'dev-chat-3' '你负责周五聚餐的菜单方案。' '2026-11-23T10:05:00+08:00' direct incoming developer),
    (New-TaskMessage 'dev-chat-4' '已发送新版本。' '2026-11-23T10:06:00+08:00' direct outgoing stranger 小管家 test-account 我)
)
$withChatter=Resolve-Fixture @(@($dev)+$chatter)
Assert-Task ($withChatter.Count -eq 1 -and $withChatter[0].origins.Count -eq 1 -and $withChatter[0].evidence_status -eq 'open') '同一私聊闲聊、无项目任务或别处发送消息串入项目交付'
$oldDetail=New-TaskMessage 'old-detail' '验收要能显示欢迎页。' '2026-12-01T11:00:00+08:00' direct incoming developer
Assert-Task ((Resolve-Fixture @($dev,$oldDetail))[0].origins.Count -eq 1) '过远的无对象补充错误挂入历史交付'
$team=New-TaskMessage 'launch' '本周周报26号交。' -Project 星辰桥
$assignment=New-TaskMessage 'lead' '星辰桥本周周报你负责汇总，26号提交。' '2026-11-23T11:00:00+08:00' direct incoming fixture-peer 星辰桥 test-account Example
$revision=New-TaskMessage 'new-day' '本周周报从26号改到27号下午三点提交。' '2026-11-23T11:10:00+08:00' -Project 星辰桥 -Conversation group-two
$shift=Resolve-Fixture @($team,$assignment,$revision)
Assert-Task ($shift.Count -eq 1 -and $shift[0].assignee -ceq '本人' -and $shift[0].origins.Count -eq 3 -and $shift[0].date -eq '2026-11-27' -and $shift[0].time -eq '15:00') '省略接收人的另群周报改期未落在同一交付上'
foreach ($invalidChange in @('本周周报改到28号？','本周周报从25号改到29号。','本周周报如果延期到30号再说。','张三的本周周报取消。','本周周报例会取消。','转发：本周周报取消。')) {
    $unverified=New-TaskMessage 'unverified' $invalidChange '2026-11-23T11:20:00+08:00' -Project 星辰桥
    $result=Resolve-Fixture @($team,$assignment,$revision,$unverified)
    Assert-Task ($result.Count -eq 1 -and $result[0].date -eq '2026-11-27' -and $result[0].evidence_status -eq 'open') "无权威变更被认作已决定：$invalidChange"
}
$stop=New-TaskMessage 'stop' '本周周报取消。' '2026-11-23T11:30:00+08:00' -Project 星辰桥
$stopped=Resolve-Fixture @($team,$assignment,$revision,$stop)
Assert-Task ($stopped.Count -eq 1 -and $stopped[0].evidence_status -eq 'cancelled' -and $stopped[0].origins[-1].message_id -ceq 'stop') '群内明确取消被漏掉'
Assert-Task ((Resolve-Fixture @($other))[0].assignee -ceq '小李') '明确被分配者昵称没有保留'
$replace=New-TaskMessage 'replace' '本周周报改到27号，取消原定的26号提交。' '2026-11-23T11:11:00+08:00' -Project 星辰桥
$replaced=Resolve-Fixture @($team,$assignment,$replace)
Assert-Task ($replaced.Count -eq 1 -and $replaced[0].date -eq '2026-11-27' -and $replaced[0].evidence_status -eq 'open') '撤销旧期限误作取消整份交付'
foreach ($person in @('小李','@小李 ')) {
    $change=New-TaskMessage 'change' "本周周报改由$($person)负责。" '2026-11-23T11:11:00+08:00' -Project 星辰桥
    $newOwner=Resolve-Fixture @($team,$assignment,$change)
    Assert-Task ($newOwner.Count -eq 1 -and $newOwner[0].assignee -ceq '小李' -and $newOwner[0].ownership -eq 'review' -and $newOwner[0].origins.Count -eq 3) '改派未保留原始分工或仍归本人'
}
$quoted=New-TaskMessage 'f' '我负责本周周报，已经提交了。' '2026-11-23T11:12:00+08:00' group outgoing group-two 星辰桥 test-account 消息原作者
$quoted | Add-Member nested_path '/0'
$quoted | Add-Member message_kind 'forwarded'
$forwardResult=Resolve-Fixture @($team,$quoted)
Assert-Task ($forwardResult.Count -eq 1 -and $forwardResult[0].ownership -eq 'review' -and $forwardResult[0].evidence_status -eq 'open') '本人转发他人的提交表述被记为本人提交'
$ask=New-TaskMessage 'request' '因为你们没有权限改代码，请整理出问题清单。' '2026-10-10T09:00:01+08:00' direct incoming peer
$mirror=New-TaskMessage 'packet' $ask.text '2026-10-10T09:00:01+08:00' group outgoing group
$mirror | Add-Member nested_path '/2'
$mirror | Add-Member message_kind 'forwarded'
$sheet=New-TaskMessage 'sheet' '问题清单_10.10.xlsx' '2026-10-10T09:50:00+08:00' direct outgoing peer
$sheet | Add-Member message_kind 'file'
$sheet | Add-Member attachment_name $sheet.text
$linked=Resolve-Fixture @($ask,$mirror,$sheet)
Assert-Task ($linked.Count -eq 1 -and $linked.delivery_status -eq 'submitted' -and -not $linked.tested_by -and $linked.submission_kind -ne 'relayed') '本人发文件只能证明提交，不能推断测试者或转交'
foreach ($case in 'wrong-chat','wrong-account','wrong-project','incoming','earlier','late','template','another-project','fake-file','forwarded-file','ambiguous','duplicate-time','wrong-author','wrong-second','minute-only','repeated-file') {
    $file=$sheet.PSObject.Copy()
    $copy=$mirror.PSObject.Copy()
    $rows=@($ask,$copy,$file)
    switch ($case) {
        'wrong-chat' { $file.conversation_id='other' }
        'wrong-account' { $file.account='second-account' }
        'wrong-project' { $file.project='另一个项目' }
        'incoming' { $file.direction='incoming' }
        'earlier' { $file.timestamp_ms=$ask.timestamp_ms-1000 }
        'late' { $file.timestamp_ms=$ask.timestamp_ms+86400000 }
        'template' { $file.text=$file.attachment_name='问题清单模板.xlsx' }
        'another-project' { $file.text=$file.attachment_name='问题清单_其他项目.xlsx' }
        'fake-file' { $file.message_kind='text'; $file.attachment_name=$null }
        'forwarded-file' { $file | Add-Member nested_path '/1' }
        'ambiguous' { $otherAsk=$ask.PSObject.Copy(); $otherAsk.message_id='later'; $otherAsk.timestamp_ms+=5000; $rows+=@($otherAsk) }
        'duplicate-time' { $same=$ask.PSObject.Copy(); $same.conversation_id='another'; $rows+=@($same) }
        'wrong-author' { $copy.sender='另一个人' }
        'wrong-second' { $copy.timestamp_ms+=1000 }
        'minute-only' { $copy.timestamp_ms-=1000; $copy | Add-Member time_precision 'minute' }
        'repeated-file' { $same=$file.PSObject.Copy(); $same.message_id='another-file'; $rows+=@($same) }
    }
    $blocked=@(Resolve-Fixture $rows | Where-Object evidence_status -eq submitted)
    Assert-Task (-not $blocked.Count) "错误附件或不唯一原话被确认提交 $case"
}
$pack=New-TaskMessage 'pack' '请你把本地的代码打包发给我，不是设计文档。' '2026-10-10T09:01:01+08:00' direct incoming peer
$zip=$sheet.PSObject.Copy()
$zip.text=$zip.attachment_name='小管家-前后端.zip'
$packed=Resolve-Fixture @($pack,$zip)
Assert-Task ($packed.Count -eq 1 -and $packed.title -match '打包提交代码' -and $packed.delivery_status -eq 'submitted') '压缩包未找到唯一在先要求，或把否定项另列为任务'
$foreign=$zip.PSObject.Copy()
$foreign.text=$foreign.attachment_name='其他项目-前后端.zip'
Assert-Task (-not @(Resolve-Fixture @($pack,$foreign)).Count) '其他项目附件错误关联未点名项目的私聊'
$dup=$pack.PSObject.Copy(); $dup.conversation_id='second'
$secondFile=$zip.PSObject.Copy(); $secondFile.conversation_id='second'
$parallel=@(Resolve-Fixture @($pack,$zip,$dup,$secondFile))
Assert-Task ($parallel.Count -eq 2 -and @($parallel | Where-Object { @($_.origins.conversation_id | Sort-Object -Unique).Count -ne 1 }).Count -eq 0) '同文跨私聊的两个交付互相污染'
$explicit=$pack.PSObject.Copy(); $explicit.text='小管家你把代码打包发给我'
$secondFile.text=$secondFile.attachment_name='小管家-代码.zip'
$isolated=Resolve-Fixture @($explicit,$secondFile)
Assert-Task ($isolated.Count -eq 1 -and $isolated.title -match '打包提交代码$' -and $isolated.origins.Count -eq 1 -and $isolated.evidence_status -eq 'open') '异会话文件绕过关联检查被认作已交'
'Project task synthetic checks passed'
