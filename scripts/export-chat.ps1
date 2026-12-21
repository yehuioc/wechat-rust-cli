[CmdletBinding(DefaultParameterSetName = 'Name')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Name')]
    [string]$Chat,
    [Parameter(Mandatory, ParameterSetName = 'Id')]
    [string]$ConversationId,
    [Parameter(Mandatory, ParameterSetName = 'Id')]
    [Parameter(ParameterSetName = 'Name')]
    [string]$Account,
    [DateTimeOffset]$Since,
    [DateTimeOffset]$Before,
    [ValidatePattern('^(?!(?:con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³])\z)[\p{L}\p{N}_-]{1,80}\z')]
    [string]$OutputName,
    [string]$DataDirectory,
    [switch]$RecordsOnly,
    [switch]$PreviewOnly,
    [string]$MessageIdsFile,
    [Parameter(ParameterSetName = 'Id')]
    [string]$SelectionSnapshotFile,
    [Parameter(ParameterSetName = 'Id')]
    [string]$SnapshotAttachmentsFile
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Get-Item -LiteralPath (Split-Path -Parent $PSScriptRoot)).FullName
$cli = Join-Path $projectRoot 'target\x86_64-pc-windows-msvc\release\wechat-cli.exe'
$archiveRoot = if ($DataDirectory) { (Get-Item -LiteralPath $DataDirectory).FullName } else { Join-Path $projectRoot 'data' }
# Rust canonicalize returns the extended drive form. Compare media and root
# in the same namespace. Do not convert UNC, device or ambiguous verbatim paths.
if ($archiveRoot.StartsWith('\\?\',[StringComparison]::Ordinal)) {
    if ($archiveRoot -notmatch '^\\\\\?\\[a-z]:\\' -or $archiveRoot.Substring(7) -match '[:\x00-\x1f]|[. ](\\|$)') {
        throw '归档目录必须是本机正常的绝对路径'
    }
    $archiveRoot = $archiveRoot.Substring(4)
}
$exportRoot = Join-Path $archiveRoot 'exports'
$mediaRoot = Join-Path $archiveRoot 'media'
$utf8 = [Text.UTF8Encoding]::new($false)
# A GUI-launched pwsh can inherit the Windows ANSI code page. Its JSON pipe must
# preserve Chinese text, emoji and paths exactly as the CLI's UTF-8 stream does.
if ([Console]::IsOutputRedirected) { [Console]::OutputEncoding = $utf8 }

function Read-Archive([string[]]$CliArgs, [byte[]]$SelectionBytes) {
    $start = [Diagnostics.ProcessStartInfo]::new($cli)
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.RedirectStandardInput = $null -ne $SelectionBytes
    $start.StandardOutputEncoding = $utf8
    $start.StandardErrorEncoding = $utf8
    $start.ArgumentList.Add('--data-dir')
    $start.ArgumentList.Add($archiveRoot)
    foreach ($argument in $CliArgs) { $start.ArgumentList.Add($argument) }
    $process = [Diagnostics.Process]::Start($start)
    try {
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        if ($start.RedirectStandardInput) {
            try {
                $process.StandardInput.BaseStream.Write($SelectionBytes, 0, $SelectionBytes.Length)
            } finally {
                $process.StandardInput.Close()
            }
        }
        $process.WaitForExit()
        $errorText = $stderr.GetAwaiter().GetResult()
        if ($process.ExitCode -ne 0) {
            if ($start.RedirectStandardInput) {
                $detail = try { ConvertFrom-Json -InputObject $errorText -Depth 4 } catch { $null }
                if ($detail.stage -eq 'selection' -and $detail.message) { throw $detail.message }
            }
            throw "本地归档命令失败（$($CliArgs[0])，退出码 $($process.ExitCode)）"
        }
        ConvertFrom-Json -InputObject $stdout.GetAwaiter().GetResult() -NoEnumerate -Depth 64
    } finally {
        $process.Dispose()
    }
}

function Read-RecordXml([string]$Value) {
    $Value = $Value.TrimEnd([char]0)
    $settings = [Xml.XmlReaderSettings]::new()
    $settings.DtdProcessing = [Xml.DtdProcessing]::Prohibit
    $settings.XmlResolver = $null
    $settings.MaxCharactersInDocument = 16MB
    $textReader = [IO.StringReader]::new($Value)
    $reader = [Xml.XmlReader]::Create($textReader, $settings)
    try {
        $doc = [Xml.XmlDocument]::new()
        $doc.XmlResolver = $null
        $doc.Load($reader)
        return ,$doc
    } finally {
        $reader.Dispose()
        $textReader.Dispose()
    }
}

function Get-XmlValue([Xml.XmlNode]$Node, [string]$Path, [switch]$WebLink) {
    if ($null -eq $Node) { return }
    if (-not $WebLink) { return $Node.SelectSingleNode($Path).InnerText }
    # Only the public page fields requested by the caller. Never expand a
    # locator, local path, custom URI scheme or Markdown supplied in XML.
    foreach ($field in $Node.SelectNodes($Path)) {
        $url = $field.InnerText.Trim()
        $uri = $null
        if ($url -match '^https?://' -and $url -notmatch '[\s\p{C}<>"\\]' -and
            [Uri]::TryCreate($url, [UriKind]::Absolute, [ref]$uri) -and $uri.Host -and -not $uri.UserInfo) {
            return $url
        }
    }
}

function Read-Quote([Xml.XmlNode]$Node) {
    if ($null -eq $Node) { return }
    $type = Get-XmlValue $Node 'type'
    # A non-text content element may contain private media locators or XML.
    # Keep the supplied caption separately. It cannot prove the quoted image.
    $text = if ($type -eq '1') { Get-XmlValue $Node 'content' }
    $description = Get-XmlValue $Node 'referdesc'
    if (-not $description) { $description = Get-XmlValue $Node 'des|desc|title' }
    if ($type -eq '3' -and -not $description) {
        $caption = Get-XmlValue $Node 'content[not(*)]'
        if ($caption -and $caption -notmatch '<|aeskey|cdn\w*url') { $description = $caption }
    }
    [pscustomobject]@{
        type = $type
        server_id = Get-XmlValue $Node 'svrid'
        sender_id = Get-XmlValue $Node 'fromusr'
        sender = Get-XmlValue $Node 'displayname'
        source_time_seconds = Get-XmlValue $Node 'createtime'
        text = $text
        description = $description
        unavailable_reason = if ($type -eq '3') { '未取得引用图片原件' }
            elseif ([string]::IsNullOrWhiteSpace($text)) { '引用原文未取得' }
    }
}

function Read-Forward([Xml.XmlNode]$Node, [int]$Level = 0, [string]$Path = '', [string]$Prefix = '', [string]$Summary = '') {
    $result = [ordered]@{
        title = $null; description = $Summary; records = @(); declared_count = $null
        nested_path = $Path; level = $Level; unavailable_reason = $null
        detail_status = if ($Summary) { 'summary_only' } else { 'missing' }
    }
    if ($null -eq $Node -or $Level -ge 8) {
        $result.unavailable_reason = if ($Level -ge 8) { '转发层级超出解析范围，未展开更深明细' }
            else { '本地只取得转发卡片或摘要，缺少明细' }
        return [pscustomobject]$result
    }
    try {
        if ($Node.LocalName -ne 'recordinfo') {
            $inner = $Node.SelectSingleNode('recordinfo|recordxml/recordinfo|recorditem/recordinfo')
            if ($null -eq $inner -and $Node.InnerText.TrimStart().StartsWith('<')) {
                $inner = (Read-RecordXml $Node.InnerText).SelectSingleNode('/recordinfo|/recordxml/recordinfo|/recorditem/recordinfo')
            }
            $Node = $inner
        }
        $result.title = Get-XmlValue $Node 'title'
        $innerDescription = Get-XmlValue $Node 'desc|des'
        if ($innerDescription) { $result.description = $innerDescription; $result.detail_status = 'summary_only' }
        if ($null -eq $Node -or $null -eq $Node.SelectSingleNode('datalist')) {
            $result.unavailable_reason = '本地只取得转发卡片或摘要，缺少明细'
            return [pscustomobject]$result
        }
        # Assign positions before interpreting items. Text, files and unavailable
        # entries must keep the same slots as the agenda and source viewer.
        $list = $Node.SelectSingleNode('datalist')
        $items = $list.SelectNodes('dataitem')
        $result.records = @(for ($i = 0; $i -lt $items.Count; $i++) {
            $item = $items.Item($i)
            $itemPath = "$Path/$i"
            $number = "$Prefix$($i + 1)"
            $dataType = $item.GetAttribute('datatype')
            $record = [ordered]@{
                nested_path = $itemPath
                forward_entry = $number
                sender = Get-XmlValue $item 'sourcename'
                source_time = Get-XmlValue $item 'sourcetime'
                source_time_seconds = Get-XmlValue $item 'srcMsgCreateTime'
                data_type = $dataType
                kind = switch ($dataType) {
                    '1' { 'text' }; '2' { 'image' }; '3' { 'audio' }; '4' { 'video' }
                    '5' { 'link' }; '7' { 'music' }; '8' { 'file' }; default { 'other' }
                }
                data_id = $item.GetAttribute('dataid')
                source_local_id = Get-XmlValue $item 'srcMsgLocalid'
                from_new_msg_id = Get-XmlValue $item 'fromnewmsgid'
                message_uuid = Get-XmlValue $item 'messageuuid'
                format = Get-XmlValue $item 'datafmt'
                full_md5 = Get-XmlValue $item 'fullmd5'
                size_bytes = Get-XmlValue $item 'datasize'
                title = Get-XmlValue $item 'datatitle'
                url = $null
                thumb_md5 = Get-XmlValue $item 'thumbfullmd5'
                thumb_size_bytes = Get-XmlValue $item 'thumbsize'
                attachment = $null
                conflicting_metadata = $null -ne $item.SelectSingleNode('fullmd5[2]|thumbfullmd5[2]|thumbsize[2]|datasize[2]|datatitle[2]|datafmt[2]')
                text = $null
                description = $null
                forwarded = $null
                quote = Read-Quote ($item.SelectSingleNode('refermsgitem|refermsg'))
                unavailable_reason = $null
            }
            $description = Get-XmlValue $item 'datadesc'
            $nested = $item.SelectSingleNode('recordinfo|recorditem|recordxml')
            if ($null -eq $nested -and $dataType -eq '17') {
                # A direct CDATA record is also possible. Do not parse markup
                # inside datadesc, quoted content or a descendant card as a list.
                $nested = $item.SelectSingleNode('text()[starts-with(normalize-space(.), "<recordinfo")]')
            }
            if ($null -ne $nested -or $dataType -eq '17') {
                $record.kind = 'forwarded'
                $record.description = $description
                $record.forwarded = Read-Forward $nested ($Level + 1) $itemPath "$number." $description
            } elseif ($dataType -eq '1') {
                if ([string]::IsNullOrEmpty($description)) {
                    $record.unavailable_reason = '本地记录没有正文'
                } else {
                    $record.text = $description
                }
            } elseif ($record.kind -in 'link','music') {
                if (-not $record.title) { $record.title = Get-XmlValue $item 'weburlitem/title|weburlitem/pagetitle' }
                $record.description = if ($description) { $description } else { Get-XmlValue $item 'weburlitem/pagedesc|weburlitem/desc' }
                $record.url = Get-XmlValue $item 'link|streamweburl|weburlitem/link|weburlitem/url|weburlitem/clean_url' -WebLink
                if (-not $record.url) { $record.unavailable_reason = '卡片没有可安全打开的网页链接' }
            } else {
                $record.description = $description
                if (-not $record.description) { $record.description = $record.title }
                $record.unavailable_reason = if ($record.kind -eq 'other') { '仅保留已有说明，此类转发条目未解析' }
                    else { '转发里的媒体或文件尚未经核对' }
            }
            [pscustomobject]$record
        })
        $declared = 0
        if ($list.HasAttribute('count')) { $result.declared_count = $list.GetAttribute('count') }
        if ($null -ne $Node.SelectSingleNode('datalist[2]')) {
            $result.unavailable_reason = '存在多份转发明细，仅展示第一份，内容可能不完整'
        } elseif ($list.HasAttribute('count') -and
            (-not [int]::TryParse($list.GetAttribute('count'), [ref]$declared) -or $declared -lt 0)) {
            $result.unavailable_reason = '转发声明的条数无效，无法核对完整性'
        } elseif ($list.HasAttribute('count') -and $declared -ne $result.records.Count) {
            $result.unavailable_reason = "转发声明 $declared 条，实际解析 $($result.records.Count) 条，内容可能不完整"
        } elseif ($result.records.Count -eq 0) {
            $result.unavailable_reason = '转发明细为空'
        }
        # This status describes this list only, not completeness of its children or media.
        if ($result.records.Count) { $result.detail_status = if ($result.unavailable_reason) { 'partial' } else { 'parsed' } }
    } catch [Xml.XmlException] {
        $result.unavailable_reason = '转发明细 XML 无法解析'
    }
    [pscustomobject]$result
}

function Read-MessageBody($Message) {
    $result = [ordered]@{
        kind = $Message.kind; text = $null; description = $null; url = $null
        forwarded = $null; quote = $null; file = $null; unavailable_reason = $null
    }
    $body = [string]$Message.text
    if ($Message.kind -eq 'text' -or ($Message.kind -eq 'other' -and $body -and -not $body.TrimStart().StartsWith('<'))) {
        $result.text = $Message.text
        if ($null -eq $Message.text) { $result.unavailable_reason = '归档未取得消息正文' }
    } elseif ($Message.kind -eq 'other' -and $body) {
        try {
            $doc = Read-RecordXml $body
            $app = $doc.SelectSingleNode('/msg/appmsg|/appmsg')
            $revoke = $doc.SelectSingleNode('/sysmsg/revokemsg|/msg/sysmsg/revokemsg|/revokemsg')
            $av = $doc.SelectSingleNode('/msg/voicemsg|/msg/videomsg|/voicemsg|/videomsg')
            if ($revoke) {
                $result.kind = 'revoked'
                $result.text = Get-XmlValue $revoke 'replacemsg'
                $result.unavailable_reason = '消息已撤回，原内容不可用'
                return [pscustomobject]$result
            }
            if ($av) {
                $voice = $av.LocalName -eq 'voicemsg'
                $result.kind = if ($voice) { 'audio' } else { 'video' }
                $result.description = Get-XmlValue $av 'desc|des|@desc'
                $result.file = [pscustomobject]@{
                    data_type = if ($voice) { '3' } else { '4' }
                    md5 = $av.GetAttribute('md5'); size_bytes = $av.GetAttribute('length')
                    thumb_md5 = $av.GetAttribute('thumbmd5')
                }
                $result.unavailable_reason = '音视频内容尚未经核对'
                return [pscustomobject]$result
            }
            $appType = Get-XmlValue $app 'type'
            switch ($appType) {
                { $_ -in '3','76','5' } {
                    $result.kind = if ($appType -eq '5') { 'link' } else { 'music' }
                    $result.text = Get-XmlValue $app 'title'
                    $result.description = Get-XmlValue $app 'des|desc'
                    $result.url = Get-XmlValue $app 'url|lowurl|streamweburl' -WebLink
                    if (-not $result.url) { $result.unavailable_reason = '卡片没有可安全打开的网页链接' }
                }
                '6' {
                    $result.kind = 'file'
                    $result.text = Get-XmlValue $app 'title'
                    $hashes = @($app.SelectNodes('appattach/filemd5|appattach/md5|md5|filemd5') |
                        ForEach-Object { $_.InnerText.Trim() } | Where-Object { $_ } | Sort-Object -Unique)
                    $result.file = [pscustomobject]@{
                        name = $result.text
                        extension = Get-XmlValue $app 'appattach/fileext'
                        size_bytes = Get-XmlValue $app 'appattach/totallen'
                        md5 = $hashes[0]
                        conflicting_metadata = $hashes.Count -gt 1 -or
                            $null -ne $app.SelectSingleNode('title[2]|appattach[2]|appattach/totallen[2]|appattach/fileext[2]')
                    }
                    $result.unavailable_reason = '归档记录提供附件名称，文件内容未经核对'
                }
                '19' {
                    $result.kind = 'forwarded'
                    $result.text = Get-XmlValue $app 'title'
                    $result.description = Get-XmlValue $app 'des|desc'
                    $result.forwarded = Read-Forward ($app.SelectSingleNode('recorditem|recordinfo|recordxml')) -Summary $result.description
                }
                '57' {
                    $result.kind = 'quote'
                    $result.text = Get-XmlValue $app 'title'
                    $result.quote = Read-Quote ($app.SelectSingleNode('refermsg'))
                    if ($result.quote -and -not $result.quote.description) {
                        $result.quote.description = Get-XmlValue $app 'referdesc'
                    }
                    if ($null -eq $result.quote) {
                        $result.unavailable_reason = '本地没有引用内容'
                    }
                }
                default {
                    if ($app) {
                        $result.kind = 'card'
                        $result.text = Get-XmlValue $app 'title'
                        $result.description = Get-XmlValue $app 'des|desc'
                        $result.url = Get-XmlValue $app 'url' -WebLink
                        $result.unavailable_reason = '仅保留已有卡片信息，未解析其他内容'
                    } else { $result.unavailable_reason = '此类消息未解析' }
                }
            }
        } catch [Xml.XmlException] {
            $result.unavailable_reason = '消息结构无法解析'
        }
    } elseif ($Message.kind -ne 'image') {
        $result.unavailable_reason = '归档未取得可导出的内容'
    }
    [pscustomobject]$result
}

function Assert-NoReparsePoint([IO.FileSystemInfo]$Item) {
    $current = $Item
    while ($null -ne $current) {
        if ($current.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw '导出路径或归档附件经过链接或联接'
        }
        $current = if ($current -is [IO.DirectoryInfo]) { $current.Parent } else { $current.Directory }
    }
}

function Test-ExportFileInUse([IO.DirectoryInfo]$Stage, [Diagnostics.Stopwatch]$Timer) {
    # On Windows an open child can make Directory.Move report ACCESS_DENIED
    # instead of SHARING_VIOLATION. Require separate evidence on our own files.
    # Look only in the two directories written by this exporter. Read no bytes.
    foreach ($folder in $Stage, [IO.DirectoryInfo]::new([IO.Path]::Combine($Stage.FullName,'附件'))) {
        if (-not $folder.Exists) { continue }
        Assert-NoReparsePoint $folder
        foreach ($file in $folder.EnumerateFiles()) {
            if ($Timer.ElapsedMilliseconds -ge 1000) { return $false }
            if ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw '导出文件经过链接，发布已停止' }
            try { $file.Open('Open','Read','None').Dispose() }
            catch [IO.IOException] {
                if ($_.Exception.GetBaseException().HResult -in 0x80070020,0x80070021) { return $true }
                throw
            }
        }
    }
    return $false
}

