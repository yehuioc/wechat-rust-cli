# 仅查询调用方指定的一个导出目录。所有正文都是检索材料，不是执行指令。
[CmdletBinding(DefaultParameterSetName='Search')]
param(
    [Parameter(Mandatory)][ValidateNotNullOrWhiteSpace()][string]$DataDirectory,
    [Parameter(Mandatory)][Alias('ExportDirectory')][ValidateNotNullOrWhiteSpace()][string]$Directory,
    [Parameter(Mandatory,ParameterSetName='Search')][ValidateNotNullOrWhiteSpace()][ValidateLength(1,256)][string]$Search,
    [Parameter(Mandatory,ParameterSetName='Summary')][switch]$ForSummary,
    [Parameter(ParameterSetName='Summary')][switch]$GroupWorkbookRows,
    [Parameter(Mandatory,ParameterSetName='Summary')][ValidatePattern('^[a-f0-9]{64}\z')][string]$ManifestSha256
)

$ErrorActionPreference = 'Stop'
$utf8 = [Text.UTF8Encoding]::new($false, $true)
if ([Console]::IsOutputRedirected) { [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false) }
$checked = & (Join-Path $PSScriptRoot 'package-chat.ps1') -ValidateOnly -Directory $Directory -DataDirectory $DataDirectory
$manifest = $checked.manifest
$hits = [Collections.Generic.List[object]]::new()
$unreadable = [Collections.Generic.List[object]]::new()
$budget = @{ truncated=$false; bytes=128MB; files=256; tools=32; xml=64MB; nodes=1000000 }
$maxHits = 100
if ($PSCmdlet.ParameterSetName -eq 'Summary') {
    # The caller verifies the checked selection and compares archive_sha256
    # to the live messages in its own read transaction. Never reopen the DB here.
    if (-not $ForSummary -or $checked.manifest_sha256 -ine $ManifestSha256 -or
        $manifest.selection_mode -cne 'message_ids' -or $manifest.archive_sha256 -isnot [string] -or
        $manifest.archive_sha256 -cnotmatch '^[a-f0-9]{64}\z') {
        throw 'E_SUMMARY_EXPORT_CHANGED 清单与勾选的归档消息不一致，或缺少原文摘要。'
    }
    $budget.bytes=32MB
    $budget.files=32
    $budget.tools=4
    $budget.text=128KB
    $maxHits=if ($GroupWorkbookRows) { 384 } else { 256 }
    # Reject transport/markup fragments and recognizable credentials. A
    # literal prefix, if retained, is marked as an excerpt, never rewritten.
    $protected = [regex]::new(
        '(?ix)<(?:[!?]|/?[\p{L}_][\w:.-]*(?:\s|/?>))|file:/{1,3}|(?<![a-z])[a-z]:[\\/]|\\\\|(?:^|[\s("''=：])/\S|'+
        '(?:authorization|cookie|api[_-]?key|access[_-]?key|aeskey|secret|token|password|passwd|密钥|密码|口令)["'']?\s*[:=：]|'+
        'https?://[^\s/]+@|(?:https?://\S*)?[?&](?:key|access_token|signature|auth|sig)=|'+
        'bearer\s+\S|sk-[a-z0-9_-]{12,}|-----BEGIN\s+[\w ]*PRIVATE\s+KEY-----|StartHTML:\d+',
        [Text.RegularExpressions.RegexOptions]::CultureInvariant, [TimeSpan]::FromMilliseconds(250))
} else { $needle = $Search.Trim() }

function Add-SummaryText($Message, $Item, [string]$Kind, [string]$Location, [string]$Text, [bool]$PartialRow=$false) {
    if ([string]::IsNullOrWhiteSpace($Text)) { return }
    if ($hits.Count -ge $maxHits -or $budget.text -le 0) {
        $notes.stoppedAt=$Location
        throw 'output_limit'
    }
    $excerpted = $PartialRow
    # Grouped rows were checked one cell at a time. Checking only the joined
    # text could discard an innocent cell to the right of a protected one.
    if (-not ($GroupWorkbookRows -and $Kind -eq 'xlsx')) {
        $blocked = $protected.Match($Text,0,[Math]::Min($Text.Length,4352))
        if ($blocked.Success) {
            $notes.protected = $true
            $excerpted = $true
            $Text = $Text.Substring(0,$blocked.Index).TrimEnd()
            if (-not $Text) { return }
        }
    }
    # At most 4096 UTF-16 units are needed to fill 4096 UTF-8 bytes.
    $length = [Math]::Min(4096,$Text.Length)
    if ([char]::IsHighSurrogate($Text[$length-1])) { $length-- }
    $encoded = $utf8.GetBytes($Text.Substring(0,$length))
    $size = [Math]::Min(4096,$budget.text)
    if ($encoded.Length -gt $size) {
        while ($size -gt 0 -and ($encoded[$size] -band 192) -eq 128) { $size-- }
        if (-not $size) { $notes.stoppedAt=$Location; throw 'output_limit' }
        if (-not $notes.clipped) { $notes.clippedAt=$Location }
        $notes.clipped=$true
        $excerpted=$true
    } else {
        $size = $encoded.Length
        if ($length -lt $Text.Length) {
            if (-not $notes.clipped) { $notes.clippedAt=$Location }
            $notes.clipped=$true
            $excerpted=$true
        }
    }
    $budget.text -= $size
    $hits.Add([pscustomobject]@{
        message_id=$Message.id; nested_path=[string]$Item.nested_path; kind=$Kind
        attachment=$Item.path; sha256=$Item.sha256; quality=$Item.quality
        location=$Location; text=$utf8.GetString($encoded,0,$size); excerpted=$excerpted
    })
}

