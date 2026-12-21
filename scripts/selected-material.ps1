[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('add','list')][string]$Action,
    [Parameter(Mandatory)][ValidateNotNullOrWhiteSpace()][string]$Project,
    [string]$Directory,
    [string]$DataDirectory=(Join-Path (Split-Path -Parent $PSScriptRoot) 'data')
)

$ErrorActionPreference='Stop'
if ([Console]::IsOutputRedirected) { [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false) }
. (Join-Path $PSScriptRoot 'project-tracking-store.ps1')
. (Join-Path $PSScriptRoot 'agenda-events.ps1')
. (Join-Path $PSScriptRoot 'export-chat-attachments.ps1')

# 一次性材料只读项目配置。不查询其他消息，不添加来源，不改变暂停或同步状态。
if (($Action -eq 'add') -ne $PSBoundParameters.ContainsKey('Directory') -or
    ($Action -eq 'add' -and [string]::IsNullOrWhiteSpace($Directory))) {
    throw 'E_MATERIAL_INPUT: 仅添加材料时需指定本次导出目录。'
}
if ([string]::IsNullOrWhiteSpace($DataDirectory)) { throw 'E_MATERIAL_PATH: 请指定本机数据目录。' }
try { $DataDirectory=Get-ExportLocalPath ([IO.Path]::GetFullPath($DataDirectory,$PWD.ProviderPath)) }
catch { throw 'E_MATERIAL_PATH: 请指定本机数据目录。' }
$agenda=Join-Path $DataDirectory 'agenda'
$bindingsPath=Join-Path $agenda 'project-sources.json'
$indexPath=Join-Path $agenda 'selected-materials.json'
$validator=Join-Path $PSScriptRoot 'package-chat.ps1'

function Assert-MaterialStorePath([string]$Path) {
    try { $file=Get-Item -LiteralPath $Path -Force }
    catch [Management.Automation.ItemNotFoundException] { return }
    if ($file -and ($file -isnot [IO.FileInfo] -or $file.LinkType -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint))) {
        throw 'E_MATERIAL_PATH: 项目存储文件不能是链接或目录。'
    }
}

function Get-MaterialProject {
    $folders=[Collections.Generic.Stack[IO.DirectoryInfo]]::new()
    for ($folder=[IO.DirectoryInfo]::new($agenda); $null -ne $folder; $folder=$folder.Parent) { $folders.Push($folder) }
    foreach ($folder in $folders) {
        if (-not $folder.Exists) { throw 'E_PROJECT_NOT_FOUND: 未找到已有项目。' }
        if ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'E_MATERIAL_PATH: 项目目录不能经过链接。' }
    }
    Assert-MaterialStorePath $bindingsPath
    $bindings=@(Get-AgendaProjectBindings $bindingsPath | Where-Object { $_.name.Equals($Project,[StringComparison]::Ordinal) })
    if ($bindings.Count -ne 1 -or [string]::IsNullOrWhiteSpace($bindings[0].account)) {
        throw 'E_PROJECT_NOT_FOUND: 请选择唯一的已有项目。'
    }
    $bindings[0]
}

function Read-MaterialIndex {
    Assert-MaterialStorePath $indexPath
    if (-not [IO.File]::Exists($indexPath)) { return }
    try {
        $index=ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($indexPath)) -DateKind String -Depth 96 -NoEnumerate
        if ($index -isnot [pscustomobject] -or $index.schema_version -ne 1 -or $index.materials -isnot [array]) { throw 'schema' }
        foreach ($row in $index.materials) {
            if ($row.messages -isnot [array] -or -not $row.messages.Length -or $row.messages.Length -ne $row.count -or
                $row.id -cnotmatch '^[0-9a-f]{64}\z' -or $row.markdown_sha256 -cnotmatch '^[0-9a-f]{64}\z' -or
                $row.export_name -isnot [string] -or $row.export_name -cnotmatch '^[\p{L}\p{N}_-]{1,80}\z' -or
                $row.account -isnot [string] -or $row.project -isnot [string] -or
                [string]::IsNullOrWhiteSpace($row.account) -or [string]::IsNullOrWhiteSpace($row.project) -or
                $row.evidence_sha256 -cne (Get-MaterialEvidenceHash $row)) { throw 'row' }
        }
    } catch { throw 'E_MATERIAL_INDEX: 本次材料索引损坏或版本不兼容，未覆盖原文件。' }
    $index.materials
}

function Get-MaterialEvidenceHash($Row) {
    # 导出丢失后，仍要能发现保存在索引中的原话、归属或临时身份被意外改写。
    $content=ConvertTo-Json -InputObject $Row.messages -Depth 96 -Compress
    Get-AgendaKey @($Row.project,$Row.account,$Row.conversation_id,$Row.display_name,$Row.selection_mode,$Row.selection_id,$Row.snapshot_sha256,
        $Row.id,$Row.markdown_sha256,$Row.count,$Row.attachments,$Row.missing_attachments,$Row.incomplete_entries,
        (ConvertTo-Json -InputObject $Row.selected_message_ids -Compress),$content)
}

