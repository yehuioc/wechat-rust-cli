# 非周期交付没有报告日期可作关联键。先核实要求和原私聊，再按会话内的顺序关联文件。
function Get-ProjectDeliveryRequest([string]$Text) {
    if ($Text -notmatch '打包|问题清单' -or (Test-ProjectTaskUncertain $Text) -or
        $Text -match '^(?:我|本人)(?:要|负责|会|来|先|把|这边)|(?:请|让|由).{1,6}同学.{0,10}(?:打包|整理)' -or
        $Text -match '^(?:转发|转述|引用|摘录|举例|例如|他说|她说|[“「『>])|(?:不要|不用|不必|无需|取消|暂缓|不需要|别).{0,15}(?:打包|整理|发送|发给|提交)') { return }
    if ($Text -match '(?:代码|源码).{0,8}打包.{0,10}(?:发给我|发我|给我|交给我|传给我|提交)|打包.{0,12}(?:代码|源码).{0,10}(?:发给我|发我|给我|交给我|传给我|提交)') { return 'package' }
    if ($Text -match '整理(?:出|一份|一下)?问题清单') { return 'issues' }
}

function Get-ProjectDeliveryFile([string]$Name) {
    if ($Name -match '模板|样例|示例|参考|空表|备份|草稿|旧版|未完成|项目文档') { return }
    if ($Name -match '(?:前后端|前端|后端|代码|源码|工程|source|src).*\.(?:zip|7z|rar|tar\.gz)$') { return 'package' }
    if ($Name -match '问题清单[^\\/]*\.(?:xlsx?|csv|ods|docx?|pdf)$') { return 'issues' }
}

