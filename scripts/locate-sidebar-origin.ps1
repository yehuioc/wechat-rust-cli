#requires -Version 5.1
# 侧栏原消息定位：UTF-8 stdin JSON -> 单个 UTF-8 stdout JSON {status,detail}。
# 私人名称/正文仅在本次内存中使用。只读检查公开 UIA 已有控件。
# 不访问微信内存、数据库正文、剪贴板、截图或聊天草稿，不调用界面动作、不移动指针、不注入输入、不切换焦点。
# Windows PowerShell 5.1 -Sta -NoProfile -NonInteractive -File ... [-OfflineCheck]
# 调用方须给本进程设 30 秒硬超时；COM 卡住时结束本进程，不重投动作。
[CmdletBinding()]
param([switch]$OfflineCheck)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$WarningPreference = 'SilentlyContinue'
[Console]::InputEncoding = [Text.UTF8Encoding]::new($false, $true)
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$result = '{"status":"internal_error","detail":"原生定位未完成。"}'
$temporary = $null
$oldTemp = $env:TEMP; $oldTmp = $env:TMP
try {
    if ($PSVersionTable.PSEdition -ne 'Desktop' -or [IntPtr]::Size -ne 8) {
        throw 'WINDOWS_FRAMEWORK_X64_REQUIRED'
    }
    $project = [IO.Path]::GetFullPath((Split-Path -Parent $PSScriptRoot))
    $temporaryRoot = Join-Path $project '.tmp'
    foreach ($directory in @($project, $temporaryRoot)) {
        if ((Test-Path -LiteralPath $directory) -and ((Get-Item -LiteralPath $directory).Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'REPARSE_POINT_REFUSED' }
    }
    $temporary = Join-Path $temporaryRoot ('locate-sidebar-origin-' + [Guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory($temporary)
    $env:TEMP = $temporary; $env:TMP = $temporary
    $references = @('System.dll', 'System.Core.dll', 'System.Web.Extensions.dll')
    foreach ($assembly in @('UIAutomationClient', 'UIAutomationTypes', 'WindowsBase')) {
        $loaded = [Reflection.Assembly]::LoadWithPartialName($assembly)
        if ($null -eq $loaded) { throw 'UIA_ASSEMBLY_MISSING' }
        $references += $loaded.Location
    }
    Add-Type -ReferencedAssemblies $references -Path (Join-Path $PSScriptRoot 'locate-sidebar-origin.cs')
    $inputJson = ''
    if (-not $OfflineCheck) {
        $inputJson = [Console]::In.ReadToEnd()
        if ($inputJson.Length -gt 1048576 -or [string]::IsNullOrWhiteSpace($inputJson)) { throw 'INPUT_JSON_REQUIRED_OR_TOO_LARGE' }
    }
    $result = [SidebarOrigin.Runner]::Run($inputJson, [bool]$OfflineCheck)
} catch {
    if ($OfflineCheck) { [Console]::Error.WriteLine($_.Exception.Message) }
    # 编译、输入与原生异常的动态文字可能带路径/正文，不能原样回传。
    $result = '{"status":"preparation_failed","detail":"原生定位环境或输入准备失败；需要64位 Windows PowerShell 5.1 与系统公开 UIA 组件。未输出私人内容。"}'
} finally {
    $env:TEMP = $oldTemp; $env:TMP = $oldTmp
    if ($temporary) {
        $resolved = [IO.Path]::GetFullPath($temporary)
        if ($resolved.StartsWith([IO.Path]::GetFullPath($temporaryRoot) + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -and (Test-Path -LiteralPath $resolved)) {
            Remove-Item -LiteralPath $resolved -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
[Console]::Out.WriteLine($result)
if ($OfflineCheck -and ($result | ConvertFrom-Json).status -ne 'offline_pass') { exit 1 }
