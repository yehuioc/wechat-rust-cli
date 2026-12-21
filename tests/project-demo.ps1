# 仅构造内存消息。正式导出、刷新与底稿读回在 project-delivery.ps1 中覆盖。
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot '../scripts/project-tasks.ps1')
function Assert-Demo($Ok,$Reason) { if (-not $Ok) { throw $Reason } }
function New-DemoRecord($Id,$Seconds,$Text,$Chat='review-room',$Kind='text',$Direction='outgoing') {
    $direct=$Chat -in 'first-contact','second-contact'
    [pscustomobject]@{
        project='林业问答'; account='sandbox'; conversation_id=$Chat; message_id=$Id; message_kind=$Kind
        sender_id=if ($Direction -eq 'outgoing') {'self'} else {'contact'}
        group=if ($Chat -eq 'review-room') {'课题评审群'} else {$Chat}
        kind=if ($direct) {'direct'} else {'group'}; direction=$Direction; text=$Text
        timestamp_ms=([DateTimeOffset]'2026-04-19T15:05:00+08:00').AddSeconds($Seconds).ToUnixTimeMilliseconds()
    }
}
function Get-DemoSample {
    New-DemoRecord ask 0 '组长，把上次试用的咨询网页截几张图（回答前、回答中、生成结果），发到课题评审群，简单说一下功能，并艾特甲导师' first-contact text incoming
    New-DemoRecord response 1500 '好，我晚点发' first-contact
    foreach ($i in 1..5) { New-DemoRecord "pic-$i" 16300 $null review-room image }
    New-DemoRecord describe 16305 '用户从网页端输入问题，界面先显示等待反馈，再由系统给出回复。'
    New-DemoRecord mention 16315 ('@甲导师'+[char]0x2005)
}
function Resolve-DemoSample($Records) {
    Resolve-ProjectTasks -Messages $Records -Today '2026-05-02'
}
function Get-ExtendedDemoSample {
    $records=@(Get-DemoSample)
    $records[0].text='组长，麻烦把咨询网页截几张图（回复前、回复中、回复后），发群里，解释一下操作，并艾特示例甲老师。'
    $records[1].text='好的，晚点发'
    $records[7].text='在网页端提问“哪里可以看课表？”，提问后有加载提示，再在当前界面显示系统回复。'
    $records[8].text='@示例甲'
    $records
    New-DemoRecord reason 39 '示例甲老师上次未能到场，一直没看到演示效果，有点急' first-contact text incoming
    New-DemoRecord emoji 40 '[表情]' first-contact other incoming
    New-DemoRecord random 16300 $null other-room image
}
$extended=@(Get-ExtendedDemoSample)
[array]::Reverse($extended)
$full=@(Resolve-DemoSample $extended)
Assert-Demo ($full.Count -eq 1 -and $full[0].ownership -eq 'mine' -and $full[0].delivery_status -eq 'submitted' -and
    ($full[0].origins.message_id -join ',') -ceq 'ask,response,pic-1,pic-2,pic-3,pic-4,pic-5,describe,mention' -and
    $full[0].origins[-1].source -ceq '@示例甲' -and -not $full[0].accepted_at) '补述、表情和省略称呼时应按时间归并，保留九条实际依据'
