$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
. (Join-Path $project 'scripts/agenda-events.ps1')
. (Join-Path $project 'scripts/agenda-interviews.ps1')
. (Join-Path $project 'scripts/agenda-cli-read.ps1')

function Import-ProductionFunctions([string]$Script, [string[]]$Names) {
    $tokens = $null
    $errors = $null
    $path = Join-Path $project $Script
    $parsed = [Management.Automation.Language.Parser]::ParseFile($path,[ref]$tokens,[ref]$errors)
    if ($errors.Count) { throw "无法解析 $Script" }
    foreach ($node in $parsed.EndBlock.Statements) {
        if ($node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -in $Names) {
            [scriptblock]::Create($node.Extent.Text)
        }
    }
}

$sent = [DateTimeOffset]::new(2026,11,30,10,0,0,$agendaChina)
function New-TestNotice([string]$Id,[string]$Text,[int]$Minutes,[string]$Group='fixture') {
    $time = $sent.AddMinutes($Minutes)
    $origin = @{
        account='account'; conversation_id=$Group; group=$Group; message_id=$Id
        nested_path=''; forward_id=$null; timestamp_ms=$time.ToUnixTimeMilliseconds(); sent_at=$time.ToString('o')
    }
    Read-AgendaNotice $Text $time $origin
}

$original = New-TestNotice 'original' '数字信号处理测验：12月3日 14:00' 0
$move = New-TestNotice 'move' '数字信号处理测验从12月3日 14:00改为12月4日 09:30' 1
$cancel = New-TestNotice 'cancel' '数字信号处理测验取消：12月4日 09:30' 2
$since = $sent.AddDays(-7).ToUnixTimeMilliseconds()
$moved = @(Resolve-AgendaNotices @($original,$move) '2026-11-30' '2027-01-01' $since)
if ($moved.Count -ne 1 -or $moved[0].id -ne $original.id -or $moved[0].revision -ne 1 -or
    $moved[0].date -ne '2026-12-04' -or $moved[0].time -ne '09:30' -or $moved[0].title -match '12月3日') {
    throw '改期没有更新同一条日程，或标题仍显示原时间'
}
if (@(Resolve-AgendaNotices @($original,$move,$cancel) '2026-11-30' '2027-01-01' $since).Count -ne 0) {
    throw '已取消的日程仍显示'
}

$weekdayMove = New-TestNotice 'weekday-move' '数字信号处理测验改为12月4日（周五）09:30' 1
$weekdayResult = @(Resolve-AgendaNotices @($original,$weekdayMove) '2026-11-30' '2027-01-01' $since)
if ($weekdayResult.Count -ne 1 -or $weekdayResult[0].id -ne $original.id -or
    $weekdayResult[0].date -ne '2026-12-04' -or $weekdayResult[0].time -ne '09:30' -or $weekdayResult[0].origins.Count -ne 2) {
    throw '同一个日期的星期备注被当成另一次改期'
}
$conflict = New-TestNotice 'weekday-conflict' '数字信号处理测验改为12月4日（周四）09:30' 2
$ifCancelled = New-TestNotice 'if-cancel' "数字信号处理测验`n如果人数不足则取消" 3
$uncertainResult = @(Resolve-AgendaNotices @($original,$conflict,$ifCancelled) '2026-11-30' '2027-01-01' $since)
if ($conflict.action -ne 'review' -or $ifCancelled.action -ne 'review' -or
    -not ($uncertainResult | Where-Object { $_.id -eq $original.id -and $_.date -eq '2026-12-03' }) -or
    @($uncertainResult | Where-Object category -CEQ '待确认').Count -ne 2) {
    throw '星期冲突或条件取消错误地改动了原安排'
}

$second = New-TestNotice 'second' '数字信号处理测验：12月7日 15:00' 1
$ambiguous = New-TestNotice 'ambiguous' '数字信号处理测验改为12月8日 13:00' 2
$conditional = New-TestNotice 'conditional' '数字信号处理测验可能取消：12月3日 14:00' 3
$check = @(Resolve-AgendaNotices @($original,$second,$ambiguous,$conditional) '2026-11-30' '2027-01-01' $since)
if (@($check | Where-Object category -EQ '待确认').Count -ne 2 -or @($check | Where-Object category -EQ '安排').Count -ne 2) {
    throw '无法唯一匹配或未确定的通知改动了原日程'
}

$other = New-TestNotice 'other' '数字信号处理测验：12月3日 14:00' 0 'another'
if (@(Merge-AgendaEvents @((New-AgendaEvent $original),(New-AgendaEvent $other))).Count -ne 2) { throw '同名的不同群事项被覆盖' }
$original.forward_id = 'uuid:same-source'
$other.forward_id = 'uuid:same-source'
$merged = @(Merge-AgendaEvents @((New-AgendaEvent $original),(New-AgendaEvent $other)))
if ($merged.Count -ne 1 -or $merged[0].origins.Count -ne 2) { throw '同一转发缺少来源' }
$other.account='another-account'
if (@(Merge-AgendaEvents @((New-AgendaEvent $original),(New-AgendaEvent $other))).Count -ne 2) { throw '不同账号的同编号转发误并' }

$meeting=New-TestNotice 'class' '班会：明天下午三点半，地点：一教101' 0
$movedMeeting=New-TestNotice 'move-class' '班会改到后天下午四点，地点：二教202' 1
$maybe=New-TestNotice 'maybe' '班会取消？' 2
$cancelMeeting=New-TestNotice 'stop-class' '班会取消。' 3
$resolved=@(Resolve-AgendaNotices @($meeting,$meeting,$movedMeeting,$movedMeeting,$maybe) '2026-11-30' '2027-01-01' $since)
$formal=@($resolved | Where-Object category -eq '安排')
if ($meeting.time -ne '15:30' -or $resolved.Count -ne 2 -or $formal.Count -ne 1 -or $formal[0].location -ne '二教202' -or
    $formal[0].date -ne '2026-12-02' -or $formal[0].time -ne '16:00' -or $formal[0].origins.Count -ne 2 -or $formal[0].revision -ne 1) {
    throw '班会时间地点变更、重复采集或取消询问被错误处理'
}
if (@(Resolve-AgendaNotices @($meeting,$movedMeeting,$cancelMeeting) '2026-11-30' '2027-01-01' $since).Count) { throw '明确取消的班会仍在安排中' }

