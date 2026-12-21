# 仅处理调用方已经授权并标准化的记录；不读取会话、不联网、不写入个人记忆。
# project 是来源分区，不是私聊正文属于该项目的证明。
. (Join-Path $PSScriptRoot 'agenda-events.ps1')
. (Join-Path $PSScriptRoot 'project-delivery.ps1')
$projectTaskChina = [TimeSpan]::FromHours(8)
$projectMovePattern = '改到|改为|改至|改成|(?:改期|调整|延期|推迟|延后|提前)(?:到|至|为)'
$projectTaskDatePattern = '(?<!\d)(?:(?<year>20\d{2})\s*[-年/.]\s*)?(?<month>1[0-2]|0?[1-9])\s*(?(year)[-月/.]|月)\s*(?<day>3[01]|[12]\d|0?[1-9])(?!\d)\s*(?:日|号)?|(?<![\d月])(?<dayonly>3[01]|[12]\d|0?[1-9])\s*(?:日|号)|(?<relative>今天|明天|后天|今晚|明晚)|(?<week>下下|下|本|这|上)?(?:周|星期)(?<weekday>[一二三四五六日天])'
$projectTaskActionPattern = '提交|交付|上交|截止|交齐|交(?:一下|周报|月报|报告)|周报交|写完|发给|发你|发我|发到|发一下|发一份|发送|负责|完成|整理|撰写|编写|制作|准备|汇总|我来做|做(?:一下|一份|组员|本周|这周|上周|下周|周报|月报)|补充|补交|重交|修改|改到|改为|改至|改成|延期|推迟|延后|取消|不用做|不用交|不需要交|已交|已发|已提交|交了|发了|提交了|收到了|收到你'
$projectTaskDeliverablePattern = '(?:接口|前端|后端|硬件|软件|项目|测试|研发|结题|实验|调研|验收|需求|设计|毕业|开题|结项)?(?:周报|月报|日报|工作总结|总结报告|调研报告|验收报告|实验报告|结题报告|测试报告|需求文档|设计文档|技术文档|汇报材料|答辩材料|培训材料|演示视频|演示稿|汇报稿|讲稿|计划书|申请书|报价单|预算表|数据表|图纸|文案|海报|论文|样机|原型|方案|PPT|代码|源码|清单)'
$projectTaskRequirementMarker = '只需要|(?:交付|开发)范围(?:改成|改为|为|是)|(?:交付|开发|功能)要求|要求|内容包括|需包含|需要包含|请包含|请说明|包括|验收(?:标准|条件|要求)?(?:改为|改成|要能|需要|须|要|是)?'

function Get-ProjectTaskKey([string[]]$Parts) {
    $bytes = [Text.Encoding]::UTF8.GetBytes((ConvertTo-Json -InputObject @($Parts) -Compress))
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
}

function Get-ProjectTaskField($Record, [string]$Name) {
    if ($Record -is [Collections.IDictionary]) { return $Record[$Name] }
    $property = $Record.PSObject.Properties[$Name]
    if ($property) { return $property.Value }
}

function Get-ProjectTaskReference($Message) {
    $ms = 0L
    if ([long]::TryParse([string](Get-ProjectTaskField $Message 'timestamp_ms'),[ref]$ms) -and $ms -gt 0 -and $ms -lt 4102444800000) {
        return [DateTimeOffset]::FromUnixTimeMilliseconds($ms).ToOffset($projectTaskChina)
    }
}

function Get-ProjectTaskDate([string]$Text, [Nullable[DateTimeOffset]]$Reference) {
    $dates = @(foreach ($match in [regex]::Matches($Text,$projectTaskDatePattern)) {
        $date = $null
        if ($match.Groups['month'].Success) {
            if (-not $match.Groups['year'].Success -and $null -eq $Reference) { continue }
            $year = if ($match.Groups['year'].Success) { [int]$match.Groups['year'].Value } else { $Reference.Year }
            try {
                $date = [DateTime]::new($year,[int]$match.Groups['month'].Value,[int]$match.Groups['day'].Value)
                if (-not $match.Groups['year'].Success) {
                    if (($Reference.Date-$date).TotalDays -gt 275) { $date = $date.AddYears(1) }
                    elseif (($date-$Reference.Date).TotalDays -gt 275) { $date = $date.AddYears(-1) }
                }
            } catch [ArgumentOutOfRangeException] { continue }
        } elseif ($null -ne $Reference) {
            if ($match.Groups['dayonly'].Success) {
                try { $date = [DateTime]::new($Reference.Year,$Reference.Month,[int]$match.Groups['dayonly'].Value) }
                catch [ArgumentOutOfRangeException] { continue }
            } elseif ($match.Groups['relative'].Success) {
                $date = $Reference.Date.AddDays(@{'今天'=0;'明天'=1;'后天'=2;'今晚'=0;'明晚'=1}[$match.Groups['relative'].Value])
            } else {
                $weekday = @{'一'=1;'二'=2;'三'=3;'四'=4;'五'=5;'六'=6;'日'=0;'天'=0}[$match.Groups['weekday'].Value]
                if ($match.Groups['week'].Success) {
                    $monday = $Reference.Date.AddDays(-(([int]$Reference.DayOfWeek+6)%7))
                    $date = $monday.AddDays((($weekday+6)%7)+@{'上'=-7;'本'=0;'这'=0;'下'=7;'下下'=14}[$match.Groups['week'].Value])
                } else { $date = $Reference.Date.AddDays(($weekday-[int]$Reference.DayOfWeek+7)%7) }
            }
        }
        if ($date) { [pscustomobject]@{date=$date.ToString('yyyy-MM-dd'); index=$match.Index; length=$match.Length} }
    })
    if ($dates.Count -eq 0) { return }
    # 改期只取改期词后的新日期；月份/周次与提交日期分开处理。
    if ($Text -match '(?:不用|不要|无需|不必|不需要|不再).{0,3}(?:改到|改为|改至|改成|改期|调整到|延期|推迟|延后|提前)') { return }
    $revision = [regex]::Match($Text,$projectMovePattern)
    if ($revision.Success) {
        $end=[regex]::Match($Text,'(?:取消|撤销)(?:原定|原先|之前|旧的)')
        $after = @($dates | Where-Object { $_.index -ge ($revision.Index+$revision.Length) -and
            (-not $end.Success -or $end.Index -lt $revision.Index -or $_.index -lt $end.Index) })
        if ($after.Count -eq 1) { return $after[0] }
        return
    }
    $deadline = @($dates | Where-Object {
        $tail = $Text.Substring($_.index+$_.length)
        $head = $Text.Substring(0,$_.index)
        $tail -match '^\s*(?:[(（](?:周|星期)[一二三四五六日天][)）])?\s*(?:上午|中午|下午|晚上|\d{1,2}[:：点时]|前|之前|以前|截止|提交|交齐|上交|交付|交|发|完成)' -or
        $head -match '(?:截止(?:时间)?|提交(?:时间)?|期限|改为|改到|延至|延期到|推迟到)\s*[:：为到至]?\s*$'
    })
    if ($deadline.Count -eq 1) { return $deadline[0] }
    if ($dates.Count -eq 1 -and $Text -notmatch '开会|例会|会议|会面|集合|开个会') { return $dates[0] }
}

function Get-ProjectDueClock([string]$Text,$Due) {
    if (-not $Due) { return }
    $prefix=$Text.Substring($Due.index,$Due.length)
    $tail=$Text.Substring($Due.index+$Due.length)
    $clause=@($tail -split '[，,。；;\r\n]' | Where-Object { $_.Trim() } | Select-Object -First 1)[0]
    if (-not $clause -or $clause -match '开会|例会|会议|会面|集合') { return }
    if ($prefix -match '今晚|明晚' -and $clause -match '^\s*[\d一二两三四五六七八九十]') { $clause='晚上'+$clause }
    Get-AgendaClock $clause
}