function Get-ProjectDeliveryLinks([object[]]$Ordered,[string[]]$Projects,[object[]]$ProjectTargets) {
    $links=@{}
    $chats=[hashtable]::new([StringComparer]::Ordinal)
    $copies=[Collections.Generic.List[object]]::new()
    $requests=[Collections.Generic.List[object]]::new()
    $demos=[Collections.Generic.List[object]]::new()
    $files=[Collections.Generic.List[object]]::new()
    $position=-1
    foreach ($m in $Ordered) {
        $position++
        if (-not $m.timestamp_ms -or -not $m.account -or -not $m.conversation_id -or -not $m.message_id -or -not $m.text) { continue }
        if ($m.kind -eq 'direct' -and -not $m.nested_path) {
            $key=Get-ProjectTaskKey @($m.account,$m.project,$m.conversation_id)
            if (-not $chats.ContainsKey($key)) { $chats[$key]=[Collections.Generic.List[object]]::new() }
            $stream=$chats[$key]
            $stream.Add($m)
            if ($m.message_kind -eq 'file') {
                if ($m.text -match '问题清单|(?:代码|源码).*\.(?:zip|7z|rar|tar\.gz)$') { $files.Add($m) }
                continue
            }
            if ($m.direction -ne 'incoming' -or $m.message_kind -eq 'quote') { continue }
            if ($m.message_kind -eq 'text' -and $m.text -match '截') {
                $demo=Get-ProjectDemoRequest $m
                if ($demo) {
                    $demo | Add-Member index $position
                    $demos.Add($demo)
                    continue
                }
            }
            $type=Get-ProjectDeliveryRequest $m.text
            if (-not $type) { continue }
            $requests.Add([pscustomobject]@{message=$m;type=$type;chat=$key;index=$stream.Count-1
                copies=@();file=$null;fileIndex=-1;task=$null})
        } elseif ($m.kind -eq 'group' -and $m.nested_path -and $m.time_precision -ne 'day' -and $m.text -match '打包|问题清单') {
            $copies.Add($m)
        }
    }
    # 同文不等于同一来源。只接收同项目、同账号、原消息时间和正文均唯一的私聊要求。
    # 转发名可能是昵称而好友名是备注，名称不同时还需要同一个包内的另一个独立要求印证。
    $pairs=@(foreach ($copy in $copies) {
        $unit=if ($copy.time_precision -eq 'minute') { 60000 } else { 1000 }
        $matchesDirect=@($requests | Where-Object {
            $_.message.project -ceq $copy.project -and $_.message.account -ceq $copy.account -and
            $_.message.text.Trim() -ceq $copy.text.Trim() -and
            [Math]::Floor($_.message.timestamp_ms/$unit) -eq [Math]::Floor($copy.timestamp_ms/$unit)
        })
        if ($matchesDirect.Count -ne 1) { continue }
        $request=$matchesDirect[0]
        if (@(Get-ProjectTaskDeliveries $copy.text $copy.project).Count -ne 1) { continue }
        [pscustomobject]@{request=$request;copy=$copy}
    })
    foreach ($pair in $pairs) {
        $r=$pair.request
        $copy=$pair.copy
        $packet=@($pairs | Where-Object { $_.request.chat -ceq $r.chat -and $_.copy.conversation_id -ceq $copy.conversation_id -and
            $_.copy.message_id -ceq $copy.message_id -and $_.copy.sender -ceq $copy.sender })
        if (@($packet | Where-Object { $_.request -eq $r }).Count -ne 1) { continue }
        $corroborated=$copy.sender -and @($packet | Where-Object { $_.request.type -ne $r.type }).Count -gt 0
        if ($corroborated -or ($copy.time_precision -ne 'minute' -and $copy.sender -and $copy.sender -ceq $r.message.sender)) {
            $r.copies+=@($copy)
        }
    }
    # 文件名也可能触发通用规则。当前项目有相应要求时，跨会话的同名文件不得绕过核验。
    foreach ($file in $files) {
        $type=if ($file.text -match '问题清单') { 'issues' } else { 'package' }
        if (@($requests | Where-Object { $_.type -eq $type -and $_.message.account -ceq $file.account -and
            $_.message.project -ceq $file.project }).Count) {
            $links[$file]=[pscustomobject]@{type='unmatched_file'}
        }
    }
    foreach ($r in $requests) {
        $m=$r.message
        $stream=$chats[$r.chat]
        $candidates=@(for ($i=$r.index+1;$i -lt $stream.Count;$i++) {
            $f=$stream[$i]
            if ($f.timestamp_ms-$m.timestamp_ms -gt 43200000) { break }
            if ($f.direction -ne 'outgoing' -or $f.timestamp_ms -le $m.timestamp_ms -or
                $f.message_kind -ne 'file' -or -not $f.attachment_name -or (Get-ProjectDeliveryFile $f.attachment_name) -ne $r.type) { continue }
            if ($r.type -eq 'package' -and -not (Test-ProjectTaskProjectMention $f $f.attachment_name $Projects)) { continue }
            if ($r.type -eq 'issues' -and $f.attachment_name -notmatch '^问题清单[\d._()（） v年月日-]*\.(?:xlsx?|csv|ods|docx?|pdf)$' -and
                -not (Test-ProjectTaskProjectMention $f $f.attachment_name $Projects)) { continue }
            $prior=@($requests | Where-Object { $_.chat -ceq $r.chat -and $_.type -eq $r.type -and
                $_.message.timestamp_ms -lt $f.timestamp_ms -and $f.timestamp_ms-$_.message.timestamp_ms -le 43200000 })
            if ($prior.Count -eq 1) { $i }
        })
        $named=Test-ProjectTaskProjectMention $m $m.text $Projects
        if (-not $r.copies.Count -and -not $named -and -not ($r.type -eq 'package' -and $candidates.Count -eq 1)) { continue }
        $links[$m]=$r
        foreach ($copy in $r.copies) { $links[$copy]=$r }
        if ($candidates.Count -eq 1) {
            $r.fileIndex=$candidates[0]
            $r.file=$stream[$r.fileIndex]
            $links[$r.file]=$r
        }
        $r | Add-Member stream $stream
    }
    if ($demos.Count) { Set-ProjectDemoLinks $demos $Ordered $links $ProjectTargets }
    $links
}

