$agendaChina = [TimeSpan]::FromHours(8)
$agendaWeekdays = @{ '一'=1; '二'=2; '三'=3; '四'=4; '五'=5; '六'=6; '日'=0; '天'=0 }
$agendaDate = '(?<!\d)(?:(?<year>20\d{2})\s*[-年/.]\s*)?(?<month>1[0-2]|0?[1-9])\s*(?(year)[-月/.]|月)\s*(?<day>3[01]|[12]\d|0?[1-9])(?!\d)\s*(?:日|号)?|(?<relative>今天|明天|后天)|(?<week>下下|下|本|这)?(?:周|星期)(?<weekday>[一二三四五六日天])'
# 汉字点数只在时段、日期、改期词或独立时间之后成立，排除“写一点说明”“第一时间”。
$agendaClock = '(?<part>凌晨|上午|中午|下午|傍晚|晚上)?\s*(?<hour>(?<!\d)(?:[01]?\d|2[0-3])|(?(part)|(?<![^\s，,。：:天日号到至为成在于]))(?:十[一二]?|[一二两三四五六七八九]))\s*(?:[:：](?<minute>[0-5]\d)(?!\d)|[点时](?!间)(?:(?<point>[0-5]?\d)\s*分?|(?<half>半))?)(?!\d)'
$agendaScheduledTopic = '测验|考试|补考|上课|讲座|答辩|初赛|复赛|决赛|大赛|比赛|竞赛(?=时间|日期|定于|将于)|挑战赛|班会|开会|会议|集[合中]|报到|签到|通知|活动|培训|面试|作业|提交|缴费|填报|截止|报名|投票|安排'
$agendaTopic = "$agendaScheduledTopic|竞赛"
$agendaRevision = '(?<!不)(?:改到|改为|改至|改期|调整为|调整至|推迟|延后|提前(?!到场|到达|进场|入场|签到|准备)|延期|取消(?!报名|资格)|撤销|不再举办|不再举行)'
$agendaRangeSeparator='(?:[-－—–~～]+|至|到)'
$agendaTentative='暂定|拟定|待定|大概|另行通知|是否|能否|方便吗|[?？]'
$agendaContest='(?:大赛|竞赛|比赛|挑战赛)'

function Get-AgendaLocation([string]$Text) {
    if ($Text -match '(?:地点|地址|教室)\s*[:：]\s*(?<place>[^，,。；;！!？?\r\n]{1,60})') {
        return $Matches.place.Trim()
    }
}

function Get-AgendaKey([string[]]$Parts) {
    $encoded = ConvertTo-Json -InputObject @($Parts) -Compress
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes($encoded))).ToLowerInvariant()
}

function Resolve-AgendaDate([Text.RegularExpressions.Match]$Match, [DateTimeOffset]$Reference) {
    if ($Match.Groups['month'].Success) {
        $explicit = $Match.Groups['year'].Success
        $year = if ($explicit) { [int]$Match.Groups['year'].Value } else { $Reference.Year }
        try {
            $date = [DateTime]::new($year, [int]$Match.Groups['month'].Value, [int]$Match.Groups['day'].Value)
            if (-not $explicit) {
                if (($Reference.Date - $date).TotalDays -gt 275) { $date = $date.AddYears(1) }
                elseif (($date - $Reference.Date).TotalDays -gt 275) { $date = $date.AddYears(-1) }
            }
            return $date.ToString('yyyy-MM-dd')
        } catch [ArgumentOutOfRangeException] { return }
    }
    if ($Match.Groups['relative'].Success) {
        return $Reference.Date.AddDays(@{'今天'=0; '明天'=1; '后天'=2}[$Match.Groups['relative'].Value]).ToString('yyyy-MM-dd')
    }
    $day = $agendaWeekdays[$Match.Groups['weekday'].Value]
    if ($Match.Groups['week'].Success) {
        $monday = $Reference.Date.AddDays(-(([int]$Reference.DayOfWeek + 6) % 7))
        $offset = @{'下下'=14; '下'=7; '本'=0; '这'=0}[$Match.Groups['week'].Value]
        return $monday.AddDays(($day + 6) % 7 + $offset).ToString('yyyy-MM-dd')
    }
    $Reference.Date.AddDays(($day - [int]$Reference.DayOfWeek + 7) % 7).ToString('yyyy-MM-dd')
}

function Get-AgendaClock([string]$Portion) {
    $match = [regex]::Match($Portion, $agendaClock)
    if (-not $match.Success) { return }
    $number = $match.Groups['hour'].Value
    $hour = if ($number -match '^\d+$') { [int]$number } else {
        @{'一'=1;'二'=2;'两'=2;'三'=3;'四'=4;'五'=5;'六'=6;'七'=7;'八'=8;'九'=9;'十'=10;'十一'=11;'十二'=12}[$number]
    }
    $minute = if ($match.Groups['half'].Success) { 30 } elseif ($match.Groups['point'].Success) { [int]$match.Groups['point'].Value } else { [int]$match.Groups['minute'].Value }
    $part = $match.Groups['part'].Value
    if ($part -in '下午','傍晚','晚上' -and $hour -lt 12) { $hour += 12 }
    if ($part -eq '凌晨' -and $hour -eq 12) { $hour = 0 }
    if ($part -eq '中午' -and $hour -in 1,2) { $hour += 12 }
    '{0:00}:{1:00}' -f $hour,$minute
}

function Get-AgendaSubject([string]$Headline) {
    $title = $Headline.Trim() -replace '^[\s\p{P}\p{S}]+','' -replace '^(?:紧急通知|通知|更正|更新|补充通知)[\p{P}\s]+',''
    $end = [regex]::Match($title, "$agendaDate|$agendaRevision")
    if ($end.Success -and $end.Index -gt 0) { $title = $title.Substring(0,$end.Index) }
    $title = $title -replace '(?:具体)?(?:时间|日期)\s*[:：]?\s*(?:待定|未定|另行(?:通知|公布|确定)|待通知|待公布|拟定|暂定|确定)(?:在|为)?(?:[，,。；;].*)?$',''
    $title -replace '(?:时间|原定于|原定|将于|定于|请于|从|在|于|的|[\s\p{P}\p{S}])+$',''
}

function Get-AgendaClockRange([string]$Portion) {
    $times=[regex]::Matches($Portion,$agendaClock)
    if (-not $times.Count) { return }
    $left=$times[0].Index+$times[0].Length
    # 只有区间右端允许 24:00，保留通知标注的自然日，不把它送给通用的开场时刻解析。
    if ($Portion.Substring($left) -match "^\s*$agendaRangeSeparator\s*24[:：]00(?!\d|[:：]\d)") { return '24:00' }
    if ($times.Count -lt 2) { return }
    if ($Portion.Substring($left,$times[1].Index-$left) -notmatch "^\s*$agendaRangeSeparator\s*$") { return }
    $prefix=if (-not $times[1].Groups['part'].Success) { $times[0].Groups['part'].Value }
    $finish=Get-AgendaClock ($prefix+$times[1].Value)
    if ($finish -gt (Get-AgendaClock $Portion)) { $finish }
}

