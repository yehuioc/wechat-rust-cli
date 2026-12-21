# 只读项目内临时合成库。用实际 CLI、转发 XML、附件 XML 和连续两次刷新验证归属、证据及人工编辑。
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot '../scripts/env.ps1')
. (Join-Path $PSScriptRoot '../scripts/project-tasks.ps1')
$tmp=Join-Path $projectRoot '.tmp'
$sandbox=Join-Path $tmp ('project-delivery-'+[guid]::NewGuid().ToString('N'))
$scripts=Join-Path $sandbox 'scripts'
$tests=Join-Path $sandbox 'tests'
$data=Join-Path $sandbox 'data'
$dir=Join-Path $data 'agenda'
$agendaFile=Join-Path $dir 'agenda.json'
$projectName='星岸大学流光计划项目'
$action=Join-Path $projectRoot 'scripts/project-task-action.ps1'
$cli=Join-Path $projectRoot 'target/x86_64-pc-windows-msvc/release/wechat-cli.exe'
function Assert-Delivery($Ok,$Reason) { if (-not $Ok) { throw $Reason } }
function Read-Sample {
    & (Join-Path $scripts 'update-agenda.ps1') -AgendaDirectory $dir -UseArchive -ProjectOnly -CliPath (Join-Path $scripts 'guard.ps1') | Out-Null
    $payload=ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($agendaFile)) -DateKind String -Depth 96
    if ($payload.project_snapshot.refresh_state -ne 'archive') { throw "合成项目未成功刷新 $($payload.project_snapshot.error)" }
    $payload
}
function Add-Sample([string]$Phase) {
    $python=@'
import datetime as dt, json, pathlib, sqlite3, sys
db = sqlite3.connect(pathlib.Path(sys.argv[1]) / 'wechat.sqlite3')
def stamp(time):
    return int(dt.datetime.fromisoformat('2026-10-14T'+time+'+08:00').timestamp()*1000)
def add(chat, seq, time, body, outgoing=False, kind='text'):
    ts=stamp(time)
    m=dict(account_id='sample',conversation_id=chat,id='item-'+str(seq),timestamp_ms=ts,
        sequence=seq,direction='outgoing' if outgoing else 'incoming',kind=kind,text=body,media=[],
        sender_id='self' if outgoing else 'peer',sender_name='本人' if outgoing else '合成联系人')
    db.execute('INSERT INTO messages VALUES(?,?,?,?,?,?,?)',('sample',chat,m['id'],ts,seq,json.dumps(m),ts))
def file(name):
    return '<msg><appmsg><type>6</type><title>'+name+'</title></appmsg></msg>'
rows=[
 ('09:27:10','组长，计划有变'),
 ('09:29:04','然后你这边，你把你本地的代码打包下，发给我，然后我先放到演示服务器上，先能跑然后演示下'),
 ('12:00:10','现在就发吗',True),
 ('12:01:12','要你的代码'),
 ('12:01:20','不是项目文档'),
 ('12:01:32','好的我以为是一起打包发过去',True),
 ('12:02:15',file('校园流光计划-前后端v3.2-模块v1-20261013.zip'),True,'other'),
 ('12:03:19','我这边要部署在临时环境演示先'),
 ('17:30:04','部署好了，组长和负责测试运维的同学'),
 ('17:30:09','花点时间把整个流程测试一下'),
 ('17:30:15','ok',True),
 ('17:31:21','因为你们改不了代码，然后整理出问题清单'),
 ('17:31:37','等会下课就回去测试',True),
 ('17:32:13','主要是明显的致命BUG'),
 ('17:32:31','边缘case也可以注意下'),
 ('20:34:11',file('问题清单_10.14.xlsx'),True,'other'),
 ('20:34:32','乙同学测试的',True),
 ('20:35:01','[强][强]')]
if sys.argv[2]=='group':
    for chat,kind in [('group','group'),('peer','friend')]:
        c=dict(account_id='sample',id=chat,display_name=chat,kind=kind,identity_verified=True)
        db.execute('INSERT INTO conversations VALUES(?,?,?,?)',('sample',chat,chat,json.dumps(c)))
        db.execute('INSERT INTO conversation_roster VALUES(?,?)',('sample',chat))
    parts=[]
    for i in [0,1,8,9,11,13,14]:
        time,body=rows[i][:2]
        when=(f'<sourcetime>2026-10-14 {time[:5]}</sourcetime>' if i==11 else
              f'<srcMsgCreateTime>{stamp(time)//1000}</srcMsgCreateTime>')
        parts.append(f'<dataitem datatype="1"><sourcename>通讯录以外的昵称</sourcename>{when}<datadesc>{body}</datadesc><messageuuid>id-{i}</messageuuid></dataitem>')
    add('group',1,'20:58:54','<msg><appmsg><type>19</type><title>合成转发</title><recordinfo><datalist>'+''.join(parts)+'</datalist></recordinfo></appmsg></msg>',True,'other')
elif sys.argv[2]=='demo-request':
    add('peer',30,'06:12:08','组长，麻烦把检索页面截几张图发到群里，介绍一下操作过程，艾特示例乙老师。')
    add('peer',50,'06:12:47','示例乙老师昨天没参会，看不到网页效果比较着急')
    add('peer',51,'06:12:48','[微笑]',False,'other')
    add('peer',31,'06:38:12','可以，我稍后发图',True)
elif sys.argv[2]=='demo-group':
    add('group',32,'08:15:02',None,False,'image')
    for i in range(33,38):
        add('group',i,'08:15:02',None,True,'image')
    add('group',38,'08:15:07','用户在网页输入关键词，点击检索后加载索引，结果显示在右侧。',True)
    add('group',39,'08:15:17','@示例乙\u2005',True)
    add('group',40,'08:15:30','[赞]')
    add('group',41,'08:15:32','谁来验收一下哈哈')
else:
    for i,row in enumerate(rows):
        add('peer',i+1,*row)
db.commit()
db.close()
'@
    $python | & python -X utf8 -B - $data $Phase
    Assert-Delivery ($LASTEXITCODE -eq 0) '合成库初始化失败'
}
try {
    foreach ($folder in $scripts,$tests,$dir) { [void][IO.Directory]::CreateDirectory($folder) }
    foreach ($file in 'update-agenda.ps1','agenda-cli-read.ps1','agenda-events.ps1','agenda-interviews.ps1',
        'project-agenda-source.ps1','project-tracking-store.ps1','project-changes.ps1','project-personal.ps1','project-work.ps1','project-tasks.ps1','project-delivery.ps1') {
        Copy-Item -LiteralPath (Join-Path $projectRoot "scripts/$file") -Destination $scripts
    }
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'project-task-integration.ps1') -Destination $tests
    [IO.File]::WriteAllText((Join-Path $scripts 'guard.ps1'),"throw '不应刷新真实来源'")
    [IO.File]::WriteAllText((Join-Path $scripts 'export-chat.ps1'),@'
param($Account,$ConversationId,$Since,[switch]$RecordsOnly)
$root=(Get-Item -LiteralPath $PSScriptRoot).Parent
if ($root.Name -notmatch '^project-delivery-[a-f0-9]{32}$' -or $Account -cne 'sample' -or $ConversationId -cnotin 'group','peer' -or -not $RecordsOnly) { throw '超出合成读取范围' }
& (Join-Path $root.Parent.Parent.FullName 'scripts/export-chat.ps1') @PSBoundParameters -DataDirectory (Join-Path $root.FullName 'data')
'@)
    $config=@{schema_version=2;projects=@(@{name=$projectName;account='sample';since='2026-10-01T00:00:00+08:00';enabled=$true
        targets=@(@{configured_name='group';kind='group';chat='group'},@{configured_name='peer';kind='direct';chat='peer'})})}
    [IO.File]::WriteAllText((Join-Path $dir 'project-sources.json'),(ConvertTo-Json $config -Depth 10))
    & $cli --data-dir $data list --cached | Out-Null
    Assert-Delivery ($LASTEXITCODE -eq 0) 'CLI 无法初始化临时库'
    Add-Sample 'group'
    $old=Read-Sample
    Assert-Delivery ($old.project_tasks.Count -eq 2 -and -not @($old.project_tasks | Where-Object ownership -eq mine).Count) '只有转发时不应认领、拆出前因或推断已交'
    $codeId=($old.project_tasks | Where-Object title -match '代码$').id
    $issues=$old.project_tasks | Where-Object title -match '问题清单$'
    $issueId=$issues.id
    $issues.title=$projectName+' · 清单'
    $wrong=$issues.PSObject.Copy()
    $wrong.title=$projectName+' · 因为你们改不了代码'
    $wrong.id=Get-ProjectTaskKey @('sample',$projectName,'group','item-1','因为你们改不了代码',$issues.origins[0].nested_path)
    $old.project_tasks+=@($wrong)
    [IO.File]::WriteAllText($agendaFile,(ConvertTo-Json $old -Depth 96))
    & $action -AgendaDirectory $dir -TaskId $issueId -Action claim | Out-Null
    & $action -AgendaDirectory $dir -TaskId $issueId -Action plan -Date '2026-10-15' | Out-Null
    & $action -AgendaDirectory $dir -TaskId $issueId -Action work -PrepareOnly | Out-Null
    $draft=Join-Path $dir "工作底稿/$issueId.txt"
    [IO.File]::AppendAllText($draft,'保留手写内容')
    Add-Sample 'direct'
    foreach ($round in 1..2) {
        $result=Read-Sample
        $tasks=@($result.project_tasks)
        $code=$tasks | Where-Object id -ceq $codeId
        $issues=$tasks | Where-Object id -ceq $issueId
        Assert-Delivery ($tasks.Count -eq 2 -and $code -and $issues) '转发与原私聊未合并，旧任务标识丢失，或残留错误拆分'
        foreach ($task in $tasks) {
            Assert-Delivery ($task.ownership -eq 'mine' -and $task.delivery_status -eq 'submitted' -and $task.personal.status -eq 'submitted' -and -not $task.accepted_at -and -not $task.date) '原私聊附件未确认为本人已交，或误判为验收、截止'
            Assert-Delivery (@($task.origins | Where-Object message_kind -eq file).Count -eq 1 -and @($task.origins | Where-Object nested_path).Count -ge 1) '遗失原私聊附件或转发出处'
        }
        Assert-Delivery ($code.title -match '打包.*代码' -and $code.next_step -match '对方.*部署' -and ($code.requirements -join '') -match '不是项目文档' -and $code.submitted_at -match '12:02') '代码交付用途、纠正或实际提交时间未保留'
        Assert-Delivery ($issues.title -match '整理问题清单$' -and $issues.next_step -match '本人已转交' -and $issues.tested_by -eq '乙同学' -and $issues.submitted_at -match '20:34') '问题清单转交和测试者未区分'
        Assert-Delivery (($issues.origins.source -join '') -match '整个流程' -and ($issues.requirements -join '') -match '致命BUG' -and ($issues.requirements -join '') -match '边缘case' -and '[强][强]' -cin $issues.origins.source) '缺少测试范围、关注点或后续回复'
        Assert-Delivery ($issues.personal.planned_date -eq '2026-10-15') '刷新覆盖了人工动手日'
        & $action -AgendaDirectory $dir -TaskId $issueId -Action work -PrepareOnly | Out-Null
        $content=[IO.File]::ReadAllText($draft)
        Assert-Delivery ($content.Contains('保留手写内容') -and $content.Contains('乙同学测试的')) '底稿人工内容或新增材料丢失'
        if ($round -eq 1) { $first=$content } else { Assert-Delivery ($first -ceq $content) '二次增量写入已存在的材料' }
    }
    $verification=& (Join-Path $tests 'project-task-integration.ps1') -AgendaPath $agendaFile -ProjectName $projectName -ProjectAlias '校园流光计划' | ConvertFrom-Json
    Assert-Delivery ($verification.passed -and $verification.counts.submitted_with_later_outgoing_file -eq 2) '原始归档核验未能支持两次提交'
    Add-Sample 'demo-request'
    $pending=(Read-Sample).project_tasks | Where-Object title -match '演示截图和说明$'
    Assert-Delivery ($pending.ownership -eq 'mine' -and $pending.evidence_status -eq 'open' -and $pending.origins.Count -eq 2) '口头承诺与实际提交未区分'
    $demoId=$pending.id
    & $action -AgendaDirectory $dir -TaskId $demoId -Action work -PrepareOnly | Out-Null
    $demoDraft=Join-Path $dir "工作底稿/$demoId.txt"
    [IO.File]::AppendAllText($demoDraft,'保留演示手记')
    Add-Sample 'demo-group'
    foreach ($round in 1..2) {
        $result=Read-Sample
        $demo=$result.project_tasks | Where-Object id -ceq $demoId
        Assert-Delivery ($result.project_tasks.Count -eq 3 -and $demo.personal.status -eq 'submitted' -and
            $demo.delivery_status -eq 'submitted' -and $demo.submission_kind -eq 'demo_screenshots' -and -not $demo.accepted_at -and
            $demo.delivery_events[0].message_id -ceq 'item-39' -and -not $demo.date) '截图说明提交、实际尾项时间或验收边界异常'
        $pictures=@($demo.origins | Where-Object message_kind -eq image)
        Assert-Delivery ($demo.origins.Count -eq 9 -and $pictures.Count -eq 5 -and
            ($pictures.message_id -join ',') -ceq 'item-33,item-34,item-35,item-36,item-37' -and
            @($pictures.timestamp_ms | Sort-Object -Unique).Count -eq 1) '同秒图片来源被合并、错联或丢失'
        Assert-Delivery ($demo.origins[0].source -match '检索页面' -and $demo.origins[-2].source -match '关键词' -and
            $demo.origins[-1].source -match '@示例乙' -and $demo.next_step -match '5 张图片') '要求、说明、提醒或材料数量缺失'
        & $action -AgendaDirectory $dir -TaskId $demoId -Action work -PrepareOnly | Out-Null
        $content=[IO.File]::ReadAllText($demoDraft)
        Assert-Delivery ($content.Contains('保留演示手记') -and [regex]::Matches($content,'图片消息，内容及原件质量待核对').Count -eq 5) '手记或图片引用缺失、重复'
        if ($round -eq 1) { $firstDemo=$content } else { Assert-Delivery ($firstDemo -ceq $content) '演示任务重复写入相同依据' }
    }
    $verification=& (Join-Path $tests 'project-task-integration.ps1') -AgendaPath $agendaFile -ProjectName $projectName -ProjectAlias '校园流光计划' | ConvertFrom-Json
    Assert-Delivery ($verification.passed -and $verification.counts.outgoing_image_origins -eq 5 -and
        $verification.counts.submitted_with_demo_batch -eq 1 -and $verification.counts.submitted_with_later_outgoing_file -eq 2) '原始归档核验未能独立支持图片与文件两类交付'
    'project-delivery passed'
} finally {
    $actual=(Get-Item -LiteralPath $sandbox -ErrorAction SilentlyContinue)
    if ($actual -and $actual.Parent.FullName -eq $tmp -and $actual.Name -match '^project-delivery-[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $actual.FullName -Recurse -Force
    }
}