function Get-ProjectDemoRequest($Message) {
    $t=$Message.text.Trim()
    if (-not $Message.project -or -not (Get-ProjectTaskReference $Message) -or
        $t -notmatch '截(?:取|一下|个|几张|多张|些|[一二两三四五六七八九十\d]+张)?(?:屏|图)|截.{0,8}张.{0,8}图' -or
        $t -notmatch '说明|讲解|解释|介绍|描述|说(?:一?下|说|[几两]句)|讲(?:一?下|讲)' -or
        $t -match '^(?:转述|转发|引用|例如|举例|他说|她说|我(?:来|会|负责|要|把|先)|[“「『>])|(?:不要|无需|不必|不用|别(?!的)|取消|暂缓|不需要).{0,18}(?:截|发|说明)|(?:让|请|由).{0,8}(?:他|她|同学).{0,8}截' -or
        (Test-ProjectTaskUncertain $t)) { return }
    $destination=[regex]::Match($t,'(?<![开研触引启转出派])(?:发(?:送)?|传|贴|放)(?:一?下)?(?:到|至|在|给|进)?\s*[“「【"]?(?<group>[^截，,。；;\s“”「」【】"]{0,32}?群)')
    if (-not $destination.Success) { return }
    $target=$destination.Groups['group'].Value
    if ($target -in '群','咱们群','我们群','咱们的群','我们的群') { $target='' }
    $mentions=@([regex]::Matches($t,'(?:艾特|[@＠])(?:一下|下)?\s*(?<name>[\p{L}\p{N}_-]{1,32}?)(?=(?:看一?下|一?下)?(?:[，,。；;！!\s、）)]|$))') |
        ForEach-Object { $_.Groups['name'].Value } | Select-Object -Unique)
    $minimum=1
    if ($t -match '(?<num>\d{1,3}|[一二两三四五六七八九十几多])\s*张') {
        $n=$Matches.num
        $minimum=if ($n -match '^\d+$') { [Math]::Max(1,[int]$n) } elseif ($n -in '几','多','两') { 2 } else { '一二三四五六七八九十'.IndexOf($n)+1 }
    }
    if ($t -match '(回答|回复|操作|加载|查询|检索|上传|提交)前.{0,8}\1中.{0,8}\1(?:后|完|结束)') { $minimum=[Math]::Max($minimum,3) }
    [pscustomobject]@{type='demo';message=$Message;target=$target;minimum=$minimum;mentions=$mentions
        needsMention=$t -match '艾特|[@＠]';promise=$null;batch=$null;ambiguous=$false}
}

function Get-ProjectDemoNamePattern([string]$Name) {
    # 仅允许省略明确的称呼。保留完整姓名，不裁姓、不按包含关系匹配。
    if ($Name -cmatch '^(?<person>[\p{IsCJKUnifiedIdeographs}]{2,6})(?<title>老师|教授|导师)$') {
        return [regex]::Escape($Matches.person)+'(?:'+[regex]::Escape($Matches.title)+')?'
    }
    [regex]::Escape($Name)
}