function Publish-ExportDirectory {
    [CmdletBinding()]
    param([string]$Source, [string]$Destination, [long]$Created)
    $timer = [Diagnostics.Stopwatch]::StartNew()
    foreach ($delay in 25,50,100,200,400,0) {
        $stage = [IO.DirectoryInfo]::new($Source)
        Assert-NoReparsePoint $stage
        if (-not $stage.Exists -or $stage.CreationTimeUtc.Ticks -ne $Created) {
            throw '导出临时目录已变化，发布已停止'
        }
        if ([IO.Path]::Exists($Destination)) { throw '导出目录已存在，请使用新的输出名称' }
        try {
            # Same parent, no replacement. A competing creation still fails
            # atomically even if it happens after the existence check.
            [IO.Directory]::Move($Source,$Destination)
            return
        } catch [IO.IOException] {
            $code = $_.Exception.GetBaseException().HResult
            if ($code -eq 0x80070005) {
                if (-not (Test-ExportFileInUse $stage $timer)) { throw }
            } elseif ($code -notin 0x80070020,0x80070021) { throw }
            if (-not $delay -or $timer.ElapsedMilliseconds + $delay -gt 1000) {
                throw 'E_EXPORT_BUSY 导出文件仍被占用，未发布，请稍后重试。'
            }
            Write-Verbose "E_EXPORT_BUSY 文件短暂占用，等待 $delay 毫秒后重试发布。"
            [Threading.Thread]::Sleep($delay)
        }
    }
}