$compact=@(Get-ExtendedDemoSample)
$compact[0].text=$compact[0].text.Replace('回复后','回复后、别的页面')
$compact[9].text='示例甲老师上回没参会，看不到效果有些着急'
$compact[10].text=$null
$compact[1].text='好晚点发'
Assert-Demo ((Resolve-DemoSample $compact).delivery_status -eq 'submitted') '情绪说明连接在效果之后或表情没有文字时误切断承诺'
$overlap=@(Get-ExtendedDemoSample)
$overlap+=@(New-DemoRecord another 100 '把新页面截图发群里，介绍一下并艾特示例甲老师' first-contact text incoming)
$unresolved=@(Resolve-DemoSample $overlap | Where-Object title -match '演示截图和说明')
Assert-Demo ($unresolved.Count -eq 2 -and @($unresolved | Where-Object ownership -eq mine).Count -eq 0) '连续两个要求共用一句未点名的承诺'
$interruptions=[ordered]@{
    '同一人另有新分工'={ $s[9].text='示例甲老师没参加演示，记得把本周周报发给我' }
    '无关话题'={ $s[9].text='今晚一起吃饭吧' }
    '姓名包含'={ $s[9].text='示例甲乙老师上次未能到场，一直没看到演示效果' }
    '转述他人'={ $s[9].text='他转述说，示例甲老师没有看到演示效果' }
    '换发言人'={ $s[9].sender_id='third' }
    '引用的内容'={ $s[9].message_kind='quote' }
    '其他类型实有话题'={ $s[10].text='顺带帮我发份采购表' }
    '本人已先答复其他话题'={ $s+=@(New-DemoRecord previous 50 '会议我刚参加完' first-contact) }
    '收到新要求才承诺'={ $s+=@(New-DemoRecord change 70 '另外，把系统手册发给我' first-contact text incoming) }
    '同秒收到新分工'={ $s+=@(New-DemoRecord zzz 1500 '也帮我写份申请' first-contact text incoming) }
    '中间有转发'={ $s+=@(New-DemoRecord card 110 $null first-contact forwarded incoming) }
}
foreach ($case in $interruptions.Keys) {
    $s=@(Get-ExtendedDemoSample)
    . $interruptions[$case]
    $kept=@(Resolve-DemoSample $s | Where-Object title -match '演示截图和说明')
    Assert-Demo ($kept.Count -eq 1 -and $kept[0].ownership -eq 'review' -and $kept[0].origins.Count -eq 1) "跨话题误认领 $case"
}
foreach ($address in '@示例甲乙','@小示例甲','@示例','@示例甲老师助理','@示例甲 @示例甲老师','转述 @示例甲','@示例甲主任') {
    $s=@(Get-ExtendedDemoSample)
    $s[8].text=$address
    $incomplete=@(Resolve-DemoSample $s)
    Assert-Demo ($incomplete[0].ownership -eq 'mine' -and $incomplete[0].delivery_status -eq 'open') '姓名包含、转述或歧义提醒未被拦截'
}
$source=@(Get-DemoSample)
$demo=@(Resolve-DemoSample ($source+@($source[2])))
Assert-Demo ($demo.Count -eq 1 -and $demo[0].delivery_status -eq 'submitted' -and $demo[0].origins.Count -eq 9 -and
    -not $demo[0].accepted_at -and $demo[0].requirements[0] -ceq $source[0].text) '独立图片被合并、重复回查增加图片、要求丢失或误判验收'
$roleOnly=@(Resolve-DemoSample @($source[0]))
Assert-Demo ($roleOnly[0].ownership -eq 'review' -and $roleOnly[0].review_reason -match '承诺') '头衔无本人答复时误认领'
$implicit=@(Get-DemoSample)
$implicit[0].text='组长，把昨天开发的咨询网页截几张图（回复前、回复中、回复后），发群里，解释下用户操作，艾特一下甲导师看一下。'
$implicit[1].text='好的，晚点我发'
$implicit+=@(New-DemoRecord random 16000 $null other-room image)
$matched=@(Resolve-DemoSample $implicit)
Assert-Demo ($matched.Count -eq 1 -and $matched[0].delivery_status -eq 'submitted' -and
    $matched[0].origins.Count -eq 9 -and 'random' -cnotin $matched[0].origins.message_id -and -not $matched[0].date) '未点名的项目群未按唯一整组证据确认，或把历史描述当作交付期限'
$noMention=@(Get-DemoSample)[0..7]
$noMention[0].text='麻烦把咨询网页截图发到课题评审群，顺带介绍下问答功能。'
$noMentionTask=@(Resolve-DemoSample $noMention)
Assert-Demo ($noMentionTask[0].delivery_status -eq 'submitted' -and $noMentionTask[0].delivery_events[0].message_id -ceq 'describe') '没有指定提醒对象的交付应以说明为最后一项证据'
$bound=@(foreach ($id in 'review-room','duplicate') {
    [pscustomobject]@{account='sandbox';configured_name='课题评审群';chat=$id;kind='group'}
})
foreach ($idx in (0,1,@(0,1))) {
    $scoped=@(Resolve-ProjectTasks -Messages $source -Today '2026-05-02' -ProjectTargets $bound[$idx])
    Assert-Demo (($scoped[0].delivery_status -eq 'submitted') -eq ($idx.Count -eq 1 -and $idx[0] -eq 0)) '同名群或未绑定会话被认作指定群'
}
$separate=@(Resolve-DemoSample ($source+@(
    New-DemoRecord weekly 1700 '林业问答本周周报你负责汇总，20号提交。' first-contact text incoming
    New-DemoRecord code 1800 '林业问答，请把本地代码打包发给我' first-contact text incoming
    New-DemoRecord joke 16330 '快来验收一下呀' review-room text incoming
)))
Assert-Demo ($separate.Count -eq 3 -and @($separate | Where-Object evidence_status -eq submitted).Count -eq 1 -and
    @($separate | Where-Object { $_.title -notmatch '演示截图和说明' -and 'demo_image' -in $_.origins.evidence_role }).Count -eq 0) '截图证据与周报、部署包或玩笑串联'
