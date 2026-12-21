# 仅从当前事项的证据生成。原稿始终原位保留，后续只向文件末尾追加本次新材料。
function Get-WeeklyEvidence([string]$Text) {
    # 取样与旧稿续写用同一判断。归档仍保留消息原文，稿件只摘可据以落笔的分句。
    if ($Text.Length -gt 1000 -or $Text -match '^\s*(?:转发|案例|引用|举例|例如|[“「『>])|\[资料\d') { return }
    foreach ($sentence in ($Text -split '[。；;\r\n]+|(?<=[？?！!])')) {
        if ($sentence -match '周报.{0,32}(?:要求|模板|提交|汇总|包括|怎么|截止|发给|交给)|(?:通知|记得|要求|提交|汇总|整理).{0,20}周报|(?:要求|应当|需要|要写).{0,12}(?:计划|进展|周报)') { continue }
        if ($sentence -match '[？?]|(?:吗|么|嘛|呢|怎么样|行不行|好不好)[！!\s]*$|能否|是否|可不可以|能不能|怎么做|做什么|为什么|请问|建议|不妨|不如|要不|如果|假如|考虑一下|最好|可以试|应该|需要你|记得|请.{0,15}(?:提交|整理|汇总|写|完成|准备|测试|修复)') { continue }
        foreach ($piece in ($sentence -split '[，,](?=\s*(?:下周|下一步|后续|计划|预计|目前|正在|已完成|本周))')) {
            $part=$piece.Trim()
            if (-not $part -or $part -match '^(?:我去|哎|啊|呃|刚才)?(?:我)?(?:发现|遇到|有)(?:了)?(?:一)?个(?:小)?问题[!！\s]*$|(?:没有|暂无|还没|尚无)(?:下周)?计划|周报模板') { continue }
            $label=if ($part -match '(?:下周|下一步|后续|计划|预计|打算|明天|准备[去做]).{2,}' -and $part -notmatch '计划书|计划表|待定|还没想好|(?:下周|后续|下一步)计划[：:\s]*$') { '下周计划' }
                elseif ($part -match '阻塞|卡在|待解决|缺少|还缺|未完成|没有完成|没做完|尚未|没跑通|失败|报错|受阻|无法|未通过') { '问题与待补项' }
                elseif ($part -match '已(?:经)?(?:完成|接入|上线|联调|提交|通过|修复|部署|实现|跑通|解决|更新)|完成了|做完|写好|跑通|修复了|联调完成|(?:本周|今天|我|我们)完成.{1,}|(?:接口|前端|后端|模块|测试).{0,12}(?:完成|通过|验收)$') { '本周完成' }
                elseif ($part -match '发现.{2,}问题|问题[：:].{2,}|异常|故障') { '问题与待补项' }
                elseif ($part -match '(?:当前|目前|正在|进展[：:]|进度[：:]|这边已|我在|我们在|已完成至).{2,}|(?:开发|联调|测试|编写|调试)中|完成.{0,10}\d+%') { '当前进展' }
            if ($label) { [pscustomobject]@{label=$label;text=$part} }
        }
    }
}

function Get-WorkReference($Source) {
    $parts=@($Source.group,$Source.sent_at,$Source.sender,$Source.selection_id,$Source.message_id,$Source.nested_path) | Where-Object { $_ }
    if ($parts) { '['+($parts -join ' · ')+']' } else { '[待核对来源]' }
}