function Test-ProjectDemoContext($Demo,[string]$Text) {
    # 只跨过同一人说明为何看不到演示的补述，每个分句都需有依据。
    $reason=$Text.Trim() -replace '^(?:因为|由于|主要是|毕竟|原因是)\s*',''
    foreach ($name in $Demo.mentions) {
        $who=Get-ProjectDemoNamePattern $name
        if ($reason -cmatch ('^'+$who+'(?=[，,\s]|昨天|昨晚|上次|上回|当时|之前|今天|前天|这次|一直|现在|没|未|想|看|不|还|无法)')) {
            $reason=$reason.Substring($Matches[0].Length)
            break
        }
    }
    $reason=$reason -replace '^(?:他|她|对方|这位老师|老师)',''
    $related=$false
    foreach ($clause in ($reason -split '[，,。；;！!\r\n]+')) {
        $part=$clause.Trim() -replace '^(?:所以|昨天|昨晚|晚上|上次|上回|当时|之前|今天|前天|这次|一直|现在|也|都|还|暂时|就)+',''
        $part=$part -replace '\s*(?:所以)?(?:他|她)?(?:有些|有点|比较|很|挺|特别)?(?:着急|急|担心)(?:了|的)?[啊呀]?$',''
        if (-not $part) { continue }
        if ($part -match '^(?:没|没能|未|未能|没有|不能|无法)(?:来|参会|到场|参加|参与|出席|赶上)(?:我们|本次|这次|的)*(?:会议|开会|演示|展示|例会|汇报)?$' -or
            $part -match '^(?:没看到|没看见|没见到|没有看到|未看到|没能看到|看不到|看不见|想看一?下|想看|不了解|不太清楚|不清楚|无法看到)(?:我们|这个|具体|实际|最终|网页|前端|系统|界面|展示|演示|运行|项目|的)*(?:效果|截图|画面|页面|界面|功能|演示|展示)$') {
            $related=$true
        } else { return $false }
    }
    $related
}

function Get-ProjectDemoReply($Demo,$Ordered) {
    $request=$Demo.message
    # 同一私聊里连续指派多组截图时，一句省略对象的承诺不能只按最近一项认领。
    for ($i=$Demo.index-1;$i -ge 0;$i--) {
        $m=$Ordered[$i]
        if ($request.timestamp_ms-$m.timestamp_ms -gt 7200000) { break }
        if ($m.account -cne $request.account -or $m.project -cne $request.project -or $m.conversation_id -cne $request.conversation_id) { continue }
        if ($m.direction -eq 'outgoing') { break }
        if ($m.message_kind -eq 'text' -and $m.text -match '截' -and (Get-ProjectDemoRequest $m)) { return }
    }
    # 使用按原始时间排序的消息。其他会话不会打断这一轮，同一私聊的首个答复不能跳过。
    for ($i=$Demo.index+1;$i -lt $Ordered.Count;$i++) {
        $m=$Ordered[$i]
        $elapsed=$m.timestamp_ms-$request.timestamp_ms
        if ($elapsed -gt 7200000) { return }
        if ($m.account -cne $request.account -or $m.project -cne $request.project -or $m.conversation_id -cne $request.conversation_id) { continue }
        if ($m.kind -ne 'direct' -or $m.nested_path -or $m.quote_text -or $elapsed -le 0) { return }
        if ($m.direction -eq 'outgoing') {
            # 消息 ID 的字典顺序不能证明同一时刻的两句话谁在先。
            for ($j=$i+1;$j -lt $Ordered.Count -and $Ordered[$j].timestamp_ms -eq $m.timestamp_ms;$j++) {
                $other=$Ordered[$j]
                if ($other.account -ceq $request.account -and $other.project -ceq $request.project -and $other.conversation_id -ceq $request.conversation_id) { return }
            }
            if ($m.message_kind -eq 'text') { return $m }
            return
        }
        if ($m.direction -ne 'incoming' -or $elapsed -gt 300000 -or
            ($request.sender_id -and $m.sender_id -and $m.sender_id -cne $request.sender_id)) { return }
        if ($m.message_kind -eq 'other' -and -not $m.text) { continue }
        if ($m.message_kind -in 'other','text' -and $m.text -match '^\s*(?:\[[\p{L}\p{N}]{1,8}\]|[\p{So}\p{Cs}\uFE0F\u200D]){1,12}\s*$') { continue }
        if ($m.message_kind -ne 'text' -or -not (Test-ProjectDemoContext $Demo $m.text)) { return }
    }
}