function Resolve-TestClass([object[]]$Rows,[string]$Today='2026-11-30') {
    @(Merge-AgendaEvents @(Resolve-AgendaNotices $Rows $Today '2027-02-28' $since))
}
$due=@(New-TestNotice 'dead' '2、作业提交时间：12月18日22时45分（周五）前提交电子档，暂不需要打印。' 0)
if ($due.Count -ne 1 -or $due[0].date -ne '2026-12-18' -or $due[0].time -ne '22:45' -or $due[0].category -ne '截止') { throw '时刻后的括号星期另造截止或抹掉钟点' }
$badWeek=New-TestNotice 'bad-week' '课程测验12月18日19:30（周四）' 0
if ($badWeek.action -ne 'review' -or $badWeek.date) { throw '时刻与星期矛盾被当作确定安排' }
$period=New-TestNotice 'period' '绘图大赛决赛时间拟定在12月7日—12月13日期间，具体安排另行通知。' 0
$ongoing=@(Resolve-TestClass @($period) '2026-12-09')
if ($period.Count -ne 1 -or $ongoing.Count -ne 1 -or $ongoing[0].date -ne '2026-12-07' -or $ongoing[0].end_date -ne '2026-12-13' -or $ongoing[0].category -ne '待确认') { throw '待定范围被拆分、误确认为本人安排或中途消失' }
if (@(Resolve-TestClass @($period) '2026-12-14').Count) { throw '过期的时间段仍在列表' }
$range=New-TestNotice 'range' ("校园数据挑战赛活动通知"+[char]10+"比赛时间（暂定）："+[char]10+'2027 年 1 月 12 日8:00 — 1 月 15 日14:30') 0
if ($range.Count -ne 1 -or $range.date -ne '2027-01-12' -or $range.time -ne '08:00' -or $range.end_date -ne '2027-01-15' -or $range.end_time -ne '14:30' -or $range.category -ne '待确认') { throw '跨年带时刻的日期范围丢失或没有沿用上行待定条件' }
$twoDates=@(New-TestNotice 'separate' '课程答辩安排：12月2日14:00、12月4日09:00分别进行。' 0)
if ($twoDates.Count -ne 2 -or $twoDates[0].end_date) { throw '两个独立场次被误作一个范围' }
$rules=@('请观众提前二十分钟进场。','报名成功后不得随意取消，如需取消请联系替补。','签到要求：提前到场，离场签退。','因故不能参赛将取消参赛资格。')
foreach ($rule in $rules) {
    if (@(New-TestNotice 'rule' ('活动通知'+[char]10+$rule) 0).Count) { throw '入场、签到和退报名规则误建日程' }
}
$optional=New-TestNotice 'optional' ((@('校园星光音乐夜','1⃣ 活动时间','12月3日（本周四）','晚上18:30-20:00')+$rules[0..2]) -join [char]10) 0
if ($optional.Count -ne 1 -or $optional.title -notmatch '音乐夜' -or $optional.category -ne '自愿' -or $optional.time -ne '18:30' -or
    $optional.end_time -ne '20:00' -or $optional.conditions.Count -ne 3 -or $optional.excerpt -notmatch '18:30-20:00') { throw '活动名称、报名限制或进场规则没有保存在同一条自愿活动' }
if (@(Resolve-TestClass @($optional) '2026-12-04').Count) { throw '过期活动被无日期的签到规则复活' }
$unknown=New-TestNotice 'later' '材料工程实验答辩具体时间待定，后续另行通知。' 0
if ($unknown.Count -ne 1 -or $unknown.category -ne '待确认' -or $unknown.date) { throw '真正未定时间的答辩被丢失' }
$dateKnown=New-TestNotice 'final-date' '材料工程实验答辩：12月8日09:00—12月10日12:00' 1
$dateCancelled=New-TestNotice 'no-date' '材料工程实验答辩取消。' 2
$known=@(Resolve-TestClass @($unknown,$dateKnown))
if ($known.Count -ne 1 -or $known[0].id -ne $unknown.id -or $known[0].category -ne '安排' -or $known[0].origins.Count -ne 2 -or
    @(Resolve-TestClass @($unknown,$dateCancelled)).Count -or @(Resolve-TestClass @($unknown,$dateKnown,$dateCancelled)).Count) {
    throw '同一答辩的待定版本在确认日期或取消后仍被恢复'
}
$otherPending=New-TestNotice 'other-later' '材料工程实验答辩具体时间待定。' 0 'other'
if (@(Resolve-TestClass @($otherPending,$dateKnown,$dateCancelled)).Count -ne 1) { throw '本群排期或取消改变了另一群的同名待定事项' }
$twoPhases=@(New-TestNotice 'rounds' (@('创意设计大赛','报名截止：12月7日18:00','决赛时间：12月9日—12月12日') -join [char]10) 0)
$roundUpdate=New-TestNotice 'round-change' ('创意设计大赛'+[char]10+'决赛时间改为12月10日—12月14日') 1
$roundCancel=New-TestNotice 'round-cancel' ('创意设计大赛'+[char]10+'决赛取消。') 2
$updatedPhases=@(Resolve-TestClass ($twoPhases+@($roundUpdate)))
$remainingPhases=@(Resolve-TestClass ($twoPhases+@($roundUpdate,$roundCancel)))
if ($updatedPhases.Count -ne 2 -or @($updatedPhases | Where-Object { $_.phase -eq '决赛' -and $_.category -eq '自愿' -and $_.end_date -eq '2026-12-14' }).Count -ne 1 -or
    $remainingPhases.Count -ne 1 -or $remainingPhases[0].phase -ne '报名') { throw '同名不同阶段的活动改期或取消影响了其他阶段' }
