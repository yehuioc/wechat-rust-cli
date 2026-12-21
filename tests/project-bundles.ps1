$ErrorActionPreference='Stop'
$project=Split-Path -Parent $PSScriptRoot
. (Join-Path $project 'scripts/agenda-cli-read.ps1')
$tempRoot=Join-Path $project '.tmp'
$dir=Join-Path $tempRoot ('project-bundles-'+[Guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory((Join-Path $dir 'scripts'))
$agendaDir=Join-Path $dir 'data/agenda'
[void][IO.Directory]::CreateDirectory($agendaDir)
function Assert-Bundle([bool]$Value,[string]$Reason){if(-not $Value){throw $Reason}}
function Save-Fixture([string]$Path,$Value){[IO.File]::WriteAllText($Path,(ConvertTo-Json -InputObject $Value -Depth 64),[Text.UTF8Encoding]::new($false))}
function Get-FixtureAgenda {Get-Content -LiteralPath (Join-Path $agendaDir 'agenda.json') -Raw | ConvertFrom-Json -Depth 64 -DateKind String}
try {
    foreach($file in @('update-agenda.ps1','agenda-cli-read.ps1','project-tracking.ps1','project-tracking-store.ps1','project-agenda-source.ps1','project-changes.ps1','project-personal.ps1','project-work.ps1','project-tasks.ps1','project-delivery.ps1','agenda-events.ps1','agenda-interviews.ps1','agenda.html')){
        Copy-Item -LiteralPath (Join-Path $project "scripts/$file") -Destination (Join-Path $dir "scripts/$file")
    }
    $mockCli=Join-Path $dir 'scripts/mock-cli.ps1'
    [IO.File]::WriteAllText($mockCli,@'
param([string]$Command,[switch]$cached)
$global:LASTEXITCODE=0
if($Command -eq 'list') {Get-Content (Join-Path $PSScriptRoot '../identities.json') -Raw;return}
if(Test-Path -LiteralPath (Join-Path $PSScriptRoot '../complete.fixture')) {
    if($Command -eq 'history') {'{"complete":true}';return}
    if($Command -eq 'coverage') {'{"history":{"traversed_end":true,"complete":true,"coverage":{"reached_end":true,"gaps":[]}}}';return}
    throw "合成早晚整理不应调用 $Command"
}
if($Command -eq 'history') {
    $global:LASTEXITCODE=1
    '{"code":"E_HISTORY_INCOMPLETE","module":"core","stage":"history"}';return
}
if($Command -eq 'coverage') {
    '{"history":{"traversed_end":true,"complete":false,"coverage":{"reached_end":true,"gaps":["SOURCE_MISSING_ROW"]}},"incremental":{"cursor":null,"coverage":{"gaps":[]}}}';return
}
throw '测试禁止真实读取或改变采集设置'
'@)
    [IO.File]::WriteAllText((Join-Path $dir 'scripts/export-chat.ps1'),@'
param([string]$Account,[string]$ConversationId,[DateTimeOffset]$Since,[switch]$RecordsOnly)
if (Test-Path -LiteralPath (Join-Path $PSScriptRoot '../hold.fixture')) {
    [IO.File]::WriteAllText((Join-Path $PSScriptRoot '../reading.fixture'),'1')
    $limit=[datetime]::UtcNow.AddSeconds(12)
    while (Test-Path -LiteralPath (Join-Path $PSScriptRoot '../hold.fixture')) {
        if ([datetime]::UtcNow -gt $limit) { throw '模拟读取超时' }
        Start-Sleep -Milliseconds 40
    }
}
$fixture=Get-Content (Join-Path $PSScriptRoot '../messages.json') -Raw | ConvertFrom-Json -Depth 32
if($ConversationId -cin $fixture.fail){throw '合成来源故障'}
@($fixture.rows | Where-Object {$_.chat -ceq $ConversationId -and $_.timestamp_ms -ge $Since.ToUnixTimeMilliseconds()})
'@)
    $identities=@(foreach($pair in @(@('g1','甲群','group'),@('g2','乙群','group'),@('d1','联系人','friend'),@('b1','独立群','group'),@('unverified','未核实','group'))){
        @{conversation=@{account_id='fixture-account';id=$pair[0];display_name=$pair[1];kind=$pair[2];identity_verified=($pair[0] -ne 'unverified')}}
    })
    Save-Fixture (Join-Path $dir 'identities.json') $identities
    $start='2026-10-21T00:00:00+08:00'
    $legacy=@{name='甲项目';since=$start;targets=@(@{chat='g1';account='fixture-account';configured_name='甲群';kind='group'},@{chat='d1';account='fixture-account';configured_name='联系人';kind='direct'})}
    Save-Fixture (Join-Path $agendaDir 'project-sources.json') $legacy
    $tracking=Join-Path $dir 'scripts/project-tracking.ps1'
    $update=Join-Path $dir 'scripts/update-agenda.ps1'
    $list=(& $tracking -Action list -AgendaDirectory $agendaDir | ConvertFrom-Json)
    Assert-Bundle ($list.projects.Count -eq 1 -and $list.projects[0].enabled -and $list.projects[0].targets.Count -eq 2) '旧单项目配置未迁移'
    $held=[IO.File]::Open((Join-Path $agendaDir 'refresh.lock'),'OpenOrCreate','ReadWrite','None')
    try {
        $lockedList=(& $tracking -Action list -AgendaDirectory $agendaDir | ConvertFrom-Json)
        Assert-Bundle ($lockedList.projects.Count -eq 1) '刷新锁阻塞了只读查看'
    } finally {$held.Dispose()}
    # 旧一次快照和人工处理独立于持续订阅，班群数据不能被项目刷新覆盖。
    $prior=@{updated='2026-11-01 09:00';today='2026-11-01';events=@(@{id='class-event';title='班群原有日程'});sources=@(@{name='班群';state='旧状态'});source_cache=@(@{conversation_id='class';notices=@()})
        project_snapshot=@{project='一次项目';updated='2026-11-01T09:00:00+08:00';since=$start;sources=@(@{name='一次群'})};project_tasks=@(@{id='legacy-task';project='一次项目';title='一次交付'})}
    Save-Fixture (Join-Path $agendaDir 'agenda.json') $prior
    $manual='{"legacy-task":{"submitted":true,"planned_date":"2026-12-03"}}'
    [IO.File]::WriteAllText((Join-Path $agendaDir 'project-task-actions.json'),$manual)
    $list=(& $tracking -Action pause -Name '甲项目' -AgendaDirectory $agendaDir | ConvertFrom-Json)
    Assert-Bundle (-not $list.projects[0].enabled) '暂停未持久化'
    $list=(& $tracking -Action resume -Name '甲项目' -AgendaDirectory $agendaDir | ConvertFrom-Json)
    Assert-Bundle $list.projects[0].enabled '恢复未持久化'
    $inputPath=Join-Path $dir 'input.json'
    Save-Fixture $inputPath @{name='乙项目';account='fixture-account';chat_ids=@('b1')}
    $list=(& $tracking -Action save -InputJsonFile $inputPath -AgendaDirectory $agendaDir -CliPath $mockCli -Since $start | ConvertFrom-Json)
    Assert-Bundle ($list.projects.Count -eq 2 -and $list.projects[1].targets.Count -eq 1) '单群新项目保存失败'
    $list=(& $tracking -Action save -Name '甲项目' -Account 'fixture-account' -ChatId @('g1','g2','d1') -AgendaDirectory $agendaDir -CliPath $mockCli | ConvertFrom-Json)
    $a=@($list.projects | Where-Object name -CEQ '甲项目')[0]
    Assert-Bundle ($list.projects.Count -eq 2 -and $a.targets.Count -eq 3 -and @($a.targets | Where-Object kind -CEQ 'direct').Count -eq 1) '多群加私聊 upsert 破坏其他项目'
    $before=[IO.File]::ReadAllText((Join-Path $agendaDir 'project-sources.json'))
    $denied=$false
    try {& $tracking -Action save -Name '错误项目' -Account fixture-account -ChatId unverified -AgendaDirectory $agendaDir -CliPath $mockCli | Out-Null}catch{$denied=$true}
    Assert-Bundle ($denied -and $before -ceq [IO.File]::ReadAllText((Join-Path $agendaDir 'project-sources.json'))) '未核实身份写入了订阅'
    $rows=@(
        @{chat='g1';id='g1-msg';timestamp_ms=([DateTimeOffset]'2026-11-23T10:00:00+08:00').ToUnixTimeMilliseconds();kind='text';text='请各位同学提交本周周报，周四26号提交，内容包括本周完成、当前进展和下周计划。';direction='incoming';sender_name='同学甲'},
        @{chat='g2';id='g2-msg';timestamp_ms=([DateTimeOffset]'2026-11-23T10:05:00+08:00').ToUnixTimeMilliseconds();kind='text';text='本周周报模板在共享盘，参考附件格式。';direction='incoming';sender_name='同学乙'},
        @{chat='d1';id='d1-msg';timestamp_ms=([DateTimeOffset]'2026-11-23T11:00:00+08:00').ToUnixTimeMilliseconds();kind='text';text='甲项目本周周报你负责汇总，26号提交。';direction='incoming';sender_name='联系人'},
        @{chat='b1';id='b1-msg';timestamp_ms=([DateTimeOffset]'2026-11-24T10:00:00+08:00').ToUnixTimeMilliseconds();kind='text';text='我负责接口设计文档，12月4日前提交。';direction='outgoing';sender_name='本人'}
    )
    Save-Fixture (Join-Path $dir 'messages.json') @{rows=$rows;fail=@()}
    $result=(& $update -ProjectOnly -UseArchive -AgendaDirectory $agendaDir -CliPath $mockCli | ConvertFrom-Json -Depth 64)
    $saved=Get-FixtureAgenda
    Assert-Bundle ($saved.project_snapshots.Count -eq 3 -and $saved.project_tasks.Count -eq 3) '项目合并没有保留一次快照或跨项目任务'
    $a=@($saved.project_tasks | Where-Object project -CEQ '甲项目')[0]
    Assert-Bundle ($a.origins.Count -eq 3 -and $a.ownership -eq 'mine') '多群/私聊没有共同构成项目交付'
    Assert-Bundle ($saved.events[0].id -ceq 'class-event' -and $saved.source_cache[0].conversation_id -ceq 'class') '仅刷新项目破坏班群日程'
    Assert-Bundle ($manual -ceq [IO.File]::ReadAllText((Join-Path $agendaDir 'project-task-actions.json'))) '刷新覆盖人工状态'
    $snapA=@($saved.project_snapshots | Where-Object project -CEQ '甲项目')[0]
    $snapB=@($saved.project_snapshots | Where-Object project -CEQ '乙项目')[0]
    Assert-Bundle ($snapA.baseline -and $snapA.enabled -and $snapA.refresh_state -eq 'archive') '首次持续项目快照缺少基线或读取状态'
    $bUpdated=$snapB.updated
    # 一个项目失败，其他项目仍落盘，失败快照不能冒充本轮无变化。
    Save-Fixture (Join-Path $dir 'messages.json') @{rows=$rows;fail=@('b1')}
    $result=(& $update -ProjectOnly -UseArchive -AgendaDirectory $agendaDir -CliPath $mockCli | ConvertFrom-Json -Depth 64)
    $saved=Get-FixtureAgenda
    $snapB=@($saved.project_snapshots | Where-Object project -CEQ '乙项目')[0]
    Assert-Bundle ($saved.project_tasks.Count -eq 3 -and $snapB.updated -ceq $bUpdated -and $snapB.refresh_state -ceq 'failed' -and -not $snapB.changes_current) '项目失败丢任务或错误记录为本轮成功'
    Assert-Bundle (@($result.sources | Where-Object {$_.project -eq '乙项目' -and $_.diagnostic_code -eq 'PROJECT_READ_FAILED'}).Count -eq 1) '聚合结果未报告项目故障'
    # 修改范围后即刻清理旧任务、旧变化与底稿；失败时也不能复活已删除来源。
    & $tracking -Action save -InputJson '{"name":"甲项目","account":"fixture-account","chat_ids":["g1"]}' -AgendaDirectory $agendaDir -CliPath $mockCli | Out-Null
    $saved=Get-FixtureAgenda
    Assert-Bundle (@($saved.project_tasks | Where-Object project -CEQ '甲项目').Count -eq 0 -and @($saved.project_tasks | Where-Object project -CEQ '乙项目').Count -eq 1) '范围变化沿用了旧来源派生任务或丢失其他项目'
    Save-Fixture (Join-Path $dir 'messages.json') @{rows=$rows;fail=@('g1','b1')}
    & $update -ProjectOnly -UseArchive -AgendaDirectory $agendaDir -CliPath $mockCli | Out-Null
    $saved=Get-FixtureAgenda
    Assert-Bundle (@($saved.project_tasks | Where-Object project -CEQ '甲项目').Count -eq 0) '新范围失败时复活了旧范围任务'
    & $tracking -Action pause -Name '乙项目' -AgendaDirectory $agendaDir | Out-Null
    Save-Fixture (Join-Path $dir 'messages.json') @{rows=$rows;fail=@('b1')}
    # 正常早晚入口（无 ProjectOnly）仍刷新项目；不需要额外计划任务或班群订阅。
    $result=(& $update -UseArchive -AgendaDirectory $agendaDir -CliPath $mockCli | ConvertFrom-Json -Depth 64)
    $saved=Get-FixtureAgenda
    $snapA=@($saved.project_snapshots | Where-Object project -CEQ '甲项目')[0]
    $snapB=@($saved.project_snapshots | Where-Object project -CEQ '乙项目')[0]
    Assert-Bundle ($snapA.baseline -and $snapA.sources.Count -eq 1 -and $snapB.refresh_state -ceq 'paused' -and -not $snapB.enabled) '默认刷新入口或暂停不生效'
    Assert-Bundle (@($saved.project_tasks | Where-Object project -CEQ '甲项目')[0].origins.Count -eq 1) '范围收缩后仍读取已移除会话'
    Assert-Bundle (@($saved.project_snapshots | Where-Object project -CEQ '一次项目')[0].tracking_mode -ceq 'snapshot') '旧一次快照被意外纳入持续读取'
    Assert-Bundle ($saved.events[0].id -ceq 'class-event') '无班群订阅的项目更新丢失了原班群结果'
    $aUpdated=$snapA.updated
    $result=(& $update -ProjectOnly -AgendaDirectory $agendaDir -CliPath $mockCli | ConvertFrom-Json -Depth 64)
    $saved=Get-FixtureAgenda
    $snapA=@($saved.project_snapshots | Where-Object project -CEQ '甲项目')[0]
    Assert-Bundle ($snapA.refresh_state -ceq 'failed' -and $snapA.updated -ceq $aUpdated -and -not $snapA.changes_current) '有覆盖缺口的读取被冒充本轮成功快照'
    Assert-Bundle (@($result.sources | Where-Object {$_.project -eq '甲项目' -and $_.diagnostic_code -eq 'E_HISTORY_INCOMPLETE' -and -not $_.read_completed}).Count -eq 1) '覆盖缺口没有反馈到正式同步结果'
    $subscriptionText=[IO.File]::ReadAllText((Join-Path $agendaDir 'project-sources.json'))
    & $update -ProjectOnly -UseArchive -ProjectName '甲项目' -ProjectGroups @('甲群') -ProjectSince $start -AgendaDirectory $agendaDir -CliPath $mockCli | Out-Null
    $saved=Get-FixtureAgenda
    $snapA=@($saved.project_snapshots | Where-Object project -CEQ '甲项目')[0]
    Assert-Bundle ($snapA.enabled -and $snapA.tracking_mode -ceq 'continuous' -and $subscriptionText -ceq [IO.File]::ReadAllText((Join-Path $agendaDir 'project-sources.json'))) '同名临时取样降级了原持续订阅'
    # 保存编辑不能隐式恢复暂停，也不能重标其他项目的最近读取和变化。
    & $tracking -Action pause -Name '甲项目' -AgendaDirectory $agendaDir | Out-Null
    $saved=Get-FixtureAgenda
    $b=@($saved.project_snapshots | Where-Object project -CEQ '乙项目')[0]
    $b | Add-Member -NotePropertyName changes_current -NotePropertyValue $true -Force
    $b | Add-Member -NotePropertyName refresh_state -NotePropertyValue 'updated' -Force
    $b | Add-Member -NotePropertyName changes -NotePropertyValue @(@{kind='new';task_id='b-task';title='另一个项目的变化'}) -Force
    Save-Fixture (Join-Path $agendaDir 'agenda.json') $saved
    $bBefore=ConvertTo-Json -InputObject $b -Depth 32 -Compress
    $list=(& $tracking -Action save -Name '甲项目' -Account 'fixture-account' -ChatId @('g1','g2') -AgendaDirectory $agendaDir -CliPath $mockCli | ConvertFrom-Json)
    Assert-Bundle (-not @($list.projects | Where-Object name -CEQ '甲项目')[0].enabled) '编辑暂停项目偷偷恢复了持续读取'
    $saved=Get-FixtureAgenda
    $bAfter=ConvertTo-Json -InputObject @($saved.project_snapshots | Where-Object project -CEQ '乙项目')[0] -Depth 32 -Compress
    Assert-Bundle ($bBefore -ceq $bAfter) '编辑甲项目改变了乙项目的读取状态或变化'
    Assert-Bundle (@($saved.project_tasks | Where-Object project -CEQ '甲项目').Count -eq 0) '暂停时更改范围仍保留旧来源派生结果'
    $configurationPath=Join-Path $agendaDir 'project-sources.json'
    $agendaPath=Join-Path $agendaDir 'agenda.json'
    $configurationBefore=[IO.File]::ReadAllText($configurationPath)
    $agendaBefore=[IO.File]::ReadAllText($agendaPath)
    [IO.File]::WriteAllText($agendaPath,'{broken-json')
    $failed=$false
    try {& $tracking -Action resume -Name '甲项目' -AgendaDirectory $agendaDir | Out-Null}catch{$failed=$true}
    Assert-Bundle ($failed -and $configurationBefore -ceq [IO.File]::ReadAllText($configurationPath) -and [IO.File]::ReadAllText($agendaPath) -ceq '{broken-json') '坏快照导致保存报错却已改变订阅'
    [IO.File]::WriteAllText($agendaPath,$agendaBefore)
    # 第二份文件提交失败时，回滚已准备的快照，返回失败与用户看到的配置一致。
    $lockedConfiguration=[IO.File]::Open($configurationPath,'Open','Read','Read')
    $failed=$false
    try {
        try {& $tracking -Action resume -Name '甲项目' -AgendaDirectory $agendaDir | Out-Null}catch{$failed=$true}
    } finally {$lockedConfiguration.Dispose()}
    Assert-Bundle ($failed -and $configurationBefore -ceq [IO.File]::ReadAllText($configurationPath) -and $agendaBefore -ceq [IO.File]::ReadAllText($agendaPath)) '提交配置失败没有恢复原快照'
    & $tracking -Action resume -Name '甲项目' -AgendaDirectory $agendaDir | Out-Null
    $list=(& $tracking -Action list -AgendaDirectory $agendaDir | ConvertFrom-Json)
    Assert-Bundle @($list.projects | Where-Object name -CEQ '甲项目')[0].enabled '显式恢复没有启用项目'
    Assert-Bundle (@(Get-ChildItem -LiteralPath $agendaDir -Filter '.tracking-*' -Force).Count -eq 0) '配置事务遗留临时文件'
    $newAgendaDir=Join-Path $dir 'new-agenda'
    $list=(& $tracking -Action save -Name '单私聊项目' -Account fixture-account -ChatId d1 -AgendaDirectory $newAgendaDir -CliPath $mockCli | ConvertFrom-Json)
    Assert-Bundle ($list.projects[0].enabled -and $list.projects[0].targets[0].kind -ceq 'direct' -and -not (Test-Path -LiteralPath (Join-Path $newAgendaDir 'agenda.json'))) '无既有快照的新项目不能正常保存'
    $code="[Console]::OutputEncoding=[Text.Encoding]::GetEncoding(936); & '$($tracking.Replace("'","''"))' -Action list -AgendaDirectory '$($agendaDir.Replace("'","''"))'"
    $encoded=[Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))
    $reply=Invoke-AgendaCliRead (Get-Process -Id $PID).Path @('-NoProfile','-NonInteractive','-EncodedCommand',$encoded)
    $hiddenList=$reply.stdout | ConvertFrom-Json
    Assert-Bundle ($reply.exit_code -eq 0 -and @($hiddenList.projects | Where-Object name -CEQ '甲项目').Count -eq 1) '无控制台 CP936 调用项目名单没有输出 UTF-8 中文 JSON'

    # 两次运行正式定时脚本。仅在临时副本替换时钟和 CLI 位置，归档仍为以上合成来源。
    $cycle=Join-Path $dir 'cycle'
    $cycleScripts=Join-Path $cycle 'scripts'
    Copy-Item -LiteralPath (Join-Path $dir 'scripts') -Destination $cycleScripts -Recurse
    Copy-Item -LiteralPath (Join-Path $project 'scripts/run-scheduled-agenda.ps1') -Destination $cycleScripts
    $scheduled=Join-Path $cycleScripts 'run-scheduled-agenda.ps1'
    $update=Join-Path $cycleScripts 'update-agenda.ps1'
    $mockCli=Join-Path $cycleScripts 'mock-cli.ps1'
    $agendaDir=Join-Path $cycle 'data/agenda'
    $fixtureCode=[IO.File]::ReadAllText($update).Replace('[DateTimeOffset]::UtcNow.ToOffset($agendaChina)', '([DateTimeOffset](Get-Content -LiteralPath (Join-Path $PSScriptRoot "../clock.txt") -Raw))')
    $fixtureCode=$fixtureCode.Replace('target\x86_64-pc-windows-msvc\release\wechat-cli.exe','scripts/mock-cli.ps1')
    Assert-Bundle ($fixtureCode.Contains('../clock.txt') -and $fixtureCode.Contains('scripts/mock-cli.ps1')) '临时副本未隔离 CLI 和时钟'
    [IO.File]::WriteAllText($update,$fixtureCode)
    [IO.File]::WriteAllText((Join-Path $cycle 'complete.fixture'),'1')
    $scheduleIdentities=@(foreach($pair in @(@('g1','星辰桥甲群','group'),@('g2','星辰桥乙群','group'),@('d1','Example','friend'),@('class','合成班群','group'),@('class2','课程群','group'),@('class3','通知群','group'),@('hr','合成招聘','friend'),@('same','星辰桥甲群','group'))){
        @{conversation=@{account_id='fixture-account';id=$pair[0];display_name=$pair[1];kind=$pair[2];identity_verified=$true}}
    })
    $scheduleIdentities+=@(
        @{conversation=@{account_id='other';id='g1';display_name='星辰桥甲群';kind='group';identity_verified=$true}},
        @{conversation=@{account_id='other';id='hr';display_name='合成招聘';kind='friend';identity_verified=$true}},
        @{conversation=@{account_id='fixture-account';id='unverified';display_name='合成招聘';kind='friend';identity_verified=$false}},
        @{conversation=@{account_id='fixture-account';id='duplicate';display_name='合成招聘';kind='friend';identity_verified=$true}},
        @{conversation=@{account_id='fixture-account';id='duplicate';display_name='同号联系人';kind='friend';identity_verified=$true}}
    )
    Save-Fixture (Join-Path $cycle 'identities.json') $scheduleIdentities
    $selection=@{Name='星辰桥';Account='fixture-account';AgendaDirectory=$agendaDir;CliPath=$mockCli}
    $tracking=Join-Path $cycleScripts 'project-tracking.ps1'
    $created=(& $tracking -Action create @selection -ChatId @('g2','d1') -Since $start | ConvertFrom-Json -DateKind String)
    Assert-Bundle (($created.projects[0].targets.chat -join ',') -ceq 'g2,d1') '反向建项目没有精确保留群聊和私聊'
    $beforeConfig=[IO.File]::ReadAllText((Join-Path $agendaDir 'project-sources.json'))
    foreach ($case in @(@{Action='add';Account='other';ChatId='g1'},@{Action='create';Account='fixture-account';ChatId='g1'},@{Action='add';Account='fixture-account';ChatId=@('g1','missing')})) {
        $denied=$false
        try { & $tracking @case -Name 星辰桥 -AgendaDirectory $agendaDir -CliPath $mockCli | Out-Null } catch { $denied=$_.Exception.Message -match '^E_PROJECT_' }
        Assert-Bundle ($denied -and $beforeConfig -ceq [IO.File]::ReadAllText((Join-Path $agendaDir 'project-sources.json'))) '跨账号、重名创建或部分未核实会话写入了项目'
    }
    function New-CycleMessage($Chat,$Id,$Time,$Text,$Direction='incoming') {
        @{chat=$Chat;id=$Id;timestamp_ms=([DateTimeOffset]("2026-11-23T"+$Time+":00+08:00")).ToUnixTimeMilliseconds();text=$Text
            kind='text';direction=$Direction;sender_name=if ($Chat -eq 'd1') {'Example'} else {'合成发言人'};sender_id="sender-$Chat"}
    }
    function Invoke-Cycle([string]$Hour,[switch]$Partial) {
        [IO.File]::WriteAllText((Join-Path $cycle 'clock.txt'),"2026-11-23T$Hour" + ':00:00+08:00')
        $reply=Invoke-AgendaCliRead (Get-Process -Id $PID).Path @('-NoProfile','-NonInteractive','-File',$scheduled)
        $receipt=Get-Content -LiteralPath (Join-Path $agendaDir 'last-run.json') -Raw | ConvertFrom-Json -Depth 32
        $expected=if ($Partial) {2} else {0}
        $state=if ($Partial) {'partial'} else {'updated'}
        Assert-Bundle ($reply.exit_code -eq $expected -and $receipt.status -eq $state -and -not $reply.stdout -and -not $reply.stderr) "静默整理异常 $Hour $($receipt.error) $($reply.stderr)"
        $saved=Get-FixtureAgenda
        Assert-Bundle ($saved.updated -ceq ("2026-11-23 $Hour"+':00') -and $saved.events -is [array]) '早晚时点或列表输出不正确'
        $saved
    }
    $rows=@(
        (New-CycleMessage g1 m1 '07:00' '各位本周周报26号提交，要求列明进展和下周计划。'),
        (New-CycleMessage g1 n1 '07:01' '接口已经跑通了吗'),
        (New-CycleMessage g1 n2 '07:02' '建议下周做完导出。'),
        (New-CycleMessage g1 n3 '07:03' '发现了一个问题！'),
        (New-CycleMessage g1 n4 '07:04' '已完成合成样本校对。'),
        (New-CycleMessage g2 m1 '07:30' '请大家提交本周周报，26号提交。'),
        (New-CycleMessage d1 m1 '08:00' '星辰桥本周周报你负责汇总，26号提交。'),
        (New-CycleMessage class c1 '08:15' '班会明天下午三点，地点：一教101'),
        (New-CycleMessage hr h0 '08:20' '班会明天下午五点，地点：仅为聊天样本'),
        (New-CycleMessage hr h1 '08:30' '北辰公司面试，北京时间明天下午三点方便吗？'),
        (New-CycleMessage same bad '08:40' '请大家提交本周月报，28号交。')
    )
    Save-Fixture (Join-Path $cycle 'messages.json') @{rows=$rows;fail=@()}
    [IO.File]::WriteAllText((Join-Path $cycle 'clock.txt'),'2026-11-23T08:50:00+08:00')
    $classes=Join-Path $agendaDir 'subscriptions.json'
    $interviews=Join-Path $agendaDir 'interview-subscriptions.json'
    $peer=@{Account='fixture-account';ChatId='hr'}
    & $update -Watch @('合成班群','课程群','通知群') -UseArchive | Out-Null
    $classHash=(Get-FileHash -LiteralPath $classes).Hash
    $empty=& $update -InterviewAction list | ConvertFrom-Json
    $groupsOnly=Get-FixtureAgenda
    Assert-Bundle ($empty.interviews.Count -eq 0 -and -not [IO.File]::Exists($interviews) -and $groupsOnly.sources.Count -eq 3 -and
        $groupsOnly.events.Count -eq 1 -and 'hr' -notin $groupsOnly.source_cache.conversation_id) '未绑定招聘私聊时改变了原班群或读入未授权来源'
    foreach ($bad in @(@{Account='other';ChatId='hr'},@{Account='fixture-account';ChatId='class'},@{Account='fixture-account';ChatId='duplicate'},
                        @{Account='fixture-account';ChatId='unverified'},@{Account='fixture-account';ChatId='missing'})) {
        $denied=$false
        try { & $update -InterviewAction bind @bad | Out-Null } catch { $denied=$_.Exception.Message -match '^E_INTERVIEW_' }
        Assert-Bundle ($denied -and -not [IO.File]::Exists($interviews)) '跨账号、群聊或未唯一核实的招聘身份写入了订阅'
    }
    $bound=& $update -InterviewAction bind @peer | ConvertFrom-Json
    $same=& $update -InterviewAction bind @peer | ConvertFrom-Json
    $listed=& $update -InterviewAction list -Account fixture-account | ConvertFrom-Json
    $unrelated=& $update -InterviewAction list -Account other | ConvertFrom-Json
    Assert-Bundle ($bound.changed -and -not $same.changed -and $listed.interviews.Count -eq 1 -and $listed.interviews[0].chat -ceq 'hr' -and
        $unrelated.interviews.Count -eq 0 -and (Get-FileHash -LiteralPath $classes).Hash -ceq $classHash -and (Get-FixtureAgenda).sources.Count -eq 3) '单独订阅或列出面试私聊改动班群、触发刷新或未去重'
    & $update -UseArchive | Out-Null
    $early=Get-FixtureAgenda
    $taskId=$early.project_tasks[0].id
    Assert-Bundle ($early.project_tasks.Count -eq 1 -and $early.project_tasks[0].origins.Count -eq 2) '建项目未准确限定已选择会话'
    Assert-Bundle ($early.briefing.period -eq 'morning' -and $taskId -cin $early.briefing.upcoming -and $taskId -cin $early.briefing.remaining -and
        $early.briefing.events_tomorrow.Count -eq 1) '早间汇总漏掉即将交付或把待确认面试当作正式安排'
    & (Join-Path $project 'scripts/project-task-action.ps1') -AgendaDirectory $agendaDir -TaskId $taskId -Action submit
    $manualBefore=[IO.File]::ReadAllText((Join-Path $agendaDir 'project-task-actions.json'))
    & $tracking -Action pause @selection | Out-Null
    $added=(& $tracking -Action add @selection -ChatId g1 | ConvertFrom-Json -DateKind String)
    Assert-Bundle (-not $added.projects[0].enabled -and $added.projects[0].since -ceq $created.projects[0].since -and ($added.projects[0].targets.chat -join ',') -ceq 'g2,d1,g1') '从会话加入时覆盖了原范围、暂停或起始日'
    & $tracking -Action resume @selection | Out-Null
    $morning=Invoke-Cycle '09'
    $t=$morning.project_tasks[0]
    Assert-Bundle ($morning.project_tasks.Count -eq 1 -and $t.id -ceq $taskId -and $t.date -eq '2026-11-26' -and $t.assignee -eq '本人' -and $t.origins.Count -eq 3 -and $t.origins[-1].sender -eq 'Example' -and $t.origins[-1].outer_sender_id -eq 'sender-d1' -and $morning.project_snapshot.summary.submitted -eq 1) '新增更早证据后周报身份、原文、人工完成状态或26号期限丢失'
    Assert-Bundle ($morning.sources.Count -eq 4 -and $morning.events.Count -eq 2 -and @($morning.events | Where-Object category -eq '待确认').Count -eq 1) '晨间班会和面试提议未正确区分'
    $interviewId=@($morning.events | Where-Object interview)[0].id
    $denied=$false
    try { & $update -InterviewAction unbind -Account other -ChatId hr | Out-Null } catch { $denied=$_.Exception.Message -match '^E_INTERVIEW_ACCOUNT' }
    Assert-Bundle ($denied -and (& $update -InterviewAction list | ConvertFrom-Json).interviews.Count -eq 1) '同号跨账号解除错误地删除了订阅'
    $projection=Join-Path $agendaDir 'agenda.json'
    $validView=[IO.File]::ReadAllBytes($projection)
    [IO.File]::WriteAllText($projection,'{')
    $partial=$false
    try { & $update -InterviewAction unbind @peer | Out-Null } catch { $partial=$_.Exception.Message -match '^E_INTERVIEW_UNBOUND_VIEW' }
    Assert-Bundle ($partial -and (& $update -InterviewAction list | ConvertFrom-Json).interviews.Count -eq 0) '展示文件损坏阻止用户解除监控或未明确反馈'
    [IO.File]::WriteAllBytes($projection,$validView)
    $gone=& $update -InterviewAction unbind @peer | ConvertFrom-Json
    $unbound=Get-FixtureAgenda
    Assert-Bundle (-not $gone.changed -and $gone.interviews.Count -eq 0 -and $unbound.events.Count -eq 1 -and $unbound.sources.Count -eq 3 -and
        'hr' -notin $unbound.source_cache.conversation_id -and $interviewId -notin $unbound.briefing.events_review -and
        $interviewId -notin $unbound.briefing.event_changes.event_id -and (Get-FileHash -LiteralPath $classes).Hash -ceq $classHash -and
        -not [IO.File]::ReadAllText((Join-Path $agendaDir '日程.html')).Contains('北辰公司')) '解除面试监控后日程仍含私聊或原班群被改动'
    & $update -UseArchive | Out-Null
    Assert-Bundle ((Get-FixtureAgenda).sources.Count -eq 3 -and (& $update -InterviewAction list | ConvertFrom-Json).interviews.Count -eq 0) '解除后刷新重新订阅了私聊'
    & $update -InterviewAction bind @peer | Out-Null
    Save-Fixture (Join-Path $cycle 'identities.json') @($scheduleIdentities | Where-Object { $_.conversation.id -ne 'hr' -or $_.conversation.account_id -ne 'fixture-account' })
    & $update -UseArchive | Out-Null
    $changedRoster=Get-FixtureAgenda
    Assert-Bundle ($changedRoster.events.Count -eq 1 -and $changedRoster.sources[-1].state -like '读取失败*' -and
        $changedRoster.sources[-1].records -eq 0) '招聘身份失效后仍读取了同名或跨账号的会话'
    Save-Fixture (Join-Path $cycle 'identities.json') $scheduleIdentities
    $morning=Invoke-Cycle '09'
    Assert-Bundle ($t.work_notes.Count -eq 1 -and $t.work_notes[0].message_id -ceq 'n4') '周报来源将提问、建议或没有内容的感叹当成实际进展'
    $repeat=(& $tracking -Action add @selection -ChatId g1 | ConvertFrom-Json)
    $lookup=(& $tracking -Action list -Account fixture-account -ChatId g1 -AgendaDirectory $agendaDir | ConvertFrom-Json)
    $other=(& $tracking -Action list -Account other -ChatId g1 -AgendaDirectory $agendaDir | ConvertFrom-Json)
    Assert-Bundle ($repeat.projects[0].targets.Count -eq 3 -and $lookup.projects[0].name -ceq '星辰桥' -and $other.projects.Count -eq 0) '重复加入或按会话查项目未隔离账号'
    $card=New-CycleMessage g2 forwarded '12:00' '合并转发' outgoing
    $card.kind='forwarded'
    $innerTime=([DateTimeOffset]'2026-11-23T11:00:00+08:00').ToUnixTimeSeconds()
    $card.forwarded=@{records=@(@{forwarded=@{records=@(
        @{text='请大家本周周报26号提交。';sender='原作者';source_time_seconds=$innerTime},
        @{text='本周周报模板请参考附件。';sender='原作者';source_time_seconds=($innerTime+1)}
    )}})}
    $rows+=@(
        $card,
        (New-CycleMessage g1 m2 '14:00' '本周周报从26号改到27号下午三点提交。'),
        (New-CycleMessage class c2 '15:00' '班会改到后天下午四点，地点：二教202'),
        (New-CycleMessage hr h2 '16:00' '可以。' outgoing)
    )
    Save-Fixture (Join-Path $cycle 'messages.json') @{rows=$rows;fail=@('class')}
    $failedCycle=Invoke-Cycle '21' -Partial
    $unread=@($failedCycle.sources | Where-Object { -not $_.read_completed })
    Assert-Bundle ($unread.Count -eq 1 -and $unread[0].conversation_id -eq 'class' -and $unread[0].last_read_at -ceq $morning.sources[0].last_read_at -and '一教101' -in $failedCycle.events.location -and '二教202' -notin $failedCycle.events.location) '单群失败替换了原安排或将旧结果冒充已读取'
    $evening=$failedCycle
    $t=$evening.project_tasks[0]
    Assert-Bundle ($evening.briefing.period -eq 'evening' -and 'deadline' -cin $evening.briefing.changes.kind -and
        $taskId -cnotin $evening.briefing.remaining -and $taskId -cnotin $evening.briefing.overdue) '晚间汇总漏当日改期或重复提醒已交'
    Assert-Bundle ($t.id -ceq $taskId -and $t.date -eq '2026-11-27' -and $t.time -eq '15:00' -and 'deadline' -in $evening.project_snapshot.changes.kind -and $evening.project_snapshot.summary.submitted -eq 1 -and $t.evidence_status -eq 'open') '晚间改期丢失或混淆人工已交与消息证据'
    $forwarded=@($t.origins | Where-Object message_id -ceq 'forwarded')
    Assert-Bundle ($forwarded.Count -eq 2 -and ($forwarded.nested_path -join ',') -ceq '/0/0,/0/1' -and $forwarded[0].outer_timestamp_ms -eq $card.timestamp_ms -and $forwarded[0].outer_direction -eq 'outgoing' -and $forwarded[0].outer_sender_name -eq $card.sender_name -and $forwarded[0].source_sender_name -eq '原作者' -and $forwarded[0].timestamp_ms -eq $innerTime*1000) '多条转发内文被合并、丢失或误用了外层时间'
    Save-Fixture (Join-Path $cycle 'messages.json') @{rows=$rows;fail=@()}
    $again=Invoke-Cycle '21'
    Assert-Bundle (@($again.briefing.changes | Where-Object kind -eq 'deadline').Count -eq 1 -and
        $again.briefing.events_tomorrow.Count -eq 1) '同日晚间恢复重读后丢失当日变化或重复计算改期'
    Assert-Bundle ($again.events.Count -eq 2 -and @($again.events | Where-Object category -eq '安排').Count -eq 2 -and '二教202' -in $again.events.location) '晚间确认或单群恢复后班会地点更新未生效'
    Assert-Bundle ($again.project_snapshot.changes.Count -eq 0 -and $again.project_tasks[0].origins.Count -eq 6 -and $again.events.Count -eq 2) '同轮重跑有重复消息或虚假变更'
    $rows+=@((New-CycleMessage class c3 '20:00' '班会取消。'),(New-CycleMessage d1 m3 '20:05' '星辰桥本周周报你不用交了，取消本轮。'))
    Save-Fixture (Join-Path $cycle 'messages.json') @{rows=$rows;fail=@()}
    $ended=Invoke-Cycle '21'
    Assert-Bundle ($ended.events.Count -eq 1 -and $ended.project_snapshot.summary.cancelled -eq 1 -and 'cancelled' -in $ended.project_snapshot.changes.kind -and $manualBefore -ceq [IO.File]::ReadAllText((Join-Path $agendaDir 'project-task-actions.json'))) '取消未落地或改写了人工状态'
    $rows+=@((New-CycleMessage hr h3 '20:15' '面试取消。'))
    Save-Fixture (Join-Path $cycle 'messages.json') @{rows=$rows;fail=@()}
    Assert-Bundle ((Invoke-Cycle '21').events.Count -eq 0) '所有日程取消后未输出空列表'
    $gone=& $update -InterviewAction unbind @peer | ConvertFrom-Json
    $unbound=Get-FixtureAgenda
    Assert-Bundle ($gone.changed -and $gone.interviews.Count -eq 0 -and $unbound.sources.Count -eq 3 -and
        $interviewId -notin $unbound.briefing.event_changes.event_id -and (Get-FileHash -LiteralPath $classes).Hash -ceq $classHash) '解除后已取消的面试仍留在当日变化或班群配置发生改变'

    # 在真实项目刷新脚本读群的中途保存，不能依靠多等几秒直到读取完成。
    $scheduleIdentities+=@(
        @{conversation=@{account_id='fixture-account';id='e1';display_name='电赛菜鸟';kind='group';identity_verified=$true}},
        @{conversation=@{account_id='fixture-account';id='e2';display_name='电子设计竞赛校赛';kind='group';identity_verified=$true}}
    )
    Save-Fixture (Join-Path $cycle 'identities.json') $scheduleIdentities
    $contest=@{Name='电赛';Account='fixture-account';AgendaDirectory=$agendaDir;CliPath=$mockCli}
    & $tracking @contest -Action save -ChatId @('e1','e2') -Since $start | Out-Null
    $rows+=@((New-CycleMessage e1 spec '08:00' '请大家提交本周周报，26号交。'),(New-CycleMessage e2 spec '08:10' '请大家提交本周周报，26号交。'))
    Save-Fixture (Join-Path $cycle 'messages.json') @{rows=$rows;fail=@()}
    & $update -ProjectOnly -UseArchive | Out-Null
    $contestTask=@((Get-FixtureAgenda).project_tasks | Where-Object project -ceq '电赛')
    Assert-Bundle ($contestTask.Count -eq 1 -and $contestTask[0].origins.Count -eq 2) '电赛双群重复通知没有合并保留出处'
    $hold=Join-Path $cycle 'hold.fixture'
    $reading=Join-Path $cycle 'reading.fixture'
    [IO.File]::WriteAllText($hold,'1')
    $background=[PowerShell]::Create()
    try {
        [void]$background.AddCommand($update).AddParameter('ProjectOnly').AddParameter('UseArchive')
        $pending=$background.BeginInvoke()
        $limit=[datetime]::UtcNow.AddSeconds(8)
        while (-not [IO.File]::Exists($reading) -and [datetime]::UtcNow -lt $limit -and -not $pending.IsCompleted) { Start-Sleep -Milliseconds 40 }
        Assert-Bundle ([IO.File]::Exists($reading)) '未能定位到并发读取时点'
        $edited=& $tracking @contest -Action save -ChatId e2 -LockTimeoutSeconds 1 | ConvertFrom-Json
        Assert-Bundle (-not $pending.IsCompleted -and (@($edited.projects | Where-Object name -ceq '电赛')[0].targets.chat -join ',') -ceq 'e2') '读取过程中保存失败、阻塞或未准确读回'
        & (Join-Path $project 'scripts/project-task-action.ps1') -AgendaDirectory $agendaDir -TaskId $taskId -Action reopen
        & (Join-Path $project 'scripts/project-task-action.ps1') -AgendaDirectory $agendaDir -TaskId $taskId -Action deadline -Date '2026-11-24' -Time '18:00'
        [IO.File]::Delete($hold)
        $out=$background.EndInvoke($pending)
        Assert-Bundle (-not $background.HadErrors -and $out.Count -gt 0) "刷新并发失败 $($background.Streams.Error)"
    } finally { [IO.File]::Delete($hold); $background.Dispose() }
    $after=Get-FixtureAgenda
    $manualRow=@($after.project_tasks | Where-Object id -ceq $taskId)[0]
    Assert-Bundle ($manualRow.personal.status -eq 'open' -and $manualRow.evidence_status -eq 'cancelled' -and
        $manualRow.personal.date -eq '2026-11-24' -and $taskId -cin $after.briefing.tomorrow) '读取期间用户重开并补充的个人期限被旧结果或原始证据覆盖'
    $configAgain=(& $tracking -Action list -AgendaDirectory $agendaDir | ConvertFrom-Json)
    Assert-Bundle ((@($configAgain.projects | Where-Object name -ceq '电赛')[0].targets.chat -join ',') -ceq 'e2' -and
        -not @($after.project_tasks | Where-Object project -ceq '电赛').Count -and
        @($after.project_snapshots | Where-Object project -ceq '电赛')[0].refresh_state -eq 'retained') '并发的旧快照覆盖了新范围或重启无法回读'
    & $update -ProjectOnly -UseArchive | Out-Null
    $after=@((Get-FixtureAgenda).project_tasks | Where-Object project -ceq '电赛')
    Assert-Bundle ($after.Count -eq 1 -and $after[0].origins.Count -eq 1 -and $after[0].origins[0].conversation_id -ceq 'e2' -and
        $after[0].id -ceq $contestTask[0].id) '电赛下一轮使用了已移除的群或丢失原任务身份'
    $held=[IO.File]::Open((Join-Path $agendaDir 'refresh.lock'),'OpenOrCreate','ReadWrite','None')
    try {
        $blocked=$false
        try { & $tracking @contest -Action pause -LockTimeoutSeconds 0 | Out-Null } catch { $blocked=$_.Exception.Message -like 'E_PROJECT_BUSY*' }
        Assert-Bundle $blocked '短事务冲突时未返回明确的等待原因'
    } finally { $held.Dispose() }
    '通过：合成双向绑定、星辰桥两群和 Example 周报、09/21 点脚本、班会与面试、人工已交、故障与重试。未接触真实微信或调度。'
} finally {
    $actual=[IO.Path]::GetFullPath($dir)
    $allowed=[IO.Path]::GetFullPath($tempRoot)
    if((Split-Path -Parent $actual) -ceq $allowed -and (Split-Path -Leaf $actual) -match '^project-bundles-[a-f0-9]{32}$') {Remove-Item -LiteralPath $actual -Recurse -Force}
}
