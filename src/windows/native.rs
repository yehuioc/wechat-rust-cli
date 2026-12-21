//! Native UIA client. Live entry points are never called by offline tests.
mod sending;
mod send_action;
mod posted_click;
pub(crate) mod filehelper_view;
pub(super) use sending::NativeUi;

pub(super) fn verify_send_process(instance: &ProcessInstance) -> Result<()> {
    let target = DoctorTarget { process_id: instance.pid, creation_filetime: instance.creation_filetime, expected_talker: "gate".into() };
    let process = verify_process(instance.pid, ExecutableKind::Weixin)?;
    verify_requested_instance(&target, instance.pid, &process)?;
    if process.version.as_deref() != Some("4.1.9.57") { return Err(crate::windows::sender::diagnostic("WX_SEND_VERSION_UNVERIFIED")); }
    Ok(())
}
use super::enumeration::{self, Progress as EnumerationProgress, StopReason};
use super::*;
use std::{
    collections::{BTreeMap, VecDeque},
    marker::PhantomData,
    rc::Rc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_NO_MORE_FILES, FILETIME, HANDLE, HWND, LPARAM, SetLastError, WIN32_ERROR,
        },
        Storage::FileSystem::{
            GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
            Variant::{VARIANT, VT_BOOL},
        },
        UI::{
            Accessibility::*,
            WindowsAndMessaging::{
                GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
            },
        },
    },
    core::{BOOL, Error, HRESULT, Interface, PCWSTR, PWSTR, w},
};

const MAX_WINDOWS: usize = 16;
const MAX_PROCESS_ENTRIES: usize = 8192;
const MAX_ENUMERATED_WINDOWS: usize = 16384;
const MAX_NODES: usize = 2048;
const MAX_DEPTH: usize = 32;
const INSPECTION_BUDGET: Duration = Duration::from_secs(8);

// Drop UIA objects before this guard; !Send/!Sync is intentional, even on an MTA.
struct ComApartment(PhantomData<Rc<()>>);
impl ComApartment {
    fn new() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }
            .map_err(|e| os_error("com_initialize", e))?;
        Ok(Self(PhantomData))
    }
}
impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

struct ProcessHandle(HANDLE);
impl Drop for ProcessHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[derive(Clone)]
struct Candidate {
    hwnd: HWND,
    pid: u32,
    native_class: String,
    // Verified executable identity first; visible OR minimized next. Visibility
    // is a style hint, not foreground, UIA support, or conversation identity.
    priority: (bool, bool),
}
struct Enumeration {
    windows: Vec<Candidate>,
    visible_only: bool,
    hidden_skipped: usize,
    stop: Option<StopReason>,
    processes: BTreeMap<u32, ProcessCandidate>,
    metadata_errors: Vec<Diagnostic>,
    enumerated: usize,
    matched: usize,
    omitted: usize,
    started: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecutableKind {
    Weixin,
    WeChat,
}
fn executable_kind(name: &str) -> Option<ExecutableKind> {
    if name.eq_ignore_ascii_case("Weixin.exe") {
        Some(ExecutableKind::Weixin)
    } else if name.eq_ignore_ascii_case("WeChat.exe") {
        Some(ExecutableKind::WeChat)
    } else {
        None
    }
}
#[derive(Clone, Copy)]
struct ProcessHint {
    pid: u32,
    kind: Option<ExecutableKind>,
}
#[derive(Clone, Copy)]
struct ProcessCandidate {
    kind: ExecutableKind,
    verified: bool,
}

// Ancestry alone has no UIA/business consumer. Unknown executables must not
// compete for inspection slots. Known executable children remain independent.
fn select_processes(hints: &[ProcessHint]) -> BTreeMap<u32, ProcessCandidate> {
    hints
        .iter()
        .filter_map(|hint| {
            hint.kind.map(|kind| {
                (
                    hint.pid,
                    ProcessCandidate {
                        kind,
                        verified: false,
                    },
                )
            })
        })
        .collect()
}

fn process_snapshot(started: Instant) -> Result<(BTreeMap<u32, ProcessCandidate>, bool)> {
    let snapshot = ProcessHandle(
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
            .map_err(|e| os_error("process_snapshot", e))?,
    );
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut step = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    let mut hints = Vec::new();
    let mut complete = true;
    loop {
        match step {
            Ok(()) => {}
            Err(error) if error.code() == HRESULT::from_win32(ERROR_NO_MORE_FILES.0) => break,
            Err(error) => return Err(os_error("process_snapshot", error)),
        }
        if hints.len() >= MAX_PROCESS_ENTRIES || started.elapsed() >= INSPECTION_BUDGET {
            complete = false;
            break;
        }
        let length = entry
            .szExeFile
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..length]);
        hints.push(ProcessHint {
            pid: entry.th32ProcessID,
            kind: executable_kind(&name),
        });
        step = unsafe { Process32NextW(snapshot.0, &mut entry) };
    }
    Ok((select_processes(&hints), complete))
}

fn discovery_diagnostics(
    processes: usize,
    matched_windows: usize,
    query_failures: usize,
    complete: bool,
) -> Vec<Diagnostic> {
    let mut result = Vec::new();
    if !complete {
        result.push(partial(
            "进程或窗口发现未完整结束；未发现的候选不能被解释为不存在或未登录",
        ));
    }
    if query_failures > 0 {
        result.push(Diagnostic::new(
            "WX_UIA_PROCESS_QUERY_INCOMPLETE",
            "windows",
            "discovery",
            "部分候选进程身份查询失败，窗口元数据不代表身份已核验",
            "查看具体 PID 的权限/生命周期错误；不自动提权，也不推断未运行或未登录",
        ));
    }
    if complete && processes == 0 {
        result.push(Diagnostic::new(
            "WX_UIA_PROCESS_NOT_OBSERVED",
            "windows",
            "discovery",
            "本次进程快照没有命中已知 Weixin.exe/WeChat.exe 名称；这不是账号登录状态判断",
            "客户端名称变化或不在当前可观察范围时仍可能未被识别；不会自动启动或反复重试",
        ));
    } else if complete && matched_windows == 0 {
        result.push(Diagnostic::new(
            "WX_UIA_NO_ENUMERABLE_WINDOWS",
            "windows",
            "discovery",
            "已观察到微信进程，但当前桌面没有枚举到其顶层窗口；不能判为未登录",
            "托盘、其他桌面、子进程或客户端状态均可能影响窗口可见范围；不切换桌面、不恢复窗口",
        ));
    }
    result
}

/// Conditions stay in the UIA apartment and are evaluated by UIA against the
/// element itself. No Name/AutomationId values are returned to this client.
struct ReadOnlySelectors {
    windows: Vec<(WindowKind, IUIAutomationCondition)>,
    lists: Vec<(ListRole, IUIAutomationCondition)>,
    send: IUIAutomationCondition,
    input: IUIAutomationCondition,
    item_has_id: IUIAutomationCondition,
    expected_detached: Option<IUIAutomationCondition>,
}