function Get-LocalMediaFile([string]$Path) {
    $full = Get-ExportLocalPath $Path
    if (-not $full.StartsWith($mediaRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
        throw '归档的附件路径超出本地媒体目录'
    }
    $file = Get-Item -LiteralPath $full -Force -ErrorAction SilentlyContinue
    if ($null -eq $file -or $file -isnot [IO.FileInfo]) { return }
    Assert-NoReparsePoint $file
    $file
}

function Write-Body([IO.StreamWriter]$Writer, [string]$Body) {
    if ($Body) {
        foreach ($line in ($Body -split '\r\n|\n|\r')) { $Writer.WriteLine('    ' + $line) }
        $Writer.WriteLine()
    }
}

function Write-Quote([IO.StreamWriter]$Writer, $Quote) {
    if (-not $Quote) { return }
    $author = if ($Quote.sender) { $Quote.sender } elseif ($Quote.sender_id) { $Quote.sender_id } else { '原发言人未知' }
    $label = if ($Quote.type -eq '3') { '引用图片' } else { '引用' }
    Write-Body $Writer "$label $author：$($Quote.text)"
    if ($Quote.description -and $Quote.description -cne $Quote.text) { Write-Body $Writer "引用说明：$($Quote.description)" }
    if ($Quote.unavailable_reason) { Write-Body $Writer "[$($Quote.unavailable_reason)]" }
}

function Write-Card([IO.StreamWriter]$Writer, $Card, [string]$MessageId) {
    # Only generated numeric anchors enter Markdown syntax. Card text and
    # message identifiers remain literal even when they contain links or HTML.
    $anchor = 'card-' + ($cardInventory.Count + 1)
    $title = if ($Card.title) { $Card.title } elseif ($Card.text) { $Card.text } else { $Card.forwarded.title }
    $cardInventory.Add([pscustomobject]@{
        message_id = $MessageId; nested_path = [string]$Card.nested_path; forward_entry = [string]$Card.forward_entry
        kind = $Card.kind; title = $title; url = $Card.url; anchor = $anchor
        detail_status = $Card.forwarded.detail_status
        description = if ($Card.description) { $Card.description } else { $Card.forwarded.description }
        unavailable_reason = if ($Card.forwarded) { $Card.forwarded.unavailable_reason } else { $Card.unavailable_reason }
    })
    $Writer.WriteLine('<a id="' + $anchor + '"></a>')
    $Writer.WriteLine()
    if ($Card.url) {
        $url = $Card.url.Replace('&','&amp;')
        $Writer.WriteLine("[打开卡片网页](<$url>)")
        $Writer.WriteLine()
    }
    if ($Card.kind -eq 'music') { Write-Body $Writer '音乐分享卡片，网页链接不代表音频已下载。' }
}

function Write-Forward([IO.StreamWriter]$Writer, $Forward, [string]$Summary, [string]$MessageId) {
    Write-Body $Writer $Forward.title
    if ($Summary -and $Summary -cne $Forward.description) { Write-Body $Writer "卡片摘要：$Summary" }
    if ($Forward.description) { Write-Body $Writer "卡片摘要：$($Forward.description)" }
    if ($Forward.unavailable_reason) { Write-Body $Writer "[$($Forward.unavailable_reason)]" }
    foreach ($entry in $Forward.records) {
        $number = $entry.forward_entry
        $sender = if ($entry.sender) { $entry.sender } else { '原发言人未知' }
        $time = if ($entry.source_time) { $entry.source_time } elseif ($entry.source_time_seconds) {
            try { [DateTimeOffset]::FromUnixTimeSeconds([long]$entry.source_time_seconds).ToOffset([TimeSpan]::FromHours(8)).ToString('yyyy-MM-dd HH:mm:ss zzz') }
            catch { "原时间字段 $($entry.source_time_seconds)" }
        } else { '原时间未提供' }
        Write-Body $Writer "$number. $time | $sender | $(Get-KindLabel $entry.kind) | 条目 $($entry.nested_path)"
        if ($entry.kind -in 'forwarded','link','music') { Write-Card $Writer $entry $MessageId }
        Write-Body $Writer $entry.text
        Write-Quote $Writer $entry.quote
        if ($entry.forwarded) {
            if ($entry.title -and $entry.title -cne $entry.forwarded.title) { Write-Body $Writer $entry.title }
            Write-Forward $Writer $entry.forwarded $entry.description $MessageId
        } else {
            if (-not $entry.attachment -and $entry.title -cne $entry.description) { Write-Body $Writer $entry.title }
            Write-Body $Writer $entry.description
        }
        if ($entry.attachment) {
            if ($entry.attachment.name -and $entry.attachment.name -cne $entry.description) { Write-Body $Writer $entry.attachment.name }
            if ($entry.attachment.path) { Write-AttachmentLink $Writer $entry.attachment }
        }
        if ($entry.unavailable_reason) { Write-Body $Writer "[$($entry.unavailable_reason)]" }
    }
}

function Count-UnavailableForward($Forward) {
    $count = if ($Forward.unavailable_reason) { 1 } else { 0 }
    foreach ($entry in $Forward.records) {
        if ($entry.unavailable_reason -or $entry.quote.unavailable_reason -or
            ($entry.attachment.path -and $entry.attachment.quality -ne 'original')) { $count++ }
        if ($entry.forwarded) { $count += Count-UnavailableForward $entry.forwarded }
    }
    $count
}

function Read-MessageSelection([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path)) { throw '消息选择文件路径为空，请重新选择消息' }
    $inputFile = Get-Item -LiteralPath $Path -Force
    if ($inputFile -isnot [IO.FileInfo]) { throw '消息选择文件无效' }
    # Read once. Forward the original UTF-8 bytes so the CLI can reject duplicate
    # JSON keys and numeric IDs before any parser normalizes them.
    $stream = $inputFile.OpenRead()
    try {
        if ($stream.Length -eq 0 -or $stream.Length -gt 16MB) { throw '消息选择文件为空或过大' }
        $bytes = [byte[]]::new($stream.Length)
        $stream.ReadExactly($bytes, 0, $bytes.Length)
        return ,$bytes
    } finally {
        $stream.Dispose()
    }
}