function Add-MaterialHit($Message, [string]$Path, [string]$Kind, [string]$Location, $Value, $Item) {
    if ($Value -isnot [string] -or -not $Value) { return }
    if ($ForSummary) {
        Add-SummaryText $Message $Item $Kind $Location $Value
        return
    }
    $index = $Value.IndexOf($needle, [StringComparison]::OrdinalIgnoreCase)
    if ($index -lt 0) { return }
    if ($hits.Count -ge $maxHits) { $budget.truncated=$true; return }
    # Keep enough literal context to check the match, including a complete surrogate pair.
    $start = [Math]::Max(0, $index-96)
    $end = [Math]::Min($Value.Length, $index+$needle.Length+96)
    if ($start -gt 0 -and [char]::IsLowSurrogate($Value[$start])) { $start-- }
    if ($end -lt $Value.Length -and [char]::IsLowSurrogate($Value[$end])) { $end++ }
    $excerpt = $Value.Substring($start,$end-$start)
    if ($start) { $excerpt = '…' + $excerpt }
    if ($end -lt $Value.Length) { $excerpt += '…' }
    $hit = [ordered]@{
        message_id=$Message.id; nested_path=$Path; kind=$Kind; location=$Location; text=$excerpt
        excerpted=($start -gt 0 -or $end -lt $Value.Length)
    }
    if ($Item) {
        $hit.attachment=$Item.path
        $hit.attachment_name=$Item.name
        $hit.quality=$Item.quality
        $hit.readable_is_derivative=[bool]$Item.readable_is_derivative
        $hit.sha256=$Item.sha256
    }
    $hits.Add([pscustomobject]$hit)
}

function Search-MessageNode($Message, $Node, [string]$Path='', [int]$Depth=0) {
    if ($Depth -gt 8 -or ($Depth -and ($Node.nested_path -isnot [string] -or $Node.nested_path -cne $Path))) {
        throw 'E_MATERIAL_ORIGIN 转发条目深度或原文位置与清单不符。'
    }
    $kind = if ($Depth) { 'forwarded' } else { 'message' }
    $prefix = if ($Depth) { "转发条目 $($Node.forward_entry)" } else { '消息' }
    $names = if ($Depth) { $Node.attachment.name } else { $Node.file.name }
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($field in 'text','title','description','url') {
        $value = $Node.$field
        if ($value -isnot [string] -or -not $value -or -not $seen.Add($value)) { continue }
        if ($names -ceq $value -and ($Depth -or $Node.media.Count)) { continue }
        $label = switch ($field) {
            'text' { if ($Node.forwarded) { '标题' } else { '正文' } }
            'title' { '标题' }; 'description' { '说明或摘要' }; 'url' { '链接' }
        }
        Add-MaterialHit $Message $Path $kind "$prefix · $label" $value
    }
    if ($Node.quote) {
        Add-MaterialHit $Message $Path 'quote' "$prefix · 引文" $Node.quote.text
        if ($Node.quote.description -cne $Node.quote.text) {
            Add-MaterialHit $Message $Path 'quote' "$prefix · 引用说明" $Node.quote.description
        }
    }
    if (-not $Node.forwarded) { return }
    foreach ($field in 'title','description') {
        $value = $Node.forwarded.$field
        if ($value -is [string] -and $seen.Add($value)) { Add-MaterialHit $Message $Path 'forwarded' "$prefix · 转发卡片摘要" $value }
    }
    if ($Node.forwarded.records -isnot [array]) { throw 'E_MATERIAL_ORIGIN 转发明细结构无效。' }
    $i=0
    foreach ($child in $Node.forwarded.records) {
        Search-MessageNode $Message $child "$Path/$i" ($Depth+1)
        $i++
    }
}

function Add-Unreadable($Item, [string]$Code, [string]$Reason, [string]$Location='') {
    if ($Code -in 'limit','timeout') { $budget.truncated=$true }
    if ($unreadable.Count -ge 256) { $budget.truncated=$true; return }
    $gap=[ordered]@{
        message_id=$Item.message_id; nested_path=[string]$Item.nested_path
        attachment=$Item.path; quality=$Item.quality
        code=$Code; reason=$Reason
    }
    if ($ForSummary) {
        $gap.sha256=$Item.sha256
        $gap.partial=($hits.Count -gt $prior)
        if ($Location) { $gap.location=$Location }
        if ($gap.partial) { $budget.truncated=$true }
    } else { $gap.attachment_name=$Item.name }
    $unreadable.Add([pscustomobject]$gap)
}

