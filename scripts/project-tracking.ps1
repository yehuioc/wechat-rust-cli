[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('list','create','add','save','pause','resume')][string]$Action,
    [string]$Name,[string]$Account,[string[]]$ChatId,
    [string]$InputJsonFile,[string]$InputJson,
    [DateTimeOffset]$Since,
    [ValidateRange(0,300)][int]$LockTimeoutSeconds=30,
    [string]$AgendaDirectory=(Join-Path (Split-Path -Parent $PSScriptRoot) 'data/agenda'),
    [string]$CliPath=(Join-Path (Split-Path -Parent $PSScriptRoot) 'target/x86_64-pc-windows-msvc/release/wechat-cli.exe')
)
$ErrorActionPreference='Stop'
$PSNativeCommandUseErrorActionPreference=$false
$utf8=[Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding=$utf8
. (Join-Path $PSScriptRoot 'agenda-cli-read.ps1')
$now=[DateTimeOffset]::UtcNow.ToOffset([TimeSpan]::FromHours(8))
. (Join-Path $PSScriptRoot 'project-tracking-store.ps1')
. (Join-Path $PSScriptRoot 'project-changes.ps1')
function Save-ProjectTrackingConfiguration([string]$ConfigurationPath,[string]$ConfigurationJson,[string]$AgendaPath,[string]$AgendaJson,[byte[]]$PreviousAgenda) {
    $prefix=Join-Path (Split-Path -Parent $ConfigurationPath) ('.tracking-'+[Guid]::NewGuid().ToString('N'))
    $configurationTemp=$prefix+'-sources'
    $agendaTemp=$prefix+'-agenda'
    $agendaRollback=$prefix+'-rollback'
    $agendaCommitted=$false
    try {
        # 两份完整内容都先准备并核对；解析或写临时文件失败不改变正式配置。
        [IO.File]::WriteAllText($configurationTemp,$ConfigurationJson,$utf8)
        [void]@(Get-AgendaProjectBindings $configurationTemp)
        if(-not [string]::IsNullOrEmpty($AgendaJson)) {
            [IO.File]::WriteAllText($agendaTemp,$AgendaJson,$utf8)
            [void](Get-Content -LiteralPath $agendaTemp -Raw | ConvertFrom-Json -Depth 64 -DateKind String)
            [IO.File]::WriteAllBytes($agendaRollback,$PreviousAgenda)
            # 先移除旧范围派生结果，再提交新范围，避免范围缩小时复用已移除来源。
            [IO.File]::Move($agendaTemp,$AgendaPath,$true)
            $agendaCommitted=$true
        }
        try {
            if ($agendaCommitted -and -not [string]::Equals([IO.File]::ReadAllText($AgendaPath),$AgendaJson,[StringComparison]::Ordinal)) {
                throw 'E_PROJECT_READBACK: 项目快照回读不一致，未更新配置。'
            }
            [IO.File]::Move($configurationTemp,$ConfigurationPath,$true)
        }
        catch {
            if($agendaCommitted) { [IO.File]::Move($agendaRollback,$AgendaPath,$true) }
            throw
        }
        if (-not [string]::Equals([IO.File]::ReadAllText($ConfigurationPath),$ConfigurationJson,[StringComparison]::Ordinal)) {
            throw 'E_PROJECT_READBACK: 配置已写入但回读不一致，请刷新核对后再操作。'
        }
        Get-AgendaProjectBindings $ConfigurationPath
    } finally {
        # 清理失败不能把已经提交成功的配置误报为保存失败。
        foreach($temp in @($configurationTemp,$agendaTemp,$agendaRollback)) {try{[IO.File]::Delete($temp)}catch{}}
    }
}
if ($InputJsonFile -and $InputJson) {throw 'E_PROJECT_INPUT: JSON 参数只能指定一种'}
if ($InputJsonFile) {$InputJson=[IO.File]::ReadAllText((Get-Item -LiteralPath $InputJsonFile).FullName)}
if ($InputJson) {
    $inputObject=ConvertFrom-Json -InputObject $InputJson -Depth 8 -DateKind String
    if ($inputObject.name) {$Name=[string]$inputObject.name}
    if ($inputObject.account) {$Account=[string]$inputObject.account}
    if ($inputObject.PSObject.Properties['chat_ids']) {$ChatId=@($inputObject.chat_ids)}
}
$path=Join-Path $AgendaDirectory 'project-sources.json'
if($Action -eq 'list') {
    # 配置以原子替换提交，刷新持有写锁时仍可安全查看。
    $projects=@(Get-AgendaProjectBindings $path)
    if ($ChatId -and (-not $Account -or $ChatId.Count -ne 1 -or [string]::IsNullOrWhiteSpace($ChatId[0]))) {
        throw 'E_PROJECT_INPUT: 查询所属项目时请指定账号和单个会话标识'
    }
    if ($Account) { $projects=@($projects | Where-Object account -CEQ $Account) }
    if ($ChatId) { $projects=@($projects | Where-Object { $ChatId[0] -cin $_.targets.chat }) }
    ConvertTo-Json -InputObject @{projects=$projects} -Depth 12 -Compress
    return
}
[void][IO.Directory]::CreateDirectory($AgendaDirectory)
$lock=Enter-AgendaWriteLock $AgendaDirectory $LockTimeoutSeconds
try {
    $projects=@(Get-AgendaProjectBindings $path)
    if ($Action -ne 'list') {
        $Name=$Name.Trim()
        if ([string]::IsNullOrWhiteSpace($Name) -or $Name.Length -gt 160 -or $Name -match '[\r\n]') {throw 'E_PROJECT_INPUT: 请填写项目名'}
        $existing=@($projects | Where-Object name -CEQ $Name) | Select-Object -First 1
        if ($Action -in 'save','add','create') {
            if ($Action -eq 'create' -and $existing) {throw 'E_PROJECT_EXISTS: 同名项目已存在，请选择加入项目'}
            if ($existing -and $existing.account -cne $Account) {throw 'E_PROJECT_ACCOUNT: 不能跨账号覆盖项目'}
            if ($Action -eq 'add') {
                if (-not $existing) {throw 'E_PROJECT_NOT_FOUND: 找不到此持续项目'}
                if ($PSBoundParameters.ContainsKey('Since')) {throw 'E_PROJECT_INPUT: 加入项目时不能更改起始时间'}
            }
            if (-not $Account -or -not $ChatId.Count -or @($ChatId | Where-Object {[string]::IsNullOrWhiteSpace($_)}).Count) {throw 'E_PROJECT_INPUT: 请选择同一账号至少一个会话'}
            if (@($ChatId | Sort-Object -CaseSensitive -Unique).Count -ne $ChatId.Count) {throw 'E_PROJECT_INPUT: 不能重复选择会话'}
            # 仅读取已缓存身份；不改变采集、回复开关，也不调用 history。
            $reply=Invoke-AgendaCliRead $CliPath @('list','--cached')
            if ($reply.exit_code -ne 0) {throw 'E_PROJECT_IDENTITIES: 无法读取本地会话名单'}
            $conversations=@((ConvertFrom-Json $reply.stdout -DateKind String).conversation)
            $targets=@(foreach($id in $ChatId) {
                $matches=@($conversations | Where-Object {$_.account_id -ceq $Account -and $_.id -ceq $id})
                if($matches.Count -ne 1 -or $matches[0].identity_verified -isnot [bool] -or -not $matches[0].identity_verified -or $matches[0].kind -notin 'group','friend','direct'){throw 'E_PROJECT_IDENTITY: 所选会话身份未唯一核实'}
                [pscustomobject]@{chat=$id;account=$Account;configured_name=$matches[0].display_name;kind=if($matches[0].kind -eq 'group'){'group'}else{'direct'}}
            })
            if ($Action -eq 'add') {
                # 在刷新锁里取并集，重试或另一个会话先加入都不覆盖整份名单。
                $extra=@($targets | Where-Object { $_.chat -cnotin $existing.targets.chat })
                if (-not $extra.Count) {
                    ConvertTo-Json -InputObject @{projects=$projects} -Depth 12 -Compress
                    return
                }
                $targets=@($existing.targets)+$extra
            }
            $start=if($PSBoundParameters.ContainsKey('Since')){$Since.ToString('o')}elseif($existing){$existing.since}else{$now.AddDays(-42).ToString('o')}
            $entry=[pscustomobject]@{name=$Name;enabled=if($existing){[bool]$existing.enabled}else{$true};account=$Account;since=$start;targets=$targets}
            $projects=@($projects | Where-Object name -CNE $Name)+@($entry)
        } else {
            if (-not $existing) {throw 'E_PROJECT_NOT_FOUND: 找不到此持续项目'}
            $existing.enabled=$Action -eq 'resume'
        }
        $entry=@($projects | Where-Object name -CEQ $Name)[0]
        $configurationJson=ConvertTo-Json -InputObject @{schema_version=2;projects=@($projects)} -Depth 12
        $agendaPath=Join-Path $AgendaDirectory 'agenda.json'
        $agendaJson=$null
        $previousAgenda=$null
        if(Test-Path -LiteralPath $agendaPath -PathType Leaf) {
            $previousAgenda=[IO.File]::ReadAllBytes($agendaPath)
            $payload=ConvertFrom-Json -InputObject ([Text.Encoding]::UTF8.GetString($previousAgenda).TrimStart([char]0xfeff)) -Depth 64 -DateKind String
            Update-AgendaProjectConfiguration $payload $entry
            Update-AgendaPersonalView $payload (Read-AgendaActions $AgendaDirectory) $now -Bindings $projects -PreserveChanges
            $agendaJson=ConvertTo-Json -InputObject $payload -Depth 64 -Compress
        }
        $projects=@(Save-ProjectTrackingConfiguration $path $configurationJson $agendaPath $agendaJson $previousAgenda)
    }
    ConvertTo-Json -InputObject @{projects=$projects} -Depth 12 -Compress
} finally {$lock.Dispose()}
