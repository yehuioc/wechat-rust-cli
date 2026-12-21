$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$cmd = Join-Path $root 'scripts/project-task-action.ps1'
$dir = Join-Path $root ('.tmp/action-test-' + [Guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($dir)
$id = 'c'*64
$file = Join-Path $dir 'agenda.json'
$task = @{id=$id;ownership='mine';title='组员周报';date='2026-11-26';evidence_status='open';next_step='整理进展';requirements=@('列出下周计划');work_notes=@(@{sender='组员';group='项目群';sent_at='11-24 10:00';text='接口已完成联调'})}
$agenda = @{project_tasks=@($task)} | ConvertTo-Json -Depth 8
try {
    [IO.File]::WriteAllText($file,$agenda)
    $params=@{AgendaDirectory=$dir;TaskId=$id}
    function Get-ByteHash($Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }
    function Read-Task { (Get-Content -LiteralPath $file -Raw | ConvertFrom-Json -DateKind String).project_tasks[0] }
    $firstHash=Get-ByteHash $file
    & $cmd @params -Action tomorrow -ExpectedTaskHash $firstHash -ExpectedActionsHash none
    $states = Join-Path $dir 'project-task-actions.json'
    $saved = (Get-Content $states -Raw | ConvertFrom-Json -AsHashtable)[$id]
    if ($saved.planned_date -ne [DateTimeOffset]::UtcNow.ToOffset([TimeSpan]::FromHours(8)).AddDays(1).ToString('yyyy-MM-dd')) {throw '明天处理未保存'}
    & $cmd -AgendaDirectory $dir -TaskId $id -Action work -PrepareOnly
    $draft=Join-Path $dir "工作底稿/$id.txt"
    if ([IO.File]::ReadAllText($draft) -notmatch '接口已完成联调') {throw '底稿未取得材料'}
    if ([regex]::Matches([IO.File]::ReadAllText($draft),'下周计划待补').Count -ne 1) {throw '首次生成缺下周计划的周报没有标出缺项'}
    # 旧版已有同名底稿但没有来源索引。迁移时也应补齐一次缺项，并保留原文。
    $legacyId='d'*64
    $legacyPath=Join-Path $dir "工作底稿/$legacyId.txt"
    $legacy=$task.Clone()
    $legacy.id=$legacyId
    $legacy.work_notes+=@(
        @{sender='乙';text='测试工具已经接入了吗'},
        @{sender='丙';text='建议下周修复导出功能。'},
        @{sender='丁';text='发现了一个问题！'}
    )
    $legacyBody="组员周报`r`n我的草稿`r`n人工保留：原有结论"
    [IO.File]::WriteAllText($legacyPath,$legacyBody,[Text.UnicodeEncoding]::new($false,$true))
    [IO.File]::WriteAllText($file,(@{project_tasks=@($legacy)} | ConvertTo-Json -Depth 8))
    & $cmd -AgendaDirectory $dir -TaskId $legacyId -Action work -PrepareOnly
    $migrated=[IO.File]::ReadAllText($legacyPath)
    & $cmd -AgendaDirectory $dir -TaskId $legacyId -Action work -PrepareOnly
    if (-not $migrated.StartsWith($legacyBody,[StringComparison]::Ordinal) -or [regex]::Matches($migrated,'下周计划待补').Count -ne 1 -or
        $migrated -match '测试工具|建议下周|发现了一个问题' -or
        $migrated -cne [IO.File]::ReadAllText($legacyPath)) { throw '旧稿首次续写没有标出缺项、没有保留原文或二次追加重复' }
    [IO.File]::WriteAllText($file,$agenda)
    [IO.File]::AppendAllText($draft,'我的修改')
    [IO.File]::WriteAllText($file,$agenda)
    & $cmd -AgendaDirectory $dir -TaskId $id -Action work -PrepareOnly
    if (-not [IO.File]::ReadAllText($draft).EndsWith('我的修改')) {throw '刷新覆盖了用户的草稿'}
    $edited=[IO.File]::ReadAllText($draft)
    $task.work_notes+=@(@{sender='组员乙';group='项目群';message_id='update-2';sent_at='11-25 14:00';text='已经完成数据清理。下周计划继续联调。'})
    $task.requirements+=@('追加风险说明')
    [IO.File]::WriteAllText($file,(@{project_tasks=@($task)} | ConvertTo-Json -Depth 8))
    $nowHash=Get-ByteHash $file
    $actionsHash=Get-ByteHash $states
    foreach ($attempt in @(@{ExpectedTaskHash=$firstHash;ExpectedActionsHash=$actionsHash},@{ExpectedTaskHash=$nowHash;ExpectedActionsHash='none'},@{ExpectedTaskHash=$nowHash;ExpectedActionsHash=('f'*64)})) {
        foreach ($verb in @('work','complete')) {
            $blocked=$false
            try { & $cmd @params -Action $verb -PrepareOnly @attempt } catch { $blocked=$_.Exception.Message -like 'E_PROJECT_STALE*' }
            if (-not $blocked -or [IO.File]::ReadAllText($draft) -cne $edited -or (Get-ByteHash $file) -cne $nowHash -or (Get-ByteHash $states) -cne $actionsHash) { throw '失效的跨端选择写入了底稿、日程或人工状态' }
        }
    }
    & $cmd @params -Action work -PrepareOnly -ExpectedTaskHash $nowHash -ExpectedActionsHash $actionsHash
    $extended=[IO.File]::ReadAllText($draft)
    if (-not $extended.StartsWith($edited,[StringComparison]::Ordinal) -or $extended -notmatch '组员乙.+已经完成数据清理.+update-2' -or
        $extended -notmatch '下周计划继续联调' -or $extended -notmatch '追加风险说明' -or [regex]::Matches($extended,'接口已完成联调').Count -ne 1) {throw '新增材料缺来源、重复、覆盖人工稿或漏掉更新后的要求'}
    & $cmd @params -Action work -PrepareOnly
    if ([IO.File]::ReadAllText($draft) -cne $extended) {throw '同一批材料重复追加'}
    & $cmd @params -Action deadline -Date '2026-11-28' -Time '16:00'
    & $cmd @params -Action plan -Date '2026-11-25'
    $row=Read-Task
    if ($row.date -ne '2026-11-26' -or $row.personal.date -ne '2026-11-28' -or $row.personal.time -ne '16:00' -or
        $row.personal.deadline_source -ne 'manual' -or $row.personal.planned_date -ne '2026-11-25') { throw '消息期限、个人期限或动手日没有分离' }
    & $cmd @params -Action clear-deadline
    & $cmd @params -Action defer
    if ((Read-Task).personal.date -ne '2026-11-26' -or (Read-Task).personal.planned_date -le [DateTimeOffset]::UtcNow.ToOffset([TimeSpan]::FromHours(8)).ToString('yyyy-MM-dd')) {throw '清除人工期限或延后失败'}
    & $cmd @params -Action wait -Person '组员乙' -Material '测试结果' -Date '2026-11-25'
    $pending=(Read-Task).personal.waiting_for
    if ($pending.Count -ne 1 -or $pending[0].person -cne '组员乙') { throw '待收材料责任人缺失' }
    & $cmd @params -Action received -MaterialKey $pending[0].key
    if ((Read-Task).personal.waiting_for.Count) {throw '已收到的材料仍在等待'}
    & $cmd -AgendaDirectory $dir -TaskId $id -Action submit
    $saved = (Get-Content $states -Raw | ConvertFrom-Json -AsHashtable)[$id]
    if ($saved.submitted -ne $true -or ([IO.File]::ReadAllText($file) | ConvertFrom-Json).project_tasks[0].date -ne '2026-11-26') {throw '提交状态或原截止日错误'}
    $failed=$false
    try { & $cmd -AgendaDirectory $dir -TaskId $id -Action today } catch { $failed=$true }
    if (-not $failed) {throw '已提交仍能安排'}
    foreach ($step in @(@('complete','completed'),@('reopen','open'),@('cancel','cancelled'),@('reopen','open'))) {
        & $cmd @params -Action $step[0] -ExpectedTaskHash (Get-ByteHash $file) -ExpectedActionsHash (Get-ByteHash $states)
        $row=Read-Task
        if ($row.personal.status -ne $step[1] -or $row.evidence_status -ne 'open') { throw "人工操作与证据未分离 $step" }
    }
    $task.evidence_status='submitted'; $task.status_key='evidence-submit'
    [IO.File]::WriteAllText($file,(@{project_tasks=@($task)} | ConvertTo-Json -Depth 8))
    & $cmd @params -Action reopen
    if ((Read-Task).personal.status -ne 'open' -or (Read-Task).evidence_status -ne 'submitted') { throw '人工重开被旧提交证据遮住' }
    & $cmd @params -Action submit
    $task.delivery_status='resubmit'; $task.evidence_status='open'; $task.status_key='returned'; $task.rework_key='returned'
    [IO.File]::WriteAllText($file,(@{project_tasks=@($task)} | ConvertTo-Json -Depth 8))
    & $cmd @params -Action today
    if ((Read-Task).personal.status -ne 'open') {throw '新重交证据被旧人工提交遮住'}
    & $cmd @params -Action submit
    if ((Read-Task).personal.status -ne 'submitted') {throw '已重交无法重新收起'}
    $unchanged=Get-ByteHash $states
    $lock=[IO.File]::Open($file,'Open','Read','Read')
    try {
        $blocked=$false
        try { & $cmd @params -Action cancel } catch { $blocked=$true }
        if (-not $blocked -or (Get-ByteHash $states) -cne $unchanged) {throw '日程无法更新时人工操作没有回滚'}
    } finally { $lock.Dispose() }
    '通过：计划日期独立、持久提交、原话生成底稿、重开保留修改'
} finally {
    $actual=(Get-Item -LiteralPath $dir).FullName
    $allowed=(Get-Item -LiteralPath (Join-Path $root '.tmp')).FullName
    if ((Split-Path -Parent $actual) -ceq $allowed -and (Split-Path -Leaf $actual) -match '^action-test-[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $actual -Recurse -Force
    }
}