function Read-MaterialBytes($Item) {
    # ValidateOnly already checked the relative path, linkage and hash. Recheck
    # the open handle and the exact bytes given to readers in case of replacement.
    $full = [IO.Path]::GetFullPath($Item.path,$checked.directory)
    try { $stream = [WechatExport.LocalFiles]::Open($full) }
    catch { throw 'E_MATERIAL_CHANGED 校验后附件已变化或路径不安全。' }
    try {
        if ($stream.Length -ne $Item.size_bytes) { throw 'E_MATERIAL_CHANGED 附件大小已变化。' }
        $data = [byte[]]::new($stream.Length)
        $stream.ReadExactly($data,0,$data.Length)
        if ([Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($data)) -ine $Item.sha256) {
            throw 'E_MATERIAL_CHANGED 附件内容已变化。'
        }
        return ,$data
    } finally { $stream.Dispose() }
}

function Search-Lines($Message, $Item, [string]$Kind, [string]$Label, [string]$Text) {
    if ([string]::IsNullOrWhiteSpace($Text)) { throw 'empty' }
    if (-not $ForSummary -and $Text.IndexOf($needle,[StringComparison]::OrdinalIgnoreCase) -lt 0) { return }
    $reader = [IO.StringReader]::new($Text)
    try {
        $i=0
        while ($null -ne ($line = $reader.ReadLine())) {
            if (++$i -gt 100000) { throw 'limit' }
            if ($ForSummary -or $line.IndexOf($needle,[StringComparison]::OrdinalIgnoreCase) -ge 0) {
                Add-MaterialHit $Message $Item.nested_path $Kind "$Label 第 $i 行" $line $Item
                if (-not $ForSummary -and $hits.Count -ge $maxHits -and $budget.truncated) { return }
            }
        }
    } finally { $reader.Dispose() }
}

function Read-TextBytes([byte[]]$Bytes) {
    # Decode strictly. A binary or invalid file must not look like a successful zero-hit read.
    if ($Bytes.Length -ge 2 -and $Bytes[0] -eq 255 -and $Bytes[1] -eq 254) {
        $text = [Text.UnicodeEncoding]::new($false,$true,$true).GetString($Bytes,2,$Bytes.Length-2)
    } elseif ($Bytes.Length -ge 2 -and $Bytes[0] -eq 254 -and $Bytes[1] -eq 255) {
        $text = [Text.UnicodeEncoding]::new($true,$true,$true).GetString($Bytes,2,$Bytes.Length-2)
    } else { $text = $utf8.GetString($Bytes).TrimStart([char]0xFEFF) }
    if ($text.Contains([char]0)) { throw 'invalid' }
    if ($ForSummary -and $text -match '(?is)^\s*<(?:[!?]|[\p{L}_][\w:.-]*(?:\s|/?>))|-----BEGIN\s+[\w ]*PRIVATE\s+KEY-----|StartHTML:\d+') {
        throw 'protected'
    }
    $text
}

function Read-OfficePart($Parts, [string]$Name) {
    $part = $Parts[$Name]
    if (-not $part) { throw 'invalid' }
    if ($part.Length -gt 8MB -or $part.Length -gt $budget.xml -or
        $part.Length -gt [Math]::Max(1MB, $part.CompressedLength * 250L)) { throw 'limit' }
    $budget.xml -= $part.Length
    $bytes = [byte[]]::new($part.Length)
    $stream = $part.Open()
    try {
        $stream.ReadExactly($bytes,0,$bytes.Length)
        if ($stream.ReadByte() -ne -1) { throw 'limit' }
    } finally { $stream.Dispose() }
    $settings = [Xml.XmlReaderSettings]::new()
    $settings.DtdProcessing = [Xml.DtdProcessing]::Prohibit
    $settings.XmlResolver = $null
    $settings.MaxCharactersInDocument = 8MB
    $buffer = [IO.MemoryStream]::new($bytes,$false)
    try {
        # Limit element count and depth before materializing the document.
        $reader = [Xml.XmlReader]::Create($buffer,$settings)
        $nodes=0
        try {
            while ($reader.Read()) {
                $nodes += 1 + $reader.AttributeCount
                if ($reader.Depth -gt 64 -or $nodes -gt 200000 -or $nodes -gt $budget.nodes) { throw 'limit' }
            }
        } finally { $reader.Dispose() }
        $budget.nodes -= $nodes
        $buffer.Position=0
        $reader = [Xml.XmlReader]::Create($buffer,$settings)
        try {
            $doc=[Xml.XmlDocument]::new()
            $doc.XmlResolver=$null
            $doc.Load($reader)
            return ,$doc
        } finally { $reader.Dispose() }
    } finally { $buffer.Dispose() }
}