function Get-ProjectTaskPeriod([string]$Text,[string]$Deliverable,[Nullable[DateTimeOffset]]$Reference) {
    $period = $null; $explicit = $false; $month = $null
    $m = [regex]::Match($Text,'(?:(?<year>20\d{2})年?)?(?<month>1[0-2]|0?[1-9])月(?!\d{1,2}[日号])(?:份)?(?:第(?<week>[一二三四五六\d]+)周)?')
    if ($m.Success -and ($m.Groups['year'].Success -or $null -ne $Reference)) {
        $year = if ($m.Groups['year'].Success) { [int]$m.Groups['year'].Value } else { $Reference.Year }
        $month = '{0:0000}-{1:00}' -f $year,[int]$m.Groups['month'].Value
        $period = 'month:'+$month
        if ($m.Groups['week'].Success) { $period += '/week:'+$m.Groups['week'].Value }
        $explicit = $true
    }
    if (-not $period -and $Deliverable -match '周报' -and $null -ne $Reference) {
        $monday = $Reference.Date.AddDays(-(([int]$Reference.DayOfWeek+6)%7))
        $week = [regex]::Match($Text,'(?<week>上上|上|本|这|下下|下)周(?=[^，。；;（）()]{0,12}周报)')
        if ($week.Success) { $monday = $monday.AddDays(@{'上上'=-14;'上'=-7;'本'=0;'这'=0;'下'=7;'下下'=14}[$week.Groups['week'].Value]); $explicit = $true }
        $number = [regex]::Match($Text,'第(?<week>[一二三四五六七八九十\d]+)周')
        $period = if ($number.Success) { $explicit=$true; 'year:'+$Reference.Year+'/week:'+$number.Groups['week'].Value } else { 'week:'+$monday.ToString('yyyy-MM-dd') }
    } elseif (-not $period -and $Deliverable -match '月报' -and $null -ne $Reference) {
        $offset = if ($Text -match '上(?:个)?月') { -1 } elseif ($Text -match '下(?:个)?月') { 1 } else { 0 }
        $month = $Reference.AddMonths($offset).ToString('yyyy-MM')
        $period = 'month:'+$month; $explicit = $Text -match '(?:上|下|本|这)(?:个)?月'
    } elseif (-not $period -and $Deliverable -match '日报' -and $null -ne $Reference) {
        $period = 'day:'+$Reference.ToString('yyyy-MM-dd')
    }
    if ($Deliverable -notmatch '周报|月报|日报') {
        $object=[regex]::Escape($Deliverable)
        # 交付轮次来自对象前的明确限定，不把“下周一交”当作下一轮。
        $round=[regex]::Match($Text,"第(?<round>[一二三四五六七八九十百\d]+)轮(?:的)?[^。；;，,\r\n]{0,16}$object")
        if ($round.Success) { $period=$(if ($period) {$period+'/'} else {''})+'round:'+$round.Groups['round'].Value; $explicit=$true }
        elseif (-not $period -and $null -ne $Reference) {
            $week=[regex]::Match($Text,"(?<week>上上|上|本|这|下下|下)周(?:的)?[^。；;，,\r\n]{0,16}$object")
            if ($week.Success) {
                $monday=$Reference.Date.AddDays(-(([int]$Reference.DayOfWeek+6)%7))
                $period='week:'+$monday.AddDays(@{'上上'=-14;'上'=-7;'本'=0;'这'=0;'下'=7;'下下'=14}[$week.Groups['week'].Value]).ToString('yyyy-MM-dd')
                $explicit=$true
            }
        }
    }
    [pscustomobject]@{key=$period; explicit=$explicit; month=$month}
}

function Get-ProjectTaskDeliveries([string]$Text,[string]$Project) {
    # “先做移动端，本周交查询页，后台以后增加”只有中间一项是本轮交付物。
    foreach ($page in [regex]::Matches($Text,'(?:提交|交付|交|负责(?:开发)?|完成)(?<page>[\p{L}\p{N}]{1,12}页(?:面)?)(?=[，,。；;！!？?\s]|$)')) {
        $page.Groups['page'].Value
    }
    foreach ($match in [regex]::Matches($Text,$projectTaskDeliverablePattern,[Text.RegularExpressions.RegexOptions]::IgnoreCase)) {
        $delivery=$match.Value
        $head=($Text.Substring(0,$match.Index) -split '[，,。；;\r\n]')[-1]
        # 纠正对象不产生交付。“不用交”仍由后面的撤销逻辑处理。
        if ($head -match '(?:并非|不是|而非|不含|不包括|不要发|无需发|不必发|不是要|不需要打包|别发)[^，,。；;]{0,12}$') { continue }
        # 约束只说明为什么要做下一项。不能从后半句借来动作，把受限对象也做成一项。
        if ($head -match '(?:因为|由于|鉴于|既然|考虑到|受限于|受制于)[^，,。；;]*$' -and
            $head -notmatch '(?:需要|必须|负责|请|要求).{0,10}(?:提交|整理|编写|交付|开发|制作)') { continue }
        if ($delivery -match '^(?:代码|源码)$' -and $head -match '(?:不能|无法|不允许|没有权限|没权限|改不了|动不了|看不到|拿不到|不能改动).{0,12}$') { continue }
        if ($delivery -eq '清单' -and $head -match '问题$') { $delivery='问题清单' }
        if ($delivery -match '^(?:原型|样机|代码|源码)$') {
            # 有界保留开发对象，防止注册页原型和登录页原型都缩为“原型”。
            $prefix=[regex]::Match($Text.Substring(0,$match.Index),'[\p{L}\p{N}]{0,32}$').Value
            $joined=[regex]::Match($prefix,'(?:原型|样机|代码|源码)(?:和|以及)(?<tail>[\p{L}\p{N}]{1,18})$')
            if ($joined.Success) { $prefix=$joined.Groups['tail'].Value }
            $prefix=$prefix -replace ('^'+[regex]::Escape($Project)+'的?'),''
            if ($delivery -match '代码|源码') { $prefix=$prefix -replace '^(?:(?:你|您)?(?:把|将)|打包|取消|撤销|重交|补交|重新提交)+','' }
            $prefix=$prefix -replace '^(?:(?:(?:我|本人|你|您)?(?:来|会|将)?(?:负责|制作|开发|完成|提交|交付|发送))|(?:上上|上|本|这|下下|下)周的?|第[一二三四五六七八九十百\d]+轮的?|本项目的?|这个|这份|该)+',''
            if ($prefix.Length -in 1..18 -and $prefix -notmatch '请|麻烦|要求|验收|参考|材料|附件|的|不用|不要|可能|如果') { $delivery=$prefix+$delivery }
        }
        $delivery
    }
}

function Test-ProjectTaskProjectMention($Message,[string]$Text,[string[]]$Projects) {
    $name=[string](Get-ProjectTaskField $Message 'project')
    foreach ($alias in @($name)+@(Get-ProjectTaskField $Message 'project_aliases')) {
        if ($alias -and $Text.IndexOf([string]$alias,[StringComparison]::OrdinalIgnoreCase) -ge 0) { return $true }
    }
    # 只有当前输入中唯一的项目核心简称才可使用；不靠好友身份推定项目。
    $core=($name -replace '[\p{L}]{2,12}大学|校园|小组|项目','').Trim()
    if ($core.Length -ge 3 -and $core -cne $name -and $Text.IndexOf($core,[StringComparison]::OrdinalIgnoreCase) -ge 0) {
        $clashing=@($Projects | Where-Object { $_ -cne $name -and $_.Contains($core) })
        if (-not $clashing.Count) { return $true }
    }
    $false
}

function Get-ProjectTaskFilePeriod([string]$FileName,[string]$Delivery) {
    if ($Delivery -notmatch '周报|月报|日报') { return }
    $match=[regex]::Match($FileName,'(?<!\d)(?<year>20\d{2})[-年/.](?<month>1[0-2]|0?[1-9])[-月/.](?<day>3[01]|[12]\d|0?[1-9])(?!\d)')
    if (-not $match.Success) { return }
    try { $date=[DateTime]::new([int]$match.Groups['year'].Value,[int]$match.Groups['month'].Value,[int]$match.Groups['day'].Value) }
    catch [ArgumentOutOfRangeException] { return }
    $key=if ($Delivery -match '周报') { 'week:'+$date.AddDays(-(([int]$date.DayOfWeek+6)%7)).ToString('yyyy-MM-dd') }
        elseif ($Delivery -match '月报') { 'month:'+$date.ToString('yyyy-MM') } else { 'day:'+$date.ToString('yyyy-MM-dd') }
    [pscustomobject]@{key=$key; month=$date.ToString('yyyy-MM'); explicit=$true}
}

