# Offline synthetic archive only. Uses the production CLI and export entry point;
# never connects to WeChat, a model, the network, or a native window.
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
$entry = Join-Path $project 'scripts/export-chat.ps1'
$cli = Join-Path $project 'target/x86_64-pc-windows-msvc/release/wechat-cli.exe'
$fixture = Join-Path $project ('.tmp/export-chat-' + [Guid]::NewGuid().ToString('N'))
$utf8 = [Text.UTF8Encoding]::new($false)
[void][IO.Directory]::CreateDirectory($fixture)
$baseArgs = @{ Account = 'fixture-account'; ConversationId = 'fixture-chat'; DataDirectory = $fixture }
$since = [DateTimeOffset]::Parse('2026-12-01T00:00:00+08:00')
$before = $since.AddSeconds(1010)
$selectionFile = Join-Path $fixture 'selection.json'

function Assert([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

function Write-Selection([object]$Ids, [string]$Conversation = 'fixture-chat') {
    [IO.File]::WriteAllText($selectionFile, (@{
        account_id = 'fixture-account'; conversation_id = $Conversation; message_ids = @($Ids)
    } | ConvertTo-Json -Depth 4), $utf8)
}

function Expect-Rejection([scriptblock]$Action, [string]$Pattern) {
    $caught = $false
    try { & $Action | Out-Null } catch {
        $caught = $true
        if ($_.Exception.Message -notmatch $Pattern) { throw "第 $($MyInvocation.ScriptLineNumber) 行预期匹配「$Pattern」，实际为「$($_.Exception.Message)」" }
    }
    Assert $caught "未拒绝：$Pattern"
}

try {
    $tokens = $null; $parseErrors = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile($entry,[ref]$tokens,[ref]$parseErrors)
    Assert ($parseErrors.Count -eq 0) '生产导出脚本语法错误'
    foreach ($node in $ast.EndBlock.Statements) {
        if ($node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -in @('Assert-NoReparsePoint','Test-ExportFileInUse','Publish-ExportDirectory')) {
            . ([scriptblock]::Create($node.Extent.Text))
        }
    }
    # Only hold a file in this test's own staging directory. Compare the
    # directory error with a sharing check against the exact open child.
    $staging = Join-Path $fixture '.export-publish-test'
    $published = Join-Path $fixture 'publish-test'
    $created = [IO.Directory]::CreateDirectory($staging).CreationTimeUtc.Ticks
    $manifestFile = Join-Path $staging 'messages.json'
    [IO.File]::WriteAllText($manifestFile,'{}',$utf8)
    $held = [IO.File]::Open($manifestFile,'Open','Read','Read')
    try {
        $moveError = $shareError = $null
        try { [IO.Directory]::Move($staging,$published) }
        catch { $moveError=$_.Exception.GetBaseException() }
        Assert ($null -ne $moveError) '本机未复现文件占用阻止目录改名'
        try { [IO.File]::Open($manifestFile,'Open','Read','None').Dispose() }
        catch { $shareError=$_.Exception.GetBaseException() }
        Assert ($moveError.HResult -in 0x80070005,0x80070020,0x80070021 -and
            $shareError.HResult -in 0x80070020,0x80070021) '文件占用无法独立核实'
        "Directory.Move: $($moveError.GetType().Name) 0x$($moveError.HResult.ToString('X8')), child: $($shareError.GetType().Name) 0x$($shareError.HResult.ToString('X8'))"
        # Release only when the actual publisher reports a verified conflict.
        # No timer race, sleep override or filesystem mock.
        Publish-ExportDirectory $staging $published $created -Verbose 4>&1 | ForEach-Object {
            if ($_ -is [Management.Automation.VerboseRecord] -and $_.Message -like 'E_EXPORT_BUSY *') {
                $held.Dispose()
            }
        }
        Assert (-not $held.CanRead) '未在真实共享冲突后重试'
    } finally { $held.Dispose() }
    Assert (-not [IO.Directory]::Exists($staging) -and [IO.File]::ReadAllText((Join-Path $published 'messages.json')) -ceq '{}') '关闭占用句柄后同目录原文未能发布'

    $staging = Join-Path $fixture '.export-held-test'
    $published = Join-Path $fixture 'held-test'
    $created = [IO.Directory]::CreateDirectory($staging).CreationTimeUtc.Ticks
    $assetDir = [IO.Directory]::CreateDirectory((Join-Path $staging '附件'))
    $asset = Join-Path $assetDir.FullName '000001.txt'
    [IO.File]::WriteAllText($asset,'源附件',$utf8)
    $held = [IO.File]::Open($asset,'Open','Read','Read')
    try {
        $clock = [Diagnostics.Stopwatch]::StartNew()
        Expect-Rejection { Publish-ExportDirectory $staging $published $created } 'E_EXPORT_BUSY'
        Assert ($clock.ElapsedMilliseconds -lt 2500 -and -not [IO.Path]::Exists($published) -and
            [IO.File]::ReadAllText($asset) -ceq '源附件') '持续占用时超时、误发布或损坏源文件'
        # A second task claims the destination between two attempts.
        $other = Join-Path $published 'other.txt'
        Expect-Rejection {
            Publish-ExportDirectory $staging $published $created -Verbose 4>&1 | ForEach-Object {
                if ($_ -is [Management.Automation.VerboseRecord] -and $_.Message -like 'E_EXPORT_BUSY *') {
                    [void][IO.Directory]::CreateDirectory($published)
                    [IO.File]::WriteAllText($other,'别的任务',$utf8)
                    $held.Dispose()
                }
            }
        } '导出目录已存在'
        Assert ([IO.File]::ReadAllText($other) -ceq '别的任务' -and [IO.File]::ReadAllText($asset) -ceq '源附件' -and
            -not [IO.Path]::Exists((Join-Path $published '附件'))) '抢建同名时覆盖或混入其他任务'
    } finally { $held.Dispose() }
    Assert (-not (Test-ExportFileInUse ([IO.DirectoryInfo]::new($staging)) ([Diagnostics.Stopwatch]::StartNew()))) '没有独立占用证据仍判为共享冲突'

    # Initialize the fixture schema through the same offline read command as GUI use.
    & $cli --data-dir $fixture list --cached | Out-Null
    Assert ($LASTEXITCODE -eq 0) '正式 CLI 无法初始化合成归档'
    $python = @'
import base64, hashlib, json, pathlib, sqlite3, sys
root = pathlib.Path(sys.argv[1])
base = int(sys.argv[2])
db = sqlite3.connect(root / 'wechat.sqlite3')
enc = lambda x: json.dumps(x, ensure_ascii=False, separators=(',', ':'))
for chat in ('fixture-chat', 'other-chat'):
    c = dict(account_id='fixture-account', id=chat, display_name=chat, kind='friend', identity_verified=True)
    db.execute('INSERT INTO conversations VALUES(?,?,?,?)', ('fixture-account', chat, chat, enc(c)))
    db.execute('INSERT INTO conversation_roster VALUES(?,?)', ('fixture-account', chat))
def message(i, kind='text', text=None, media=None, chat='fixture-chat', mid=None):
    m = dict(account_id='fixture-account', conversation_id=chat, id=mid or f'm{i:04}',
             sender_id='sender', sender_name='合成发言人', timestamp_ms=base+i*1000,
             sequence=i, direction='incoming', kind=kind, text=text or f'正文 {i}', media=media or [])
    db.execute('INSERT INTO messages VALUES(?,?,?,?,?,?,?)',
               ('fixture-account', chat, m['id'], m['timestamp_ms'], i, enc(m), base))
    return m
def media(mid, kind, content, mime, outside=False):
    digest = hashlib.sha256(content).hexdigest()
    folder = root / ('outside' if outside else 'media')
    folder.mkdir(exist_ok=True)
    path = folder / digest
    path.write_bytes(content)
    r = dict(id=f'{kind}:{mid}', locator='not-a-local-path', quality='original', mime_type=mime, unavailable_reason=None)
    db.execute('INSERT INTO media(account,conversation,message,id,json,path,error,source_json,created) VALUES(?,?,?,?,?,?,?,?,?)',
               ('fixture-account','fixture-chat',mid,r['id'],enc(r),str(path),None,enc(r),base))
    return r
message(-1, text='BEFORE_RANGE_SECRET')
for i in range(1006):
    message(i)
nested = '<recordinfo><datalist><dataitem datatype="1"><sourcename>内层人</sourcename><datadesc>嵌套转发正文</datadesc></dataitem></datalist></recordinfo>'
forward = ('<msg><appmsg><type>19</type><title>合成合并转发</title><recordinfo><datalist>'
           '<dataitem datatype="1"><sourcename>原发言人</sourcename><datadesc>转发里的完整文字</datadesc></dataitem>'
           '<dataitem datatype="8"><datatitle>尚未归档.pdf</datatitle></dataitem>'
           '<dataitem datatype="17"><recordxml><![CDATA[' + nested + ']]></recordxml></dataitem>'
           '</datalist></recordinfo></appmsg></msg>')
message(1006, 'other', forward)
content = '已保存的合成文件正文'.encode()
md5 = hashlib.md5(content).hexdigest()
file_xml = f'<msg><appmsg><type>6</type><title>合成附件.txt</title><appattach><fileext>txt</fileext><totallen>{len(content)}</totallen><filemd5>{md5}</filemd5></appattach></appmsg></msg>'
ref = media('m1007', 'file', content, 'text/plain')
message(1007, 'other', file_xml, [ref])
ref = media('m1008', 'image', base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='), 'image/png')
message(1008, 'image', media=[ref])
message(1009, 'other', '<msg><appmsg><type>6</type><title>缺失文件.pdf</title><appattach><fileext>pdf</fileext></appattach></appmsg></msg>')
message(1010, text='ENDPOINT_SECRET')
message(1011, 'other', '<msg><appmsg><type>19</type><title>外层卡</title><recordinfo><datalist>'
        '<dataitem datatype="17"><datatitle>子卡</datatitle><datadesc>内层仍有摘要</datadesc></dataitem>'
        '<dataitem datatype="1"><datadesc>文字回复</datadesc><refermsgitem><type>3</type><displayname>内层作者</displayname>'
        '<referdesc>内层图片说明</referdesc></refermsgitem></dataitem></datalist></recordinfo></appmsg></msg>')
message(1012, 'other', '<msg><appmsg><type>57</type><title>引用回复</title><refermsg><type>3</type>'
        '<displayname>原图作者</displayname><svrid>72</svrid><referdesc>外层图片说明</referdesc>'
        '<content>&lt;img aeskey="SECRET" /&gt;</content></refermsg></appmsg></msg>')
message(1005, text='OTHER_CONVERSATION_SECRET', chat='other-chat', mid='other-secret')
ref = media('outside-message', 'image', b'not-an-image', 'image/png', outside=True)
message(1008, 'image', media=[ref], mid='outside-message')
db.commit()
db.close()
'@
    $python | & python -B - $fixture $since.ToUnixTimeMilliseconds()
    Assert ($LASTEXITCODE -eq 0) '合成归档生成失败'

    $preview = (& $entry @baseArgs -Since $since -Before $before -PreviewOnly) | ConvertFrom-Json
    Assert ($preview.count -eq 1011) '多页预览遗漏消息'
    Assert ($preview.messages[0].id -eq 'm0000') '多页预览没有按归档顺序开始'
    Assert ($preview.messages[-1].id -eq 'm1009') '多页预览顺序错误'
    Assert (@($preview.messages | Where-Object kind -eq 'forwarded').Count -eq 1) '预览未区分合并转发'
    Assert (@($preview.messages | Where-Object kind_label -eq '普通文件').Count -eq 2) '预览未区分普通文件'
    Assert (@($preview.messages | Where-Object { $_.summary -match 'SECRET' }).Count -eq 0) '范围或会话旁漏'
    Assert (-not (Test-Path -LiteralPath (Join-Path $fixture 'exports'))) '只读预览写入了导出目录'
    Assert ($null -eq $preview.messages[0].text -and $null -eq $preview.messages[0].forwarded -and $null -eq $preview.messages[0].path) '轻量预览泄露全文或附件路径'

    Write-Selection @('m1011','m1012')
    $notes = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'summaries' | ConvertFrom-Json
    $notesJson = Get-Content -LiteralPath (Join-Path $notes.output 'messages.json') -Raw | ConvertFrom-Json
    $notesMd = Get-Content -LiteralPath (Join-Path $notes.output '对话.md') -Raw
    $child = $notesJson.messages[0].forwarded.records[0]
    $lost = @('内层仍有摘要','内层图片说明','外层图片说明' | Where-Object { -not $notesMd.Contains($_) })
    Assert ($lost.Count -eq 0) "Markdown 遗漏 $($lost -join '、')。JSON 子卡摘要「$($child.description)」，图片说明「$($notesJson.messages[1].quote.description)」"
    Assert ($child.description -ceq '内层仍有摘要' -and -not $child.text -and $child.forwarded.records.Count -eq 0 -and
        $child.forwarded.detail_status -ceq 'summary_only' -and $child.forwarded.level -eq 1 -and
        $child.forwarded.unavailable_reason -match '明细' -and $notesJson.messages[1].quote.server_id -ceq '72' -and
        -not $notesJson.messages[1].quote.text -and $notes.incomplete_entries -eq 3 -and
        $notesMd -match '明细' -and $notesMd -notmatch 'SECRET') '把摘要或图片说明当成了完整内容，或丢失引用来源'

    Write-Selection @('m0000','m1006','m1007','m1008','m1009')
    $selectedPreview = (& $entry @baseArgs -Since $since -Before $before -MessageIdsFile $selectionFile -PreviewOnly) | ConvertFrom-Json
    Assert ($selectedPreview.count -eq 5) '预览精确多选不符'
    $result = (& $entry @baseArgs -Since $since.ToUniversalTime() -Before $before.ToUniversalTime() -MessageIdsFile $selectionFile -OutputName 'selected') | ConvertFrom-Json
    $payload = Get-Content -LiteralPath (Join-Path $result.output 'messages.json') -Raw | ConvertFrom-Json
    $markdown = Get-Content -LiteralPath (Join-Path $result.output '对话.md') -Raw
    Assert ($result.messages -eq 5 -and $result.forwarded -eq 1 -and $result.images -eq 1 -and $result.files -eq 1) '选择导出统计错误'
    Assert (($payload.messages.id -join ',') -ceq 'm0000,m1006,m1007,m1008,m1009') '导出未严格限制为所选稳定 ID'
    Assert ($payload.selected_message_ids.Count -eq 5 -and $payload.selection_mode -eq 'message_ids') '导出未保留选择方式'
    Assert ($payload.messages[1].forwarded.records[2].forwarded.records[0].text -eq '嵌套转发正文') '嵌套合并转发正文丢失'
    Assert ($markdown -match '转发里的完整文字' -and $markdown -match '嵌套转发正文') 'Markdown 未保留转发正文'
    Assert ($markdown.Contains('2026-12-01 00:00:00 +08:00') -and $markdown.Contains('2026-12-01 00:16:50 +08:00')) '时段边界未按北京时间显示'
    Assert ($markdown -match '普通文字' -and $markdown -match '普通文件' -and $markdown -match '合并转发') 'Markdown 类型未分清'
    Assert ($payload.files.Count -eq 2 -and $payload.missing_attachments.Count -eq 2) '文件及缺失附件清单不完整'
    Assert ($markdown -notmatch 'SECRET|正文 1\D') '导出带出未选择消息'
    $copied = Join-Path $result.output $payload.messages[2].media[0].path
    Assert ([IO.File]::ReadAllText($copied,$utf8) -eq '已保存的合成文件正文') '普通文件字节未保全'
    Assert ($payload.messages[3].media[0].quality -eq 'original') '图片质量标识回归'
    Assert ((Get-ChildItem -LiteralPath (Join-Path $result.output '附件') -File).Count -eq 2) '附件副本数量错误'
    $extended = $baseArgs.Clone()
    $extended.DataDirectory = '\\?\' + [IO.Path]::GetFullPath($fixture)
    $extendedResult = (& $entry @extended -MessageIdsFile $selectionFile -OutputName 'extended') | ConvertFrom-Json
    $manifest = Get-Content -LiteralPath (Join-Path $extendedResult.output 'messages.json') -Raw | ConvertFrom-Json
    Assert ($manifest.messages[2].media[0].sha256 -ceq $payload.messages[2].media[0].sha256 -and
        $manifest.messages[3].media[0].sha256 -ceq $payload.messages[3].media[0].sha256 -and
        (Get-ChildItem -LiteralPath (Join-Path $extendedResult.output '附件') -File).Count -eq 2) '扩展路径导出应保全相同的文件和图片'

    $records = @(& $entry @baseArgs -MessageIdsFile $selectionFile -RecordsOnly)
    Assert ($records.Count -eq 5 -and $records[2].file.name -eq '合成附件.txt' -and $records[2].unavailable_reason -match '文件内容未经核对') '原 RecordsOnly 调用失效'
    [IO.File]::WriteAllText($selectionFile, '["m0000","m0000"]', $utf8)
    $arraySelection = (& $entry @baseArgs -MessageIdsFile $selectionFile -PreviewOnly) | ConvertFrom-Json
    Assert ($arraySelection.count -eq 1 -and $arraySelection.messages[0].id -eq 'm0000') '数组输入或重复选择处理错误'
    $byName = (& $entry -Chat 'fixture-chat' -DataDirectory $fixture -Since $before -Before $before.AddSeconds(1) -PreviewOnly) | ConvertFrom-Json
    Assert ($byName.count -eq 1 -and $byName.messages[0].id -eq 'm1010') '原按准确名称调用或范围端点失效'

    # The same number and range can describe different selections. The message
    # identities are the only authority for an explicit selection.
    foreach ($pair in @(@('m0000','m0002'), @('m0001','m0003'))) {
        Write-Selection $pair
        $name = 'pair-' + $pair[0]
        $result = (& $entry @baseArgs -Since $since -Before $since.AddSeconds(4) -MessageIdsFile $selectionFile -OutputName $name) | ConvertFrom-Json
        $chosen = Get-Content -LiteralPath (Join-Path $result.output 'messages.json') -Raw | ConvertFrom-Json
        Assert (($chosen.messages.id -join ',') -ceq ($pair -join ',')) '同样条数的新选择混入间隔消息或上次勾选'
    }
    Expect-Rejection { & $entry @baseArgs -Since $since -Before $since.AddSeconds(4) -MessageIdsFile '' -OutputName 'missing-selection' } '选择文件路径'
    Assert (-not (Test-Path -LiteralPath (Join-Path $fixture 'exports/missing-selection'))) '空选择路径意外导出了整段'
    Expect-Rejection { & $entry @baseArgs -MessageIdsFile '  ' -RecordsOnly } '选择文件路径'
    [IO.File]::WriteAllText($selectionFile, '{"account_id":[],"conversation_id":"fixture-chat","message_ids":["m0001"]}', $utf8)
    # A JSON array is a type error. A valid but different conversation ID
    # is tested independently below, after successful deserialization.
    Expect-Rejection { & $entry @baseArgs -MessageIdsFile $selectionFile -PreviewOnly } '选择格式无效'
    Write-Selection @('m0001') 'sibling-chat'
    Expect-Rejection { & $entry @baseArgs -MessageIdsFile $selectionFile -PreviewOnly } '账号或会话不一致'
    [IO.File]::WriteAllText($selectionFile, '{"account_id":"fixture-account","conversation_id":"fixture-chat","selected_count":2}', $utf8)
    Expect-Rejection { & $entry @baseArgs -MessageIdsFile $selectionFile -PreviewOnly } 'message_ids'

    Write-Selection @()
    Expect-Rejection { & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'empty-selection' } '未选择消息'
    Write-Selection @('m0000') 'other-chat'
    Expect-Rejection { & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'wrong-chat' } '账号或会话不一致'
    Write-Selection @('m1010')
    Expect-Rejection { & $entry @baseArgs -Since $since -Before $before -MessageIdsFile $selectionFile -OutputName 'out-of-range' } '不在当前账号、会话或时间范围'
    Write-Selection @('M0000')
    Expect-Rejection { & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'case-mismatch' } '不在当前账号、会话或时间范围'
    Write-Selection @('outside-message')
    Assert ((@(& $entry @baseArgs -MessageIdsFile $selectionFile -RecordsOnly)).Count -eq 1) '只读入口检查了越界附件'
    Expect-Rejection { & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'outside-media' } '超出本地媒体目录'
    Assert (-not (Test-Path -LiteralPath (Join-Path $fixture 'exports/outside-media'))) '失败导出留下可误用的成品'
    Assert (@(Get-ChildItem -LiteralPath (Join-Path $fixture 'exports') -Directory -Filter '.export-*').Count -eq 0) '失败导出的临时目录未回收'

    # Exercise source IDs through the actual script. A damaged unselected row
    # between the chosen messages must not be decoded. No source directory exists.
    $prepareIndex = @'
import hashlib, json, pathlib, sqlite3, sys
root = pathlib.Path(sys.argv[1])
cache = root / 'source-cache'
cache.mkdir()
storage = str(root / 'absent' / 'db_storage')
cfg = dict(kind='database', expected_account_id='fixture-account', db_storage_root=storage,
           cache_root=str(cache), max_file_bytes=4096, key_env='UNSET_SYNTHETIC_KEY')
db = sqlite3.connect(root / 'wechat.sqlite3')
db.execute('INSERT OR REPLACE INTO state VALUES(?,?)', ('source_config', json.dumps(cfg)))
idx = sqlite3.connect(cache / 'source-index.sqlite')
idx.executescript("""
CREATE TABLE binding(id TEXT PRIMARY KEY);
CREATE TABLE aliases(alias TEXT PRIMARY KEY,mid TEXT);
CREATE TABLE records(talker TEXT,mid TEXT,alias TEXT PRIMARY KEY,current_server TEXT);
CREATE TABLE servers(talker TEXT,server TEXT,mid TEXT,PRIMARY KEY(talker,server));
CREATE TABLE alias_servers(alias TEXT PRIMARY KEY,server TEXT);
""")
idx.execute('INSERT INTO binding VALUES(?)', (hashlib.sha256(('fixture-account\0'+storage).encode()).hexdigest(),))
def bind(chat, server, mid, alias, active=True):
    idx.execute('INSERT OR IGNORE INTO servers VALUES(?,?,?)', (chat, server, mid))
    if active:
        idx.execute('INSERT INTO records VALUES(?,?,?,?)', (chat,mid,alias,server))
        idx.execute('INSERT INTO aliases VALUES(?,?)', (alias,mid))
        idx.execute('INSERT INTO alias_servers VALUES(?,?)', (alias,server))
for name, server in [('m0000','9007199254740993'), ('m1006','9007199254740994'),
                     ('m1007','9007199254740995'), ('m1008','-37')]:
    mid = 'db:'+name
    db.execute("UPDATE messages SET id=?,json=json_set(json,'$.id',?) WHERE id=?", (mid,mid,name))
    db.execute('UPDATE media SET message=? WHERE message=?', (mid,name))
    bind('fixture-chat',server,mid,name)
bind('fixture-chat','9007199254740993','db:m0000','additional-shard')
bind('other-chat','9007199254740993','db:secret','other-a')
bind('other-chat','909','db:m0000','other-b')
bind('fixture-chat','910','db:m0000','expired',False)
bind('fixture-chat','911','db:absent','not-archived')
db.execute("UPDATE messages SET json='malformed' WHERE id='m0001'")
db.commit()
idx.commit()
db.close()
idx.close()
'@
    $prepareIndex | & python -B - $fixture
    Assert ($LASTEXITCODE -eq 0) '合成来源索引创建失败'
    function Write-Servers([string[]]$Values) {
        [IO.File]::WriteAllText($selectionFile, (@{
            account_id='fixture-account'; conversation_id='fixture-chat'; server_ids=$Values
        } | ConvertTo-Json -Depth 4), $utf8)
    }
    Write-Servers @('9007199254740994','9007199254740993')
    $first = (& $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'source-first') | ConvertFrom-Json
    $one = Get-Content -LiteralPath (Join-Path $first.output 'messages.json') -Raw | ConvertFrom-Json
    Assert ($one.selection_mode -eq 'server_ids' -and ($one.messages.id -join ',') -ceq 'db:m0000,db:m1006') '来源选择顺序或账号范围错误'
    Assert ($one.messages[1].forwarded.records[2].forwarded.records[0].text -eq '嵌套转发正文') '来源选择漏掉内层记录'
    Write-Servers @('-37','9007199254740995')
    $second = (& $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'source-second') | ConvertFrom-Json
    $two = Get-Content -LiteralPath (Join-Path $second.output 'messages.json') -Raw | ConvertFrom-Json
    Assert (($two.messages.id -join ',') -ceq 'db:m1007,db:m1008' -and $second.images -eq 1) '同样条数的来源选择混入上次消息'
    $secondFile = Join-Path $second.output $two.messages[0].media[0].path
    Assert ((Get-FileHash -LiteralPath $secondFile).Hash -ceq (Get-FileHash -LiteralPath $copied).Hash) '来源选择附件字节不同'
    Write-Servers @('9007199254740993')
    $single = (& $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'source-single') | ConvertFrom-Json
    $singlePayload = Get-Content -LiteralPath (Join-Path $single.output 'messages.json') -Raw | ConvertFrom-Json
    Assert ($singlePayload.selected_message_ids -is [array] -and $singlePayload.selected_message_ids.Count -eq 1) '单选结果丢失数组结构'
    Expect-Rejection { & $entry @baseArgs -MessageIdsFile $selectionFile -Before $since -PreviewOnly } '时间范围'
    foreach ($bad in @('909','910','911','0','09007199254740993','9007199254740993','9223372036854775808')) {
        Write-Servers @('9007199254740993',$bad)
        Expect-Rejection { & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'invalid-source' } '来源记录|时间范围'
        Assert (-not (Test-Path -LiteralPath (Join-Path $fixture 'exports/invalid-source'))) '部分匹配仍产生导出'
    }
    foreach ($fields in @('"server_ids":[9007199254740993]', '"server_ids":["-37"],"message_ids":["db:m0000"]',
                           '"message_ids":["db:m0000"],"message_ids":["db:m1008"]', '"msg_id":["-37"]')) {
        [IO.File]::WriteAllText($selectionFile, ('{"account_id":"fixture-account","conversation_id":"fixture-chat",'+$fields+'}'), $utf8)
        Expect-Rejection { & $entry @baseArgs -MessageIdsFile $selectionFile -PreviewOnly } '格式无效'
    }
    # No fabricated media references for the ordinary files. As in reader.rs,
    # these arrive as "other" messages with XML and an empty media list.
    $originals = @'
import base64, hashlib, io, json, pathlib, sqlite3, sys, zipfile
from xml.sax.saxutils import escape
root = pathlib.Path(sys.argv[1])
base = int(sys.argv[2])
account, chat = 'fixture-account', 'fixture-chat'
source = root / (account + '_a123')
storage = source / 'db_storage'
storage.mkdir(parents=True)
month = source / 'msg' / 'file' / '2026-12'
month.mkdir(parents=True)
db = sqlite3.connect(root / 'wechat.sqlite3')
index = sqlite3.connect(root / 'source-cache/source-index.sqlite')
index.execute('ALTER TABLE records ADD COLUMN json TEXT')
index.execute('UPDATE binding SET id=?', (hashlib.sha256((account+'\0\\\\?\\'+str(storage)).encode()).hexdigest(),))
# Existing database configurations can store the unlimited Rust u64 value.
cfg=json.loads(db.execute("SELECT value FROM state WHERE key='source_config'").fetchone()[0])
cfg.update(db_storage_root=str(storage), max_file_bytes=(1<<64)-1)
db.execute("UPDATE state SET value=? WHERE key='source_config'",(json.dumps(cfg),))
def digest(data):
    return hashlib.md5(data).hexdigest()
def document():
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, 'w') as z:
        z.writestr('[Content_Types].xml','<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>')
        z.writestr('_rels/.rels','<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>')
        z.writestr('word/document.xml','<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>合成原文 🗂</w:t></w:r></w:p></w:body></w:document>')
    return stream.getvalue()
def pdf(label):
    data = b'%PDF-1.4\n%\xff\xfe\xfd\n%'+label+b'\n'
    offsets = []
    for i, obj in enumerate([b'/Type /Catalog /Pages 2 0 R', b'/Type /Pages /Kids [3 0 R] /Count 1',
                             b'/Type /Page /Parent 2 0 R /MediaBox [0 0 30 30] /Resources << >>'],1):
        offsets.append(len(data))
        data += b'%d 0 obj\n<< %s >>\nendobj\n' % (i,obj)
    return data + b'xref\n0 4\n0000000000 65535 f \n' + b''.join(b'%010d 00000 n \n' % n for n in offsets) + b'trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n' % len(data)
def plain(name,data,md5=None,size=None):
    return f'<msg><appmsg><type>6</type><title>{escape(name)}</title><appattach><fileext>{name.split(".")[-1]}</fileext><totallen>{size or len(data)}</totallen><filemd5>{digest(data) if md5 is None else md5}</filemd5></appattach></appmsg></msg>'
def entry(name,data,kind=8,extra=''):
    return f'<dataitem datatype="{kind}" dataid="reused"><datatitle>{name}</datatitle><datadesc>附件说明</datadesc><datafmt>{name.split(".")[-1]}</datafmt><fullmd5>{digest(data)}</fullmd5><datasize>{len(data)}</datasize>{extra}</dataitem>'
def add(i, body, refs=None, talker=chat, changed=False, when=None, kind='other'):
    mid='db:local-'+str(i)
    server=str(7000+i)
    msg=dict(account_id=account,conversation_id=chat,id=mid,timestamp_ms=when or base+i*1000,sequence=i,
             sender_id='sample',sender_name='发言人',direction='incoming',kind=kind,text=body,media=[])
    for rid,content,mime,quality in refs or []:
        path=root/'media'/hashlib.sha256(content).hexdigest()
        path.write_bytes(content)
        ref=dict(id=rid,locator='opaque',mime_type=mime,quality=quality,unavailable_reason=None)
        msg['media'].append(ref)
        db.execute('INSERT INTO media(account,conversation,message,id,json,path,source_json,created) VALUES(?,?,?,?,?,?,?,?)',
                   (account,chat,mid,rid,json.dumps(ref),str(path),json.dumps(ref),base))
    db.execute('INSERT INTO messages VALUES(?,?,?,?,?,?,?)',(account,chat,mid,msg['timestamp_ms'],i,json.dumps(msg),base))
    if changed: msg['text']='stale'
    index.execute('INSERT INTO records(talker,mid,alias,current_server,json) VALUES(?,?,?,?,?)',(talker,mid,mid,server,json.dumps(msg)))
    index.execute('INSERT INTO aliases VALUES(?,?)',(mid,mid))
    index.execute('INSERT INTO servers VALUES(?,?,?)',(talker,server,mid))
    index.execute('INSERT INTO alias_servers VALUES(?,?)',(mid,server))
word,first,second = document(),pdf(b'ONE'),pdf(b'TWO')
image=base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=')
for name,content in [('计划 [修订] #1.docx',word),('同名.pdf',first),('同名(1).pdf',second),('假.pdf',image)]:
    (month/name).write_bytes(content)
for name,content in [('word',word),('first',first),('second',second),('picture',image)]:
    (root/name).write_bytes(content)
add(1100,plain('计划 [修订] #1.docx',word))
add(1101,plain('同名.pdf',first))
inner = ('<recordinfo><datalist>'+entry('同名.pdf',second,8,'<refermsgitem><type>1</type><svrid>17</svrid><content>原引用</content></refermsgitem>')
         +entry('图.png',image,2)+entry('已清理.pdf',first)
         +'</datalist></recordinfo>')
card = ('<recordinfo><datalist>'+entry('同名.pdf',first)
        +'<dataitem datatype="17"><recordxml><![CDATA['+inner+']]></recordxml></dataitem>'
        +'<dataitem datatype="1"><datadesc>原顺序末尾</datadesc></dataitem></datalist></recordinfo>')
add(1102,'<msg><appmsg><type>19</type><recorditem>'+escape(card)+'</recorditem></appmsg></msg>',
    [('image:original',image,'image/png','original'),('file:unrelated',b'UNRELATED','application/pdf','original')])
add(1103,plain('同名.pdf',first,md5=''))
add(1104,plain('同名.pdf',first,md5='0'*32))
add(1105,plain('同名.pdf',first,size=len(first)+1))
add(1106,plain('同名.pdf',first),talker='other-chat')
add(1107,plain('同名.pdf',first),changed=True)
add(1108,plain('../2026-12/同名.pdf',first))
add(1109,plain('假.pdf',image))
add(1110,'<msg><appmsg><type>19</type><recordinfo><datalist>'+entry('图.png',image,2)+'</datalist></recordinfo></appmsg></msg>',
    [('image:thumb',image,'image/png','thumbnail')])
add(1111,plain('未下载.pdf',first))
add(1112,plain('同名.pdf',second))
add(1113,plain('硬链接.pdf',first))
(month/'硬链接.pdf').hardlink_to(root/'first')
add(1114,plain('同名.pdf',first).replace('</appmsg>','<md5>'+digest(second)+'</md5></appmsg>'))
add(1115,plain('同名.pdf',first).replace('<totallen>','<totallen>1</totallen><totallen>'))
add(1116,plain('同名.pdf:流',first))
add(1117,plain('只有别处.pdf',first))
(month.parent/'2026-11').mkdir()
(month.parent/'2026-11'/'只有别处.pdf').write_bytes(first)
# A verified name can reappear in another WeChat month, without
# admitting the out-of-tree link or the wrong-month file above.
(month.parent/'2026-11'/'计划 [修订] #1.docx').hardlink_to(month/'计划 [修订] #1.docx')
(month/'计划 [修订] #1(1).docx').hardlink_to(month/'计划 [修订] #1.docx')
# A file and two levels of forwarded history can share one file identity.
# Admit only the same account, conversation, record layout and exact basename.
def link_card(leaf, owner, key, path, dest=None):
    target = source/'msg'/'attach'/digest(owner.encode())/'2026-12'/'Rec'/key/'F'/path
    target.mkdir(parents=True,exist_ok=True)
    (target/(dest or leaf)).hardlink_to(month/leaf)
link_card('计划 [修订] #1.docx',chat,'000000001234abcd','1')
link_card('计划 [修订] #1.docx',chat,'000000001234beef','1_1')
for i, (owner, key, pos, dest) in enumerate([(chat+'other','1234567890abcdef','1',None),
    (chat,'abcdef','1',None),(chat,'1234567890abcdef','sample',None),
    (chat,'1234567890abcdef','1','different.pdf')], start=1180):
    leaf = f'越界卡片{i}.pdf'
    (month/leaf).write_bytes(first)
    link_card(leaf,owner,key,pos,dest)
    add(i,plain(leaf,first))
(month/'其他链接.pdf').write_bytes(first)
(month/'其他链接(复本).pdf').hardlink_to(month/'其他链接.pdf')
add(1123,plain('其他链接.pdf',first))
rtf = br'{\rtf1\ansi Original word document}'
(month/'旧文件.doc').write_bytes(rtf)
(root/'rtf').write_bytes(rtf)
add(1118,plain('旧文件.doc',rtf))
def image_card(data):
    return '<msg><appmsg><type>19</type><recordinfo><datalist>'+entry('图.png',data,2)+'</datalist></recordinfo></appmsg></msg>'
add(1119,image_card(image))
folder=source/'msg/attach'/digest(chat.encode())/'2026-12/Img'
folder.mkdir(parents=True)
(folder/(digest(image)+'_t.dat')).write_bytes(image)
other=source/'msg/attach'/digest(b'other-chat')/'2026-12/Img'
other.mkdir(parents=True)
(other/(digest(image)+'.dat')).write_bytes(image)
add(1120,plain('同名.pdf',first),when=base+31*86400000)
add(1121,plain('文件.docx',word),[('wrong:reference',image,'image/png','thumbnail')])
add(1122,plain('错配.pdf',first),[('wrong:digest',second,'application/pdf','original')])
# Reproduce the two selections made in File Transfer Assistant. Only the
# message structure is reproduced here. IDs, XML and all contents are synthetic.
def wrap(items, count=2):
    return f'<recordinfo><datalist count="{count}">{items}</datalist></recordinfo>'
def as_card(info):
    return '<msg><appmsg><type>19</type><recorditem>'+escape(info)+'</recorditem></appmsg></msg>'
def same(i):
    return f'<dataitem datatype="1"><srcMsgCreateTime>{base//1000+i}</srcMsgCreateTime><datadesc>重复原话</datadesc></dataitem>'
add(1130,'重复原话',kind='text')
add(1131,'重复原话',kind='text')
add(1132,plain('计划 [修订] #1.docx',word))
ac=wrap(same(1130)+entry('计划 [修订] #1.docx',word))
add(1133,as_card(ac))
bd=same(1131)+'<dataitem datatype="17"><recordxml><![CDATA['+ac+']]></recordxml></dataitem>'
add(1134,as_card(wrap(bd)))
add(1135,as_card(wrap(bd.replace('count="2"', 'count="3"'))))

# One short PCM recording and a single uncompressed AVI frame. All bytes are
# generated locally. A link in a card must never trigger a download.
import struct, wave
buf = io.BytesIO()
with wave.open(buf,'wb') as out:
    out.setparams((1,1,8000,0,'NONE','not compressed'))
    out.writeframes(bytes(range(256))*4)
audio = buf.getvalue()
def chunk(tag,data):
    return tag + struct.pack('<I',len(data)) + data + b'\0'*(len(data)%2)
frame = b'\x00\x00\xff\x00'
main = struct.pack('<14I',1000000,4,0,16,1,0,1,4,1,1,0,0,0,0)
stream = struct.pack('<4s4sIHH8I4h',b'vids',b'DIB ',0,0,0,0,1,1,0,1,4,0xffffffff,0,0,0,1,1)
bitmap = struct.pack('<IiiHHIIiiII',40,1,1,1,24,0,4,0,0,0,0)
video = chunk(b'RIFF',b'AVI '+chunk(b'LIST',b'hdrl'+chunk(b'avih',main)+
        chunk(b'LIST',b'strl'+chunk(b'strh',stream)+chunk(b'strf',bitmap)))+
        chunk(b'LIST',b'movi'+chunk(b'00db',frame))+chunk(b'idx1',struct.pack('<4sIII',b'00db',16,4,4)))
(root/'sound.wav').write_bytes(audio)
(root/'movie.avi').write_bytes(video)
add(1140,f'<msg><voicemsg md5="{digest(audio)}" length="{len(audio)}" aeskey="SECRET" /></msg>',
    [('audio:a',audio,'audio/wav','original')])
add(1141,'<msg><videomsg cdnvideourl="SECRET" /></msg>')
av=wrap(entry('短片.avi',video,4)+entry('录音.wav',audio,3)+
        '<dataitem datatype="5"><weburlitem><title>内页</title></weburlitem><link>https://example.invalid/in</link></dataitem>'+
        '<dataitem datatype="7"><datatitle>内层音乐</datatitle><streamweburl>https://example.invalid/tune</streamweburl></dataitem>',4)
add(1142,as_card(wrap('<dataitem datatype="17"><datadesc>音视频卡</datadesc><![CDATA['+av+']]></dataitem>',1)),
    [('a',audio,'audio/wav','unverified'),('v',video,'video/avi','original')])
add(1143,None,[('thumb',image,'image/png','thumbnail')],kind='image')
add(1144,None,[('derived',image,'image/png','original')],kind='image')
container=dict(path=str(root/'media/SECRET'),sha256='0'*64,format='wxgf',readable_is_derivative=True)
db.execute('INSERT INTO media_containers VALUES(?,?,?,?,?)',(account,chat,'db:local-1144','derived',json.dumps(container)))
add(1145,None,kind='image')
add(1146,'<appmsg><type>5</type><title>页面</title><des>副标题</des><url>https://example.invalid/a(b)?q=1&amp;b=2</url></appmsg>')
add(1147,'<appmsg><type>3</type><title>合成曲</title><des>创作者</des><url>https://example.invalid/music</url></appmsg>')
add(1148,'<sysmsg type="revokemsg"><revokemsg><replacemsg>某人撤回了一条消息</replacemsg><oldmsg>SECRET</oldmsg></revokemsg></sysmsg>')
add(1149,'<msg><appmsg><type>19</type><des>仅有外层摘要</des></appmsg></msg>')
add(1150,as_card(wrap('<dataitem datatype="17"><datadesc>已损坏的子卡摘要</datadesc><recordxml>&lt;bad</recordxml></dataitem>'+
        '<dataitem datatype="17"><datadesc>条目摘要</datadesc><recordinfo><title>内标题</title><desc>内部简介</desc></recordinfo></dataitem>')))
add(1151,'<appmsg><type>57</type><title>原引用和说明</title><refermsg><type>1</type><content>所引文字</content><referdesc>另一段描述</referdesc></refermsg></appmsg>')
add(1152,'<appmsg><type>5</type><title><![CDATA[[恶意](file:///not-to-open)'+'\n<img src="unsafe" />]]></title><url>javascript:alert(1)</url></appmsg>')
add(1153,as_card(wrap('<dataitem datatype="5"><link>file:///not-to-open</link></dataitem>'+
        '<dataitem datatype="5"><link>https://example.invalid/a&gt;)&#10;[bad](unsafe)</link></dataitem>')))
add(1154,plain('CON.pdf',first))
add(1155,plain(r'\\host\share\同名.pdf',first))
add(1156,as_card(wrap(entry('../同名.pdf',first)+entry('同名.pdf:stream',first))))
add(1157,plain('并非音频.wav',image),[('wrong',image,'image/png','original')])
add(1158,'<appmsg><type>5</type><url>https://name:SECRET@example.invalid/file</url></appmsg>')
add(1159,'<appmsg><type>19</type><recordinfo><datalist><dataitem datatype="17"><datadesc>深层摘要</datadesc>'
    +'<recordinfo><datalist><dataitem datatype="17"><datadesc>深度边界摘要</datadesc>'*7
    +'<recordinfo><datalist><dataitem datatype="1"><datadesc>SECRET</datadesc></dataitem></datalist></recordinfo>'
    +'</dataitem></datalist></recordinfo>'*8+'</appmsg>')
# Local AV requires a bound record and byte evidence. A preview must have a
# separate digest and size; matching a different leaf's original is not enough.
vid_dir = source/'msg/video/2026-12'
vid_dir.mkdir(parents=True)
(vid_dir/(digest(video)+'.avi')).write_bytes(video)
voice_dir = folder.parent/'Voice'
voice_dir.mkdir()
(voice_dir/(digest(audio)+'.wav')).write_bytes(audio)
add(1160,as_card(wrap(entry('本地视频.avi',video,4)+entry('本地语音.wav',audio,3))))
add(1161,as_card(wrap(entry('过期资料.avi',video,4),1)),changed=True)
add(1162,as_card(wrap(entry('预览图.png',b'not-local',2,f'<thumbfullmd5>{digest(image)}</thumbfullmd5><thumbsize>{len(image)}</thumbsize>')+
        entry('另一张.png',b'not-local',2,f'<thumbfullmd5>{digest(image)}</thumbfullmd5><thumbsize>{len(image)+1}</thumbsize>'))),
    [('preview',image,'image/png','thumbnail')])
add(1163,None,[('broken',bytes.fromhex('89504E470D0A1A0A00000000'),'image/png','original')],kind='image')
add(1164,'<appmsg><type>57</type><refermsg><type>3</type><content>没有单独字段的图片说明</content></refermsg></appmsg>')
add(1165,'<appmsg><type>6</type><title>原件.txt</title></appmsg>',[('cover',image,'image/png','original')])
add(1166,None,[('bad-hash',b'bad digest','image/png','original')],kind='image')
(root/'media'/hashlib.sha256(b'bad digest').hexdigest()).write_bytes(image)
db.commit()
index.commit()
db.close()
index.close()
'@
    $originals | & python -B - $fixture $since.ToUnixTimeMilliseconds()
    Assert ($LASTEXITCODE -eq 0) '原件测试数据生成失败'
    Write-Servers @('8102','8100','8101')
    $month = Join-Path $fixture 'fixture-account_a123/msg/file/2026-12'
    $held = [IO.File]::Open((Join-Path $month '计划 [修订] #1.docx'),'Open','Read','None')
    try {
        $overview = & $entry @baseArgs -MessageIdsFile $selectionFile -PreviewOnly | ConvertFrom-Json
        $only = @(& $entry @baseArgs -MessageIdsFile $selectionFile -RecordsOnly)
        $busy = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'busy' | ConvertFrom-Json
        $busyJson = Get-Content -LiteralPath (Join-Path $busy.output 'messages.json') -Raw | ConvertFrom-Json
        Assert ($busy.files -eq 3 -and $busyJson.messages[0].unavailable_reason -match '不可读取') '文件被占用时影响了其他附件或未保留原因'
    } finally { $held.Dispose() }
    Assert ($overview.count -eq 3 -and $only[0].unavailable_reason -match '未经核对' -and
        -not $only[2].forwarded.records[1].forwarded.records[0].attachment.path) '只读操作提前取得原件'
    # Match src/sidebar/export_io.rs: fresh non-interactive pwsh, scoped IDs,
    # ISO range and the explicitly selected synthetic data directory.
    Write-Selection @('db:local-1102','db:local-1100','db:local-1101')
    $rawResult = & pwsh.exe -NoLogo -NoProfile -NonInteractive -File $entry -Account $baseArgs.Account -ConversationId $baseArgs.ConversationId -DataDirectory $fixture -Since $since.AddSeconds(1100).ToString('o') -Before $since.AddSeconds(1103).ToString('o') -MessageIdsFile $selectionFile -OutputName 'originals'
    Assert ($LASTEXITCODE -eq 0) '侧栏使用的独立脚本进程导出失败'
    $saved = $rawResult | ConvertFrom-Json
    $manifest = Get-Content -LiteralPath (Join-Path $saved.output 'messages.json') -Raw | ConvertFrom-Json
    $md = Get-Content -LiteralPath (Join-Path $saved.output '对话.md') -Raw
    Assert ($saved.files -eq 4 -and $saved.images -eq 1 -and $saved.missing_attachments -eq 1 -and
        $saved.incomplete_entries -eq 1) "普通文档或嵌套原件导出不符 $($saved | ConvertTo-Json -Compress)"
    Assert (($manifest.messages.id -join ',') -ceq 'db:local-1100,db:local-1101,db:local-1102') '原件导出改变所选顺序'
    $outer = $manifest.messages[2].forwarded.records
    $inner = $outer[1].forwarded.records
    Assert ($inner[0].quote.text -eq '原引用' -and $outer[2].text -eq '原顺序末尾' -and
        $inner[0].attachment.nested_path -ceq '/1/0' -and $inner[0].attachment.forward_entry -ceq '2.1' -and
        $manifest.missing_attachments[0].nested_path -ceq '/1/2') '转发条目路径、顺序或引用丢失'
    $items = @($manifest.messages[0].media[0],$manifest.messages[1].media[0],$outer[0].attachment,$inner[0].attachment,$inner[1].attachment)
    $expected = @('word','first','first','second','picture')
    for ($i=0; $i -lt $items.Count; $i++) {
        $item = $items[$i]
        $original = Join-Path $fixture $expected[$i]
        $copy = Join-Path $saved.output $item.path
        Assert ($md.Contains("]($($item.path))") -and $item.path -match '^附件/[0-9]+\.(docx|pdf|png)$') '原件相对链接无法打开'
        Assert ([Linq.Enumerable]::SequenceEqual([IO.File]::ReadAllBytes($original),[IO.File]::ReadAllBytes($copy)) -and
            (Get-FileHash -LiteralPath $original).Hash -eq $item.sha256 -and $item.size_bytes -eq (Get-Item -LiteralPath $original).Length) '原件字节、尺寸或摘要错误'
    }
    Assert ($manifest.files.Count -eq 4 -and ($items.path | Sort-Object -Unique).Count -eq 5 -and
        (Get-ChildItem -LiteralPath (Join-Path $saved.output '附件') -File).Count -eq 5 -and $md.Contains('原引用') -and
        $md.Contains('已清理.pdf') -and -not $md.Contains($fixture)) '同名覆盖、路径泄漏或未命中条目被静默丢弃'

    $bad = & $entry @baseArgs -Since $since.AddSeconds(1103) -Before $since.AddSeconds(1112) -OutputName 'unproven' | ConvertFrom-Json
    $badJson = Get-Content -LiteralPath (Join-Path $bad.output 'messages.json') -Raw | ConvertFrom-Json
    Assert ($bad.messages -eq 9 -and $bad.files -eq 0 -and $bad.images -eq 0 -and $bad.missing_attachments -eq 9 -and
        -not (Test-Path -LiteralPath (Join-Path $bad.output '附件'))) '同名、错关联、伪格式或缩略图被当成原件'
    $reasons = @('摘要','摘要','大小','来源','来源','文件名','格式','缩略图','未找到')
    for ($i=0; $i -lt $reasons.Count; $i++) {
        Assert ($badJson.missing_attachments[$i].unavailable_reason -match $reasons[$i]) "缺失原因无法区分 $i"
    }
    Write-Selection @('db:local-1113','db:local-1114','db:local-1115','db:local-1116','db:local-1117','db:local-1119','db:local-1121','db:local-1122')
    $blocked = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'blocked' | ConvertFrom-Json
    $blockedJson = Get-Content -LiteralPath (Join-Path $blocked.output 'messages.json') -Raw | ConvertFrom-Json
    Assert ($blocked.files -eq 0 -and $blocked.images -eq 0 -and $blocked.missing_attachments -eq 8 -and
        $blockedJson.missing_attachments[0].unavailable_reason -match '链接' -and
        $blockedJson.missing_attachments[7].unavailable_reason -match '摘要') '读取了越界链接、错误月份、跨会话图片、缩略图、冲突元数据或错配原件'

    Write-Selection @('db:local-1123')
    $alias = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'unrelated-alias' | ConvertFrom-Json
    Assert ($alias.files -eq 0 -and $alias.missing_attachments -eq 1) '无关别名被当成微信编号副本'
    $imageMd5 = (Get-FileHash -LiteralPath (Join-Path $fixture 'picture') -Algorithm MD5).Hash.ToLowerInvariant()
    $chatHash = [Convert]::ToHexString([Security.Cryptography.MD5]::HashData($utf8.GetBytes('fixture-chat'))).ToLowerInvariant()
    $imgFolder = Join-Path $fixture "fixture-account_a123/msg/attach/$chatHash/2026-12/Img"
    Copy-Item -LiteralPath (Join-Path $fixture 'picture') -Destination (Join-Path $imgFolder "$imageMd5.dat")
    $retry = & $entry @baseArgs -Since $since.AddSeconds(1118) -Before $since.AddSeconds(1120) -OutputName 'retried' | ConvertFrom-Json
    $retryJson = Get-Content -LiteralPath (Join-Path $retry.output 'messages.json') -Raw | ConvertFrom-Json
    Assert ($retry.files -eq 1 -and $retry.images -eq 1 -and $retry.messages -eq 2 -and $retry.incomplete_entries -eq 0 -and
        $retryJson.messages[0].media[0].path.EndsWith('.doc') -and
        (Get-FileHash -LiteralPath (Join-Path $retry.output $retryJson.messages[0].media[0].path)).Hash -ceq (Get-FileHash -LiteralPath (Join-Path $fixture 'rtf')).Hash -and
        (Get-FileHash -LiteralPath (Join-Path $retry.output $retryJson.messages[1].forwarded.records[0].attachment.path)).Hash -ceq (Get-FileHash -LiteralPath (Join-Path $fixture 'picture')).Hash) '范围端点、早期 Word 格式或本地补齐后的图片字节错误'

    Write-Servers @('8130','8132')
    $ac = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'a-c' | ConvertFrom-Json
    $a = Get-Content -LiteralPath (Join-Path $ac.output 'messages.json') -Raw | ConvertFrom-Json
    Write-Servers @('8131','8133')
    $bd = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'b-d' | ConvertFrom-Json
    $b = Get-Content -LiteralPath (Join-Path $bd.output 'messages.json') -Raw | ConvertFrom-Json
    Assert (($a.messages.id -join ',') -ceq 'db:local-1130,db:local-1132' -and
        ($b.messages.id -join ',') -ceq 'db:local-1131,db:local-1133' -and
        $a.messages[0].text -ceq $b.messages[0].text -and $ac.files -eq 1 -and $bd.files -eq 1 -and
        $a.files[0].sha256 -ceq $b.files[0].sha256) '同文等量改选后沿用了上一次消息，或转发丢失了原文件'
    Write-Servers @('8134')
    $both = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'nested-same' | ConvertFrom-Json
    $bundle = Get-Content -LiteralPath (Join-Path $both.output 'messages.json') -Raw | ConvertFrom-Json
    $rows = $bundle.messages[0].forwarded.records
    $children = $rows[1].forwarded.records
    $readable = Get-Content -LiteralPath (Join-Path $both.output '对话.md') -Raw
    Assert ($both.incomplete_entries -eq 0 -and $rows[0].text -ceq $children[0].text -and
        $rows[0].nested_path -ceq '/0' -and $rows[1].nested_path -ceq '/1' -and
        $children[0].nested_path -ceq '/1/0' -and $children[0].forward_entry -ceq '2.1' -and
        [long]$rows[0].source_time_seconds * 1000 -eq $b.messages[0].timestamp_ms -and
        [long]$children[0].source_time_seconds * 1000 -eq $a.messages[0].timestamp_ms -and
        $children[1].nested_path -ceq '/1/1' -and $children[1].attachment.nested_path -ceq '/1/1' -and
        $bundle.files[0].sha256 -ceq $a.files[0].sha256 -and $readable.Contains('2.1. ') -and
        $readable.Contains('2.2. ')) '同文嵌套条目、原时间或附件清单与对话中的编号不对应'
    Write-Servers @('8135')
    $partial = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'partial-card' | ConvertFrom-Json
    $partialMd = Get-Content -LiteralPath (Join-Path $partial.output '对话.md') -Raw
    Assert ($partial.incomplete_entries -eq 1 -and $partialMd.Contains('声明 3 条，实际解析 2 条') -and
        $partialMd.Contains('2.2. ') -and $partial.files -eq 1) '内层缺失未明示或已取得的记录丢失'

    $range = @{ Since=$since.AddSeconds(1140); Before=$since.AddSeconds(1152) }
    $catalog = & $entry @baseArgs @range -PreviewOnly | ConvertFrom-Json
    $details = @(& $entry @baseArgs @range -RecordsOnly)
    Assert ($catalog.count -eq 12 -and $catalog.messages[0].kind -eq 'audio' -and $catalog.messages[1].kind -eq 'video' -and
        $catalog.messages[9].unavailable_reason -match '缺少明细' -and $catalog.messages[3].unavailable_reason -match '原件' -and
        $catalog.messages[9].summary -ceq '仅有外层摘要' -and $details[2].forwarded.records[0].forwarded.records[2].url -ceq 'https://example.invalid/in' -and
        -not $details[2].forwarded.records[0].forwarded.records[0].attachment.path) '预览或只读模式改变了范围、链接或附件行为'
    $mixed = & $entry @baseArgs @range -OutputName 'mixed' | ConvertFrom-Json
    $mixedRaw = Get-Content -LiteralPath (Join-Path $mixed.output 'messages.json') -Raw
    $mix = $mixedRaw | ConvertFrom-Json
    $md = Get-Content -LiteralPath (Join-Path $mixed.output '对话.md') -Raw
    Assert ($mixed.messages -eq 12 -and $mixed.images -eq 2 -and $mixed.files -eq 3 -and $mixed.missing_attachments -eq 2 -and
        $mixed.incomplete_entries -eq 9 -and $mix.incomplete_entries -eq 9) "音视频或质量统计不符 $($mixed | ConvertTo-Json -Compress)"
    Assert (($mix.attachments.kind -join ',') -ceq 'audio,video,video,audio,image,image,image' -and
        ($mix.attachments.quality -join ',') -ceq 'original,missing,original,unverified,thumbnail,unverified,missing' -and
        $mix.attachments[5].readable_is_derivative -and $mix.missing_attachments[0].unavailable_reason -match '下载' -and
        $mix.missing_attachments[1].message_id -ceq 'db:local-1145') '副本、缩略图、派生图或缺失被误报为原件'
    Assert ($mix.messages[2].forwarded.records[0].forwarded.records[0].attachment.forward_entry -eq '1.1' -and
        $mix.attachments[2].nested_path -ceq '/0/0' -and $mix.attachments[3].nested_path -ceq '/0/1' -and
        $mix.cards[2].nested_path -eq '/0/2' -and $mix.cards[3].kind -eq 'music' -and
        $mix.messages[8].kind -eq 'revoked' -and $mix.messages[9].forwarded.unavailable_reason -match '明细' -and
        $mix.messages[10].forwarded.records[0].forwarded.unavailable_reason -match 'XML' -and
        $mix.messages[10].forwarded.records[1].forwarded.title -ceq '内标题') '内层卡片、音视频、撤回或损坏的 XML 路径不符'
    foreach ($fragment in @('### 图片','### 音频','### 视频','### 转发记录与卡片','缩略图，非原件','派生图，非原件','归档副本','内页',
          '内层音乐','合成曲','副标题','某人撤回了一条消息','仅有外层摘要','已损坏的子卡摘要','条目摘要','内部简介','所引文字','另一段描述')) {
        Assert ($md.Contains($fragment)) "阅读内容遗漏 $fragment"
    }
    Assert (($md+$mixedRaw) -notmatch 'SECRET|opaque|cdnvideourl|aeskey') '把媒体定位、密钥或撤回前内容写入资料包'
    # Verify the rendered destinations. The Markdown source alone does not
    # establish that the links survive parsing and still point to these bytes.
    $html = (ConvertFrom-Markdown -InputObject $md).Html
    $targets = @([regex]::Matches($html, 'href="([^"]+)"') | ForEach-Object {
        [Uri]::UnescapeDataString([Net.WebUtility]::HtmlDecode($_.Groups[1].Value))
    })
    Assert ($mix.cards.Count -eq 10 -and $targets -ccontains 'https://example.invalid/a(b)?q=1&b=2' -and
        $targets -ccontains 'https://example.invalid/music' -and $targets -ccontains 'https://example.invalid/in' -and
        $targets -ccontains 'https://example.invalid/tune') '卡片索引或网页链接有误'
    foreach ($card in $mix.cards) {
        Assert ($targets -ccontains "#$($card.anchor)" -and $html.Contains('id="'+$card.anchor+'"')) '卡片索引无法回到原文'
    }
    $expectedMedia = @('sound.wav','movie.avi','sound.wav','picture','picture')
    $savedMedia = @($mix.attachments | Where-Object path)
    for ($i=0; $i -lt $savedMedia.Count; $i++) {
        $asset = $savedMedia[$i]
        $real = Join-Path $mixed.output $asset.path
        Assert ($asset.path -cmatch '^附件/[0-9]+\.(wav|avi|png)$' -and $targets -ccontains $asset.path -and
            (Get-FileHash -LiteralPath $real).Hash -eq $asset.sha256 -and $asset.size_bytes -eq (Get-Item -LiteralPath $real).Length -and
            (Get-FileHash -LiteralPath (Join-Path $fixture $expectedMedia[$i])).Hash -eq $asset.sha256) "音视频或图片原件关联错误 $i"
    }
    $unsafe = & $entry @baseArgs -Since $since.AddSeconds(1152) -Before $since.AddSeconds(1160) -OutputName 'unsafe' | ConvertFrom-Json
    $unsafeMd = Get-Content -LiteralPath (Join-Path $unsafe.output '对话.md') -Raw
    $unsafeJson = Get-Content -LiteralPath (Join-Path $unsafe.output 'messages.json') -Raw
    $unsafeHtml = (ConvertFrom-Markdown -InputObject $unsafeMd).Html
    Assert ($unsafe.missing_attachments -eq 5 -and -not (Test-Path -LiteralPath (Join-Path $unsafe.output '附件')) -and
        $unsafeHtml -notmatch 'href="(?!#card-\d+")|<img ' -and ($unsafeJson+$unsafeMd) -notmatch 'SECRET|javascript:' -and
        $unsafeMd -match '没有可安全打开' -and $unsafeMd -match '深度边界摘要' -and $unsafeMd -match '层级超出' -and
        $unsafeMd -match '文件名含路径' -and $unsafeMd -match '格式不符') '危险路径、链接、伪格式或层级边界处理有误'

    $more = & $entry @baseArgs -Since $since.AddSeconds(1160) -Before $since.AddSeconds(1166) -OutputName 'local-av' | ConvertFrom-Json
    $moreMd = Get-Content -LiteralPath (Join-Path $more.output '对话.md') -Raw
    $moreJson = Get-Content -LiteralPath (Join-Path $more.output 'messages.json') -Raw | ConvertFrom-Json
    $media = $moreJson.attachments
    Assert ($more.files -eq 2 -and $media[0].source -ceq 'local' -and $media[1].source -ceq 'local' -and
        (Get-FileHash -LiteralPath (Join-Path $more.output $media[0].path)).Hash -eq (Get-FileHash -LiteralPath (Join-Path $fixture 'movie.avi')).Hash -and
        (Get-FileHash -LiteralPath (Join-Path $more.output $media[1].path)).Hash -eq (Get-FileHash -LiteralPath (Join-Path $fixture 'sound.wav')).Hash -and
        -not $media[2].path -and $media[2].unavailable_reason -match '来源') '本地音视频未按来源和字节匹配'
    Assert ($media[3].quality -ceq 'thumbnail' -and $media[3].nested_path -ceq '/0' -and $media[3].path -match '\.png$' -and
        -not $media[4].path -and $media[4].nested_path -ceq '/1' -and $media[5].quality -ceq 'unverified' -and $media[5].path -match '\.bin$' -and
        $moreMd.Contains('没有单独字段的图片说明') -and $moreMd.Contains('格式未识别')) '缩略图串错条目、截断图片冒充原图或遗漏图片说明'

    Assert (-not $media[6].path -and $media[6].unavailable_reason -match '仅有关联图片') '把封面图当成了所需的普通文件'
    Write-Selection @('db:local-1166')
    Expect-Rejection { & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'bad-hash' } '摘要不一致'
    Assert (-not (Test-Path -LiteralPath (Join-Path $fixture 'exports/bad-hash')) -and
        @(Get-ChildItem -LiteralPath (Join-Path $fixture 'exports') -Directory -Filter '.export-*').Count -eq 0) '归档摘要错误却发布了不可核对的资料包'

    Assert ([WechatExport.LocalFiles]::LocalRootFlags(0x431,0x9000701Au,0xb)) '未识别已同步的本机云文件根目录'
    foreach ($tag in @(0xa0000003u,0xa000000cu,0x80000021u)) {
        Assert (-not [WechatExport.LocalFiles]::LocalRootFlags(0x431,$tag,0xb)) '错误放行了联接、链接或未知重解析点'
    }
    foreach ($state in @(0,1,0x13,0x23,0xffffffffu)) {
        Assert (-not [WechatExport.LocalFiles]::LocalRootFlags(0x431,0x9000701Au,$state)) '放行了未完整材料或非根目录'
    }
    foreach ($attrs in @(0x1431,0x40431,0x400431)) {
        Assert (-not [WechatExport.LocalFiles]::LocalRootFlags($attrs,0x9000701Au,0xb)) '放行了需要联网取回的材料'
    }
    # Even a matching file must not be read through a directory junction.
    $redirect = Join-Path $fixture 'fixture-account_a123/msg/file/2027-01'
    $sourceDir = Join-Path $fixture 'fixture-account_a123/msg/file'
    Assert ([IO.Path]::GetDirectoryName($redirect).Equals($sourceDir,[StringComparison]::OrdinalIgnoreCase)) '合成联接位置越界'
    $junction = New-Item -ItemType Junction -Path $redirect -Target $month
    try {
        Write-Selection @('db:local-1120')
        $joined = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'junction' | ConvertFrom-Json
        $joinedJson = Get-Content -LiteralPath (Join-Path $joined.output 'messages.json') -Raw | ConvertFrom-Json
        Assert ($joined.files -eq 0 -and $joinedJson.messages[0].unavailable_reason -match '联接') '越过目录联接读取了文件'
    } finally {
        if ($junction.LinkType -eq 'Junction' -and $junction.FullName -ceq $redirect) { Remove-Item -LiteralPath $redirect -Force }
    }
    function Set-FixtureSourceAccount([string]$AccountId) {
        & python -B -c @'
import sqlite3,sys
db=sqlite3.connect(sys.argv[1])
db.execute("UPDATE state SET value=json_set(value,'$.expected_account_id',?) WHERE key='source_config'",(sys.argv[2],))
db.commit()
db.close()
'@ (Join-Path $fixture 'wechat.sqlite3') $AccountId
        Assert ($LASTEXITCODE -eq 0) '测试来源账号切换失败'
    }
    Write-Selection @('db:local-1180','db:local-1181','db:local-1182','db:local-1183')
    $badLinks = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'other-links' | ConvertFrom-Json
    Assert ($badLinks.messages -eq 4 -and $badLinks.files -eq 0 -and $badLinks.missing_attachments -eq 4) '错误接受其他会话、错误路径或文件名的聊天记录硬链接'
    Set-FixtureSourceAccount 'other-account'
    Write-Selection @('db:local-1100')
    $wrongAccount = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'wrong-account' | ConvertFrom-Json
    Assert ($wrongAccount.messages -eq 1 -and $wrongAccount.files -eq 0 -and $wrongAccount.missing_attachments -eq 1 -and
        -not (Test-Path -LiteralPath (Join-Path $wrongAccount.output '附件'))) '当前来源已切换账号，仍然读取了原件'
    Set-FixtureSourceAccount $baseArgs.Account
    # A range-only load has an authenticated alias and exact JSON digest, but
    # no full records table entry. A conflict must never reopen this fallback.
    function Set-RangeFixture([string]$Case) {
        & python -B -c @'
import sqlite3,sys,pathlib,hashlib
root=pathlib.Path(sys.argv[1])
db=sqlite3.connect(root/'wechat.sqlite3')
index=sqlite3.connect(root/'source-cache/source-index.sqlite')
mid='db:local-1100'
msg=db.execute("SELECT json FROM messages WHERE account=? AND conversation=? AND id=?",('fixture-account','fixture-chat',mid)).fetchone()[0]
index.execute("CREATE TABLE IF NOT EXISTS range_proofs(talker TEXT NOT NULL,mid TEXT NOT NULL,alias TEXT NOT NULL,ts INTEGER NOT NULL,digest TEXT NOT NULL,PRIMARY KEY(talker,mid))")
index.execute("DELETE FROM records WHERE mid=?",(mid,))
index.execute("DELETE FROM range_proofs WHERE mid=?",(mid,))
index.execute("UPDATE aliases SET mid=? WHERE alias=?",('other-id' if sys.argv[2]=='alias' else mid,mid))
digest=hashlib.sha256(msg.encode()).hexdigest()
index.execute("INSERT INTO range_proofs VALUES(?,?,?,?,?)",('other-talk' if sys.argv[2]=='chat' else 'fixture-chat',mid,mid,1,'0'*64 if sys.argv[2]=='digest' else digest))
if sys.argv[2]=='ordinary':
    index.execute("INSERT INTO records(talker,mid,alias,current_server,json) VALUES(?,?,?,?,?)",('fixture-chat',mid,mid,'8100',msg.replace('docx','pdf')))
index.commit()
index.close()
db.close()
'@ $fixture $Case
        Assert ($LASTEXITCODE -eq 0) '无法准备按时段载入的来源校验'
    }
    Write-Selection @('db:local-1100')
    foreach ($case in 'digest','alias','chat','ordinary','correct') {
        Set-RangeFixture $case
        $rangeResult = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName "proof-$case" | ConvertFrom-Json
        if ($case -eq 'correct') {
            Assert ($rangeResult.files -eq 1 -and $rangeResult.missing_attachments -eq 0) '按时段载入的可证原件未能导出'
            $rp=Get-Content -LiteralPath (Join-Path $rangeResult.output 'messages.json') -Raw|ConvertFrom-Json -Depth 64
            Assert ((Get-FileHash -LiteralPath (Join-Path $rangeResult.output $rp.attachments[0].path)).Hash -ceq
                    (Get-FileHash -LiteralPath (Join-Path $fixture 'word')).Hash) '时段原件与本地文件不同'
        } else {
            Assert ($rangeResult.files -eq 0 -and $rangeResult.missing_attachments -eq 1) "时段来源 $case 冲突仍读取了附件"
        }
    }
    Write-Servers @('-37')
    & python -B -c "import sqlite3,sys;d=sqlite3.connect(sys.argv[1]);d.execute('UPDATE binding SET id=123');d.commit();d.close()" (Join-Path $fixture 'source-cache/source-index.sqlite')
    Assert ($LASTEXITCODE -eq 0) '无法设置失效来源'
    Expect-Rejection { & $entry @baseArgs -MessageIdsFile $selectionFile -RecordsOnly } '来源目录不一致'
    Write-Selection @('db:local-1100')
    $unbound = & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'unbound' | ConvertFrom-Json
    Assert ($unbound.messages -eq 1 -and $unbound.files -eq 0 -and $unbound.missing_attachments -eq 1) '来源失效时读出了原件或误删归档消息'
    Write-Selection @('db:m1006')
    $byArchive = (& $entry @baseArgs -MessageIdsFile $selectionFile -PreviewOnly) | ConvertFrom-Json
    Assert ($byArchive.count -eq 1 -and $byArchive.messages[0].id -eq 'db:m1006') '原归档 ID 路径错误依赖来源索引'

    # Escaped XML, null padding, nested records and unsafe DTD remain production parser behavior.
    foreach ($node in $ast.EndBlock.Statements) {
        if ($node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -in @('Read-RecordXml','Get-XmlValue','Read-Quote','Read-Forward','Read-MessageBody')) {
            . ([scriptblock]::Create($node.Extent.Text))
        }
    }
    $sample = '<msg><appmsg><type>19</type><recorditem>&lt;recordinfo&gt;&lt;datalist&gt;&lt;dataitem datatype="1"&gt;&lt;datadesc&gt;escaped body&lt;/datadesc&gt;&lt;/dataitem&gt;&lt;/datalist&gt;&lt;/recordinfo&gt;</recorditem></appmsg></msg>'
    Assert ((Read-MessageBody @{kind='other';text=$sample.PadRight($sample.Length+2,[char]0)}).forwarded.records[0].text -eq 'escaped body') '转义 XML 或尾部填充回归'
    Expect-Rejection { Read-RecordXml '<!DOCTYPE x [<!ENTITY e SYSTEM "file:///not-authorized">]><x>&e;</x>' } 'DTD'
    # Exercise the full entry's cleanup while a real handle still blocks the
    # manifest. It must not overwrite the publication failure with a raw error.
    Write-Selection @('db:m0000')
    $pending = @{ stream=$null }
    try {
        Expect-Rejection {
            & $entry @baseArgs -MessageIdsFile $selectionFile -OutputName 'never-published' -Verbose 4>&1 | ForEach-Object {
                if ($_ -is [Management.Automation.VerboseRecord] -and $_.Message -ceq '导出清单已写入，正在发布目录。') {
                    $stages = @(Get-ChildItem -LiteralPath (Join-Path $fixture 'exports') -Directory -Filter '.export-*')
                    Assert ($stages.Count -eq 1) '合成导出目录不唯一'
                    $pending.stream = [IO.File]::Open((Join-Path $stages[0].FullName 'messages.json'),'Open','Read','Read')
                }
            }
        } 'E_EXPORT_BUSY'
        Assert ($pending.stream.CanRead -and -not [IO.Path]::Exists((Join-Path $fixture 'exports/never-published'))) '持续占用仍对外发布'
    } finally {
        if ($pending.stream) { $pending.stream.Dispose() }
    }
    'Export chat: offline CLI range, exact selections, nested summaries, quotes, media bytes, quality, rendered links and rejection checks passed'
} finally {
    if (Test-Path -LiteralPath $fixture) {
        $resolved = (Resolve-Path -LiteralPath $fixture).ProviderPath
        $allowed = [IO.Path]::GetFullPath((Join-Path $project '.tmp')) + [IO.Path]::DirectorySeparatorChar
        if (-not $resolved.StartsWith($allowed,[StringComparison]::OrdinalIgnoreCase)) { throw '合成归档清理路径越界' }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