$signup=New-TestNotice 'apply' '创作大赛报名时间：12月2日 至 12月9日16:30' 0
if ($signup.Count -ne 1 -or $signup.date -ne '2026-12-09' -or $signup.time -ne '16:30' -or $signup.category -ne '自愿') { throw '自愿报名错误地变成本人强制安排或没有保留报名截止' }
$poster=New-TestNotice 'poster' (@('云帆大学2026年校园地图设计大赛活动公告','二、活动时间：','12月8日（周二）下午') -join [char]10) 1
$repeat=New-TestNotice 'duplicate' (@('云帆大学第三届校园地图设计大赛活动公告','活动时间：','12月8日（周二）下午') -join [char]10) 2
$finalist=New-TestNotice 'final' (@('公布校园地图设计大赛入围名单及决赛安排','决赛时间：12月8日（周二）下午2:30','决赛地点：讲堂甲') -join [char]10) 3
$contest=@(Resolve-TestClass @($poster,$repeat,$finalist))
if ($contest.Count -ne 1 -or $contest[0].origins.Count -ne 3 -or $contest[0].time -ne '14:30' -or $contest[0].location -ne '讲堂甲' -or $contest[0].category -ne '自愿' -or $contest[0].id -ne $poster.id) { throw '比赛通知与后续入围安排没有按同一活动补齐或误认本人入围' }
$different=New-TestNotice 'other-contest' '云帆大学校园地图设计大赛初赛时间：12月8日14:30' 4
$evening=New-TestNotice 'late' '云帆大学校园地图设计大赛决赛时间：12月8日19:30' 5
if (@(Resolve-TestClass @($poster,$repeat,$finalist,$different,$evening)).Count -ne 3) { throw '不同轮次、不同场次的比赛不能因同日被折叠' }
$required=New-TestNotice 'mandatory' '请全体同学务必参加安全培训，12月8日13:00，须提前十分钟签到。' 0
if ($required.Count -ne 1 -or $required.category -ne '安排' -or $required.time -ne '13:00') { throw '强制活动的提前签到规则盖过正式安排' }
$adjusted=New-TestNotice 'adjusted' '合唱报名截止时间改为12月1日（即明天）17:30' 0
if ($adjusted.action -ne 'move' -or $adjusted.date -ne '2026-12-01' -or $adjusted.time -ne '17:30' -or
    @(Resolve-TestClass @($adjusted) '2026-12-02').Count) { throw '相对日期补充说明拆出了过期改期提醒' }
$sameDayCondition=New-TestNotice 'conditional-date' '户外班会定于12月6日15:00，如果下雨则取消。' 0
if ($sameDayCondition.action -ne 'review' -or $sameDayCondition.date -ne '2026-12-06' -or $sameDayCondition.time -ne '15:00') { throw '有条件的取消丢了已给出的日期' }
$pendingPhase=@(New-TestNotice 'phase' (@('校园程序设计大赛通知','报名截止12月5日','决赛具体时间另行通知') -join [char]10) 0)
if ($pendingPhase.Count -ne 2 -or $pendingPhase[1].date -or $pendingPhase[1].phase -ne '决赛' -or $pendingPhase[1].category -ne '待确认') { throw '已知报名日不应遮掉独立的待定轮次' }
$unconfirmed=New-TestNotice 'original-phase' (@('校园程序设计大赛通知','决赛时间拟定12月7日到12月11日') -join [char]10) -1
$phaseView=@(Resolve-TestClass (@($unconfirmed)+$pendingPhase))
if ($phaseView.Count -ne 2 -or @($phaseView | Where-Object { $_.phase -eq '决赛' -and $_.origins.Count -eq 2 -and $_.end_date -eq '2026-12-11' }).Count -ne 1) { throw '同一轮次的待定通知未保留此前拟定范围和两处原话' }
$repeatRange=New-TestNotice 'extension' '电路答辩改到12月8日9:00—12月9日14:30' 1
$initialRange=New-TestNotice 'old-range' '电路答辩：12月5日9:00—12月6日14:30' 0
$movedRange=@(Resolve-TestClass @($initialRange,$repeatRange))
if ($movedRange.Count -ne 1 -or $movedRange[0].date -ne '2026-12-08' -or $movedRange[0].end_date -ne '2026-12-09') { throw '时间段改期未同步移动结束日期' }

# 仅对合成班级通知验证显示。身份、归并、来源仍依据原始消息及序号。
$cases=@(
    @('【“星光杯”——“远帆杯”创意设计大赛比赛通知】','决赛时间：12月8日14:30','星光杯·远帆杯创意设计大赛 · 决赛','自愿'),
    @('【晨风讲堂第6讲/社会教育中心系列讲座第20讲抽签结果通知】','活动时间：12月8日14:30','晨风讲堂第6讲/社会教育中心系列讲座第20讲抽签结果','待确认'),
    @('以下是  校园素养大赛子项目绘本朗读大赛 有效参与名单和决赛名单','决赛时间：12月8日14:30','校园素养大赛 · 绘本朗读大赛 · 参与及决赛名单','自愿'),
    @('轻工创新大赛（校赛）决赛要开始啦[庆祝][庆祝]🎉','决赛时间：12月8日14:30','轻工创新大赛（校赛） · 决赛','自愿'),
    @('以下是关于#2026年海岸大学越野跑比赛 的通知','比赛时间：12月8日14:30','2026年海岸大学越野跑比赛','自愿'),
    @('【2026-2027-1学期《海洋与生态》课程期末考试通知】','考试时间：12月8日14:30','2026-2027-1 《海洋与生态》期末考试','安排'),
    @('第十二届校园文化节之第八届大学生海洋保护挑战赛远航大学校内选拔赛开始报名啦❗❗❗','截止时间：12月8日14:30','第八届大学生海洋保护挑战赛远航大学校内选拔赛 · 报名截止','自愿')
)
$shown=@()
foreach ($case in $cases) {
    $id='class-card-'+$shown.Count
    $row=New-TestNotice $id ($case[0]+[char]10+$case[1]) 0
    $before=$row | ConvertTo-Json -Depth 8 -Compress
    $card=@(Resolve-TestClass @($row))
    $expectedId=Get-AgendaKey @('account','fixture',$id,'','0')
    if ($card.Count -ne 1 -or $card[0].id -cne $expectedId -or $card[0].title -cne $case[2] -or $card[0].category -cne $case[3] -or
        $card[0].origins[0].original_title -cne $case[0] -or $card[0].origins[0].excerpt -cne $case[1] -or
        $card[0].source -cne $case[1] -or $before -cne ($row | ConvertTo-Json -Depth 8 -Compress)) { throw "精简标题、身份或原话有误 $id $($card.title)" }
    $shown+=$card
}
$otherTrack=New-TestNotice 'other-track' ('校园素养大赛子项目音频剪辑大赛'+[char]10+'决赛时间：12月8日14:30') 2
$firstTrack=New-TestNotice 'first-track' ($cases[2][0]+[char]10+$cases[2][1]) 1
$sameLabel=New-TestNotice 'same-label' ('关于校园分享讲座的通知'+[char]10+'活动时间：12月8日14:30') 0 'other'
$localLabel=New-TestNotice 'local-label' ('【校园分享讲座通知】'+[char]10+'活动时间：12月8日14:30') 1
if (@(Resolve-TestClass @($otherTrack,$firstTrack)).Count -ne 2 -or
    @(Resolve-TestClass @($sameLabel,$localLabel)).Count -ne 2) { throw '同名显示标题合并了不同子项目或会话' }