impl ReadOnlySelectors {
    fn new(automation: &IUIAutomation2, target: Option<&DoctorTarget>) -> Result<Self> {
        let windows = UIA_WINDOW_CLASSES
            .iter()
            .map(|(class, kind)| {
                Ok((
                    *kind,
                    exact_string_condition(automation, UIA_ClassNamePropertyId, class)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let lists = LIST_LABELS
            .iter()
            .map(|(label, role)| {
                Ok((
                    *role,
                    exact_string_condition(automation, UIA_NamePropertyId, label)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut send = unsafe { automation.CreateFalseCondition() }
            .map_err(|e| os_error("fixed_selectors", e))?;
        for label in SEND_LABELS {
            let name = exact_string_condition(automation, UIA_NamePropertyId, label)?;
            send = unsafe { automation.CreateOrCondition(&send, &name) }
                .map_err(|e| os_error("fixed_selectors", e))?;
        }
        let input =
            exact_string_condition(automation, UIA_AutomationIdPropertyId, "chat_input_field")?;
        let empty_id = exact_string_condition(automation, UIA_AutomationIdPropertyId, "")?;
        let item_has_id = unsafe { automation.CreateNotCondition(&empty_id) }
            .map_err(|e| os_error("fixed_selectors", e))?;
        // Compare only the caller's explicit expected root ID; never retrieve an
        // unknown AutomationId or treat this expectation as account authority.
        let expected_detached = target.map(|target| {
            unsafe { automation.CreatePropertyCondition(UIA_AutomationIdPropertyId,
                &VARIANT::from(target.expected_root_id().as_str())) }
                .map_err(|e| os_error("expected_detached_selector", e))
        }).transpose()?;
        Ok(Self {
            windows,
            lists,
            send,
            input,
            item_has_id,
            expected_detached,
        })
    }
    fn window_kind(&self, element: &IUIAutomationElement) -> Result<Option<WindowKind>> {
        for (kind, condition) in &self.windows {
            if condition_matches_element(element, condition)? {
                return Ok(Some(*kind));
            }
        }
        Ok(None)
    }
    fn list_role(&self, element: &IUIAutomationElement) -> Result<ListRole> {
        for (role, condition) in &self.lists {
            if condition_matches_element(element, condition)? {
                return Ok(*role);
            }
        }
        Ok(ListRole::Other)
    }
}

fn exact_string_condition(
    automation: &IUIAutomation2,
    property: UIA_PROPERTY_ID,
    expected: &'static str,
) -> Result<IUIAutomationCondition> {
    // CreatePropertyCondition is equality; do not add substring/ignore-case flags
    // or accept caller-provided labels. All expected values are fixed literals.
    unsafe { automation.CreatePropertyCondition(property, &VARIANT::from(expected)) }
        .map_err(|e| os_error("fixed_selectors", e))
}

fn condition_matches_element(
    element: &IUIAutomationElement,
    condition: &IUIAutomationCondition,
) -> Result<bool> {
    let mut raw = std::ptr::null_mut();
    // Element scope is essential: a send-labelled descendant does not turn its
    // parent/avatar button into a send candidate. No property cache is requested.
    let status = unsafe {
        (element.vtable().FindFirst)(
            element.as_raw(),
            TreeScope_Element,
            condition.as_raw(),
            &mut raw,
        )
    };
    let matched = !raw.is_null();
    if matched {
        // Release the owned interface without reading any property from it.
        drop(unsafe { IUIAutomationElement::from_raw(raw) });
    }
    // S_OK/null is a legitimate nonmatch; failed HRESULTs never become nonmatches.
    status
        .ok()
        .map_err(|e| os_error("fixed_selector_match", e))?;
    Ok(matched)
}

// SAFETY: EnumWindows is synchronous; LPARAM points to a live exclusively borrowed
// Enumeration. No reference escapes the callback and no UIA object crosses threads.
unsafe extern "system" fn enumerate(hwnd: HWND, context: LPARAM) -> BOOL {
    let state = unsafe { &mut *(context.0 as *mut Enumeration) };
    let keep_going = enumerate_window(hwnd, state);
    // Record metadata errors before returning; don't let their LastError become
    // EnumWindows' error. An intentional FALSE has its explicit stop reason.
    unsafe { SetLastError(WIN32_ERROR(enumeration::callback_error(keep_going))) };
    BOOL::from(keep_going)
}

fn enumerate_window(hwnd: HWND, state: &mut Enumeration) -> bool {
    state.enumerated += 1;
    if let Some(reason) = enumeration_limit(state.enumerated, state.started.elapsed()) {
        state.stop = Some(reason);
        return false;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    // Filter ownership before reading any window metadata. A changed/unknown class
    // must not hide the existence of a known executable process's windows.
    let Some(process) = state.processes.get(&pid) else {
        return true;
    };
    state.matched += 1;
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    if state.visible_only && !visible {
        state.hidden_skipped += 1;
        return true;
    }
    let priority = window_priority(
        process.verified,
        visible,
        unsafe { IsIconic(hwnd) }.as_bool(),
    );
    let mut class = [0u16; 256];
    let count = unsafe { GetClassNameW(hwnd, &mut class) };
    if count <= 0 {
        let mut diagnostic = os_error("window_class_metadata", Error::from_thread());
        diagnostic.message = format!("PID={pid}；{}", diagnostic.message);
        state.metadata_errors.push(diagnostic);
        return true;
    }
    let class = String::from_utf16_lossy(&class[..count as usize]);
    state.omitted += usize::from(retain_candidate(
        &mut state.windows,
        Candidate {
            hwnd,
            pid,
            native_class: class,
            priority,
        },
    ));
    true
}

fn window_priority(verified: bool, visible: bool, minimized: bool) -> (bool, bool) {
    (verified, visible || minimized)
}

// Keep a bounded, stable priority order, but continue the same EnumWindows pass.
// A later useful window replaces a lower-priority one even after capacity fills.
// Equal-priority overflow remains explicitly incomplete, never silently complete.
fn retain_candidate(windows: &mut Vec<Candidate>, candidate: Candidate) -> bool {
    let position = windows
        .iter()
        .position(|old| old.priority < candidate.priority)
        .unwrap_or(windows.len());
    let omitted = windows.len() == MAX_WINDOWS;
    if position < MAX_WINDOWS {
        windows.insert(position, candidate);
        if windows.len() > MAX_WINDOWS {
            windows.pop();
        }
    }
    omitted
}

fn selection_diagnostic(windows: &[Candidate], omitted: usize) -> Option<Diagnostic> {
    (omitted > 0).then(|| Diagnostic::new(
        "WX_UIA_WINDOW_SELECTION_PARTIAL", "windows", "select_windows",
        format!("窗口保留预算限制：retained={}；omitted={}；verified_retained={}；visible_or_minimized_retained={}。枚举继续检查后续候选，并按已验证映像、可见或最小化状态排序；同优先级超额仍有遗漏",
            windows.len(), omitted, windows.iter().filter(|w| w.priority.0).count(),
            windows.iter().filter(|w| w.priority.1).count()),
        "本次仅检查保留窗口；未命中已研究 UIA 类不能代表全部微信窗口不支持。不会按猜测类名排除、恢复或激活窗口",
    ))
}

fn enumeration_limit(callbacks: usize, elapsed: Duration) -> Option<StopReason> {
    if callbacks > MAX_ENUMERATED_WINDOWS {
        Some(StopReason::CallbackLimit)
    } else if elapsed >= INSPECTION_BUDGET {
        Some(StopReason::TimeBudget)
    } else {
        None
    }
}

// Rust drops fields in declaration order: selectors/UIA must precede COM teardown.
struct UiaClient {
    selectors: ReadOnlySelectors,
    automation: IUIAutomation2,
    _apartment: ComApartment,
}
impl UiaClient {
    fn new(target: Option<&DoctorTarget>) -> Result<Self> {
        let apartment = ComApartment::new()?;
        let automation: IUIAutomation2 =
            unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| os_error("uia_create", e))?;
        unsafe {
            automation
                .SetAutoSetFocus(false)
                .map_err(|e| os_error("uia_no_focus", e))?;
            automation
                .SetConnectionTimeout(1500)
                .map_err(|e| os_error("uia_timeout", e))?;
            automation
                .SetTransactionTimeout(1500)
                .map_err(|e| os_error("uia_timeout", e))?;
        }
        let selectors = ReadOnlySelectors::new(&automation, target)?;
        Ok(Self {
            selectors,
            automation,
            _apartment: apartment,
        })
    }
}

pub(super) fn inspect() -> Result<UiInspection> {
    inspect_with_target(None)
}

// Diagnostic only. A foreground input can belong to another conversation in
// the same client. Never use this observation as a recipient or send binding.
fn focused_input_observation(client: &UiaClient, pid: u32) -> Result<Diagnostic> {
    let window = unsafe { GetForegroundWindow() };
    let mut owner = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut owner)) };
    let evidence = |message: &str| Diagnostic::new(
        "WX_UIA_FOCUSED_CONTROL", "windows", "focused_control", message,
        "仅描述采样时的焦点；会话身份和发送能力须分别核对",
    );
    if owner != pid {
        return Ok(evidence("目标微信没有前台焦点；跳过控件读取"));
    }
    let element = unsafe { client.automation.GetFocusedElement() }
        .map_err(|e| os_error("focused_control", e))?;
    let actual = unsafe { element.CurrentProcessId() }.map_err(|e| os_error("focused_owner", e))?;
    require_element_owner(actual as u32, pid)?;
    let control = unsafe { element.CurrentControlType() }.map_err(|e| os_error("focused_type", e))?;
    let kind = if control == UIA_EditControlTypeId { "Edit" }
        else if control == UIA_WindowControlTypeId { "Window" }
        else if control == UIA_PaneControlTypeId { "Pane" }
        else { "Other" };
    let input = control == UIA_EditControlTypeId
        && condition_matches_element(&element, &client.selectors.input)?;
    let has_focus = unsafe { element.CurrentHasKeyboardFocus() }
        .map_err(|e| os_error("focused_state", e))?.as_bool();
    if unsafe { GetForegroundWindow() } != window || !has_focus {
        return Ok(evidence(&format!("焦点未能稳定确认；采样控件类型={kind}")));
    }
    Ok(evidence(&format!("目标微信在前台；焦点控件类型={kind}；匹配聊天输入框={input}")))
}

pub(super) fn inspect_targeted(target: &DoctorTarget) -> Result<UiInspection> {
    target.validate()?;
    inspect_with_target(Some(target))
}

fn inspect_with_target(target: Option<&DoctorTarget>) -> Result<UiInspection> {
    inspect_with_capture(target, false).map(|(inspection, _)| inspection)
}

fn inspect_with_capture(target: Option<&DoctorTarget>, capture: bool) -> Result<(UiInspection, Option<sending::Session>)> {
    let started = Instant::now();
    let (mut processes, snapshot_complete) = process_snapshot(started)?;
    if let Some(target) = target {
        processes.retain(|pid, _| *pid == target.process_id);
        if processes.len() != 1 { return Err(target_instance_error()); }
    }
    let mut result = UiInspection {
        windows: Vec::new(),
        diagnostics: Vec::new(),
    };
    let mut verified = BTreeMap::new();
    let mut query_failures = 0;
    let mut verification_complete = true;
    for (&pid, process) in &mut processes {
        let expected = process.kind;
        if started.elapsed() >= INSPECTION_BUDGET {
            verification_complete = false;
            break;
        }
        match verify_process(pid, expected) {
            Ok(mut evidence) => {
                if let Some(target) = target { verify_requested_instance(target, pid, &evidence)?; }
                result.diagnostics.push(Diagnostic::new("WX_UIA_PROCESS_OBSERVED", "windows", "process_metadata",
                    format!("PID={pid}；可执行名家族={expected:?}；文件版本={:?}。仅完成进程映像查询，不证明账号身份或登录状态", evidence.version),
                    "窗口元数据与 UIA 能力单独判断；不读取命令行、进程内存或账号目录"));
                if let Some(mut error) = evidence.version_error.take() {
                    error.message = format!("PID={pid}；{}", error.message);
                    result.diagnostics.push(error);
                }
                verified.insert(pid, evidence);
                process.verified = true;
            }
            Err(mut error) => {
                if target.is_some() { return Err(error); }
                query_failures += 1;
                error.message = format!("PID={pid}；{}", error.message);
                result.diagnostics.push(error);
            }
        }
    }
    let mut state = Enumeration {
        windows: Vec::new(),
        // The targeted public doctor inspects shown windows only. Count hidden
        // helpers separately so they cannot consume its candidate budget.
        visible_only: target.is_some() && !capture,
        hidden_skipped: 0,
        stop: None,
        processes,
        metadata_errors: Vec::new(),
        enumerated: 0,
        matched: 0,
        omitted: 0,
        started,
    };
    let raw = unsafe { enumeration::run(Some(enumerate), LPARAM(&mut state as *mut _ as isize)) };
    let progress = EnumerationProgress {
        callbacks: state.enumerated,
        matched: state.matched,
        retained: state.windows.len(),
        stop: state.stop,
    };
    let outcome = enumeration::classify(raw, progress);
    let enumeration_complete = outcome.complete();
    result.diagnostics.push(outcome.diagnostic(raw, progress));
    if state.visible_only {
        result.diagnostics.push(Diagnostic::new("WX_UIA_VISIBLE_WINDOW_SCOPE", "windows", "select_windows",
            format!("只读会话检查仅纳入枚举时可见的小窗和主窗；已略过隐藏窗口={}", state.hidden_skipped),
            "可见窗口超出预算或枚举出错仍标记不完整"));
    }
    if outcome.needs_context(progress) {
        // This code runs only inside the explicitly authorized live inspection.
        // Raw result/error have already been saved before these own-context calls.
        result.diagnostics.extend(enumeration::execution_context());
    }
    let selection_complete = state.omitted == 0 && state.metadata_errors.is_empty();
    if let Some(diagnostic) = selection_diagnostic(&state.windows, state.omitted) {
        result.diagnostics.push(diagnostic);
    }
    result.diagnostics.append(&mut state.metadata_errors);
    result.diagnostics.extend(discovery_diagnostics(
        state.processes.len(),
        state.matched,
        query_failures,
        snapshot_complete && enumeration_complete && verification_complete && selection_complete,
    ));
    let needs_uia = state
        .windows
        .iter()
        .any(|candidate| verified.contains_key(&candidate.pid));
    let client = if needs_uia {
        match UiaClient::new(target) {
            Ok(client) => Some(client),
            Err(error) => {
                if capture { return Err(error); }
                result.diagnostics.push(error);
                None
            }
        }
    } else {
        None
    };
    if let Some(target) = target {
        let evidence = verified.get(&target.process_id).ok_or_else(target_instance_error)?;
        let controls = std::cell::RefCell::new(CollectedControls::default());
        let mut selected = None;
        if let Some(client) = &client {
            if !capture {
                let focus = focused_input_observation(client, target.process_id);
                result.diagnostics.push(focus.unwrap_or_else(|diagnostic| diagnostic));
            }
            let walker = unsafe { client.automation.ControlViewWalker() }.map_err(|e| os_error("tree_walker", e))?;
            let tree = NativeInspectionTree { automation: &client.automation, selectors: &client.selectors, walker, controls: capture.then_some(&controls) };
            let windows: Vec<_> = state.windows.into_iter().map(|candidate| {
                let mut metadata = window_metadata(&candidate);
                metadata.client_version = evidence.version.clone();
                if !capture && tree.window_is_current(&candidate) && tree.window_is_open(&candidate) {
                    metadata.diagnostics.push(public_children(client, &tree, &candidate, target)
                        .unwrap_or_else(|diagnostic| diagnostic));
                }
                (candidate, metadata)
            }).collect();
            let (windows, summary, resolved) = inspect_detached_target(&tree, windows, started,
                snapshot_complete && enumeration_complete && verification_complete && selection_complete);
            if summary.matched { selected = resolved; }
            verify_requested_instance(target, target.process_id, evidence)?;
            result.windows = windows;
            result.diagnostics.push(summary.diagnostic());
            if capture {
                if let Some(error) = summary.send_error() { return Err(error); }
            }
        } else {
            verify_requested_instance(target, target.process_id, evidence)?;
            result.diagnostics.push(DetachedSummary::default().diagnostic());
        }
        let session = if capture {
            match (selected, client, controls.into_inner()) {
                (Some((candidate, root)), Some(client), controls) if controls.inputs.len() == 1 && controls.sends.len() == 1 => {
                    Some(sending::Session::new(client, verified.remove(&target.process_id).ok_or_else(target_instance_error)?, target.clone(), candidate, root, controls, started))
                }
                _ => None,
            }
        } else { None };
        return Ok((result, session));
    }
    for candidate in state.windows {
        let process = verified.get(&candidate.pid);
        let mut metadata = window_metadata(&candidate);
        if let Some(process) = process {
            metadata.client_version = process.version.clone();
        }
        if process.is_none() {
            metadata.diagnostics.push(anonymous_window_diagnostic(
                &candidate,
                "WX_UIA_WINDOW_OWNER_UNVERIFIED",
            ));
            result.windows.push(metadata);
            continue;
        }
        let Some(client) = &client else {
            result.windows.push(metadata);
            continue;
        };
        if started.elapsed() >= INSPECTION_BUDGET {
            metadata
                .diagnostics
                .push(partial("发现器完成后达到时间预算，尚未遍历该窗口 UIA 树"));
            result.windows.push(metadata);
            continue;
        }
        result.windows.push(inspect_window(
            &client.automation,
            &client.selectors,
            &candidate,
            process.is_some(),
            started,
            metadata,
        ));
    }
    Ok((result, None))
}

struct VerifiedProcess {
    _handle: ProcessHandle,
    version: Option<String>,
    version_error: Option<Diagnostic>,
}

fn target_instance_error() -> Diagnostic {
    Diagnostic::new("WX_UIA_TARGET_INSTANCE_MISMATCH", "windows", "target_instance",
        "指定PID与创建时间不再对应同一活跃微信实例，未确认匹配", "重新核验实例；不自动换进程或窗口")
}

fn require_requested_instance(target: &DoctorTarget, pid: u32, created: u64, active: bool) -> Result<()> {
    if pid != target.process_id || created != target.creation_filetime || !active {
        return Err(target_instance_error());
    }
    Ok(())
}

fn verify_requested_instance(target: &DoctorTarget, pid: u32, process: &VerifiedProcess) -> Result<()> {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let mut code = 0;
    unsafe { GetProcessTimes(process._handle.0, &mut created, &mut exited, &mut kernel, &mut user) }
        .map_err(|e| os_error("target_process_times", e))?;
    unsafe { GetExitCodeProcess(process._handle.0, &mut code) }.map_err(|e| os_error("target_process_exit", e))?;
    let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    require_requested_instance(target, pid, created, code == 259 && exited.dwHighDateTime == 0 && exited.dwLowDateTime == 0)
}
fn verify_process(pid: u32, expected: ExecutableKind) -> Result<VerifiedProcess> {
    let handle = ProcessHandle(
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .map_err(|e| os_error("verify_process", e))?,
    );
    let mut path = [0u16; 32768];
    let mut length = path.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            handle.0,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )
    }
    .map_err(|e| os_error("verify_process", e))?;
    if length as usize >= path.len() {
        return Err(Diagnostic::new(
            "WX_UIA_PROCESS_PATH_INVALID",
            "windows",
            "verify_process",
            "客户端进程路径超出检查缓冲区",
            "核对客户端进程路径；未读取控件树",
        ));
    }
    let path_string = String::from_utf16_lossy(&path[..length as usize]);
    let filename = path_string.rsplit(['\\', '/']).next().unwrap_or("");
    if executable_kind(filename) != Some(expected) {
        return Err(Diagnostic::new(
            "WX_UIA_PROCESS_MISMATCH",
            "windows",
            "verify_process",
            "进程映像身份与快照中的已知微信可执行名不一致，未读取 UIA 树",
            "进程可能已退出或被替换；不推断未登录，也不自动换目标",
        ));
    }
    path[length as usize] = 0;
    let (version, version_error) = match file_version(&path[..=length as usize]) {
        Ok(version) => (Some(version), None),
        Err(error) => (None, Some(error)),
    };
    Ok(VerifiedProcess {
        _handle: handle,
        version,
        version_error,
    })
}

fn file_version(path: &[u16]) -> Result<String> {
    let path = PCWSTR(path.as_ptr());
    let size = unsafe { GetFileVersionInfoSizeW(path, None) };
    if size == 0 {
        return Err(os_error("client_version_size", Error::from_thread()));
    }
    if size > 16 * 1024 * 1024 {
        return Err(Diagnostic::new(
            "WX_UIA_VERSION_RESOURCE_INVALID",
            "windows",
            "client_version",
            "客户端版本资源超出检查上限",
            "核对客户端文件；未读取聊天文件",
        ));
    }
    let mut resource = vec![0u8; size as usize];
    unsafe { GetFileVersionInfoW(path, None, size, resource.as_mut_ptr().cast()) }
        .map_err(|e| os_error("client_version_read", e))?;
    let mut info: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut length = 0;
    let found =
        unsafe { VerQueryValueW(resource.as_ptr().cast(), w!("\\"), &mut info, &mut length) }
            .as_bool();
    let start = resource.as_ptr() as usize;
    let pointer = info as usize;
    let valid = found
        && !info.is_null()
        && length as usize >= size_of::<VS_FIXEDFILEINFO>()
        && pointer >= start
        && pointer
            .checked_add(size_of::<VS_FIXEDFILEINFO>())
            .is_some_and(|end| end <= start + resource.len());
    if !valid {
        return Err(Diagnostic::new(
            "WX_UIA_VERSION_RESOURCE_INVALID",
            "windows",
            "client_version",
            "客户端版本资源缺失或不完整",
            "核对客户端文件；不根据窗口标题猜测版本",
        ));
    }
    // The version resource API owns the pointer into `resource`; alignment is not
    // promised by Vec<u8>, so read the fixed record without requiring alignment.
    let info = unsafe { std::ptr::read_unaligned(info.cast::<VS_FIXEDFILEINFO>()) };
    if info.dwSignature != 0xFEEF04BD {
        return Err(Diagnostic::new(
            "WX_UIA_VERSION_RESOURCE_INVALID",
            "windows",
            "client_version",
            "客户端版本资源签名不符",
            "核对客户端文件；不猜测版本",
        ));
    }
    Ok(format!(
        "{}.{}.{}.{}",
        info.dwFileVersionMS >> 16,
        info.dwFileVersionMS & 0xffff,
        info.dwFileVersionLS >> 16,
        info.dwFileVersionLS & 0xffff
    ))
}

fn window_metadata(candidate: &Candidate) -> WindowObservation {
    let visible = unsafe { IsWindowVisible(candidate.hwnd) }.as_bool();
    let minimized = unsafe { IsIconic(candidate.hwnd) }.as_bool();
    WindowObservation {
        kind: WindowKind::Unknown,
        process_id: candidate.pid,
        client_version: None,
        minimized,
        nodes_visited: 0,
        traversal_finished: false,
        lists: Vec::new(),
        edit_nodes: 0,
        button_nodes: 0,
        input_edits: 0,
        inputs_with_value_pattern: 0,
        inputs_with_unknown_value_pattern: 0,
        send_buttons: 0,
        sends_with_invoke_pattern: 0,
        sends_with_unknown_invoke_pattern: 0,
        diagnostics: vec![Diagnostic::new(
            "WX_UIA_WINDOW_METADATA",
            "windows",
            "window_metadata",
            format!(
                "PID={}；visible={}；minimized={}；native_class_sha256={}；native_qt51514_hint={}。可见性仅为窗口样式，不证明主窗或前台状态",
                candidate.pid,
                visible,
                minimized,
                structural_hash(&candidate.native_class),
                candidate.native_class == "Qt51514QWindowIcon",
            ),
            "结合 UIA 根结构判断；Qt 类名只作上游线索，不作为筛选条件",
        )],
    }
}

fn structural_hash(value: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(value.as_bytes()))[..16].to_owned()
}

fn anonymous_root_diagnostic(
    native_class: &str,
    class: Option<&str>,
    framework: Option<&str>,
) -> Diagnostic {
    // Unavailable properties stay None. Never serialize arbitrary provider text.
    let framework = framework.map(|value| match value {
        "" => "empty".to_owned(),
        "Qt" => "Qt".to_owned(),
        other => format!("other_sha256:{}", structural_hash(other)),
    });
    Diagnostic::new(
        "WX_UIA_ROOT_METADATA",
        "windows",
        "root_metadata",
        format!(
            "class_empty={:?}；class_equals_native={:?}；class_mmui_prefix={:?}；class_sha256={:?}；framework={:?}",
            class.map(str::is_empty),
            class.map(|value| value == native_class),
            class.map(|value| value.starts_with("mmui::")),
            class.map(structural_hash),
            framework,
        ),
        "None 表示属性读取未知；空字符串是已读到的空值；这些信息不建立账号、会话或发送能力",
    )
}

fn anonymous_window_diagnostic(candidate: &Candidate, code: &str) -> Diagnostic {
    Diagnostic::new(
        code,
        "windows",
        "window_metadata",
        format!(
            "PID={}；native_class_sha256={}；仅观察窗口元数据，未遍历 UIA；进程名不证明账号身份或登录状态",
            candidate.pid,
            structural_hash(&candidate.native_class)
        ),
        "未核验进程保持不支持；Win32 类不代表 UIA 类，不自动重试真实检查",
    )
}

fn valid_window(candidate: &Candidate) -> bool {
    let mut pid = 0;
    let mut class = [0u16; 256];
    unsafe {
        if !IsWindow(Some(candidate.hwnd)).as_bool() {
            return false;
        }
        GetWindowThreadProcessId(candidate.hwnd, Some(&mut pid));
        let length = GetClassNameW(candidate.hwnd, &mut class);
        length > 0
            && pid == candidate.pid
            && String::from_utf16_lossy(&class[..length as usize]) == candidate.native_class
    }
}

fn inspect_window(
    automation: &IUIAutomation2,
    selectors: &ReadOnlySelectors,
    candidate: &Candidate,
    owner_verified: bool,
    started: Instant,
    mut observation: WindowObservation,
) -> WindowObservation {
    let walker = match unsafe { automation.ControlViewWalker() } {
        Ok(walker) => walker,
        Err(error) => {
            observation.diagnostics.push(os_error("tree_walker", error));
            return observation;
        }
    };
    let tree = NativeInspectionTree {
        automation,
        selectors,
        walker,
        controls: None,
    };
    inspect_tree(&tree, candidate, owner_verified, started, observation)
}

// The same bounded selection/traversal runs against pure in-memory nodes in
// regression tests. The native implementation alone performs COM/Win32 calls.
trait InspectionTree {
    type Element: Clone;
    fn window_is_current(&self, candidate: &Candidate) -> bool;
    fn window_is_open(&self, candidate: &Candidate) -> bool;
    fn root(&self, candidate: &Candidate) -> Result<Option<Self::Element>>;
    fn verify_owner(&self, element: &Self::Element, pid: u32) -> Result<()>;
    fn root_metadata(&self, element: &Self::Element, native_class: &str) -> Vec<Diagnostic>;
    fn classify(&self, element: &Self::Element) -> Result<Option<WindowKind>>;
    fn matches_expected_detached(&self, element: &Self::Element) -> Result<bool>;
    fn same_element(&self, first: &Self::Element, second: &Self::Element) -> Result<bool>;
    fn neighbor(&self, element: &Self::Element, next: bool) -> Result<Option<Self::Element>>;
    fn observe(
        &self,
        element: &Self::Element,
        pid: u32,
        parent_list: Option<usize>,
        out: &mut WindowObservation,
    ) -> Result<Option<usize>>;
}

struct NativeInspectionTree<'a> {
    automation: &'a IUIAutomation2,
    selectors: &'a ReadOnlySelectors,
    walker: IUIAutomationTreeWalker,
    controls: Option<&'a std::cell::RefCell<CollectedControls>>,
}
#[derive(Default)]
struct CollectedControls {
    inputs: Vec<IUIAutomationElement>,
    sends: Vec<IUIAutomationElement>,
}
impl InspectionTree for NativeInspectionTree<'_> {
    type Element = IUIAutomationElement;
    fn window_is_current(&self, candidate: &Candidate) -> bool {
        valid_window(candidate)
    }
    fn window_is_open(&self, candidate: &Candidate) -> bool {
        // WS_VISIBLE is logical visibility, including a shown minimized window.
        // IsIconic alone must not revive a hidden/recycled detached window.
        unsafe { IsWindowVisible(candidate.hwnd) }.as_bool()
    }
    fn root(&self, candidate: &Candidate) -> Result<Option<Self::Element>> {
        let mut raw = std::ptr::null_mut();
        let status = unsafe {
            (self.automation.vtable().base__.ElementFromHandle)(
                self.automation.as_raw(),
                candidate.hwnd,
                &mut raw,
            )
        };
        optional_element(status, raw, "window_root")
    }
    fn verify_owner(&self, element: &Self::Element, pid: u32) -> Result<()> {
        let actual =
            unsafe { element.CurrentProcessId() }.map_err(|e| os_error("element_process", e))?;
        require_element_owner(actual as u32, pid)
    }
    fn classify(&self, element: &Self::Element) -> Result<Option<WindowKind>> {
        self.selectors.window_kind(element)
    }
    fn matches_expected_detached(&self, element: &Self::Element) -> Result<bool> {
        let condition = self.selectors.expected_detached.as_ref().ok_or_else(target_instance_error)?;
        condition_matches_element(element, condition)
    }
    fn same_element(&self, first: &Self::Element, second: &Self::Element) -> Result<bool> {
        unsafe { self.automation.CompareElements(first, second) }.map(|same| same.as_bool())
            .map_err(|e| os_error("target_root_recheck", e))
    }
    fn root_metadata(&self, element: &Self::Element, native_class: &str) -> Vec<Diagnostic> {
        let mut diagnostics = Vec::new();
        let class = unsafe { element.CurrentClassName() }
            .map(|value| value.to_string())
            .map_err(|error| diagnostics.push(os_error("root_class", error)))
            .ok();
        let framework = unsafe { element.CurrentFrameworkId() }
            .map(|value| value.to_string())
            .map_err(|error| diagnostics.push(os_error("root_framework", error)))
            .ok();
        diagnostics.push(anonymous_root_diagnostic(
            native_class,
            class.as_deref(),
            framework.as_deref(),
        ));
        diagnostics
    }
    fn neighbor(&self, element: &Self::Element, next: bool) -> Result<Option<Self::Element>> {
        neighbor(&self.walker, element, next)
    }
    fn observe(
        &self,
        element: &Self::Element,
        pid: u32,
        parent_list: Option<usize>,
        out: &mut WindowObservation,
    ) -> Result<Option<usize>> {
        let before = (out.input_edits, out.send_buttons);
        let observed = observe_element(element, self.selectors, pid, parent_list, out)?;
        // Only the explicitly targeted read-only doctor collects this metadata.
        // Sending/rechecks keep their existing budget and do not acquire a new action.
        if self.controls.is_none()
            && self.selectors.expected_detached.is_some()
            && out.send_buttons > before.1
        {
            out.diagnostics.push(send_action::inspect(element));
        }
        if let Some(controls) = self.controls {
            let mut controls = controls.borrow_mut();
            if out.input_edits > before.0 { controls.inputs.push(element.clone()); }
            if out.send_buttons > before.1 { controls.sends.push(element.clone()); }
        }
        Ok(observed)
    }
}