function Test-ProjectDemoExplanation([string]$Text,[string]$Request) {
    # 示例提问是功能说明的一部分，外层疑问句仍不能证明已作说明。
    $Text=$Text -replace '(提问|输入|询问|发送)\s*[：:]?\s*(?:“[^”\r\n]{1,160}”|「[^」\r\n]{1,160}」|"[^"\r\n]{1,160}")','$1'
    if ($Text -notmatch '页面|界面|前端|网页|网站|客户端|浏览器|小程序|手机端|移动端|系统|用户|功能|截图|图[一二三1-9]' -or
        $Text -match '^\s*(?:转述|转发|引用|例如|举例|他说|她说|[“「『>])|周报|部署包|打包代码|群照片|合影|风景照|随手拍|旅游照|发错|不相关|还没截|稍后发|晚点发|准备发|[?？]') { return $false }
    $inputStep='提问|问题|输入|咨询|问答|查询|搜索|检索|点击|单击|选择|扫码|上传|提交|登录|填写|操作|下单|发送'
    $resultStep='答复|答案|回答|回复|返回|结果|显示|展示|呈现|跳转|反馈|生成|提示|成功|完成|加载'
    if ($Text -notmatch $inputStep -or $Text -notmatch $resultStep) { return $false }
    # 有指定操作时，单凭另一页面的操作说明不能认领。问答交付还要有相应的回答与过程。
    foreach ($topic in '搜索|检索|查询','上传','扫码|扫描','登录|登陆','支付|付款','下单|订单','导出') {
        if ($Request -match $topic -and $Text -notmatch $topic) { return $false }
    }
    if ($Request -match '问答|提问|回复|回答|答复') {
        if ($Text -notmatch '提问|问题|输入|咨询|问答|询问|发送' -or $Text -notmatch '回答|答复|回复|答案|返回结果|生成结果') { return $false }
        if ($Request -match '(?:回答|回复|生成|处理)中|加载|等待' -and
            $Text -notmatch '加载|等待|反馈|思考|生成中|回答中|回复中|处理中|进度|响应中|转圈') { return $false }
    }
    $true
}

function Get-ProjectDemoBatches($Demo,$Groups,$Targets) {
    $request=$Demo.message
    $promise=$Demo.promise
    $day=(Get-ProjectTaskReference $request).Date
    if ($Demo.needsMention -and -not $Demo.mentions.Count) { return }
    # 已命名的群必须在绑定范围内唯一。无消息的同名群也会造成歧义。
    $allowed=@($Targets | Where-Object { $_.kind -eq 'group' -and $_.account -ceq $request.account })
    $named=@($allowed | Where-Object configured_name -CEQ $Demo.target)
    $specific=$Demo.target -and ($Demo.target -ne '项目群' -or $named.Count)
    if ($Targets.Count -and $specific -and $named.Count -ne 1) { return }
    foreach ($stream in $Groups.Values) {
        $head=$stream[0]
        if ($head.account -cne $request.account -or $head.project -cne $request.project -or
            ($specific -and $head.group -cne $Demo.target) -or
            ($Targets.Count -and ($head.conversation_id -cnotin $allowed.chat -or ($specific -and $head.conversation_id -cne $named[0].chat)))) { continue }
        for ($i=0;$i -lt $stream.Count;$i++) {
            $first=$stream[$i]
            if ($first.message_kind -ne 'image' -or $first.timestamp_ms -le $promise.timestamp_ms -or
                (Get-ProjectTaskReference $first).Date -ne $day) { continue }
            # 只看同群本人连续发出的一组图片及其紧邻说明和提醒。按消息身份计数，不按秒合并。
            $end=$i
            while ($end -lt $stream.Count -and $stream[$end].message_kind -eq 'image' -and
                $stream[$end].timestamp_ms-$first.timestamp_ms -le 60000) { $end++ }
            $images=@($stream[$i..($end-1)])
            $i=$end-1
            if ($images.Count -lt $Demo.minimum -or $end -ge $stream.Count) { continue }
            $explanation=$stream[$end]
            if ($explanation.message_kind -ne 'text' -or $explanation.timestamp_ms-$first.timestamp_ms -gt 180000 -or
                -not (Test-ProjectDemoExplanation $explanation.text $request.text)) { continue }
            $items=$images+@($explanation)
            if ($Demo.needsMention) {
                $next=$stream[$end+1]
                if ($explanation.text -notmatch '[@＠]' -and $next -and $next.message_kind -eq 'text' -and $next.text -match '^\s*[@＠]' -and
                    $next.text -notmatch '发错|撤回|不用看|不是给|先别看' -and $next.timestamp_ms-$first.timestamp_ms -le 180000) { $items+=@($next) }
                $mentions=$items.text -join ' '
                $actual=@([regex]::Matches($mentions,'(?:^|[\s，,。；;！!])[@＠]\s*([\p{L}\p{N}_-]{1,32})(?=[\s，,。；;！!]|$)') | ForEach-Object { $_.Groups[1].Value })
                if ($actual.Count -ne $Demo.mentions.Count -or [regex]::Matches($mentions,'[@＠]').Count -ne $actual.Count) { continue }
                $matched=@(foreach ($name in $Demo.mentions) {
                    $pattern='^'+(Get-ProjectDemoNamePattern $name)+'$'
                    $hits=@($actual -cmatch $pattern)
                    if ($hits.Count -eq 1) { $hits[0] }
                })
                if (@($matched | Sort-Object -Unique -CaseSensitive).Count -ne $Demo.mentions.Count) { continue }
            }
            if ((Get-ProjectTaskReference $items[-1]).Date -ne $day -or
                @($items | Where-Object { $promise.sender_id -and $_.sender_id -and $_.sender_id -cne $promise.sender_id }).Count) { continue }
            [pscustomobject]@{items=$items;images=$images.Count;explanation=$explanation}
        }
    }
}

