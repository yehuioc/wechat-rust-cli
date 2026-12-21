#Requires -Version 7.0
<#
本机已打开的正式侧栏回归；不启动、激活或捕获微信，也不保存项目或发送消息。
只编译桥接代码并检查几何判定：./tests/sidebar-project-pane.ps1 -ValidateOnly
部署后实测：./tests/sidebar-project-pane.ps1 -SidebarProcessId <PID> `
  -ExpectedExecutablePath <项目内的 wechat-sidebar.exe 完整路径> [-ExerciseCollapse]
请在已打开、没有未保存编辑的日程/项目总览页运行。输出仅含控件标识、几何和结果。
#>
[CmdletBinding(DefaultParameterSetName='Live')]
param(
    [Parameter(Mandatory,ParameterSetName='Validate')][switch]$ValidateOnly,
    [Parameter(Mandatory,ParameterSetName='Live')][ValidateRange(1,2147483647)][int]$SidebarProcessId,
    [Parameter(Mandatory,ParameterSetName='Live')][string]$ExpectedExecutablePath,
    [Parameter(ParameterSetName='Live')][switch]$ExerciseCollapse
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot

$nativeSource = @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
namespace SidebarPaneRegression {
 public struct Box {
  public int Left, Top, Right, Bottom;
  public int Width { get { return Right-Left; } }
  public int Height { get { return Bottom-Top; } }
  public Box(int l,int t,int r,int b) { Left=l;Top=t;Right=r;Bottom=b; }
 }
 public struct ScrollState {
  public uint Size,Mask; public int Min,Max; public uint Page; public int Pos,Track;
 }
 public static class Native {
  const uint Child=0x40000000, Popup=0x80000000;
  static int pid; static long creation; static string exe;
  delegate bool EnumProc(IntPtr h,IntPtr arg);
  [StructLayout(LayoutKind.Sequential)] struct Point { public int X,Y; }
  [StructLayout(LayoutKind.Sequential)] struct ComboInfo {
   public uint Size; public Box Item,Button; public uint State;
   public IntPtr Combo,Edit,List;
  }
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc fn,IntPtr arg);
  [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr p,EnumProc fn,IntPtr arg);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h,out uint p);
  [DllImport("user32.dll",CharSet=CharSet.Unicode)] static extern int GetClassNameW(IntPtr h,StringBuilder s,int n);
  [DllImport("user32.dll")] static extern IntPtr GetParent(IntPtr h);
  [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr h,uint flags);
  [DllImport("user32.dll",EntryPoint="GetWindowLongPtrW")] static extern IntPtr GetWindowLongPtr(IntPtr h,int i);
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h,out Box b);
  [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr h,out Box b);
  [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr h,ref Point p);
  [DllImport("user32.dll")] static extern bool IsWindow(IntPtr h);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern bool IsWindowEnabled(IntPtr h);
  [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr h);
  [DllImport("user32.dll")] static extern bool GetComboBoxInfo(IntPtr h,ref ComboInfo info);
  [DllImport("user32.dll")] static extern bool GetScrollInfo(IntPtr h,int bar,ref ScrollState info);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
  [DllImport("user32.dll",CharSet=CharSet.Unicode,SetLastError=true)] static extern IntPtr SendMessageTimeoutW(IntPtr h,uint m,UIntPtr w,IntPtr l,uint flags,uint ms,out UIntPtr result);
  [DllImport("user32.dll",CharSet=CharSet.Unicode,SetLastError=true,EntryPoint="SendMessageTimeoutW")]
  static extern IntPtr SendText(IntPtr h,uint m,UIntPtr w,StringBuilder text,uint flags,uint ms,out UIntPtr result);
  public static void Bind(int p,string expected) {
   expected=Path.GetFullPath(expected);
   if(!String.Equals(Path.GetFileName(expected),"wechat-sidebar.exe",StringComparison.OrdinalIgnoreCase)) throw new Exception("EXPECTED_EXE_NAME");
   using(var process=Process.GetProcessById(p)) {
    if(!String.Equals(Path.GetFullPath(process.MainModule.FileName),expected,StringComparison.OrdinalIgnoreCase)) throw new Exception("PROCESS_PATH_MISMATCH");
    pid=p; creation=process.StartTime.ToUniversalTime().Ticks; exe=expected;
   }
  }
  static void ProcessGuard() {
   using(var process=Process.GetProcessById(pid)) {
    if(process.HasExited || process.StartTime.ToUniversalTime().Ticks!=creation) throw new Exception("PROCESS_IDENTITY_CHANGED");
   }
  }
  static bool Owned(IntPtr h) { uint owner; GetWindowThreadProcessId(h,out owner); return h!=IntPtr.Zero && owner==pid; }
  static void Guard(IntPtr h) { ProcessGuard(); if(!IsWindow(h)||!Owned(h)) throw new Exception("FOREIGN_OR_STALE_WINDOW_REFUSED"); }
  public static string Class(IntPtr h) {
   Guard(h); var text=new StringBuilder(128); if(GetClassNameW(h,text,text.Capacity)==0) throw new Exception("CLASS_QUERY_FAILED");
   string value=text.ToString();
   foreach(string standard in new[]{"BUTTON","COMBOBOX","LISTBOX","STATIC","EDIT"})
    if(String.Equals(value,standard,StringComparison.OrdinalIgnoreCase))return standard;
   return value;
  }
  public static IntPtr[] Top() {
   ProcessGuard(); var result=new List<IntPtr>();
   EnumWindows((h,a)=>{ if(Owned(h)) result.Add(h);return true; },IntPtr.Zero); return result.ToArray();
  }
  public static IntPtr[] Children(IntPtr parent) {
   Guard(parent);var result=new List<IntPtr>();
   EnumChildWindows(parent,(h,a)=>{ if(Owned(h)&&GetParent(h)==parent)result.Add(h);return true; },IntPtr.Zero);return result.ToArray();
  }
  public static IntPtr Control(IntPtr parent,int id) {
   foreach(var h in Children(parent)) if(Id(h)==id)return h;
   throw new Exception("MISSING_CONTROL_"+id);
  }
  public static int Id(IntPtr h) { Guard(h);return GetDlgCtrlID(h); }
  public static bool Visible(IntPtr h) { Guard(h);return IsWindowVisible(h); }
  public static bool LocalVisible(IntPtr h) { Guard(h);return (Style(h)&0x10000000)!=0; }
  public static bool Enabled(IntPtr h) { Guard(h);return IsWindowEnabled(h); }
  public static uint Style(IntPtr h) { Guard(h);return unchecked((uint)GetWindowLongPtr(h,-16).ToInt64()); }
  public static void AssertChild(IntPtr pane,IntPtr parent) {
   Guard(pane);Guard(parent);uint style=Style(pane);
   if(Class(pane)!="WeChatAgendaProjectPane"||GetParent(pane)!=parent||GetAncestor(pane,2)!=parent||(style&Child)==0||(style&Popup)!=0) throw new Exception("PANE_IS_NOT_EMBEDDED_CHILD");
  }
  public static Box Rect(IntPtr h) { Guard(h);Box b;if(!GetWindowRect(h,out b))throw new Exception("WINDOW_RECT_FAILED");return b; }
  public static Box Client(IntPtr h) {
   Guard(h);Box b;Point p=new Point();if(!GetClientRect(h,out b)||!ClientToScreen(h,ref p))throw new Exception("CLIENT_RECT_FAILED");
   return new Box(p.X,p.Y,p.X+b.Width,p.Y+b.Height);
  }
  public static ScrollState Scroll(IntPtr pane) {
   Guard(pane);if(Class(pane)!="WeChatAgendaProjectPane")throw new Exception("SCROLL_PANE_REFUSED");
   var info=new ScrollState();info.Size=(uint)Marshal.SizeOf(typeof(ScrollState));info.Mask=7;
   if(!GetScrollInfo(pane,1,ref info))throw new Exception("SCROLL_INFO_FAILED");return info;
  }
  public static void ScrollEnd(IntPtr pane,bool bottom) {
   if(Class(pane)!="WeChatAgendaProjectPane")throw new Exception("SCROLL_PANE_REFUSED");
   Send(pane,0x115,bottom?7:6,0);
  }
  static long Send(IntPtr h,uint message,long w,long l) {
   Guard(h);UIntPtr result;
   if(SendMessageTimeoutW(h,message,unchecked((UIntPtr)(ulong)w),new IntPtr(l),0x22,1500,out result)==IntPtr.Zero) throw new Exception("NATIVE_MESSAGE_TIMEOUT_"+message);
   return unchecked((long)result.ToUInt64());
  }
  public static long Query(IntPtr h,uint message) {
   string cls=Class(h);
   if(cls=="BUTTON" && message==0xF0 || cls=="COMBOBOX" && (message==0x147 || message==0x146 || message==0x157) || cls=="LISTBOX" && (message==0x188 || message==0x18B || message==0x18E || message==0x190)) return Send(h,message,0,0);
   throw new Exception("QUERY_NOT_ALLOWED");
  }
  public static void SelectRow(IntPtr parent,IntPtr list,int index) {
   Guard(parent);Guard(list);if(Class(parent)!="WeChatAgendaProjectPane"||GetParent(list)!=parent||Id(list)!=207||Class(list)!="LISTBOX")throw new Exception("SELECTION_TARGET_REFUSED");
   long count=Query(list,0x18B);if(index < -1||index>=count)throw new Exception("INVALID_ROW_INDEX");
   Send(list,0x186,index,0); Send(parent,0x111,207|(1L<<16),list.ToInt64());
  }
  public static void ScrollRow(IntPtr list,int index) {
   if(Class(list)!="LISTBOX" || (Id(list)!=130 && Id(list)!=207))throw new Exception("SCROLL_TARGET_REFUSED");
   if(index>=0 && index<Query(list,0x18B))Send(list,0x197,index,0);
  }
  public static bool AllowedCommand(string parentClass,int id) {
   return parentClass=="WeChatArchiveSidebar" && (id==100||id==119) || parentClass=="WeChatAgendaProjectPane" && (id==203||id==205||id==206||id==208||id==215||id==220||id==221||id==222);
  }
  public static void Command(IntPtr parent,int id) {
   if(!AllowedCommand(Class(parent),id))throw new Exception("COMMAND_NOT_ALLOWED_"+id);
   var control=Control(parent,id);if(!Visible(control)||!Enabled(control))throw new Exception("COMMAND_NOT_AVAILABLE_"+id);
   Send(parent,0x111,id,control.ToInt64());
  }
  public static string FixedLabel(IntPtr h) {
   string cls=Class(h);int id=Id(h);
   if(!(cls=="STATIC"&&id==223 || cls=="WeChatAgendaLauncher"))throw new Exception("TEXT_TARGET_REFUSED");
   Guard(h);var text=new StringBuilder(80);UIntPtr result;
   if(SendText(h,0xD,(UIntPtr)text.Capacity,text,0x22,1500,out result)==IntPtr.Zero)throw new Exception("FIXED_LABEL_TIMEOUT");
   string value=text.ToString();
   if(Array.IndexOf(new[]{"收起侧栏","展开侧栏","启动侧栏","本轮变更","当前安排","项目管理","编辑来源","新建项目","安排详情","来源原文"},value)<0)throw new Exception("UNKNOWN_FIXED_LABEL");
   return value;
  }
  public static void ToggleLauncher(IntPtr h) {
   if(Class(h)!="WeChatAgendaLauncher" || !Visible(h))throw new Exception("LAUNCHER_TARGET_REFUSED");
   string label=FixedLabel(h);if(label!="收起侧栏"&&label!="展开侧栏")throw new Exception("STOPPED_PANEL_REFUSED");
   Send(h,0x202,0,0);
  }
  public static Box EffectiveRect(IntPtr h) {
   Box box=Rect(h);if(Class(h)!="COMBOBOX")return box;
   if(Query(h,0x157)!=0)throw new Exception("OPEN_COMBO_REFUSED");
   var info=new ComboInfo();info.Size=(uint)Marshal.SizeOf(typeof(ComboInfo));
   if(!GetComboBoxInfo(h,ref info))throw new Exception("COMBO_INFO_FAILED");
   // Combo creation reserves drop-list height. Only the folded selection/button occupies layout.
   int folded=Math.Max(info.Item.Bottom,info.Button.Bottom)-Math.Min(info.Item.Top,info.Button.Top)+4;
   if(folded<=4)throw new Exception("COMBO_FOLDED_RECT_INVALID");
   box.Bottom=box.Top+Math.Min(box.Height,folded);return box;
  }
  public static bool Fits(Box outer,Box inner) { return inner.Width>0&&inner.Height>0&&inner.Left>=outer.Left-1&&inner.Top>=outer.Top-1&&inner.Right<=outer.Right+1&&inner.Bottom<=outer.Bottom+1; }
  public static bool Overlaps(Box a,Box b) { return Math.Min(a.Right,b.Right)-Math.Max(a.Left,b.Left)>1 && Math.Min(a.Bottom,b.Bottom)-Math.Max(a.Top,b.Top)>1; }
  public static IntPtr DpiContext(IntPtr context) { return SetThreadDpiAwarenessContext(context); }
 }
}
'@

if (-not ('SidebarPaneRegression.Native' -as [type])) { Add-Type -TypeDefinition $nativeSource }
$native = [SidebarPaneRegression.Native]
if ($ValidateOnly) {
    $outer = [SidebarPaneRegression.Box]::new(0,0,272,600)
    $inside = [SidebarPaneRegression.Box]::new(8,40,264,590)
    $overflow = [SidebarPaneRegression.Box]::new(8,40,280,590)
    $adjacent = [SidebarPaneRegression.Box]::new(0,0,272,40)
    if (-not $native::Fits($outer,$inside) -or $native::Fits($outer,$overflow) -or
        $native::Overlaps($inside,$adjacent) -or -not $native::Overlaps($inside,$inside)) { throw 'GEOMETRY_SELF_CHECK_FAILED' }
    foreach ($id in @(110,111,112,113,114,202,204,209,214,216)) {
        if ($native::AllowedCommand('WeChatArchiveSidebar',$id) -or $native::AllowedCommand('WeChatAgendaProjectPane',$id)) { throw "MUTATING_COMMAND_ALLOWED_$id" }
    }
    if (-not $native::AllowedCommand('WeChatArchiveSidebar',119) -or -not $native::AllowedCommand('WeChatAgendaProjectPane',215)) { throw 'SAFE_NAVIGATION_REJECTED' }
    [pscustomobject]@{status='PASS';scope='仅桥接编译、几何和消息白名单自检；未访问桌面/UI'} | ConvertTo-Json -Compress
    return
}

if (-not $IsWindows -or [IntPtr]::Size -ne 8) { throw 'WINDOWS_X64_REQUIRED' }
$expected = [IO.Path]::GetFullPath($ExpectedExecutablePath)
if (-not $expected.StartsWith($projectRoot+[IO.Path]::DirectorySeparatorChar,[StringComparison]::OrdinalIgnoreCase)) { throw 'EXECUTABLE_OUTSIDE_PROJECT_REFUSED' }
$native::Bind($SidebarProcessId,$expected)
$checks = [Collections.Generic.List[object]]::new()
$skipped = [Collections.Generic.List[string]]::new()
$root = [IntPtr]::Zero
$pane = [IntPtr]::Zero
$initialProject = $false
$initialPaneView = $null
$initialRows = $null
$initialAgenda = $null
$agendaFlags = @{}
$agendaTabs = @()
$initialLauncherLabel = $null
$launcher = [IntPtr]::Zero
$uiStarted = $false
$restored = $false
$failure = $null
$foreground = $native::GetForegroundWindow()
$oldDpi = $native::DpiContext([IntPtr]::new(-4))

function Get-ByClass([IntPtr[]]$Windows,[string]$Class) {
    @($Windows | Where-Object { $native::Class($_) -ceq $Class })
}
function Get-Pane {
    $found = @(Get-ByClass ($native::Children($root)) 'WeChatAgendaProjectPane')
    if ($found.Count -ne 1) { throw 'EXACTLY_ONE_CHILD_PANE_REQUIRED' }
    $found[0]
}
function Assert-Condition([bool]$Condition,[string]$Code) { if (-not $Condition) { throw $Code } }
function Test-LocalControl([IntPtr]$Parent,[int]$Id) { $native::LocalVisible($native::Control($Parent,$Id)) }
function Get-View([IntPtr]$PaneWindow) {
    $current = $native::Query($native::Control($PaneWindow,206),0xF0)
    $changes = $native::Query($native::Control($PaneWindow,205),0xF0)
    if ($current -eq 1 -and $changes -eq 0) { return 206 }
    if ($changes -eq 1 -and $current -eq 0) { return 205 }
    $label = $native::FixedLabel($native::Control($PaneWindow,223))
    if ($label -ceq '当前安排') { return 206 }
    if ($label -ceq '本轮变更') { return 205 }
    throw 'OVERVIEW_WITH_READABLE_VIEW_REQUIRED'
}
function Get-Rows([IntPtr]$Parent,[int]$Id) {
    $list = $native::Control($Parent,$Id)
    @{selected=[int]$native::Query($list,0x188);top=[int]$native::Query($list,0x18E);count=[int]$native::Query($list,0x18B)}
}
function Assert-Geometry([IntPtr]$Parent,[string]$Page) {
    $viewport = $native::Client($Parent)
    $bounds = $viewport
    $scroll = $null
    if ($native::Class($Parent) -ceq 'WeChatAgendaProjectPane') {
        $scroll=$native::Scroll($Parent)
        $height=[Math]::Max($viewport.Height,$scroll.Max+1)
        $bounds=[SidebarPaneRegression.Box]::new($viewport.Left,$viewport.Top-$scroll.Pos,$viewport.Right,$viewport.Top-$scroll.Pos+$height)
    }
    $boxes = @()
    foreach ($control in $native::Children($Parent)) {
        if (-not $native::Visible($control)) { continue }
        $box = $native::EffectiveRect($control)
        $id = $native::Id($control)
        Assert-Condition ($native::Fits($bounds,$box)) "CONTROL_OUTSIDE_${Page}_$id"
        foreach ($previous in $boxes) { Assert-Condition (-not $native::Overlaps($box,$previous.box)) "CONTROL_OVERLAP_${Page}_${id}_$($previous.id)" }
        $boxes += @{id=$id;box=$box}
    }
    $checks.Add(@{check='geometry';page=$Page;viewport_height=$viewport.Height;content_height=$bounds.Height;scroll_position=if($null -ne $scroll){$scroll.Pos}else{0};controls=@($boxes | ForEach-Object { @{id=$_.id;left=$_.box.Left-$bounds.Left;top=$_.box.Top-$bounds.Top;width=$_.box.Width;height=$_.box.Height} })})
}
function Assert-Embedded([string]$Page) {
    $script:pane = Get-Pane
    $native::AssertChild($pane,$root)
    Assert-Condition ($native::Visible($pane)) 'PROJECT_PANE_HIDDEN'
    Assert-Condition ($native::Fits($native::Client($root),$native::Rect($pane))) 'PANE_OUTSIDE_SIDEBAR'
    foreach ($window in $native::Top()) {
        $class = $native::Class($window)
        Assert-Condition ($class -notin @('WeChatProjectTracking','WeChatAgendaProjectPane')) 'PROJECT_POP_OUT_WINDOW_FOUND'
    }
    foreach ($id in @(100,110,111,119)) {
        Assert-Condition (Test-LocalControl $root $id) "SHARED_HEADER_CONTROL_HIDDEN_$id"
    }
    foreach ($id in @(101,112,113,114,115,116,117,118,120,121,122,123,130)) {
        Assert-Condition (-not (Test-LocalControl $root $id)) "AGENDA_CONTROL_VISIBLE_IN_PROJECT_$id"
    }
    Assert-Geometry $root "$Page/root"
    Assert-Geometry $pane $Page
}
function Invoke-Navigation([IntPtr]$Parent,[int]$Id) {
    Assert-Condition ($native::GetForegroundWindow() -eq $foreground) 'FOREGROUND_CHANGED_BEFORE_COMMAND'
    $native::Command($Parent,$Id)
    Start-Sleep -Milliseconds 100
    Assert-Condition ($native::GetForegroundWindow() -eq $foreground) 'NAVIGATION_CHANGED_FOREGROUND'
}
function Wait-Control([IntPtr]$Parent,[int]$Id) {
    $deadline = [DateTime]::UtcNow.AddSeconds(8)
    do {
        $control = $native::Control($Parent,$Id)
        if ($native::Visible($control) -and $native::Enabled($control)) { return $true }
        Start-Sleep -Milliseconds 80
    } while ([DateTime]::UtcNow -lt $deadline)
    return $false
}
function Get-ConfigMetadata {
    @('project-sources.json','project-task-actions.json') | ForEach-Object {
        $path = Join-Path $projectRoot "data/agenda/$_"
        if (Test-Path -LiteralPath $path) { $item=Get-Item -LiteralPath $path; "$($_):$($item.Length):$($item.LastWriteTimeUtc.Ticks)" }
        else { "$($_):absent" }
    }
}
$configBefore = @(Get-ConfigMetadata)
try {
    $roots = @(Get-ByClass ($native::Top()) 'WeChatArchiveSidebar')
    Assert-Condition ($roots.Count -eq 1) 'EXACTLY_ONE_SIDEBAR_REQUIRED'
    $root = $roots[0]
    $launchers = @(Get-ByClass ($native::Top()) 'WeChatAgendaLauncher')
    if ($launchers.Count -eq 1) { $launcher=$launchers[0];$initialLauncherLabel=$native::FixedLabel($launcher) }
    Assert-Condition ($native::Visible($root)) 'OPEN_SIDEBAR_REQUIRED'
    foreach ($export in @(Get-ByClass ($native::Children($root)) 'WeChatArchiveExportPane')) {
        Assert-Condition (-not $native::LocalVisible($export)) 'AGENDA_OR_PROJECT_PAGE_REQUIRED'
    }
    $existingPanes = @(Get-ByClass ($native::Children($root)) 'WeChatAgendaProjectPane')
    if ($existingPanes.Count -eq 1) {
        $pane=$existingPanes[0]
        # A hidden editor is also refused: switching tabs must not discard unsaved work.
        Assert-Condition (-not (Test-LocalControl $pane 215)) 'UNSAVED_EDITOR_PRECONDITION'
        Assert-Condition (Test-LocalControl $pane 207) 'PROJECT_OVERVIEW_PRECONDITION'
        Assert-Condition ($native::Scroll($pane).Pos -eq 0) 'PROJECT_OVERVIEW_AT_TOP_REQUIRED'
        $initialPaneView = Get-View $pane
        $initialRows = Get-Rows $pane 207
        $initialProject = $native::LocalVisible($pane)
    }
    $uiStarted = $true
    if ($initialProject) { Invoke-Navigation $root 100 }
    foreach ($id in @(100,101,110,111,112,113,114,115,116,117,118,119,120,121,122,123,130)) { $agendaFlags[$id]=Test-LocalControl $root $id }
    $agendaTabs = @(120..123 | ForEach-Object { $native::Query($native::Control($root,$_),0xF0) })
    $initialAgenda = Get-Rows $root 130
    Invoke-Navigation $root 119
    $pane = Get-Pane
    Assert-Condition (Wait-Control $pane 201) 'PROJECT_LOADING_TIMEOUT'
    if ($null -eq $initialPaneView) { $initialPaneView=Get-View $pane;$initialRows=Get-Rows $pane 207 }
    Assert-Embedded 'project-overview'
    $projectSelection = $native::Query($native::Control($pane,201),0x147)
    Invoke-Navigation $root 119
    Assert-Condition ($native::Visible($pane) -and (Get-View $pane) -eq $initialPaneView) 'SELECTED_PROJECT_NAV_TOGGLED'
    foreach ($view in @(206,205)) {
        Invoke-Navigation $pane $view
        Assert-Condition ((Get-View $pane) -eq $view) "VIEW_SELECTION_FAILED_$view"
        Assert-Embedded "project-view-$view"
    }
    # An empty change list must not skip details when current arrangements have rows.
    Invoke-Navigation $pane 206
    $rows = Get-Rows $pane 207
    # Empty lists contain a display-only placeholder. Only real rows enable details.
    if (-not $native::Enabled($native::Control($pane,221))) { Invoke-Navigation $pane 205; $rows=Get-Rows $pane 207 }
    if ($rows.count -gt 0 -and $native::Enabled($native::Control($pane,221))) {
        if ($rows.selected -lt 0) { $native::SelectRow($pane,$native::Control($pane,207),0) }
        Invoke-Navigation $pane 221
        Assert-Embedded 'item-detail'
        Assert-Condition (Test-LocalControl $pane 218) 'DETAIL_NOT_VISIBLE'
        Assert-Condition ($native::FixedLabel($native::Control($pane,223)) -ceq '安排详情') 'DETAIL_PAGE_NOT_SELECTED'
        if ($native::Enabled($native::Control($pane,208))) {
            Invoke-Navigation $pane 208
            Assert-Embedded 'item-source'
            Assert-Condition ($native::FixedLabel($native::Control($pane,223)) -ceq '来源原文') 'SOURCE_PAGE_NOT_SELECTED'
            Invoke-Navigation $pane 222
            Assert-Condition ((Test-LocalControl $pane 218) -and $native::FixedLabel($native::Control($pane,223)) -ceq '安排详情') 'SOURCE_BACK_DID_NOT_RETURN_TO_DETAIL'
        } else { $skipped.Add('当前事项没有可读来源，未实测原文层') }
        Invoke-Navigation $pane 222
        Assert-Condition (Test-LocalControl $pane 207) 'DETAIL_BACK_DID_NOT_RETURN_TO_OVERVIEW'
    } else { $skipped.Add('当前项目总览没有事项，未实测详情和原文层') }
    Invoke-Navigation $pane 220
    Assert-Embedded 'project-management'
    Assert-Condition ($native::FixedLabel($native::Control($pane,223)) -ceq '项目管理') 'MANAGEMENT_PAGE_NOT_SELECTED'
    if (Wait-Control $pane 203) {
        Invoke-Navigation $pane 203
        Assert-Condition (Wait-Control $pane 215) 'EDITOR_LOADING_TIMEOUT'
        Assert-Embedded 'source-editor'
        foreach ($id in @(210,211,212,213,214,215)) { Assert-Condition (Test-LocalControl $pane $id) "EDITOR_CONTROL_HIDDEN_$id" }
        Assert-Condition (($native::Style($native::Control($pane,213)) -band 8) -ne 0) 'SOURCE_LIST_NOT_MULTISELECT'
        $editorScroll=$native::Scroll($pane)
        if ($editorScroll.Max+1 -gt $editorScroll.Page) {
            $native::ScrollEnd($pane,$true)
            $bottomScroll=$native::Scroll($pane)
            Assert-Condition ($bottomScroll.Pos -eq $bottomScroll.Max+1-$bottomScroll.Page) 'EDITOR_CANNOT_SCROLL_TO_BOTTOM'
            Assert-Condition ($native::Fits($native::Client($pane),$native::EffectiveRect($native::Control($pane,215)))) 'EDITOR_CANCEL_NOT_REACHABLE'
            Assert-Embedded 'source-editor-scrolled'
            $checks.Add(@{check='editor-scroll-reaches-cancel';result='PASS'})
        }
        Invoke-Navigation $pane 215
        Assert-Condition (-not (Test-LocalControl $pane 215) -and (Test-LocalControl $pane 203)) 'CANCEL_DID_NOT_RETURN_TO_MANAGEMENT'
    } else { $skipped.Add('没有可编辑项目或当前仍在读取，未实测来源编辑') }
    Invoke-Navigation $pane 222
    Assert-Embedded 'overview-after-management'
    Assert-Condition ($native::Query($native::Control($pane,201),0x147) -eq $projectSelection) 'PROJECT_SELECTION_CHANGED'
    if ($ExerciseCollapse) {
        Assert-Condition ($launcher -ne [IntPtr]::Zero -and $initialLauncherLabel -ceq '收起侧栏') 'OPEN_BOUND_LAUNCHER_REQUIRED'
        $beforeCollapse = Get-Rows $pane 207
        $native::ToggleLauncher($launcher); Start-Sleep -Milliseconds 150
        try {
            Assert-Condition (-not $native::Visible($root) -and $native::FixedLabel($launcher) -ceq '展开侧栏') 'COLLAPSE_FAILED'
        } finally {
            if ($native::FixedLabel($launcher) -ceq '展开侧栏') { $native::ToggleLauncher($launcher); Start-Sleep -Milliseconds 150 }
        }
        Assert-Embedded 'project-after-expand'
        Assert-Condition ($native::FixedLabel($launcher) -ceq '收起侧栏') 'EXPAND_FAILED'
        $afterExpand = Get-Rows $pane 207
        if ($beforeCollapse.count -eq $afterExpand.count) {
            Assert-Condition ($beforeCollapse.selected -eq $afterExpand.selected -and $beforeCollapse.top -eq $afterExpand.top) 'CURRENT_PROJECT_ROW_NOT_RETAINED'
        } else { $skipped.Add('收起期间项目列表更新，无法按行号验证原事项') }
        $checks.Add(@{check='collapse-expand';result='PASS'})
    }
    Invoke-Navigation $root 100
    Assert-Condition (-not $native::LocalVisible($pane)) 'PROJECT_PANE_VISIBLE_ON_AGENDA'
    foreach ($id in $agendaFlags.Keys) { Assert-Condition ((Test-LocalControl $root $id) -eq $agendaFlags[$id]) "AGENDA_SUBCATEGORY_NOT_RESTORED_$id" }
    $returnedTabs = @(120..123 | ForEach-Object { $native::Query($native::Control($root,$_),0xF0) })
    Assert-Condition (($agendaTabs -join ',') -ceq ($returnedTabs -join ',')) 'AGENDA_TAB_CHECK_STATE_CHANGED'
    # TODAY/SUBMIT are visible only in the first agenda category, even for an empty list.
    $myTasksRestored = $agendaFlags[113] -and $agendaFlags[114] -and
        (Test-LocalControl $root 113) -and (Test-LocalControl $root 114)
    if (@($agendaTabs | Where-Object { $_ -eq 1 }).Count -ne 1 -and -not $myTasksRestored) {
        $skipped.Add('日程子分类未暴露唯一 BM_GETCHECK 选中态，仅实测控件可见性和列表选择恢复')
    } else {
        $checks.Add(@{check='agenda-subcategory-restored';result='PASS';evidence=if($myTasksRestored){'my-tasks-controls-113-114'}else{'native-check-state'}})
    }
    $returnedAgenda = Get-Rows $root 130
    if ($returnedAgenda.count -eq $initialAgenda.count) { Assert-Condition ($returnedAgenda.selected -eq $initialAgenda.selected) 'AGENDA_LIST_SELECTION_NOT_RESTORED' }
    else { $skipped.Add('测试期间日程数据发生刷新，列表选择恢复无法单独确认') }
    Assert-Geometry $root 'agenda-return'
    Invoke-Navigation $root 100
    Assert-Condition (-not $native::LocalVisible($pane)) 'SELECTED_AGENDA_NAV_TOGGLED'
    $checks.Add(@{check='same-sidebar-navigation';result='PASS'})
} catch { $failure=$_.Exception.Message }
finally {
    if ($uiStarted -and $pane -ne [IntPtr]::Zero) {
        try {
            if (-not $native::Visible($root) -and $launcher -ne [IntPtr]::Zero -and $native::FixedLabel($launcher) -ceq '展开侧栏') { $native::ToggleLauncher($launcher) }
            $native::Command($root,119)
            # Leave transient layers without ever committing an editor.
            if (Test-LocalControl $pane 215) { $native::Command($pane,215) }
            for ($back=0;$back -lt 3 -and -not (Test-LocalControl $pane 207);$back++) { $native::Command($pane,222) }
            if ($null -ne $initialPaneView) { $native::Command($pane,[int]$initialPaneView) }
            if ($null -ne $initialRows) {
                $count=$native::Query($native::Control($pane,207),0x18B)
                if ($initialRows.selected -lt $count) { $native::SelectRow($pane,$native::Control($pane,207),$initialRows.selected) }
                $native::ScrollRow($native::Control($pane,207),$initialRows.top)
            }
            if (-not $initialProject) { $native::Command($root,100) }
            if ($null -ne $initialAgenda) { $native::ScrollRow($native::Control($root,130),$initialAgenda.top) }
            Assert-Condition ($native::LocalVisible($pane) -eq $initialProject) 'ORIGINAL_PAGE_NOT_RESTORED'
            Assert-Condition ($native::GetForegroundWindow() -eq $foreground) 'FOREGROUND_NOT_PRESERVED'
            $restored=$true
        } catch { $failure=(@($failure,'RESTORE_FAILED: '+$_.Exception.Message) | Where-Object { $_ }) -join '; ' }
    }
    if ($oldDpi -ne [IntPtr]::Zero) { $null=$native::DpiContext($oldDpi) }
}
if ((Compare-Object $configBefore @(Get-ConfigMetadata))) { $failure=(@($failure,'PERSISTENT_CONFIG_METADATA_CHANGED') | Where-Object { $_ }) -join '; ' }
$status = if ($failure) { 'FAIL' } elseif ($skipped.Count) { 'PARTIAL' } else { 'PASS' }
[pscustomobject]@{status=$status;reason=$failure;restored=$restored;checks=$checks.ToArray();unverified=$skipped.ToArray();scope='仅指定侧栏进程的原生控件；无截图、微信操作、配置保存或消息发送'} | ConvertTo-Json -Depth 8
if ($failure) { throw 'SIDEBAR_PROJECT_PANE_REGRESSION_FAILED' }