$optDeadline=New-TestNotice 'opt-deadline' (@('【摄影作品征集通知】','报名截止：12月8日14:30','报名成功后全体同学必须到场。') -join [char]10) 0
$attendeeOnly=New-TestNotice 'opt-sign' '教学观摩培训报名截止12月8日14:00，报名成功后全体同学必须签到，取消报名需告知。' 0
$singleSignup=New-TestNotice 'signup-point' '摄影比赛报名时间：12月8日（周二）14:00' 0
if ($attendeeOnly.category -ne '自愿' -or (Resolve-TestClass @($singleSignup)).title -match '截止' -or
    (Resolve-TestClass @($signup)).title -notmatch '报名截止') { throw '签到规则或括号星期误造全员报名要求或截止时间' }
$allDeadline=New-TestNotice 'all-deadline' '实践培训：全体同学务必完成报名，报名截止12月8日14:30' 0
$requiredAttendance=New-TestNotice 'attend-all' '实践讲座：全体同学必须参加，报名截止12月8日14:30' 0
if ($requiredAttendance.category -ne '待确认' -or $requiredAttendance.review_reason -notmatch '全员参加') { throw '明确全员参加、报名范围未明的活动不可标自愿或强制报名' }
$audience=New-TestNotice 'audience' '活动通知：请全体新生12月8日14:00参加心理讲座。' 0
if ($optDeadline.category -ne '自愿' -or $allDeadline.category -ne '截止' -or
    (Resolve-TestClass @($audience)).title -notmatch '全体新生.*心理讲座') { throw '报名者须到场被误当全员报名，或强制范围丢失' }
$askMember=New-TestNotice 'attend' '校园文化活动：12月8日14:30，是否参加？' 0
if ($shown[1].review_reason -notmatch '名单' -or $shown[0].review_reason -or
    (Resolve-TestClass @($askMember)).review_reason -notmatch '是否参加' -or
    (Resolve-TestClass @($unknown)).review_reason -notmatch '日期未定' -or
    (Resolve-TestClass @($badWeek)).review_reason -notmatch '星期' -or
    (Resolve-TestClass @($sameDayCondition)).review_reason -notmatch '是否取消') { throw '待确认原因与原通知不符' }

$lectureHeading='【北风讲堂第9讲/校园发展系列讲座第25讲抽签结果通知】'
$coursework='作业要求：所有参会学生须于12月11日（星期五）15:00前，在课程平台本班“课后/练习”处提交本次讲座作业。缺勤和未完成作业的同学不能获得学分。'
$lectureRows=@(New-TestNotice 'two-actions' (@($lectureHeading,'讲座时间：12月9日19:30—20:50','地点：橙园礼堂','18:45—19:15 持学生证现场签到。',$coursework) -join [char]10) 1)
$lectureView=@(Resolve-TestClass $lectureRows)
$lecture=$lectureView[0]
$work=$lectureView[1]
if ($lectureView.Count -ne 2 -or $lecture.location -cne '橙园礼堂' -or $lecture.conditions[0] -notmatch '现场签到' -or
    $work.title -cne '北风讲堂第9讲 · 讲座作业截止' -or $work.date -ne '2026-12-11' -or $work.time -ne '15:00' -or
    $work.category -ne '待确认' -or $work.review_reason -notmatch '仅适用于参会学生' -or $work.review_reason -match '缺勤|缺席|名单' -or
    $work.location -cne '课程平台本班“课后/练习”' -or $work.conditions -match '签到|礼堂' -or $work.conditions[0] -notmatch '学分' -or
    $work.source -cne $coursework -or $work.origins[0].original_title -cne $lectureHeading -or $work.origins[0].excerpt -cne $coursework -or
    $work.id -cne (Get-AgendaKey @('account','fixture','two-actions','','1')) -or
    (Resolve-TestClass $lectureRows '2026-12-11').id -ne $work.id) { throw '同一通知内的讲座时间、课后作业渠道、适用人群或出处互相串用' }
$inline=@(New-TestNotice 'same-line' (@('【秋风讲堂第12讲通知】','讲座地点：白鹭大厅','讲座时间：12月8日19:00；作业要求：参加讲座的同学请于12月10日18:00前将听讲心得上传至云课堂本课程。') -join [char]10) 0)
$inlineView=@(Resolve-TestClass $inline)
if ($inlineView.Count -ne 2 -or $inlineView[0].category -ne '安排' -or $inlineView[0].location -ne '白鹭大厅' -or
    $inlineView[1].location -ne '云课堂本课程' -or $inlineView[1].title -notmatch '听讲心得截止' -or $inlineView[1].review_reason -notmatch '参加讲座') { throw '同行多项安排没有按各自的日期和动作分开' }