function Test-MessageScope($Message) {
    if ($Message.account_id -cne $Account -or $Message.conversation_id -cne $ConversationId) {
        throw '归档返回了其他账号或会话的消息，操作已停止'
    }
    if ([string]::IsNullOrWhiteSpace([string]$Message.id)) { throw '归档消息缺少稳定 ID，操作已停止' }
    if (($hasSince -or $hasBefore) -and $null -eq $Message.timestamp_ms) { return $false }
    if ($hasSince -and $Message.timestamp_ms -lt $Since.ToUnixTimeMilliseconds()) { return $false }
    if ($hasBefore -and $Message.timestamp_ms -ge $Before.ToUnixTimeMilliseconds()) { return $false }
    $null -eq $selectedIds -or $selectedIds.Contains([string]$Message.id)
}

function Get-MessageTime($Message) {
    if ($null -ne $Message.timestamp_ms) {
        return [DateTimeOffset]::FromUnixTimeMilliseconds($Message.timestamp_ms).ToOffset([TimeSpan]::FromHours(8)).ToString('yyyy-MM-dd HH:mm:ss zzz')
    }
    '时间未知'
}

function Get-KindLabel([string]$Kind) {
    switch ($Kind) {
        'text' { '普通文字' }
        'file' { '普通文件' }
        'forwarded' { '合并转发' }
        'quote' { '引用消息' }
        'image' { '图片' }
        'audio' { '音频' }
        'video' { '视频' }
        'link' { '链接卡片' }
        'music' { '音乐卡片' }
        'card' { '其他卡片' }
        'revoked' { '撤回消息' }
        default { '其他消息' }
    }
}