function Set-ProjectDemoLinks($Demos,$Ordered,$Links,$Targets) {
    $groups=@{}
    foreach ($m in $Ordered) {
        if ($m.kind -ne 'group' -or $m.direction -ne 'outgoing' -or $m.nested_path -or
            -not $m.conversation_id -or -not $m.message_id -or -not (Get-ProjectTaskReference $m)) { continue }
        $key=Get-ProjectTaskKey @($m.account,$m.project,$m.conversation_id)
        if (-not $groups.ContainsKey($key)) { $groups[$key]=[Collections.Generic.List[object]]::new() }
        $groups[$key].Add($m)
    }
    $claims=@{}
    foreach ($demo in $Demos) {
        $request=$demo.message
        $Links[$request]=$demo
        $reply=Get-ProjectDemoReply $demo $Ordered
        if (-not $reply -or $reply.direction -ne 'outgoing' -or $reply.message_kind -ne 'text' -or
            $reply.timestamp_ms -le $request.timestamp_ms -or $reply.timestamp_ms-$request.timestamp_ms -gt 7200000 -or
            $reply.text -notmatch '^\s*(?:好|行|可以|没问题|收到|ok|我|本人|晚|等|一会|稍后|马上|这就|回头|待会)' -or
            $reply.text -notmatch '^\s*(?:(?:好(?:的|嘞)?|行|可以|没问题|收到|ok)[，,。！!\s]*)?(?:我(?:来|会|先)?|本人)?(?:晚[一点些]+|等[一会下儿]+|一会儿?|稍后|马上|这就|回头|待会儿?)?(?:我来|我|给你|把图|把截图)?(?:发(?:送)?(?:图|截图|到群里?|群里?)?|截(?:图|屏)(?:发群里?)?)[吧哈哦啦！!。.\s]*$') { continue }
        $demo.promise=$reply
        $Links[$reply]=@{type='demo_evidence'}
        $batches=@(Get-ProjectDemoBatches $demo $groups $Targets)
        $demo.ambiguous=$batches.Count -gt 1
        foreach ($batch in $batches) {
            $claims[$batch.explanation]++
            foreach ($item in $batch.items) { $Links[$item]=@{type='demo_evidence'} }
        }
        if ($batches.Count -eq 1) { $demo.batch=$batches[0] }
    }
    foreach ($demo in $Demos) {
        if ($demo.batch -and $claims[$demo.batch.explanation] -ne 1) { $demo.batch=$null; $demo.ambiguous=$true }
    }
}