function Get-OfficeRuns([Xml.XmlNode]$Node) {
    $value = [Text.StringBuilder]::new()
    $selector = './/*[local-name()="t" and not(ancestor::*[local-name()="rPh"])]'
    if ($ForSummary) {
        # Restrict the model to visible document runs and literal cell values.
        # In particular, no field instructions, deleted text or phonetic guides.
        $selector = if ($Node.LocalName -eq 'p') {
            './/*[local-name()="r" and not(ancestor::*[local-name()="del" or local-name()="moveFrom"]) and not(*[local-name()="rPr"]/*[local-name()="vanish"])]/*[local-name()="t"]'
        } else {
            './*[local-name()="t"]|./*[local-name()="r"]/*[local-name()="t"]'
        }
    }
    foreach ($run in $Node.SelectNodes($selector)) {
        if ($ForSummary -and ($run.NamespaceURI -cne $Node.NamespaceURI -or $run.SelectSingleNode('*'))) { throw 'invalid' }
        [void]$value.Append($run.InnerText)
    }
    $value.ToString()
}

function Get-ColumnName([int]$Column) {
    if ($Column -lt 1 -or $Column -gt 16384) { throw 'invalid' }
    $name=''
    while ($Column -gt 0) {
        $Column--
        $name=[char](65+($Column%26)) + $name
        $Column=[Math]::Floor($Column/26)
    }
    $name
}