function Get-AgendaSlots([string]$Line, [Nullable[DateTimeOffset]]$Reference, [switch]$AsRanges) {
    $mentions = @([regex]::Matches($Line,$agendaDate) | Where-Object {
        -not ($_.Groups['relative'].Success -and $Line -match '(今天|明天|后天).{0,4}(发布|转发|提醒)')
    })
    $pending=$null
    for ($i=0; $i -lt $mentions.Count; $i++) {
        $m = $mentions[$i]
        if ($null -eq $Reference -and -not $m.Groups['year'].Success -and -not $pending) { continue }
        $ref = if ($null -eq $Reference) { [DateTimeOffset]::Now.ToOffset($agendaChina) } else { $Reference }
        if ($pending -and -not $m.Groups['year'].Success -and $m.Groups['month'].Success) {
            $ref=[DateTimeOffset]::Parse($pending.date+'T00:00:00+08:00')
        }
        $date = Resolve-AgendaDate $m $ref
        if (-not $date) { continue }
        $start = $m.Index + $m.Length
        $prefix=''
        if ($m.Groups['month'].Success -and $i+1 -lt $mentions.Count) {
            $next = $mentions[$i+1]
            $between = $Line.Substring($start,$next.Index-$start)
            # 星期既可紧跟日期，也可写在钟点后面。只在括号中修饰前一个日期。
            if (($next.Groups['weekday'].Success -or $next.Groups['relative'].Success) -and
                ($between -replace $agendaClock,'') -match '^\s*[(（]\s*(?:即|即为|也就是|就是|为|指)?\s*$') {
                $closing = $Line.Substring($next.Index+$next.Length)
                if ($closing -match '^\s*[)）]') {
                    # A weekday in parentheses qualifies the date rather than starting a second slot.
                    $calendarDate = [DateTime]::ParseExact($date,'yyyy-MM-dd',[Globalization.CultureInfo]::InvariantCulture)
                    $conflict=if ($next.Groups['weekday'].Success) {
                        $agendaWeekdays[$next.Groups['weekday'].Value] -ne [int]$calendarDate.DayOfWeek
                    } else { $null -eq $Reference -or (Resolve-AgendaDate $next $Reference) -ne $date }
                    $i++
                    if ($conflict) {
                        $pending=$null
                        $latest=if ($next.Groups['relative'].Success -and $Reference) {
                            @($date,(Resolve-AgendaDate $next $Reference) | Sort-Object)[-1]
                        }
                        $reason=if ($next.Groups['weekday'].Success) { '日期与星期不一致，请核对原通知' } else { '相对日期与标注日期不一致，请核对原通知' }
                        [pscustomobject]@{ date=$null; time=$null; end_date=$null; end_time=$null; conflicting_date=$true; latest_candidate=$latest; review_reason=$reason }
                        continue
                    }
                    $prefix=($between -split '[(（]',2)[0]
                    $start = $next.Index + $next.Length + $Matches[0].Length
                }
            }
        }
        $end = if ($i+1 -lt $mentions.Count) { $mentions[$i+1].Index } else { $Line.Length }
        $portion=$prefix+$Line.Substring($start,$end-$start)
        $slot=[pscustomobject]@{ date=$date; time=(Get-AgendaClock $portion); end_date=$null; end_time=$null }
        if ($pending) {
            if ($pending.date -le $date) {
                $pending.end_date=$date; $pending.end_time=$slot.time
                if ($portion -match '^\s*24[:：]00(?!\d|[:：]\d)') { $pending.end_time='24:00' }
                $pending
            } else {
                [pscustomobject]@{date=$null;time=$null;end_date=$null;end_time=$null;conflicting_date=$true;review_reason='结束日期早于开始日期，请核对起止时间'}
            }
            $pending=$null
            continue
        }
        if ($AsRanges -and $i+1 -lt $mentions.Count -and ($portion -replace $agendaClock,'') -match "^\s*$agendaRangeSeparator\s*$") {
            $pending=$slot
            continue
        }
        if ($AsRanges) {
            $slot.end_time=Get-AgendaClockRange $portion
            if ($slot.end_time) { $slot.end_date=$date }
        }
        $slot
    }
    if ($pending) { $pending }
}

function Get-AgendaActionLine([string]$Line) {
    # 只遮掉规则中的动词，保留原来的位置。改期和正式取消仍按原句解析。
    if ($Line -notmatch '提前|取消|撤销') { return $Line }
    [regex]::Replace($Line,'提前|取消|撤销',{
        param($hit)
        $left=($Line.Substring(0,$hit.Index) -split '[。；;！!\r\n]')[-1]
        $right=$Line.Substring($hit.Index+$hit.Length)
        if ($hit.Value -eq '提前') {
            if ($right -match '^.{0,16}(?:签到|签退|入场|进场|候场|到场|到达|集合|就座|准备|联系|安排|到位|报到|离场)' -or
                ($right -notmatch '^(?:至|到|为|了|举行|进行|开赛|开考)' -and $Line -match '签到|观众|入场|进场|报名|提前到场|提前准备')) { return '  ' }
        } elseif ($left -match '(?:不得|不许|不能|不可|禁止|严禁|不要|不准|不允许|不支持|无权|不接受|不可以|无需|请勿).{0,10}$' -or
            $right -match '^(?:报名|.{0,12}资格|.{0,3}(?:需|须|请|应|务必).{0,12}(?:找人|替补|替代|联系|报备|申请))' -or
            ($left -match '(?:报名成功|报名后|一经报名|确认报名)' -and $right -notmatch '^活动|^比赛')) { return '  ' }
        $hit.Value
    })
}

function Get-AgendaClassTitle([string[]]$Lines,[string]$Headline) {
    $numbering='^\s*(?:(?:\d+\uFE0F?\u20E3)|(?:[（(]?[一二三四五六七八九十\d]{1,3}[)）、.．]))\s*'
    $title=($Headline -replace $numbering,'').Trim()
    if (($title -replace '[^\p{L}]','') -match '^(?:活动|比赛|报名|讲座|上课|签到|入场)?(?:时间|日期|地点|安排|通知|须知|要求)$') {
        $previous=@(foreach ($raw in $Lines) {
            if ($raw -ceq $Headline) { break }
            $name=($raw -replace $numbering,'').Trim()
            if ($name.Length -in 3..68 -and $name -match '[\p{L}]{2}' -and $name -notmatch '^(?:各位|大家|请|同学们|转发|通知[：:])|[。；;]') { $name }
        })
        if ($previous.Count) { $title=$previous[0] }
        elseif ($Lines -match '^(?:活动)?(?:主题|名称)\s*[:：]') {
            $title=(@($Lines -match '^(?:活动)?(?:主题|名称)\s*[:：]')[0] -replace '^.*?[:：]\s*','')
        }
    }
    $title=($title -replace '^[^\p{L}\p{N}]+','').Trim()
    $title
}