function Get-ProjectTaskDeliveryText([string]$Text,[string]$Delivery) {
    @($Text -split '[。；;\r\n]' | Where-Object { $_.IndexOf($Delivery,[StringComparison]::OrdinalIgnoreCase) -ge 0 }) -join '。'
}

function Test-ProjectTaskActionableDelivery($Message,[string]$Text,[string]$Delivery,[string]$Ownership,[bool]$IsFile,[bool]$Inherited) {
    $direction=[string](Get-ProjectTaskField $Message 'direction')
    if ($IsFile) { return $direction -eq 'outgoing' -and $Ownership -eq 'mine' }
    if ($Inherited) { return $true }
    $object=[regex]::Escape($Delivery)
    $action='写(?:个|一份|完)?|编写|撰写|制作|整理|准备|汇总|负责|提交|交付|交|发(?:给|到|我|你|送)|完成|我来做|补交|重交|改为|改到|改至|改成|取消|不用做|不用交|不需要交|已发|收到你'
    if ($Text -notmatch "(?:$action)[^。；;\r\n]{0,30}$object|$object[^。；;\r\n]{0,30}(?:$action)") { return $false }
    if ($Ownership -eq 'mine') { return $true }
    if ($direction -eq 'incoming' -and $Text -match '(?:我|本人)(?:会|来|负责|完成|发出|整理|提交)' -and $Text -notmatch '(?:请|麻烦|你|您|组长|每个同学).{0,30}(?:整理|完成|写|汇总|提交|负责)') { return $false }
    if ((Get-ProjectTaskField $Message 'kind') -eq 'direct') { return $true }
    # 待确认同样需要真实分工/指令，不能把建议、说明、评价中的普通名词变成待办。
    $receiver='大家|各位|全体|每[个位名]同学|组长|组员|你|您|@[\p{L}\p{N}_]+'
    $instruction='请|麻烦|记得|别忘|需要|必须|负责|写|提交|交付|汇总|整理|发给'
    if ($Text -match '(?:我感觉|我觉得|我倾向|例如|比如|可以优化|可以的话)' -and $Text -notmatch '(?:请|麻烦|必须|你负责|组长负责|组员负责)') { return $false }
    ($Text -match $receiver -and $Text -match $instruction) -or ($direction -eq 'outgoing' -and $Text -match '^(?:今晚|今天|明天)?(?:请|麻烦|记得|别忘)' -and $Text -match '发给我|交给我|发我|交我')
}

function Get-ProjectTaskOwnership($Message,[string]$Text,[string[]]$SelfNames) {
    if ((Get-ProjectTaskField $Message 'nested_path')) { return 'review' }
    $direction = [string](Get-ProjectTaskField $Message 'direction')
    $kind = [string](Get-ProjectTaskField $Message 'kind')
    # 转述、第三人称承诺、群发通知不构成本人承诺。
    if ($Text -match '^(?:转发|转述|引用|摘录|他说|她说|老师说|同学说|[“「『]|>)' -or $Text -match '(?:大家|各位|所有人|全体|每位|每人|@所有人|你们)') { return 'review' }
    if ($direction -eq 'outgoing') {
        if ($Text -match '我不|我没|我来不了|我不会|我不能|我不想|不由我|不是我|(?:已交|已发|提交了|交了|发了).{0,5}(?:没|吗|么|[？?])') { return 'review' }
        if ($Text -match '(?:^|[，。；;：:\s])(?:我|本人)(?:来|会|将|能|要|这[边次周])?.{0,10}(?:负责|完成|提交|整理|准备|制作|撰写|编写|汇总|交|发|做|补充|修改)' -or
            $Text -match '^(?:我来|我负责|我会|交给我|由我|我已|已提交|已交|已发|提交了|交了|发了)' -or
            $Text -match '(?:由我负责|我来负责|我来做|我负责)' -or
            ($Text -match '(?:已交|已发|已提交|提交了|交了|发了)' -and $Text -notmatch '(?:你|您|他|她|组员|小[\p{L}]{1,3}|同学|老师).{0,8}(?:已交|已发|已提交|提交了|交了|发了)')) { return 'mine' }
        return 'review'
    }
    if ($direction -ne 'incoming') { return 'review' }
    if ($kind -eq 'direct') {
        if ($Text -match '(?:他|她|他们|她们|小[\p{L}]{1,3}|[\p{L}]{1,4}同学).{0,5}(?:负责|来做|完成|提交|已交|已发)' -and $Text -notmatch '(?:你|您|你来|你负责)') { return 'other' }
        if ($Text -match '(?:^|[，。；;：:\s])(?:我|我们).{0,8}(?:负责|完成|提交|已交|已发|来做)') { return 'other' }
        if ($Text -match '(?:你|您).{0,12}(?:负责|完成|提交|整理|准备|做|不用|无需|发|交|改|补|取消)' -or
            $Text -match '^(?:请|麻烦|记得|别忘了|帮我|做组员|做一下|做一份)' -or
            $Text -match '收到你|你(?:发|交|提交)的.{0,20}(?:收到|看过)') { return 'mine' }
        return 'review'
    }
    foreach ($name in $SelfNames) {
        if ($name -and $Text -match ('@'+[regex]::Escape($name)+'(?:\s|[，,：:]|$)')) { return 'mine' }
    }
    if ($Text -match '@[^\s，,：:]+') { return 'review' }
    if ($Text -match '(?:^|[，。；;：:\s])(?:我|我们).{0,8}(?:负责|完成|提交|已交|已发|来做)') { return 'other' }
    'review'
}

function New-ProjectTaskOrigin($Message,[Nullable[DateTimeOffset]]$Reference) {
    $path=[string](Get-ProjectTaskField $Message 'nested_path')
    $stamp=Get-ProjectTaskField $Message 'timestamp_ms'
    $sender=[string](Get-ProjectTaskField $Message 'sender')
    $source=[string](Get-ProjectTaskField $Message 'text')
    [pscustomobject]@{
        account=[string](Get-ProjectTaskField $Message 'account'); conversation_id=[string](Get-ProjectTaskField $Message 'conversation_id')
        message_id=[string](Get-ProjectTaskField $Message 'message_id'); group=[string](Get-ProjectTaskField $Message 'group')
        source=$source; excerpt=$source; sender=$sender; source_sender_name=$sender
        nested_path=$path; forward_id=(Get-ProjectTaskField $Message 'forward_id')
        outer_sender_name=if ($path) { Get-ProjectTaskField $Message 'outer_sender_name' } else { $sender }
        outer_timestamp_ms=if ($path) { Get-ProjectTaskField $Message 'outer_timestamp_ms' } else { $stamp }
        outer_direction=(Get-ProjectTaskField $Message 'direction')
        outer_sender_id=(Get-ProjectTaskField $Message 'sender_id')
        direction=[string](Get-ProjectTaskField $Message 'direction'); kind=[string](Get-ProjectTaskField $Message 'kind')
        timestamp_ms=$stamp; time_precision=(Get-ProjectTaskField $Message 'time_precision')
        attachment_name=(Get-ProjectTaskField $Message 'attachment_name'); message_kind=(Get-ProjectTaskField $Message 'message_kind')
        sent_at=if ($null -ne $Reference) { $Reference.ToString('yyyy-MM-dd HH:mm zzz') } else { $null }
    }
}

function Add-ProjectTaskEvidence($Task,$Origin,[bool]$CanReplaceRequirements) {
    $duplicate = @($Task.origins | Where-Object { $_.account -ceq $Origin.account -and $_.conversation_id -ceq $Origin.conversation_id -and $_.message_id -ceq $Origin.message_id -and $_.nested_path -ceq $Origin.nested_path })
    if (-not $duplicate.Count) { $Task.origins = @($Task.origins)+@($Origin) }
    foreach ($requirement in (Get-ProjectTaskRequirements $Origin.source)) {
        $replacesScope=$requirement -match '^(?:只需要|(?:交付|开发)范围(?:改成|改为|为|是))'
        $replacesAcceptance=$requirement -match '^验收(?:标准|条件|要求)?(?:改为|改成)'
        if ((Test-ProjectTaskUncertain $Origin.source) -or (-not $CanReplaceRequirements -and ($replacesScope -or $replacesAcceptance))) { $requirement='待确认：'+$requirement }
        elseif ($replacesScope) {
            $Task.requirements=@($Task.requirements | Where-Object { $_ -notmatch '^(?:只需要|(?:交付|开发)范围(?:改成|改为|为|是))' })
        } elseif ($replacesAcceptance) {
            $Task.requirements=@($Task.requirements | Where-Object { $_ -notmatch '^验收' })
        }
        if ($requirement -cnotin $Task.requirements) { $Task.requirements=@($Task.requirements)+@($requirement) }
    }
    $Task.source=$Origin.source; $Task.sent_at=$Origin.sent_at; $Task.group=$Origin.group; $Task.message_id=$Origin.message_id
}

