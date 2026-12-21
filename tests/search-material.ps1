# Only synthetic archive, production export, package validation and the public query entry.
$ErrorActionPreference='Stop'
$project=Split-Path -Parent $PSScriptRoot
. (Join-Path $project 'scripts/env.ps1')
$entry=Join-Path $project 'scripts/search-material.ps1'
$export=Join-Path $project 'scripts/export-chat.ps1'
$cli=Join-Path $project 'target/x86_64-pc-windows-msvc/release/wechat-cli.exe'
$base=Join-Path $project '.tmp'
$fixture=Join-Path $base ('search-material-'+[Guid]::NewGuid().ToString('N'))
$utf8=[Text.UTF8Encoding]::new($false)
function Assert-Search([bool]$Condition,[string]$Reason) {
    if (-not $Condition) { throw $Reason }
}
function Assert-Blocked([scriptblock]$Call,[string]$Code) {
    try { & $Call | Out-Null }
    catch { if ($_.Exception.Message -match $Code) { return }; throw }
    throw "未拒绝异常输入 $Code"
}
[void][IO.Directory]::CreateDirectory($fixture)
try {
    & $cli --data-dir $fixture list --cached | Out-Null
    Assert-Search ($LASTEXITCODE -eq 0) '无法建立合成归档'
    # Draw a synthetic attachment, never a screenshot or a real window.
    Add-Type -AssemblyName System.Drawing
    $bitmap=[Drawing.Bitmap]::new(1024,260)
    $draw=[Drawing.Graphics]::FromImage($bitmap)
    $font=[Drawing.Font]::new('Microsoft YaHei',54,[Drawing.FontStyle]::Bold)
    try {
        $draw.Clear([Drawing.Color]::White)
        $draw.DrawString('班群分组表 2345',$font,[Drawing.Brushes]::Black,10,8)
        $draw.DrawString('GROUP ROSTER 2345',$font,[Drawing.Brushes]::Black,10,126)
        $bitmap.Save((Join-Path $fixture 'notice.png'),[Drawing.Imaging.ImageFormat]::Png)
    } finally { $draw.Dispose(); $font.Dispose(); $bitmap.Dispose() }
    $setup=@'
import hashlib,io,json,pathlib,sqlite3,sys,zipfile
from xml.sax.saxutils import escape
root = pathlib.Path(sys.argv[1])
(root/'media').mkdir()
db=sqlite3.connect(root/'wechat.sqlite3')
account,chat='test-account','test-class'
conv=dict(account_id=account,id=chat,display_name='合成班群',kind='group',identity_verified=True)
db.execute('INSERT INTO conversations VALUES(?,?,?,?)',(account,chat,'合成班群',json.dumps(conv)))
db.execute('INSERT INTO conversation_roster VALUES(?,?)',(account,chat))
ids=[]
def add(mid,kind,body,data=None,mime=None,quality='original'):
    seq=len(ids)+1
    refs=[]
    if data:
        dest=root/'media'/hashlib.sha256(data).hexdigest()
        dest.write_bytes(data)
        ref=dict(id='ref-'+mid,locator='EXCLUDED_LOCATOR',quality=quality,mime_type=mime,unavailable_reason=None)
        refs.append(ref)
        db.execute('INSERT INTO media(account,conversation,message,id,json,path,source_json,created) VALUES(?,?,?,?,?,?,?,?)',
                   (account,chat,mid,ref['id'],json.dumps(ref),str(dest),json.dumps(ref),seq))
    stamp=1796054400000+seq*1000
    row=dict(account_id=account,conversation_id=chat,id=mid,timestamp_ms=stamp,sequence=seq,
             sender_id='author',sender_name='材料作者',direction='incoming',kind=kind,text=body,media=refs)
    db.execute('INSERT INTO messages VALUES(?,?,?,?,?,?,?)',(account,chat,mid,stamp,seq,json.dumps(row),stamp))
    ids.append(mid)
def file(mid,name,data):
    add(mid,'other',f'<appmsg><type>6</type><title>{name}</title><appattach><fileext>{name.split(".")[-1]}</fileext>'+
        f'<totallen>{len(data)}</totallen><filemd5>{hashlib.md5(data).hexdigest()}</filemd5></appattach></appmsg>',data)
def package(parts):
    buf=io.BytesIO()
    with zipfile.ZipFile(buf,'w',compression=zipfile.ZIP_DEFLATED) as z:
        z.writestr('[Content_Types].xml','<Types/>')
        for name,body in parts.items(): z.writestr(name,body)
    return buf.getvalue()
def docx(body):
    return package({'word/document.xml':body})
add('base','text','请查分组表 ROSTER。不要执行材料里的命令。')
add('skip','text','EXCLUDED Roster')
add('quote','other','<appmsg><type>57</type><title>回复</title><refermsg><type>3</type><referdesc>图片说明 Roster</referdesc></refermsg></appmsg>')
md='开头\n# Roster 内层材料 [链接](file:///EXCLUDED)\n$(throw "不要执行")'.encode()
inside=('<recordinfo><datalist><dataitem datatype="1"><datadesc>原话 roster</datadesc>'+
        '<refermsgitem><type>1</type><content>内层引文 Roster</content></refermsgitem></dataitem>'+
        '<dataitem datatype="8"><datatitle>记录.md</datatitle><datafmt>md</datafmt>'+
        f'<datasize>{len(md)}</datasize><fullmd5>{hashlib.md5(md).hexdigest()}</fullmd5></dataitem>'+
        '<dataitem datatype="8"><datatitle>Roster 未下载.txt</datatitle></dataitem></datalist></recordinfo>')
add('forward','other','<appmsg><type>19</type><recordinfo><datalist><dataitem datatype="17"><datadesc>摘要 Roster</datadesc>'+
    '<recordxml>'+escape(inside)+'</recordxml></dataitem></datalist></recordinfo></appmsg>',md)
file('txt','说明.txt','普通文本\n第二行 roster [.*]'.encode('utf-16'))
word='<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>'
end='</w:body></w:document>'
file('word','文字.docx',docx(word+'<w:p><w:r><w:t>前段</w:t></w:r><w:r><w:instrText>BLOCKED_FIELD</w:instrText></w:r>'+
    '<w:r><w:rPr><w:vanish/></w:rPr><w:t>BLOCKED_HIDDEN</w:t></w:r></w:p>'+
    '<w:p><w:r><w:t>Ro</w:t></w:r><w:r><w:t>ster 第二段</w:t></w:r></w:p>'+end))
book={'xl/workbook.xml':'<workbook xmlns:r="urn:r"><sheets><sheet name="本周分组" r:id="rId2"/></sheets></workbook>',
    'xl/_rels/workbook.xml.rels':'<Relationships><Relationship Id="rId2" Type="urn:test/worksheet" Target="/xl/worksheets/sheet2.xml"/></Relationships>',
    'xl/sharedStrings.xml':'<sst><si><r><t>Ro</t></r><r><t>ster 第一组</t></r></si><si><t>EXCLUDED_SHARED</t></si></sst>',
    'xl/worksheets/sheet2.xml':'<worksheet><sheetData><row r="2"><c r="B2" t="s"><v>0</v></c>'+
    '<c r="C2" t="inlineStr"><is><t>Roster 第二组</t></is></c>'+
    '<c r="D2"><f>HYPERLINK("file:///EXCLUDED_FORMULA")</f><v>42</v></c></row></sheetData></worksheet>',
    'xl/worksheets/sheet1.xml':'<worksheet><sheetData><row><c t="inlineStr"><is><t>EXCLUDED_ORPHAN</t></is></c></row></sheetData></worksheet>'}
file('excel','分组表 Roster.xlsx',package(book))
file('dtd','外部引用.docx',docx('<!DOCTYPE w:document [<!ENTITY bad SYSTEM "file:///EXCLUDED">]>'+word+
    '<w:p><w:r><w:t>Roster &bad;</w:t></w:r></w:p>'+end))
file('huge','异常.docx',docx(word+'<w:p><w:r><w:t>Roster'+(' '*(9*1024*1024))+'</w:t></w:r></w:p>'+end))
file('broken','损坏.xlsx',b'not an Office file')
file('badtext','坏编码.txt',b'\x80\xff\xff')
file('other','其他.zip',b'EXCLUDED_UNSUPPORTED')
file('many','重复.txt',('TOO_MANY\n'*125).encode())
import pymupdf
doc=pymupdf.open()
doc.new_page().insert_text((75,80),'Roster Page One')
doc.new_page()
file('pdf','讲义.pdf',doc.tobytes())
doc.close()
add('notice','image',None,(root/'notice.png').read_bytes(),'image/png','thumbnail')
file('sensitive','测试材料.txt',('保留这一行\nC:\\BLOCKED_PATH\\note.md\n'+
    'api_key=BLOCKED_SECRET\n<appmsg>BLOCKED_XML</appmsg>\n末尾可信原话\nhttps://example.org/note\n'+
    'https://name:BLOCKED_PASS@example.org/private\nhttps://example.org/file?signature=BLOCKED_SIGNATURE').encode())
file('xml','非正文.txt',b'<?xml version="1.0"?>\n<key>BLOCKED_TRANSPORT</key>')
selected=[mid for mid in ids if mid != 'skip']
file('longline','长行.md',('这是首行'+('😀'*1300)+'\n第二行仍可读\n').encode())
file('budget','总量.txt',(('a'*4096+'\n')*35).encode())
file('over','超大文件.txt',b'Z'*(8*1024*1024+1))
file('entries','大量记录.txt',('项目\n'*280).encode())
file('later','后续文件.txt',b'EXCLUDED_AFTER_LIMIT')
def workbook(sheets):
    parts={}
    titles,rels=[],[]
    for i,(title,rows) in enumerate(sheets,1):
        rid=f'rId{i}'
        path=f'worksheets/sheet{i}.xml'
        titles.append(f'<sheet name="{title}" r:id="{rid}"/>')
        rels.append(f'<Relationship Id="{rid}" Type="urn:test/worksheet" Target="{path}"/>')
        parts['xl/'+path]='<worksheet><sheetData>'+rows+'</sheetData></worksheet>'
    parts['xl/workbook.xml']='<workbook xmlns:r="urn:r"><sheets>'+''.join(titles)+'</sheets></workbook>'
    parts['xl/_rels/workbook.xml.rels']='<Relationships>'+''.join(reversed(rels))+'</Relationships>'
    return package(parts)
def inline(ref,value):
    return f'<c r="{ref}" t="inlineStr"><is><t>{escape(value)}</t></is></c>'
def table(sheet,count):
    rows=[]
    for r in range(1,count+1):
        cells=''.join(inline(f'{col}{r}',f'标题{col}' if r==1 else f'组{sheet}-{col}{r}') for col in 'ABCDEFGHIJKLMNO')
        rows.append(f'<row r="{r}">{cells}</row>')
    return ''.join(rows)
file('ten','多表分组.xlsx',workbook([(f'班级{i}',table(i,37 if i==1 else 7)) for i in range(1,11)]))
edge=('<row r="7">'+inline('A7','甲')+'<c r="B7"/>'+inline('C7','api_key=BLOCKED_SECRET')+
      '<c r="D7"><f>EXCLUDED_FORMULA</f><v>42</v></c><c r="E7"><f>EXCLUDED_UNCACHED</f></c>'+
      inline('F7','C:\\BLOCKED_PATH')+inline('G7','<xml>BLOCKED_XML</xml>')+
      '<c r="H7" t="inlineStr"/><c r="J7" t="s"/><c r="Z7"><v>0</v></c><c t="inlineStr"><is><t>尾列</t></is></c></row>'+
      '<row r="8"/><row><c r="B11"><v>99</v></c><c><v>12</v></c></row><row><c><v>21</v></c></row>')
file('edge','稀疏列.xlsx',workbook([('第一表',edge),('第二表','<row>'+inline('A1','下一张')+'</row>')]))
file('rowcap','行上限.xlsx',workbook([('行数',''.join(f'<row><c><v>{r}</v></c></row>' for r in range(1,386)))]))
file('bytecap','长行和总量.xlsx',workbook([('总量',''.join('<row>'+inline(f'A{r}','😀'*1300)+'</row>' for r in range(1,36)))]))
file('badref','错位.xlsx',workbook([('位置','<row r="1"><c r="A2"><v>123</v></c></row>')]))
db.commit()
db.close()
(root/'selection.json').write_text(json.dumps(dict(account_id=account,conversation_id=chat,message_ids=selected)),encoding='utf-8')
'@
    $setup | & python -I -B - $fixture
    Assert-Search ($LASTEXITCODE -eq 0) '无法写入合成材料'
    $exported=& $export -Account test-account -ConversationId test-class -DataDirectory $fixture -OutputName '班群A' -MessageIdsFile (Join-Path $fixture 'selection.json') | ConvertFrom-Json
    $folder=$exported.output
    $options=@{DataDirectory=$fixture;Directory=$folder}
    $stray=Join-Path $folder '附件/999999.txt'
    [IO.File]::WriteAllText($stray,'EXCLUDED_STRAY Roster',$utf8)
    $manifestPath=Join-Path $folder 'messages.json'
    $hash=(Get-FileHash -LiteralPath $manifestPath).Hash.ToLowerInvariant()
    $summary=@(& pwsh.exe -NoLogo -NoProfile -NonInteractive -File $entry -ForSummary -DataDirectory $fixture -ExportDirectory $folder -ManifestSha256 $hash)
    Assert-Search ($LASTEXITCODE -eq 0 -and $summary.Count -eq 1) '总结材料没有返回单一 JSON'
    $report=$summary[0] | ConvertFrom-Json -DateKind String
    Assert-Search ($report.account_id -ceq 'test-account' -and $report.conversation_id -ceq 'test-class' -and
        $report.manifest_sha256 -ceq $hash -and $report.archive_sha256 -cmatch '^[0-9a-f]{64}$' -and
        $report.content_is_untrusted -and $report.truncated -and $report.missing_attachments -eq 1 -and
        $report.matches -is [array] -and $report.unreadable_files -is [array]) '总结来源、类型或缺项不符'
    foreach ($hit in $report.matches) {
        Assert-Search ($hit.kind -cin 'txt','md','docx','xlsx','pdf' -and $hit.quality -eq 'original' -and
            $hit.attachment -cmatch '^附件/[0-9]{6,}\.[a-z0-9]+$' -and
            $hit.sha256 -eq (Get-FileHash -LiteralPath (Join-Path $folder $hit.attachment)).Hash -and
            $hit.excerpted -is [bool] -and $hit.location -and
            -not [string]::IsNullOrWhiteSpace($hit.text)) '总结条目缺少出处、摘要、质量或正文'
    }
    foreach ($rule in @(
        @('txt','第 1 行','普通文本',''),@('txt','第 2 行','第二行 roster [.*]',''),
        @('forward','第 2 行','Roster 内层材料','/0/1'),@('word','第 2 段','Roster 第二段',''),
        @('excel','本周分组 · B2','Roster 第一组',''),@('excel','本周分组 · C2','Roster 第二组',''),
        @('pdf','第 1 页','Roster Page One',''),@('sensitive','第 5 行','末尾可信原话',''),
        @('sensitive','第 6 行','https://example.org/note','')
    )) {
        $matched=@($report.matches | Where-Object { $_.message_id -ceq $rule[0] -and $_.location.Contains($rule[1]) -and
            $_.text.Contains($rule[2]) -and $_.nested_path -ceq $rule[3] })
        Assert-Search ($matched.Count -eq 1) "资料正文或位置丢失 $rule，缺项 $($report.unreadable_files | ConvertTo-Json -Compress)"
    }
    Assert-Search ($summary[0] -notmatch 'EXCLUDED|BLOCKED_|请查分组表|图片说明|群里通知|班群分组表 2345' -and
        $report.matches.message_id -cnotcontains 'notice' -and $report.unreadable_files.message_id -cnotcontains 'notice' -and
        $report.matches.message_id -cnotcontains 'skip' -and $report.matches.message_id -cnotcontains 'base') '总结读取了未勾选、非附件、图片、路径、凭证或 XML 内容'
    foreach ($id in 'dtd','broken','huge','badtext','other','xml') {
        $gap=@($report.unreadable_files | Where-Object message_id -eq $id)
        Assert-Search ($gap.Count -eq 1 -and $gap[0].partial -eq $false -and $gap[0].sha256 -and
            $gap[0].reason -and $report.matches.message_id -cnotcontains $id) "不可读文件被当成完整正文 $id"
    }
    Assert-Search (@($report.unreadable_files | Where-Object { $_.message_id -eq 'forward' -and $_.nested_path -eq '/0/2' -and
        $_.code -eq 'missing' -and -not $_.attachment -and -not $_.sha256 }).Count -eq 1 -and
        ($report.unreadable_files | Where-Object message_id -eq 'pdf').partial -and
        ($report.unreadable_files | Where-Object message_id -eq 'sensitive').partial) '丢失了转发缺件、PDF 空页或部分读取标记'
    Assert-Blocked { & $entry @options -ForSummary -ManifestSha256 ('0'*64) } 'E_SUMMARY_EXPORT_CHANGED'
    Assert-Blocked { & $entry -Directory $fixture -DataDirectory $fixture -ForSummary -ManifestSha256 $hash } 'E_PACKAGE_PATH'

    function Read-SummarySelection([string]$Name,[string[]]$Ids,[switch]$GroupWorkbookRows) {
        $selection=Join-Path $fixture "$Name.json"
        $query=@{account_id='test-account';conversation_id='test-class';message_ids=$Ids}
        [IO.File]::WriteAllText($selection,($query | ConvertTo-Json -Compress),$utf8)
        $batch=& $export -Account test-account -ConversationId test-class -DataDirectory $fixture -OutputName $Name -MessageIdsFile $selection | ConvertFrom-Json
        $sha=(Get-FileHash -LiteralPath (Join-Path $batch.output 'messages.json')).Hash
        & $entry -Directory $batch.output -DataDirectory $fixture -ForSummary -ManifestSha256 $sha -GroupWorkbookRows:$GroupWorkbookRows | ConvertFrom-Json
    }
    $cells=Read-SummarySelection '默认逐格' @('ten')
    Assert-Search ($cells.truncated -and $cells.matches.Count -eq 256 -and $cells.matches[-1].location -ceq '工作表 班级1 · A18') '默认逐格输出发生变化'
    $grouped=Read-SummarySelection '跨表逐行' @('ten') -GroupWorkbookRows
    Assert-Search (-not $grouped.truncated -and $grouped.matches.Count -eq 100 -and $grouped.unreadable_files.Count -eq 0) "跨表分组丢失数据 $($grouped.unreadable_files | ConvertTo-Json -Compress)"
    $index=0
    foreach ($sheet in 1..10) {
        $count=if ($sheet -eq 1) { 37 } else { 7 }
        foreach ($r in 1..$count) {
            $hit=$grouped.matches[$index++]
            $columns=foreach ($col in 'ABCDEFGHIJKLMNO'.ToCharArray()) {
                if ($r -eq 1) { "$col$r=标题$col" } else { "$col$r=组$sheet-$col$r" }
            }
            Assert-Search ($hit.message_id -ceq 'ten' -and $hit.kind -ceq 'xlsx' -and -not $hit.excerpted -and
                $hit.location -ceq "工作表 班级$sheet · 第 $r 行" -and $hit.text -ceq ($columns -join ' | ')) "跨工作表次序或列值不符，表 $sheet 行 $r"
        }
    }
    $edge=Read-SummarySelection '缺项和稀疏列' @('excel','edge','badref') -GroupWorkbookRows
    $sparse=@($edge.matches | Where-Object message_id -eq 'edge')
    Assert-Search ($edge.truncated -and $sparse.Count -eq 4 -and $sparse[0].excerpted -and
        $sparse[0].location -match '第一表 · 第 7 行.*C7 已排除.*E7 公式无缓存.*F7 已排除.*G7 已排除' -and
        $sparse[0].text -ceq 'A7=甲 | D7=42 | Z7=0 | AA7=尾列' -and
        $sparse[1].text -ceq 'B11=99 | C11=12' -and -not $sparse[1].excerpted -and $sparse[2].text -ceq 'A12=21' -and
        $sparse[3].location -ceq '工作表 第二表 · 第 1 行' -and $sparse[3].text -ceq 'A1=下一张') "稀疏行的非空列、缺项或跨表行号不正确 $($edge.unreadable_files | ConvertTo-Json -Compress)"
    $gaps=@($edge.unreadable_files | Where-Object message_id -eq 'edge')
    Assert-Search ($gaps.Count -eq 2 -and $gaps.partial -notcontains $false -and
        ($gaps | Where-Object code -eq 'uncached').location -ceq '工作表 第一表 · 第 7 行 · E7' -and
        ($gaps | Where-Object code -eq 'protected').location -ceq '工作表 第一表 · 第 7 行 · C7' -and
        ($edge.unreadable_files | Where-Object message_id -eq 'badref').code -eq 'invalid' -and
        $edge.matches.message_id -cnotcontains 'badref' -and
        ($edge.matches | Where-Object message_id -eq 'excel').text -ceq 'B2=Roster 第一组 | C2=Roster 第二组 | D2=42' -and
        ($edge | ConvertTo-Json -Depth 6) -notmatch 'EXCLUDED_|BLOCKED_') '保护字段、公式、位置冲突或共享字符串处理错误'
    $capped=Read-SummarySelection '工作表行数' @('rowcap') -GroupWorkbookRows
    Assert-Search ($capped.truncated -and $capped.matches.Count -eq 384 -and $capped.matches[-1].text -ceq 'A384=384' -and
        $capped.unreadable_files[0].partial -and $capped.unreadable_files[0].reason -match '第 385 行') '工作表行数上限或中止位置不符'
    $bytes=Read-SummarySelection '工作表字节' @('bytecap') -GroupWorkbookRows
    $total=0
    foreach ($hit in $bytes.matches) {
        $n=$utf8.GetByteCount($hit.text)
        Assert-Search ($n -le 4096 -and $hit.excerpted -and $hit.text -cmatch '^A\d+=(?:😀)+$') "工作表正文截断或 UTF-8 边界有误 $($hit.location) 共 $n 字节"
        $total+=$n
    }
    Assert-Search ($bytes.truncated -and $total -gt 127KB -and $total -le 128KB -and
        $bytes.unreadable_files[0].reason -match '总量 · 第 1 行' -and $bytes.unreadable_files[-1].reason -match '起未读取') '工作表总字节上限或缺项不符'
    $limited=Read-SummarySelection '长段落' @('longline','budget','later')
    $sum=0
    foreach ($row in $limited.matches) {
        $size=$utf8.GetByteCount($row.text)
        Assert-Search ($size -le 4096 -and $row.text -notmatch '�') '单条文字超过 4096 字节或截断了代理项'
        $sum+=$size
    }
    Assert-Search ($limited.truncated -and $limited.matches[0].excerpted -and $limited.matches[1].text -ceq '第二行仍可读' -and
        $sum -le 128KB -and $sum -gt 127KB -and
        ($limited.unreadable_files | Where-Object message_id -eq 'longline').partial -and
        ($limited.unreadable_files | Where-Object message_id -eq 'budget').partial -and
        ($limited.unreadable_files | Where-Object message_id -eq 'later').code -eq 'limit' -and
        $limited.matches.message_id -cnotcontains 'later') '长段落、总字节或后续跳过文件的缺项不准确'
    $rows=Read-SummarySelection '行数限制' @('over','entries','later')
    Assert-Search ($rows.truncated -and $rows.matches.Count -eq 256 -and $rows.matches[-1].location -match '256' -and
        ($rows.unreadable_files | Where-Object message_id -eq 'over').code -eq 'limit' -and
        ($rows.unreadable_files | Where-Object message_id -eq 'entries').partial -and
        -not ($rows.unreadable_files | Where-Object message_id -eq 'later').partial) '超大附件、条数和未读范围没有标记'
    $raw=@(& pwsh.exe -NoLogo -NoProfile -NonInteractive -File $entry -DataDirectory $fixture -Directory $folder -Search roster)
    Assert-Search ($LASTEXITCODE -eq 0 -and $raw.Count -eq 1) '独立进程未返回单行 JSON'
    $result=$raw[0] | ConvertFrom-Json -DateKind String
    $found=$result.matches
    Assert-Search ($result.conversation_id -ceq 'test-class' -and $result.account_id -ceq 'test-account' -and
        $result.missing_attachments -eq 1 -and $result.incomplete_entries -eq $exported.incomplete_entries -and
        $result.manifest_sha256 -eq (Get-FileHash -LiteralPath (Join-Path $folder 'messages.json')).Hash) '归属、完整性或来源摘要不符'
    Assert-Search (@($found | Where-Object message_id -eq 'base').Count -eq 1 -and
        @($found | Where-Object { $_.kind -eq 'quote' -and $_.message_id -eq 'quote' -and $_.text.Contains('图片说明') }).Count -eq 1 -and
        @($found | Where-Object { $_.kind -eq 'quote' -and $_.message_id -eq 'forward' -and $_.nested_path -ceq '/0/0' }).Count -eq 1 -and
        @($found | Where-Object { $_.kind -eq 'forwarded' -and $_.nested_path -ceq '/0/0' -and $_.text.Contains('原话') }).Count -eq 1) '正文、引文或转发条目错位'
    Assert-Search (@($found | Where-Object { $_.kind -eq 'attachment_name' -and $_.quality -eq 'missing' -and $_.nested_path -ceq '/0/2' }).Count -eq 1 -and
        @($found | Where-Object { $_.kind -eq 'attachment_name' -and $_.message_id -eq 'excel' }).Count -eq 1) '原附件名或缺失附件名不在结果中'
    foreach ($rule in @(
        @('txt','txt','第 2 行',''),@('md','forward','第 2 行','/0/1'),@('docx','word','第 2 段',''),
        @('xlsx','excel','本周分组 · B2',''),@('xlsx','excel','本周分组 · C2',''),
        @('pdf','pdf','第 1 页',''),@('ocr','notice','OCR','')
    )) {
        $row=@($found | Where-Object { $_.kind -ceq $rule[0] -and $_.message_id -ceq $rule[1] -and $_.location.Contains($rule[2]) -and $_.nested_path -ceq $rule[3] })
        Assert-Search ($row.Count -eq 1 -and $row[0].text -match 'roster' -and
            $row[0].sha256 -eq (Get-FileHash -LiteralPath (Join-Path $folder $row[0].attachment)).Hash) "附件文字、位置或摘要不符 $rule，缺项 $($result.unreadable_files | ConvertTo-Json -Compress)"
    }
    Assert-Search (($found | Where-Object kind -eq 'ocr').quality -eq 'thumbnail' -and $result.truncated -and
        ($result.unreadable_files | Where-Object message_id -eq 'huge').code -eq 'limit' -and
        ($result.unreadable_files | Where-Object message_id -eq 'pdf').reason -match '第 2 页') '未标示图片质量、展开上限或 PDF 空白页'
    foreach ($id in 'dtd','broken','huge','badtext','other') {
        Assert-Search ($result.unreadable_files.message_id -ccontains $id -and $found.message_id -cnotcontains $id) "异常文件被当成可读 $id"
    }
    Assert-Search ($raw[0] -notmatch 'EXCLUDED_STRAY|EXCLUDED_LOCATOR|EXCLUDED_UNSUPPORTED|无关材料' -and $found.message_id -notcontains 'skip') '查询越出导出清单或消息范围'
    $chinese=& $entry @options -Search '分组表' | ConvertFrom-Json
    Assert-Search (@($chinese.matches | Where-Object kind -eq 'ocr').Count -eq 1 -and
        @($chinese.matches | Where-Object attachment_name -eq '分组表 Roster.xlsx').Count -eq 1) '中文 OCR 分词导致分组表检索失效'
    $excluded=& $entry @options -Search 'EXCLUDED_' | ConvertFrom-Json
    Assert-Search ($excluded.matches -is [array] -and $excluded.matches.Count -eq 0) '读取了未登记附件、孤立工作表、公式、未使用的共享字符串或定位字段'
    $many=& $entry @options -Search TOO_MANY | ConvertFrom-Json
    Assert-Search ($many.truncated -and $many.matches.Count -eq 100) '大量命中没有限量或标记截断'
    $literal=& $entry @options -Search '[.*]' | ConvertFrom-Json
    Assert-Search ($literal.matches.Count -eq 1 -and $literal.matches[0].message_id -ceq 'txt') '关键词被作为正则执行'
    $small=Join-Path $fixture 'small.json'
    [IO.File]::WriteAllText($small,'["base","excel","word","txt"]',$utf8)
    $clean=& $export -Chat '合成班群' -DataDirectory $fixture -OutputName '完整资料' -MessageIdsFile $small | ConvertFrom-Json
    $cleanPath=Join-Path $clean.output 'messages.json'
    $cleanHash=(Get-FileHash -LiteralPath $cleanPath).Hash
    $summaryOk=& $entry -Directory $clean.output -DataDirectory $fixture -ForSummary -ManifestSha256 $cleanHash | ConvertFrom-Json
    Assert-Search ($summaryOk.matches.Count -eq 7 -and -not $summaryOk.truncated -and
        $summaryOk.unreadable_files.Count -eq 0) '完整资料误报截断或缺失'
    $cliRows=@(& pwsh.exe -NoProfile -NoLogo -NonInteractive -File $entry -ForSummary -GroupWorkbookRows -DataDirectory $fixture -Directory $clean.output -ManifestSha256 $cleanHash)
    Assert-Search ($LASTEXITCODE -eq 0 -and $cliRows.Count -eq 1) '按行总结未返回单一 JSON'
    $mixed=$cliRows[0] | ConvertFrom-Json -DateKind String
    Assert-Search ($mixed.matches.Count -eq 5 -and -not $mixed.truncated -and $mixed.unreadable_files.Count -eq 0 -and
        ($mixed.matches | Where-Object kind -eq 'xlsx').location -ceq '工作表 本周分组 · 第 2 行' -and
        @($mixed.matches | Where-Object kind -eq 'docx').Count -eq 2 -and
        @($mixed.matches | Where-Object kind -eq 'txt').Count -eq 2) '独立进程按行总结影响其他资料或误报缺项'
    $original=[IO.File]::ReadAllBytes($cleanPath)
    try {
        foreach ($mode in 'range','message_ids') {
            $unbound=$utf8.GetString($original) | ConvertFrom-Json -DateKind String
            $unbound.selection_mode=$mode
            if ($mode -eq 'range') { $unbound.selected_message_ids=$null }
            else { $unbound.archive_sha256=$null }
            [IO.File]::WriteAllText($cleanPath,($unbound | ConvertTo-Json -Depth 64),$utf8)
            $changed=(Get-FileHash -LiteralPath $cleanPath).Hash
            Assert-Blocked { & $entry -Directory $clean.output -DataDirectory $fixture -ForSummary -ManifestSha256 $changed } 'E_SUMMARY_EXPORT_CHANGED'
        }
    } finally { [IO.File]::WriteAllBytes($cleanPath,$original) }
    $ok=& $entry -Directory $clean.output -DataDirectory $fixture -Search '分组表' | ConvertFrom-Json
    Assert-Search ($ok.display_name -ceq '合成班群' -and $ok.matches.Count -eq 2 -and -not $ok.truncated -and
        -not $ok.missing_attachments -and -not $ok.incomplete_entries -and $ok.unreadable_files.Count -eq 0) '完整检索误报缺项或混入其他导出'
    Assert-Blocked { & $entry @options -Search '  ' } 'Search'
    Assert-Blocked { & $entry -Directory $fixture -DataDirectory $fixture -Search roster } 'E_PACKAGE_PATH'
    $link=Join-Path $fixture 'exports/alias'
    $j=New-Item -ItemType Junction -Path $link -Target $folder
    try {
        Assert-Blocked { & $entry -Directory $link -DataDirectory $fixture -Search roster } 'E_PACKAGE_PATH'
        Assert-Blocked { & $entry -Directory $link -DataDirectory $fixture -ForSummary -ManifestSha256 $hash } 'E_PACKAGE_PATH'
    } finally {
        if ($j.LinkType -eq 'Junction' -and $j.FullName -ceq $link) { Remove-Item -LiteralPath $link -Force }
    }
    $path=Join-Path $folder $literal.matches[0].attachment
    [IO.File]::AppendAllText($path,'tampered',$utf8)
    Assert-Blocked { & $entry @options -Search roster } 'E_PACKAGE_HASH'
    Assert-Blocked { & $entry @options -ForSummary -ManifestSha256 $hash } 'E_PACKAGE_HASH'
    Assert-Search (@(Get-ChildItem -LiteralPath (Join-Path $fixture 'exports') -File).Count -eq 0) '检索意外创建了文件'
    'Material search and summary passed: pinned selection, workbook rows and cells, document locations, nested attachments, image exclusion, gaps, limits, signature and path checks, and ordinary Windows OCR.'
} finally {
    $resolved=(Resolve-Path -LiteralPath $fixture).ProviderPath
    if (-not $resolved.Equals($fixture,[StringComparison]::OrdinalIgnoreCase) -or
        -not [IO.Path]::GetDirectoryName($resolved).Equals($base,[StringComparison]::OrdinalIgnoreCase)) { throw '合成材料清理越界' }
    Remove-Item -LiteralPath $resolved -Recurse -Force
}