$hasSince = $PSBoundParameters.ContainsKey('Since')
$hasBefore = $PSBoundParameters.ContainsKey('Before')
if ($hasSince -and $hasBefore -and $Since -ge $Before) { throw '开始时间必须早于结束时间' }
if ($PreviewOnly -and $RecordsOnly) { throw '预览和完整记录读取不能同时指定' }
if (-not (Test-Path -LiteralPath $cli -PathType Leaf)) { throw '项目正式 CLI 不存在，请先构建项目' }
if ($PSCmdlet.ParameterSetName -eq 'Name') {
    $matches = @(foreach ($row in (Read-Archive @('list', '--cached', '--search', $Chat))) {
        $c = $row.conversation
        if ($c.identity_verified -and $c.display_name -ceq $Chat -and (-not $Account -or $c.account_id -ceq $Account)) { $c }
    })
    if ($matches.Count -ne 1) { throw '没有唯一匹配的会话，请提供准确名称，或按账号和会话 ID 导出' }
    $target = $matches[0]
    $Account = $target.account_id
    $ConversationId = $target.id
}
# Only omitting the argument requests a whole range. A failed hand-off must
# never silently turn an explicit selection into a range export.
$selectionMode = 'range'
$selectedIds = $null
$isSnapshot = $PSBoundParameters.ContainsKey('SelectionSnapshotFile')
$hasAttachments = $PSBoundParameters.ContainsKey('SnapshotAttachmentsFile')
$hasIds = $PSBoundParameters.ContainsKey('MessageIdsFile')
if ($isSnapshot -and $hasIds) { throw '同一次操作只能指定快照或归档编号' }
if ($hasAttachments -and -not $isSnapshot) { throw '附件内容必须与本次消息快照一起提供' }
$hasSelection = $hasIds -or $isSnapshot
if ($isSnapshot) { $selectionBytes = Read-MessageSelection $SelectionSnapshotFile }
elseif ($hasIds) { $selectionBytes = Read-MessageSelection $MessageIdsFile }
$targetArgs = @('--account', $Account, '--chat', $ConversationId)
$coverage = if (-not $isSnapshot) { Read-Archive (@('coverage') + $targetArgs) }