function Get-ProjectTaskRequirements([string]$Text) {
    # 只抽明确要求/验收或分工；日期变更、提交表述和闲聊不能成为当前功能要求。
    foreach ($detail in [regex]::Matches($Text,"(?:$projectTaskRequirementMarker)\s*[:：]?\s*(?<detail>[^）)\r\n。；;]{2,180}?)(?=(?:[，,]\s*)?(?:$projectTaskRequirementMarker)|[）)\r\n。；;]|$)")) {
        $detail.Value.Trim('，','。',' ','（','(')
    }
    foreach ($clause in ($Text -split '[，,。；;（）()\r\n]')) {
        $short = $clause.Trim()
        if ($short -match '^(?:先做|本轮先做|本次只做|先开发).{1,50}$') { $short; continue }
        if ($short -match '组长.{0,8}汇总|汇总每[个人位]|(?:我|你|您).{0,8}负责|由我负责|组员的周报|只做.{1,15}部分|负责.{1,20}部分') {
            if ($short.Length -gt 180) { $short=$short.Substring(0,180) }
            $short
        }
    }
}

function Test-ProjectTaskUncertain([string]$Text) {
    $Text -match '(?:如果|倘若|除非|如遇|如有|若|是否|能否|可能|考虑|暂定|拟定|待定|大概|不确定|说不准|要不要|好像|建议(?!书)|不如|最好|要不)' -or $Text -match '取消不了|不取消|没有取消|未取消|[？?]|(?:吗|么|呢|怎么样)[。！!]?$'
}

function Get-ProjectTaskAssignee([string]$Text) {
    # 仅保留原话能支持的称呼，不把群昵称当成账号身份。
    $names=@([regex]::Matches($Text,'@(?<name>[\p{L}\p{N}_-]{1,32})(?=[\s，,：:]|$)') |
        ForEach-Object { $_.Groups['name'].Value } | Where-Object { $_ -ne '所有人' } | Sort-Object -Unique)
    if ($names.Count -eq 1 -and $Text -match '负责|提交|交付|汇总') { return $names[0] }
    if ($Text -match '(?:改由|现由|转由|改为由)\s*(?<person>[\p{L}\p{N}_-]{2,20}?)\s*负责') { return $Matches.person }
    if ($Text -match '(?<role>组长|班长|负责人|组员)(?:负责|汇总|提交|交付|整理)') { return $Matches.role }
}

function Get-ProjectTaskRoleClues([string]$Text,$Message,[Nullable[DateTimeOffset]]$Reference) {
    $outgoing = (Get-ProjectTaskField $Message 'direction') -eq 'outgoing'
    foreach ($clause in ($Text -split '[。；;\r\n]|[，,](?=(?:我|本人|组长)(?:再|会|负责|于|\d))')) {
        if (($outgoing -and $clause -match '发给我|交给我|发我|交我') -or $clause -match '发给组长|交给组长|收齐(?:组员|大家|各位)') {
            $due=Get-ProjectTaskDate $clause $Reference
            $person=if ($clause -match '@(?<person>[\p{L}\p{N}_-]{1,30})(?:\s|[，,])') {$Matches.person} else {'组员'}
            $what=if ($clause -match '周报') {'周报'} elseif ($clause -match '进展') {'进展'} else {'材料'}
            [pscustomobject]@{role='收集组员材料'; date=if ($due) {$due.date}
                time=Get-ProjectDueClock $clause $due
                source=$clause.Trim(); message_id=(Get-ProjectTaskField $Message 'message_id')
                conversation_id=(Get-ProjectTaskField $Message 'conversation_id');person=$person;material=$what
                requested_by_me=$outgoing -and -not (Test-ProjectTaskUncertain $clause)}
        }
    }
}

function Get-ProjectResponse([string]$Text) {
    if ($Text -match '^(?:引用|转发|转述|举例|参考|案例|例如|他说|她说|[“「『>])|(?:他|她|同学|组员|小[\p{L}]{1,3})的|(?:验收标准|验收条件|验收要求|验收要能|通过后|通过才|通过时|通过的话|通过即可)') { return }
    if ($Text -match '退回|重新提交|重交|补交|修改后.{0,8}提交|重新发一[次份]' -and
        $Text -notmatch '(?:不|无需|不用|不要|不必|不需要|没有|并未).{0,4}(?:退回|重新提交|重交|补交|修改后|重新发)') { return 'resubmit' }
    if ($Text -match '验收(?:已|已经)?通过|通过(?:了)?验收|已验收(?:合格|完毕)?|验收合格' -and
        $Text -notmatch '不|未|待|没|将|争取|希望|需要|请|预计|计划|才能|并非|目标|之后|再验收|验收通过前') { return 'accepted' }
    if ($Text -match '验收未通过|验收不通过|没通过验收|未通过验收|收到(?:了|你)|已收到|看过了|反馈[：:]|还需修改|请修改|请补充' -and
        $Text -notmatch '没收到|未收到|没有收到|还没看过|收到后') { return 'feedback' }
}

function Set-ProjectDeliveryStatus($Task,$Origin,[string]$Status) {
    $Task.delivery_status=$Status
    $Task.status_key=Get-ProjectTaskKey @($Origin.account,$Origin.conversation_id,$Origin.message_id,$Origin.nested_path,$Status)
    $Task.delivery_events+=@([pscustomobject]@{status=$Status;conversation_id=$Origin.conversation_id;message_id=$Origin.message_id;at=$Origin.sent_at})
    switch ($Status) {
        submitted { $Task.evidence_status='submitted'; $Task.submitted_at=$Origin.sent_at; $Task.accepted_at=$null }
        cancelled { $Task.evidence_status='cancelled' }
        accepted { $Task.accepted_at=$Origin.sent_at }
        resubmit { $Task.evidence_status='open'; $Task.rework_key=$Task.status_key; $Task.accepted_at=$null }
    }
}

function New-ProjectTaskRecord($Origin,$ProjectName,$Label,$DeliveryKey,$IdentityDelivery,$Own) {
    $anchor=@($Origin.account,$ProjectName,$Origin.conversation_id,$Origin.message_id,$IdentityDelivery)
    if ($Origin.nested_path) { $anchor+=@($Origin.nested_path) }
    [pscustomobject]@{
        id=Get-ProjectTaskKey $anchor; title=($ProjectName+' · '+$Label); project=$ProjectName; account=$Origin.account
        date=$null; time=$null; group=$Origin.group; category=$null; source=$Origin.source; sent_at=$Origin.sent_at; message_id=$Origin.message_id
        origins=@($Origin); requirements=@(); ownership=$Own; evidence_status='open'
        next_step=$null; month=$null; period=$null; assignee=if ($Own -eq 'mine') {'本人'}
        assignment=$null; material_clues=@(); collection_deadlines=@(); _delivery=$DeliveryKey; _needs_review=$false
        delivery_status='open'; delivery_events=@(); submitted_at=$null; accepted_at=$null; status_key=$null; rework_key=$null
        reassigned=$false; assignment_key=$null; review_reason=$null
        submission_kind=$null; tested_by=$null; deployment_reported=$false
        _last_ms=if ($Origin.sent_at) { $Origin.timestamp_ms } else { 0L }
    }
}