function Get-AgendaPhase([string]$Text) {
    if ($Text -match '(报名|申报|投票)(?:开始|截止|截至|时间|日期|通道)') { return $Matches[1] }
    if ($Text -match '提交(?:时间|截止)|作品(?:提交|上交)') { return '提交' }
    if ($Text -match "(初赛|复赛|决赛)(?:具体|的)?(?:时间|日期|安排|名单|入围|地点|[：:]|$agendaRevision)") { return $Matches[1] }
}

$agendaUndated='择日|择期|(?:时间|日期).{0,4}(?:待定|未定|另行(?:通知|公布|确定)|待通知|待公布)|下周末'
function Get-AgendaCourseSubmission([string]$Line,[string]$Heading,[string]$Title) {
    if ("$Heading $Line" -notmatch '作业|心得|听后感|观后感') { return }
    # 只解释带日期的提交要求。后文的缺勤、扣分条款不能反向定义谁要交。
    $sentence=($Line -split '[。；;]' | Where-Object { $_ -match $agendaDate } | Select-Object -First 1)
    # 菜单名称中也会出现“作业”或“提交”。不让界面文字决定交付物或截断渠道。
    $request="$Heading $sentence" -replace '[“「"][^”」"]{0,30}[/／][^”」"]{0,30}[”」"]|[“「"][^”」"]{1,40}[”」"](?=处|栏|页面|板块)',''
    if (-not $sentence -or $request -notmatch '作业|心得|听后感|观后感' -or
        $request -notmatch '提交|上交|上传|递交|交至|补交|交作业|作业截止' -or
        $request -match '(?:无需|不用|不必|不需要|暂不).{0,6}(?:提交|上交|上传|递交|补交)') { return }
    $object=if ($request -match '(讲座作业|培训作业|实践作业|课程作业|课后作业|听讲心得|讲座心得|学习心得|心得体会|心得|听后感|观后感)') { $Matches[1] }
        elseif ($Title -match '讲堂|讲座') { '讲座作业' } else { '作业' }
    $channel=$null
    if ($sentence -match '(?:在|通过|登录|进入|前往)(?<channel>(?:“[^”]{1,40}”|「[^」]{1,40}」|"[^"]{1,40}"|[^“「"，,；;。]){1,56}?)(?:处|中|内|上)?(?:完成|进行)?(?:提交|上交|上传|递交|补交)') {
        $channel=$Matches.channel.Trim()
        if ($channel -match $agendaDate -or $channel -match '^\d|^规定时间') { $channel=$null }
    }
    if (-not $channel -and $sentence -match '(?:提交|上交|上传|递交|发送|交)(?:至|到)(?<channel>[^，,；;。]{1,56})') {
        $channel=$Matches.channel.Trim()
    }
    $reason=if ($request -match '(参会|到会|参训|听讲|参加(?:本次|此次)?(?:讲座|培训|活动|会议))(?:的)?(?:同学|学生|人员|者)') {
        '仅适用于'+$Matches[0]+'，请核对本人是否参加'
    } elseif ($request -match '(?:缺席|缺勤|未到|未能参加|请假).{0,20}(?:证明|提交|补交)') {
        '仅涉及缺席或请假人员，请核对本人是否需补交'
    } elseif ($request -match $agendaTentative) { '请核对作业提交时间' }
    elseif ($Title -match '抽签结果|中签|名单' -and $request -notmatch '(?:全体|所有|每位)(?:同学|学生)') { '请核对本人是否需要提交'+$object }
    $deadline=$request -match '截止|截至|之前|以前|[分时点\d）)]\s*前'
    [pscustomobject]@{
        phase=if ($deadline) { $object+'截止' } else { $object+'提交' }
        location=$channel; reason=$reason
        conditions=@($Line -split '(?<=[。；;])' | Where-Object {
            $_ -match '学分|扣分|计分|成绩' -and $_ -match '作业|心得|补交|提交' -and $_ -notmatch '签到|入场|进场|签退'
        })
    }
}