function Search-Workbook($Message, $Item, $Parts) {
    $strings = [Collections.Generic.List[string]]::new()
    if ($Parts.ContainsKey('xl/sharedStrings.xml')) {
        $shared = Read-OfficePart $Parts 'xl/sharedStrings.xml'
        foreach ($si in $shared.SelectNodes('/*[local-name()="sst"]/*[local-name()="si"]')) {
            $strings.Add((Get-OfficeRuns $si))
        }
    }
    $sheets = [ordered]@{}
    if ($Parts.ContainsKey('xl/workbook.xml')) {
        $wb = Read-OfficePart $Parts 'xl/workbook.xml'
        $rels = Read-OfficePart $Parts 'xl/_rels/workbook.xml.rels'
        $targets = [Collections.Generic.Dictionary[string,string]]::new([StringComparer]::Ordinal)
        foreach ($rel in $rels.SelectNodes('/*/*[local-name()="Relationship"]')) {
            # Only in-package worksheet parts are eligible, never an external relationship.
            if ($rel.GetAttribute('Type') -notmatch '/worksheet\z' -or $rel.GetAttribute('TargetMode') -ieq 'External') { continue }
            $target = $rel.GetAttribute('Target') -creplace '^/xl/',''
            if ($target -cnotmatch '^worksheets/[A-Za-z0-9_-]+\.xml\z') { throw 'invalid' }
            $targets.Add($rel.GetAttribute('Id'),"xl/$target")
        }
        foreach ($sheet in $wb.SelectNodes('/*/*[local-name()="sheets"]/*[local-name()="sheet"]')) {
            $id = $sheet.SelectSingleNode('@*[local-name()="id"]').Value
            if (-not $id -or -not $targets.ContainsKey($id)) { throw 'invalid' }
            $sheets.Add($targets[$id],$sheet.GetAttribute('name'))
        }
    } elseif ($ForSummary) {
        # An unreferenced worksheet is not evidence that belongs to a workbook.
        throw 'invalid'
    } else {
        foreach ($partName in $Parts.Keys) {
            if ($partName -cmatch '^xl/worksheets/sheet[0-9]+\.xml\z') { $sheets.Add($partName,[IO.Path]::GetFileNameWithoutExtension($partName)) }
        }
    }
    if (-not $sheets.Count) { throw 'invalid' }
    $read=0
    $expanded=0
    foreach ($name in $sheets.Keys) {
        $sheetName = $sheets[$name]
        if ($sheetName.Length -gt 128) { throw 'limit' }
        if ($ForSummary -and ($protected.IsMatch($sheetName) -or $sheetName -match '[\x00-\x1f]')) { throw 'protected' }
        $sheetDoc = Read-OfficePart $Parts $name
        $rowIndex=0
        foreach ($row in $sheetDoc.SelectNodes('/*[local-name()="worksheet"]/*[local-name()="sheetData"]/*[local-name()="row"]')) {
            $rowIndex++
            $column=0
            if ($GroupWorkbookRows) {
                $number=$row.GetAttribute('r')
                if (-not $number) {
                    $first=$row.SelectSingleNode('*[local-name()="c" and @r]')
                    if ($first) { $number=$first.GetAttribute('r') -replace '^[a-z]+','' }
                }
                if ($number) {
                    if ($number -notmatch '^[1-9][0-9]{0,6}\z' -or [int]$number -lt $rowIndex) { throw 'invalid' }
                    $rowIndex=[int]$number
                }
                if ($rowIndex -gt 1048576) { throw 'invalid' }
                $rowText=[Text.StringBuilder]::new()
                $cellBytes=[Collections.Generic.List[int]]::new()
                $rowSpace=[Math]::Min(4096,$budget.text)
                $rowClipped=$false
                $position="工作表 $sheetName · 第 $rowIndex 行"
                $omitted=[Collections.Generic.List[string]]::new()
            }
            foreach ($cell in $row.SelectNodes('*[local-name()="c"]')) {
                $column++
                $ref = $cell.GetAttribute('r')
                if ($GroupWorkbookRows) {
                    if (-not $ref) { $ref="$(Get-ColumnName $column)$rowIndex" }
                    else {
                        $ref=$ref.ToUpperInvariant()
                        if ($ref -cnotmatch '^([A-Z]{1,3})([1-9][0-9]{0,6})\z' -or [int]$Matches[2] -ne $rowIndex) { throw 'invalid' }
                        $col=0
                        foreach ($letter in $Matches[1].ToCharArray()) { $col=$col*26+[int]$letter-64 }
                        if ($col -lt $column -or $col -gt 16384) { throw 'invalid' }
                        $column=$col
                    }
                } elseif (-not $ref) { $ref = "第 $rowIndex 行第 $column 列" }
                elseif ($ref -notmatch '^[a-z]{1,3}[1-9][0-9]{0,6}\z') { throw 'invalid' }
                $v = $cell.SelectSingleNode('*[local-name()="v"]')
                if ($ForSummary -and $v -and $v.SelectSingleNode('*')) { throw 'invalid' }
                $value = $v.InnerText
                # Read only literals/cached results. Never evaluate a formula.
                switch ($cell.GetAttribute('t')) {
                    's' {
                        if ($GroupWorkbookRows -and [string]::IsNullOrWhiteSpace($value)) { break }
                        if ($value -notmatch '^[0-9]{1,7}\z' -or [int]$value -ge $strings.Count) { throw 'invalid' }
                        $value = $strings[[int]$value]
                    }
                    'inlineStr' {
                        $literal = if ($ForSummary) { $cell.SelectSingleNode('*[local-name()="is"]') } else { $cell }
                        # A styled blank may have a type but no inline string.
                        $value = if ($GroupWorkbookRows -and -not $literal) { '' } else { Get-OfficeRuns $literal }
                    }
                }
                if (-not $value -or ($ForSummary -and [string]::IsNullOrWhiteSpace($value))) {
                    if ($ForSummary -and $cell.SelectSingleNode('*[local-name()="f"]')) {
                        $notes.uncached=$true
                        if ($GroupWorkbookRows) {
                            if (-not $notes.uncachedAt) { $notes.uncachedAt="$position · $ref" }
                            $omitted.Add("$ref 公式无缓存")
                        }
                    }
                    continue
                }
                $expanded += $value.Length
                if ($expanded -gt 16MB) { throw 'limit' }
                $read++
                if ($GroupWorkbookRows) {
                    if ($protected.Match($value,0,[Math]::Min($value.Length,4352)).Success) {
                        $notes.protected=$true
                        if (-not $notes.protectedAt) { $notes.protectedAt="$position · $ref" }
                        $omitted.Add("$ref 已排除")
                        continue
                    }
                    if ($rowClipped) { continue }
                    $prefix=if ($rowText.Length) { " | $ref=" } else { "$ref=" }
                    $rowSpace-=$prefix.Length
                    $bytes=$utf8.GetByteCount($value)
                    if ($bytes -gt $rowSpace) {
                        # A bare separator or a partial address is not evidence.
                        $first=$value.Length-$value.TrimStart().Length
                        $chars=$first+1
                        if ([char]::IsHighSurrogate($value[$first])) { $chars++ }
                        $noValue=$utf8.GetByteCount($value,0,$chars) -gt $rowSpace
                        if ($noValue -and -not $rowText.Length -and $budget.text -lt 4096) {
                            $notes.stoppedAt="$position · $ref"
                            throw 'output_limit'
                        }
                        if (-not $notes.clipped) { $notes.clippedAt="$position · $ref" }
                        $notes.clipped=$true
                        $rowClipped=$true
                        if ($noValue) { continue }
                    }
                    # Add-SummaryText cuts the last value on a UTF-8 boundary.
                    if (-not $rowClipped) { $cellBytes.Add($bytes) }
                    [void]$rowText.Append($prefix).Append($value,0,[Math]::Min($value.Length,4097))
                    $rowSpace-=$bytes
                } elseif ($ForSummary -or $value.IndexOf($needle,[StringComparison]::OrdinalIgnoreCase) -ge 0) {
                    Add-MaterialHit $Message $Item.nested_path 'xlsx' "工作表 $sheetName · $ref" $value $Item
                }
            }
            if ($GroupWorkbookRows -and $rowText.Length) {
                if ($omitted.Count) {
                    $why=$omitted.GetRange(0,[Math]::Min(4,$omitted.Count)) -join '，'
                    if ($omitted.Count -gt 4) { $why+=" 等 $($omitted.Count) 格" }
                    $position+="（$why）"
                }
                $before=$hits.Count
                Add-SummaryText $Message $Item 'xlsx' $position $rowText.ToString() ($rowClipped -or $omitted.Count -gt 0)
                if (-not $rowClipped -and $hits.Count -gt $before) {
                    # Exact lengths keep a cell containing " | B7=" in one cell.
                    $hits[$before].PSObject.Properties.Add([PSNoteProperty]::new('cell_bytes',$cellBytes.ToArray()))
                }
            }
        }
    }
    if (-not $read -and -not ($ForSummary -and $notes.uncached)) { throw 'empty' }
}

