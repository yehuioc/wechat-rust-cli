# Private export implementation. Loaded only after both read-only modes return.
# Never use paths/locators from the message XML as filesystem paths.
$sourceContext = $null
$sourceMessage = $null

function Initialize-LocalReader {
    if (-not ('WechatExport.LocalFiles' -as [type])) { Add-Type -Path (Join-Path $PSScriptRoot 'export-chat-local.cs') }
}

function Get-MessageMedia($Message) {
    $rows = [Collections.Generic.Dictionary[string,object]]::new([StringComparer]::Ordinal)
    foreach ($m in (Read-Archive (@('images') + $targetArgs + @('--message', $Message.id)))) {
        if ($m.account_id -cne $Account -or $m.conversation_id -cne $ConversationId -or
            $m.message_id -cne $Message.id -or $m.source.id -cne $m.media.id) {
            throw '归档附件关联到其他账号、会话、消息或附件，导出已停止'
        }
        if (-not $rows.TryAdd($m.media.id, $m)) { throw '归档附件关联重复，导出已停止' }
    }
    return ,$rows
}

function Copy-ExportStream([IO.Stream]$Stream, [string]$Name) {
    [void][IO.Directory]::CreateDirectory($assets)
    Assert-NoReparsePoint (Get-Item -LiteralPath $assets -Force)
    $copy = Join-Path $assets $Name
    $output = [IO.File]::Open($copy,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None)
    try {
        $Stream.Position = 0
        $Stream.CopyTo($output)
    } finally { $output.Dispose() }
    (Get-FileHash -LiteralPath $copy -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-NextAttachmentName([string]$Extension) {
    $script:attachmentCount++
    ('{0:D6}' -f $script:attachmentCount) + $Extension
}

function Write-AttachmentLink([IO.StreamWriter]$Writer, $Attachment) {
    $label = Get-KindLabel $Attachment.kind
    $Writer.WriteLine("[已保存$label（$($Attachment.quality_label)）]($($Attachment.path))")
    $Writer.WriteLine()
}

function Get-ExportLocalPath([string]$Path) {
    if ($Path.StartsWith('\\?\', [StringComparison]::Ordinal)) { $Path = $Path.Substring(4) }
    $Path = $Path.Replace('/', '\')
    if ($Path -notmatch '^[a-z]:\\' -or $Path.Substring(3) -match '[:\x00-\x1f]|[. ](\\|$)' -or
        [IO.DriveInfo]::new($Path.Substring(0,3)).DriveType -eq [IO.DriveType]::Network) {
        throw '附件路径必须是本机绝对路径且不能经过上级目录或备用数据流'
    }
    [IO.Path]::GetFullPath($Path)
}

function Get-ExportDigest([string]$Value, [string]$Algorithm = 'SHA256') {
    $bytes = $utf8.GetBytes($Value)
    $hash = if ($Algorithm -eq 'MD5') { [Security.Cryptography.MD5]::HashData($bytes) }
            else { [Security.Cryptography.SHA256]::HashData($bytes) }
    [Convert]::ToHexString($hash).ToLowerInvariant()
}

function Get-ExportSource {
    # The archive source setting alone is not evidence of an account match.
    # Check the selected conversation, the same bound reader index and the
    # actual indexed message before looking under the account's msg directory.
    $db = Get-Item -LiteralPath (Join-Path $archiveRoot 'wechat.sqlite3') -Force
    Assert-NoReparsePoint $db
    $rows = [WechatExport.LocalFiles]::Context($db.FullName, $Account, $ConversationId)
    if ($rows.Count -ne 2) { throw '无来源' }
    $chat = ConvertFrom-Json -InputObject $rows[0]
    $cfg = ConvertFrom-Json -InputObject $rows[1]
    if ($chat.account_id -cne $Account -or $chat.id -cne $ConversationId -or $chat.identity_verified -ne $true -or
        $cfg.kind -cne 'database' -or $cfg.expected_account_id -cne $Account -or $cfg.max_file_bytes -lt 1) {
        throw '来源账号或会话不一致'
    }
    $cache = Get-ExportLocalPath $cfg.cache_root
    if (-not $cache.StartsWith($projectRoot + '\', [StringComparison]::OrdinalIgnoreCase)) { throw '来源索引越界' }
    $index = Get-Item -LiteralPath (Join-Path $cache 'source-index.sqlite') -Force
    Assert-NoReparsePoint $index
    $storage = [IO.Path]::TrimEndingDirectorySeparator((Get-ExportLocalPath $cfg.db_storage_root))
    $parent = [IO.Path]::GetDirectoryName($storage)
    if ([IO.Path]::GetFileName($storage) -cne 'db_storage' -or
        [IO.Path]::GetFileName($parent) -cnotmatch ('^' + [regex]::Escape($Account) + '(_[0-9a-fA-F]{4,})?$')) {
        throw '来源目录不属于所选账号'
    }
    $storageDir = Get-Item -LiteralPath $storage -Force
    if ($storageDir -isnot [IO.DirectoryInfo]) { throw '来源目录不可用' }
    # A registered, fully local sync root is not a junction. Keep the
    # account folder, db_storage, attachment tree and all outputs link-free.
    $current = $storageDir
    while ($current) {
        if ([int]$current.Attributes -band 0x441000) { throw '来源目录未完整保存在本机' }
        if ($current.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            if ($current.FullName -in @($storage,$parent) -or
                -not [WechatExport.LocalFiles]::IsLocalSyncRoot($current.FullName)) {
                throw '来源路径经过链接或联接'
            }
        }
        $current = $current.Parent
    }
    @{
        root = $parent
        index = $index.FullName
        archive = $db.FullName
        binding = Get-ExportDigest ($Account + [char]0 + $storage)
        verbatim = Get-ExportDigest ($Account + [char]0 + '\\?\' + $storage)
        # Rust's unlimited u64::MAX is larger than a .NET FileStream length.
        limit = [long][Math]::Min([uint64]::Parse([string]$cfg.max_file_bytes), [uint64][long]::MaxValue)
    }
}

function Get-MessageSource($Message) {
    if (-not $Message.id.StartsWith('db:', [StringComparison]::Ordinal)) { return }
    if ($null -eq $script:sourceContext) {
        try { $script:sourceContext = Get-ExportSource }
        catch { $script:sourceContext = @{} }
    }
    $context = $script:sourceContext
    if (-not $context.index) { return }
    # All leaves of one card refer to the same already selected outer XML.
    if ([object]::ReferenceEquals($script:sourceMessage, $Message)) { return $context }
    $rows = [WechatExport.LocalFiles]::Records($context.index, $context.binding, $context.verbatim, $ConversationId, $Message.id)
    if (-not $rows.Count) {
        $rows = [WechatExport.LocalFiles]::RangeRecord($context.archive, $context.index, $context.binding,
            $context.verbatim, $Account, $ConversationId, $Message.id)
    }
    if (-not $rows.Count) { return }
    foreach ($row in $rows) {
        $source = ConvertFrom-Json -InputObject $row
        if ($source.account_id -cne $Account -or $source.conversation_id -cne $ConversationId -or
            $source.id -cne $Message.id -or $source.timestamp_ms -ne $Message.timestamp_ms -or
            $source.kind -cne $Message.kind -or -not [string]::Equals($source.text, $Message.text, [StringComparison]::Ordinal)) { return }
    }
    $script:sourceMessage = $Message
    $context
}

function Get-LocalAttachmentDirectory([string]$Root, [string[]]$Parts) {
    $dir = [IO.DirectoryInfo]::new($Root)
    foreach ($part in $Parts) {
        $dir = [IO.DirectoryInfo]::new([IO.Path]::Combine($dir.FullName, $part))
        if (-not $dir.Exists) { return }
        if ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw '来源路径经过链接或联接' }
        if ([int]$dir.Attributes -band 0x441000) { throw '来源目录未完整保存在本机' }
    }
    $dir
}

function Get-LocalCandidates($Context, $Message, $Item, [string]$Md5, [long]$Size, [string]$Extension) {
    if ($Size -gt $Context.limit) { throw '原件超过当前来源的读取上限' }
    if ($null -eq $Message.timestamp_ms) { throw '缺少外层消息时间，无法确定来源月份' }
    $month = [DateTimeOffset]::FromUnixTimeMilliseconds($Message.timestamp_ms).ToOffset([TimeSpan]::FromHours(8)).ToString('yyyy-MM')
    if ($Item.data_type -in '3','4') {
        # Unlike a file sent as an attachment these have no reliable basename.
        # Probe only digest/hex identifiers, then verify both size and digest.
        # A thumbnail, an arbitrary file from the month or an XML locator is
        # never an acceptable substitute. Do not open any voice database.
        $video = $Item.data_type -eq '4'
        $folder = if ($video) { 'Video' } else { 'Voice' }
        $dirs = @(
            Get-LocalAttachmentDirectory $Context.root @('msg','attach',(Get-ExportDigest $ConversationId MD5),$month,$folder)
            if ($video) { Get-LocalAttachmentDirectory $Context.root @('msg','video',$month) }
        )
        $ids = @($Md5)
        if ($Item.data_id -match '^[0-9a-f]{32}\z' -and $Item.data_id -ine $Md5) { $ids += $Item.data_id }
        $extensions = if ($video) { @('mp4','mov','dat') } else { @('silk','amr','dat') }
        if ($Extension -match '^[a-z0-9]{1,8}\z' -and $Extension -notin $extensions) { $extensions += $Extension }
        foreach ($dir in $dirs) {
            foreach ($id in $ids) {
                foreach ($ext in $extensions) {
                    $file = [IO.FileInfo]::new([IO.Path]::Combine($dir.FullName, "$id.$ext"))
                    if ($file.Exists) { $file }
                }
            }
        }
        return
    }
    if ($Item.kind -eq 'image') {
        # Only unchanged, already readable bytes can match the full digest.
        # Never use _t.dat, decrypt a DAT or request a download.
        $dir = Get-LocalAttachmentDirectory $Context.root @('msg','attach',(Get-ExportDigest $ConversationId MD5),$month,'Img')
        if (-not $dir) { return }
        foreach ($leaf in @("$($Md5)_h.dat", "$Md5.dat")) {
            $file = [IO.FileInfo]::new([IO.Path]::Combine($dir.FullName, $leaf))
            if ($file.Exists) { $file }
        }
        return
    }
    # Consider only the supplied basename and explicit numbered duplicates in
    # this month. No recursive search, fuzzy matching or first-file fallback.
    $dir = Get-LocalAttachmentDirectory $Context.root @('msg','file',$month)
    if (-not $dir) { return }
    $stem = [IO.Path]::GetFileNameWithoutExtension($Item.name)
    $suffix = [IO.Path]::GetExtension($Item.name)
    $extensions = @($suffix)
    if (-not $suffix -and $Extension -match '^[a-z0-9]{1,16}$') { $extensions += ".$Extension" }
    foreach ($ext in $extensions) {
        $pattern = '^' + [regex]::Escape($stem) + '(?: ?\([0-9]+\))?' + [regex]::Escape($ext) + '\z'
        foreach ($file in $dir.EnumerateFiles($stem + '*' + $ext)) {
            if ($file.Name -match $pattern) { $file }
        }
    }
}

function Get-AttachmentExtension([IO.Stream]$Stream, [string]$Extension, [string]$Kind) {
    $Stream.Position = 0
    $head = [byte[]]::new(16)
    $n = [int][Math]::Min(16L,$Stream.Length)
    $Stream.ReadExactly($head, 0, $n)
    $hex = [Convert]::ToHexString($head, 0, $n)
    if ($Kind -eq 'image') {
        if ($hex.StartsWith('FFD8FF') -and $Stream.Length -ge 16) { return '.jpg' }
        if ($hex -eq '89504E470D0A1A0A0000000D49484452' -and $Stream.Length -ge 57) { return '.png' }
        if ($hex -match '^474946383[79]61' -and $Stream.Length -ge 14) { return '.gif' }
        if ($hex.StartsWith('424D') -and $Stream.Length -ge 26) { return '.bmp' }
        if ($hex -match '^52494646.{8}57454250565038' -and $Stream.Length -ge 20) { return '.webp' }
        return
    }
    # Only identify the container. This does not test codec support or playback.
    if ($Kind -eq 'audio') {
        if ($hex -match '^52494646.{8}57415645' -and $Stream.Length -ge 44) { return '.wav' }
        if ($hex -match '^(494433|FF[FE][AB32])' -and $Stream.Length -ge 10) { return '.mp3' }
        if ($hex -match '^(02)?232153494C4B5F5633') { return '.silk' }
        if ($hex -match '^2321414D52') { return '.amr' }
        if ($hex -match '^4F676753') { return '.ogg' }
        if ($hex -match '^664C6143') { return '.flac' }
        if ($hex -match '^.{8}66747970') { return '.m4a' }
        if ($hex -match '^FFF[19]') { return '.aac' }
        return
    }
    if ($Kind -eq 'video') {
        if ($hex -match '^.{8}6674797071742020') { return '.mov' }
        if ($hex -match '^.{8}66747970') { return '.mp4' }
        if ($hex -match '^52494646.{8}415649204C495354') { return '.avi' }
        if ($hex -match '^1A45DFA3') { return $(if ($Extension -eq 'webm') { '.webm' } else { '.mkv' }) }
        return
    }
    if ($Extension -eq 'pdf') {
        if (-not $hex.StartsWith('255044462D')) { return }
        $tail = [byte[]]::new([Math]::Min(1024L, $Stream.Length))
        $Stream.Position = $Stream.Length - $tail.Length
        $Stream.ReadExactly($tail, 0, $tail.Length)
        if (-not [Text.Encoding]::ASCII.GetString($tail).Contains('%%EOF')) { return }
    } elseif ($Extension -eq 'docx') {
        $Stream.Position = 0
        try {
            $zip = [IO.Compression.ZipArchive]::new($Stream, [IO.Compression.ZipArchiveMode]::Read, $true)
            try {
                if (-not $zip.GetEntry('[Content_Types].xml').Length -or -not $zip.GetEntry('word/document.xml').Length) { return }
            } finally { $zip.Dispose() }
        } catch { return }
    } elseif ($Extension -eq 'doc' -and $hex -notmatch '^7B5C727466') {
        # Excel and PowerPoint can also have a compound-file header. Look for
        # the WordDocument stream name in an aligned CFB directory entry.
        if (-not $hex.StartsWith('D0CF11E0A1B11AE1') -or -not [WechatExport.LocalFiles]::HasWordStream($Stream)) { return }
    }
    if ($Extension -match '^(docx?|pdf|xlsx?|pptx?|txt|md|rtf|csv|zip|7z|rar|png|jpe?g|gif|bmp|webp|mp4|mov|m4a|mp3|wav|silk|amr)$') {
        return '.' + $Extension.ToLowerInvariant()
    }
    '.bin'
}

function Resolve-ExportAttachment($Message, $Metadata, $Media, [string]$Path = '', [string]$Number = '', $DirectRef = $null, [switch]$Thumbnail) {
    $nested = [bool]$Path
    $kind = switch ($Metadata.data_type) {
        '2' { 'image' }; '3' { 'audio' }; '4' { 'video' }; default { 'file' }
    }
    $item = [pscustomobject]@{
        message_id = $Message.id
        nested_path = $Path
        forward_entry = $Number
        data_type = $Metadata.data_type
        data_id = $Metadata.data_id
        id = $DirectRef.id
        kind = $kind
        name = $Metadata.name
        path = $null
        quality = 'missing'
        quality_label = '缺失'
        readable_is_derivative = $false
        mime_type = $null
        source = $null
        size_bytes = $null
        sha256 = $null
        md5 = $null
        unavailable_reason = $null
    }
    $digest = ([string]$Metadata.md5).Trim().ToLowerInvariant()
    $size = 0L
    $declared = ([string]$Metadata.size_bytes).Trim()
    $extension = ([string]$Metadata.extension).Trim().TrimStart('.')
    $leaf = [string]$item.name
    if ($Metadata.conflicting_metadata) {
        $item.unavailable_reason = '文件名、摘要或大小字段重复或冲突'
    } elseif ($leaf -and ($leaf -match '[\\/:*?"<>|\x00-\x1f]|[. ]\z|^(con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³]) *(?:\.|$)' -or $leaf.Length -gt 255)) {
        $item.unavailable_reason = '附件文件名含路径或非法字符'
    } elseif ($digest -and $digest -notmatch '^[a-f0-9]{32}$') {
        $item.unavailable_reason = '原件摘要格式无效'
    } elseif ($declared -and ($declared -notmatch '^[0-9]+$' -or -not [long]::TryParse($declared,[ref]$size) -or $size -le 0)) {
        $item.unavailable_reason = '原件大小无效'
    } elseif ($digest -and $digest -eq $Metadata.thumb_md5) {
        $item.unavailable_reason = '原件摘要与缩略图摘要相同，无法区分'
    }
    if ($item.unavailable_reason) { return $item }
    $suffix = [IO.Path]::GetExtension($leaf).TrimStart('.')
    if (-not $extension) { $extension = $suffix }
    if ($kind -eq 'file' -and $suffix -and $extension -ine $suffix) {
        $item.unavailable_reason = '文件名与声明格式不一致'
        return $item
    }
    if ($kind -eq 'file') {
        if ($extension -match '^(mp3|wav|silk|amr|m4a|aac|ogg|flac)\z') { $kind = 'audio' }
        elseif ($extension -match '^(mp4|mov|avi|webm|mkv)\z') { $kind = 'video' }
        $item.kind = $kind
    }

    if ($isSnapshot) {
        # A transient message id may equal an unrelated archive id. Never
        # consult the archive, month folders or the local source for a snapshot.
        return Resolve-SnapshotAttachment $item $DirectRef $extension $digest $size
    }
    # A registered, single outer attachment already has a direct association.
    # For shared month folders and for every inner item insist on both fields.
    $complete = $digest -and $size -gt 0
    $reason = if (-not $digest) { '没有原件完整摘要，不能仅凭名称匹配' }
              elseif (-not $size) { '没有原件大小，无法核对完整性' }
              else { '本地未找到与该条目对应的原件，可能未下载或已清理' }
    if ($Metadata.data_type -in '3','4' -and -not $Message.media.Count -and -not $complete) {
        $item.unavailable_reason = "归档未关联可读取的音视频，无法确认是否已下载。$reason"
        return $item
    }
    if (-not $DirectRef -and -not $complete -and ($nested -or $Message.media.Count -ne 1)) {
        $item.unavailable_reason = $reason
        return $item
    }
    Initialize-LocalReader
    $match = $null
    try {
        foreach ($origin in @('archive','local')) {
            if ($origin -eq 'archive') {
                $refs = if ($DirectRef) { $DirectRef } else { $Message.media }
                $candidates = @(foreach ($ref in $refs) {
                    $row = $Media[$ref.id]
                    if (-not $row.path -or $row.media.quality -eq 'missing') {
                        $reason = if ($row.media.unavailable_reason) { $row.media.unavailable_reason }
                            elseif ($ref.unavailable_reason) { $ref.unavailable_reason }
                            else { '未找到归档附件，可能尚未下载' }
                        continue
                    }
                    if ($Thumbnail -and $row.media.quality -ne 'thumbnail') { continue }
                    if (-not $DirectRef -and -not $Thumbnail -and ($row.media.quality -eq 'thumbnail' -or $row.container.readable_is_derivative)) {
                        $reason = '仅有缩略图、派生图或不可用附件，不能作为原件'
                        continue
                    }
                    if (-not $DirectRef -and -not $complete -and $kind -eq 'file' -and
                        $row.media.mime_type -like 'image/*' -and $extension -notmatch '^(png|jpe?g|gif|bmp|webp)\z') {
                        $reason = '仅有关联图片，无法核对普通文件原件'
                        continue
                    }
                    $file = Get-LocalMediaFile $row.path
                    if (-not $file) { $reason = '已登记的本地附件文件缺失'; continue }
                    if (-not $DirectRef -and $file.Name -notmatch '^[a-f0-9]{64}$' -and -not $complete) { continue }
                    @{ file=$file; id=$ref.id; row=$row }
                })
            } else {
                if ($Thumbnail -or -not $complete -or ($Metadata.data_type -notin '2','3','4' -and -not $leaf)) { break }
                try { $context = Get-MessageSource $Message } catch { $context = $null }
                if (-not $context) {
                    if (-not $Message.media.Count) { $reason = '没有与所选账号、会话及消息一致的来源记录，未读取本地原件' }
                    break
                }
                try {
                    $candidates = @(foreach ($file in (Get-LocalCandidates $context $Message $item $digest $size $extension)) {
                        @{ file=$file; id=$null }
                    })
                } catch {
                    $reason = if ($_.Exception.Message -match '^原件超过|^来源路径经过|^缺少外层') { $_.Exception.Message }
                              else { '无法安全检查本地原件目录' }
                    break
                }
            }
            foreach ($candidate in $candidates) {
                $file = $candidate.file
                if ([int]$file.Attributes -band 0x441000) { $reason = '本机没有完整附件，未请求下载'; continue }
                if ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) { $reason = '附件路径经过链接或联接'; continue }
                if ($size -and $file.Length -ne $size) { $reason = '文件大小与消息记录不一致'; continue }
                try {
                    $stream = if ($origin -ceq 'local' -and $kind -ceq 'file' -and -not $DirectRef -and
                        $complete -and $size -gt 0 -and $digest -match '^[0-9a-f]{32}\z' -and $file.Name -ceq $item.name) {
                        [WechatExport.LocalFiles]::OpenMonthly($file.FullName,(Get-ExportDigest $ConversationId MD5))
                    } else { [WechatExport.LocalFiles]::Open($file.FullName) }
                }
                catch { $reason = '附件文件不可读取或存在不安全链接'; continue }
                try {
                    if ($stream.Length -eq 0 -or ($size -and $stream.Length -ne $size)) { $reason = '文件大小与消息记录不一致'; continue }
                    $md5 = if (-not $DirectRef) {
                        [Convert]::ToHexString([Security.Cryptography.MD5]::HashData($stream)).ToLowerInvariant()
                    }
                    if ($digest -and $md5 -cne $digest) { $reason = '原件摘要与消息记录不一致'; continue }
                    $ext = Get-AttachmentExtension $stream $extension $kind
                    if (-not $ext -and $DirectRef) { $ext = '.bin' }
                    if (-not $ext) { $reason = '文件内容与声明的格式不符'; continue }
                    # Direct references point at a single content-addressed blob.
                    # The copy is hashed against its name below. Avoid two extra
                    # full reads for each image with no XML digest to compare.
                    $hashed = $origin -eq 'archive' -and $file.Name -match '^[a-f0-9]{64}\z'
                    $sha = if ($DirectRef -and $hashed) { $file.Name.ToLowerInvariant() } else {
                        $stream.Position = 0
                        [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream)).ToLowerInvariant()
                    }
                    if ($hashed -and $sha -ine $file.Name) {
                        throw '附件与归档内容摘要不一致，导出已停止'
                    }
                    if ($match) {
                        if ($match.sha -cne $sha) {
                            $item.unavailable_reason = '多个候选符合消息摘要及大小，但完整内容不同'
                            return $item
                        }
                        continue
                    }
                    $match = @{ stream=$stream; sha=$sha; md5=$md5; ext=$ext; id=$candidate.id; source=$origin
                        row=$candidate.row; hashed=$hashed }
                    $stream = $null
                } finally { if ($stream) { $stream.Dispose() } }
            }
            if ($match) { break }
        }
        if (-not $match) { $item.unavailable_reason = $reason; return $item }
        $name = Get-NextAttachmentName $match.ext
        if ((Copy-ExportStream $match.stream $name) -cne $match.sha) { throw '导出副本与原件摘要不一致' }
        $item.id = $match.id
        $item.path = "附件/$name"
        $item.source = $match.source
        $item.size_bytes = $match.stream.Length
        $item.md5 = $match.md5
        $item.sha256 = $match.sha
        $item.mime_type = $match.row.media.mime_type
        $item.readable_is_derivative = [bool]$match.row.container.readable_is_derivative
        $item.quality = if ($match.source -eq 'local') { 'original' }
            elseif ($match.row.media.quality -eq 'thumbnail') { 'thumbnail' }
            elseif ($match.row.media.quality -ne 'original' -or $item.readable_is_derivative -or
                ($match.ext -eq '.bin' -and $kind -ne 'file')) { 'unverified' }
            elseif ($complete -or ($DirectRef -and $match.hashed)) { 'original' }
            else { 'unverified' }
        $item.quality_label = switch ($item.quality) {
            'original' { if ($kind -eq 'image') { '已证原图' } else { '已核对原件' } }
            'thumbnail' { '缩略图，非原件' }
            default { if ($kind -eq 'image') { '原图质量待证' } else { '仅核对归档副本，原件未确认' } }
        }
        if ($item.readable_is_derivative) { $item.quality_label = "派生图，非原件，$($item.quality_label)" }
        if ($match.ext -eq '.bin') { $item.quality_label += '，格式未识别' }
        return $item
    } finally { if ($match) { $match.stream.Dispose() } }
}

function Resolve-DirectMedia($Message, $Media) {
    foreach ($ref in $Message.media) {
        $row = $Media[$ref.id]
        $mime = if ($row.media.mime_type) { $row.media.mime_type } elseif ($ref.mime_type) { $ref.mime_type } else { $row.source.mime_type }
        $type = if ($Message.kind -eq 'image' -or $mime -like 'image/*') { '2' }
            elseif ($mime -like 'audio/*') { '3' } elseif ($mime -like 'video/*') { '4' } else { '8' }
        Resolve-ExportAttachment $Message @{data_type=$type} $Media -DirectRef $ref
    }
    if ($Message.kind -eq 'image' -and -not $Message.media.Count) {
        $missing = Resolve-ExportAttachment $Message @{data_type='2'} $Media
        if (-not $isSnapshot) { $missing.unavailable_reason = '归档未关联可读取的图片' }
        $missing
    }
}

function Resolve-ForwardAttachments($Message, $Forward, $Media) {
    foreach ($entry in $Forward.records) {
        if ($entry.forwarded) {
            Resolve-ForwardAttachments $Message $entry.forwarded $Media
        } elseif ($entry.data_type -in @('2','3','4','8')) {
            $metadata = @{
                name = if ($entry.title) { $entry.title } elseif ($entry.data_type -eq '8') { $entry.description }
                data_type = $entry.data_type; data_id = $entry.data_id
                extension = $entry.format; size_bytes = $entry.size_bytes; md5 = $entry.full_md5
                conflicting_metadata = $entry.conflicting_metadata; thumb_md5 = $entry.thumb_md5
            }
            $entry.attachment = Resolve-ExportAttachment $Message $metadata $Media $entry.nested_path $entry.forward_entry
            # A thumbnail needs its own independent binding to this exact leaf.
            # Never assign the first registered preview to a card by position.
            if (-not $isSnapshot -and -not $entry.attachment.path -and $entry.kind -eq 'image' -and $Message.media.Count -and
                $entry.thumb_md5 -and $entry.thumb_size_bytes -and $entry.thumb_md5 -ine $entry.full_md5) {
                $metadata.md5 = $entry.thumb_md5
                $metadata.size_bytes = $entry.thumb_size_bytes
                $metadata.thumb_md5 = $null
                $thumb = Resolve-ExportAttachment $Message $metadata $Media $entry.nested_path $entry.forward_entry -Thumbnail
                if ($thumb.path) {
                    $thumb.unavailable_reason = "仅有缩略图。$($entry.attachment.unavailable_reason)"
                    $entry.attachment = $thumb
                }
            }
            $entry.unavailable_reason = $entry.attachment.unavailable_reason
            $entry.attachment
        }
    }
}