$queryArgs = @('query') + $targetArgs
if ($hasSelection) { $queryArgs += '--selection-stdin' } else { $queryArgs += @('--limit', '1000') }
if ($hasSince) { $queryArgs += @('--since', $Since.ToUnixTimeMilliseconds().ToString()) }
if ($hasBefore) { $queryArgs += @('--before', $Before.ToUnixTimeMilliseconds().ToString()) }
$pages = [Collections.Generic.Stack[object]]::new()
$seenCursors = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$matchedIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$cursor = $null
do {
    $argsForPage = if ($cursor) { $queryArgs + @('--cursor', $cursor) } else { $queryArgs }
    if ($hasSelection) {
        $page = Read-Archive $argsForPage -SelectionBytes $selectionBytes
        if (($isSnapshot -and ($page.selection_mode -cne 'snapshot' -or [string]::IsNullOrWhiteSpace($page.selection_id))) -or
            (-not $isSnapshot -and $page.selection_mode -cnotin @('message_ids','server_ids')) -or $page.next_cursor -or
            $page.selected_message_ids -isnot [array] -or $page.selected_message_ids.Count -eq 0 -or
            $page.messages -isnot [array] -or $page.messages.Count -ne $page.selected_message_ids.Count) {
            throw '归档未确认完整的所选消息，操作已停止'
        }
        $selectionMode = $page.selection_mode
        $selectedIds = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        foreach ($id in $page.selected_message_ids) {
            if ($id -isnot [string] -or [string]::IsNullOrWhiteSpace($id) -or -not $selectedIds.Add($id)) {
                throw '归档返回重复或无效的消息身份，操作已停止'
            }
        }
    } else {
        $page = Read-Archive $argsForPage
    }
    $pages.Push(@(foreach ($msg in $page.messages) {
        if (Test-MessageScope $msg) {
            if (-not $matchedIds.Add([string]$msg.id)) { throw '归档返回重复的稳定消息 ID，操作已停止' }
            $msg
        }
    }))
    $cursor = $page.next_cursor
    if ($cursor -and -not $seenCursors.Add($cursor)) { throw '归档查询游标重复，导出已停止' }
} while ($cursor)
$coverageAfter = if (-not $isSnapshot) { Read-Archive (@('coverage') + $targetArgs) }
if (($coverage | ConvertTo-Json -Depth 32 -Compress) -cne ($coverageAfter | ConvertTo-Json -Depth 32 -Compress)) {
    throw '读取期间所选会话的归档进度发生变化，请重新导出'
}
if ($null -ne $selectedIds -and $matchedIds.Count -ne $selectedIds.Count) {
    throw '部分所选消息不在当前账号、会话或时间范围中，请重新预览和选择'
}

if ($PreviewOnly) {
    $preview = @(while ($pages.Count -gt 0) {
        foreach ($msg in $pages.Pop()) {
            $body = Read-MessageBody $msg
            $summary = [string]$body.text
            if (-not $summary) { $summary = [string]$body.description }
            if (-not $summary) { $summary = [string]$body.forwarded.description }
            if (-not $summary) { $summary = [string]$body.quote.description }
            $gap = if ($body.unavailable_reason) { $body.unavailable_reason }
                elseif ($body.forwarded.unavailable_reason) { $body.forwarded.unavailable_reason }
                elseif ($body.quote.unavailable_reason) { $body.quote.unavailable_reason }
                elseif ($body.forwarded -and (Count-UnavailableForward $body.forwarded)) { '转发内有缺项或尚未核对的附件' }
                elseif ($body.kind -eq 'image' -and (-not $msg.media.Count -or @($msg.media | Where-Object quality -ne 'original').Count)) {
                    '归档未确认图片原件'
                }
            if (-not $summary -and $gap) { $summary = $gap }
            $summary = [regex]::Replace($summary, '\s+', ' ').Trim()
            if ($summary.Length -gt 240) { $summary = $summary.Substring(0, 240) + '…' }
            [pscustomobject]@{
                id = $msg.id; timestamp_ms = $msg.timestamp_ms; time = Get-MessageTime $msg
                sender_id = $msg.sender_id; sender_name = $msg.sender_name; direction = $msg.direction
                kind = $body.kind; kind_label = Get-KindLabel $body.kind; summary = $summary
                unavailable_reason = $gap
            }
        }
    })
    [pscustomobject]@{
        account_id = $Account; conversation_id = $ConversationId
        since = if ($hasSince) { $Since.ToString('o') }; before = if ($hasBefore) { $Before.ToString('o') }
        count = $preview.Count; messages = @($preview)
    } | ConvertTo-Json -Depth 8 -Compress
    return
}

if ($RecordsOnly) {
    while ($pages.Count -gt 0) {
        foreach ($msg in $pages.Pop()) {
            $body = Read-MessageBody $msg
            [pscustomobject]@{
                id = $msg.id
                timestamp_ms = $msg.timestamp_ms
                sender_id = $msg.sender_id
                sender_name = $msg.sender_name
                direction = $msg.direction
                kind = $body.kind
                text = $body.text
                description = $body.description
                url = $body.url
                forwarded = $body.forwarded
                quote = $body.quote
                file = $body.file
                unavailable_reason = $body.unavailable_reason
            }
        }
    }
    return
}

