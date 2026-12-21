# 只接收 origin.rs 定向测试创建的临时归档。使用正式入口生成待办，供侧栏重新读取。
[CmdletBinding()]
param([Parameter(Mandatory)][string]$DataDirectory)
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot '../scripts/env.ps1')
$root=(Resolve-Path -LiteralPath $DataDirectory).ProviderPath
if ([IO.Path]::GetDirectoryName($root) -cne (Join-Path $projectRoot '.tmp/tests') -or
    [IO.Path]::GetFileName($root) -cnotmatch '^origin-\d+-\d+-\d+$' -or
    (Get-Item -LiteralPath $root).Attributes -band [IO.FileAttributes]::ReparsePoint) {
    throw '只允许使用本项目来源测试创建的目录'
}
$agenda=Join-Path $root 'agenda'
if (Test-Path -LiteralPath $agenda) { throw '来源测试目录已使用' }
[void][IO.Directory]::CreateDirectory($agenda)
function Write-OriginFixture([string]$Path,$Value) {
    [IO.File]::WriteAllText($Path,(ConvertTo-Json -InputObject $Value -Depth 32),[Text.UTF8Encoding]::new($false))
}
$projectName='来源核对测试'
Write-OriginFixture (Join-Path $agenda 'project-sources.json') @{
    schema_version=2; projects=@(@{name=$projectName;account='test-account';enabled=$false
    since='2023-10-20T00:00:00+08:00';targets=@(@{chat='unrelated';kind='group';configured_name='另一个群'})})
}
$selection=Join-Path $root 'selection.json'
$exportArgs=@{DataDirectory=$root;Account='test-account';ConversationId='test-chat'}
foreach ($kind in 'message_ids','snapshot') {
    $selectionArgs=if ($kind -eq 'message_ids') {
        Write-OriginFixture $selection @{
            account_id='test-account';conversation_id='test-chat';message_ids=@('request','forward','mine','done')
        }
        @{MessageIdsFile=$selection}
    } else {
        # 同号同文的归档不能变成快照来源。手动提交也不能改变消息证据。
        Write-OriginFixture $selection @{
            account_id='test-account';conversation_id='test-chat';selection_id='local-click';expected_count=2
            messages=@(Get-Content -Raw -Encoding utf8 -LiteralPath (Join-Path $root 'snapshot.json') | ConvertFrom-Json -DateKind String)
        }
        @{SelectionSnapshotFile=$selection}
    }
    $export=& (Join-Path $projectRoot 'scripts/export-chat.ps1') @exportArgs @selectionArgs -OutputName $kind | ConvertFrom-Json
    $added=& (Join-Path $projectRoot 'scripts/selected-material.ps1') -DataDirectory $root -Project $projectName -Action add -Directory $export.output |
        ConvertFrom-Json -Depth 96 -DateKind String
    $action=Join-Path $projectRoot 'scripts/project-task-action.ps1'
    $created=& $action -Action create -Project $projectName -Title $kind -MaterialKey $added.material.id -AgendaDirectory $agenda |
        ConvertFrom-Json -DateKind String
    if (-not $created.created) { throw '材料未生成待办' }
    if ($kind -eq 'snapshot') {
        $submitted=& $action -Action submit -TaskId $created.task_id -AgendaDirectory $agenda -PassThru | ConvertFrom-Json
        if ($submitted.personal.status -ne 'submitted') { throw '快照任务的人工提交未保存' }
    }
}