$unplaced=New-TestNotice 'no-platform' (@('校外实践培训通知','地点：大学堂','参训学生12月10日18:00前提交培训作业。') -join [char]10) 0
if ($unplaced.location -or $unplaced.review_reason -notmatch '参训学生') { throw '缺少提交地点时挪用了培训会场' }
$menu=New-TestNotice 'menu' '安全讲座作业提交截止12月8日18:00，请在课程平台“提交/测验”处上传讲座作业。' 0
$posterDrop=New-TestNotice 'poster-drop' '平面设计比赛12月11日18:00前提交作品至课程平台“作业/考试”。' 0
if ($menu.location -cne '课程平台“提交/测验”' -or (Resolve-TestClass @($menu)).title -cne '安全讲座作业截止' -or
    $posterDrop.phase -match '作业') { throw '误把渠道菜单里的作业或提交二字当成交付物或操作' }

$examText='本学期《环境工程（2）（4）》课程期末考试将于2027年1月6日（星期三）13:30-24:00在星河课堂进行线上考试（每位考生的答题时长为45分钟）'
$exam=Resolve-TestClass @(New-TestNotice 'online-exam' $examText 0)
if ($exam.title -cne '《环境工程（2）（4）》期末考试' -or $exam.date -ne '2027-01-06' -or $exam.time -ne '13:30' -or
    $exam.end_date -ne $exam.date -or $exam.end_time -ne '24:00' -or $exam.location -cne '星河课堂（线上考试）' -or
    $exam.conditions.Count -ne 1 -or $exam.conditions[0] -cne '每位考生的答题时长为45分钟' -or
    $exam.source -cne $examText -or $exam.category -ne '安排') { throw '考试窗口、线上平台或个人答题时长没有据实保留' }
foreach ($invalidClock in '24:00','24:00-03:00','10:00-24:01','10:00-24:00:01') {
    $bad=New-TestNotice 'invalid-clock' ('通识考试：12月9日'+$invalidClock) 0
    if ($bad.category -ne '待确认' -or $bad.end_time -or $bad.time -eq '24:00' -or
        ($invalidClock.StartsWith('24') -and $bad.time)) { throw "无效时刻被确认为合法考试时间 $invalidClock" }
}
$longWindow=New-TestNotice 'two-day-exam' '艺术考试：12月8日14:00至12月9日24：00' 0
if ($longWindow.time -ne '14:00' -or $longWindow.end_date -ne '2026-12-09' -or $longWindow.end_time -ne '24:00') { throw '跨日窗口末端的 24:00 被丢弃或改为下一日' }

$peer=@{account='fixture-account';chat='fixture-direct';kind='direct';configured_name='面试联系人'}
if ((Get-AgendaClock '写一点说明') -or (Get-AgendaClock '第一时间提交') -or (Get-AgendaClock '周四下午四点') -ne '16:00' -or (Get-AgendaClock '晚上七点') -ne '19:00') { throw '中文点数缺少时间语境或丢失下午时段' }
if ((Get-InterviewCompany '北辰公司：明天北京时间下午三点面试可以吗？') -cne '北辰公司') { throw '公司后的时间误作名称' }
function New-InterviewMessage([int]$Number,[string]$Text,[string]$Direction='incoming') {
    @{id="m$Number";kind='text';direction=$Direction;timestamp_ms=$sent.AddMinutes($Number).ToUnixTimeMilliseconds()
        sender_id=if ($Direction -eq 'incoming') {'peer'} else {'owner'};sender_name=$Direction;text=$Text}
}
$intro=New-InterviewMessage 1 '北辰公司面试，按北京时间。'
$ask=New-InterviewMessage 2 '明天下午三点方便吗？'
$yes=New-InterviewMessage 3 '可以，确认参加。' outgoing
$change=New-InterviewMessage 4 '面试改到下午四点可以吗？'
$ok=New-InterviewMessage 5 '好的。' outgoing
$stop=New-InterviewMessage 6 '这次面试取消了。'
$offered=@(Read-AgendaInterviews $peer @($intro,$ask))
if ($offered.Count -ne 1 -or $offered[0].category -ne '待确认' -or $offered[0].time -ne '15:00') {throw '询问面试时间被当成已约定'}
$confirmed=@(Read-AgendaInterviews $peer @($intro,$ask,$yes))
if ($confirmed.Count -ne 1 -or $confirmed[0].category -ne '安排' -or $confirmed[0].origins[-1].outer_direction -ne 'outgoing') {throw '本人明确同意后没有确认面试或丢失本人证据'}
$tentative=@(Read-AgendaInterviews $peer @($intro,$ask,$yes,$change))
if ($tentative[0].time -ne '15:00' -or $tentative[0].pending.time -ne '16:00' -or $tentative[0].category -ne '待确认') { throw '单方改期覆盖已约定时刻' }
$changed=@(Read-AgendaInterviews $peer @($change,$intro,$ask,$yes,$ask,$ok,$ok))
$shortChange=@(Read-AgendaInterviews $peer @($intro,$ask,$yes,(New-InterviewMessage 4 '改到四点可以吗？'),$ok))
if ($shortChange.Count -ne 1 -or $shortChange[0].time -ne '16:00' -or $shortChange[0].revision -ne 1) { throw '同日双方确认的四点没有沿用下午时段' }
$display=@(Merge-AgendaEvents @(Resolve-AgendaNotices $changed '2026-11-30' '2027-01-01' $since))
if ($display.Count -ne 1 -or $display[0].id -ne $confirmed[0].id -or $display[0].time -ne '16:00' -or $display[0].category -ne '安排' -or $display[0].origins.Count -ne 5) { throw '双方确认的改期没有合并为同一场面试' }
$ended=@(Read-AgendaInterviews $peer @($intro,$ask,$yes,$change,$ok,$stop))
$offer=New-InterviewMessage 1 '北辰公司，岗位：后端工程师，第一轮面试，联系人：王老师，所需材料：简历、作品集。腾讯会议：https://example.invalid/call，明天北京时间下午三点可以吗？'
$nextOffer=New-InterviewMessage 4 '北辰公司，第二轮面试，北京时间后天下午四点可以吗？'
$otherOffer=New-InterviewMessage 6 '星河公司，第一轮面试，北京时间后天下午五点可以吗？'
$meetings=@(Read-AgendaInterviews $peer @($offer,$yes,$nextOffer,$ok,$otherOffer,(New-InterviewMessage 7 '可以' outgoing)))
$calendar=@(Merge-AgendaEvents @(Resolve-AgendaNotices $meetings '2026-11-30' '2027-01-01' $since))
if ($calendar.Count -ne 3 -or @($calendar | Where-Object category -eq '安排').Count -ne 3 -or
    $calendar[0].interview.position -ne '后端工程师' -or $calendar[0].interview.round -ne '一面' -or $calendar[0].interview.contact -ne '王老师' -or
    $calendar[0].interview.materials -ne '简历、作品集' -or $calendar[0].interview.meeting_link -ne 'https://example.invalid/call' -or
    $calendar[1].interview.round -ne '二面' -or $calendar[2].interview.company -ne '星河公司') { throw '面试跨公司或轮次混合，或详细资料未进入可读取的日历' }
