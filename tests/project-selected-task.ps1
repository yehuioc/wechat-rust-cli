# 用正式的离线快照导出和材料清单生成输入。持续刷新使用隔离的合成会话和名单。
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot '../scripts/env.ps1')
. (Join-Path $PSScriptRoot '../scripts/project-tasks.ps1')
. (Join-Path $PSScriptRoot '../scripts/project-tracking-store.ps1')
. (Join-Path $PSScriptRoot '../scripts/project-changes.ps1')
$tmp=Join-Path $projectRoot '.tmp'
$data=Join-Path $tmp ('project-selected-task-'+[guid]::NewGuid().ToString('N'))
$dir=Join-Path $data 'agenda'
$config=Join-Path $dir 'project-sources.json'
$index=Join-Path $dir 'selected-materials.json'
$actions=Join-Path $dir 'project-task-actions.json'
$agenda=Join-Path $dir 'agenda.json'
$action=Join-Path $projectRoot 'scripts/project-task-action.ps1'
$tracking=Join-Path $projectRoot 'scripts/project-tracking.ps1'
$scripts=Join-Path $data 'scripts'
$refresh=Join-Path $scripts 'update-agenda.ps1'
$mock=Join-Path $data 'cached.ps1'
$projectName='合成活动'
$account='test-account'

