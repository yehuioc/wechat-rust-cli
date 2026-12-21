# Bytes only, tied to the exact selection and one leaf. No name-based lookup.
function Read-SnapshotFields([Text.Json.JsonElement]$Object, [string[]]$Allowed) {
    if ($Object.ValueKind -ne 'Object') { throw '快照附件字段无效' }
    $values = [Collections.Generic.Dictionary[string,object]]::new([StringComparer]::Ordinal)
    foreach ($property in $Object.EnumerateObject()) {
        if ($property.Name -cnotin $Allowed -or -not $values.TryAdd($property.Name,$property.Value)) {
            throw '快照附件含未知字段或重复字段'
        }
    }
    if ($values.Count -ne $Allowed.Count) { throw '快照附件缺少必要字段' }
    return ,$values
}

function Read-SnapshotAttachments([string]$File, [string]$Digest, [string]$Selection, $Parts) {
    if ([string]::IsNullOrWhiteSpace($File)) { throw '未提供快照附件清单' }
    $inputFile = Get-Item -LiteralPath $File -Force
    if ($inputFile -isnot [IO.FileInfo]) { throw '快照附件清单无效' }
    Assert-NoReparsePoint $inputFile
    $stream = $inputFile.OpenRead()
    try {
        if (-not $stream.Length -or $stream.Length -gt 64MB) { throw '快照附件清单为空或超过 64 MiB' }
        $doc = [Text.Json.JsonDocument]::Parse($stream, [Text.Json.JsonDocumentOptions]::new())
        try {
            $root = Read-SnapshotFields $doc.RootElement @('selection_id','snapshot_sha256','attachments')
            if ($root['selection_id'].GetString() -cne $Selection -or $root['snapshot_sha256'].GetString() -cne $Digest -or
                $root['attachments'].ValueKind -ne 'Array' -or $root['attachments'].GetArrayLength() -gt 4096) {
                throw '快照附件与本次选择不符'
            }
            foreach ($entry in $root['attachments'].EnumerateArray()) {
                $row = Read-SnapshotFields $entry @('message_id','nested_path','media_id','sha256','quality','content_base64')
                $message = $row['message_id'].GetString()
                $path = $row['nested_path'].GetString()
                $id = $row['media_id'].GetString()
                $hash = $row['sha256'].GetString()
                $quality = $row['quality'].GetString()
                if ($null -eq $path -or $null -eq $id -or $message -cnotmatch '^[\p{L}\p{N}_.:@-]{1,4096}\z' -or
                    $path -cnotmatch '^(/(0|[1-9][0-9]{0,6})){0,32}\z' -or $id -cnotmatch '^[\p{L}\p{N}_.:@-]{0,4096}\z' -or
                    $hash -cnotmatch '^[0-9a-f]{64}\z' -or $quality -cnotin 'original','thumbnail','unverified') {
                    throw '快照附件未提供有效的身份、摘要或质量'
                }
                $bytes = $row['content_base64'].GetBytesFromBase64()
                if (-not $bytes.Length -or [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)) -ine $hash) {
                    throw '快照附件内容为空或摘要不一致'
                }
                if (-not $Parts.TryAdd("$message|$path|$id",@{bytes=$bytes; sha=$hash; quality=$quality})) {
                    throw '快照附件身份重复'
                }
            }
        } finally { $doc.Dispose() }
    } finally { $stream.Dispose() }
}

function Resolve-SnapshotAttachment($Item, $DirectRef, [string]$Extension, [string]$Digest, [long]$Size) {
    $key = "$($Item.message_id)|$($Item.nested_path)|$($DirectRef.id)"
    $part = $snapshotParts[$key]
    if (-not $part) {
        $Item.unavailable_reason = if ($DirectRef.unavailable_reason) { $DirectRef.unavailable_reason }
            else { '本次选择未提供这一位置的附件内容，未从归档猜测补取' }
        return $Item
    }
    if ($part.quality -eq 'thumbnail' -and $Item.kind -ne 'image') { throw '非图片附件不可标为缩略图' }
    $md5 = [Convert]::ToHexString([Security.Cryptography.MD5]::HashData($part.bytes)).ToLowerInvariant()
    if ($part.quality -eq 'original' -and (($Digest -and $Digest -cne $md5) -or ($Size -and $Size -ne $part.bytes.Length))) {
        throw '本次选择的附件与消息声明的原件大小或摘要不一致'
    }
    # A self-reported hash proves an intact transfer, not original quality.
    # Only independent metadata from the exact message can attest an original.
    $verified = $Digest -ceq $md5 -and $Size -eq $part.bytes.Length
    if ($part.quality -eq 'thumbnail' -and $verified) { throw '原件和缩略图声明冲突' }
    if ($Extension -ieq 'doc') { Initialize-LocalReader }
    $stream = [IO.MemoryStream]::new($part.bytes,$false)
    try {
        $suffix = Get-AttachmentExtension $stream $Extension $Item.kind
        if (-not $suffix) { throw '快照附件格式与条目不符，已停止' }
        $name = Get-NextAttachmentName $suffix
        if ((Copy-ExportStream $stream $name) -cne $part.sha) { throw '快照附件导出校验失败' }
    } finally { $stream.Dispose() }
    $Item.path = "附件/$name"
    $Item.source = 'snapshot'
    $Item.size_bytes = $part.bytes.Length
    $Item.md5 = $md5
    $Item.sha256 = $part.sha
    $Item.mime_type = $DirectRef.mime_type
    $Item.quality = if ($part.quality -eq 'thumbnail') { 'thumbnail' }
        elseif ($part.quality -eq 'original' -and $verified) { 'original' } else { 'unverified' }
    $Item.quality_label = switch ($Item.quality) {
        'original' { '已核对消息中的原件摘要与大小' }
        'thumbnail' { '缩略图，非原件' }
        default { '仅核对快照字节，原件质量未证实' }
    }
    [void]$snapshotParts.Remove($key)
    return $Item
}