if (@(Read-AgendaInterviews $peer @((New-InterviewMessage 1 ('转发案例：'+$offer.text)),$yes)).Count -or
    @(Read-AgendaInterviews @{kind='group';chat='g';account='a'} @($offer,$yes)).Count) { throw '转发案例或群聊进入面试' }
if ($ended[0].status -ne 'cancelled' -or $ended[0].origins[-1].action -ne 'cancel' -or @(Resolve-AgendaNotices $ended '2026-11-30' '2027-01-01' $since).Count) { throw '面试取消后仍有安排或缺取消证据' }
foreach ($case in @(
    @($ask,$yes),
    @((New-InterviewMessage 1 '北辰公司面试，明天下午三点方便吗？'),$yes),
    @((New-InterviewMessage 1 '北京时间明天下午三点面试可以吗？'),$yes),
    @((New-InterviewMessage 1 '北辰公司面试，明天美东时间下午三点方便吗？'),$yes),
    @($intro,$ask,(New-InterviewMessage 3 '可以。')),
    @($intro,$ask,(New-InterviewMessage 3 '可以吗？' outgoing)),
    @($intro,$ask,(New-InterviewMessage 3 '可以，但是还得再看看。' outgoing)),
    @($intro,$ask,(New-InterviewMessage 3 '可以，我不确定。' outgoing)),
    @($intro,$ask,(New-InterviewMessage 3 '可以，先发一下材料。' outgoing)),
    @($intro,$ask,(New-InterviewMessage 3 '你收到附件了吗？'),$ok),
    @($intro,$ask,(New-InterviewMessage 3 '北辰公司面试，北京时间明天下午五点也可以。'),$ok)
)) {
    $reviews=@(Read-AgendaInterviews $peer $case)
    if (-not $reviews.Count -or @($reviews | Where-Object category -eq '安排').Count) { throw "缺少确认或有歧义的面试没有保留待确认：$($case.text)" }
}

foreach ($def in (Import-ProductionFunctions 'scripts/update-agenda.ps1' @('Read-AgendaSourceState','Read-MessageNotices'))) { . $def }
$target = @{account='account';chat='fixture';configured_name='作业群'}
$outer = $sent.AddMinutes(9)
$message = @{
    id='outer-card'; timestamp_ms=$outer.ToUnixTimeMilliseconds(); kind='forwarded'
    sender_id='forwarder-id'; sender_name='转发者'; direction='incoming'
    forwarded=@{records=@(@{
        sender='中间层'; forwarded=@{records=@(@{
            sender='原发言者'; source_time_seconds=$sent.ToUnixTimeSeconds()
            text='数字信号处理测验：12月3日 14:00'
        })}
    })}
}
$notice = Read-MessageNotices $target $message
$origin = (Merge-AgendaEvents @((New-AgendaEvent $notice))).origins[0]
if ($origin.message_id -ne 'outer-card' -or $origin.nested_path -ne '/0/0' -or
    $origin.outer_timestamp_ms -ne $outer.ToUnixTimeMilliseconds() -or
    $origin.sent_at -ne '2026-11-30 10:00 +08:00' -or $origin.outer_sender_id -ne 'forwarder-id' -or
    $origin.outer_sender_name -ne '转发者' -or $origin.outer_direction -ne 'incoming' -or
    $origin.source_sender_name -ne '原发言者') {
    throw '日程来源混淆了外层转发者、原发言者或两层时间'
}
$ownNotice = Read-MessageNotices $target @{
    id='own-message'; timestamp_ms=$sent.ToUnixTimeMilliseconds(); kind='text'
    sender_id='owner'; sender_name='本人'; direction='outgoing'; text='数字信号处理测验：12月3日 14:00'
}
if ($ownNotice.outer_direction -ne 'outgoing' -or $ownNotice.outer_sender_id -ne 'owner' -or
    $ownNotice.source_sender_name -ne '本人' -or $ownNotice.nested_path) {
    throw '普通消息来源未保留本人方向或误标为转发'
}
if ($moved[0].origins[0].outer_sender_id) { throw '旧缓存缺失的来源身份被写成已知值' }