fn has_filehelper_caption(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;
    // One extra code unit beyond the terminator prevents a longer caption
    // starting with the expected name from matching after truncation.
    let expected: Vec<_> = "文件传输助手".encode_utf16().collect();
    let mut buffer = vec![0u16; expected.len() + 2];
    let length = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    length as usize == expected.len() && buffer[..expected.len()] == expected[..]
}

fn public_children(client: &UiaClient, tree: &NativeInspectionTree<'_>, window: &Candidate, target: &DoctorTarget) -> Result<Diagnostic> {
    use windows::Win32::UI::WindowsAndMessaging::OBJID_CLIENT;
    let root = tree.root(window)?.ok_or_else(|| root_diagnostic("WX_UIA_ROOT_MISSING", "无窗口根"))?;
    tree.verify_owner(&root, window.pid)?;
    let raw = unsafe { client.automation.RawViewWalker() }.map_err(|e| os_error("raw_view", e))?;
    let child_state = |walker: &IUIAutomationTreeWalker| -> String {
        match neighbor(walker, &root, false) {
            Ok(Some(_)) => "present".into(),
            Ok(None) => "none".into(),
            Err(diagnostic) => diagnostic.code,
        }
    };
    let raw_child = child_state(&raw);
    let control_child = child_state(&tree.walker);
    let mut pointer = std::ptr::null_mut();
    let status = unsafe { AccessibleObjectFromWindow(window.hwnd, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut pointer) };
    let accessible = (!pointer.is_null()).then(|| unsafe { IAccessible::from_raw(pointer) });
    let msaa = match (status, accessible) {
        (Ok(()), Some(client)) => match unsafe { client.accChildCount() } {
            Ok(count) => count.to_string(),
            Err(e) => format!("unknown({:#x})", e.code().0),
        },
        (Err(e), _) => format!("unknown({:#x})", e.code().0),
        _ => "no_object".into(),
    };
    if !valid_window(window) { return Err(stale_window()); }
    let caption_match = (target.expected_talker == "filehelper").then(|| has_filehelper_caption(window.hwnd));
    Ok(Diagnostic::new("WX_PUBLIC_CHILDREN", "windows", "public_children",
        format!("HWND={}；文件传输助手标题匹配={caption_match:?}；UIA Raw 首个子控件={raw_child}；Control 首个子控件={control_child}；MSAA 客户区子对象数={msaa}", window.hwnd.0 as usize),
        "仅检查公开对象结构；未知和无子对象分开记录"))
}