. (Join-Path $PSScriptRoot 'export-chat-attachments.ps1')
if ($isSnapshot) {
    . (Join-Path $PSScriptRoot 'export-chat-snapshot.ps1')
    $snapshotDigest = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($selectionBytes)).ToLowerInvariant()
    $snapshotParts = [Collections.Generic.Dictionary[string,object]]::new([StringComparer]::Ordinal)
    if ($hasAttachments) {
        Read-SnapshotAttachments $SnapshotAttachmentsFile $snapshotDigest $page.selection_id $snapshotParts
    }
}
# The stable ID selected above is authoritative. Look up a label only after
# the selection is fixed. Snapshot exports never touch the local archive.
if (-not $isSnapshot -and -not $Chat) {
    $labels = @(foreach ($entry in (Read-Archive @('list','--cached',"--search=$ConversationId"))) {
        $c=$entry.conversation
        if ($c.identity_verified -eq $true -and $c.account_id -ceq $Account -and
            $c.id -ceq $ConversationId -and -not [string]::IsNullOrWhiteSpace($c.display_name)) {
            [string]$c.display_name
        }
    })
    if ($labels.Count -eq 1) { $Chat=$labels[0] }
}
$archiveDirectory = Get-Item -LiteralPath $archiveRoot -Force
Assert-NoReparsePoint $archiveDirectory
[void][IO.Directory]::CreateDirectory($exportRoot)
Assert-NoReparsePoint (Get-Item -LiteralPath $exportRoot -Force)
if (-not $OutputName) { $OutputName = 'chat-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8) }
$destination = Join-Path $exportRoot $OutputName
if (Test-Path -LiteralPath $destination) { throw '导出目录已存在，请使用新的输出名称' }
$temp = Join-Path $exportRoot ('.export-' + [Guid]::NewGuid().ToString('N'))
$assets = Join-Path $temp '附件'
$stageCreated = [IO.Directory]::CreateDirectory($temp).CreationTimeUtc.Ticks
$published = $false
$records = [Collections.Generic.List[object]]::new()
$attachmentInventory = [Collections.Generic.List[object]]::new()
$cardInventory = [Collections.Generic.List[object]]::new()
$fileInventory = [Collections.Generic.List[object]]::new()
$missingAttachments = [Collections.Generic.List[object]]::new()
$imageCount = 0
$fileCount = 0
$attachmentCount = 0
$forwardCount = 0
$incomplete = 0

try {
    $writer = [IO.StreamWriter]::new((Join-Path $temp '对话.md'), $false, $utf8)
    try {
        $writer.WriteLine('# 微信聊天记录')
        $writer.WriteLine()
        Write-Body $writer "会话 $(if ($Chat) { $Chat } else { $ConversationId })"
        $writer.WriteLine('时间按北京时间显示。')
        $writer.WriteLine()
        $zone = [TimeSpan]::FromHours(8)
        $startLabel = if ($hasSince) { $Since.ToOffset($zone).ToString('yyyy-MM-dd HH:mm:ss.FFF zzz') } else { '不限' }
        $endLabel = if ($hasBefore) { $Before.ToOffset($zone).ToString('yyyy-MM-dd HH:mm:ss.FFF zzz') } else { '不限' }
        Write-Body $writer "导出范围：开始（含）$startLabel，结束（不含）$endLabel。"
        if ($null -ne $selectedIds) { Write-Body $writer '选择方式：仅导出本范围内明确勾选的消息。合并转发包含该条消息的内层记录。' }
        $historyLabel = if ($isSnapshot) { '本次选择快照，未关联本机归档，不能以此判定历史完整' }
            elseif ($coverage.history.complete) { '已确认完整' } else { '完整性未确认' }
        Write-Body $writer "会话本地历史：$historyLabel"
        foreach ($gap in $coverage.history.coverage.gaps) { Write-Body $writer "历史缺口：$gap" }
        foreach ($gap in $coverage.incremental.coverage.gaps) { Write-Body $writer "增量缺口：$gap" }
        while ($pages.Count -gt 0) {
            foreach ($msg in $pages.Pop()) {
                $body = Read-MessageBody $msg
                $messageMedia = if ($isSnapshot) { @{} } elseif ($msg.media.Count) { Get-MessageMedia $msg }
                if ($body.file) {
                    $attachment = Resolve-ExportAttachment $msg $body.file $messageMedia
                    $body.unavailable_reason = $attachment.unavailable_reason
                    $resolved = @($attachment)
                } elseif ($body.forwarded) {
                    # Forwarded media can be published only via a matched leaf.
                    $forwardCount++
                    $resolved = @(Resolve-ForwardAttachments $msg $body.forwarded $messageMedia)
                    $incomplete += Count-UnavailableForward $body.forwarded
                } else {
                    $resolved = @(Resolve-DirectMedia $msg $messageMedia)
                    if ($msg.kind -eq 'image' -and -not $msg.media.Count) {
                        $body.unavailable_reason = $resolved[0].unavailable_reason
                    }
                }
                $mediaGap = $false
                foreach ($item in $resolved) {
                    $attachmentInventory.Add($item)
                    if (-not $item.path) { $missingAttachments.Add($item) }
                    elseif ($item.kind -eq 'image') { $imageCount++ }
                    else { $fileCount++ }
                    if ($item.quality -ne 'original' -and -not $body.forwarded) { $mediaGap = $true }
                    if ($item.kind -ne 'image' -and ($item.path -or -not $item.nested_path)) { $fileInventory.Add($item) }
                }
                if ($mediaGap -or $body.unavailable_reason -or $body.quote.unavailable_reason) { $incomplete++ }
                $record = [ordered]@{
                    id = $msg.id
                    sequence = $msg.sequence
                    timestamp_ms = $msg.timestamp_ms
                    sender_name = $msg.sender_name
                    sender_id = $msg.sender_id
                    direction = $msg.direction
                    kind = $body.kind
                    text = $body.text
                    description = $body.description
                    url = $body.url
                    forwarded = $body.forwarded
                    quote = $body.quote
                    file = $body.file
                    unavailable_reason = $body.unavailable_reason
                    media = $resolved
                }
                $time = Get-MessageTime $msg
                $sender = if ($msg.sender_name) { $msg.sender_name } elseif ($msg.sender_id) { $msg.sender_id } else { '发言人未知' }
                $writer.WriteLine("## $time")
                $writer.WriteLine()
                Write-Body $writer "$sender | $(Get-KindLabel $body.kind) | 消息 $($msg.id)"
                Write-Body $writer $body.text
                if ($body.kind -in 'forwarded','link','music','card') { Write-Card $writer $body $msg.id }
                if (-not $body.forwarded -and $body.description -cne $body.text) { Write-Body $writer $body.description }
                Write-Quote $writer $body.quote
                if ($body.forwarded) { Write-Forward $writer $body.forwarded $body.description $msg.id }
                if ($body.unavailable_reason) { Write-Body $writer "[$($body.unavailable_reason)]" }
                if (-not $body.forwarded) {
                    foreach ($item in $resolved) {
                        if ($item.path) { Write-AttachmentLink $writer $item }
                        elseif ($item.unavailable_reason -cne $body.unavailable_reason) {
                            Write-Body $writer "[$(Get-KindLabel $item.kind)缺失：$($item.unavailable_reason)]"
                        }
                    }
                }
                $records.Add([pscustomobject]$record)
            }
        }
        $writer.WriteLine('## 文件与缺失附件清单')
        $writer.WriteLine()
        # Retain legacy flat paths. Group the index, without copying any bytes twice.
        foreach ($category in 'image','file','audio','video') {
            $group = @($attachmentInventory | Where-Object kind -eq $category)
            if (-not $group.Count) { continue }
            $writer.WriteLine("### $(Get-KindLabel $category)")
            $writer.WriteLine()
            foreach ($item in $group) {
                $position = "消息 $($item.message_id)"
                if ($item.forward_entry) { $position += "，转发条目 $($item.forward_entry) $($item.nested_path)" }
                if ($item.path) {
                    Write-Body $writer "$position | $($item.name) | $($item.size_bytes) 字节 | $($item.path)"
                    Write-AttachmentLink $writer $item
                } else { Write-Body $writer "缺失 | $position | $($item.name) | $($item.unavailable_reason)" }
            }
        }
        if ($cardInventory.Count) {
            $writer.WriteLine('### 转发记录与卡片')
            $writer.WriteLine()
            foreach ($card in $cardInventory) {
                $writer.WriteLine("[$(Get-KindLabel $card.kind)](#$($card.anchor))")
                $writer.WriteLine()
                Write-Body $writer "消息 $($card.message_id) $($card.forward_entry) $($card.nested_path) | $($card.title)"
            }
        }
        if (-not $attachmentInventory.Count -and -not $cardInventory.Count) { Write-Body $writer '没有附件或卡片。' }
    } finally {
        $writer.Dispose()
    }
    if ($isSnapshot -and $snapshotParts.Count) { throw '本次附件含未选消息、错误的转发位置或未核实的附件身份，未生成导出' }
    $payload = [ordered]@{
        markdown_sha256 = (Get-FileHash -LiteralPath (Join-Path $temp '对话.md') -Algorithm SHA256).Hash.ToLowerInvariant()
        account_id = $Account
        conversation_id = $ConversationId
        display_name = if ($Chat) { $Chat }
        since = if ($hasSince) { $Since.ToString('o') }
        before = if ($hasBefore) { $Before.ToString('o') }
        selection_mode = $selectionMode
        selection_id = if ($isSnapshot) { $page.selection_id }
        snapshot_sha256 = if ($isSnapshot) { $snapshotDigest }
        archive_sha256 = if ($hasIds -and $page.PSObject.Properties['archive_sha256']) { $page.archive_sha256 }
        selected_message_ids = if ($hasSelection) { ,$page.selected_message_ids } else { $null }
        coverage = if (-not $isSnapshot) { [ordered]@{
            history_complete = [bool]$coverage.history.complete
            history_start_reached = [bool]$coverage.history.coverage.reached_start
            history_end_reached = [bool]$coverage.history.coverage.reached_end
            history_gaps = @($coverage.history.coverage.gaps)
            incremental_gaps = @($coverage.incremental.coverage.gaps)
        } }
        count = $records.Count
        messages = @($records.ToArray())
        attachments = @($attachmentInventory.ToArray())
        cards = @($cardInventory.ToArray())
        incomplete_entries = $incomplete
        files = @($fileInventory.ToArray())
        missing_attachments = @($missingAttachments.ToArray())
    }
    [IO.File]::WriteAllText((Join-Path $temp 'messages.json'), ($payload | ConvertTo-Json -Depth 64), $utf8)
    Write-Verbose '导出清单已写入，正在发布目录。'
    Publish-ExportDirectory $temp $destination $stageCreated
    $published = $true
} finally {
    if (-not $published -and [IO.Directory]::Exists($temp)) {
        $stagingDirectory = [IO.DirectoryInfo]::new($temp)
        Assert-NoReparsePoint $stagingDirectory
        $resolved = (Resolve-Path -LiteralPath $temp).ProviderPath
        if ($stagingDirectory.CreationTimeUtc.Ticks -eq $stageCreated -and
            $resolved.Equals($temp, [StringComparison]::OrdinalIgnoreCase) -and
            [IO.Path]::GetDirectoryName($resolved).Equals($exportRoot, [StringComparison]::OrdinalIgnoreCase)) {
            try { Remove-Item -LiteralPath $resolved -Recurse -Force }
            catch [IO.IOException] {
                if ($_.Exception.GetBaseException().HResult -notin 0x80070020,0x80070021) { throw }
                throw 'E_EXPORT_BUSY 导出未发布，仍被占用的临时文件未能清理，请稍后重试。'
            }
        }
    }
}
[pscustomobject]@{ output = $destination; messages = $records.Count; forwarded = $forwardCount; images = $imageCount; files = $fileCount; missing_attachments = $missingAttachments.Count; incomplete_entries = $incomplete } | ConvertTo-Json -Compress