function New-ProjectDemoTask($Demo) {
    $m=$Demo.message
    $reference=Get-ProjectTaskReference $m
    $origin=New-ProjectTaskOrigin $m $reference
    $origin | Add-Member evidence_role 'demo_request'
    $owner=if ($Demo.promise) { 'mine' } else { 'review' }
    $title='演示截图和说明'
    $task=New-ProjectTaskRecord $origin $m.project $title $title $title $owner
    $task.requirements=@($m.text)
    $due=Get-ProjectTaskDate $m.text $reference
    if ($due -and ($m.text.Substring($due.index+$due.length) -match '^\s*(?:[上下]午|晚上)?(?:\d{1,2}[:：点时]\d{0,2}分?)?\s*(?:之?前|截止|(?:要|务必|记得)?发)' -or
        $m.text.Substring(0,$due.index) -match '(?:截止|最迟|期限)\s*[:：为到至]?\s*$')) {
        $task.date=$due.date; $task.time=Get-ProjectDueClock $m.text $due
    }
    if (-not $Demo.promise) {
        $task.review_reason='缺少本人承诺，需核对截图和说明是否由我负责。'
        $task.next_step=$task.review_reason
        return $task
    }
    $promise=New-ProjectTaskOrigin $Demo.promise (Get-ProjectTaskReference $Demo.promise)
    $promise | Add-Member evidence_role 'demo_promise'
    $task.origins+=@($promise)
    $task.assignment=$promise.source
    if ($Demo.batch) {
        $batch=$Demo.batch
        foreach ($item in $batch.items) {
            $proof=New-ProjectTaskOrigin $item (Get-ProjectTaskReference $item)
            $role=if ($item.message_kind -eq 'image') { 'demo_image' } elseif ($item -eq $batch.explanation) { 'demo_explanation' } else { 'demo_mention' }
            $proof | Add-Member evidence_role $role
            $task.origins+=@($proof)
        }
        Set-ProjectDeliveryStatus $task $proof 'submitted'
        $task.submission_kind='demo_screenshots'
        $task.material_clues=@("「$($proof.group)」中本人发出的 $($batch.images) 张图片及功能说明。")
        $mention=if ($Demo.needsMention) { '，并已按要求 @ 提醒' } else { '' }
        $task.next_step="本人已在「$($proof.group)」提交 $($batch.images) 张图片和功能说明$mention。图片内容和验收情况待核对。"
    } elseif ($Demo.ambiguous) {
        $task._needs_review=$true
        $task.review_reason='有多组候选图片或多项相似要求，需核对对应关系。'
        $task.next_step=$task.review_reason
    } else {
        $mention=if ($Demo.needsMention) { '和指定的 @ 提醒' } else { '' }
        $task.next_step="已答应发送，尚未核实同一项目群中的图片、功能说明$mention。"
    }
    $task
}