fn visit_node(out: &mut WindowObservation, started: Instant) -> Result<()> {
    if out.nodes_visited >= MAX_NODES || started.elapsed() >= INSPECTION_BUDGET {
        return Err(partial("控件检查达到节点或时间上限；未推断列表或历史边界"));
    }
    out.nodes_visited += 1;
    Ok(())
}

fn root_diagnostic(code: &str, message: &str) -> Diagnostic {
    Diagnostic::new(
        code,
        "windows",
        "root_classification",
        message,
        "只检查 HWND 根及直接子节点的固定类条件；不读取名称/账号，不恢复窗口或热改进程",
    )
}

fn resolve_uia_root<T: InspectionTree>(
    tree: &T,
    candidate: &Candidate,
    started: Instant,
    out: &mut WindowObservation,
) -> Result<(T::Element, WindowKind, usize)> {
    if started.elapsed() >= INSPECTION_BUDGET {
        return Err(partial("达到时间预算，未获取 UIA 根"));
    }
    let root = tree.root(candidate)?.ok_or_else(|| {
        root_diagnostic(
            "WX_UIA_ROOT_MISSING",
            "UIA 未返回该 HWND 的根元素；不代表客户端不存在或未登录",
        )
    })?;
    visit_node(out, started)?;
    tree.verify_owner(&root, candidate.pid)?;
    out.diagnostics
        .extend(tree.root_metadata(&root, &candidate.native_class));
    if let Some(kind) = tree.classify(&root)? {
        return Ok((root, kind, 0));
    }
    // Upstream accessibility._mmui_present checks the HWND root and its direct
    // children. Do not recursively hunt through arbitrary unknown UIA structure.
    let mut child = tree.neighbor(&root, false)?;
    let mut selected = None;
    while let Some(element) = child {
        visit_node(out, started)?;
        tree.verify_owner(&element, candidate.pid)?;
        if let Some(kind) = tree.classify(&element)? {
            if selected.is_some() {
                return Err(root_diagnostic(
                    "WX_UIA_ROOT_AMBIGUOUS",
                    "HWND 的直接子节点存在多个已研究 UIA 根，未选择或遍历任一业务子树",
                ));
            }
            selected = Some((element.clone(), kind, 1));
        }
        if started.elapsed() >= INSPECTION_BUDGET {
            return Err(partial("UIA 根分类达到时间预算，尚未完成直接子节点检查"));
        }
        child = tree.neighbor(&element, true)?;
    }
    selected.ok_or_else(|| {
        root_diagnostic(
            "WX_UIA_ROOT_UNSUPPORTED",
            "HWND 的 UIA 根及直接子节点未命中已研究 mmui 类；只完成匿名根分类，未遍历业务子树",
        )
    })
}

#[derive(Default)]
struct DetachedSummary {
    detached_roots: usize,
    matching_roots: usize,
    ambiguous: bool,
    complete: bool,
    matched: bool,
}
impl DetachedSummary {
    fn send_error(&self) -> Option<Diagnostic> {
        let code = if self.ambiguous {
            "WX_SEND_TARGET_AMBIGUOUS"
        } else if !self.complete {
            "WX_SEND_TARGET_INSPECTION_INCOMPLETE"
        } else if self.detached_roots == 0 {
            "WX_SEND_DETACHED_ABSENT"
        } else if self.matching_roots == 0 {
            "WX_SEND_TARGET_MISMATCH"
        } else if !self.matched {
            "WX_SEND_TARGET_NOT_UNIQUE"
        } else {
            return None;
        };
        Some(super::sender::diagnostic(code))
    }
    fn diagnostic(&self) -> Diagnostic {
        let code = if self.ambiguous { "WX_UIA_DETACHED_EXPECTATION_AMBIGUOUS" }
            else if !self.complete { "WX_UIA_DETACHED_EXPECTATION_INCOMPLETE" }
            else { "WX_UIA_DETACHED_EXPECTATION" };
        Diagnostic::new(code, "windows", "detached_expectation",
            format!("实例前后核验=true；独立业务根数={}；前置精确匹配数={}；歧义={}；检查完整={}；最终匹配={}。只比对显式测试期望，未认证账号、会话或发送能力",
                self.detached_roots, self.matching_roots, self.ambiguous, self.complete, self.matched),
            "不取回未知AutomationId或名称；失效、歧义和不完整均不确认匹配")
    }
}

