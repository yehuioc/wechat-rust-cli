# 使用项目的正式 CLI、导出、材料存储与读回入口。所有会话和附件都是本次创建的合成数据。
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot '../scripts/env.ps1')
$entry=Join-Path $projectRoot 'scripts/selected-material.ps1'
$export=Join-Path $projectRoot 'scripts/export-chat.ps1'
$cli=Join-Path $projectRoot 'target/x86_64-pc-windows-msvc/release/wechat-cli.exe'
$workspace=Join-Path $projectRoot '.tmp'
$data=Join-Path $workspace ('selected-material-'+[guid]::NewGuid().ToString('N'))
$agenda=Join-Path $data 'agenda'
$sources=Join-Path $agenda 'project-sources.json'
$index=Join-Path $agenda 'selected-materials.json'
$selection=Join-Path $data 'ids.json'
$materialArgs=@{DataDirectory=$data; Project='合成项目'}
$exportArgs=@{DataDirectory=$data; Account='test-account'; ConversationId='untracked'}
$utf8=[Text.UTF8Encoding]::new($false)

function Assert-Material([bool]$Condition,[string]$Message) {
    if (-not $Condition) { throw $Message }
}
function Assert-MaterialRejected([scriptblock]$Run,[string]$Code) {
    try { & $Run | Out-Null } catch {
        if ($_.Exception.Message -match $Code) { return }
        throw
    }
    throw "应拒绝的材料已被接受，预期 $Code"
}
function Write-MaterialJson([string]$Path,$Document) {
    [IO.File]::WriteAllText($Path,(ConvertTo-Json -InputObject $Document -Depth 80),$utf8)
}
function Get-SavedMaterials {
    (& $entry @materialArgs -Action list | ConvertFrom-Json -DateKind String -Depth 96).materials
}
function Get-RestartedMaterials {
    $output=& (Join-Path $PSHOME 'pwsh.exe') -NoProfile -NonInteractive -File $entry -DataDirectory $data -Action list -Project '合成项目'
    Assert-Material ($LASTEXITCODE -eq 0 -and $output -notmatch '不应进入项目') '重启后未能读取材料或混入未选择的消息'
    ($output | ConvertFrom-Json -Depth 96 -DateKind String).materials
}