function Resolve-ProjectTasks {
    [CmdletBinding()]
    param([AllowEmptyCollection()][object[]]$Messages, [Parameter(Mandatory)][string]$Today, [object[]]$ProjectTargets)
    # Today 只校验调用契约。历史消息中的相对日期始终锚定发送时刻。
    [void][DateTime]::ParseExact($Today,'yyyy-MM-dd',[Globalization.CultureInfo]::InvariantCulture)
    $seen=[Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $unique=@(foreach ($message in $Messages) {
        $identity=Get-ProjectTaskKey @([string](Get-ProjectTaskField $message 'account'),[string](Get-ProjectTaskField $message 'project'),[string](Get-ProjectTaskField $message 'conversation_id'),[string](Get-ProjectTaskField $message 'message_id'),[string](Get-ProjectTaskField $message 'nested_path'))
        if ($seen.Add($identity)) { $message }
    })
    $ordered = @($unique | Sort-Object { $stamp=Get-ProjectTaskReference $_; if ($stamp) {$stamp.ToUnixTimeMilliseconds()} else {0L} }, { [string](Get-ProjectTaskField $_ 'account') }, { [string](Get-ProjectTaskField $_ 'conversation_id') }, { [string](Get-ProjectTaskField $_ 'message_id') })
    $projectNames=@($ordered | ForEach-Object { [string](Get-ProjectTaskField $_ 'project') } | Sort-Object -Unique)
    $self = @{}
    foreach ($message in $ordered) {
        $account = [string](Get-ProjectTaskField $message 'account')
        if ((Get-ProjectTaskField $message 'direction') -eq 'outgoing' -and -not (Get-ProjectTaskField $message 'nested_path')) {
            $name = [string](Get-ProjectTaskField $message 'sender')
            $chatKey = Get-ProjectTaskKey @($account,(Get-ProjectTaskField $message 'conversation_id'))
            if ($name) { $self[$chatKey] = @($self[$chatKey])+@($name) }
        }
    }
    # 先索引项目群的交付线索，允许同一轮私聊先于群通知出现。
    $anchors = @(foreach ($message in $ordered) {
        if ((Get-ProjectTaskField $message 'kind') -ne 'group' -or (Get-ProjectTaskField $message 'nested_path')) { continue }
        $text = [string](Get-ProjectTaskField $message 'text')
        if ($text -notmatch $projectTaskActionPattern) { continue }
        $reference = Get-ProjectTaskReference $message
        foreach ($delivery in (Get-ProjectTaskDeliveries $text ([string](Get-ProjectTaskField $message 'project')))) {
            [pscustomobject]@{project=[string](Get-ProjectTaskField $message 'project'); account=[string](Get-ProjectTaskField $message 'account'); delivery=$delivery.ToLowerInvariant(); period=(Get-ProjectTaskPeriod $text $delivery $reference); due=(Get-ProjectTaskDate $text $reference); reference=$reference}
        }
    })
    $fileAnchors=@(foreach ($message in $ordered) {
        if ((Get-ProjectTaskField $message 'direction') -ne 'outgoing' -or
            ((Get-ProjectTaskField $message 'message_kind') -ne 'file' -and -not (Get-ProjectTaskField $message 'attachment_name'))) { continue }
        $filename=[string](Get-ProjectTaskField $message 'attachment_name')
        if (-not $filename) { $filename=[string](Get-ProjectTaskField $message 'text') }
        if (-not (Test-ProjectTaskProjectMention $message $filename $projectNames)) { continue }
        foreach ($match in [regex]::Matches($filename,$projectTaskDeliverablePattern,[Text.RegularExpressions.RegexOptions]::IgnoreCase)) {
            $period=Get-ProjectTaskFilePeriod $filename $match.Value
            if ($period) {
                [pscustomobject]@{project=[string](Get-ProjectTaskField $message 'project'); account=[string](Get-ProjectTaskField $message 'account'); conversation_id=[string](Get-ProjectTaskField $message 'conversation_id'); delivery=$match.Value.ToLowerInvariant(); period=$period; reference=(Get-ProjectTaskReference $message)}
            }
        }
    })
    $tasks = [Collections.Generic.List[object]]::new()
    $deliveryLinks=Get-ProjectDeliveryLinks $ordered $projectNames $ProjectTargets
    foreach ($message in $ordered) {
        $projectName = [string](Get-ProjectTaskField $message 'project')
        $account = [string](Get-ProjectTaskField $message 'account')
        $conversation = [string](Get-ProjectTaskField $message 'conversation_id')
        $kind = [string](Get-ProjectTaskField $message 'kind')
        $text = ([string](Get-ProjectTaskField $message 'text')).Trim()
        if (-not $projectName -or -not $account -or -not $conversation -or -not $text -or -not (Get-ProjectTaskField $message 'message_id')) { continue }
        $reference = Get-ProjectTaskReference $message
        $origin = New-ProjectTaskOrigin $message $reference
        $link=$deliveryLinks[$message]
        if ($link -and ($message.nested_path -or $link.type -in 'unmatched_file','demo','demo_evidence')) { continue }
        if ($link -and $message -eq $link.file) {
            $target=$link.task
            if ($target -and $target.evidence_status -ne 'cancelled' -and -not $target.reassigned) {
                Add-ProjectTaskEvidence $target $origin $false
                $target._last_ms=$message.timestamp_ms
                $target.ownership='mine'
                $target.assignee='本人'
                Set-ProjectDeliveryStatus $target $origin 'submitted'
            }
            continue
        }
        $selfNames=@($self[(Get-ProjectTaskKey @($account,$conversation))])
        $messageOwner = Get-ProjectTaskOwnership $message $text $selfNames
        $directProject = $link -or (Test-ProjectTaskProjectMention $message $text $projectNames)
        $isFile=(Get-ProjectTaskField $message 'message_kind') -eq 'file' -or [bool](Get-ProjectTaskField $message 'attachment_name')
        $filename=[string](Get-ProjectTaskField $message 'attachment_name')
        if (-not $filename -and $isFile) { $filename=$text }
        $deliveries = @(Get-ProjectTaskDeliveries $text $projectName | Sort-Object -Unique)
        $explicitDelivery = $deliveries.Count -gt 0
        $response=if (($kind -eq 'direct' -or ($kind -eq 'group' -and $messageOwner -eq 'mine')) -and
            $origin.direction -eq 'incoming' -and -not $origin.nested_path) { Get-ProjectResponse $text }
        $context = @($tasks | Where-Object {
            $_.project -ceq $projectName -and $_.account -ceq $account -and
            @($_.origins | Where-Object conversation_id -CEQ $conversation).Count -gt 0 -and
            $reference -and $_._last_ms -and (
                [Math]::Abs($reference.ToUnixTimeMilliseconds()-$_._last_ms) -le 259200000 -or
                ($_.date -and $_.evidence_status -eq 'open' -and [Math]::Abs(($reference.Date-[DateTime]::ParseExact($_.date,'yyyy-MM-dd',[Globalization.CultureInfo]::InvariantCulture)).TotalDays) -le 1)
            )
        })
        $detailFollowup=$text -match '^(?:(?:可能|暂定|考虑)\s*)?(?:只需要(?:手机端|移动端|桌面端|PC|Web|浏览器|前端|后端)|(?:交付|开发|功能)要求\s*[:：]|(?:交付|开发)范围(?:改成|改为|为|是)|验收(?:标准|条件|要求)?(?:改为|改成|要能|需要|须|要|是|[:：]))'
        $followup = $detailFollowup -or $text -match '模板|材料|附件|链接|参考|分工|部分|改到|改为|改至|改成|延期|推迟|延后|取消|不用做|不用交|不需要交|提交|补交|重交|已交|已发|已提交|交了|发了|收到你|我来|我负责|我会|交给我|由我|截止'
        $strongFollowup=$detailFollowup -or $text -match '^(?:我来(?:负责|做)?|我负责|我会(?:做|交|发|提交)|交给我|由我|改到|改为|改至|改成|延期到|推迟到|延后至|截止|已发送(?:新版本|更新版本))|^(?:(?:可能|暂定|考虑|不用|不要|无需|不需要).{0,4})?(?:由|从)?.{0,12}(?:改成|改为|改到|改至)|^(?:这个|这份|该)(?:模板|材料|附件|链接)|^(?:\d{1,2}[日号]|今天|明天|后天).{0,8}(?:交|提交|截止)'
        if ($response) {
            $followup=$true
            if (-not $explicitDelivery -and $text -match '^(?:@\S+\s+)?(?:已收到|收到(?:了)?[。！!，,]|看过了|反馈[：:]|这(?:一)?(?:份|版)|退回|请(?:修改|重新提交|重交|补交)|修改后|重交|重新提交|验收|已验收|通过验收)') {
                $strongFollowup=$true
            }
        }
        if ($kind -eq 'group' -and $origin.direction -eq 'outgoing' -and -not $origin.nested_path -and
            $text -match '(?:进展|材料|周报|数据|清单|报告).{0,12}(?:发给我|交给我|发我|交我)' -and -not (Test-ProjectTaskUncertain $text)) {
            $strongFollowup=$true; $followup=$true
        }
        if (-not $deliveries.Count -and $strongFollowup -and $context.Count -eq 1) { $deliveries = @($context[0]._delivery) }
        # “这个原型”只能接到当前会话唯一的具体原型；并行对象不猜。
        $deliveries=@(foreach ($delivery in $deliveries) {
            if (-not $link -and $delivery -match '^(?:原型|样机|代码|源码)$') {
                $specific=@($context | Where-Object { $_._delivery -match ([regex]::Escape($delivery)+'$') })
                if ($specific.Count -eq 1) { $specific[0]._delivery; continue }
            }
            $delivery
        })
        # 非词典交付：必须有项目出处及动作，保留实际名词，而不是另建“周报专用”通道。
        if (-not $deliveries.Count -and ($kind -eq 'group' -or $directProject)) {
            $custom = [regex]::Match($text,'(?:提交|交付|整理|制作|撰写|编写|准备|完成)\s*(?:一份|一个|一下)?(?<item>[\p{L}\p{N}][\p{L}\p{N} _-]{1,24})(?=[，。；;！!？?\r\n]|$)')
            if ($custom.Success) {
                $item=$custom.Groups['item'].Value.Trim()
                # 自定义名称仍须指向可检查的交付对象；“做/完成”后任意片段不是交付物。
                if ($item -match '(?:图|表|册|书|稿|文档|纪要|手册|文件|数据包|报告|清单|计划|日志|样品|页面|模型|接口|视频|音频|试卷|题库|海报|文案|方案|说明|样机|原型|代码)$') { $deliveries=@($item) }
            }
        }
        if (-not $deliveries.Count -or ($text -notmatch $projectTaskActionPattern -and -not $followup -and -not $isFile -and $text -notmatch '撤销|改期|调整到|提前到|交(?:[。！!]|$)|交[\p{L}\p{N}]{1,12}页')) { continue }
        foreach ($delivery in $deliveries) {
            $deliveryKey = $delivery.ToLowerInvariant()
            $isLinkedDelivery=$link -and (($link.type -eq 'package' -and $deliveryKey -match '(?:代码|源码)$') -or
                ($link.type -eq 'issues' -and $deliveryKey -eq '问题清单'))
            $deliveryText=Get-ProjectTaskDeliveryText $text $delivery
            if (-not $deliveryText) { $deliveryText=$text }
            $itemOwnership=Get-ProjectTaskOwnership $message $deliveryText $selfNames
            if ($itemOwnership -eq 'other') { continue }
            $own=if ($deliveries.Count -eq 1 -and $messageOwner -eq 'mine') { 'mine' } else { $itemOwnership }
            $assignee=if ($own -eq 'mine') {'本人'} else {Get-ProjectTaskAssignee $deliveryText}
            $fileContext=@($context | Where-Object { $_._delivery -ceq $deliveryKey -and $_.ownership -eq 'mine' })
            $confirmedOutgoingFile=$isFile -and -not $origin.nested_path -and (Get-ProjectTaskField $message 'direction') -eq 'outgoing' -and ($directProject -or $fileContext.Count -eq 1)
            if ($confirmedOutgoingFile) { $own='mine' }
            $materialClueCandidate=$deliveryText -match '模板|材料|附件|链接|参考' -and $deliveryText -notmatch $projectTaskActionPattern
            $actionable=Test-ProjectTaskActionableDelivery $message $deliveryText $delivery $own $isFile (-not $explicitDelivery -and $strongFollowup)
            $objectScoped=$text -match ('^(?:'+[regex]::Escape($projectName)+'的?)?'+[regex]::Escape($delivery)+'\s*[，,:：]') -and $text -notmatch '@|(?:你|您|他|她|组员|同学).{0,8}(?:负责|提交|交|做|改|取消)'
            $existingDetailOnly=-not $actionable -and $kind -eq 'group' -and $objectScoped -and @(Get-ProjectTaskRequirements $deliveryText).Count -gt 0
            # 已有交付的改期、取消常省略“请大家提交”。只允许对明确指向的同一对象做更新。
            $groupSubject=$kind -eq 'group' -and $origin.direction -eq 'incoming' -and $explicitDelivery -and
                $deliveryText -match ('^\s*(?:(?:@所有人|请大家|各位|大家|通知|更正|补充通知)[：:，,\s]*)*(?:'+[regex]::Escape($projectName)+'的?)?(?:(?:本|这|上|下)(?:周|月|次|轮)的?|小组)?(?:取消|撤销)?'+[regex]::Escape($delivery)) -and
                $deliveryText -notmatch '@(?!所有人)|他|她|你|您|我负责|我来|会议|例会|开会|培训|答辩时间'
            $groupRevision=$groupSubject -and $deliveryText -match "$projectMovePattern|改期|延期|推迟|延后|取消|撤销|不用做|不用交|不需要交"
            $reassigned=$origin.direction -eq 'incoming' -and -not $origin.nested_path -and $assignee -and
                $deliveryText -match '(?:改由|现由|转由|改为由)\s*@?[\p{L}\p{N}_-]{1,32}\s*负责' -and
                $deliveryText -notmatch '转发|转述|引用|摘录|[“「『>]'
            $groupDeadline=$groupSubject -and $deliveryText -match '交|截止' -and (Get-ProjectTaskDate $deliveryText $reference)
            $scopedPage=$delivery -match '页(?:面)?$' -and $deliveryText -match '(?:本周|这周|下周|本次|这次|本轮)(?:需|要)?交'
            if ($scopedPage -or $response) { $actionable=$true }
            if (-not $materialClueCandidate -and -not $actionable -and -not $existingDetailOnly -and -not $groupRevision -and -not $groupDeadline -and -not $reassigned) { continue }
            $period = Get-ProjectTaskPeriod $text $delivery $reference
            $filePeriod=if ($isFile) { Get-ProjectTaskFilePeriod $filename $delivery }
            if ($filePeriod) { $period=$filePeriod }
            $fileLinks=@($fileAnchors | Where-Object {
                $_.project -ceq $projectName -and $_.account -ceq $account -and $_.conversation_id -ceq $conversation -and $_.delivery -ceq $deliveryKey -and
                $reference -and $_.reference -and [Math]::Abs(($_.reference-$reference).TotalDays) -le 3
            })
            if (-not $period.explicit -and @($fileLinks.period.key | Sort-Object -Unique).Count -eq 1) { $period=$fileLinks[0].period }
            $due = Get-ProjectTaskDate $deliveryText $reference
            if ($isFile) { $due=$null }
            if ($confirmedOutgoingFile) { $own='mine' }
            $roleClues = @(if (-not $origin.nested_path) { Get-ProjectTaskRoleClues $text $message $reference })
            # 组员向本人交材料的期限，不能覆盖本人向项目负责人交件的期限。
            if ($roleClues.Count) {
                $personalClauses=@($deliveryText -split '[。；;\r\n，,]' | Where-Object {
                    $_ -notmatch '发给我|交给我|发我|交我|发给组长|交给组长|收齐' -and $_ -match '(?:你|本人|我|组长).{0,24}(?:交|发|截止)|(?:最终|最后).{0,8}(?:交|截止)'
                })
                $due=if ($personalClauses.Count -eq 1) {
                    $finalDate=Get-ProjectTaskDate $personalClauses[0] $reference
                    if ($finalDate) { $finalDate.index+=$deliveryText.IndexOf($personalClauses[0]); $finalDate }
                }
            }
            $clock=Get-ProjectDueClock $deliveryText $due
            $changeText=if ($deliveries.Count -gt 1) {$deliveryText} else {$text}
            $isRevision = $reassigned -or ($changeText -match "(?<!不)(?:$projectMovePattern|改期|延期|推迟|延后|提前|取消|撤销|不用做|不用交|不需要交)" -and $changeText -notmatch "(?:不用|不要|无需|不必|不需要|不再).{0,3}(?:$projectMovePattern|改期|延期|推迟|延后|提前)")
            $uncertain = (Test-ProjectTaskUncertain $deliveryText) -or ($deliveries.Count -eq 1 -and (Test-ProjectTaskUncertain ($text -replace '(?:^|[。；;\r\n])[^。；;\r\n]*(?:周例会|开会|会议时间)[^。；;\r\n]*?(?=[。；;\r\n]|$)','')))
            $requirementRevision=$text -match '(?:交付|开发)范围(?:改成|改为)|验收(?:标准|条件|要求)?(?:改成|改为)'
            $cancel = $isRevision -and $changeText -match '取消|撤销|不用做|不用交|不需要交' -and -not $uncertain
            if ($cancel -and $changeText -match $projectMovePattern) {
                if (-not $due -or $changeText -notmatch '(?:取消|撤销)(?:原定|原先|之前|旧的)') { $uncertain=$true }
                $cancel=$false
            }
            $submitted = ((Get-ProjectTaskField $message 'direction') -eq 'outgoing' -and $own -eq 'mine' -and $changeText -match '已交|已发|已提交|提交了|交了|发了') -or
                ((Get-ProjectTaskField $message 'direction') -eq 'incoming' -and $kind -eq 'direct' -and $changeText -match '收到你|你(?:发|交|提交)的.{0,20}(?:收到|看过)')
            if ($confirmedOutgoingFile) { $submitted=$true }
            if ($changeText -match '还没|尚未|未提交|没提交|没交|没发|待提交|准备提交|打算提交|没收到|没有收到|未收到|收到后') { $submitted = $false }
            $reopen = $response -eq 'resubmit'
            $materialOnly = $text -match '模板|材料|附件|链接|参考' -and $text -notmatch $projectTaskActionPattern
            $related = @($tasks | Where-Object { $_.project -ceq $projectName -and $_.account -ceq $account -and $_._delivery -ceq $deliveryKey })
            $samePeriod = @($related | Where-Object { $_.period -ceq $period.key -and ($period.key -or ($due -and $_.date -eq $due.date)) })
            $sameContext = @($context | Where-Object { $_._delivery -ceq $deliveryKey })
            if ($response -and -not $period.explicit -and $sameContext.Count -eq 1 -and $sameContext[0].evidence_status -eq 'submitted') {
                $samePeriod=$sameContext
            }
            $specificProjectLink=$false
            if (-not $samePeriod.Count -and -not $period.explicit -and ($directProject -or $kind -eq 'group')) {
                $specificProject=@($related | Where-Object { $reference -and $_._last_ms -and [Math]::Abs($reference.ToUnixTimeMilliseconds()-$_._last_ms) -le 259200000 })
                if ($specificProject.Count -eq 1 -and (-not $due -or -not $specificProject[0].date -or $specificProject[0].date -eq $due.date)) { $samePeriod=$specificProject; $specificProjectLink=$true }
            }
            if ($isRevision -and -not $samePeriod.Count) {
                $beforeRevision=[regex]::Split($text,'改到|改为|改至|改成|延期到|推迟到|延后至',2)[0]
                $oldDate=Get-ProjectTaskDate $beforeRevision $reference
                if ($oldDate) {
                    $oldMatches=@($related | Where-Object { $_.date -eq $oldDate.date -and (-not $period.explicit -or $_.period -ceq $period.key) })
                    if ($oldMatches.Count -eq 1) { $samePeriod=$oldMatches }
                }
            }
            if (-not $samePeriod.Count -and -not $period.explicit -and -not $due -and -not $explicitDelivery -and $sameContext.Count -eq 1) { $samePeriod = $sameContext }
            if (-not $period.key -and $sameContext.Count -eq 1 -and ($isRevision -or -not $sameContext[0].date -or -not $due -or $sameContext[0].date -eq $due.date)) { $samePeriod = $sameContext }
            $linked = $kind -eq 'group' -or $directProject -or $fileLinks.Count -gt 0
            $weakLink = $false
            if (-not $linked -and $sameContext.Count -eq 1) { $linked = $true }
            if (-not $linked) {
                $groupLinks = @($anchors | Where-Object {
                    $_.project -ceq $projectName -and $_.account -ceq $account -and $_.delivery -ceq $deliveryKey -and
                    (($period.explicit -and $_.period.key -ceq $period.key) -or ($due -and $_.due -and $_.due.date -eq $due.date))
                })
                if ($groupLinks.Count) { $linked = $true }
                elseif ($period.key -and $reference) {
                    $near = @($anchors | Where-Object { $_.project -ceq $projectName -and $_.account -ceq $account -and $_.delivery -ceq $deliveryKey -and $_.period.key -ceq $period.key -and $_.reference -and [Math]::Abs(($_.reference-$reference).TotalDays) -le 3 })
                    if ($near.Count) { $linked=$true; $weakLink=$true }
                }
            }
            if (-not $linked) { continue }
            if ($weakLink -or $uncertain -or $text -match '^(?:转发|转述|引用|摘录|[“「『]|>)') { $own = 'review' }
            $existing = if ($samePeriod.Count -eq 1) { $samePeriod[0] } else { $null }
            if ($isLinkedDelivery -and -not $period.explicit -and -not $due -and -not $isRevision) {
                # 周期未明的两次独立指派不能仅因名称相同就跨私聊或跨交付合并。
                $existing=$null
            }
            if ($origin.nested_path -and $existing -and (Get-ProjectDeliveryRequest $text) -and
                @($existing.origins | Where-Object kind -EQ 'direct').Count) {
                # 已核实的副本在前面被收集。余下的同名转发不能借用原私聊的提交状态。
                $existing=$null
            }
            # 同一周期存在互不相同的原期限时，不能凭一句改期通知任选一个。
            if ($samePeriod.Count -gt 1 -and $isRevision) {
                $before = [regex]::Split($text,'改到|改为|改至|改成|延期到|推迟到|延后至',2)[0]
                $oldDue = Get-ProjectTaskDate $before $reference
                $selected = @($samePeriod | Where-Object { $oldDue -and $_.date -eq $oldDue.date })
                if ($selected.Count -eq 1) { $existing=$selected[0] }
            }
            if (($materialOnly -or $existingDetailOnly -or ($groupRevision -and -not $actionable)) -and -not $existing) { continue }
            if ($response -and -not $existing -and -not $submitted -and ($response -ne 'resubmit' -or $own -ne 'mine')) { continue }
            if ($existing) {
                if ($isLinkedDelivery) { $link.task=$existing }
                $incoming=(Get-ProjectTaskField $message 'direction') -eq 'incoming'
                $contextReference=$incoming -and $kind -eq 'direct' -and ($sameContext.Count -eq 1 -or ($isRevision -and $directProject)) -and $existing.ownership -eq 'mine' -and $text -notmatch '^(?:转发|转述|引用|摘录|[“「『]|>)'
                $groupUpdate=($groupRevision -and $isRevision -and ($cancel -or $due)) -or ($groupDeadline -and -not $existing.date)
                if ($isRevision -and $changeText -match "(?<before>.*?)(?:$projectMovePattern)") {
                    $priorDue=Get-ProjectTaskDate $Matches.before $reference
                    if ($priorDue -and $existing.date -and $priorDue.date -ne $existing.date -and $due.date -ne $existing.date) { $uncertain=$true }
                }
                $explicitProjectUpdate=$incoming -and $specificProjectLink -and $objectScoped -and ($kind -eq 'group' -or $directProject)
                $canChange = -not $origin.nested_path -and -not $uncertain -and -not $weakLink -and ($own -eq 'mine' -or $contextReference -or $groupUpdate -or $explicitProjectUpdate -or $reassigned)
                $trustedResponse=$response -and $canChange -and $existing.ownership -eq 'mine' -and
                    $sameContext.Count -eq 1 -and $sameContext[0].id -ceq $existing.id -and
                    ($explicitDelivery -or ($existing.origins[-1].conversation_id -ceq $conversation -and -not $origin.nested_path))
                Add-ProjectTaskEvidence $existing $origin $canChange
                if ($reference) { $existing._last_ms=$reference.ToUnixTimeMilliseconds() }
                if ($reassigned -and $canChange) {
                    $existing.ownership=$own; $existing.assignee=$assignee; $existing.assignment=$deliveryText; $existing.reassigned=$true
                    $existing.assignment_key=Get-ProjectTaskKey @($origin.account,$origin.conversation_id,$origin.message_id)
                } elseif ($own -eq 'mine' -and -not $weakLink) { $existing.ownership='mine'; $existing.assignee='本人' }
                elseif ($assignee -and $existing.ownership -ne 'mine' -and -not $uncertain) { $existing.assignee=$assignee }
                if ($period.month) { $existing.month=$period.month }
                if ($own -eq 'mine' -and $text -match '负责|分工|我来|我会|由我|组员|部分') { $existing.assignment=$text }
                if ($materialOnly -or $text -match '模板|材料|附件|链接|参考') { $existing.material_clues=@($existing.material_clues)+@($text) | Select-Object -Unique }
                if ($roleClues.Count) { $existing.collection_deadlines=@($existing.collection_deadlines)+$roleClues }
                if ($canChange -and $cancel) { Set-ProjectDeliveryStatus $existing $origin 'cancelled' }
                elseif ($trustedResponse -and $reopen) {
                    Set-ProjectDeliveryStatus $existing $origin 'resubmit'
                    $existing.date=$null; $existing.time=$null
                }
                elseif ($trustedResponse -and $existing.evidence_status -eq 'submitted' -and $response -in 'accepted','feedback') {
                    if ($response -eq 'accepted' -or $existing.delivery_status -ne 'accepted') { Set-ProjectDeliveryStatus $existing $origin $response }
                }
                elseif ($canChange -and $submitted) { Set-ProjectDeliveryStatus $existing $origin 'submitted' }
                if ($canChange -and -not $cancel -and $due -and (-not $existing.date -or $isRevision -or $existing.date -eq $due.date)) {
                    $existing.date=$due.date; if ($clock -or $isRevision) { $existing.time=$clock }
                } elseif ($due -and $existing.date -and $existing.date -ne $due.date -and -not $cancel) {
                    $existing._needs_review=$true
                    $existing.review_reason="已有期限 $($existing.date)，另一条原话提到 $($due.date)，未确认替代关系。"
                }
                if (-not $materialOnly -and ($uncertain -or ($isRevision -and -not $reassigned -and -not $cancel -and -not $due -and -not $requirementRevision))) { $existing._needs_review=$true }
                elseif ($canChange -and $isRevision -and $due) { $existing._needs_review=$false; $existing.review_reason=$null }
                continue
            }
            $needsReview = $own -ne 'mine' -or $uncertain -or $weakLink -or $isRevision
            # 旧版将开发对象缩成词典短名；首个同类对象保留旧 ID，新增并行对象用全名分辨。
            $identityDelivery=$deliveryKey
            foreach ($legacyMatch in [regex]::Matches($text,$projectTaskDeliverablePattern,[Text.RegularExpressions.RegexOptions]::IgnoreCase)) {
                $legacy=$legacyMatch.Value.ToLowerInvariant()
                if ($deliveryKey -cne $legacy -and $deliveryKey.EndsWith($legacy,[StringComparison]::Ordinal)) {
                    $siblings=@(Get-ProjectTaskDeliveries $text $projectName | Where-Object { $_.EndsWith($legacy,[StringComparison]::OrdinalIgnoreCase) } | Select-Object -Unique)
                    if ($siblings.Count -and $siblings[0].ToLowerInvariant() -ceq $deliveryKey) { $identityDelivery=$legacy }
                    break
                }
            }
            $label=if ($delivery -eq '问题清单' -and $deliveryText -match '整理(?:出|一份|一下)?问题清单') { '整理问题清单' } else { $delivery }
            if ($isLinkedDelivery -and $link.type -eq 'package') { $label='打包提交'+$delivery }
            $newTask=New-ProjectTaskRecord $origin $projectName $label $deliveryKey $identityDelivery $own
            $newTask.source=$text; $newTask.requirements=@(Get-ProjectTaskRequirements $text)
            $newTask.date=$due.date; $newTask.time=$clock; $newTask.month=$period.month; $newTask.period=$period.key
            $newTask.collection_deadlines=$roleClues; $newTask._needs_review=($uncertain -or $isRevision)
            if ($own -ne 'mine' -and $assignee -ne '本人') { $newTask.assignee=$assignee }
            if ($own -eq 'mine' -and $text -match '负责|分工|我来|我会|由我|组员|部分') { $newTask.assignment=$text }
            if ($submitted -and -not $needsReview) { Set-ProjectDeliveryStatus $newTask $origin 'submitted' }
            if ($isLinkedDelivery) { $link.task=$newTask }
            $tasks.Add($newTask)
        }
    }
    foreach ($message in $ordered) {
        $link=$deliveryLinks[$message]
        # 截图由跨会话证据组确定，不能接收同一私聊中省略交付物的“发了”“收到”等更新。
        if ($link.type -eq 'demo') { $tasks.Add((New-ProjectDemoTask $link)) }
        if ($link.task -and $message -eq $link.message) { Add-ProjectDeliveryContext $link }
    }
    foreach ($task in $tasks) {
        $task.category=if ($task.ownership -eq 'mine' -and -not $task._needs_review) { '我的待办' } else { '待确认' }
        $task.next_step=if ($task.evidence_status -eq 'cancelled') { '已取消；保留取消依据，不再提醒提交。' }
            elseif ($task.delivery_status -eq 'accepted') { '已收到明确验收通过的回复，保留提交与验收依据。' }
            elseif ($task.delivery_status -eq 'feedback') { '已收到反馈，核对原文与后续要求，不代表交付已验收。' }
            elseif ($task.delivery_status -eq 'resubmit') { '按退回要求修改并重交，重新核对本次期限。' }
            elseif ($task.next_step) { $task.next_step }
            elseif ($task.submission_kind -eq 'relayed') { "本人已转交问题清单。据本人说明，由$($task.tested_by)测试，尚无验收依据。" }
            elseif ($task.deployment_reported) { '本人已提交代码压缩包，对方称已部署，尚无验收依据。' }
            elseif ($task.evidence_status -eq 'submitted') {
                $sentFiles=@($task.origins | Where-Object { $_.direction -eq 'outgoing' -and ($_.message_kind -eq 'file' -or $_.attachment_name) })
                if ($sentFiles.Count) { '已向「'+$sentFiles[-1].group+'」发送该项目文件；核对回执及是否需要补充，不代表交付已验收。' }
                else { '已有明确提交表述；核对回执及是否需要补充，不代表交付已验收。' }
            }
            elseif ($task.category -eq '待确认') { '核对是否由我负责、交付轮次与最终期限；尚无已证实提交。' }
            elseif (-not $task.date) { '按分工准备交付，并确认提交期限；尚无已证实提交。' }
            else { '按分工准备并在期限前提交，补留提交回执；尚无已证实提交。' }
        $task | Add-Member future_scope @($task.origins.source -split '[，,。；;\r\n]' | Where-Object { $_ -match '(?:以后|后续|将来|未来|下个版本).{0,12}(?:增加|支持|再做|开发|考虑|加入)' } | Select-Object -Unique)
        $task | Add-Member waiting_for @(foreach ($clue in $task.collection_deadlines) {
            if ($clue.requested_by_me) {
                [pscustomobject]@{key=Get-ProjectTaskKey @($task.account,$clue.conversation_id,$clue.message_id,$clue.person,$clue.material)
                    person=$clue.person;material=$clue.material;date=$clue.date;time=$clue.time;source='message'
                    conversation_id=$clue.conversation_id;message_id=$clue.message_id}
            }
        })
        if (-not $task.review_reason) {
            $task.review_reason=if ($task._needs_review) {'原话存在条件或改期，需核对最新约定。'} elseif ($task.ownership -ne 'mine') {'本人分工未核实，不能仅凭群发通知或称呼认领。'}
        }
        $task | Select-Object id,title,date,time,group,category,source,sent_at,message_id,origins,next_step,requirements,ownership,assignee,evidence_status,project,account,month,period,assignment,material_clues,collection_deadlines,delivery_status,delivery_events,submitted_at,accepted_at,status_key,rework_key,reassigned,assignment_key,future_scope,waiting_for,review_reason,submission_kind,tested_by,deployment_reported
    }
}