#[cfg(test)]
fn inspect_detached_expectation<T: InspectionTree>(
    tree: &T,
    windows: Vec<(Candidate, WindowObservation)>,
    started: Instant,
    discovery_complete: bool,
) -> (Vec<WindowObservation>, DetachedSummary) {
    let (observations, summary, _) = inspect_detached_target(tree, windows, started, discovery_complete);
    (observations, summary)
}

fn inspect_detached_target<T: InspectionTree>(
    tree: &T,
    windows: Vec<(Candidate, WindowObservation)>,
    started: Instant,
    discovery_complete: bool,
) -> (Vec<WindowObservation>, DetachedSummary, Option<(Candidate, T::Element)>) {
    let mut summary = DetachedSummary { complete: discovery_complete, ..Default::default() };
    let mut observations = Vec::new();
    let mut selected = None;
    let mut resolved = None;
    for (candidate, mut out) in windows {
        if !tree.window_is_current(&candidate) {
            out.diagnostics.push(stale_window());
            summary.complete = false;
            observations.push(out);
            continue;
        }
        if !tree.window_is_open(&candidate) {
            out.diagnostics.push(detached_not_open());
            observations.push(out);
            continue;
        }
        match resolve_uia_root(tree, &candidate, started, &mut out) {
            Ok((root, kind, depth)) => {
                out.kind = kind;
                if kind == WindowKind::DetachedChat {
                    summary.detached_roots += 1;
                    match tree.matches_expected_detached(&root) {
                        Ok(true) => {
                            summary.matching_roots += 1;
                            selected = Some((observations.len(), candidate, root, depth));
                        }
                        Ok(false) => {}
                        Err(error) => { summary.complete = false; out.diagnostics.push(error); }
                    }
                }
            }
            Err(error) => {
                if error.code == "WX_UIA_ROOT_AMBIGUOUS" { summary.ambiguous = true; }
                if error.code != "WX_UIA_ROOT_UNSUPPORTED" { summary.complete = false; }
                out.diagnostics.push(error);
            }
        }
        observations.push(out);
    }
    summary.ambiguous |= summary.matching_roots > 1;
    if summary.complete && !summary.ambiguous && summary.matching_roots == 1 {
        let (index, candidate, root, depth) = selected.expect("one matching root was recorded");
        let out = observations[index].clone();
        observations[index] = inspect_resolved_tree(tree, &candidate, started, out, root.clone(), WindowKind::DetachedChat, depth);
        let out = &mut observations[index];
        let recheck = (|| -> Result<()> {
            if !out.traversal_finished || !tree.window_is_current(&candidate) { return Err(stale_window()); }
            if !tree.window_is_open(&candidate) { return Err(detached_not_open()); }
            tree.verify_owner(&root, candidate.pid)?;
            let mut post = out.clone();
            let resolved = resolve_uia_root(tree, &candidate, started, &mut post);
            out.nodes_visited = post.nodes_visited;
            let (fresh, kind, _) = resolved?;
            if kind != WindowKind::DetachedChat || !tree.same_element(&root, &fresh)?
                || !tree.matches_expected_detached(&fresh)? || !tree.window_is_current(&candidate)
            { return Err(stale_window()); }
            if !tree.window_is_open(&candidate) { return Err(detached_not_open()); }
            Ok(())
        })();
        match recheck {
            Ok(()) => { summary.matched = true; resolved = Some((candidate, root)); }
            Err(error) => { summary.complete = false; out.diagnostics.push(error); }
        }
    }
    (observations, summary, resolved)
}

fn inspect_tree<T: InspectionTree>(
    tree: &T,
    candidate: &Candidate,
    owner_verified: bool,
    started: Instant,
    mut observation: WindowObservation,
) -> WindowObservation {
    // Native class intentionally has no role in eligibility or UIA classification.
    if !owner_verified {
        observation.diagnostics.push(anonymous_window_diagnostic(
            candidate,
            "WX_UIA_WINDOW_OWNER_UNVERIFIED",
        ));
        return observation;
    }
    if !tree.window_is_current(candidate) {
        observation.diagnostics.push(stale_window());
        return observation;
    }
    let (root, kind, root_depth) =
        match resolve_uia_root(tree, candidate, started, &mut observation) {
            Ok(root) => root,
            Err(error) => {
                observation.diagnostics.push(error);
                return observation;
            }
        };
    inspect_resolved_tree(tree, candidate, started, observation, root, kind, root_depth)
}

fn inspect_resolved_tree<T: InspectionTree>(
    tree: &T,
    candidate: &Candidate,
    started: Instant,
    mut observation: WindowObservation,
    root: T::Element,
    kind: WindowKind,
    root_depth: usize,
) -> WindowObservation {
    observation.kind = kind;
    observation.traversal_finished = true;
    // Queue only a node's first child and next sibling to bound allocations even if
    // the provider exposes an enormous list. Depth and node budgets also stop cycles.
    let mut queue = VecDeque::from([(root, root_depth, None)]);
    while let Some((element, depth, parent_list)) = queue.pop_front() {
        // Root classification already counted this root. Descendants share the
        // same node/time budget, rather than receiving a fresh traversal budget.
        let budget = if depth == root_depth {
            if started.elapsed() >= INSPECTION_BUDGET {
                Err(partial("根分类后达到时间预算"))
            } else {
                Ok(())
            }
        } else {
            visit_node(&mut observation, started)
        };
        if let Err(error) = budget {
            observation.traversal_finished = false;
            observation.diagnostics.push(error);
            break;
        }
        let descendant_list =
            match tree.observe(&element, candidate.pid, parent_list, &mut observation) {
                Ok(list) => list,
                Err(error) => {
                    observation.traversal_finished = false;
                    observation.diagnostics.push(error);
                    // Do not chase a stale node or continue in a possibly foreign subtree.
                    break;
                }
            };
        if depth > root_depth {
            match tree.neighbor(&element, true) {
                Ok(Some(sibling)) => queue.push_back((sibling, depth, parent_list)),
                Ok(None) => {}
                Err(error) => {
                    observation.traversal_finished = false;
                    observation.diagnostics.push(error);
                    break;
                }
            }
        }
        if depth >= MAX_DEPTH {
            observation.traversal_finished = false;
            observation
                .diagnostics
                .push(partial("控件检查达到深度上限"));
            // Stop once, rather than adding one diagnostic for every deep sibling.
            break;
        }
        match tree.neighbor(&element, false) {
            Ok(Some(child)) => queue.push_back((child, depth + 1, descendant_list)),
            Ok(None) => {}
            Err(error) => {
                observation.traversal_finished = false;
                observation.diagnostics.push(error);
                break;
            }
        }
    }
    if !tree.window_is_current(candidate) {
        observation.traversal_finished = false;
        observation.diagnostics.push(stale_window());
    }
    if observation.lists.is_empty() && observation.kind != WindowKind::Login {
        observation.diagnostics.push(Diagnostic::new(
            "WX_UIA_BUSINESS_TREE_MISSING",
            "windows",
            "inspect_tree",
            "未观察到业务列表；这不表示没有好友或消息",
            "联合测试核对 UI 树可见性；不会自动开启讲述人或恢复窗口",
        ));
    }
    observation
}

fn require_element_owner(actual: u32, pid: u32) -> Result<()> {
    if actual == pid {
        return Ok(());
    }
    Err(Diagnostic::new(
        "WX_UIA_ELEMENT_PROCESS_CHANGED",
        "windows",
        "inspect_tree",
        "控件不属于已验证的窗口进程，已停止该窗口检查",
        "重新运行获授权的只读检查，不复用旧控件",
    ))
}

fn observe_element(
    element: &IUIAutomationElement,
    selectors: &ReadOnlySelectors,
    pid: u32,
    parent_list: Option<usize>,
    out: &mut WindowObservation,
) -> Result<Option<usize>> {
    let element_pid =
        unsafe { element.CurrentProcessId() }.map_err(|e| os_error("element_process", e))?;
    require_element_owner(element_pid as u32, pid)?;
    let control =
        unsafe { element.CurrentControlType() }.map_err(|e| os_error("element_type", e))?;
    if control == UIA_ListControlTypeId {
        let index = out.lists.len();
        out.lists.push(ListObservation {
            role: selectors.list_role(element)?,
            realized_items: 0,
            items_with_automation_id: 0,
            item_container: pattern(element, UIA_IsItemContainerPatternAvailablePropertyId)?,
            scroll: pattern(element, UIA_IsScrollPatternAvailablePropertyId)?,
        });
        return Ok(Some(index));
    }
    if control == UIA_ListItemControlTypeId {
        if let Some(index) = parent_list {
            out.lists[index].realized_items += 1;
            if condition_matches_element(element, &selectors.item_has_id)? {
                out.lists[index].items_with_automation_id += 1;
            }
        }
        // Item names may contain private conversation/message text; never read them.
    } else if control == UIA_EditControlTypeId {
        observe_control_candidate(
            control,
            out,
            || condition_matches_element(element, &selectors.input),
            || pattern(element, UIA_IsValuePatternAvailablePropertyId),
        )?;
    } else if control == UIA_ButtonControlTypeId {
        observe_control_candidate(
            control,
            out,
            || condition_matches_element(element, &selectors.send),
            || pattern(element, UIA_IsInvokePatternAvailablePropertyId),
        )?;
    }
    Ok(parent_list)
}

fn observe_control_candidate(
    control: UIA_CONTROLTYPE_ID,
    out: &mut WindowObservation,
    matches: impl FnOnce() -> Result<bool>,
    availability: impl FnOnce() -> Result<PatternAvailability>,
) -> Result<()> {
    let (total, candidates, present, unknown) = if control == UIA_EditControlTypeId {
        (
            &mut out.edit_nodes,
            &mut out.input_edits,
            &mut out.inputs_with_value_pattern,
            &mut out.inputs_with_unknown_value_pattern,
        )
    } else if control == UIA_ButtonControlTypeId {
        (
            &mut out.button_nodes,
            &mut out.send_buttons,
            &mut out.sends_with_invoke_pattern,
            &mut out.sends_with_unknown_invoke_pattern,
        )
    } else {
        return Ok(());
    };
    // Reuse the already-read ControlType; matching and pattern queries stay lazy.
    *total += 1;
    if matches()? {
        *candidates += 1;
        match availability()? {
            PatternAvailability::Present => *present += 1,
            PatternAvailability::Unknown => *unknown += 1,
            PatternAvailability::Absent => {}
        }
    }
    Ok(())
}

