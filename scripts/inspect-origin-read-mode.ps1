# 微信正常设置入口：公开 UIA 检查及明确的导航/读屏模式操作，不读写进程内存。
[CmdletBinding()]
param(
    [ValidateSet('OfflineCheck','Inspect','OpenSettings','OpenGeneral','SetOn','SetOff')][string]$Action='OfflineCheck',
    [int]$TargetProcessId=0,
    [UInt64]$ExpectedCreationFileTimeUtc=0,
    [ValidateSet('Off','On','Unknown')][string]$ExpectedState='Unknown',
    [switch]$Worker
)
Set-StrictMode -Version Latest
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=New-Object Text.UTF8Encoding($false)
if ($Action -ne 'OfflineCheck' -and ($TargetProcessId -le 0 -or $ExpectedCreationFileTimeUtc -eq 0)) { throw 'EXPLICIT_PROCESS_INSTANCE_REQUIRED' }
if ($Action -in @('SetOn','SetOff') -and $ExpectedState -eq 'Unknown') { throw 'EXPLICIT_CURRENT_STATE_REQUIRED' }
if (-not $Worker) {
    $project=[IO.Path]::GetFullPath((Split-Path -Parent $PSScriptRoot));$tempRoot=Join-Path $project '.tmp'
    foreach ($path in @($project,$tempRoot)) { if ((Test-Path -LiteralPath $path) -and ((Get-Item -LiteralPath $path).Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'REPARSE_POINT_REFUSED' } }
    $temp=Join-Path $tempRoot ('inspect-origin-read-mode-'+[Guid]::NewGuid().ToString('N'));$process=$null
    try {
        [void][IO.Directory]::CreateDirectory($temp)
        $start=New-Object Diagnostics.ProcessStartInfo
        $start.FileName=Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
        $start.Arguments='-NoLogo -NoProfile -NonInteractive -Mta -ExecutionPolicy Bypass -File "{0}" -Worker -Action {1} -TargetProcessId {2} -ExpectedCreationFileTimeUtc {3} -ExpectedState {4}' -f $PSCommandPath,$Action,$TargetProcessId,$ExpectedCreationFileTimeUtc,$ExpectedState
        $start.UseShellExecute=$false;$start.CreateNoWindow=$true;$start.RedirectStandardOutput=$true;$start.RedirectStandardError=$true
        $start.StandardOutputEncoding=New-Object Text.UTF8Encoding($false)
        $start.EnvironmentVariables['TEMP']=$temp;$start.EnvironmentVariables['TMP']=$temp
        $process=[Diagnostics.Process]::Start($start);$stdout=$process.StandardOutput.ReadToEndAsync();$stderr=$process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit(15000)) { $process.Kill();$process.WaitForExit();throw 'WORKER_TIMEOUT_ACTION_RESULT_UNKNOWN' }
        $content=$stdout.GetAwaiter().GetResult();[void]$stderr.GetAwaiter().GetResult()
        $content | ConvertFrom-Json -ErrorAction Stop | ConvertTo-Json -Depth 10 -Compress
        exit $process.ExitCode
    } finally {
        if ($null -ne $process) { if (-not $process.HasExited) { $process.Kill();$process.WaitForExit() };$process.Dispose() }
        $resolved=[IO.Path]::GetFullPath($temp)
        if ($resolved.StartsWith([IO.Path]::GetFullPath($tempRoot)+[IO.Path]::DirectorySeparatorChar,[StringComparison]::OrdinalIgnoreCase) -and (Test-Path -LiteralPath $resolved)) { Remove-Item -LiteralPath $resolved -Recurse -Force }
    }
}
if ($PSVersionTable.PSEdition -ne 'Desktop' -or [IntPtr]::Size -ne 8) { throw 'WINDOWS_FRAMEWORK_X64_REQUIRED' }
[Console]::OutputEncoding=New-Object Text.UTF8Encoding($false)
foreach ($assembly in @('UIAutomationClient','UIAutomationTypes','WindowsBase')) { if ($null -eq [Reflection.Assembly]::LoadWithPartialName($assembly)) { throw 'SYSTEM_UIA_ASSEMBLY_MISSING' } }
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
public static class ReadModeWindows {
 delegate bool Callback(IntPtr h,IntPtr p);
 [DllImport("user32.dll",SetLastError=true)] static extern bool EnumWindows(Callback cb,IntPtr p);
 [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h,out uint p);
 [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
 [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
 [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
 [DllImport("user32.dll")] public static extern IntPtr GetMenu(IntPtr h);
 [DllImport("kernel32.dll",SetLastError=true)] static extern IntPtr OpenProcess(uint rights,bool inherit,uint pid);
 [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
 [DllImport("kernel32.dll",CharSet=CharSet.Unicode,SetLastError=true)] static extern bool QueryFullProcessImageName(IntPtr h,uint flags,StringBuilder path,ref uint size);
 [DllImport("user32.dll",CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h,StringBuilder s,int n);
 [DllImport("user32.dll",CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr h,StringBuilder s,int n);
 public static IntPtr[] Windows(uint pid) { var list=new List<IntPtr>();Callback cb=(h,p)=>{uint owner;GetWindowThreadProcessId(h,out owner);if(owner==pid&&IsWindowVisible(h))list.Add(h);return true;};if(!EnumWindows(cb,IntPtr.Zero))throw new InvalidOperationException("ENUM_WINDOWS_FAILED");return list.ToArray(); }
 public static string Label(IntPtr h) { var s=new StringBuilder(256);GetWindowText(h,s,256);string t=s.ToString();foreach(string fixedText in new[]{"微信","Weixin","WeChat","设置","微信设置","搜索聊天记录","聊天记录"})if(t==fixedText)return fixedText;return "other"; }
 public static string Version(uint pid) { IntPtr h=OpenProcess(0x1000,false,pid);if(h==IntPtr.Zero)throw new InvalidOperationException("PROCESS_QUERY_DENIED");try{var s=new StringBuilder(32768);uint n=(uint)s.Capacity;if(!QueryFullProcessImageName(h,0,s,ref n))throw new InvalidOperationException("IMAGE_QUERY_FAILED");string name=Path.GetFileName(s.ToString());if(!String.Equals(name,"Weixin.exe",StringComparison.OrdinalIgnoreCase)&&!String.Equals(name,"WeChat.exe",StringComparison.OrdinalIgnoreCase))throw new InvalidOperationException("IMAGE_NAME_MISMATCH");return FileVersionInfo.GetVersionInfo(s.ToString()).FileVersion;}finally{CloseHandle(h);} }
}
'@
$labels=@('设置','Settings','更多','更多功能','菜单','Menu','通用','General','读屏优化模式')
function Confirm-Instance {
    $p=[Diagnostics.Process]::GetProcessById($TargetProcessId)
    try {
        if ($p.HasExited -or $p.ProcessName -notin @('Weixin','WeChat') -or [uint64]$p.StartTime.ToUniversalTime().ToFileTimeUtc() -ne $ExpectedCreationFileTimeUtc) { throw 'PROCESS_INSTANCE_MISMATCH' }
        if ([ReadModeWindows]::Version([uint32]$TargetProcessId) -ne '4.1.9.57') { throw 'CLIENT_VERSION_MISMATCH' }
    } finally { $p.Dispose() }
}
function Match-Fact([string]$name,[bool]$qt,[int]$type) {
    [pscustomobject]@{label=$(if($name -cin $labels){$name}else{'other'});actionable=($qt -and $type -in @(50000,50002,50007,50011,50013,50019,50025,50026,50033))}
}
function Inspect-Settings {
    Confirm-Instance
    $rows=New-Object 'Collections.Generic.List[object]';$windows=New-Object 'Collections.Generic.List[object]';$errors=New-Object 'Collections.Generic.List[object]'
    $matches=New-Object 'Collections.Generic.List[object]';$clock=[Diagnostics.Stopwatch]::StartNew();$truncated=$false;$foreign=0
    $condition=$null
    foreach ($label in $labels) {
        $c=New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::NameProperty,$label)
        if ($null -eq $condition) { $condition=$c } else { $condition=New-Object Windows.Automation.OrCondition($condition,$c) }
    }
    $walker=[Windows.Automation.TreeWalker]::RawViewWalker;$visited=0
    foreach ($h in [ReadModeWindows]::Windows([uint32]$TargetProcessId)) {
        $count=0;$rootClass='unknown';$rootFramework='unknown';$queue=New-Object Collections.Queue
        try {
            $root=[Windows.Automation.AutomationElement]::FromHandle($h)
            if ($null -eq $root -or $root.Current.ProcessId -ne $TargetProcessId) { throw 'UIA_ROOT_OWNER_MISMATCH' }
            $rootClass=$root.Current.ClassName;$rootFramework=$root.Current.FrameworkId;$queue.Enqueue(@($root,0,$false,$false))
            while ($queue.Count -gt 0) {
                if ($visited -ge 768 -or $clock.ElapsedMilliseconds -ge 6000) { $truncated=$true;break }
                $entry=$queue.Dequeue();$node=$entry[0];$depth=[int]$entry[1];$visited++;$count++
                if ($node.Current.ProcessId -ne $TargetProcessId) { $foreign++;continue }
                $class=$node.Current.ClassName;$framework=$node.Current.FrameworkId
                $chrome=$entry[3] -or $framework -eq 'Chrome' -or $class.StartsWith('Chrome_',[StringComparison]::Ordinal)
                $qt=($entry[2] -or $framework -eq 'Qt' -or $class.StartsWith('mmui::',[StringComparison]::Ordinal)) -and -not $chrome
                if ($null -ne $node.FindFirst([Windows.Automation.TreeScope]::Element,$condition)) {
                    $fact=Match-Fact $node.Current.Name $qt $node.Current.ControlType.Id
                    if ($fact.label -in @('读屏优化模式','通用','General') -and $rootClass -ne 'mmui::PreferenceWindow') { $fact.actionable=$false }
                    if ($fact.label -ceq '读屏优化模式' -and $node.Current.ControlType.Id -ne 50002) { $fact.actionable=$false }
                    $toggle=$null;$invoke=$null;$selection=$null;$state='Unknown'
                    $hasToggle=$node.TryGetCurrentPattern([Windows.Automation.TogglePattern]::Pattern,[ref]$toggle)
                    if ($hasToggle) { $state=[string]$toggle.Current.ToggleState }
                    $hasInvoke=$node.TryGetCurrentPattern([Windows.Automation.InvokePattern]::Pattern,[ref]$invoke)
                    $hasSelection=$node.TryGetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern,[ref]$selection)
                    $r=[pscustomobject]@{hwnd=$h.ToInt64();label=$fact.label;qt=$qt;chrome=$chrome;control_type=$node.Current.ControlType.Id;eligible=$fact.actionable;enabled=$node.Current.IsEnabled;offscreen=$node.Current.IsOffscreen;toggle=$hasToggle;state=$state;invoke=$hasInvoke;selection=$hasSelection}
                    $rows.Add($r);$matches.Add([pscustomobject]@{row=$r;element=$node})
                }
                $child=$walker.GetFirstChild($node)
                if ($depth -ge 12 -and $null -ne $child) { $truncated=$true;continue }
                while ($null -ne $child) {
                    if ($visited+$queue.Count -ge 768 -or $clock.ElapsedMilliseconds -ge 6000) { $truncated=$true;break }
                    $queue.Enqueue(@($child,($depth+1),$qt,$chrome));$child=$walker.GetNextSibling($child)
                }
            }
        } catch { $errors.Add([pscustomobject]@{hwnd=$h.ToInt64();stage='uia';hresult=('0x{0:X8}' -f ($_.Exception.HResult -band 0xffffffffL))}) }
        $windows.Add([pscustomobject]@{hwnd=$h.ToInt64();label=[ReadModeWindows]::Label($h);minimized=[ReadModeWindows]::IsIconic($h);native_menu_present=([ReadModeWindows]::GetMenu($h) -ne [IntPtr]::Zero);root_class=$rootClass;framework=$rootFramework;nodes=$count})
    }
    Confirm-Instance
    $readModeRows=@($rows | Where-Object { $_.label -ceq '读屏优化模式' -and $_.eligible -and $_.toggle -and $_.enabled -and -not $_.offscreen })
    $readMode=[pscustomobject]@{available=($readModeRows.Count -eq 1 -and -not $truncated -and $errors.Count -eq 0);state='Unknown';reason='READ_MODE_NOT_EXPOSED';guidance='以当前客户端实际可见选项为准；公开接口未暴露时不猜坐标，也不要求反复悬停。'}
    if ($readMode.available) { $readMode.state=$readModeRows[0].state;$readMode.reason='UNIQUE_PUBLIC_TOGGLE_OBSERVED';$readMode.guidance='在确认的正常设置项中操作；切换后重新验证结果行和真实落点。' }
    elseif ($readModeRows.Count -gt 1) { $readMode.reason='READ_MODE_AMBIGUOUS' }
    elseif ($truncated -or $errors.Count -gt 0) { $readMode.reason='READ_MODE_INSPECTION_INCOMPLETE' }
    [pscustomobject]@{report=[pscustomobject]@{pid=$TargetProcessId;creation_filetime=$ExpectedCreationFileTimeUtc;windows=$windows;known_controls=$rows;read_mode=$readMode;foreign_subtrees_skipped=$foreign;truncated=$truncated;errors=$errors;scope='fixed_settings_labels_only'};matches=$matches}
}
try {
    if ($Action -eq 'OfflineCheck') {
        $allowed=Match-Fact '读屏优化模式' $true 50002;$blocked=Match-Fact '设置' $false 50000;$private=Match-Fact 'private body' $true 50004
        if (-not $allowed.actionable -or $blocked.actionable -or $private.label -ne 'other' -or [Threading.Thread]::CurrentThread.GetApartmentState() -ne 'MTA') { throw 'OFFLINE_CHECK_FAILED' }
        [pscustomobject]@{status='offline_pass';client_calls=0} | ConvertTo-Json -Compress;exit 0
    }
    $before=Inspect-Settings;$outcome='inspected';$performed=$false
    if ($Action -ne 'Inspect') {
        if ($before.report.truncated -or $before.report.errors.Count -gt 0) { throw 'INCOMPLETE_INSPECTION_NO_ACTION' }
        $targetLabels=switch ($Action) { 'OpenSettings' { @('设置','Settings') };'OpenGeneral' { @('通用','General') };default { @('读屏优化模式') } }
        $candidates=@($before.matches | Where-Object { $_.row.label -cin $targetLabels -and $_.row.eligible -and $_.row.enabled -and -not $_.row.offscreen })
        if ($candidates.Count -eq 0 -and $Action -eq 'OpenSettings') { $candidates=@($before.matches | Where-Object { $_.row.label -cin @('更多','更多功能','菜单','Menu') -and $_.row.eligible -and $_.row.enabled -and -not $_.row.offscreen }) }
        if ($candidates.Count -ne 1) { $outcome='normal_entry_unavailable_or_ambiguous' }
        else {
            $candidate=$candidates[0];Confirm-Instance
            if ($candidate.element.Current.ProcessId -ne $TargetProcessId) { throw 'ACTION_OWNER_CHANGED' }
            if ($Action -in @('SetOn','SetOff')) {
                $pattern=$null
                if (-not $candidate.element.TryGetCurrentPattern([Windows.Automation.TogglePattern]::Pattern,[ref]$pattern)) { throw 'EXPLICIT_TOGGLE_PATTERN_REQUIRED' }
                $current=[string]$pattern.Current.ToggleState;$desired=if($Action -eq 'SetOn'){'On'}else{'Off'}
                if ($current -ne $ExpectedState) { throw 'SETTING_STATE_CHANGED_NO_ACTION' }
                if ($current -ne $desired) { $pattern.Toggle();$performed=$true }
                $outcome='setting_'+[string]$pattern.Current.ToggleState
                if ([string]$pattern.Current.ToggleState -ne $desired) { throw 'SETTING_NOT_CONFIRMED' }
            } else {
                $pattern=$null
                if ($candidate.element.TryGetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern,[ref]$pattern)) { $pattern.Select() }
                elseif ($candidate.element.TryGetCurrentPattern([Windows.Automation.InvokePattern]::Pattern,[ref]$pattern)) { $pattern.Invoke() }
                else { throw 'SUPPORTED_NAVIGATION_PATTERN_REQUIRED' }
                $performed=$true;$outcome='normal_entry_invoked'
            }
        }
    }
    $after=if($performed){(Inspect-Settings).report}else{$before.report}
    [pscustomobject]@{status=$outcome;action=$Action;action_performed=$performed;before=$before.report;after=$after} | ConvertTo-Json -Depth 10 -Compress
} catch {
    $message=$_.Exception.Message;$code=if($message -cmatch '^[A-Z][A-Z0-9_]{0,79}$'){$message}else{'UIA_SETTING_OPERATION_FAILED'}
    [pscustomobject]@{status='unknown';code=$code;hresult=('0x{0:X8}' -f ($_.Exception.HResult -band 0xffffffffL))} | ConvertTo-Json -Compress;exit 2
}