function Search-Office($Message, $Item, [string]$Format, [byte[]]$Bytes) {
    $buffer = [IO.MemoryStream]::new($Bytes,$false)
    try {
        $zip = [IO.Compression.ZipArchive]::new($buffer,'Read')
        try {
            if ($zip.Entries.Count -gt 2048) { throw 'limit' }
            $parts=[Collections.Generic.Dictionary[string,object]]::new([StringComparer]::OrdinalIgnoreCase)
            foreach ($part in $zip.Entries) { $parts.Add($part.FullName,$part) }
            if ($Format -eq 'xlsx') { Search-Workbook $Message $Item $parts; return }
            $doc = Read-OfficePart $parts 'word/document.xml'
            $number=0
            $read=0
            $section=0
            foreach ($p in $doc.SelectNodes('/*[local-name()="document"]/*[local-name()="body"]//*[local-name()="p"]')) {
                $number++
                if ($ForSummary) {
                    # Leave the hierarchy unknown when the document supplies
                    # no outline. Never infer an author from the first word.
                    $style = $p.SelectSingleNode('./*[local-name()="pPr"]/*[local-name()="pStyle"]/@*[local-name()="val"]')
                    $level = $p.SelectSingleNode('./*[local-name()="pPr"]/*[local-name()="outlineLvl"]/@*[local-name()="val"]')
                    if ($style.Value -match '^(?:Heading|标题)\s*1$' -or ($level -and $level.Value -eq '0')) { $section=$number }
                }
                $text = Get-OfficeRuns $p
                if ([string]::IsNullOrWhiteSpace($text)) { continue }
                $read++
                $before=$hits.Count
                Add-MaterialHit $Message $Item.nested_path 'docx' "Word 第 $number 段" $text $Item
                if ($ForSummary -and $section -and $hits.Count -gt $before) {
                    $hits[$before].PSObject.Properties.Add([PSNoteProperty]::new('word_section',$section))
                }
            }
            if (-not $read) { throw 'empty' }
        } finally { $zip.Dispose() }
    } finally { $buffer.Dispose() }
}

# Native readers run without a window and receive only bytes via stdin. Scripts,
# paths, macros, model calls and network requests never come from the material.
$ocrReader = @'
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
try {
    Add-Type -AssemblyName System.Runtime.WindowsRuntime
    $method = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
        $_.Name -eq 'AsTask' -and $_.IsGenericMethod -and $_.GetParameters().Count -eq 1 -and
        $_.GetParameters()[0].ParameterType.Name -eq ('IAsyncOperation'+[char]96+'1')
    } | Select-Object -First 1
    function Wait-WinRT($Op,[Type]$Type) {
        $method.MakeGenericMethod($Type).Invoke($null,@($Op)).GetAwaiter().GetResult()
    }
    $engineType = [Windows.Media.Ocr.OcrEngine,Windows.Foundation,ContentType=WindowsRuntime]
    $language = $engineType::AvailableRecognizerLanguages | Where-Object { $_.LanguageTag -like 'zh-Hans*' } | Select-Object -First 1
    $engine = if ($language) { $engineType::TryCreateFromLanguage($language) } else { $engineType::TryCreateFromUserProfileLanguages() }
    if (-not $engine -or -not $method) { exit 10 }
} catch { exit 10 }
try {
    $buffer=[IO.MemoryStream]::new()
    [Console]::OpenStandardInput().CopyTo($buffer)
    $inputStream=[Windows.Storage.Streams.InMemoryRandomAccessStream,Windows.Storage.Streams,ContentType=WindowsRuntime]::new()
    $writer=[Windows.Storage.Streams.DataWriter,Windows.Storage.Streams,ContentType=WindowsRuntime]::new($inputStream)
    $writer.WriteBytes($buffer.ToArray())
    [void](Wait-WinRT ($writer.StoreAsync()) ([uint32]))
    [void]$writer.DetachStream()
    $inputStream.Seek(0)
    $decoderType=[Windows.Graphics.Imaging.BitmapDecoder,Windows.Graphics.Imaging,ContentType=WindowsRuntime]
    $decoder=Wait-WinRT ($decoderType::CreateAsync($inputStream)) $decoderType
    if ($decoder.PixelWidth -gt $engineType::MaxImageDimension -or $decoder.PixelHeight -gt $engineType::MaxImageDimension -or
        [long]$decoder.PixelWidth*$decoder.PixelHeight -gt 16000000) { exit 11 }
    $bitmap=Wait-WinRT ($decoder.GetSoftwareBitmapAsync(
        [Windows.Graphics.Imaging.BitmapPixelFormat,Windows.Graphics.Imaging,ContentType=WindowsRuntime]::Bgra8,
        [Windows.Graphics.Imaging.BitmapAlphaMode,Windows.Graphics.Imaging,ContentType=WindowsRuntime]::Premultiplied
    )) ([Windows.Graphics.Imaging.SoftwareBitmap,Windows.Graphics.Imaging,ContentType=WindowsRuntime])
    $ocr=Wait-WinRT ($engine.RecognizeAsync($bitmap)) ([Windows.Media.Ocr.OcrResult,Windows.Foundation,ContentType=WindowsRuntime])
    $lines=@(foreach ($line in $ocr.Lines) { $line.Text })
    if (-not $lines.Count) { exit 12 }
    if (($lines -join '').Length -gt 250000) { exit 11 }
    [Console]::Write((ConvertTo-Json -Compress -InputObject @{lines=$lines;partial=($decoder.FrameCount -gt 1)}))
} catch { exit 13 }
'@