fn pattern(
    element: &IUIAutomationElement,
    property: UIA_PROPERTY_ID,
) -> Result<PatternAvailability> {
    let value = unsafe { element.GetCurrentPropertyValue(property) }
        .map_err(|e| os_error("pattern_availability", e))?;
    Ok(boolean_availability(&value))
}

fn boolean_availability(value: &VARIANT) -> PatternAvailability {
    // TryFrom<VARIANT> coerces non-booleans through VariantToBoolean. A missing or
    // reserved UIA property must remain unknown, not become a false capability.
    unsafe {
        if value.Anonymous.Anonymous.vt != VT_BOOL {
            return PatternAvailability::Unknown;
        }
        match value.Anonymous.Anonymous.Anonymous.boolVal.0 {
            -1 => PatternAvailability::Present,
            0 => PatternAvailability::Absent,
            _ => PatternAvailability::Unknown,
        }
    }
}

fn neighbor(
    walker: &IUIAutomationTreeWalker,
    element: &IUIAutomationElement,
    next: bool,
) -> Result<Option<IUIAutomationElement>> {
    let mut raw = std::ptr::null_mut();
    // Preserve S_OK/null (no child/sibling) separately from a genuine E_POINTER or
    // stale-element HRESULT. The ergonomic binding conflates those two cases.
    let status = unsafe {
        let method = if next {
            walker.vtable().GetNextSiblingElement
        } else {
            walker.vtable().GetFirstChildElement
        };
        method(walker.as_raw(), element.as_raw(), &mut raw)
    };
    optional_element(status, raw, "tree_navigation")
}

fn optional_element(
    status: HRESULT,
    raw: *mut std::ffi::c_void,
    stage: &str,
) -> Result<Option<IUIAutomationElement>> {
    // Adopt before checking HRESULT so even an error with a non-null interface
    // releases it. S_OK/null remains absence; E_POINTER/access errors do not.
    let element = if raw.is_null() {
        None
    } else {
        Some(unsafe { IUIAutomationElement::from_raw(raw) })
    };
    status.ok().map_err(|e| os_error(stage, e))?;
    Ok(element)
}