function Get-WorkDigest($Value) {
    $bytes=[Text.Encoding]::UTF8.GetBytes((ConvertTo-Json -InputObject $Value -Depth 12 -Compress))
    [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
}

function Get-WorkSections($Task,$State) {
    $due=if ($State.date) { "$($State.date) $($State.time)".TrimEnd() } else { '待核对' }
    if ($State.deadline_source -eq 'manual') { $due+="（本人补充，消息期限 $(if ($Task.date) {$Task.date} else {'待核对'})）" }
    [ordered]@{kind='arrangement';label='交付安排';lines=@(
        "交付期限　$due"
        if ($State.planned_date) { "动手日　$($State.planned_date)" }
        "下一步　$($State.next_step)"
        foreach ($clue in $Task.collection_deadlines) {
            if ($clue.date) { "收材料　$($clue.date) $($clue.time)　$($clue.source) [$($clue.message_id)]" }
        }
        foreach ($item in $State.waiting_for) { "待收　$($item.person) · $($item.material) $($item.date)" }
    )}
    [ordered]@{kind='requirements';label='现行要求';lines=@(
        if ($Task.requirements) { $Task.requirements } else { '待核对具体交付要求。' }
        foreach ($material in $Task.material_clues) { if ($material) { "材料线索　$material" } }
        foreach ($future in $Task.future_scope) { if ($future) { "后续设想（本轮不计入交付）　$future" } }
    )}
    foreach ($origin in $Task.origins) {
        if ($Task.source_kind -eq 'selected') {
            $text=if ($origin.source) { $origin.source } elseif ($origin.attachment_name) { $origin.attachment_name } else { '无文字，请在本次材料中核对原件。' }
            [ordered]@{kind='origin';label='工作材料';lines=@("$(Get-WorkReference $origin) $text")}
        } elseif ($origin.message_kind -eq 'image') {
            [ordered]@{kind='origin';label='工作材料';lines=@("$(Get-WorkReference $origin) 图片消息，内容及原件质量待核对。")}
        } elseif ($origin.source) {
            [ordered]@{kind='origin';label='要求与变更依据';lines=@("$(Get-WorkReference $origin) $($origin.source)")}
        }
    }
    foreach ($note in $Task.work_notes) {
        if (-not $note.text) { continue }
        $who=if ($note.direction -eq 'outgoing') { '本人' } elseif ($note.sender) { $note.sender } else { '发言人待核对' }
        $parts=if ($Task.title -match '周报') { Get-WeeklyEvidence $note.text } else { [pscustomobject]@{label='工作材料';text=$note.text} }
        foreach ($part in $parts) {
            [ordered]@{kind='note';label=$part.label;lines=@("- $who　$($part.text)　$(Get-WorkReference $note)")}
        }
    }
}

function Update-ProjectWorkDraft([string]$Directory,$Task,$State,[DateTimeOffset]$At) {
    $folder=Join-Path $Directory '工作底稿'
    [void][IO.Directory]::CreateDirectory($folder)
    $path=Join-Path $folder ($Task.id+'.txt')
    $index=Join-Path $folder ($Task.id+'.sources.json')
    $exists=[IO.File]::Exists($path)
    $firstIndex=-not ($exists -and [IO.File]::Exists($index))
    $known=@{}
    if (-not $firstIndex) {
        $known=ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($index)) -AsHashtable -DateKind String
    }
    $fresh=[Collections.Generic.List[object]]::new()
    $sections=@(Get-WorkSections $Task $State)
    $keys=@{}
    foreach ($oldKey in $known.Keys) {
        if ($oldKey -notin 'arrangement','requirements') { $keys[$oldKey]=$known[$oldKey] }
    }
    foreach ($section in $sections) {
        $digest=Get-WorkDigest $section
        # 当前安排及要求可恢复到更早版本，逐条材料则按来源和正文去重。
        $key=if ($section.kind -in 'arrangement','requirements') { $section.kind } else { $digest }
        if ($keys[$key] -ceq $digest) { continue }
        $keys[$key]=$digest
        if ($known[$key] -cne $digest) { $fresh.Add($section) }
    }
    if (-not $fresh.Count) { return $path }
    $lines=@(
        if ($exists) { ''; ''; "补充整理　$($At.ToString('yyyy-MM-dd HH:mm zzz'))" }
        else { $Task.title; if ($Task.period) { "报告周期　$($Task.period)" } }
        foreach ($section in $fresh | Where-Object kind -In 'arrangement','requirements') { ''; $section.label; $section.lines }
        if ($firstIndex) { ''; if ($Task.title -match '周报') {'组员周报初稿'} else {'工作初稿'} }
        foreach ($label in @('本周完成','当前进展','问题与待补项','下周计划','工作材料','要求与变更依据')) {
            $items=@($fresh | Where-Object label -EQ $label)
            if ($items.Count) { ''; $label; foreach ($item in $items) { $item.lines } }
            elseif ($firstIndex -and $label -in '本周完成','当前进展','下周计划' -and $Task.title -match '周报') {
                ''; "$($label)待补，当前材料中尚无可核实的记录。"
            }
        }
        if (-not $exists) { ''; '我的草稿'; '' }
    )
    $body=($lines -join [Environment]::NewLine)+[Environment]::NewLine
    if ($exists) {
        # 直接追加，避免读取旧版后整体替换，导致正在编辑的正文丢失。
        $stream=[IO.File]::Open($path,'Open','ReadWrite','Read')
        try {
            $reader=[IO.StreamReader]::new($stream,[Text.UTF8Encoding]::new($false,$true),$true,4096,$true)
            try { $old=$reader.ReadToEnd(); $encoding=$reader.CurrentEncoding } finally { $reader.Dispose() }
            if (-not $old.EndsWith($body,[StringComparison]::Ordinal)) {
                [void]$stream.Seek(0,'End')
                $bytes=$encoding.GetBytes($body)
                $stream.Write($bytes,0,$bytes.Length)
                $stream.Flush($true)
            }
        } finally { $stream.Dispose() }
    } else {
        $tmp=Join-Path $folder ('.work-'+[guid]::NewGuid().ToString('N'))
        try { [IO.File]::WriteAllText($tmp,$body,[Text.UTF8Encoding]::new($true)); [IO.File]::Move($tmp,$path) }
        finally { [IO.File]::Delete($tmp) }
    }
    if (-not [IO.File]::ReadAllText($path).EndsWith($body,[StringComparison]::Ordinal)) {
        throw 'E_PROJECT_WORK_READBACK: 未能核对新增底稿，请保留当前编辑并重新打开。'
    }
    Write-AgendaCheckedFile $index (ConvertTo-Json -InputObject $keys -Compress)
    $path
}