function Get-MaterialOrigins($Row) {
    foreach ($message in $Row.messages) {
        $origin=@{
            account=$Row.account; conversation_id=$Row.conversation_id; group=$Row.display_name
            selection_mode=$Row.selection_mode; selection_id=$Row.selection_id; message_id=$message.id; direction=$message.direction
            message_kind=$message.kind; outer_timestamp_ms=$message.timestamp_ms
            outer_sender_id=$message.sender_id; outer_sender_name=$message.sender_name; outer_direction=$message.direction
        }
        # 与日程使用同一套内层路径、原作者、时间及编号解析。附件另由 messages[].media 逐项保留。
        if ($message.forwarded) {
            $entries=@(Get-AgendaForwardEntries $message.forwarded $origin)
            if ($entries.Count) {
                foreach ($entry in $entries) {
                    $entry.origin.source=$entry.text
                    $entry.origin.sender=$entry.origin.source_sender_name
                    if ($entry.sent) {
                        $entry.origin.timestamp_ms=$entry.sent.ToUnixTimeMilliseconds()
                        $entry.origin.sent_at=$entry.sent.ToString('yyyy-MM-dd HH:mm:ss zzz')
                    }
                    $entry.origin
                }
                continue
            }
        }
        $origin.timestamp_ms=$message.timestamp_ms
        if ($null -ne $message.timestamp_ms -and $message.timestamp_ms -ge -62135596800000 -and $message.timestamp_ms -le 253402271999999) {
            $origin.sent_at=[DateTimeOffset]::FromUnixTimeMilliseconds($message.timestamp_ms).ToOffset($agendaChina).ToString('yyyy-MM-dd HH:mm:ss zzz')
        }
        $origin.sender=$message.sender_name
        $origin.source_sender_name=$message.sender_name
        $origin.source=if ($message.text) { $message.text } elseif ($message.description) { $message.description } else { $message.file.name }
        if ($message.kind -ceq 'file') { $origin.attachment_name=$message.file.name }
        $origin
    }
}

function Clear-MaterialPaths($Forward) {
    foreach ($record in $Forward.records) {
        if ($record.attachment.path) { $record.attachment.path=$null }
        if ($record.forwarded) { Clear-MaterialPaths $record.forwarded }
    }
}

function Get-MaterialView($Row,$Verified) {
    $state='changed'
    $location=$null
    if (-not $Verified) {
        $source=Join-Path $DataDirectory 'exports' $Row.export_name
        try { $Verified=& $validator -ValidateOnly -Directory $source -DataDirectory $DataDirectory }
        catch {
            if ($_.Exception.Message -match '^E_PACKAGE_MISSING\b') { $state='missing' }
            elseif ($_.Exception.Message -notmatch '^E_PACKAGE_') { throw }
        }
    }
    if ($Verified -and $Verified.manifest_sha256 -ceq $Row.id -and $Verified.markdown_sha256 -ceq $Row.markdown_sha256) {
        $state=if ($Verified.has_gaps) { 'partial' } else { 'ready' }
        $location=$Verified.directory
    } else {
        # 导出移除或校验失败时仍显示选取时的原文，不能交付同名替换件或过期链接。
        foreach ($message in $Row.messages) {
            foreach ($item in $message.media) { if ($item.path) { $item.path=$null } }
            if ($message.forwarded) { Clear-MaterialPaths $message.forwarded }
        }
    }
    $origins=@(Get-MaterialOrigins $Row)
    $title=([string]$origins[0].source -replace '\s+',' ').Trim()
    if (-not $title) { $title=$Row.display_name }
    if ($title.Length -gt 64) {
        $length=if ([char]::IsHighSurrogate($title[63])) { 63 } else { 64 }
        $title=$title.Substring(0,$length)+'…'
    }
    [ordered]@{
        id=$Row.id; title=$title; added_at=$Row.added_at; account=$Row.account
        conversation_id=$Row.conversation_id; display_name=$Row.display_name
        selection_mode=$Row.selection_mode; selection_id=$Row.selection_id; snapshot_sha256=$Row.snapshot_sha256
        selected_message_ids=$Row.selected_message_ids
        count=$Row.count; attachments=$Row.attachments; missing_attachments=$Row.missing_attachments
        incomplete_entries=$Row.incomplete_entries; state=$state; directory=$location
        messages=$Row.messages; origins=$origins
    }
}