function Read-AgendaNotice([string]$Text, [Nullable[DateTimeOffset]]$Reference, $Origin, [string]$QuotedText) {
    if ([string]::IsNullOrWhiteSpace($Text) -or ($Text -notmatch $agendaTopic -and $QuotedText -notmatch $agendaTopic)) { return }
    $lines = @(($Text -replace 'https?://[^\s　<>]+','') -split '\r?\n' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    if ($lines.Count -eq 0) { return }
    $headline = @($lines | Where-Object {
        $_ -match "$agendaTopic|$agendaRevision" -and -not ($_.Length -lt 65 -and $_ -match '^(各位|大家).*?(转发|发至|发到|转至).{0,10}班群')
    } | Select-Object -First 1)
    if ($headline.Count -eq 0) { return }
    $display=Get-AgendaClassTitle $lines $headline[0]
    $subject = Get-AgendaSubject $display
    $venue = Get-AgendaLocation $Text
    if (-not $display) { return }
    # 归并使用原有主题和消息序号。提取日期的行经常没有活动名，另外保留完整标题行供回看。
    $originalTitle=($Text -split '\r?\n') | Where-Object { ($_ -replace 'https?://[^\s　<>]+','').Contains($display) } | Select-Object -First 1
    $venueRules=@($lines | Where-Object {
        $_ -match '签到|签退|进场|入场|到场|替补|候补|替代|取消|提前|入围名单|参赛资格' -and
        $_ -notmatch $agendaDate -and $_.Length -le 280
    } | Select-Object -Unique)
    # 同行并列的活动和作业各自有日期。保留作业时点之后的渠道与完整条件句。
    $lines=@(foreach ($raw in $lines) {
        if ($raw -match '作业|心得|听后感|观后感' -and $raw -match $agendaDate) {
            $part=''
            foreach ($clause in ($raw -split '(?<=[；;。])|(?<=[，,])(?=\s*(?:作业要求|课后作业|作业提交))')) {
                if ($part -match $agendaDate -and $clause -match $agendaDate) { $part.Trim(); $part='' }
                $part+=$clause
            }
            if ($part) { $part.Trim() }
        } else { $raw }
    })
    $location=$venue
    $conditions=$venueRules
    $optional=$display -match "$agendaContest|投票|自愿|观众|志愿者|门票|招募|义修|义卖|报名|入围|名单" -or
        $Text -match '自愿报名|有意向|感兴趣|欢迎.{0,10}报名|招募.{0,8}(?:观众|志愿)|报名成功后|观众.{0,12}(?:进场|入场)'
    $mandatory=$Text -match '(?:全体|所有|每位|每名)(?:班级|本班|班上)?(?:同学|学生|人员).{0,10}(?:必须|务必|均需|均须|须参加|需参加|按时参加)|(?:要求|请|务必|必须)(?:本班)?(?:全体|所有)(?:同学|学生).{0,10}(?:参加|到场|完成|提交)'
    # 报名者必须签到，不等于所有收到通知的人必须报名。
    $requiredSignup=$Text -match '(?:(?:全体|所有|每位|每名)(?:本班)?(?:同学|学生|人员)(?:均|都)?(?:必须|务必|需|须|应)|(?:要求|务必|必须)(?:本班)?(?:全体|所有)(?:同学|学生))[^，,。；;！!\r\n]{0,16}(?<!取消|撤销|无需|不必)报名(?!截止|截至|时间|日期|后|成功|人员|者)'
    $requiredAttendance=$mandatory -and $Text -match '(?:全体|所有|每位|每名)(?:本班)?(?:同学|学生)(?:均|都)?(?:必须|务必|需|须|应)(?:按时)?(?:参加|出席)' -and
        $Text -notmatch '(?:报名成功|成功报名|报名后|中签后|入围后|入选后)[^。；;\r\n]{0,12}(?:全体|所有|每位|每名)'
    $roster=$Text -match '抽签结果|中签(?:名单|同学|人员)|入选(?:名单|同学|人员)|名单(?:内|中|上)的?(?:同学|人员)'
    $sent = if ($null -ne $Reference) { $Reference.ToString('yyyy-MM-dd HH:mm zzz') } else { $Origin.sent_at }
    $sortTime = if ($null -ne $Reference) { $Reference.ToUnixTimeMilliseconds() } else { $Origin.timestamp_ms }
    $sequence = 0
    $latestCandidate=$null
    $make = {
        param($slot,$prior,[string]$action,[string]$category,[string]$line,[string]$reason,[bool]$windowEnd=$false)
        $excerpt = if ($line.Length -gt 280) { $line.Substring(0,280) } else { $line }
        $label=$display
        if ($phase -and -not $label.Contains($phase)) {
            $label+=' · '+$phase
            if ($phase -in '报名','提交' -and $line -match '截止|截至|前提交|前报名') { $label+='截止' }
        }
        [pscustomobject]@{
            id = Get-AgendaKey @($Origin.account,$Origin.conversation_id,$Origin.message_id,$Origin.nested_path,[string]$sequence)
            key = ($subject -replace '[^\p{L}\p{N}]','').ToLowerInvariant()
            nested_path=$Origin.nested_path; ordinal=$sequence
            title=$label; date=$slot.date; time=$slot.time; end_date=$slot.end_date; end_time=$slot.end_time
            category=$category; action=$action; location=$location; conditions=$conditions; phase=$phase
            original_title=$originalTitle; review_reason=if ($reason) { $reason }
            window_end=$windowEnd
            old_date=$prior.date; old_time=$prior.time; old_end_date=$prior.end_date; old_end_time=$prior.end_time
            latest_candidate=$latestCandidate
            group=$Origin.group; message_id=$Origin.message_id; sent_at=$sent; timestamp_ms=$sortTime
            account=$Origin.account; conversation_id=$Origin.conversation_id
            forward_id=$Origin.forward_id; excerpt=$excerpt; outer_timestamp_ms=$Origin.timestamp_ms
            outer_sender_id=$Origin.outer_sender_id; outer_sender_name=$Origin.outer_sender_name
            outer_direction=$Origin.outer_direction; source_sender_name=$Origin.source_sender_name
        }
    }

    $emitted = $false
    $phase=$null
    $pendingLines=[Collections.Generic.List[string]]::new()
    $datedPhases=@{}
    for ($i=0; $i -lt $lines.Count; $i++) {
        $line = $lines[$i]
        $location=$venue
        $conditions=$venueRules
        $latestCandidate=$null
        $heading=if ($i -gt 0 -and $lines[$i-1].Length -le 40 -and $lines[$i-1] -match '时间|日期|安排' -and $lines[$i-1] -notmatch $agendaDate) { $lines[$i-1] }
        $phase=Get-AgendaPhase $line
        if (-not $phase) { $phase=Get-AgendaPhase "$heading $display" }
        if (-not $phase -and $display -match '开始报名|报名开始|开放报名' -and "$heading $line" -match '截止|截至|前报名') { $phase='报名' }
        $workHeading=if ($i -gt 0 -and $lines[$i-1] -match '(?:作业|心得|听后感|观后感)(?:要求|提交|截止|时间)[：:\s]*$') { $lines[$i-1] }
        $submission=Get-AgendaCourseSubmission $line $workHeading $display
        if ($submission) {
            $phase=$submission.phase
            $location=$submission.location
            $conditions=$submission.conditions
        } elseif ("$display $line" -match '考试|测验|测评') {
            # 考试开放区间和单人限时是不同约束。只读明确给出的平台和时长，不用区间推算答题时长。
            if ($line -match '(?:在|通过|登录|进入|使用)(?<platform>[^，。；;（）\d:：]{2,30}?)(?:进行|参加|开展|完成)(?<mode>(?:线上|在线|网络)(?:考试|测验|测评|答题))') {
                $location=$Matches.platform.Trim()+'（'+$Matches.mode+'）'
            }
            if ($line -match '(?:(?:每位|每名|每个|每)(?:考生|学生|人|同学)的?)?(?:单次)?(?:答题|作答|考试)(?:时长|时间|用时|限时)(?:为|是|不超过|仅限|[:：])?\s*\d+(?:\.\d+)?\s*(?:分钟|小时)') {
                $conditions=@($conditions+$Matches[0] | Select-Object -Unique)
            }
        }
        $actionLine=Get-AgendaActionLine $line
        if ($Text -match '签到|报到' -and $line -match '提前(?:半|\d+|[一二三四五六七八九十]+)(?:分钟|小时).{0,24}同学' -and $line -notmatch '改为|调整至|提前到|提前至|改到|时间提前') {
            $actionLine=$actionLine -replace '提前','  '
        }
        $revision = [regex]::Match($actionLine,$agendaRevision)
        if ($revision.Success) {
            $beforeRevision = $line.Substring(0,$revision.Index)
            $conditional = '(?:如果|倘若|如遇|如有|如因|如未|如需|如不|若|除非|视情况|根据.{1,24}情况)'
            $afterRevision = $line.Substring($revision.Index+$revision.Length)
            $uncertain = $line -match '[？?]|(?:吗|么|呢)$' -or $beforeRevision -match "$conditional[^。；;]*$|(?:是否|可能|或将|考虑|暂定|拟|没有|未).{0,8}$" -or
                $afterRevision -match "^\s*[（(]?\s*$conditional"
            if ($QuotedText -and ($subject.Length -lt 4 -or $headline[0] -notmatch $agendaTopic)) {
                $subject = Get-AgendaSubject (($QuotedText -split '\r?\n',2)[0])
            }
            $past = @(Get-AgendaSlots $beforeRevision $Reference -AsRanges)
            $after = @(Get-AgendaSlots $afterRevision $Reference -AsRanges)
            $quotedSlots = @()
            if ($past.Count -eq 0 -and $QuotedText) {
                $quotedSlots = @(Get-AgendaSlots $QuotedText $null -AsRanges)
            }
            $prior = if ($past.Count -eq 1) { $past[0] } elseif ($quotedSlots.Count -eq 1) { $quotedSlots[0] }
            $cancel = $revision.Value -match '取消|撤销|不再'
            if ($cancel -and -not $prior -and $after.Count -eq 1) { $prior = $after[0] }
            $slot = if (-not $cancel -and $after.Count -eq 1 -and ($prior -or $revision.Value -match '到|为|至')) { $after[0] }
            $dateConflict = @($past + $after + $quotedSlots | Where-Object conflicting_date).Count -gt 0
            $action = if ($uncertain -or $dateConflict) { 'review' } elseif ($cancel) { 'cancel' } elseif ($slot) { 'move' } else { 'review' }
            if ($dateConflict) { $latestCandidate=@($past+$after+$quotedSlots | Where-Object latest_candidate | ForEach-Object latest_candidate | Sort-Object)[-1] }
            if ($uncertain -and $cancel -and -not $dateConflict) {
                if ($prior) { $slot=$prior }
                elseif ($emitted -and $line -in $conditions -and $beforeRevision -match $conditional) { continue }
            }
            $reason=if ($dateConflict) { @($past+$after+$quotedSlots | Where-Object conflicting_date)[0].review_reason }
            & $make $slot $prior $action '待确认' $line $reason
            $sequence++
            $emitted = $true
            continue
        }
        if ($line -match $agendaUndated -and $line -notmatch $agendaDate) { $pendingLines.Add($line); continue }
        if (-not $submission -and $line -notmatch $agendaScheduledTopic -and $line -notmatch '^.{0,12}(时间|日期|地点|安排|于)|^[【（(]?(20\d{2}|\d{1,2}\s*月|下周|本周|星期)') { continue }
        $slots = @(Get-AgendaSlots $line $Reference -AsRanges)
        if ($slots.Count -eq 0) { continue }
        $endsRegistration = "$heading $line" -match '报名时间|报名截止|投票截止|申报时间|提交截止'
        if ($endsRegistration -and $slots.Count -gt 1) { $slots = @($slots[-1]) }
        foreach ($slot in $slots) {
            $sourceLine=$line
            if ($slot.conflicting_date) {
                $latestCandidate=$slot.latest_candidate
                & $make $null $null 'review' '待确认' $line $slot.review_reason
                $latestCandidate=$null
                $sequence++
                $emitted = $true
                continue
            }
            if (-not $slot.time -and @($slots | Where-Object { $_.date -eq $slot.date -and $_.time }).Count) { continue }
            $windowEnd=$endsRegistration -and $slot.end_date
            if ($windowEnd) {
                $slot.date=$slot.end_date; $slot.time=$slot.end_time; $slot.end_date=$null; $slot.end_time=$null
            }
            if (-not $slot.time -and -not $slot.end_date -and $i+1 -lt $lines.Count -and $lines[$i+1] -match '^\s*(时间[:： ]*|上午|下午|晚上|中午|\d{1,2}[:：])') {
                if ($lines[$i+1] -notmatch $agendaDate) {
                    $slot.time=Get-AgendaClock $lines[$i+1]
                    $slot.end_time=Get-AgendaClockRange $lines[$i+1]
                    if ($slot.end_time) { $slot.end_date=$slot.date }
                    if ($slot.time) {
                        $span=[regex]::Match($Text,([regex]::Escape($line)+'\s+'+[regex]::Escape($lines[$i+1])))
                        if ($span.Success) { $sourceLine=$span.Value }
                    }
                }
            }
            $signup=$phase -eq '报名' -or "$heading $line" -match '报名(?:截止|截至|时间|日期)|(?:截止|截至).{0,15}报名|前报名'
            $reason=if ($slot.end_time -ne '24:00' -and $sourceLine -match '(?<!\d)24[:：]\d{2}') {
                    if ($sourceLine -match "24[:：]\d{2}\s*$agendaRangeSeparator") { $slot.time=$null }
                    '时刻标注无效，24:00 只能作为区间终点，请核对原通知'
                }
                elseif ($submission) { $submission.reason }
                elseif ($line -match '(?:缺席|缺勤|未到|未能参加|请假).{0,15}(?:证明|提交)|提交.{0,18}(?:未到|缺勤|请假)') { '仅涉及缺席或请假人员，请核对本人是否需补交' }
                elseif ($signup -and $requiredAttendance -and -not $requiredSignup) { '要求全员参加，请核对是否还需本人报名' }
                elseif ($roster -and -not $signup) { '请核对本人是否在参加名单中' }
                elseif ("$heading $line" -match '暂定|拟定|待定|大概|另行通知') { '时间尚未确定，以后续通知为准' }
            $category = if ($reason -or "$heading $line" -match $agendaTentative -or $display -match '面试') { '待确认' }
            elseif ($submission) { '截止' }
            elseif ($signup) { if ($requiredSignup) { '截止' } else { '自愿' } }
            elseif (-not $mandatory -and ($optional -or $line -match '投票|报名|自愿|有意向|观众|志愿者|入围|名单')) { '自愿' }
            elseif ($endsRegistration -or $line -match '截止|提交|交作业|缴费|填报|请于.{0,25}前' -or $display -match '截止|提交|交作业') { '截止' }
            else { '安排' }
            & $make $slot $null 'announce' $category $sourceLine $reason $windowEnd
            if ($phase) { $datedPhases[$phase]=$true }
            $sequence++
            $emitted = $true
        }
    }

    $latestCandidate=$null
    $location=$venue
    $conditions=$venueRules
    foreach ($pendingLine in ($pendingLines | Select-Object -Unique)) {
        $phase=Get-AgendaPhase $pendingLine
        if ($emitted -and (-not $phase -or $datedPhases[$phase])) { continue }
        & $make $null $null 'review' '待确认' $pendingLine
        $sequence++
        $emitted=$true
        if ($phase) { $datedPhases[$phase]=$true }
    }
}

function Get-AgendaForwardEntries($Forward,$Origin,[string]$Path='') {
    for ($i=0; $i -lt $Forward.records.Count; $i++) {
        $record = $Forward.records[$i]
        $nested = $Origin.Clone()
        $nested.nested_path = "$Path/$i"
        $nested.source_sender_name = $record.sender
        $seconds = 0L
        $sent = $null
        $precision=$null
        if ([long]::TryParse([string]$record.source_time_seconds, [ref]$seconds) -and $seconds -gt 0 -and $seconds -lt 4102444800) {
            $sent = [DateTimeOffset]::FromUnixTimeSeconds($seconds).ToOffset($agendaChina)
            $precision='second'
        } elseif ([string]$record.source_time -match '^20\d{2}[-/.年]') {
            $local = [DateTime]::MinValue
            if ([DateTime]::TryParse($record.source_time,[ref]$local)) {
                $sent = [DateTimeOffset]::new([DateTime]::SpecifyKind($local,[DateTimeKind]::Unspecified),$agendaChina)
                $precision=if ($record.source_time -match '\d{1,2}:\d{2}:\d{2}') { 'second' }
                    elseif ($record.source_time -match '\d{1,2}:\d{2}') { 'minute' } else { 'day' }
            }
        }
        $nested.forward_id = if ($record.message_uuid) { 'uuid:'+$record.message_uuid }
        elseif ($record.from_new_msg_id -match '^[1-9]\d{5,}$') { 'msg:'+$record.from_new_msg_id }
        else { $null }
        if ($record.text) { [pscustomobject]@{text=$record.text;sent=$sent;time_precision=$precision;origin=$nested;quoted=$record.quote.text} }
        if ($record.forwarded) { Get-AgendaForwardEntries $record.forwarded $nested $nested.nested_path }
    }
}

function Read-AgendaForward($Forward,$Origin,[string]$Path='') {
    foreach ($entry in (Get-AgendaForwardEntries $Forward $Origin $Path)) {
        Read-AgendaNotice $entry.text $entry.sent $entry.origin $entry.quoted
    }
}

function New-AgendaEvent($Notice) {
    [pscustomobject]@{
        id=$Notice.id; revision=0; key=$Notice.key; forward_id=$Notice.forward_id; status='active'
        date=$Notice.date; time=$Notice.time; end_date=$Notice.end_date; end_time=$Notice.end_time
        title=$Notice.title; category=$Notice.category; location=$Notice.location
        conditions=@($Notice.conditions | Where-Object { $_ }); phase=$Notice.phase; review_reason=$Notice.review_reason
        group=$Notice.group; source=$Notice.excerpt; message_id=$Notice.message_id; sent_at=$Notice.sent_at
        origin=$Notice; origins=@((Get-AgendaSourceReference $Notice))
    }
}

function Get-AgendaSourceReference($Notice) {
    $Notice | Select-Object account,conversation_id,group,message_id,sent_at,outer_timestamp_ms,
        outer_sender_id,outer_sender_name,outer_direction,source_sender_name,excerpt,nested_path,action,conditions,original_title
}

function Test-AgendaContestContinuation($Item,$Notice) {
    # 同一天、同一个群，仅补原先缺少的时刻或地点。不同学校、届次、轮次及场次独立保留。
    if ($Item.title -notmatch $agendaContest -or $Notice.title -notmatch $agendaContest -or
        $Item.phase -in '提交','报名','申报','投票' -or $Notice.phase -in '提交','报名','申报','投票' -or
        ($Item.phase -and $Notice.phase -and $Item.phase -ne $Notice.phase) -or
        ($Item.time -and $Notice.time -and $Item.time -ne $Notice.time) -or
        ($Item.location -and $Notice.location -and $Item.location -cne $Notice.location) -or
        $Item.end_date -ne $Notice.end_date -or $Item.end_time -ne $Notice.end_time) { return $false }
    # 同一大赛同一时刻也可能有不同赛道，不能只按上级赛事名归并。
    if ("$($Item.title) $($Notice.title)" -match '子项目|分赛项|赛道|组别') { return $false }
    $names=@(foreach ($title in $Item.title,$Notice.title) {
        $clean=$title -replace '[^\p{L}\p{N}]',''
        $stem=[regex]::Match($clean,"^.+?$agendaContest").Value
        [pscustomobject]@{stem=$stem;school=[regex]::Match($stem,'(?:[\p{L}]{2,8}大学|[\p{L}]{2,8}学院)').Value
            edition=[regex]::Match($stem,'第[\d一二三四五六七八九十百]+届').Value;year=[regex]::Match($stem,'20\d{2}年').Value}
    })
    foreach ($field in 'edition','year','school') {
        if ($names[0].$field -and $names[1].$field -and $names[0].$field -cne $names[1].$field) { return $false }
    }
    $a=$names[0].stem; $b=$names[1].stem
    if ($a -ceq $b -and $a.Length -ge 5) { return $true }
    $context=($names[0].school -and $names[0].school -ceq $names[1].school) -or
        "$($Item.title) $($Notice.title)" -match '入围|晋级|名单'
    $context -and $a.Length -ge 8 -and $b.Length -ge 8 -and $a.Substring($a.Length-8) -ceq $b.Substring($b.Length-8)
}

function Add-AgendaAnnouncement($Item,$Notice) {
    $newDetail=(-not $Item.time -and $Notice.time) -or (-not $Item.location -and $Notice.location) -or (-not $Item.phase -and $Notice.phase)
    $Item.origins+=Get-AgendaSourceReference $Notice
    $Item.conditions=@(@($Item.conditions)+@($Notice.conditions) | Where-Object { $_ } | Select-Object -Unique)
    if ($Notice.review_reason) { $Item.review_reason=$Notice.review_reason }
    if ($newDetail) {
        if ($Notice.time) { $Item.time=$Notice.time }
        if ($Notice.location) { $Item.location=$Notice.location }
        if ($Notice.phase) { $Item.phase=$Notice.phase }
        $Item.revision++
        $Item.source=$Notice.excerpt; $Item.sent_at=$Notice.sent_at; $Item.message_id=$Notice.message_id
        if ($Notice.phase) { $Item.title=$Notice.title }
    }
    if ($Notice.category -eq '自愿' -and $Item.category -eq '安排') { $Item.category='自愿' }
}

function Test-AgendaAwaitingDate($Notice) {
    $Notice.action -eq 'review' -and -not $Notice.date -and $Notice.excerpt -match $agendaUndated -and
        $Notice.excerpt -notmatch "$agendaRevision|[?？]"
}

function Resolve-AgendaNotices([object[]]$Notices, [string]$Today,[string]$Horizon,[long]$Recent) {
    $items = [Collections.Generic.List[object]]::new()
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($notice in ($Notices | Sort-Object timestamp_ms, outer_timestamp_ms, message_id, nested_path, ordinal, id)) {
        if (-not $seen.Add($notice.id)) { continue }
        if ($notice.action -eq 'interview') {
            if ($notice.status -eq 'cancelled') { continue }
            $item = New-AgendaEvent $notice
            $item.origins = @($notice.origins)
            $item.revision = $notice.revision
            $item | Add-Member interview ($notice | Select-Object company,position,round,contact,materials,meeting_link,meeting_id,confirmed,pending)
            $last=$notice.origins[-1]
            $item.message_id=$last.message_id; $item.source=$last.excerpt; $item.sent_at=$last.sent_at
            $items.Add($item)
            continue
        }
        $specific = $notice.key.Length -ge 4 -or $notice.key -in '班会','班级会','班级会议'
        if ($notice.action -eq 'announce') {
            $sameDay=@($items | Where-Object {
                $_.status -eq 'active' -and $_.origin.action -eq 'announce' -and $_.date -eq $notice.date -and
                $_.origin.account -ceq $notice.account -and $_.origin.conversation_id -ceq $notice.conversation_id
            })
            $existing = @($sameDay | Where-Object {
                $_.key -ceq $notice.key -and $_.time -eq $notice.time -and $_.category -eq $notice.category -and
                $_.end_date -eq $notice.end_date -and $_.end_time -eq $notice.end_time -and
                $_.phase -eq $notice.phase -and $_.location -ceq $notice.location
            })
            if (-not $existing.Count -and $notice.title -match $agendaContest) {
                $existing=@($sameDay | Where-Object { Test-AgendaContestContinuation $_ $notice })
            }
            if ($existing.Count -eq 1 -and $specific) {
                Add-AgendaAnnouncement $existing[0] $notice
                continue
            }
            $added=New-AgendaEvent $notice
            if ($specific -and $notice.date) {
                # 同群同轮次明确公布日期后，让先前的“时间待定”成为依据，不额外留一条待办。
                $waiting=@($items | Where-Object {
                    $_.status -eq 'active' -and -not $_.date -and $_.key -ceq $notice.key -and $_.phase -eq $notice.phase -and
                    $_.origin.account -ceq $notice.account -and $_.origin.conversation_id -ceq $notice.conversation_id -and
                    (Test-AgendaAwaitingDate $_.origin)
                })
                if ($waiting.Count -eq 1) {
                    $waiting[0].status='superseded'
                    $added.id=$waiting[0].id
                    $added.revision=$waiting[0].revision+1
                    $added.origins=@($waiting[0].origins)+@($added.origins)
                    if (-not $added.conditions) { $added.conditions=$waiting[0].conditions }
                }
            }
            $items.Add($added)
            continue
        }
        if ($notice.action -in 'cancel','move' -and $specific) {
            $matches = @($items | Where-Object {
                $_.status -eq 'active' -and $_.key -ceq $notice.key -and
                $_.origin.account -ceq $notice.account -and $_.origin.conversation_id -ceq $notice.conversation_id -and
                ($_.origin.action -eq 'announce' -or (Test-AgendaAwaitingDate $_.origin)) -and
                (-not $notice.old_date -or $_.date -eq $notice.old_date) -and
                (-not $notice.old_time -or $_.time -eq $notice.old_time) -and
                (-not $notice.old_end_date -or $_.end_date -eq $notice.old_end_date) -and
                (-not $notice.old_end_time -or $_.end_time -eq $notice.old_end_time) -and
                (-not $notice.phase -or -not $_.phase -or $_.phase -eq $notice.phase)
            })
            if ($matches.Count -eq 1) {
                $item = $matches[0]
                $item.revision++
                $item.origins += Get-AgendaSourceReference $notice
                $item.group = $notice.group; $item.source = $notice.excerpt; $item.message_id = $notice.message_id; $item.sent_at = $notice.sent_at
                if ($notice.action -eq 'cancel') { $item.status = 'cancelled' }
                else {
                    $item.date = $notice.date; $item.time = $notice.time
                    $item.end_date=$notice.end_date; $item.end_time=$notice.end_time
                    $item.review_reason=$null
                    if ($notice.phase) { $item.phase=$notice.phase }
                    if ($notice.conditions) { $item.conditions=@($notice.conditions) }
                    $shortTitle = Get-AgendaSubject $item.origin.title
                    if ($shortTitle) { $item.title = $shortTitle }
                    if ($notice.location) { $item.location = $notice.location }
                    if (-not $notice.time -and -not $notice.end_date -and $item.category -ne '自愿') { $item.category = '待确认' }
                }
                continue
            }
        }
        if ($notice.action -eq 'review' -and -not $notice.date -and $notice.phase -and $notice.excerpt -match $agendaUndated) {
            # 已有一个拟定区间时，把后续待定原话留在这一轮，不另造无日期副本。
            $tentative=@($items | Where-Object { $_.status -eq 'active' -and $_.key -ceq $notice.key -and $_.phase -eq $notice.phase -and
                $_.origin.account -ceq $notice.account -and $_.origin.conversation_id -ceq $notice.conversation_id -and
                $_.category -eq '待确认' -and ($_.end_date -ge $Today -or $_.date -ge $Today) })
            if ($tentative.Count -eq 1) {
                $tentative[0].origins+=Get-AgendaSourceReference $notice
                $tentative[0].conditions=@(@($tentative[0].conditions)+@($notice.excerpt) | Select-Object -Unique)
                continue
            }
        }
        if (($notice.outer_timestamp_ms -ge $Recent -or (Test-AgendaAwaitingDate $notice)) -and
            -not ($notice.old_date -and $notice.old_date -lt $Today -and $notice.old_end_date -lt $Today -and -not $notice.date) -and
            (-not $notice.latest_candidate -or $notice.latest_candidate -ge $Today)) {
            $item = New-AgendaEvent $notice
            $item.title = '需核对 · ' + $item.title
            $item.category = '待确认'
            $items.Add($item)
        }
    }
    $items | Where-Object { $_.status -eq 'active' -and ((-not $_.date -and $_.origin.outer_timestamp_ms -ge $Recent) -or
        ($_.date -and ($_.date -ge $Today -or $_.end_date -ge $Today) -and $_.date -le $Horizon)) }
}

function Get-AgendaDisplayTitle($Event) {
    # 只在身份、改期、去重均已确定后整理显示文字。缓存中的原始标题、主题和原话不参与改写。
    if ($Event.interview) { return $Event.title }
    $title=$Event.title -replace '^需核对\s*·\s*',''
    $phase=$Event.phase
    if ($phase) { $title=$title -replace ("\s*·\s*"+[regex]::Escape($phase)+'(?:截止)?$'),'' }
    $title=$title -replace '\p{So}|[\uD83C-\uD83E][\uDC00-\uDFFF]|[\uFE0F\u200D]|(?:^|\[)(?:庆祝|烟花|礼花|玫瑰|鼓掌|加油|强|爱心|太阳|跳跳)\]',''
    $title=$title -replace '”[—－-]+“','·' -replace '[“”【】]','' -replace '\s+',' '
    $title=$title -replace '^(?:(?:以下(?:是|为)|现将|现转发|转发|关于|有关|紧急通知|补充通知|(?:活动)?通知[：:])\s*)+',''
    $title=$title.Trim(' ','#','，',',','：',':','！','!','。','；',';','、','·','—','-')
    # 日期和时刻已有独立栏。只在日期前已有明确事项时去掉其后的通知正文。
    $stamp=[regex]::Match($title,$agendaDate)
    if ($stamp.Success) {
        $before=$title.Substring(0,$stamp.Index) -replace '(?:具体时间|日期|时间|暂定|拟定|定于|将于|安排在|请于|从|于|在|[\s，,：:（(])+$',''
        $after=$title.Substring($stamp.Index+$stamp.Length) -replace "^\s*(?:[（(](?:本|下)?(?:周|星期)[一二三四五六日天][）)])?\s*(?:$agendaClock)?[\s，,：:]*",''
        if ($before -match "$agendaTopic|讲堂|征集|交流会") {
            $title=$before
            if ($after -match '^(?:仅限?|限|面向|参加对象[：:])[^，,。；;]{2,16}(?:学生|新生|同学|人员|代表|选手)') { $title+=' · '+$Matches[0] }
        } elseif ($after -match $agendaTopic) {
            $title=$before+($after -split '[。；;，,]',2)[0]
        }
    }
    $title=$title -replace '(?:具体)?(?:时间|日期)(?:待定|未定|另行(?:通知|公布|确定)|待通知).*$',''
    $title=$title -replace '^(?:第[\d一二三四五六七八九十百]+届).+?(?:季|周|节|月|系列活动)之(?=第[\d一二三四五六七八九十百]+届)',''
    $title=$title -replace '(?<=》)课程(?=期末|期中|考试|补考|测验)','' -replace '^本学期(?=《)','' -replace '学期(?=《)',' '
    $title=$title -replace '(?:\s*的)?(?:活动公告|相关通知|有关通知|通知|公告)[。！!\s]*$',''
    if ($phase -match '^(?<object>.*(?:作业|心得|心得体会|听后感|观后感))(?:截止|提交)$') {
        $object=$Matches.object
        $title=$title -replace '(?:抽签结果|中签名单|入选名单|参加名单|作业要求).*$',''
        if ($title -match '^([^/／]+?第[\d一二三四五六七八九十百]+讲)[/／]') { $title=$Matches[1] }
        $title=$title -replace ([regex]::Escape($object)+'(?:提交|上交|上传)?(?:截止|截至)?(?:时间|日期)?$'),$phase
    }
    $title=$title -replace '(?<=[大竞战]赛)比赛$','' -replace '\s*子项目\s*',' · '
    $title=$title -replace '\s*有效参与名单(?:和|及)(初赛|复赛|决赛)名单$',' · 参与及$1名单'
    $title=$title -replace '(?:就要|即将|要|正式)?(?:开始报名|开放报名|报名开始|开始|开赛)(?:啦|了|喽|咯|吧)?[！!。\s]*$',''
    $title=$title -replace '^[，,：:！!。\s#]+|[，,：:！!。；;、·—\s#]+$',''
    if ($title.Contains('》') -and -not $title.Contains('《')) { $title='《'+$title }
    $deadline=$phase -in '报名','投票','申报','提交' -and
        ("$($Event.title) $($Event.source)" -match '截止|截至|前(?:完成)?(?:报名|提交|投票|申报)' -or
        $Event.origin.window_end)
    if ($phase -and $phase -notmatch '.+(?:截止|提交)$' -and $title -match ([regex]::Escape($phase)+'(?:时间|日期|截止|截至)?$')) {
        $title=$title -replace ([regex]::Escape($phase)+'(?:时间|日期|截止|截至)?$'),''
        $title=$title.TrimEnd(' ','·','：',':','，',',')
        if ($phase -eq '报名' -and $Event.category -eq '自愿') { $title=$title -replace '自愿$','' }
    }
    if ($deadline -and $title.EndsWith($phase)) {
        $title=($title.Substring(0,$title.Length-$phase.Length) -replace '(?:务必|必须|须|应|请务必)(?:完成)?$','' -replace '：请(?=全体|所有)','：').TrimEnd()
    }
    if ($title.Length -gt 40) { $title=$title.Substring(0,20)+'…'+$title.Substring($title.Length-16) }
    if ($phase -and -not $title.Contains($phase)) {
        $label=if ($deadline) { $phase+'截止' } else { $phase }
        $title=(@($title,$label) | Where-Object { $_ }) -join ' · '
    }
    if ($title) { $title } else { $Event.title }
}

function Get-AgendaReviewReason($Event) {
    if ($Event.category -ne '待确认') { return }
    if ($Event.review_reason) { return $Event.review_reason }
    if ($Event.interview) {
        if ($Event.interview.confirmed) { return '改约时间尚未得到双方确认' }
        return '面试时间尚未得到双方确认'
    }
    if ($Event.origin.action -eq 'cancel') { return '无法唯一对应取消的场次，请核对原安排' }
    if ($Event.origin.action -eq 'move') { return '无法唯一对应改期的场次，请核对原安排' }
    if ($Event.source -match '取消|撤销|不再举办|不再举行') { return '尚未确认是否取消，请核对后续通知' }
    if ($Event.source -match $agendaRevision -and $Event.origin.action -eq 'review') { return '改期尚未确定，请核对新时间' }
    if ($Event.title -match '名单|抽签结果|入围|中签') { return '请核对本人是否在参加名单中' }
    if ($Event.source -match '(?:是否|能否|方便|有意向).{0,10}(?:参加|出席|到场|报名|参与)|(?:参加|报名|出席)吗') { return '请确认本人是否参加' }
    if (-not $Event.date) { return '具体日期未定，请留意后续通知' }
    if (-not $Event.time) { return '尚未注明具体时刻' }
    '通知尚未确认，请核对活动时间'
}

function Merge-AgendaEvents([object[]]$Events) {
    $merged = [ordered]@{}
    foreach ($event in $Events) {
        $key = if ($event.forward_id -and $event.key.Length -ge 4) {
            Get-AgendaKey @($event.origin.account,$event.forward_id,$event.key,$event.date,$event.time,$event.end_date,$event.end_time,$event.phase,$event.category,$event.location)
        } else { $event.id }
        if ($merged.Contains($key)) {
            $merged[$key].origins += $event.origins
            $merged[$key].conditions=@(@($merged[$key].conditions)+@($event.conditions) | Where-Object { $_ } | Select-Object -Unique)
        }
        else { $merged[$key] = $event }
    }
    $merged.Values | Sort-Object date,time,title | Select-Object id,revision,date,time,end_date,end_time,
        @{Name='title';Expression={Get-AgendaDisplayTitle $_}},category,phase,conditions,
        @{Name='review_reason';Expression={Get-AgendaReviewReason $_}},location,group,source,message_id,sent_at,origins,interview
}