$badCases=[ordered]@{
    '没有本人承诺'={ $s[1].text='收到' }
    '只有祈使句'={ $s[1].text='发群里' }
    '私聊中别人承诺'={ $s[1].direction='incoming' }
    '其他私聊里的承诺'={ $s[1].conversation_id='second-contact' }
    '询问未定'={ $s[1].text='要晚点发吗' }
    '只答应发送'={ $s=$s[0..1] }
    '缺说明'={ $s=$s[0..6+8] }
    '缺提醒'={ $s=$s[0..7] }
    '提醒其他人'={ $s[8].text='@甲导师助理' }
    '对提醒对象说发错'={ $s[8].text='@甲导师 发错了' }
    '无关照片'={ $s[7].text='这是出差时的几张风景照。' }
    '无关页面'={ $s[7].text='登录页面选择手机号，点击获取验证码，显示操作结果。' }
    '过后才解释'={ $s[7].timestamp_ms+=600000 }
    '转发收录的图片'={ foreach ($p in $s[2..6]) { $p | Add-Member nested_path '/0' } }
    '他人发图'={ foreach ($p in $s[2..6]) { $p.direction='incoming' } }
    '其他账号'={ foreach ($p in $s[2..8]) { $p.account='another' } }
    '另一个项目'={ foreach ($p in $s[2..8]) { $p.project='另一项研发' } }
    '群名不符'={ foreach ($p in $s[2..8]) { $p.group='项目闲聊群' } }
    '跨群拼解释和提醒'={ foreach ($p in $s[7..8]) { $p.conversation_id='second-room' } }
    '北京时间次日'={ foreach ($p in $s[2..8]) { $p.timestamp_ms+=18000000 } }
    '同一个编号回放'={ foreach ($p in $s[2..6]) { $p.message_id='pic-1' } }
    '只有两张却要求三个阶段'={ $s[0].text=$implicit[0].text; $s=$s[0..3+7..8] }
    '明确要求更多图片'={ $s[0].text=$s[0].text.Replace('几张','六张') }
    '一个批次对应两份指派'={
        $extra=@(Get-DemoSample)[0..1]
        foreach ($p in $extra) { $p.conversation_id='second-contact' }
        $s+=$extra
    }
    '未点名群且两组都吻合'={
        $s[0].text=$s[0].text.Replace('发到课题评审群','发群里')
        $extra=@(Get-DemoSample)[2..8]
        foreach ($p in $extra) { $p.conversation_id='other-group'; $p.group='内部群' }
        $s+=$extra
    }
}
foreach ($case in $badCases.Keys) {
    $s=@(Get-DemoSample)
    . $badCases[$case]
    $tasks=@(Resolve-DemoSample $s)
    Assert-Demo ($tasks.Count -and -not @($tasks | Where-Object { $_.delivery_status -ne 'open' -or $_.submitted_at -or $_.accepted_at }).Count) "误报已交或丢失要求 $case"
}
foreach ($badRequest in '请不要截图发到课题评审群，也不用说明','例如，把搜索页面截图发到课题评审群并介绍一下','我来截图发群里，再简单介绍') {
    $s=@(Get-DemoSample)
    $s[0].text=$badRequest
    Assert-Demo (-not @(Resolve-DemoSample $s | Where-Object title -match '演示截图和说明').Count) '否定、举例或别人负责的要求误建本人交付'
}
'project-demo passed'