$binding=Get-MaterialProject
if ($Action -eq 'list') {
    $materials=@(foreach ($row in (Read-MaterialIndex)) {
        if ($row.project.Equals($Project,[StringComparison]::Ordinal) -and $row.account.Equals($binding.account,[StringComparison]::Ordinal)) {
            Get-MaterialView $row
        }
    })
    ConvertTo-Json -InputObject @{project=$Project; account=$binding.account; materials=$materials} -Depth 96 -Compress
    return
}

# 与打包共用整份导出校验，包括目录边界、选择集合、内层附件归属、大小及摘要。
# 耗时的文件读取放在短写锁外。拿到锁后复查项目，避免并发保存时串账号。
$checked=& $validator -ValidateOnly -Directory $Directory -DataDirectory $DataDirectory
$doc=$checked.manifest
if ($doc.selection_mode -isnot [string] -or $doc.selection_mode -cnotin 'message_ids','server_ids','snapshot') {
    throw 'E_MATERIAL_SELECTION: 仅接受本次明确选中的消息，不能用整段导出或不明身份代替。'
}
if ($doc.account_id -isnot [string] -or -not $doc.account_id.Equals($binding.account,[StringComparison]::Ordinal)) {
    throw 'E_MATERIAL_ACCOUNT: 材料与项目不属于同一账号。'
}
$row=[pscustomobject][ordered]@{
    project=$Project; account=$doc.account_id; conversation_id=$doc.conversation_id
    display_name=if (-not [string]::IsNullOrWhiteSpace($doc.display_name)) { $doc.display_name } else {
        # 用 ID 导出的清单可能没有显示名。仅取同一账号、同一会话的项目名称，不能按名字反查。
        $source=@($binding.targets | Where-Object {
            $_.account -ceq $doc.account_id -and $_.chat -ceq $doc.conversation_id
        })
        if ($source.Count -eq 1 -and -not [string]::IsNullOrWhiteSpace($source[0].configured_name)) {
            $source[0].configured_name
        } else { $doc.conversation_id }
    }
    selection_mode=$doc.selection_mode; selection_id=$doc.selection_id; snapshot_sha256=$doc.snapshot_sha256
    selected_message_ids=$doc.selected_message_ids
    # 导出清单包含选择身份、消息、内层位置和每份附件的摘要。索引不复制附件或整个归档。
    id=$checked.manifest_sha256; markdown_sha256=$checked.markdown_sha256; export_name=[IO.Path]::GetFileName($checked.directory)
    added_at=[DateTimeOffset]::UtcNow.ToString('o'); count=$checked.messages; attachments=$checked.attachments
    missing_attachments=$checked.missing_attachments; incomplete_entries=$checked.incomplete_entries; messages=$doc.messages
}
$row | Add-Member -NotePropertyName evidence_sha256 -NotePropertyValue (Get-MaterialEvidenceHash $row)
Assert-MaterialStorePath (Join-Path $agenda 'refresh.lock')
$lock=Enter-AgendaWriteLock $agenda
try {
    if (-not (Get-MaterialProject).account.Equals($row.account,[StringComparison]::Ordinal)) {
        throw 'E_MATERIAL_ACCOUNT: 项目账号已变更，未添加材料。'
    }
    $rows=@(Read-MaterialIndex)
    $added=$true
    $write=$true
    foreach ($previous in $rows) {
        if ($previous.export_name -ieq $row.export_name -and
            ($previous.id -cne $row.id -or $previous.markdown_sha256 -cne $row.markdown_sha256)) {
            throw 'E_MATERIAL_CHANGED: 该导出目录的内容已改变，请重新导出到新目录。'
        }
        if (-not $previous.project.Equals($Project,[StringComparison]::Ordinal) -or
            -not $previous.account.Equals($row.account,[StringComparison]::Ordinal)) { continue }
        if ($row.selection_id -and $previous.conversation_id -ceq $row.conversation_id -and
            $previous.selection_id -ceq $row.selection_id -and $previous.id -cne $row.id) {
            throw 'E_MATERIAL_CHANGED: 同一次临时选择对应的内容不一致，请重新选择。'
        }
        if ($previous.id -ceq $row.id) {
            if ($previous.markdown_sha256 -cne $row.markdown_sha256) { throw 'E_MATERIAL_CHANGED: 同一清单的可读原文不一致，请重新导出。' }
            # 同一份导出搬到新目录后，用户明确重新添加即可修复引用。
            $added=$false
            $write=$previous.export_name -cne $row.export_name
            $previous.export_name=$row.export_name
            $row=$previous
        }
    }
    if ($added) { $rows+=@($row) }
    if ($write) {
        $json=ConvertTo-Json -InputObject @{schema_version=1; materials=$rows} -Depth 96 -Compress
        Write-AgendaCheckedFile $indexPath $json
    }
} finally { $lock.Dispose() }
ConvertTo-Json -InputObject @{project=$Project; account=$row.account; added=$added; material=(Get-MaterialView $row $checked)} -Depth 96 -Compress