$oldExitCode = $global:LASTEXITCODE
try {
    # A matching code alone cannot establish that this run reached the source tail.
    $cli = { $global:LASTEXITCODE = 1; '{"code":"E_HISTORY_INCOMPLETE"}' }
    $partial = Read-AgendaSourceState @{account='a';chat='c'}
    if ($partial.read_completed -or $partial.state -eq '已读取' -or $partial.code -ne 'E_HISTORY_INCOMPLETE') { throw '仅凭错误码宣称本轮读取完成' }

    $fixtureCoverage = @{
        history=@{cursor='h';complete=$false;traversed_end=$true;coverage=@{reached_end=$true;newest_timestamp_ms=100;gaps=@('SOURCE_CLIENT_LOAD_UNVERIFIED:fixture','SOURCE_CAPTURE_NONATOMIC:fixture')}}
        incremental=@{cursor='i';complete=$false;traversed_end=$true;coverage=@{reached_end=$true;newest_timestamp_ms=200;gaps=@('SOURCE_CLIENT_LOAD_UNVERIFIED:fixture','SOURCE_CAPTURE_NONATOMIC:fixture')}}
    }
    $fixtureHistory = @{code='E_HISTORY_INCOMPLETE';module='core';stage='history'}
    $fixtureExit = 1
    $fixtureCoverageExit = 0
    $fixtureCoverageMalformed = $false
    $fixtureCalls = [Collections.Generic.List[string]]::new()
    $cli = {
        param([string]$Command)
        $fixtureCalls.Add($Command)
        if ($Command -eq 'history') { $global:LASTEXITCODE=$fixtureExit; $fixtureHistory | ConvertTo-Json -Depth 6 -Compress }
        elseif ($Command -eq 'coverage') {
            $global:LASTEXITCODE=$fixtureCoverageExit
            if($fixtureCoverageMalformed){'{broken-json'}else{$fixtureCoverage | ConvertTo-Json -Depth 6 -Compress}
        }
        else { throw 'fixture拒绝访问其他CLI命令' }
    }
    $bounded = Read-AgendaSourceState @{account='a';chat='c'}
    if (-not $bounded.read_completed -or $bounded.state -eq '已读取' -or $bounded.read_evidence.gaps.Count -ne 2 -or
        $bounded.read_evidence.newest_archived_timestamp_ms -ne 200 -or ($fixtureCalls -join ',') -ne 'history,coverage') {
        throw '本轮已读到本机来源尾部被误判为旧归档，或完整范围警告丢失'
    }
    $fixtureCoverage.incremental.traversed_end = $false
    if ((Read-AgendaSourceState @{account='a';chat='c'}).read_completed) { throw '增量尚未遍历结束却宣称本轮已读完' }
    $fixtureCoverage.incremental.traversed_end = $true
    $fixtureCoverage.history.coverage.gaps += 'SOURCE_MESSAGE_DECODE_FAILED'
    if ((Read-AgendaSourceState @{account='a';chat='c'}).read_completed) { throw '消息解码缺口被当成只有历史边界未验证' }
    $fixtureCoverage.history.coverage.gaps = @()
    $fixtureCoverage.incremental.coverage.gaps = @()
    $fixtureCoverage.history.complete = $true
    $fixtureExit = 0
    $fixtureHistory = $fixtureCoverage.history
    $complete = Read-AgendaSourceState @{account='a';chat='c'}
    if (-not $complete.read_completed -or $complete.state -ne '已读取') { throw '完整来源未正常标记' }
    $fixtureCoverageExit = 1
    $coverageFailed=Read-AgendaSourceState @{account='a';chat='c'}
    if ($coverageFailed.read_completed -or $coverageFailed.read_diagnostic.code -ne 'E_AGENDA_COVERAGE_EXIT') { throw '覆盖命令失败未保留具体诊断' }
    $fixtureCoverageExit = 0
    $fixtureCoverageMalformed=$true
    $coverageMalformed=Read-AgendaSourceState @{account='a';chat='c'}
    if ($coverageMalformed.read_completed -or $coverageMalformed.read_diagnostic.code -ne 'E_AGENDA_COVERAGE_JSON') { throw '覆盖 JSON 解析失败未保留具体诊断' }
    $fixtureCoverageMalformed=$false
    $fixtureExit = 1
    $fixtureHistory = @{code='SOURCE_AUTH_FAILED';module='database_source';stage='capture'}
    $fixtureCalls.Clear()
    $failed = Read-AgendaSourceState @{account='a';chat='c'}
    if ($failed.read_completed -or $failed.state -notlike '同步失败*' -or ($fixtureCalls -join ',') -ne 'history') { throw '来源失败被旧checkpoint误判为本轮成功' }
    $fixtureCalls.Clear()
    if ((Read-AgendaSourceState @{account='a';chat='c'} -ArchiveOnly).read_completed -or $fixtureCalls.Count) { throw '仅使用已有归档被当成读取了当前来源' }
} finally {
    $global:LASTEXITCODE = $oldExitCode
}

# 原生子进程的协议字节不跟随调用方的 CP936 解码，stderr 也不得混进 stdout JSON。
$nativeCli=(Get-Process -Id $PID).Path
$priorEncoding=[Console]::OutputEncoding
try {
    [Console]::OutputEncoding=[Text.Encoding]::GetEncoding(936)
    $nativeJson='{"history":{"traversed_end":true,"coverage":{"reached_end":true,"gaps":["SOURCE_CLIENT_LOAD_UNVERIFIED:中文范围未核实"]}}}'
    $payloadBase64=[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($nativeJson))
    $nativeCode='$b=[Convert]::FromBase64String("'+$payloadBase64+'");$s=[Console]::OpenStandardOutput();$s.Write($b,0,$b.Length)'
    $encoded=[Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($nativeCode))
    $legacyReply=(& $nativeCli -NoProfile -NonInteractive -EncodedCommand $encoded) -join [Environment]::NewLine
    if($legacyReply -ceq $nativeJson){throw 'CP936 合成反例未产生旧读取路径的解码差异'}
    $nativeReply=Invoke-AgendaCliRead $nativeCli @('-NoProfile','-NonInteractive','-EncodedCommand',$encoded)
    $parsed=$nativeReply.stdout | ConvertFrom-Json
    if($nativeReply.exit_code -ne 0 -or $nativeReply.stdout -cne $nativeJson -or $parsed.history.coverage.gaps[0] -cne 'SOURCE_CLIENT_LOAD_UNVERIFIED:中文范围未核实') {throw '隐藏原生子进程的 UTF-8 JSON 被调用方代码页破坏'}
    $errorJson='{"code":"E_HISTORY_INCOMPLETE","module":"core","stage":"history","message":"中文边界诊断"}'
    $errorBase64=[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($errorJson))
    $nativeCode='$b=[Convert]::FromBase64String("'+$errorBase64+'");$s=[Console]::OpenStandardError();$s.Write($b,0,$b.Length);exit 1'
    $encoded=[Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($nativeCode))
    $nativeReply=Invoke-AgendaCliRead $nativeCli @('-NoProfile','-NonInteractive','-EncodedCommand',$encoded)
    if($nativeReply.exit_code -ne 1 -or $nativeReply.stdout -or $nativeReply.stderr -cne $errorJson){throw '原生错误流与标准输出没有分别按 UTF-8 保全'}
} finally {[Console]::OutputEncoding=$priorEncoding}