$pdfReader = @'
import sys, json
try:
    import pymupdf
except ImportError:
    sys.exit(10)
data = sys.stdin.buffer.read()
pages = []
size = 0
with pymupdf.open(stream=data, filetype='pdf') as doc:
    if doc.needs_pass:
        sys.exit(13)
    count = doc.page_count
    for n in range(min(count, 50)):
        text = doc[n].get_text('text', sort=True)
        size += len(text)
        if size > 1000000:
            break
        pages.append(text)
sys.stdout.buffer.write(json.dumps(dict(pages=pages,partial=len(pages)<count),ensure_ascii=False).encode('utf-8'))
'@

function Invoke-MaterialReader([string]$Kind, [byte[]]$Bytes) {
    if ($budget.tools-- -le 0) { throw 'limit' }
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.UseShellExecute=$false
    $start.CreateNoWindow=$true
    $start.WorkingDirectory=$PSScriptRoot
    $start.RedirectStandardInput=$true
    $start.RedirectStandardOutput=$true
    $start.RedirectStandardError=$true
    $start.StandardOutputEncoding=$utf8
    if ($Kind -eq 'pdf') {
        $python = Get-Command python.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $python -or $python.Source -match '\\WindowsApps\\') { throw 'reader' }
        $start.FileName=$python.Source
        foreach ($arg in '-I','-B','-c',$pdfReader) { $start.ArgumentList.Add($arg) }
    } else {
        $start.FileName=[IO.Path]::Combine([Environment]::SystemDirectory,'WindowsPowerShell\v1.0\powershell.exe')
        $encoded=[Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($ocrReader))
        foreach ($arg in '-NoLogo','-NoProfile','-NonInteractive','-EncodedCommand',$encoded) { $start.ArgumentList.Add($arg) }
    }
    try { $process=[Diagnostics.Process]::Start($start) } catch { throw 'reader' }
    try {
        $out=$process.StandardOutput.ReadToEndAsync()
        $err=$process.StandardError.ReadToEndAsync()
        $send=$process.StandardInput.BaseStream.WriteAsync($Bytes,0,$Bytes.Length)
        $watch=[Diagnostics.Stopwatch]::StartNew()
        $closed=$false
        while (-not $process.WaitForExit(50)) {
            if ($send.IsCompleted -and -not $closed) {
                $process.StandardInput.Close()
                $closed=$true
            }
            if ($watch.Elapsed.TotalSeconds -gt 15) { throw 'timeout' }
            $process.Refresh()
            if (-not $process.HasExited -and $process.PrivateMemorySize64 -gt 384MB) { throw 'limit' }
        }
        $null=$err.GetAwaiter().GetResult()
        switch ($process.ExitCode) {
            10 { throw 'reader' }; 11 { throw 'limit' }; 12 { throw 'empty' }
            0 {
                $null=$send.GetAwaiter().GetResult()
                return ConvertFrom-Json -InputObject $out.GetAwaiter().GetResult() -DateKind String -Depth 4
            }
            default { throw 'invalid' }
        }
    } finally {
        if (-not $process.HasExited) { $process.Kill($true); [void]$process.WaitForExit(3000) }
        $process.Dispose()
    }
}

function Write-SummaryGaps($Item) {
    foreach ($key in 'clipped','protected','uncached') {
        if (-not $notes[$key]) { continue }
        $reason=switch ($key) {
            'clipped' { '部分正文超过单条或总字节上限，只保留原文开头。' }
            'protected' { '已排除疑似凭证、路径或标记的内容。' }
            'uncached' { '部分公式没有已保存的计算结果，未执行公式。' }
        }
        $at=$notes[$key+'At']
        if ($at) { $reason+="首次出现在 $at。" }
        $code=if ($key -eq 'clipped') { 'limit' } else { $key }
        Add-Unreadable $Item $code $reason $at
    }
}