try {
    [void][IO.Directory]::CreateDirectory($agenda)
    $existing=@{name='合成项目'; account='test-account'; enabled=$false; since='2026-10-20T00:00:00+08:00'
        targets=@(@{chat='tracked'; kind='group'; configured_name='原有来源'})}
    $other=@{name='另一项目'; account='test-account'; since=$existing.since;
        targets=@(@{chat='untracked'; kind='group'; configured_name='本项目内的群名'})}
    $foreign=@{name='其他账号'; account='other-account'; since=$existing.since; targets=$existing.targets}
    $configuration=@{schema_version=2; projects=@($existing,$other,$foreign)}
    Write-MaterialJson $sources $configuration
    $initialConfig=(Get-FileHash -LiteralPath $sources).Hash
    $empty=& $entry @materialArgs -Action list | ConvertFrom-Json
    Assert-Material ($empty.materials -is [array] -and -not $empty.materials.Length -and -not [IO.File]::Exists($index)) '空项目查询不应落盘'

    & $cli --data-dir $data list --cached | Out-Null
    Assert-Material ($LASTEXITCODE -eq 0) 'CLI 未能初始化合成归档'
    $python=@'
import hashlib, json, pathlib, sqlite3, sys
root = pathlib.Path(sys.argv[1])
db = sqlite3.connect(root / 'wechat.sqlite3')
owner, chat = 'test-account', 'untracked'
enc = lambda obj: json.dumps(obj, ensure_ascii=False)
c = dict(account_id=owner, id=chat, display_name='未订阅的群', kind='group', identity_verified=True)
db.execute('INSERT INTO conversations VALUES(?,?,?,?)', (owner, chat, chat, enc(c)))
db.execute('INSERT INTO conversation_roster VALUES(?,?)', (owner, chat))
def message(seq, mid, body, kind='text', media=None):
    ts = 1796112000000 + 1000 * seq
    row = dict(account_id=owner, conversation_id=chat, id=mid, sender_id='sender', sender_name='合成发言人',
               timestamp_ms=ts, sequence=seq, direction='incoming', kind=kind, text=body, media=media or [])
    db.execute('INSERT INTO messages VALUES(?,?,?,?,?,?,?)',(owner, chat, mid, ts, seq, enc(row), ts))
message(1, 'z', '选取时原文 🐱')
message(2, 'between', '不应进入项目的其他消息')
message(3, 'a', '选取时原文 🐱')
content = b'only the selected file'
media = root / 'media' / hashlib.sha256(content).hexdigest()
media.parent.mkdir()
media.write_bytes(content)
ref = dict(id='doc', locator='', quality='original', mime_type='text/plain', unavailable_reason=None)
db.execute('INSERT INTO media(account,conversation,message,id,json,path,error,source_json,created) VALUES(?,?,?,?,?,?,?,?,?)',
           (owner, chat, 'file', ref['id'], enc(ref), str(media), None, enc(ref), 1796112004000))
message(4, 'file', f'<msg><appmsg><type>6</type><title>手册.txt</title><appattach><fileext>txt</fileext><totallen>{len(content)}</totallen><filemd5>{hashlib.md5(content).hexdigest()}</filemd5></appattach></appmsg></msg>', 'other', [ref])
message(5, 'forward', '<msg><appmsg><type>19</type><title>合并转发</title><recordinfo><datalist>'
    '<dataitem datatype="1"><sourcename>原作者</sourcename><messageuuid>inner-id</messageuuid><srcMsgCreateTime>1796111000</srcMsgCreateTime><datadesc>原始要求</datadesc></dataitem>'
    '<dataitem datatype="8"><datatitle>尚未取得.pdf</datatitle></dataitem>'
    '</datalist></recordinfo></appmsg></msg>', 'other')
db.commit()
db.close()
'@
    $python | & python -B - $data
    Assert-Material ($LASTEXITCODE -eq 0) '创建合成消息失败'
    $whole=& $export @exportArgs -OutputName 'range' | ConvertFrom-Json
    Assert-MaterialRejected { & $entry @materialArgs -Action add -Directory $whole.output } 'E_MATERIAL_SELECTION'
    Write-MaterialJson $selection @{account_id='test-account';conversation_id='untracked';message_ids=@('file','z')}
    $result=& $export @exportArgs -MessageIdsFile $selection -OutputName 'chosen' | ConvertFrom-Json
    $folder=$result.output
    Assert-MaterialRejected { & $entry -DataDirectory $data -Project '未建项目' -Action add -Directory $folder } 'E_PROJECT_NOT_FOUND'
    Assert-MaterialRejected { & $entry -DataDirectory $data -Project '其他账号' -Action add -Directory $folder } 'E_MATERIAL_ACCOUNT'
    Assert-MaterialRejected { & $entry @materialArgs -Action add -Directory $agenda } 'E_PACKAGE_PATH'
    Write-MaterialJson $sources @{projects=@($existing,$existing)}
    Assert-MaterialRejected { & $entry @materialArgs -Action add -Directory $folder } 'E_PROJECT_CONFIG'
    Write-MaterialJson $sources $configuration
    Assert-Material (-not [IO.File]::Exists($index)) '拒绝的选择仍然写入索引'

    $added=& $entry @materialArgs -Action add -Directory $folder | ConvertFrom-Json
    Assert-Material ($added.added -and $added.material.state -eq 'ready' -and $added.material.count -eq 2 -and
        $added.material.display_name -ceq '未订阅的群' -and $added.material.attachments -eq 1 -and ($added.material.messages.id -join ',') -ceq 'z,file' -and
        $added.material.origins[0].source -ceq '选取时原文 🐱' -and $added.material.origins[1].attachment_name -ceq '手册.txt') '未按原顺序取得所选消息和附件'
    $again=& $entry @materialArgs -Action add -Directory $folder | ConvertFrom-Json
    Assert-Material (-not $again.added -and $again.material.id -ceq $added.material.id) '重试重复添加'
    $otherView=& $entry -DataDirectory $data -Action list -Project '另一项目' | ConvertFrom-Json
    Assert-Material ($otherView.materials.Length -eq 0) '同账号不同项目串入材料'
    $file=Join-Path $added.material.directory $added.material.messages[1].media[0].path
    $original=[IO.File]::ReadAllBytes($file)
    Assert-Material ([Text.Encoding]::UTF8.GetString($original) -ceq 'only the selected file') '未能打开已登记附件'

    Write-MaterialJson $selection @{account_id='test-account';conversation_id='untracked';message_ids=@('a','forward')}
    $second=& $export @exportArgs -MessageIdsFile $selection -OutputName 'second' | ConvertFrom-Json
    $partial=& $entry @materialArgs -Action add -Directory $second.output | ConvertFrom-Json
    $inner=$partial.material.origins[1]
    Assert-Material ($partial.added -and $partial.material.state -ceq 'partial' -and $partial.material.missing_attachments -eq 1 -and
        $inner.message_id -ceq 'forward' -and $inner.nested_path -ceq '/0' -and $inner.forward_id -ceq 'uuid:inner-id' -and
        $inner.source_sender_name -ceq '原作者' -and $inner.timestamp_ms -eq 1796111000000 -and $inner.outer_timestamp_ms -eq 1796112005000) '内层原话、身份或附件缺口丢失'

    # 同一单条选择并发重试，另有一条同文异号的新选择，两个结果都必须保留。
    $singles=@(foreach ($mid in 'a','z') {
        Write-MaterialJson $selection @{account_id='test-account';conversation_id='untracked';message_ids=@($mid)}
        (& $export @exportArgs -MessageIdsFile $selection -OutputName "single-$mid" | ConvertFrom-Json).output
    })
    # Old exports by ID have no display name. Only the matching project
    # binding may supply it, without a new roster read or a subscription.
    foreach ($copy in $singles) {
        $manifest=Join-Path $copy 'messages.json'
        $legacy=Get-Content -Raw -LiteralPath $manifest | ConvertFrom-Json -Depth 96 -DateKind String
        $legacy.display_name=$null
        Write-MaterialJson $manifest $legacy
    }
    $requests=@($singles[0],$singles[1],$singles[0])
    $results=@($requests | ForEach-Object -Parallel {
        & $using:entry -Action add -Project '另一项目' -DataDirectory $using:data -Directory $_ | ConvertFrom-Json
    } -ThrottleLimit 3)
    $otherView=& $entry -DataDirectory $data -Action list -Project '另一项目' | ConvertFrom-Json
    Assert-Material ($results.Length -eq 3 -and @($results | Where-Object added).Count -eq 2 -and
        $otherView.materials.Length -eq 2 -and ($otherView.materials.display_name -join ',') -ceq '本项目内的群名,本项目内的群名' -and
        ($otherView.materials.selected_message_ids | Sort-Object) -join ',' -ceq 'a,z') '并发重试重复写入或丢失了同文异号消息'

    # 重新启动一个进程，撤走合成归档。读回只能依靠索引及首次添加时核实的导出。
    [IO.File]::Move((Join-Path $data 'wechat.sqlite3'),(Join-Path $data 'offline.sqlite3'))
    $after=@(Get-RestartedMaterials)
    Assert-Material ($after.Length -eq 2 -and $after[0].state -eq 'ready' -and $after[1].state -eq 'partial' -and
        $after[0].messages[0].id -ceq 'z' -and $after[1].messages[0].id -ceq 'a' -and
        -not [IO.File]::Exists((Join-Path $data 'wechat.sqlite3'))) '重启后混入同文消息或重新读取归档'
    Assert-Material ((Get-FileHash -LiteralPath $sources).Hash -ceq $initialConfig -and
        -not [IO.File]::Exists((Join-Path $agenda 'agenda.json'))) '单次材料改变了项目来源、暂停状态或日程'

    # 同样大小的替换件、硬链接和整个目录被移除都不得冒充原文件。
    [IO.File]::WriteAllBytes($file,[byte[]]::new($original.Length))
    $bad=@(Get-SavedMaterials)
    Assert-Material ($bad[0].state -ceq 'changed' -and -not $bad[0].directory -and -not $bad[0].messages[1].media[0].path -and
        $bad[0].origins[0].source -ceq '选取时原文 🐱' -and $bad[1].state -ceq 'partial') '替换件被信任或影响其他材料'
    Assert-MaterialRejected { & $entry @materialArgs -Action add -Directory $folder } 'E_PACKAGE_HASH'
    [IO.File]::WriteAllBytes($file,$original)
    $otherLink=Join-Path $data 'same-bytes.txt'
    [void](New-Item -ItemType HardLink -Path $otherLink -Target $file)
    Assert-MaterialRejected { & $entry @materialArgs -Action add -Directory $folder } 'E_PACKAGE_PATH'
    [IO.File]::Delete($otherLink)
    $moved=Join-Path $data 'exports/moved'
    [IO.Directory]::Move($folder,$moved)
    $lost=@(Get-SavedMaterials)
    Assert-Material ($lost[0].state -ceq 'missing' -and -not $lost[0].directory -and $lost[0].messages[0].text -ceq '选取时原文 🐱') '移除导出后未保留原话和失效状态'
    $repaired=& $entry @materialArgs -Action add -Directory $moved | ConvertFrom-Json
    Assert-Material (-not $repaired.added -and $repaired.material.directory -ceq $moved -and @(Get-SavedMaterials).Length -eq 2) '精确副本重新关联失败'

    # 无数据库时由正式入口导出快照。临时编号故意和上面的两条归档消息重合。
    $click=@{account_id='test-account'; conversation_id='untracked'; selection_id='click-1'; expected_count=3
        messages=@(foreach ($mid in 'a','forward') {
            @{account_id='test-account'; conversation_id='untracked'; id=$mid; sender_id='sender'; sender_name='快照作者'
              timestamp_ms=1796111000000; direction='incoming'; kind='text'; text="临时原话 $mid"; media=@()}
        })}
    $bytes=$utf8.GetBytes('仅本次选取的原件')
    $md5=[Convert]::ToHexString([Security.Cryptography.MD5]::HashData($bytes)).ToLowerInvariant()
    $sha=[Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
    $click.messages+=@(@{account_id='test-account';conversation_id='untracked';id='file';sender_id='sender';sender_name='快照作者'
        timestamp_ms=1796111000000; direction='incoming'; kind='other'; media=@()
        text="<msg><appmsg><type>6</type><title>手册.txt</title><appattach><fileext>txt</fileext><totallen>$($bytes.Length)</totallen><filemd5>$md5</filemd5></appattach></appmsg></msg>"})
    Write-MaterialJson $selection $click
    $parts=Join-Path $data 'selected-attachments.json'
    Write-MaterialJson $parts @{selection_id='click-1';snapshot_sha256=(Get-FileHash -LiteralPath $selection).Hash.ToLowerInvariant()
        attachments=@(@{message_id='file';nested_path='';media_id='';quality='original';sha256=$sha;content_base64=[Convert]::ToBase64String($bytes)})}
    $temp=(& $export @exportArgs -SelectionSnapshotFile $selection -SnapshotAttachmentsFile $parts -OutputName 'snapshot' | ConvertFrom-Json).output
    $tempFile=Join-Path $temp 'messages.json'
    $originalSnapshot=[IO.File]::ReadAllText($tempFile)
    $snapshot=ConvertFrom-Json -InputObject $originalSnapshot -Depth 64 -DateKind String
    $snapshot.selected_message_ids=@('a','a','file')
    Write-MaterialJson $tempFile $snapshot
    Assert-MaterialRejected { & $entry @materialArgs -Action add -Directory $temp } 'E_PACKAGE_SELECTION'
    $snapshot.selected_message_ids=@('forward','a','file')
    Write-MaterialJson $tempFile $snapshot
    Assert-MaterialRejected { & $entry @materialArgs -Action add -Directory $temp } 'E_PACKAGE_SELECTION'
    [IO.File]::WriteAllText($tempFile,$originalSnapshot,$utf8)
    $saved=& $entry @materialArgs -Action add -Directory $temp | ConvertFrom-Json
    Assert-Material ($saved.added -and $saved.material.origins[0].selection_mode -ceq 'snapshot' -and
        $saved.material.origins[1].selection_id -ceq 'click-1' -and $saved.material.origins[0].message_id -ceq 'a' -and
        $saved.material.snapshot_sha256 -eq (Get-FileHash -LiteralPath $selection).Hash -and
        $saved.material.origins[0].source -ceq '临时原话 a' -and -not [IO.File]::Exists((Join-Path $data 'wechat.sqlite3'))) '临时选择未保留其独立身份'
    [IO.File]::Delete($selection)
    [IO.File]::Delete($parts)
    $reopened=@(Get-RestartedMaterials)[2]
    $savedFile=Join-Path $reopened.directory $reopened.messages[2].media[0].path
    Assert-Material ($reopened.attachments -eq 1 -and (Get-FileHash -LiteralPath $savedFile).Hash -eq $sha -and
        $reopened.messages[2].media[0].source -ceq 'snapshot' -and $reopened.origins[0].selection_id -ceq 'click-1' -and
        $reopened.origins[0].source -ceq '临时原话 a' -and (Get-FileHash -LiteralPath $sources).Hash -ceq $initialConfig) '重启后快照证据丢失、误订阅，或使用了归档同名文件'
    $snapshot.selected_message_ids=@('a','forward','file')
    $snapshot.messages[0].text='伪造替换'
    Write-MaterialJson $tempFile $snapshot
    $old=@(Get-SavedMaterials)[2]
    Assert-Material ($old.state -ceq 'changed' -and $old.messages[0].text -ceq '临时原话 a' -and
        $old.origins[0].selection_id -ceq 'click-1' -and -not $old.directory) '临时证据被更新内容覆盖'
    Assert-MaterialRejected { & $entry @materialArgs -Action add -Directory $temp } 'E_MATERIAL_CHANGED|E_PACKAGE_'

    $edited=[IO.File]::ReadAllText($index).Replace('选取时原文','索引内篡改')
    [IO.File]::WriteAllText($index,$edited,$utf8)
    Assert-MaterialRejected { & $entry @materialArgs -Action list } 'E_MATERIAL_INDEX'
    [IO.File]::WriteAllText($index,'{broken',$utf8)
    Assert-MaterialRejected { & $entry @materialArgs -Action add -Directory $moved } 'E_MATERIAL_INDEX'
    Assert-Material ([IO.File]::ReadAllText($index) -ceq '{broken') '损坏索引被覆盖'
    'PASS 单次材料按项目保存、保留出处并可重启读回，未添加订阅；替换、移除、越界、临时身份均已核对。'
} finally {
    if ([IO.Directory]::Exists($data)) {
        $actual=(Resolve-Path -LiteralPath $data).ProviderPath
        if ($actual -ceq $data -and [IO.Path]::GetDirectoryName($actual) -ceq $workspace -and
            [IO.Path]::GetFileName($actual) -cmatch '^selected-material-[0-9a-f]{32}$') {
            Remove-Item -LiteralPath $actual -Recurse -Force
        }
    }
}