# Exercise the real scheduled entry in a project-local fixture. Its update script
# emits synthetic metadata only; no live CLI, chats or Task Scheduler are touched.
$fixtureRoot = Join-Path $project ('.tmp/agenda-regression-' + [Guid]::NewGuid().ToString('N'))
try {
    $fixtureScripts = Join-Path $fixtureRoot 'scripts'
    [void][IO.Directory]::CreateDirectory($fixtureScripts)
    Copy-Item -LiteralPath (Join-Path $project 'scripts/run-scheduled-agenda.ps1') -Destination $fixtureScripts
    [IO.File]::WriteAllText((Join-Path $fixtureScripts 'update-agenda.ps1'), 'Get-Content -LiteralPath (Join-Path (Split-Path -Parent $PSScriptRoot) "fixture.json") -Raw')
    $fixtureInput = Join-Path $fixtureRoot 'fixture.json'
    $scheduled = Join-Path $fixtureScripts 'run-scheduled-agenda.ps1'
    $source = @{name='fixture';state='本机可读记录已更新，完整范围未验证';diagnostic_code='E_HISTORY_INCOMPLETE';last_fresh_at=$null;last_read_at='2026-11-30T10:02:00+08:00';read_completed=$true;read_evidence=$bounded.read_evidence}
    foreach ($case in @(
        @{state='本机可读记录已更新，完整范围未验证';read=$true;status='partial';exit=2},
        @{state='同步失败，使用已有归档';read=$false;status='partial';exit=2},
        @{state='已读取';read=$true;status='updated';exit=0}
    )) {
        $source.state = $case.state
        $source.read_completed = $case.read
        [IO.File]::WriteAllText($fixtureInput, (@{sources=@($source)} | ConvertTo-Json -Depth 8))
        & (Get-Process -Id $PID).Path -NoProfile -File $scheduled
        $code = $LASTEXITCODE
        $receipt = Get-Content -LiteralPath (Join-Path $fixtureRoot 'data/agenda/last-run.json') -Raw | ConvertFrom-Json
        if ($code -ne $case.exit -or $receipt.status -ne $case.status -or
            $receipt.sources[0].read_completed -ne $case.read -or $receipt.sources[0].last_read_at -ne $source.last_read_at -or
            $null -ne $receipt.sources[0].last_fresh_at -or $receipt.sources[0].read_evidence.gaps.Count -ne 2) {
            throw '定时入口混淆本轮读取、历史范围或完整更新状态'
        }
    }
    $paused = @{name='暂停来源';project='暂停项目';state='项目已暂停，沿用已有快照';refresh_state='paused'}
    $snap = @{project='暂停项目';updated=$null;enabled=$false;refresh_state='paused';changes_current=$false}
    [IO.File]::WriteAllText($fixtureInput, (@{sources=@($source,$paused);project_snapshots=@($snap)} | ConvertTo-Json -Depth 8))
    & (Get-Process -Id $PID).Path -NoProfile -File $scheduled
    $code=$LASTEXITCODE
    $receipt=Get-Content -LiteralPath (Join-Path $fixtureRoot 'data/agenda/last-run.json') -Raw | ConvertFrom-Json
    if ($code -ne 0 -or $receipt.projects.Count -ne 1 -or $null -ne $receipt.projects[0].change_count) {
        throw '暂停的项目被误报为本轮失败或零变化'
    }
} finally {
    if (Test-Path -LiteralPath $fixtureRoot) {
        $resolved = (Resolve-Path -LiteralPath $fixtureRoot).ProviderPath
        $temporaryRoot = [IO.Path]::GetFullPath((Join-Path $project '.tmp')) + [IO.Path]::DirectorySeparatorChar
        if (-not $resolved.StartsWith($temporaryRoot,[StringComparison]::OrdinalIgnoreCase)) { throw 'fixture清理路径越界' }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}

foreach ($def in (Import-ProductionFunctions 'scripts/export-chat.ps1' @('Read-RecordXml','Get-XmlValue','Read-Quote','Read-Forward','Read-MessageBody'))) { . $def }
$record = '<recordinfo><datalist><dataitem datatype="1"><datadesc>内层正文</datadesc></dataitem></datalist></recordinfo>'
$sample = '<msg><appmsg><type>19</type><recordinfo><datalist><dataitem datatype="17"><recordxml><![CDATA[' +
    $record + ']]></recordxml></dataitem></datalist></recordinfo></appmsg></msg>'
$exported = Read-MessageBody @{kind='other';text=$sample}
if ($exported.forwarded.records[0].forwarded.records[0].text -ne '内层正文') { throw '嵌套转发正文未解出' }
$padded = Read-MessageBody @{kind='other';text=$sample.PadRight($sample.Length + 2,[char]0)}
if ($padded.kind -ne 'forwarded' -or $padded.forwarded.records[0].forwarded.records[0].text -ne '内层正文') { throw 'XML 尾端的空字符导致合法转发丢失' }
foreach ($invalid in @($sample.Insert(3,[string][char]0),($sample + 'bad'))) {
    if ((Read-MessageBody @{kind='other';text=$invalid}).kind -eq 'forwarded') { throw '非法 XML 内容被当成尾部填充' }
}
$reference = Read-MessageBody @{kind='other';text='<msg><appmsg><type>57</type><refermsg><type>1</type><svrid>123</svrid><content>引文</content></refermsg></appmsg></msg>'}
if ($reference.quote.server_id -ne '123' -or $reference.quote.text -ne '引文') { throw '引用丢失身份或正文' }
'Agenda and export regression checks passed'