function Assert-Selected($Ok,[string]$Message) { if (-not $Ok) { throw $Message } }
function Assert-Rejected([scriptblock]$Run,[string]$Code) {
    try { & $Run | Out-Null } catch { if ($_.Exception.Message -match $Code) { return }; throw }
    throw "未拒绝无效创建，预期 $Code"
}
function Read-TestJson($Path) { ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($Path)) -Depth 96 -DateKind String }
function Write-TestJson($Path,$Value) { [IO.File]::WriteAllText($Path,(ConvertTo-Json -InputObject $Value -Depth 96 -Compress)) }
function Save-TestSelection([string]$Selection) {
    $path=Join-Path $data ($Selection+'.json')
    Write-TestJson $path @{
        account_id=$account;conversation_id='untracked';selection_id=$Selection;expected_count=2
        messages=@(foreach ($id in 'same-id','another-id') {
            @{account_id=$account;conversation_id='untracked';id=$id;sender_id='sender';sender_name='合成作者'
              timestamp_ms=1796111000000;direction='incoming';kind='text';text="对照样本 $id";media=@()}
        })
    }
    $export=& (Join-Path $projectRoot 'scripts/export-chat.ps1') -DataDirectory $data -Account $account -ConversationId 'untracked' -SelectionSnapshotFile $path -OutputName $Selection | ConvertFrom-Json
    $stored=& (Join-Path $projectRoot 'scripts/selected-material.ps1') -Action add -Project $projectName -DataDirectory $data -Directory $export.output | ConvertFrom-Json -Depth 96 -DateKind String
    $stored.material
}
try {
    [void][IO.Directory]::CreateDirectory($dir)
    [void][IO.Directory]::CreateDirectory($scripts)
    foreach ($file in 'update-agenda.ps1','agenda-cli-read.ps1','agenda-events.ps1','agenda-interviews.ps1',
        'project-agenda-source.ps1','project-tracking-store.ps1','project-changes.ps1','project-personal.ps1','project-work.ps1','project-tasks.ps1','project-delivery.ps1') {
        Copy-Item -LiteralPath (Join-Path $projectRoot "scripts/$file") -Destination $scripts
    }
    [IO.File]::WriteAllText((Join-Path $scripts 'export-chat.ps1'),@'
param($Account,$ConversationId,$Since,[switch]$RecordsOnly)
if ($Account -cne 'test-account' -or $ConversationId -cne 'replacement' -or -not $RecordsOnly) { throw '读到了错误的会话' }
[pscustomobject]@{id='same-id';kind='text';direction='outgoing';sender_name='本人';timestamp_ms=1796111000000;text='我负责准备实验报告。'}
'@)
    $targets=@(@{chat='tracked';kind='group';configured_name='已跟踪的群'})
    $projects=@(foreach ($name in $projectName,'同账号项目','另一个账号') {
        @{name=$name;enabled=$false;since='2026-11-01T00:00:00+08:00';targets=$targets
          account=if ($name -eq '另一个账号') {'second-account'} else {$account}}
    })
    Write-TestJson $config @{schema_version=2;projects=$projects}
    [IO.File]::WriteAllText($mock,@'
if (($args -join ' ') -cne 'list --cached') { throw '只允许读取合成名单' }
'{"conversation":[{"id":"replacement","kind":"group","account_id":"test-account","display_name":"换入的群","identity_verified":true}]}'
exit 0
'@)
    $before=(Get-FileHash -LiteralPath $config).Hash
    $a=Save-TestSelection 'pick-a'
    $b=Save-TestSelection 'pick-b'
    $lost=Save-TestSelection 'pick-lost'
    [IO.Directory]::Move($lost.directory,(Join-Path $data 'removed-before-create'))
    $inputArgs=@{AgendaDirectory=$dir;Action='create';Title='整理样本';MaterialKey=$a.id}
    Assert-Rejected { & $action -AgendaDirectory $dir -Action create -Project $projectName -Title '失效材料' -MaterialKey $lost.id } 'E_PROJECT_MATERIAL'
    Assert-Rejected { & $action -AgendaDirectory $dir -Action create -Project $projectName -Title '没有摘要' } 'E_PROJECT_INPUT'
    Assert-Rejected { & $action @inputArgs -Project '同账号项目' } 'E_PROJECT_MATERIAL'
    Assert-Rejected { & $action @inputArgs -Project '另一个账号' } 'E_PROJECT_MATERIAL'
    Assert-Rejected { & $action @inputArgs -Project $projectName -Date '2026-11-31' } 'E_PROJECT_DATE'
    $items=Read-TestJson $index
    $items.materials+=@($items.materials[0])
    $original=[IO.File]::ReadAllBytes($index)
    Write-TestJson $index $items
    Assert-Rejected { & $action @inputArgs -Project $projectName } 'E_PROJECT_MATERIAL'
    [IO.File]::WriteAllBytes($index,$original)
    Assert-Selected (-not [IO.File]::Exists($agenda) -and -not [IO.File]::Exists($actions)) '无效操作不应生成日程或人工任务'

    $created=& $action @inputArgs -Project $projectName -Date '2027-01-04' -ExpectedActionsHash none | ConvertFrom-Json -DateKind String
    $id=Get-ProjectTaskKey @('selected',$account,$projectName,$a.id)
    $payload=Read-TestJson $agenda
    $t=$payload.project_tasks[0]
    Assert-Selected ($created.created -and $created.task_id -ceq $id -and $created.material_id -ceq $a.id -and
        $payload.project_tasks.Count -eq 1 -and $payload.project_snapshot.summary.mine -eq 1 -and
        $t.title -ceq $inputArgs.Title -and $t.source_kind -ceq 'selected' -and $t.ownership -ceq 'mine' -and
        $t.personal.planned_date -ceq '2027-01-04' -and $null -eq $t.date -and $null -eq $t.personal.date -and
        $t.origins.Count -eq 2 -and $t.origins[1].message_id -ceq 'another-id' -and $t.origins[1].source -ceq '对照样本 another-id' -and
        $t.origins[0].selection_id -ceq 'pick-a' -and $t.origins[0].selection_mode -ceq 'snapshot' -and $t.origins[0].sent_at -and
        $id -cin $payload.briefing.remaining -and $id -cnotin $payload.briefing.overdue) '选择、动手日或任务归属错误'
    $definition=(Read-TestJson $actions).$id.created_task
    Assert-Selected ($definition.material_id -ceq $a.id -and -not $definition.personal -and $definition.origins[1].selection_id -ceq 'pick-a') '原始定义丢失或混入临时状态'
    $argTask=@{AgendaDirectory=$dir;TaskId=$id}
    & $action @argTask -Action claim
    & $action @argTask -Action plan -Date '2027-01-08'
    & $action @argTask -Action work -PrepareOnly
    $draft=Join-Path $dir "工作底稿/$id.txt"
    $body=[IO.File]::ReadAllText($draft)
    Assert-Selected ($body.Contains('对照样本 same-id') -and $body.Contains('pick-a') -and $body.Contains('2027-01-08')) '底稿缺少选取时原话、选择身份或本人安排'
    [IO.File]::AppendAllText($draft,'人工修订')
    & $action @argTask -Action submit
    $oldHash=(Get-FileHash -LiteralPath $actions).Hash
    $oldAgenda=(Get-FileHash -LiteralPath $agenda).Hash
    $inputArgs.Title='再次点击时改动的文字'
    $retry=& (Join-Path $PSHOME 'pwsh.exe') -NoProfile -NonInteractive -File $action -Action create -Title $inputArgs.Title -MaterialKey $a.id -AgendaDirectory $dir -Project $projectName -Date '2027-02-03' | ConvertFrom-Json -DateKind String
    Assert-Selected (-not $retry.created -and $retry.task_id -ceq $id -and $retry.title -ceq '整理样本' -and $retry.personal.status -eq 'submitted' -and
        $retry.personal.planned_date -ceq '2027-01-08' -and (Get-FileHash -LiteralPath $actions).Hash -ceq $oldHash -and
        (Get-FileHash -LiteralPath $agenda).Hash -ceq $oldAgenda) '重复创建改写了人工记录或提交状态'
    $inputArgs.MaterialKey=$b.id
    $createdB=& $action @inputArgs -Project $projectName | ConvertFrom-Json -DateKind String
    Assert-Selected ($createdB.created -and $createdB.task_id -cne $id -and -not $createdB.planned_date -and
        (Get-FileHash -LiteralPath $config).Hash -ceq $before -and (Read-TestJson $agenda).project_tasks.Count -eq 2) '两份同文快照误并、误设日期或修改了跟踪范围'
    $snapshot=(Read-TestJson $agenda).project_snapshot
    $snapshot.updated='2026-12-01 09:00'
    $binding=@(Get-AgendaProjectBindings $config)[0]
    $auto=@{id='e'*64;project=$projectName;account=$account;title='整理样本'
        origins=@(@{account=$account;conversation_id='untracked';message_id='same-id';source='对照样本 same-id'})}
    $prior=Get-AgendaScopedProjectPrior $binding $snapshot @($auto,$t)
    Assert-Selected ($prior.tasks.Count -eq 1 -and $prior.tasks[0].id -ceq $auto.id) '持续取样错误沿用了临时选择'
    $binding.targets[0].chat='replacement'
    $prior=Get-AgendaScopedProjectPrior $binding $snapshot @($auto,$t)
    Assert-Selected ($prior.identity_hints.Count -eq 1 -and $prior.identity_hints[0].id -ceq $auto.id) '临时编号混入换来源时的匹配依据'

    & $tracking -Action save -Name $projectName -Account $account -ChatId replacement -AgendaDirectory $dir -CliPath $mock | Out-Null
    Assert-Selected ((Read-TestJson $agenda).project_tasks.Count -eq 2 -and (Read-TestJson $config).projects[-1].targets[0].chat -ceq 'replacement') '替换跟踪来源丢失人工任务或误订阅'
    [IO.Directory]::Move($a.directory,(Join-Path $data 'original'))
    $result=& $refresh -ProjectOnly -UseArchive -AgendaDirectory $dir -CliPath $mock | ConvertFrom-Json
    $after=Read-TestJson $agenda
    $first=@($after.project_tasks | Where-Object id -CEQ $id)
    $second=@($after.project_tasks | Where-Object id -CEQ $createdB.task_id)
    Assert-Selected ($result.project_tasks -eq 2 -and $first.Count -eq 1 -and $second.Count -eq 1 -and
        $first[0].personal.status -eq 'submitted' -and $first[0].origins[0].selection_id -ceq 'pick-a' -and
        $second[0].origins[0].selection_id -ceq 'pick-b' -and -not $first[0].tracking_missing -and
        'untracked' -cnotin $after.project_sources.conversation_id -and -not [IO.File]::Exists((Join-Path $data 'wechat.sqlite3'))) '刷新丢失任务、误绑同文来源或读取了其他消息'
    & $action @argTask -Action work -PrepareOnly
    Assert-Selected ([IO.File]::ReadAllText($draft).Contains('人工修订')) '重开底稿覆盖人工修订'
    & $tracking -Action resume -Name $projectName -AgendaDirectory $dir | Out-Null
    foreach ($iteration in 1,2) {
        $result=& $refresh -ProjectOnly -UseArchive -AgendaDirectory $dir -CliPath $mock | ConvertFrom-Json
        $after=Read-TestJson $agenda
        $active=@($after.project_snapshots | Where-Object project -CEQ $projectName)[0]
        $selected=@($after.project_tasks | Where-Object source_kind -CEQ 'selected')
        Assert-Selected ($result.project_tasks -eq 3 -and $active.refresh_state -eq 'archive' -and $active.summary.submitted -eq 1 -and
            $selected.Count -eq 2 -and $id -cin $selected.id -and $createdB.task_id -cin $selected.id -and
            $true -notin $selected.tracking_missing -and -not @($active.changes | Where-Object { $_.task_id -cin $selected.id }).Count) '持续取样吞并了人工任务或将其误报为来源变化'
    }
    & $tracking -Action pause -Name $projectName -AgendaDirectory $dir | Out-Null
    $changed=Read-TestJson $config
    $changed.projects[-1].account='second-account'
    $changed.projects[-1].targets[0].account='second-account'
    Write-TestJson $config $changed
    Assert-Rejected { & $action @argTask -Action reopen } 'E_PROJECT_CHANGED'
    $result=& $refresh -ProjectOnly -UseArchive -AgendaDirectory $dir -CliPath $mock | ConvertFrom-Json
    Assert-Selected ($result.project_tasks -eq 0 -and (Read-TestJson $agenda).project_tasks.Count -eq 0 -and
        (Read-TestJson $actions).$id.created_task.account -ceq $account) '换账号后仍显示旧资料或删除旧账号任务'
    '通过：一次性材料创建、选择身份、重试、提交、续写、换来源刷新以及账号隔离'
} finally {
    $clean=[IO.Path]::GetFullPath($data)
    if ((Split-Path -Parent $clean) -ceq $tmp -and (Split-Path -Leaf $clean) -cmatch '^project-selected-task-[0-9a-f]{32}$' -and [IO.Directory]::Exists($clean)) {
        Remove-Item -LiteralPath $clean -Recurse -Force
    }
}
