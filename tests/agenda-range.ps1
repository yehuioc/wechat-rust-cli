# 仅运行项目 .tmp 中的副本。虚拟北京时间、会话和来源，绝不调用实际计划任务。
$ErrorActionPreference='Stop'
$project=Split-Path -Parent $PSScriptRoot
. (Join-Path $project 'scripts/agenda-cli-read.ps1')
. (Join-Path $project 'scripts/project-tracking-store.ps1')
. (Join-Path $project 'scripts/project-changes.ps1')
$tmp=Join-Path $project '.tmp'
$dir=Join-Path $tmp ('agenda-range-'+[guid]::NewGuid().ToString('N'))
$scripts=Join-Path $dir 'scripts'
$agenda=Join-Path $dir 'data/agenda'
function Assert-Range([bool]$Value,[string]$Message) { if (-not $Value) { throw $Message } }
function New-Sample($Id,$When,$Text) {
    @{id=$Id; timestamp_ms=([DateTimeOffset]($When+':00+08:00')).ToUnixTimeMilliseconds()
      text=$Text; kind='text'; direction='incoming'; sender_id='sample';sender_name='示例'}
}
function Invoke-SampleDay([string]$When,[switch]$Offline) {
    [IO.File]::WriteAllText((Join-Path $dir 'clock.txt'),$When+':00+08:00')
    [IO.File]::WriteAllText((Join-Path $dir 'input.json'),(ConvertTo-Json -InputObject @{rows=$rows;fail=$Offline.IsPresent} -Depth 6))
    $reply=Invoke-AgendaCliRead (Get-Process -Id $PID).Path @('-NoProfile','-NonInteractive','-File',(Join-Path $scripts 'run-scheduled-agenda.ps1'))
    $receipt=Get-Content -LiteralPath (Join-Path $agenda 'last-run.json') -Raw | ConvertFrom-Json -DateKind String
    $period=if ([int]$When.Substring(11,2) -ge 18) {'evening'} else {'morning'}
    $code=if ($Offline) {2} else {0}
    $status=if ($Offline) {'partial'} else {'updated'}
    Assert-Range ($reply.exit_code -eq $code -and $receipt.status -eq $status -and -not $reply.stdout -and -not $reply.stderr) "离线入口结果异常 $When $($receipt.error) $($reply.stderr)"
    $saved=Get-Content -LiteralPath (Join-Path $agenda 'agenda.json') -Raw | ConvertFrom-Json -Depth 64 -DateKind String
    Assert-Range ($saved.updated -ceq $When.Replace('T',' ') -and $receipt.briefing_date -ceq $When.Substring(0,10) -and
        $saved.briefing.period -eq $period -and $receipt.briefing_period -eq $period) '回执时点和持久化简报不一致'
    $saved
}
try {
    [void][IO.Directory]::CreateDirectory($scripts)
    [void][IO.Directory]::CreateDirectory($agenda)
    foreach ($file in 'run-scheduled-agenda.ps1','update-agenda.ps1','agenda-cli-read.ps1','agenda-events.ps1','agenda-interviews.ps1','agenda.html',
        'project-agenda-source.ps1','project-tracking-store.ps1','project-changes.ps1','project-personal.ps1','project-work.ps1','project-tasks.ps1','project-delivery.ps1') {
        Copy-Item -LiteralPath (Join-Path $project "scripts/$file") -Destination $scripts
    }
    $update=Join-Path $scripts 'update-agenda.ps1'
    $code=[IO.File]::ReadAllText($update).Replace('[DateTimeOffset]::UtcNow.ToOffset($agendaChina)', '([DateTimeOffset](Get-Content -LiteralPath (Join-Path $PSScriptRoot "../clock.txt") -Raw))')
    $code=$code.Replace('target\x86_64-pc-windows-msvc\release\wechat-cli.exe','scripts/mock-cli.ps1')
    Assert-Range ($code.Contains('../clock.txt') -and $code.Contains('scripts/mock-cli.ps1') -and -not $code.Contains('wechat-cli.exe')) '未隔离测试时钟或来源'
    [IO.File]::WriteAllText($update,$code)
    [IO.File]::WriteAllText((Join-Path $agenda 'subscriptions.json'),'[{"account":"fixture","chat":"class","kind":"group","configured_name":"合成班群"}]')
    [IO.File]::WriteAllText((Join-Path $scripts 'mock-cli.ps1'),@'
param([string]$Command)
$global:LASTEXITCODE=0
if ($Command -eq 'history') { '{"complete":true}'; return }
if ($Command -eq 'coverage') { '{"history":{"traversed_end":true,"complete":true,"coverage":{"reached_end":true,"gaps":[]}}}'; return }
throw "非预期的合成来源请求 $Command"
'@)
    [IO.File]::WriteAllText((Join-Path $scripts 'export-chat.ps1'),@'
param([string]$Account,[string]$ConversationId,[DateTimeOffset]$Since,[switch]$RecordsOnly)
$fixture=Get-Content -LiteralPath (Join-Path $PSScriptRoot '../input.json') -Raw | ConvertFrom-Json
if ($fixture.fail) { throw '样本故障' }
if ($Account -ne 'fixture' -or $ConversationId -ne 'class' -or -not $RecordsOnly) { throw '会话范围错误' }
$clock=[DateTimeOffset](Get-Content -LiteralPath (Join-Path $PSScriptRoot '../clock.txt') -Raw)
if ($Since.Date -ne $clock.Date.AddDays(-21)) { throw '不得扩大班群回查范围' }
$fixture.rows | Where-Object { $_.timestamp_ms -ge $Since.ToUnixTimeMilliseconds() -and $_.timestamp_ms -le $clock.ToUnixTimeMilliseconds() }
'@)
    $nl=[char]10
    $rows=@(
        (New-Sample span '2026-09-01T07:01' ('材料工艺答辩：10月5日08:00—10月9日14:00'+$nl+'请提前十分钟入场。'))
        (New-Sample open '2026-09-01T07:02' '语言考试：10月5日—10月9日')
        (New-Sample cancel '2026-09-01T07:03' '演示设备培训：10月5日—10月9日')
        (New-Sample cancel2 '2026-09-01T07:04' '演示设备培训取消')
        (New-Sample move '2026-09-01T07:05' '群体实验讲座：10月5日08:00—10月9日14:00')
        (New-Sample move2 '2026-09-01T07:06' '群体实验讲座从10月5日08:00—10月9日14:00改为10月13日08:30—10月14日17:30')
        (New-Sample expired '2026-09-01T07:07' '图纸培训：10月5日09:00—10月9日16:00')
        (New-Sample expired2 '2026-09-01T07:08' '图纸培训从10月5日09:00—10月9日16:00改为9月28日08:00')
        (New-Sample multi1 '2026-09-01T07:09' '课程设计培训：10月5日08:00—10月7日18:00')
        (New-Sample multi2 '2026-09-01T07:10' '课程设计培训：10月5日08:00—10月8日18:00')
        (New-Sample multi3 '2026-09-01T07:11' '课程设计培训10月5日08:00—10月7日18:00取消')
        (New-Sample single '2026-10-06T07:01' '现代科技讲座：10月6日08:00')
        (New-Sample same '2026-10-06T07:02' '物理实验活动：10月6日08:00—18:30')
        (New-Sample opt '2026-10-06T07:03' ('【关于材料创新大赛的通知】'+$nl+'决赛时间：10月6日—10月8日'+$nl+'观众请提前签到。</script>'))
        (New-Sample tentative '2026-10-06T07:04' ('校园比赛'+$nl+'决赛时间暂定10月6日—10月8日。'))
        (New-Sample pending '2026-10-06T07:05' '文化讲座时间另行通知。')
        (New-Sample day '2026-10-06T07:06' '紧急实验会议：10月6日09:00—10月8日17:00')
        (New-Sample day2 '2026-10-06T13:00' '紧急实验会议取消。')
        (New-Sample changed '2026-10-06T13:05' '课程设计培训从10月5日08:00—10月8日18:00改为10月5日08:00—10月7日16:00')
        (New-Sample online '2026-10-06T07:07' '林业考试：10月11日12:30-24:00在松林平台参加线上考试（每人作答时长为50分钟）')
        (New-Sample work '2026-10-06T07:08' ('校园讲堂第3讲抽签结果通知'+$nl+'地点：大礼堂'+$nl+'签到要求：持学生证进场。'+$nl+'参会同学须于10月7日16:00前，在课堂平台“练习”处提交讲座作业。'))
    )
    $first=Invoke-SampleDay '2026-09-01T09:00'
    $start=Invoke-SampleDay '2026-10-05T09:00'
    $am=Invoke-SampleDay '2026-10-06T09:00'
    $span=($first.events | Where-Object message_id -eq 'span').id
    $open=($first.events | Where-Object message_id -eq 'open').id
    Assert-Range ($span -and $open -and $span -in $start.briefing.events_today -and $start.sources[0].records -eq 0 -and
        $span -in $am.briefing.events_today -and $span -in $am.briefing.events_tomorrow -and $open -in $am.briefing.events_today) '原通知超出回查窗口后，跨日事项在首日或中间日期消失'
    Assert-Range (-not @($am.events | Where-Object { $_.message_id -in 'cancel','cancel2','expired','expired2','move','multi1','multi3' }).Count -and
        ($am.events | Where-Object message_id -eq 'move2').origins.Count -eq 2 -and
        ($am.events | Where-Object message_id -eq 'move2').date -eq '2026-10-13' -and
        @($am.events | Where-Object message_id -eq 'multi2').Count -eq 1) '已取消或改期的旧版本重现，或误删了另一场同起点培训'
    $index=@{}
    foreach ($e in $am.events) { $index[$e.message_id]=$e.id }
    Assert-Range ($index.same -in $am.briefing.events_today -and $index.single -in $am.briefing.events_today -and
        $index.day -in $am.briefing.events_today -and $index.opt -notin $am.briefing.events_today -and $index.opt -notin $am.briefing.events_tomorrow -and
        $index.tentative -in $am.briefing.events_review -and $index.pending -in $am.briefing.events_review -and $am.briefing.today.Count -eq 0) '单日、待确认、自愿与本人事项未分开'
    $optChange=$am.briefing.event_changes | Where-Object event_id -eq $index.opt
    $pendingChange=$am.briefing.event_changes | Where-Object event_id -eq $index.pending
    $workChange=$am.briefing.event_changes | Where-Object event_id -eq $index.work
    Assert-Range ($workChange.review_reason -match '参会同学' -and $workChange.location -ceq '课堂平台“练习”' -and
        $workChange.title -ceq '校园讲堂第3讲 · 讲座作业截止' -and -not $workChange.conditions.Count -and
        $index.work -notin $am.briefing.events_tomorrow -and $index.work -in $am.briefing.events_review) '简报错用了会场、签到条件或将听讲人作业认作全员交付'
    Assert-Range ($optChange.title -ceq '材料创新大赛 · 决赛' -and -not $optChange.review_reason -and
        $pendingChange.title -ceq '文化讲座' -and $pendingChange.review_reason -match '日期未定') '早间简报未传递简短标题或核对原因'
    Assert-Range ($optChange.phase -eq '决赛' -and $optChange.category -eq '自愿' -and $optChange.end_date -eq '2026-10-08' -and $optChange.conditions.Count -eq 1) '简报缺阶段或参加条件'
    $adjusted=Get-Content -LiteralPath (Join-Path $agenda 'agenda.json') -Raw | ConvertFrom-Json -Depth 64 -DateKind String
    ($adjusted.events | Where-Object id -eq $index.opt).conditions=@('参赛者需签到。')
    ($adjusted.events | Where-Object id -eq $span).end_time='15:30'
    ($adjusted.events | Where-Object id -eq $index.tentative).phase='初赛'
    Update-AgendaPersonalView $adjusted @{} ([DateTimeOffset]'2026-10-06T11:00:00+08:00') -Previous $am
    $edits=@($adjusted.briefing.event_changes | Where-Object kind -eq 'changed')
    Assert-Range ($edits.Count -eq 3 -and ($edits | Where-Object event_id -eq $index.opt).conditions[0] -eq '参赛者需签到。' -and
        ($edits | Where-Object event_id -eq $span).end_time -eq '15:30' -and
        ($edits | Where-Object event_id -eq $index.tentative).phase -eq '初赛') '仅改条件、阶段或结束时刻未记录有效变化'
    Update-AgendaPersonalView $adjusted @{} ([DateTimeOffset]'2026-10-14T11:00:00+08:00') -PreserveChanges
    Assert-Range (-not $adjusted.briefing.events_review.Count -and $span -notin $adjusted.briefing.events_today -and
        $index.move2 -in $adjusted.briefing.events_today) '本地重算简报没有处理已过期的活动或未定通知'

    # 在 Node 中执行刚生成的页面脚本。仅模拟需要的 DOM 和时钟，不打开窗口。
    $js=Join-Path $dir 'check.cjs'
    [IO.File]::WriteAllText($js,@'
const fs = require('node:fs'), vm = require('node:vm'), assert = require('node:assert/strict');
const html=fs.readFileSync(process.argv[2],'utf8'), scripts=[...html.matchAll(/<script>([\s\S]*?)<\/script>/g)];
assert.equal(scripts.length,1);
function load(when) {
  const els={};
  const make=()=>({children:[],dataset:{},append(...items){this.children.push(...items)},
    replaceChildren(){this.children=[]},setAttribute(k,v){this[k]=v}});
  for (const [,id] of html.matchAll(/ id="([^"]+)"/g)) els[id]=make();
  class Clock extends Date { static now(){return Date.parse(when+':00+08:00')} }
  vm.runInNewContext(scripts[0][1],{Date:Clock,document:{createElement:make,getElementById:id=>els[id]}});
  return els;
}
const text=e=>[e.textContent,...e.children.map(text)].join(' ');
const am=load('2026-10-06T09:00');
assert.match(text(am.agenda),/10\/05 08:00 至 10\/09 14:00/);
assert.match(text(am.agenda),/10\/06 08:00 至 18:30/);
assert.match(text(am.agenda),/请提前十分钟入场/);
assert.match(text(am.optional),/材料创新大赛 · 决赛/);
assert.doesNotMatch(text(am.optional.children[0].children[0]),/通知|【|】/);
assert.match(text(am.optional),/【关于材料创新大赛的通知】/);
assert.match(text(am.optional),/观众请提前签到。<\/script>/);
assert.match(text(am.review),/文化讲座/);
assert.match(text(am.review),/日期未定/);
assert.match(text(am.review),/时间尚未确定/);
assert.match(text(am.review),/校园讲堂第3讲 · 讲座作业截止/);
assert.match(text(am.review),/课堂平台“练习”/);
assert.doesNotMatch(text(am.review),/大礼堂|持学生证进场/);
const late=text(load('2026-10-11T23:59').agenda);
assert.match(late,/10\/11 12:30 至 24:00/);
assert.match(late,/松林平台（线上考试）/);
assert.match(late,/每人作答时长为50分钟/);
assert.doesNotMatch(text(load('2026-10-12T00:00').agenda),/林业考试/);
assert.doesNotMatch(text(am.agenda),/材料创新大赛|校园比赛|演示设备|图纸培训/);
assert.match(text(am.week.children[1]),/6 项/);
assert.match(text(am.week.children[2]),/4 项/);
am.week.children[2].onclick();
assert.equal(am.agenda.children.length,4);
assert.match(text(am.agenda),/材料工艺答辩/);
assert.doesNotMatch(text(am.agenda),/现代科技|物理实验|群体实验/);
assert.match(text(am.review),/校园比赛/);
assert.doesNotMatch(text(am.review),/文化讲座/);
am.week.children[4].onclick();
assert.equal(am.agenda.children.length,2);
assert.equal(am['optional-section'].hidden,true);
assert.equal(am['review-section'].hidden,true);
am.next.onclick();
assert.match(text(am.agenda),/群体实验讲座/);
assert.doesNotMatch(text(am.agenda),/材料工艺答辩|语言考试/);
const closed=load('2026-10-09T14:00');
assert.doesNotMatch(text(closed.agenda),/材料工艺答辩|物理实验|现代科技/);
assert.match(text(closed.agenda),/语言考试/);
assert.equal(closed['optional-section'].hidden,true);
assert.doesNotMatch(text(load('2026-10-10T09:00').agenda),/语言考试/);
assert.equal(load('2026-10-14T09:00')['review-section'].hidden,true);
'@)
    $html=Invoke-AgendaCliRead (Get-Command node -CommandType Application | Select-Object -First 1).Source @($js,(Join-Path $agenda '日程.html'))
    Assert-Range ($html.exit_code -eq 0) "页面脚本回归失败 $($html.stderr)"

    $pm=Invoke-SampleDay '2026-10-06T21:00'
    $removed=@($pm.briefing.event_changes | Where-Object event_id -eq $index.day)
    $changed=@($pm.briefing.event_changes | Where-Object event_id -eq $index.multi2)
    Assert-Range ($index.same -notin $pm.events.id -and $index.same -notin $pm.briefing.event_changes.event_id -and
        $index.single -in $pm.briefing.events_today -and $index.single -notin $pm.briefing.events_tomorrow -and
        $index.day -notin $pm.events.id -and $removed.Count -eq 1 -and $removed[0].kind -eq 'removed' -and
        $changed.Count -eq 1 -and $changed[0].kind -eq 'changed' -and $changed[0].end_time -eq '16:00' -and
        $changed[0].end_date -eq '2026-10-07') '晚间仍显示已结束、已更新或已取消的旧场次'
    $repeat=Invoke-SampleDay '2026-10-06T21:05' -Offline
    Assert-Range ($span -in $repeat.briefing.events_tomorrow -and $index.day -notin $repeat.events.id -and
        $repeat.briefing.event_changes.Count -eq $pm.briefing.event_changes.Count) '读取失败后缓存重算错误或变化重复'
    $eve=Invoke-SampleDay '2026-10-08T21:00'
    $end=Invoke-SampleDay '2026-10-09T09:00'
    $night=Invoke-SampleDay '2026-10-09T21:00'
    $after=Invoke-SampleDay '2026-10-10T09:00'
    Assert-Range ($index.multi2 -notin $eve.events.id -and $span -in $eve.briefing.events_tomorrow -and
        $span -in $end.briefing.events_today -and $span -notin $end.briefing.events_tomorrow -and
        $span -notin $night.events.id -and $span -notin $night.briefing.event_changes.event_id -and
        $open -in $night.briefing.events_today -and $open -notin $after.events.id -and
        $index.opt -notin $end.events.id -and $index.tentative -notin $end.briefing.events_review -and
        ($after.events | Where-Object message_id -eq 'move2').date -eq '2026-10-13') '结束日、无时刻范围、自然到期或改期后的安排异常'
    '通过：离线 09/21 入口、超窗通知、改期与取消、自然过期、分类和日程页面脚本。'
} finally {
    if (Test-Path -LiteralPath $dir) {
        $target=Get-Item -LiteralPath $dir
        if ($target.Parent.FullName -ceq $tmp -and $target.Name -cmatch '^agenda-range-[a-f0-9]{32}$' -and -not $target.LinkType) {
            Remove-Item -LiteralPath $target.FullName -Recurse -Force
        }
    }
}