fn partial(message: &str) -> Diagnostic {
    Diagnostic::new(
        "WX_UIA_INSPECTION_PARTIAL",
        "windows",
        "inspect_tree",
        message,
        "检查仅提供当前结构证据，不能用于宣布历史完整",
    )
}
fn stale_window() -> Diagnostic {
    Diagnostic::new(
        "WX_UIA_WINDOW_CHANGED",
        "windows",
        "window_lifecycle",
        "窗口在检查过程中关闭、替换或改变进程归属",
        "丢弃旧窗口引用后重新进行获授权的检查",
    )
}
fn detached_not_open() -> Diagnostic {
    Diagnostic::new("WX_UIA_DETACHED_NOT_OPEN", "windows", "window_lifecycle",
        "独立会话窗已隐藏或收回，未继续使用保留的窗口对象",
        "重新打开独立窗后核对；不恢复窗口、不转向主窗、不重发")
}
fn os_error(stage: &str, error: Error) -> Diagnostic {
    let HRESULT(code) = error.code();
    let stable = match code as u32 {
        0x80040201 => "WX_UIA_ELEMENT_UNAVAILABLE",
        0x80131505 => "WX_UIA_PROVIDER_TIMEOUT",
        0x80010106 => "WX_COM_APARTMENT_CONFLICT",
        0x80070005 => "WX_UIA_ACCESS_DENIED",
        _ => "WX_UIA_NATIVE_ERROR",
    };
    // HRESULT only: OS/provider error messages can contain private values or paths.
    Diagnostic::new(
        stable,
        "windows",
        stage,
        format!("Windows/UIA 调用失败，HRESULT=0x{:08X}", code as u32),
        "核对阶段、客户端可访问性及线程条件；不恢复窗口、不提升权限、不自动重试发送",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn process_identity_is_exact_and_keeps_all_known_executables_without_ancestry_expansion() {
        assert_eq!(executable_kind("WECHAT.EXE"), Some(ExecutableKind::WeChat));
        assert_eq!(executable_kind("Weixin.exe"), Some(ExecutableKind::Weixin));
        for other in ["WeChat.exe.fake", "WeChatAppEx.exe", "prefix-Weixin.exe"] {
            assert_eq!(executable_kind(other), None);
        }
        let selected = select_processes(&[
            ProcessHint {
                pid: 10,
                kind: Some(ExecutableKind::WeChat),
            },
            ProcessHint {
                pid: 11,
                kind: Some(ExecutableKind::Weixin),
            },
            ProcessHint {
                pid: 12,
                kind: None,
            },
            ProcessHint {
                pid: 13,
                kind: None,
            },
            ProcessHint {
                pid: 20,
                kind: None,
            },
            ProcessHint {
                pid: 21,
                kind: None,
            },
        ]);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[&11].kind, ExecutableKind::Weixin);
        assert!(!selected[&11].verified); // snapshot names do not verify image identity
        assert!(!selected.contains_key(&12));
        assert!(!selected.contains_key(&13));
        assert!(!selected.contains_key(&20));
    }

    #[test]
    fn missing_candidates_rule_changes_and_access_errors_remain_distinct() {
        let codes = |processes, windows, failures, complete| {
            discovery_diagnostics(processes, windows, failures, complete)
                .into_iter()
                .map(|d| d.code)
                .collect::<Vec<_>>()
        };
        assert_eq!(codes(0, 0, 0, true), ["WX_UIA_PROCESS_NOT_OBSERVED"]);
        assert_eq!(codes(2, 0, 0, true), ["WX_UIA_NO_ENUMERABLE_WINDOWS"]);
        assert_eq!(codes(1, 1, 1, true), ["WX_UIA_PROCESS_QUERY_INCOMPLETE"]);
        assert_eq!(codes(0, 0, 0, false), ["WX_UIA_INSPECTION_PARTIAL"]);
        for value in [0, 1] {
            let outcome = enumeration::classify(
                enumeration::RawResult {
                    returned: BOOL(value),
                    last_error: 0,
                },
                EnumerationProgress::default(),
            );
            assert_eq!(
                codes(5, 0, 0, outcome.complete()),
                if value == 0 {
                    vec!["WX_UIA_INSPECTION_PARTIAL"]
                } else {
                    vec!["WX_UIA_NO_ENUMERABLE_WINDOWS"]
                }
            );
        }
        let access = os_error(
            "verify_process",
            Error::from_hresult(HRESULT(0x80070005u32 as i32)),
        );
        assert_eq!(access.code, "WX_UIA_ACCESS_DENIED");
        assert_eq!(access.stage, "verify_process");
    }

    #[test]
    fn later_visible_and_minimized_windows_replace_early_auxiliary_windows() {
        let mut windows = Vec::new();
        let mut omitted = 0;
        let make = |id: usize, verified, visible, minimized| Candidate {
            hwnd: HWND(id as *mut _),
            priority: window_priority(verified, visible, minimized),
            ..candidate()
        };
        // Even visible, unverified owners cannot displace verified hidden ones.
        for id in 1..=64 {
            omitted += usize::from(retain_candidate(&mut windows, make(id, false, true, false)));
        }
        for id in 65..=128 {
            omitted += usize::from(retain_candidate(&mut windows, make(id, true, false, false)));
        }
        assert!(windows.iter().all(|w| w.priority == (true, false)));
        // A minimized window remains high priority even without WS_VISIBLE.
        for (id, visible, minimized) in [(1000, true, false), (1001, false, true)] {
            omitted += usize::from(retain_candidate(
                &mut windows,
                make(id, true, visible, minimized),
            ));
        }
        assert_eq!(windows.len(), MAX_WINDOWS);
        assert_eq!(omitted, 130 - MAX_WINDOWS);
        assert_eq!(windows[0].hwnd.0 as usize, 1000);
        assert_eq!(windows[1].hwnd.0 as usize, 1001);
        // Continue through the production root selector with a pure provider.
        // No synthetic HWND is passed to Windows; visibility did not assert class.
        for (candidate, class, kind) in [
            (&windows[0], "mmui::MainWindow", WindowKind::Main),
            (
                &windows[1],
                "mmui::ChatSingleWindow",
                WindowKind::DetachedChat,
            ),
        ] {
            let tree = PureTree::new(vec![node(class)]);
            let out = inspect_tree(&tree, candidate, true, Instant::now(), observation());
            assert_eq!(out.kind, kind);
            assert!(out.traversal_finished);
        }
        assert_eq!(
            selection_diagnostic(&windows, omitted).unwrap().code,
            "WX_UIA_WINDOW_SELECTION_PARTIAL"
        );
    }

    #[test]
    fn equal_priority_overflow_and_enumeration_limits_remain_explicit() {
        let mut windows = Vec::new();
        let mut omitted = 0;
        for id in 1..=MAX_WINDOWS + 2 {
            omitted += usize::from(retain_candidate(
                &mut windows,
                Candidate {
                    hwnd: HWND(id as *mut _),
                    ..candidate()
                },
            ));
        }
        assert_eq!(windows.len(), MAX_WINDOWS);
        assert_eq!(omitted, 2);
        assert_eq!(windows[0].hwnd.0 as usize, 1);
        assert_eq!(windows.last().unwrap().hwnd.0 as usize, MAX_WINDOWS);
        assert!(selection_diagnostic(&windows, 0).is_none());
        let diagnostic = selection_diagnostic(&windows, omitted).unwrap();
        assert!(diagnostic.message.contains("omitted=2"));
        let discovery = discovery_diagnostics(5, MAX_WINDOWS + 2, 0, omitted == 0);
        assert_eq!(discovery[0].code, "WX_UIA_INSPECTION_PARTIAL");
        assert_eq!(
            enumeration_limit(MAX_ENUMERATED_WINDOWS, Duration::ZERO),
            None
        );
        assert_eq!(
            enumeration_limit(MAX_ENUMERATED_WINDOWS + 1, Duration::ZERO),
            Some(StopReason::CallbackLimit)
        );
        assert_eq!(
            enumeration_limit(1, INSPECTION_BUDGET - Duration::from_nanos(1)),
            None
        );
        assert_eq!(
            enumeration_limit(1, INSPECTION_BUDGET),
            Some(StopReason::TimeBudget)
        );
    }

    // Pure provider stand-in: only the real classification/traversal algorithm is
    // reused. No COM apartment, process query, HWND lookup or UI access occurs.
    #[derive(Clone)]
    struct Node {
        pid: u32,
        class: &'static str,
        child: Option<usize>,
        next: Option<usize>,
        list: bool,
        control: UIA_CONTROLTYPE_ID,
        candidate: bool,
        availability: PatternAvailability,
        expected_root: bool,
    }
    fn node(class: &'static str) -> Node {
        Node {
            pid: 123,
            class,
            child: None,
            next: None,
            list: false,
            control: UIA_CustomControlTypeId,
            candidate: false,
            availability: PatternAvailability::Absent,
            expected_root: false,
        }
    }
    struct PureTree {
        nodes: Vec<Node>,
        root: Option<usize>,
        current: bool,
        open: bool,
        hidden_after_observe: bool,
        calls: std::cell::RefCell<Vec<(&'static str, usize)>>,
        error: Option<(&'static str, usize, HRESULT)>,
        root_after_observe: Option<usize>,
        stale_after_observe: bool,
        window_roots: BTreeMap<usize, usize>,
    }
    impl PureTree {
        fn new(nodes: Vec<Node>) -> Self {
            Self {
                root: if nodes.is_empty() { None } else { Some(0) },
                nodes,
                current: true,
                open: true,
                hidden_after_observe: false,
                calls: Default::default(),
                error: None,
                root_after_observe: None,
                stale_after_observe: false,
                window_roots: BTreeMap::new(),
            }
        }
        fn call(&self, stage: &'static str, index: usize) -> Result<()> {
            self.calls.borrow_mut().push((stage, index));
            if let Some((failed, node, code)) = self.error {
                if stage == failed && index == node {
                    return Err(os_error(stage, Error::from_hresult(code)));
                }
            }
            Ok(())
        }
        fn inspected(&self) -> Vec<usize> {
            self.calls
                .borrow()
                .iter()
                .filter_map(|(stage, i)| (*stage == "observe").then_some(*i))
                .collect()
        }
    }
    impl InspectionTree for PureTree {
        type Element = usize;
        fn window_is_current(&self, _: &Candidate) -> bool {
            self.current && !(self.stale_after_observe && !self.inspected().is_empty())
        }
        fn window_is_open(&self, _: &Candidate) -> bool {
            self.open && !(self.hidden_after_observe && !self.inspected().is_empty())
        }
        fn root(&self, candidate: &Candidate) -> Result<Option<usize>> {
            self.call("window_root", 0)?;
            let root = self.window_roots.get(&(candidate.hwnd.0 as usize)).copied().or(self.root);
            Ok(if self.inspected().is_empty() { root } else { self.root_after_observe.or(root) })
        }
        fn verify_owner(&self, element: &usize, pid: u32) -> Result<()> {
            self.call("element_process", *element)?;
            require_element_owner(self.nodes[*element].pid, pid)
        }
        fn classify(&self, element: &usize) -> Result<Option<WindowKind>> {
            self.call("fixed_selector_match", *element)?;
            Ok(UIA_WINDOW_CLASSES
                .iter()
                .find(|(class, _)| *class == self.nodes[*element].class)
                .map(|(_, kind)| *kind))
        }
        fn matches_expected_detached(&self, element: &usize) -> Result<bool> {
            self.call("expected_detached_match", *element)?;
            Ok(self.nodes[*element].expected_root)
        }
        fn same_element(&self, first: &usize, second: &usize) -> Result<bool> {
            self.call("target_root_recheck", *second)?;
            Ok(first == second)
        }
        fn root_metadata(&self, element: &usize, native_class: &str) -> Vec<Diagnostic> {
            self.calls.borrow_mut().push(("root_metadata", *element));
            vec![anonymous_root_diagnostic(
                native_class,
                Some(self.nodes[*element].class),
                None,
            )]
        }
        fn neighbor(&self, element: &usize, next: bool) -> Result<Option<usize>> {
            self.call("tree_navigation", *element)?;
            Ok(if next {
                self.nodes[*element].next
            } else {
                self.nodes[*element].child
            })
        }
        fn observe(
            &self,
            element: &usize,
            pid: u32,
            parent_list: Option<usize>,
            out: &mut WindowObservation,
        ) -> Result<Option<usize>> {
            self.verify_owner(element, pid)?;
            self.call("observe", *element)?;
            let n = &self.nodes[*element];
            observe_control_candidate(
                n.control,
                out,
                || {
                    self.call("candidate_selector_match", *element)?;
                    Ok(n.candidate)
                },
                || {
                    self.call("candidate_pattern", *element)?;
                    Ok(n.availability)
                },
            )?;
            if self.nodes[*element].list {
                out.lists.push(ListObservation {
                    role: ListRole::Other,
                    realized_items: 0,
                    items_with_automation_id: 0,
                    item_container: PatternAvailability::Absent,
                    scroll: PatternAvailability::Absent,
                });
            }
            Ok(parent_list)
        }
    }
    fn candidate() -> Candidate {
        Candidate {
            hwnd: HWND::default(),
            pid: 123,
            native_class: "unrecognized-native-sentinel".into(),
            priority: (true, true),
        }
    }
    fn observation() -> WindowObservation {
        WindowObservation {
            kind: WindowKind::Unknown,
            process_id: 123,
            client_version: None,
            minimized: true,
            nodes_visited: 0,
            traversal_finished: false,
            lists: Vec::new(),
            edit_nodes: 0,
            button_nodes: 0,
            input_edits: 0,
            inputs_with_value_pattern: 0,
            inputs_with_unknown_value_pattern: 0,
            send_buttons: 0,
            sends_with_invoke_pattern: 0,
            sends_with_unknown_invoke_pattern: 0,
            diagnostics: Vec::new(),
        }
    }
    fn check(tree: &PureTree) -> WindowObservation {
        inspect_tree(tree, &candidate(), true, Instant::now(), observation())
    }
    fn has_code(out: &WindowObservation, code: &str) -> bool {
        out.diagnostics.iter().any(|d| d.code == code)
    }

    #[test]
    fn detached_expectation_rejects_wrong_ambiguous_and_replaced_roots() {
        let mut chat = node("mmui::ChatSingleWindow");
        chat.expected_root = true;
        chat.child = Some(1);
        let mut input = node("synthetic-input");
        input.control = UIA_EditControlTypeId;
        input.candidate = true;
        input.availability = PatternAvailability::Present;
        let tree = PureTree::new(vec![chat, input]);
        let run = |tree: &PureTree, count: usize| {
            inspect_detached_expectation(tree, (0..count).map(|_| (candidate(), observation())).collect(), Instant::now(), true)
        };
        let (out, summary) = run(&tree, 1);
        assert!(summary.matched && summary.complete && !summary.ambiguous);
        assert!(summary.send_error().is_none());
        assert_eq!((summary.detached_roots, summary.matching_roots), (1, 1));
        assert_eq!(out[0].input_edits, 1);

        let mut other = node("mmui::ChatSingleWindow");
        other.expected_root = false;
        let mut tree = PureTree::new(vec![tree.nodes[0].clone(), tree.nodes[1].clone(), other]);
        tree.window_roots.insert(0, 0);
        tree.window_roots.insert(1, 2);
        let mut second = candidate();
        second.hwnd = HWND(1usize as *mut std::ffi::c_void);
        let (_, summary) = inspect_detached_expectation(&tree,
            vec![(candidate(), observation()), (second, observation())], Instant::now(), true);
        assert!(summary.matched && !summary.ambiguous);
        assert_eq!((summary.detached_roots, summary.matching_roots), (2, 1));

        let mut nodes = tree.nodes.clone();
        nodes[0].expected_root = false;
        let wrong = PureTree::new(nodes);
        let (_, summary) = run(&wrong, 1);
        assert!(!summary.matched);
        assert_eq!((summary.detached_roots, summary.matching_roots), (1, 0));
        assert_eq!(summary.send_error().unwrap().code, "WX_SEND_TARGET_MISMATCH");
        assert!(wrong.inspected().is_empty());

        let tree = PureTree::new(tree.nodes.clone());
        let (_, summary) = run(&tree, 2);
        assert!(!summary.matched && summary.ambiguous);
        assert_eq!(summary.matching_roots, 2);
        assert_eq!(summary.send_error().unwrap().code, "WX_SEND_TARGET_AMBIGUOUS");
        assert!(tree.inspected().is_empty());

        let mut shell = node("unknown-wrapper");
        shell.child = Some(1);
        let mut first = node("mmui::ChatSingleWindow");
        first.next = Some(2);
        let tree = PureTree::new(vec![shell, first, node("mmui::ChatSingleWindow")]);
        let (_, summary) = run(&tree, 1);
        assert!(!summary.matched && summary.ambiguous && !summary.complete);

        for mode in ["foreign", "stale", "replaced", "main", "hidden", "hidden_after"] {
            let mut chat = node("mmui::ChatSingleWindow");
            chat.expected_root = true;
            chat.child = Some(1);
            let mut other = node("mmui::ChatSingleWindow");
            other.expected_root = true;
            let mut tree = PureTree::new(vec![chat, node("synthetic-child"), other]);
            match mode {
                "foreign" => tree.nodes[0].pid = 999,
                "stale" => tree.stale_after_observe = true,
                "replaced" => tree.root_after_observe = Some(2),
                "main" => tree.nodes[0].class = "mmui::MainWindow",
                "hidden" => tree.open = false,
                "hidden_after" => tree.hidden_after_observe = true,
                _ => unreachable!(),
            }
            let (_, summary) = run(&tree, 1);
            assert!(!summary.matched, "{mode}");
            assert_eq!(summary.send_error().unwrap().code,
                if ["main", "hidden"].contains(&mode) { "WX_SEND_DETACHED_ABSENT" }
                else { "WX_SEND_TARGET_INSPECTION_INCOMPLETE" }, "{mode}");
        }
    }

    #[test]
    fn requested_instance_and_expectation_are_not_account_authority() {
        let target = DoctorTarget { process_id: 123, creation_filetime: 456, expected_talker: "private-talker-sentinel".into() };
        require_requested_instance(&target, 123, 456, true).unwrap();
        for (pid, created, active) in [(999, 456, true), (123, 457, true), (123, 456, false)] {
            assert_eq!(require_requested_instance(&target, pid, created, active).unwrap_err().code, "WX_UIA_TARGET_INSTANCE_MISMATCH");
        }
        assert_eq!(target.expected_root_id(), "ChatSingleWindowprivate-talker-sentinel");
        let summary = DetachedSummary { detached_roots: 1, matching_roots: 1, complete: true, matched: true, ..Default::default() };
        let json = serde_json::to_string(&summary.diagnostic()).unwrap();
        assert!(!json.contains("private-talker-sentinel"));
        assert!(!json.contains("ChatSingleWindowprivate"));
        assert!(json.contains("未认证账号"));
    }

    #[test]
    fn detached_final_recheck_cannot_reset_the_node_budget() {
        let mut nodes = vec![node("synthetic-child"); MAX_NODES];
        nodes[0].class = "mmui::ChatSingleWindow";
        nodes[0].expected_root = true;
        nodes[0].child = Some(1);
        for (index, n) in nodes.iter_mut().enumerate().skip(1).take(MAX_NODES - 2) {
            n.next = Some(index + 1);
        }
        let tree = PureTree::new(nodes);
        let (out, summary) = inspect_detached_expectation(&tree,
            vec![(candidate(), observation())], Instant::now(), true);
        assert!(!summary.matched && !summary.complete);
        assert_eq!(out[0].nodes_visited, MAX_NODES);
        assert!(has_code(&out[0], "WX_UIA_INSPECTION_PARTIAL"));
    }

    #[test]
    fn observed_controls_are_distinct_from_chat_candidates_and_patterns() {
        let mut main = node("mmui::MainWindow");
        main.child = Some(1);
        let mut search = node("synthetic-search-edit");
        search.control = UIA_EditControlTypeId;
        search.next = Some(2);
        let mut ordinary_button = node("synthetic-ordinary-button");
        ordinary_button.control = UIA_ButtonControlTypeId;
        let tree = PureTree::new(vec![main, search, ordinary_button]);
        let out = check(&tree);
        assert!(out.traversal_finished);
        assert_eq!((out.edit_nodes, out.button_nodes), (1, 1));
        assert_eq!((out.input_edits, out.send_buttons), (0, 0));
        assert_eq!(
            (out.inputs_with_value_pattern, out.sends_with_invoke_pattern),
            (0, 0)
        );
        assert!(
            !tree
                .calls
                .borrow()
                .iter()
                .any(|(stage, _)| *stage == "candidate_pattern")
        );

        let mut nodes = tree.nodes;
        nodes[2].next = Some(3);
        let mut input = node("synthetic-chat-input");
        input.control = UIA_EditControlTypeId;
        input.candidate = true;
        input.availability = PatternAvailability::Present;
        input.next = Some(4);
        let mut send = node("synthetic-send-button");
        send.control = UIA_ButtonControlTypeId;
        send.candidate = true;
        send.availability = PatternAvailability::Unknown;
        nodes.extend([input, send]);
        let tree = PureTree::new(nodes);
        let out = check(&tree);
        assert!(out.traversal_finished);
        assert_eq!((out.edit_nodes, out.button_nodes), (2, 2));
        assert_eq!((out.input_edits, out.send_buttons), (1, 1));
        assert_eq!(out.inputs_with_value_pattern, 1);
        assert_eq!(out.sends_with_invoke_pattern, 0);
        assert_eq!(out.sends_with_unknown_invoke_pattern, 1);
        let queried: Vec<_> = tree
            .calls
            .borrow()
            .iter()
            .filter_map(|(stage, i)| (*stage == "candidate_pattern").then_some(*i))
            .collect();
        assert_eq!(queried, vec![3, 4]);
    }

    #[test]
    fn root_metadata_is_anonymous_and_preserves_unavailable_properties() {
        let unknown = anonymous_root_diagnostic("private-native", None, None);
        let empty = anonymous_root_diagnostic("private-native", Some(""), Some(""));
        let private = anonymous_root_diagnostic(
            "private-native",
            Some("private-class"),
            Some("private-framework"),
        );
        assert!(unknown.message.contains("class_empty=None"));
        assert!(unknown.message.contains("framework=None"));
        assert!(empty.message.contains("class_empty=Some(true)"));
        assert!(empty.message.contains("empty"));
        let serialized = serde_json::to_string(&private).unwrap();
        for value in ["private-native", "private-class", "private-framework"] {
            assert!(!serialized.contains(value));
        }
        let qt =
            anonymous_root_diagnostic("mmui::MainWindow", Some("mmui::MainWindow"), Some("Qt"));
        assert!(qt.message.contains("class_equals_native=Some(true)"));
        assert!(qt.message.contains("class_mmui_prefix=Some(true)"));
        let mut foreign = node("mmui::MainWindow");
        foreign.pid = 999;
        let tree = PureTree::new(vec![foreign]);
        let _ = check(&tree);
        assert!(
            !tree
                .calls
                .borrow()
                .iter()
                .any(|(stage, _)| *stage == "root_metadata")
        );
    }

    #[test]
    fn unknown_win32_class_does_not_block_known_uia_root_or_direct_child() {
        for wrapped in [false, true] {
            let mut root = node("mmui::MainWindow");
            let mut list = node("private-class-sentinel");
            list.list = true;
            let tree = if wrapped {
                let mut shell = node("unknown-uia-wrapper");
                shell.child = Some(1);
                root.child = Some(2);
                PureTree::new(vec![shell, root, list])
            } else {
                root.child = Some(1);
                PureTree::new(vec![root, list])
            };
            let out = check(&tree);
            assert_eq!(out.kind, WindowKind::Main);
            assert!(out.traversal_finished);
            assert_eq!(out.lists.len(), 1);
            assert_eq!(out.nodes_visited, if wrapped { 3 } else { 2 });
            assert_eq!(
                tree.inspected(),
                if wrapped { vec![1, 2] } else { vec![0, 1] }
            );
            let report = UiInspection {
                windows: vec![out],
                diagnostics: Vec::new(),
            }
            .report();
            assert_eq!(report.account_id, None);
            assert_ne!(report.send.support, Support::Supported);
            assert_ne!(report.lists.support, Support::Supported);
            let serialized = serde_json::to_string(&report).unwrap();
            assert!(!serialized.contains("private-class-sentinel"));
            assert!(!serialized.contains("unrecognized-native-sentinel"));
        }
    }

    #[test]
    fn unverified_process_foreign_uia_and_unknown_roots_never_expand_inspection() {
        let tree = PureTree::new(vec![node("mmui::MainWindow")]);
        let mut c = candidate();
        c.native_class = "mmui::MainWindow".into();
        let out = inspect_tree(&tree, &c, false, Instant::now(), observation());
        assert!(has_code(&out, "WX_UIA_WINDOW_OWNER_UNVERIFIED"));
        assert!(tree.calls.borrow().is_empty());
        for foreign_child in [false, true] {
            let mut root = node("mmui::MainWindow");
            let tree = if foreign_child {
                let mut shell = node("wrapper");
                shell.child = Some(1);
                root.pid = 999;
                PureTree::new(vec![shell, root])
            } else {
                root.pid = 999;
                PureTree::new(vec![root])
            };
            assert!(has_code(&check(&tree), "WX_UIA_ELEMENT_PROCESS_CHANGED"));
            assert!(tree.inspected().is_empty());
        }
        let mut root = node("mmui::MainWindowFake");
        root.child = Some(1);
        let mut child = node("unknown-container");
        child.child = Some(2);
        let tree = PureTree::new(vec![root, child, node("mmui::MainWindow")]);
        let out = check(&tree);
        assert!(has_code(&out, "WX_UIA_ROOT_UNSUPPORTED"));
        assert_eq!(out.nodes_visited, 2); // never searches the unknown grandchild
        assert!(tree.inspected().is_empty());
        assert!(!tree.calls.borrow().iter().any(|(_, i)| *i == 2));
        let mut shell = node("wrapper");
        shell.child = Some(1);
        let mut main = node("mmui::MainWindow");
        main.next = Some(2);
        let tree = PureTree::new(vec![shell, main, node("mmui::ChatSingleWindow")]);
        assert!(has_code(&check(&tree), "WX_UIA_ROOT_AMBIGUOUS"));
        assert!(tree.inspected().is_empty());
    }

    #[test]
    fn missing_root_unknown_structure_and_com_errors_remain_distinct() {
        assert!(has_code(
            &check(&PureTree::new(vec![])),
            "WX_UIA_ROOT_MISSING"
        ));
        assert!(has_code(
            &check(&PureTree::new(vec![node("unknown")])),
            "WX_UIA_ROOT_UNSUPPORTED"
        ));
        for stage in [
            "window_root",
            "fixed_selector_match",
            "tree_navigation",
            "element_process",
        ] {
            let mut tree = PureTree::new(vec![node("unknown")]);
            tree.error = Some((stage, 0, HRESULT(0x80070005u32 as i32)));
            let out = check(&tree);
            assert!(has_code(&out, "WX_UIA_ACCESS_DENIED"));
            assert!(!has_code(&out, "WX_UIA_ROOT_MISSING"));
            assert!(!has_code(&out, "WX_UIA_ROOT_UNSUPPORTED"));
            assert!(!out.traversal_finished);
            assert!(tree.inspected().is_empty());
        }
        assert!(
            optional_element(HRESULT(0), std::ptr::null_mut(), "window_root")
                .unwrap()
                .is_none()
        );
        let error = optional_element(
            HRESULT(0x80004003u32 as i32),
            std::ptr::null_mut(),
            "window_root",
        )
        .unwrap_err();
        assert_eq!(error.code, "WX_UIA_NATIVE_ERROR");
        assert_eq!(error.stage, "window_root");
    }

    #[test]
    fn root_classification_and_traversal_share_existing_budgets() {
        let tree = PureTree::new(vec![node("mmui::MainWindow")]);
        let out = inspect_tree(
            &tree,
            &candidate(),
            true,
            Instant::now() - INSPECTION_BUDGET,
            observation(),
        );
        assert!(has_code(&out, "WX_UIA_INSPECTION_PARTIAL"));
        assert_eq!(out.nodes_visited, 0);
        assert!(tree.calls.borrow().is_empty());
        // Unknown sibling cycle during classification cannot trigger traversal.
        let mut shell = node("wrapper");
        shell.child = Some(1);
        let mut looped = node("unknown");
        looped.next = Some(1);
        let tree = PureTree::new(vec![shell, looped]);
        let out = check(&tree);
        assert!(has_code(&out, "WX_UIA_INSPECTION_PARTIAL"));
        assert_eq!(out.nodes_visited, MAX_NODES);
        assert!(!has_code(&out, "WX_UIA_ROOT_UNSUPPORTED"));
        assert!(tree.inspected().is_empty());
        // A selected root gets no second allowance after the wrapper scan.
        let mut root = node("mmui::MainWindow");
        root.child = Some(2);
        let mut looped = node("unknown");
        looped.next = Some(2);
        let mut shell = node("wrapper");
        shell.child = Some(1);
        let tree = PureTree::new(vec![shell, root, looped]);
        let out = check(&tree);
        assert!(has_code(&out, "WX_UIA_INSPECTION_PARTIAL"));
        assert_eq!(out.nodes_visited, MAX_NODES);
        assert!(!out.traversal_finished);
        for root_depth in [0, 1] {
            let mut nodes = vec![node("unknown"); MAX_DEPTH + 2];
            nodes[root_depth].class = "mmui::MainWindow";
            for (i, n) in nodes.iter_mut().enumerate().take(MAX_DEPTH + 1) {
                n.child = Some(i + 1);
            }
            let out = check(&PureTree::new(nodes));
            assert!(has_code(&out, "WX_UIA_INSPECTION_PARTIAL"));
            assert_eq!(out.nodes_visited, MAX_DEPTH + 1);
            assert!(!out.traversal_finished);
        }
    }
    #[test]
    fn preflight_never_fetches_arbitrary_name_or_automation_id_strings() {
        // Regression guard for the actual privacy bug: anonymizing output cannot
        // undo an overbroad getter. This reads our source only, never a UI tree.
        let source = include_str!("native.rs");
        for parts in [
            [".Current", "Name("],
            [".Cached", "Name("],
            [".Current", "AutomationId("],
            [".Cached", "AutomationId("],
        ] {
            assert!(
                !source.contains(&parts.concat()),
                "preflight must submit fixed conditions, not fetch arbitrary strings"
            );
        }
    }
    #[test]
    fn only_real_boolean_properties_are_capability_evidence() {
        assert_eq!(
            boolean_availability(&VARIANT::from(true)),
            PatternAvailability::Present
        );
        assert_eq!(
            boolean_availability(&VARIANT::from(false)),
            PatternAvailability::Absent
        );
        assert_eq!(
            boolean_availability(&VARIANT::default()),
            PatternAvailability::Unknown
        );
        assert_eq!(
            boolean_availability(&VARIANT::from(1i32)),
            PatternAvailability::Unknown
        );
    }
}
