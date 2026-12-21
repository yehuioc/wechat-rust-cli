# Frozen, synthetic non-private messages only. Optional saved ZIP for downstream acceptance.
[CmdletBinding()]
param([string]$Recipient)
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
$export = Join-Path $project 'scripts/export-chat.ps1'
$pack = Join-Path $project 'scripts/package-chat.ps1'
$fixture = [IO.Path]::GetFullPath((Join-Path $project ('.tmp/tests/snapshot-' + [Guid]::NewGuid().ToString('N'))))
[void][IO.Directory]::CreateDirectory($fixture)
$selection = Join-Path $fixture 'selection.json'
$parts = Join-Path $fixture 'parts.json'
$base = @{Account='owner'; ConversationId='filehelper'; DataDirectory=$fixture; SelectionSnapshotFile=$selection}
$start = [DateTimeOffset]::Parse('2026-12-12T23:24:00+08:00')
$utf = [Text.UTF8Encoding]::new($false,$true)
$bytes = $utf.GetBytes("合成比选清单。枫叶：红色，羊毛，460 元。海蓝：蓝色，棉，330 元。远山：蓝色，棉，290 元。")
$md5 = [Convert]::ToHexString([Security.Cryptography.MD5]::HashData($bytes)).ToLowerInvariant()
$sha = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
function Confirm-Result([bool]$Ok, [string]$Why) { if (-not $Ok) { throw $Why } }
function Assert-Rejected([scriptblock]$Action, [string]$Reason) {
    try { & $Action | Out-Null } catch { if ($_.Exception.Message -notmatch $Reason) { throw }; return }
    throw "未拒绝异常快照 $Reason"
}
function Test-Message([string]$Id, [int]$Minute, [string]$Text, [string]$Type='text') {
    @{account_id='owner';conversation_id='filehelper';id=$Id;direction='outgoing';sender_id='owner';sender_name='测试者'
      text=$Text;timestamp_ms=$start.AddMinutes($Minute).ToUnixTimeMilliseconds();kind=$Type;media=@()}
}
function Write-Click([array]$Messages,[string]$MessageId,[string]$Path,[string]$MediaId='') {
    $sid=[Guid]::NewGuid().ToString('N')
    $doc=@{account_id='owner';conversation_id='filehelper';selection_id=$sid;messages=$Messages;expected_count=$Messages.Count}
    [IO.File]::WriteAllText($selection,($doc | ConvertTo-Json -Depth 32),$utf)
    $items=@{selection_id=$sid;snapshot_sha256=(Get-FileHash -LiteralPath $selection).Hash.ToLowerInvariant()
        attachments=@(@{message_id=$MessageId;nested_path=$Path;media_id=$MediaId;quality='original'
            sha256=$sha;content_base64=[Convert]::ToBase64String($bytes)})}
    [IO.File]::WriteAllText($parts,($items | ConvertTo-Json -Depth 16),$utf)
}
function Compare-Click([string]$Ids,[string]$ExpectedPath) {
    $out=& $export @base -SnapshotAttachmentsFile $parts -Since $start -Before $start.AddHours(1) | ConvertFrom-Json
    $doc=Get-Content -LiteralPath (Join-Path $out.output 'messages.json') -Raw -Encoding utf8 | ConvertFrom-Json -Depth 64
    Confirm-Result ($doc.selection_mode -ceq 'snapshot' -and -not $doc.coverage -and $doc.selection_id -and
        ($doc.messages.id -join ',') -ceq $Ids -and $doc.attachments.Count -eq 1 -and
        $doc.attachments[0].nested_path -ceq $ExpectedPath -and $doc.attachments[0].source -ceq 'snapshot' -and
        $doc.attachments[0].quality -ceq 'original' -and $out.incomplete_entries -eq 0) "快照、层级或质量有误 $Ids"
    Confirm-Result ((Get-FileHash -LiteralPath (Join-Path $out.output $doc.attachments[0].path)).Hash -eq $sha) '文件内容与本次字节不符'
    $check=& $pack -ValidateOnly -Directory $out.output -DataDirectory $fixture
    Confirm-Result ($check.messages -eq $doc.messages.Count -and -not $check.has_gaps) '清单与正文不一致'
    return $out.output
}
try {
    $same='我想要棉质，红色蓝色都能考虑。'
    $a=Test-Message A 0 $same
    $b=Test-Message B 1 $same
    $c=Test-Message C 4 "<msg><appmsg><type>6</type><title>选款清单.txt</title><appattach><fileext>txt</fileext><totallen>$($bytes.Length)</totallen><filemd5>$md5</filemd5></appattach></appmsg></msg>" 'other'
    $inner='<recordinfo><datalist count="2"><dataitem datatype="1"><datadesc>'+ $same +'</datadesc></dataitem>'+
        '<dataitem datatype="8"><datatitle>选款清单.txt</datatitle><datafmt>txt</datafmt><fullmd5>'+ $md5 +
        '</fullmd5><datasize>'+ $bytes.Length +'</datasize></dataitem></datalist></recordinfo>'
    $d=Test-Message D 8 "<appmsg><type>19</type>$inner</appmsg>" 'other'
    $outer='<recordinfo><datalist count="2"><dataitem datatype="1"><datadesc>'+$same+
        '</datadesc></dataitem><dataitem datatype="17">'+$inner+'</dataitem></datalist></recordinfo>'
    $e=Test-Message E 13 "<appmsg><type>19</type>$outer</appmsg>" 'other'
    Write-Click @($a,$c) C ''
    $first=Compare-Click 'A,C' ''
    $old=[IO.File]::ReadAllBytes($parts)
    Assert-Rejected { & $export @base -SnapshotAttachmentsFile $parts -Before $start.AddMinutes(4) } '时间|所选|选择'
    Write-Click @($b,$d) D '/1'
    $second=Compare-Click 'B,D' '/1'
    [IO.File]::WriteAllBytes($parts,$old)
    Assert-Rejected { & $export @base -SnapshotAttachmentsFile $parts } '与本次选择不符'
    Write-Click @($e) E '/1/1'
    $nested=Compare-Click E '/1/1'
    $gap=& $export @base | ConvertFrom-Json
    Confirm-Result ($gap.missing_attachments -eq 1 -and $gap.incomplete_entries -gt 0) '未披露内层文件缺失'
    Write-Click @($e) E '/1/0'
    Assert-Rejected { & $export @base -SnapshotAttachmentsFile $parts } '转发位置'
    Write-Click @($e) E '/1/1'
    [IO.File]::WriteAllText($parts,([IO.File]::ReadAllText($parts).Replace($sha,('0'*64))),$utf)
    Assert-Rejected { & $export @base -SnapshotAttachmentsFile $parts } '摘要不一致'
    $wrong=Test-Message wrong 9 '错会话'
    $wrong.conversation_id='another'
    Write-Click @($a,$wrong) wrong ''
    Assert-Rejected { & $export @base } '会话|选择'
    $f=Test-Message F 14 '最后按蓝色棉质，预算上限 300 元。'
    Write-Click @($e,$f) E '/1/1'
    $final=Compare-Click 'E,F' '/1/1'
    $extra=@{}
    if ($Recipient) {
        $extra.Recipient=$Recipient
        $extra.Objective='仅用合成材料按对话最后决定从内层附件筛出合适款式。说明其他候选不符之处，并指出原话和文件出处，不联系任何人。'
    }
    $bundle=& $pack -Directory $final -DataDirectory $fixture @extra | ConvertFrom-Json
    Confirm-Result ($bundle.messages -eq 2 -and $bundle.attachments -eq 1 -and -not $bundle.has_gaps) '打包没有覆盖本次材料'
    Confirm-Result (-not [IO.File]::Exists((Join-Path $fixture 'wechat.sqlite3'))) '无归档快照操作创建了数据库'
    Confirm-Result (-not (Get-ChildItem -LiteralPath (Join-Path $fixture 'exports') -Filter '.export-*' -Force)) '失败操作残留临时输出'
    if ($Recipient) {
        $retained=Join-Path $project ('.tmp/tests/delivery-' + [Guid]::NewGuid().ToString('N') + '.zip')
        [IO.File]::Copy($bundle.path,$retained,$false)
        [pscustomobject]@{path=$retained;sha256=$bundle.sha256;attachment_sha256=$sha} | ConvertTo-Json -Compress
    }
    'PASS: ordered snapshot, duplicate text, retarget, nested files, range, missing, mismatches, archive independence, ZIP'
} finally {
    $actual=(Resolve-Path -LiteralPath $fixture).ProviderPath
    $root=[IO.Path]::GetFullPath((Join-Path $project '.tmp/tests'))
    if ($actual -ceq $fixture -and [IO.Path]::GetDirectoryName($actual) -ceq $root -and
        [IO.Path]::GetFileName($actual) -cmatch '^snapshot-[0-9a-f]{32}\z') {
        Remove-Item -LiteralPath $actual -Recurse -Force
    }
}