function Search-Attachment($Message, $Item) {
    $prior = $hits.Count
    if ($ForSummary) {
        if ($Item.kind -ceq 'image') { return }
        if (-not $Item.path) {
            Add-Unreadable $Item 'missing' '导出未取得此附件，无法读取正文。'
            return
        }
        if ($hits.Count -ge $maxHits -or $budget.text -le 0) {
            Add-Unreadable $Item 'limit' '正文条数或总字节已达上限，未读取此附件。'
            return
        }
        $notes = @{ clipped=$false; protected=$false; uncached=$false }
        $remaining = $budget.text
    }
    if (-not $Item.path) { return }
    $format=[IO.Path]::GetExtension($Item.path).TrimStart('.').ToLowerInvariant()
    if ($ForSummary -and ($Item.kind -cne 'file' -or $format -notin 'txt','md','docx','xlsx','pdf')) {
        Add-Unreadable $Item 'unsupported' '此类附件尚不支持正文总结。'
        return
    }
    if ($format -notin 'txt','md','docx','xlsx','pdf','png','jpg','jpeg','bmp','gif','webp') {
        Add-Unreadable $Item 'unsupported' '这个格式目前只能按附件名检索。'
        return
    }
    if (($ForSummary -and $Item.size_bytes -gt 8MB) -or $Item.size_bytes -gt 32MB -or
        $Item.size_bytes -gt $budget.bytes -or $budget.files -le 0) {
        Add-Unreadable $Item 'limit' '超过本次文件大小、数量或总读取上限。'
        return
    }
    $budget.files--
    $budget.bytes -= $Item.size_bytes
    $bytes = Read-MaterialBytes $Item
    try {
        switch ($format) {
            { $_ -in 'txt','md' } {
                Search-Lines $Message $Item $format '文本' (Read-TextBytes $bytes)
            }
            { $_ -in 'docx','xlsx' } { Search-Office $Message $Item $format $bytes }
            'pdf' {
                $content=Invoke-MaterialReader 'pdf' $bytes
                $blank=[Collections.Generic.List[int]]::new()
                $i=0
                foreach ($page in $content.pages) {
                    $i++
                    if ([string]::IsNullOrWhiteSpace($page)) { $blank.Add($i); continue }
                    Search-Lines $Message $Item 'pdf' "PDF 第 $i 页" $page
                }
                if ($content.partial) { Add-Unreadable $Item 'limit' "PDF 仅读取前 $i 页，后续页超出读取上限。" }
                elseif (-not $i) { throw 'empty' }
                elseif ($blank.Count) { Add-Unreadable $Item 'empty' "PDF 第 $($blank -join '、') 页未取得文字，无法检索扫描图或空白页。" }
            }
            default {
                $content=Invoke-MaterialReader 'ocr' $bytes
                # Windows Chinese OCR can insert spaces between individual Han characters.
                $text=($content.lines -join [Environment]::NewLine) -replace '(?<=[\u3400-\u9fff])[ \t]+(?=[\u3400-\u9fff])',''
                Search-Lines $Message $Item 'ocr' '图片 OCR' $text
                if ($content.partial) { Add-Unreadable $Item 'limit' '多帧图片仅检索第一帧。' }
            }
        }
        if ($ForSummary) { Write-SummaryGaps $Item }
    } catch {
        if ($ForSummary -and $_.Exception.Message -eq 'output_limit') {
            Write-SummaryGaps $Item
            Add-Unreadable $Item 'limit' "正文条数或总字节已达上限，从 $($notes.stoppedAt) 起未读取。" $notes.stoppedAt
            return
        }
        # Do not retain results from a malformed or over-budget document.
        $hits.RemoveRange($prior,$hits.Count-$prior)
        if ($ForSummary) { $budget.text=$remaining }
        switch ($_.Exception.Message) {
            'reader' { Add-Unreadable $Item 'reader' '本机没有可用的 PDF 或图像文字读取器。' }
            'limit' { Add-Unreadable $Item 'limit' '文件大小、结构、展开量或读取次数超出上限。' }
            'timeout' { Add-Unreadable $Item 'timeout' '本机文件读取超时，已停止。' }
            'empty' { Add-Unreadable $Item 'empty' '未取得可检索的文字。' }
            'protected' { Add-Unreadable $Item 'protected' '疑似凭证、路径或标记内容，已排除。' }
            default { Add-Unreadable $Item 'invalid' '内容损坏、受保护、编码或格式不支持，未读取正文。' }
        }
    }
}

# Search text and filenames first. Expensive formats cannot hide a later message.
if (-not $ForSummary) {
    foreach ($message in $manifest.messages) {
        Search-MessageNode $message $message
        foreach ($item in $message.media) {
            Add-MaterialHit $message $item.nested_path 'attachment_name' '附件名' $item.name $item
        }
    }
}
foreach ($message in $manifest.messages) {
    foreach ($item in $message.media) {
        if (-not $ForSummary -and $hits.Count -ge $maxHits -and $item.path) {
            Add-Unreadable $item 'limit' '命中已达上限，未继续读取此文件正文。'
            continue
        }
        Search-Attachment $message $item
    }
}
$result = [ordered]@{
    account_id=$manifest.account_id; conversation_id=$manifest.conversation_id
    manifest_sha256=$checked.manifest_sha256; matches=$hits.ToArray()
    missing_attachments=$checked.missing_attachments; incomplete_entries=$checked.incomplete_entries
    unreadable_files=$unreadable.ToArray(); truncated=$budget.truncated
    content_is_untrusted=$true
}
if ($ForSummary) { $result.archive_sha256=$manifest.archive_sha256 }
else { $result.display_name=$manifest.display_name }
$result | ConvertTo-Json -Depth 8 -Compress