function Add-ProjectDeliveryContext($Link) {
    $task=$Link.task
    $request=$Link.message
    $type=$Link.type
    $stream=$Link.stream
    $file=$Link.file
    $sent=$file -and @($task.delivery_events | Where-Object {
        $_.status -eq 'submitted' -and $_.conversation_id -ceq $file.conversation_id -and $_.message_id -ceq $file.message_id
    }).Count
    $extra=@($Link.copies)
    $requirements=@($request.text)
    $deployed=$false
    $deploymentContext=$request.text -match '服务器|部署|演示'
    $tester=$null
    # 只取紧邻且与交付有关的补充说明。它们不能自行改期、认领、提交或验收。
    $nearby=($Link.index-4)..($Link.index+6)
    if ($sent) { $nearby+=($Link.fileIndex-5)..($Link.fileIndex+5) }
    foreach ($i in ($nearby | Sort-Object -Unique)) {
        if ($i -lt 0 -or $i -ge $stream.Count) { continue }
        $m=$stream[$i]
        if ($m -eq $request -or $m.message_kind -in 'quote','file' -or -not $m.text) { continue }
        $before=$i -lt $Link.index
        $after=$sent -and $i -gt $Link.fileIndex
        if ($before -and $request.timestamp_ms-$m.timestamp_ms -gt 600000) { continue }
        if (-not $sent -and $m.timestamp_ms-$request.timestamp_ms -gt 600000) { continue }
        if ($after -and $m.timestamp_ms-$file.timestamp_ms -gt 21600000) { break }
        $t=$m.text.Trim()
        if ($m.direction -eq 'incoming' -and -not (Test-ProjectTaskUncertain $t)) {
            if ($type -eq 'package') {
                if ($before -and $t -match '计划有变|调整计划') { $extra+=@($m) }
                elseif (-not $before -and -not $after -and $t -match '^(?:(?:只|需)?要你(?:本地)?的(?:源|代)码|不是(?:项目|技术|设计)?文档)[。！!]*$') { $requirements+=@($t); $extra+=@($m) }
                elseif ($after -and $t -match '部署.{0,15}(?:演示|临时环境)') { $deploymentContext=$true; $extra+=@($m) }
                elseif ($after -and $deploymentContext -and $t -match '^(?:我这边|已经|已)?部署(?:好了|完成|成功)(?:[，,。！!\s]|$)') { $deployed=$true; $extra+=@($m) }
            } elseif (-not $after -and $t -match '(?:流程|负责).{0,8}测试|测试运维|致命.{0,4}(?:BUG|问题)|边缘(?:case|情况)|边界(?:case|情况)') {
                $extra+=@($m)
                if ($t -notmatch '部署好了') { $requirements+=@($t) }
            } elseif ($after -and $i -le $Link.fileIndex+2 -and $m.timestamp_ms-$file.timestamp_ms -le 300000 -and
                $t -match '^(?:\[[\p{L}]{1,8}\]){1,5}$') {
                $extra+=@($m)
            }
        } elseif ($m.direction -eq 'outgoing' -and -not $before) {
            if ($type -eq 'issues' -and $after -and $i -le $Link.fileIndex+2 -and $m.timestamp_ms-$file.timestamp_ms -le 300000 -and
                $t -match '^(?:是|由)?(?<who>[\p{L}\p{N}_]{1,8}同学)(?:负责)?测试的[。！!]*$' -and $t -notmatch '不是|并非|没有') {
                $tester=$Matches.who
                $extra+=@($m)
            } elseif (-not $after -and $type -eq 'package' -and $t -match '现在就发吗|以为.{0,12}打包') { $extra+=@($m) }
            elseif (-not $after -and $type -eq 'issues' -and $t -match '(?:等会|等下|一会).{0,12}测试') { $extra+=@($m) }
        }
    }
    foreach ($m in $extra) {
        if (@($task.origins | Where-Object { $_.conversation_id -ceq $m.conversation_id -and $_.message_id -ceq $m.message_id -and $_.nested_path -ceq [string]$m.nested_path }).Count) { continue }
        $origin=New-ProjectTaskOrigin $m (Get-ProjectTaskReference $m)
        $origin | Add-Member evidence_role $(if ($m.nested_path) {'forwarded_request'} else {'context'})
        $task.origins+=@($origin)
    }
    $task.origins=@($task.origins | Sort-Object timestamp_ms,nested_path)
    $task.requirements=@($task.requirements+$requirements | Select-Object -Unique)
    if ($sent) {
        $task.material_clues=@(@($task.material_clues)+@($file.attachment_name) | Select-Object -Unique)
        $task.submission_kind=if ($tester) { 'relayed' } else { 'file' }
        $task.tested_by=$tester
        if ($tester) { $task.assignment="本人转交问题清单。据本人说明，由$($tester)测试。" }
        $task.deployment_reported=$deployed
    }
}
