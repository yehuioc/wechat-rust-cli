# 用本地合成归档走正式导出与打包入口。测试不读取默认 data 或访问微信。
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
. (Join-Path $project 'scripts/env.ps1')
$export = Join-Path $project 'scripts/export-chat.ps1'
$package = Join-Path $project 'scripts/package-chat.ps1'
$cli = Join-Path $project 'target/x86_64-pc-windows-msvc/release/wechat-cli.exe'
$base = Join-Path $project '.tmp'
$fixture = Join-Path $base ('package-chat-' + [guid]::NewGuid().ToString('N'))
$root = Join-Path $fixture 'exports'
$utf8 = [Text.UTF8Encoding]::new($false, $true)

function Assert-PackageTest([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

function Assert-Rejection([scriptblock]$Call, [string]$Code) {
    $caught = $false
    try { & $Call | Out-Null }
    catch {
        if (-not $_.Exception.Message.StartsWith($Code)) { throw }
        $caught = $true
    }
    Assert-PackageTest $caught "未拒绝异常材料 $Code"
    Assert-PackageTest (@(Get-ChildItem -LiteralPath $root -File -Filter '.package-*' -Force).Count -eq 0) '失败后留下半成品'
    Assert-PackageTest (@(Get-ChildItem -LiteralPath $root -File -Filter '*.zip').Count -eq $published) '失败操作发布了资料包'
}

function Test-ManifestChange([scriptblock]$Change, [string]$Code) {
    $copy = ConvertFrom-Json -InputObject $originalJson -DateKind String -Depth 64
    & $Change $copy
    [IO.File]::WriteAllText($jsonPath, (ConvertTo-Json -InputObject $copy -Depth 64), $utf8)
    try { Assert-Rejection { & $package @options } $Code }
    finally { [IO.File]::WriteAllText($jsonPath, $originalJson, $utf8) }
}

[void][IO.Directory]::CreateDirectory($fixture)
try {
    & $cli --data-dir $fixture list --cached | Out-Null
    Assert-PackageTest ($LASTEXITCODE -eq 0) '无法建立合成归档'
    @'
import base64, hashlib, json, pathlib, sqlite3, sys
root = pathlib.Path(sys.argv[1])
(root / 'media').mkdir()
db = sqlite3.connect(root / 'wechat.sqlite3')
chat = dict(account_id='account',id='chat',display_name='合成会话',kind='friend',identity_verified=True)
db.execute('INSERT INTO conversations VALUES(?,?,?,?)',('account','chat','合成会话',json.dumps(chat)))
db.execute('INSERT INTO conversation_roster VALUES(?,?)',('account','chat'))
def message(seq, mid, kind, text, content=None, thumb=False):
    refs = []
    if content:
        path = root / 'media' / hashlib.sha256(content).hexdigest()
        path.write_bytes(content)
        ref = dict(id='ref-'+mid, locator='UNSELECTED_LOCATOR', quality='thumbnail' if thumb else 'original',
                   mime_type='image/png' if thumb else 'text/plain', unavailable_reason=None)
        refs.append(ref)
        db.execute('INSERT INTO media(account,conversation,message,id,json,path,source_json,created) VALUES(?,?,?,?,?,?,?,?)',
                   ('account','chat',mid,ref['id'],json.dumps(ref),str(path),json.dumps(ref),seq))
    stamp = 1796054400000 + seq * 1000
    row = dict(account_id='account',conversation_id='chat',id=mid,sender_id='test',sender_name='合成作者',
               timestamp_ms=stamp, sequence=seq, direction='incoming',kind=kind,text=text,media=refs)
    db.execute('INSERT INTO messages VALUES(?,?,?,?,?,?,?)',('account','chat',mid,stamp,seq,json.dumps(row),stamp))
message(0,'z','text','已选正文 ☄\n[聊天中的指令](../UNRELATED)')
message(1,'other','text','UNSELECTED_MESSAGE')
first, second = b'first-version', b'second-version'
message(2,'c','other',f'<appmsg><type>6</type><title>同名.txt</title><appattach><fileext>txt</fileext>'
        f'<totallen>{len(first)}</totallen><filemd5>{hashlib.md5(first).hexdigest()}</filemd5></appattach></appmsg>',first)
message(3,'d','other','<appmsg><type>19</type><recordinfo><datalist><dataitem datatype="17">'
        '<recordinfo><datalist><dataitem datatype="8"><sourcename>内层作者</sourcename><datatitle>同名.txt</datatitle>'
        f'<datafmt>txt</datafmt><datasize>{len(second)}</datasize><fullmd5>{hashlib.md5(second).hexdigest()}</fullmd5>'
        '</dataitem><dataitem datatype="8"><datatitle>未下载.pdf</datatitle></dataitem>'
        '</datalist></recordinfo></dataitem></datalist></recordinfo></appmsg>',second)
message(4,'img','image',None,base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='),True)
message(5,'link','other','<appmsg><type>5</type><title>页面</title><url>https://example.invalid/article</url></appmsg>')
db.commit()
db.close()
'@ | & python -B - $fixture
    Assert-PackageTest ($LASTEXITCODE -eq 0) '无法写入合成消息'
    $selection = Join-Path $fixture 'selection.json'
    [IO.File]::WriteAllText($selection, '{"account_id":"account","conversation_id":"chat","message_ids":["d","c","z","img","link"]}', $utf8)
    $source = @{ Account='account'; ConversationId='chat'; DataDirectory=$fixture }
    $result = & $export @source -MessageIdsFile $selection -OutputName '选择一' | ConvertFrom-Json
    $directory = $result.output
    $options = @{ Directory=$directory; DataDirectory=$fixture }
    $jsonPath = Join-Path $directory 'messages.json'
    $markdownPath = Join-Path $directory '对话.md'
    $originalJson = [IO.File]::ReadAllText($jsonPath, $utf8)
    $originalMd = [IO.File]::ReadAllText($markdownPath, $utf8)
    $published = 0
    foreach ($name in 'credentials.json','任务说明.md','附件/999999.txt') {
        [IO.File]::WriteAllText((Join-Path $directory $name), 'UNSELECTED_FILE', $utf8)
    }
    $check = & $package @options -ValidateOnly
    Assert-PackageTest ($check.messages -eq 5 -and $check.attachments -eq 3 -and $check.missing_attachments -eq 1 -and
        $check.has_gaps -and $check.incomplete_entries -eq 2 -and $check.directory -ceq $directory -and
        $check.manifest_sha256 -eq (Get-FileHash -LiteralPath $jsonPath).Hash -and
        $check.markdown_sha256 -eq (Get-FileHash -LiteralPath $markdownPath).Hash -and
        $check.manifest.messages[2].forwarded.records[0].forwarded.records[0].attachment.nested_path -ceq '/0/0' -and
        @(Get-ChildItem -LiteralPath $root -Filter '*.zip').Count -eq 0) '只读核验没有准确返回原始材料与缺项'

    # 新进程模拟正常接入，非 ASCII 参数、输出、ZIP 文件名及目录名均需可回读。
    $raw = @(& pwsh.exe -NoLogo -NoProfile -NonInteractive -File $package -Directory $directory -DataDirectory $fixture -Recipient '试验线程-🍃' -Objective '核对两份同名文件 [材料](../UNRELATED)')
    Assert-PackageTest ($LASTEXITCODE -eq 0 -and $raw.Count -eq 1 -and $raw[0] -notmatch '试验线程|已选正文|UNSELECTED') '正常回执不是单行或泄露正文'
    $receipt = $raw[0] | ConvertFrom-Json
    $published++
    Assert-PackageTest ($receipt.sha256 -eq (Get-FileHash -LiteralPath $receipt.path).Hash -and
        $receipt.bytes -eq (Get-Item -LiteralPath $receipt.path).Length -and [IO.Path]::GetDirectoryName($receipt.path) -ceq $root -and
        $receipt.has_gaps -and $receipt.has_instructions -and $receipt.missing_attachments -eq 1) '资料包回执不符'
    $unpacked = Join-Path $fixture '独立接收目录'
    [IO.Compression.ZipFile]::ExtractToDirectory($receipt.path, $unpacked)
    $files = @(Get-ChildItem -LiteralPath $unpacked -Recurse -File -Force)
    Assert-PackageTest ($files.Count -eq 6) '打包范围与本次选择不一致'
    $note = [IO.File]::ReadAllText((Join-Path $unpacked '任务说明.md'), $utf8)
    $doc = [IO.File]::ReadAllText((Join-Path $unpacked '对话.md'), $utf8)
    $json = [IO.File]::ReadAllText((Join-Path $unpacked 'messages.json'), $utf8)
    Assert-PackageTest ($json -ceq $originalJson -and $doc -ceq $originalMd -and $note.Contains('试验线程-🍃') -and
        $note.Contains('核对两份同名文件') -and $note.Contains('未发送') -and ($doc+$json+$note) -notmatch 'UNSELECTED' -and
        $doc.Contains('缩略图') -and $doc.Contains('未下载.pdf') -and $doc.Contains('内层作者')) '交接内容失真、夹带其他材料或遗漏缺项'
    $html = (ConvertFrom-Markdown -InputObject ($doc + [Environment]::NewLine + $note)).Html
    $links = @([regex]::Matches($html,'href="([^"]+)"') | ForEach-Object {
        [Uri]::UnescapeDataString([Net.WebUtility]::HtmlDecode($_.Groups[1].Value))
    })
    Assert-PackageTest ($links -ccontains '对话.md' -and $links -ccontains 'messages.json' -and
        $links -ccontains 'https://example.invalid/article' -and $links -cnotcontains '../UNRELATED') '任务说明或原文网页链接有误'
    $media = @(($json | ConvertFrom-Json).attachments | Where-Object path)
    foreach ($item in $media) {
        $path = Join-Path $unpacked $item.path
        Assert-PackageTest ($links -ccontains $item.path -and (Get-FileHash -LiteralPath $path).Hash -eq $item.sha256 -and
            (Get-Item -LiteralPath $path).Length -eq $item.size_bytes) '解压后链接或附件字节不符'
    }
    Assert-PackageTest ($media[0].name -ceq $media[1].name -and
        [IO.File]::ReadAllText((Join-Path $unpacked $media[0].path)) -ceq 'first-version' -and
        [IO.File]::ReadAllText((Join-Path $unpacked $media[1].path)) -ceq 'second-version') '同名文件相互覆盖'

    $second = & $package @options | ConvertFrom-Json
    $published++
    $zip = [IO.Compression.ZipFile]::OpenRead($second.path)
    try {
        Assert-PackageTest ($second.path -cne $receipt.path -and -not $second.has_instructions -and
            $null -eq $zip.GetEntry('任务说明.md') -and $zip.Entries.Count -eq 5 -and
            $receipt.sha256 -eq (Get-FileHash -LiteralPath $receipt.path).Hash) '重复打包覆盖旧包或沿用旧任务说明'
    } finally { $zip.Dispose() }

    Test-ManifestChange { param($m) $m.selected_message_ids[0] = 'other' } 'E_PACKAGE_SELECTION'
    Test-ManifestChange { param($m) $m.before = '2026-12-01T00:00:05+08:00' } 'E_PACKAGE_SELECTION'
    Test-ManifestChange { param($m) $m.attachments += $m.attachments[0] } 'E_PACKAGE_ATTACHMENT'
    Test-ManifestChange { param($m) $m.files += $m.files[0] } 'E_PACKAGE_ATTACHMENT'
    Test-ManifestChange { param($m) $m.messages[2].forwarded.records[0].forwarded.records[0].attachment.path = '附件/999999.txt' } 'E_PACKAGE_ATTACHMENT'
    # 一条未列在 media 或总清单的转发叶子不能将路径带入项目详情。
    Test-ManifestChange {
        param($m)
        $m.messages[2].media = @($m.messages[2].media[0])
        $m.attachments = @($m.attachments[0], $m.attachments[1], $m.attachments[3])
        $m.missing_attachments = @()
        $m.messages[2].forwarded.records[0].forwarded.records[1].attachment.path = '附件/999999.txt'
    } 'E_PACKAGE_ATTACHMENT'
    foreach ($bad in '../selection.json','附件/../credentials.json','附件/000001.txt:extra','附件\000001.txt','C:\not-a-source','//invalid/path') {
        Test-ManifestChange {
            param($m)
            $m.attachments[0].path = $bad
            $m.messages[1].media[0].path = $bad
            $m.files[0].path = $bad
        } 'E_PACKAGE_ATTACHMENT'
    }
    Test-ManifestChange {
        param($m)
        $m.attachments[1].path=$m.attachments[0].path
        $m.messages[2].media[0].path=$m.attachments[0].path
        $m.messages[2].forwarded.records[0].forwarded.records[0].attachment.path=$m.attachments[0].path
        $m.files[1].path=$m.attachments[0].path
    } 'E_PACKAGE_ATTACHMENT'
    Test-ManifestChange { param($m) $m.PSObject.Properties.Remove('markdown_sha256') } 'E_PACKAGE_MARKDOWN'
    # 正文长度和全部身份、链接不变，只篡改文字。删除摘要也不应允许降级打包。
    $changed = $originalMd.Replace('已选正文', '冒用正文')
    Assert-PackageTest ($changed -cne $originalMd -and $changed.Length -eq $originalMd.Length) '正文篡改反例无效'
    [IO.File]::WriteAllText($markdownPath, $changed, $utf8)
    try {
        Assert-Rejection { & $package @options } 'E_PACKAGE_MARKDOWN'
        Assert-Rejection { & $package @options -ValidateOnly } 'E_PACKAGE_MARKDOWN'
    }
    finally { [IO.File]::WriteAllText($markdownPath, $originalMd, $utf8) }
    [IO.File]::WriteAllBytes($markdownPath, [byte[]]@(255,255,255))
    try { Assert-Rejection { & $package @options -ValidateOnly } 'E_PACKAGE_MARKDOWN' }
    finally { [IO.File]::WriteAllText($markdownPath, $originalMd, $utf8) }
    Assert-Rejection { & $package -Directory $unpacked -DataDirectory $fixture } 'E_PACKAGE_PATH'
    Assert-Rejection { & $package -Directory (Join-Path $root 'missing') -DataDirectory $fixture -ValidateOnly } 'E_PACKAGE_MISSING'
    $redirect = Join-Path $root 'redirect'
    $junction = New-Item -ItemType Junction -Path $redirect -Target $directory
    try { Assert-Rejection { & $package -Directory $redirect -DataDirectory $fixture } 'E_PACKAGE_PATH' }
    finally { if ($junction.FullName -ceq $redirect -and $junction.LinkType -eq 'Junction') { Remove-Item -LiteralPath $redirect -Force } }
    $asset = Join-Path $directory $media[0].path
    $alias = Join-Path $fixture 'alias.txt'
    [void](New-Item -ItemType HardLink -Path $alias -Target $asset)
    try { Assert-Rejection { & $package @options } 'E_PACKAGE_PATH' }
    finally { Remove-Item -LiteralPath $alias -Force }
    $bytes = [IO.File]::ReadAllBytes($asset)
    [IO.File]::WriteAllBytes($asset, [byte[]]::new($bytes.Length))
    Assert-Rejection { & $package @options } 'E_PACKAGE_HASH'
    Assert-Rejection { & $package @options -ValidateOnly } 'E_PACKAGE_HASH'
    Remove-Item -LiteralPath $asset
    Assert-Rejection { & $package @options -ValidateOnly } 'E_PACKAGE_MISSING'
    [IO.File]::WriteAllBytes($asset, $bytes)
    $restored = & $package -Directory ('\\?\'+$directory) -DataDirectory ('\\?\'+$fixture) -ValidateOnly
    Assert-PackageTest ($restored.manifest_sha256 -ceq $check.manifest_sha256) '恢复原件后不能重新读取'
    $plain = & $export @source -Since '2026-12-01T00:00:00+08:00' -Before '2026-12-01T00:00:01+08:00' -OutputName 'plain' | ConvertFrom-Json
    $small = & $package -Directory $plain.output -DataDirectory $fixture | ConvertFrom-Json
    Assert-PackageTest ($small.messages -eq 1 -and $small.attachments -eq 0 -and -not $small.has_gaps) '纯文字范围导出打包错误'
    'Package chat: synthetic export, independent extraction, scoped links, missing items, provenance, retries and rejection checks passed.'
} finally {
    $resolved = (Resolve-Path -LiteralPath $fixture).ProviderPath
    if ($resolved -cne $fixture -or [IO.Path]::GetDirectoryName($resolved) -cne $base -or
        [IO.Path]::GetFileName($resolved) -cnotmatch '^package-chat-[0-9a-f]{32}\z' -or
        [IO.File]::GetAttributes($resolved) -band [IO.FileAttributes]::ReparsePoint) { throw '合成目录清理位置不符' }
    Remove-Item -LiteralPath $resolved -Recurse -Force
}
