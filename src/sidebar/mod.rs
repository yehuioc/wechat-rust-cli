mod archive;
mod assistant_pane;
mod calendar;
mod dock;
mod export_actions;
mod export_io;
mod export_material;
mod export_pane;
mod navigation;
mod origin;
mod origin_window;
mod project_pane;
mod read_mode;
mod projects;
mod style;
mod task_menu;
mod tasks;

use self::{
    dock::{DOCK_CHANGED, DRAG_TIMER, Dock, FALLBACK_TIMER, WIDTH_DIP, place_tool, window_size},
    style::*,
    tasks::{Actions, ProjectTask, Row, event_rows, project_rows},
};
use crate::core::agenda_state::Status;
use serde::Deserialize;
use std::{
    cell::RefCell,
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{SystemTime, UNIX_EPOCH},
};
use task_menu::Receipt as TaskAction;
use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::*,
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
                SetProcessDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

const FOLLOW_TIMER: usize = 1;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CLOSE: u16 = 110;
const EXPORT: u16 = 111;
const ORIGIN: u16 = 112;
const TODAY: u16 = 113;
const SUBMIT: u16 = 114;
const DETAIL: u16 = 115;
const TOMORROW: u16 = 116;
const HISTORY: u16 = 117;
const WORK: u16 = 118;
const PROJECTS: u16 = 119;
const ASSISTANT: u16 = 124;
const TABS: [u16; 4] = [120, 121, 122, 123];
const ITEMS: u16 = 130;
const AGENDA: u16 = 100;
const UPDATED: u16 = 101;

const TAB_LABELS: [&str; 4] = ["我的待办", "安排", "待确认", "自愿"];
const EMPTY_LABELS: [&str; 4] = [
    "当前未提取到待处理任务",
    "暂无日程",
    "暂无待确认事项",
    "暂无自愿活动",
];
const ROW_DIP: i32 = 64;
const PAD_DIP: i32 = 16;
const HEADER_DIP: i32 = 50;
const STATIC_END_ELLIPSIS: WINDOW_STYLE = WINDOW_STYLE(0x0000_4000); // SS_ENDELLIPSIS

thread_local! {
    static APP: RefCell<Option<Sidebar>> = const { RefCell::new(None) };
}

fn project_files() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

#[cfg(not(test))]
fn project() -> &'static Path {
    project_files()
}

// Background workers also resolve their default archive via project().
// A synthetic item with no matching source must never search the user's data.
#[cfg(test)]
fn project() -> &'static Path {
    static ROOT: std::sync::LazyLock<std::path::PathBuf> = std::sync::LazyLock::new(|| {
        project_files().join(".tmp").join(format!(
            "sidebar-isolated-{:016x}",
            getrandom::u64().unwrap()
        ))
    });
    ROOT.as_path()
}

#[cfg(test)]
fn assert_hidden_host(host: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    unsafe {
        assert!(!IsWindowVisible(host).as_bool());
        assert_ne!(GetForegroundWindow(), host);
        assert!(GetActiveWindow().is_invalid(), "测试线程激活了窗口");
        assert!(GetFocus().is_invalid(), "测试线程取得了键盘焦点");
    }
}

pub fn launch() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mode = match args.as_slice() {
        [] => instance::Mode::Open,
        [s] if s == "--background" => instance::Mode::Background,
        [s] if s == "--status" => instance::Mode::Status,
        [s] if s == "--exit" => instance::Mode::Exit,
        _ => std::process::exit(2),
    };
    let code = match instance::launch(mode) {
        Ok(code) => code,
        Err(error) => {
            if mode == instance::Mode::Open {
                let message = wide(&format!("无法打开微信日程。\n{error}"));
                unsafe {
                    MessageBoxW(
                        None,
                        PCWSTR(message.as_ptr()),
                        w!("微信日程"),
                        MB_OK | MB_ICONERROR,
                    );
                }
            } else {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "{}", serde_json::json!({"error":error}));
            }
            1
        }
    };
    if code != 0 {
        std::process::exit(code);
    }
}

// A message-only window lives across owner-window recreation. It has no
// placement, taskbar button or activation, and accepts no paths or commands.
mod instance {
    use super::*;
    use std::io::Write;
    use windows::Win32::{
        Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, HANDLE,
            WAIT_OBJECT_0,
        },
        System::Threading::{
            CreateMutexW, OpenMutexW, OpenProcess, PROCESS_NAME_FORMAT,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
            SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
        },
    };
    use windows::core::PWSTR;

    const CLASS: PCWSTR = w!("WeChatArchiveSidebarControl");
    const REQUEST: u32 = WM_APP + 130;
    const BUSY: usize = 8;
    const EXITING: usize = 16;
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum Mode {
        Open = 1,
        Background = 2,
        Status = 3,
        Exit = 4,
    }

    pub(super) struct Guard(HANDLE);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    pub(super) fn single(name: &str) -> Result<Option<Guard>, String> {
        let mutex = wide(&format!("Local\\WeChatArchiveSidebar-{name}"));
        unsafe {
            let handle =
                CreateMutexW(None, false, PCWSTR(mutex.as_ptr())).map_err(|e| e.to_string())?;
            let occupied = GetLastError() == ERROR_ALREADY_EXISTS;
            let guard = Guard(handle);
            Ok((!occupied).then_some(guard))
        }
    }

    unsafe extern "system" fn control(
        window: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg != REQUEST {
            return unsafe { DefWindowProcW(window, msg, wparam, lparam) };
        }
        APP.with(|state| {
            let Ok(mut state) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            let Some(app) = state.as_mut() else {
                return LRESULT(0);
            };
            let busy = app.exit_busy() || project_pane::editing();
            if wparam.0 == Mode::Exit as usize && !busy {
                // WM_CLOSE checks the busy state again before destruction.
                if unsafe { PostMessageW(Some(app.window), WM_CLOSE, WPARAM(0), LPARAM(0)) }
                    .is_err()
                {
                    return LRESULT(0);
                }
                return LRESULT(EXITING as isize);
            }
            if wparam.0 == Mode::Open as usize && app.panel_state != PanelState::Open {
                app.change_panel_state(PanelState::Open);
            }
            let status = match app.panel_state {
                PanelState::Open => 1,
                PanelState::Collapsed => 2,
                PanelState::Standby => 3,
            };
            LRESULT((status | if busy { BUSY } else { 0 }) as isize)
        })
    }

    pub(super) struct Control(HWND);
    impl Drop for Control {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
    pub(super) fn listen(name: &str) -> Result<Control, String> {
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None).map_err(|e| e.to_string())?.0);
            if RegisterClassW(&WNDCLASSW {
                hInstance: instance,
                lpszClassName: CLASS,
                lpfnWndProc: Some(control),
                ..Default::default()
            }) == 0
            {
                return Err(windows::core::Error::from_thread().to_string());
            }
            let title = wide(name);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                PCWSTR(title.as_ptr()),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance),
                None,
            )
            .map(Control)
            .map_err(|e| e.to_string())
        }
    }

    pub(super) fn request(name: &str, mode: Mode) -> Result<(u32, usize, Guard), String> {
        let title = wide(name);
        // Bounded startup handoff: the mutex exists before the first message loop.
        for _ in 0..40 {
            if let Ok(window) =
                unsafe { FindWindowExW(Some(HWND_MESSAGE), None, CLASS, PCWSTR(title.as_ptr())) }
            {
                let mut pid = 0u32;
                unsafe {
                    GetWindowThreadProcessId(window, Some(&mut pid));
                }
                let process = Guard(
                    unsafe {
                        OpenProcess(
                            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                            false,
                            pid,
                        )
                    }
                    .map_err(|e| e.to_string())?,
                );
                let mut path = vec![0u16; 32768];
                let mut len = path.len() as u32;
                unsafe {
                    QueryFullProcessImageNameW(
                        process.0,
                        PROCESS_NAME_FORMAT(0),
                        PWSTR(path.as_mut_ptr()),
                        &mut len,
                    )
                }
                .map_err(|e| e.to_string())?;
                let owner = PathBuf::from(String::from_utf16_lossy(&path[..len as usize]));
                let own = std::env::current_exe().map_err(|e| e.to_string())?;
                if owner.file_name() != own.file_name()
                    || !owner.canonicalize().is_ok_and(|p| {
                        project_files()
                            .canonicalize()
                            .is_ok_and(|root| p.starts_with(root))
                    })
                {
                    return Err("无法确认本项目的侧栏实例".into());
                }
                let mut value = 0usize;
                if unsafe {
                    SendMessageTimeoutW(
                        window,
                        REQUEST,
                        WPARAM(mode as usize),
                        LPARAM(0),
                        SMTO_ABORTIFHUNG | SMTO_BLOCK,
                        1500,
                        Some(&mut value),
                    )
                }
                .0 == 0
                {
                    return Err("侧栏暂未响应，未强制结束".into());
                }
                if value != 0 {
                    return Ok((pid, value, process));
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Err("侧栏正在启动或退出，请稍后重试".into())
    }

    pub(super) fn launch(mode: Mode) -> Result<i32, String> {
        let root = project_files().canonicalize().map_err(|e| e.to_string())?;
        let name = task_menu::hash(root.to_string_lossy().to_lowercase().as_bytes());
        dispatch(&name, mode)
    }

    pub(super) fn dispatch(name: &str, mode: Mode) -> Result<i32, String> {
        if mode == Mode::Status || mode == Mode::Exit {
            let mutex = wide(&format!("Local\\WeChatArchiveSidebar-{name}"));
            match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(mutex.as_ptr())) }
            {
                Ok(handle) => drop(Guard(handle)),
                Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {
                    let _ = writeln!(
                        std::io::stdout(),
                        "{}",
                        serde_json::json!({"running":false})
                    );
                    return Ok(if mode == Mode::Status { 3 } else { 0 });
                }
                Err(e) => return Err(e.to_string()),
            }
        } else if let Some(_guard) = single(name)? {
            unsafe {
                let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            }
            let _receiver = listen(name)?;
            run(if mode == Mode::Background {
                PanelState::Collapsed
            } else {
                PanelState::Open
            })?;
            return Ok(0);
        }
        let (pid, value, process) = request(name, mode)?;
        if value == EXITING {
            if unsafe { WaitForSingleObject(process.0, 3000) } != WAIT_OBJECT_0 {
                return Err("尚未确认退出，未强制结束".into());
            }
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                serde_json::json!({"running":false})
            );
            return Ok(0);
        }
        let state = match value & 7 {
            1 => "open",
            2 => "collapsed",
            3 => "standby",
            _ => return Err("侧栏状态不可读".into()),
        };
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            serde_json::json!({"running":true,"pid":pid,"state":state,"busy":value&BUSY!=0})
        );
        Ok(if mode == Mode::Exit { 4 } else { 0 })
    }
}

fn run(initial: PanelState) -> Result<(), String> {
    let instance = HINSTANCE(
        unsafe { GetModuleHandleW(None) }
            .map_err(|e| e.to_string())?
            .0,
    );
    unsafe {
        let classes: [(PCWSTR, WNDPROC, PCWSTR); 6] = [
            (w!("WeChatArchiveSidebar"), Some(window_proc), IDC_ARROW),
            (w!("WeChatAgendaLauncher"), Some(launcher_proc), IDC_HAND),
            (origin_window::CLASS, Some(origin_window::proc), IDC_ARROW),
            (assistant_pane::CLASS, Some(assistant_pane::proc), IDC_ARROW),
            (export_pane::CLASS, Some(export_pane::proc), IDC_ARROW),
            (project_pane::CLASS, Some(project_pane::proc), IDC_ARROW),
        ];
        for (class, proc, cursor) in classes {
            if RegisterClassW(&WNDCLASSW {
                hInstance: instance,
                lpszClassName: class,
                lpfnWndProc: proc,
                hCursor: LoadCursorW(None, cursor).unwrap_or_default(),
                hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
                ..Default::default()
            }) == 0
            {
                return Err(windows::core::Error::from_thread().to_string());
            }
        }
    }
    let mut session = SidebarSession {
        panel_state: initial,
        position: None,
        page: Page::Agenda,
        task_result: None,
        origin_result: None,
    };
    while let Some(next) = run_windows(instance, session)? {
        session = next;
    }
    Ok(())
}

struct SidebarSession {
    panel_state: PanelState,
    position: Option<AgendaPosition>,
    page: Page,
    task_result: Option<Receiver<Result<TaskAction, String>>>,
    origin_result: Option<Receiver<navigation::Outcome>>,
}

// Keep navigation in memory across owner recreation. A cold start always
// returns to the user's default task overview.
struct AgendaPosition {
    tab: usize,
    history: bool,
    day: Option<String>,
    id: Option<String>,
    row: isize,
    top: isize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Agenda,
    Projects,
    Export,
    Assistant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PanelState {
    Standby,
    Collapsed,
    Open,
}

impl PanelState {
    fn caption(self) -> &'static str {
        match self {
            Self::Standby => "启动侧栏",
            Self::Collapsed => "展开侧栏",
            Self::Open => "收起侧栏",
        }
    }

    fn after_launcher_click(self) -> Self {
        match self {
            Self::Open => Self::Collapsed,
            Self::Standby | Self::Collapsed => Self::Open,
        }
    }
}

fn run_windows(
    instance: HINSTANCE,
    mut session: SidebarSession,
) -> Result<Option<SidebarSession>, String> {
    unsafe {
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("WeChatArchiveSidebar"),
            w!("微信资料侧栏"),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            WIDTH_DIP,
            570,
            None,
            None,
            Some(instance),
            None,
        )
        .map_err(|e| e.to_string())?;
        let caption = wide(session.panel_state.caption());
        let launcher = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("WeChatAgendaLauncher"),
            PCWSTR(caption.as_ptr()),
            WS_POPUP,
            0,
            0,
            58,
            24,
            None,
            None,
            Some(instance),
            None,
        )
        .map_err(|e| e.to_string())?;
        let saved_page = session.page;
        let position = session.position.take();
        let mut app =
            Sidebar::new(window, launcher, instance, session).map_err(|e| e.to_string())?;
        if app.panel_state == PanelState::Open
            || position.is_some() && app.panel_state != PanelState::Standby
        {
            app.restore_position(position);
            app.select_page(saved_page);
        }
        app.heartbeat();
        if SetTimer(Some(window), FOLLOW_TIMER, 1000, None) == 0 {
            let _ = DestroyWindow(launcher);
            let _ = DestroyWindow(window);
            return Err("无法监测微信窗口位置。".into());
        }
        APP.with(|state| *state.borrow_mut() = Some(app));
        let mut msg = MSG::default();
        loop {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => return Err(windows::core::Error::from_thread().to_string()),
                0 => break,
                _ => {}
            }
            if !IsWindowVisible(window).as_bool() || !IsDialogMessageW(window, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let next = APP.with(|state| {
            state.borrow_mut().take().and_then(|mut app| {
                // Windows can destroy owned windows along with their owner. Keep
                // following WeChat unless the user explicitly exited the sidebar.
                (!app.exiting).then(|| SidebarSession {
                    panel_state: app.panel_state,
                    position: app.position_before_destroy.take(),
                    page: app.page,
                    task_result: app.task_result.take(),
                    origin_result: app.origin_result.take(),
                })
            })
        });
        if IsWindow(launcher.into()).as_bool() {
            let _ = DestroyWindow(launcher);
        }
        Ok(next)
    }
}

#[derive(Default, Deserialize)]
struct Agenda {
    updated: String,
    #[serde(default)]
    sources: Vec<AgendaSource>,
    #[serde(default)]
    events: Vec<Task>,
    #[serde(default)]
    project_tasks: Vec<ProjectTask>,
    #[serde(default)]
    project_snapshot: Option<ProjectSnapshot>,
    #[serde(default, deserialize_with = "projects::null_default")]
    project_snapshots: Vec<projects::Snapshot>,
}

#[derive(Deserialize)]
struct ProjectSnapshot {
    updated: Option<String>,
}
#[derive(Deserialize)]
struct AgendaSource {
    state: String,
    #[serde(default)]
    read_completed: bool,
}

impl Agenda {
    fn task(&self, row: Row) -> Option<&Task> {
        match row {
            Row::Project(index) => self.project_tasks.get(index).map(|task| &task.task),
            Row::Event(index) => self.events.get(index),
        }
    }

    fn source_status(&self) -> &'static str {
        if self
            .sources
            .iter()
            .any(|s| s.state != "已读取" && !s.read_completed)
        {
            " · 有会话未完成读取"
        } else if self.sources.iter().any(|s| s.state != "已读取") {
            " · 完整范围未验证"
        } else {
            ""
        }
    }

    fn updated_caption(&self, projects: bool) -> String {
        if projects {
            self.project_snapshots
                .iter()
                .map(|snapshot| snapshot.updated.as_str())
                .filter(|updated| !updated.is_empty())
                .max()
                .or_else(|| {
                    self.project_snapshot
                        .as_ref()
                        .and_then(|snapshot| snapshot.updated.as_deref())
                })
                .filter(|updated| !updated.is_empty())
                .map(|updated| {
                    format!(
                        "项目取样 {}",
                        updated.get(..16).unwrap_or(updated).replace('T', " ")
                    )
                })
                .unwrap_or_else(|| "项目任务尚无取样时间".into())
        } else {
            format!(
                "{} 更新{}",
                self.updated.get(5..).unwrap_or(&self.updated),
                self.source_status()
            )
        }
    }
}

#[cfg(test)]
mod source_status_tests {
    use super::Agenda;

    #[test]
    fn source_reads_and_history_boundaries_remain_distinct() {
        for (sources, expected) in [
            (r#"[{"state":"已读取"}]"#, ""),
            (
                r#"[{"state":"本机可读记录已更新，完整范围未验证","read_completed":true}]"#,
                " · 完整范围未验证",
            ),
            (
                r#"[{"state":"历史有缺口，使用已有归档"}]"#,
                " · 有会话未完成读取",
            ),
            (
                r#"[{"state":"本机可读记录已更新，完整范围未验证","read_completed":true},{"state":"读取失败"}]"#,
                " · 有会话未完成读取",
            ),
        ] {
            let agenda: Agenda =
                serde_json::from_str(&format!(r#"{{"updated":"fixture","sources":{sources}}}"#))
                    .unwrap();
            assert_eq!(agenda.source_status(), expected);
        }
    }

    #[test]
    fn project_sampling_time_never_uses_class_agenda_refresh_time() {
        let agenda: Agenda = serde_json::from_str(r#"{"updated":"2026-12-03 09:00","project_snapshot":{"updated":"2026-12-02T20:35:12+08:00"}}"#).unwrap();
        assert_eq!(agenda.updated_caption(true), "项目取样 2026-12-02 20:35");
        assert!(agenda.updated_caption(false).contains("12-03 09:00"));
        let legacy: Agenda = serde_json::from_str(r#"{"updated":"2026-12-03 09:00"}"#).unwrap();
        assert_eq!(legacy.updated_caption(true), "项目任务尚无取样时间");
    }
}
#[derive(Deserialize)]
struct Task {
    id: Option<String>,
    date: Option<String>,
    time: Option<String>,
    end_date: Option<String>,
    end_time: Option<String>,
    title: String,
    location: Option<String>,
    #[serde(default)]
    conditions: Option<Vec<String>>,
    #[serde(default)]
    review_reason: Option<String>,
    #[serde(default)]
    category: String,
    #[serde(default)]
    group: String,
    source: Option<String>,
    sent_at: Option<String>,
    #[serde(default)]
    origins: Vec<origin::Origin>,
}

impl Task {
    fn title(&self) -> &str {
        self.title
            .split_once("，老师提醒")
            .map_or(self.title.as_str(), |(title, _)| title)
    }

    fn origin_request(&self) -> origin::DocumentRequest {
        let mut details = self.timing();
        if let Some(place)=self.location.as_deref().map(str::trim).filter(|s|!s.is_empty()) {
            details.push_str(&format!("\n地点 · {place}"));
        }
        if self.category == "待确认"
            && let Some(why) = self.review_reason.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            details.push_str(&format!("\n待核对 · {why}"));
        }
        for condition in self.conditions.iter().flatten().map(|s|s.trim()).filter(|s|!s.is_empty()) {
            details.push_str(&format!("\n参加说明 · {condition}"));
        }
        if self.origins.is_empty() {
            let legacy = [origin::Origin::legacy(
                &self.group,
                self.sent_at.as_deref(),
                self.source.as_deref(),
            )];
            origin::DocumentRequest::new(&self.title, &details, &legacy)
        } else {
            origin::DocumentRequest::new(&self.title, &details, &self.origins)
        }
    }

}

struct Controls {
    agenda: HWND,
    updated: HWND,
    close: HWND,
    origin: HWND,
    tabs: [HWND; 4],
    list: HWND,
    detail: HWND,
    today: HWND,
    tomorrow: HWND,
    submit: HWND,
    history: HWND,
    menu: HWND,
    day: HWND,
    all_dates: HWND,
    jump_today: HWND,
    previous: HWND,
    next: HWND,
    date: HWND,
    time: HWND,
    save: HWND,
    cancel: HWND,
    work: HWND,
    projects: HWND,
    export: HWND,
    assistant: HWND,
    status: HWND,
}

impl Controls {
    fn new(parent: HWND, instance: HINSTANCE) -> windows::core::Result<Self> {
        calendar::init()?;
        let child = |class, caption: &str, id, style| {
            let caption = wide(caption);
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    PCWSTR(caption.as_ptr()),
                    WS_CHILD | WS_VISIBLE | style,
                    0,
                    0,
                    0,
                    0,
                    Some(parent),
                    Some(HMENU(id as usize as *mut _)),
                    Some(instance),
                    None,
                )
            }
        };
        let button = |caption, id| {
            child(
                w!("BUTTON"),
                caption,
                id,
                WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            )
        };
        let label = |caption, id| child(w!("STATIC"), caption, id, STATIC_END_ELLIPSIS);
        Ok(Self {
            agenda: button("日程", AGENDA)?,
            updated: label("", UPDATED)?,
            close: button("更多", CLOSE)?,
            origin: button("查看原文", ORIGIN)?,
            tabs: [
                button(TAB_LABELS[0], TABS[0])?,
                button(TAB_LABELS[1], TABS[1])?,
                button(TAB_LABELS[2], TABS[2])?,
                button(TAB_LABELS[3], TABS[3])?,
            ],
            list: child(
                w!("LISTBOX"),
                "",
                ITEMS,
                WS_TABSTOP
                    | WS_VSCROLL
                    | WINDOW_STYLE(
                        LBS_OWNERDRAWFIXED as u32
                            | LBS_NOINTEGRALHEIGHT as u32
                            | LBS_NOTIFY as u32
                            | LBS_HASSTRINGS as u32,
                    ),
            )?,
            detail: child(
                w!("EDIT"),
                "选择任务可继续处理",
                DETAIL,
                WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_READONLY) as u32),
            )?,
            today: button("安排到今天", TODAY)?,
            tomorrow: button("明天处理", TOMORROW)?,
            submit: button("已提交", SUBMIT)?,
            history: button("处理记录", HISTORY)?,
            menu: button("操作", task_menu::MENU)?,
            all_dates: button("全部", calendar::ALL)?,
            jump_today: button("今天", calendar::TODAY)?,
            previous: button("‹", calendar::PREVIOUS)?,
            next: button("›", calendar::NEXT)?,
            day: child(DATETIMEPICK_CLASSW, "", calendar::DAY, WS_TABSTOP)?,
            date: child(DATETIMEPICK_CLASSW, "", calendar::DATE, WS_TABSTOP)?,
            time: child(
                DATETIMEPICK_CLASSW,
                "",
                calendar::TIME,
                WS_TABSTOP | WINDOW_STYLE(DTS_SHOWNONE | DTS_TIMEFORMAT),
            )?,
            save: button("确认", task_menu::SAVE)?,
            cancel: button("取消", task_menu::CANCEL)?,
            work: button("工作底稿", WORK)?,
            projects: button("项目", PROJECTS)?,
            export: button("导出", EXPORT)?,
            assistant: button("助手", ASSISTANT)?,
            status: label("", 0)?,
        })
    }
}

struct Sidebar {
    window: HWND,
    launcher: HWND,
    ui: Controls,
    dock: Dock,
    panel_state: PanelState,
    page: Page,
    exiting: bool,
    exit_hint: bool,
    discard_origin: bool,
    panel_rect: Option<RECT>,
    launcher_rect: Option<RECT>,
    origin_window: Option<HWND>,
    origin_generation: u64,
    mode_check: Option<(u64, Receiver<Result<(read_mode::State, String), String>>)>,
    origin_result: Option<Receiver<navigation::Outcome>>,
    task_result: Option<Receiver<Result<TaskAction, String>>>,
    agenda: Agenda,
    agenda_dir: PathBuf,
    agenda_hash: Option<String>,
    actions_hash: String,
    schedule_day: Option<String>,
    editor: Option<task_menu::Editor>,
    position_before_destroy: Option<AgendaPosition>,
    stamp: Option<(SystemTime, u64)>,
    actions: Actions,
    actions_stamp: Option<(SystemTime, u64)>,
    actions_readable: bool,
    today: String,
    show_submitted: bool,
    tab: usize,
    rows: Vec<Row>,
    dpi: u32,
    regular: HFONT,
    small: HFONT,
    heading: HFONT,
    action: HFONT,
}

impl Sidebar {
    fn new(
        window: HWND,
        launcher: HWND,
        instance: HINSTANCE,
        session: SidebarSession,
    ) -> windows::core::Result<Self> {
        let mut app = Self {
            window,
            launcher,
            ui: Controls::new(window, instance)?,
            dock: Dock::default(),
            panel_state: session.panel_state,
            page: Page::Agenda,
            exiting: false,
            exit_hint: false,
            discard_origin: session.origin_result.is_some(),
            panel_rect: None,
            launcher_rect: None,
            origin_window: None,
            origin_generation: 0,
            mode_check: None,
            origin_result: session.origin_result,
            task_result: session.task_result,
            agenda: Agenda::default(),
            agenda_dir: project().join("data/agenda"),
            agenda_hash: None,
            actions_hash: "none".into(),
            schedule_day: None,
            editor: None,
            position_before_destroy: None,
            stamp: None,
            actions: Actions::new(),
            actions_stamp: None,
            actions_readable: true,
            today: today(),
            show_submitted: false,
            tab: 0,
            rows: Vec::new(),
            dpi: 0,
            regular: HFONT::default(),
            small: HFONT::default(),
            heading: HFONT::default(),
            action: HFONT::default(),
        };
        calendar::configure(app.ui.day, app.ui.date, app.ui.time);
        calendar::set_day(app.ui.day, &app.today);
        app.layout();
        app.update_origin_availability();
        Ok(app)
    }

    fn px(&self, n: i32) -> i32 {
        n * self.dpi as i32 / 96
    }

    fn project_bounds(&self, client: RECT) -> RECT {
        RECT {
            left: 1,
            top: self.px(HEADER_DIP),
            right: client.right - 1,
            bottom: client.bottom - 1,
        }
    }

    fn select_page(&mut self, page: Page) {
        if page == self.page {
            return;
        }
        if page != Page::Agenda {
            let mut client = RECT::default();
            if unsafe { GetClientRect(self.window, &mut client) }.is_err() { return; }
            let bounds = self.project_bounds(client);
            let result = match page {
                Page::Projects => project_pane::show(self.window, bounds),
                Page::Export => export_pane::show(self.window, bounds),
                Page::Assistant => assistant_pane::show(self.window, bounds),
                Page::Agenda => unreachable!(),
            };
            if result.is_err() {
                set_text(self.ui.status, "无法打开页面，请重试");
                return;
            }
            self.close_origin();
        }
        if page != Page::Projects { project_pane::hide(); }
        if page != Page::Export { export_pane::hide(); }
        if page != Page::Assistant { assistant_pane::hide(); }
        self.discard_origin = self.origin_result.is_some();
        self.page = page;
        self.layout();
        if page == Page::Agenda {
            self.refresh_agenda()
        }
        unsafe {
            if GetForegroundWindow() == self.window && !IsWindowVisible(GetFocus()).as_bool() {
                let nav = match page {
                    Page::Agenda => self.ui.agenda,
                    Page::Projects => self.ui.projects,
                    Page::Export => self.ui.export,
                    Page::Assistant => self.ui.assistant,
                };
                let _ = SetFocus(Some(nav));
            }
        }
    }

    fn layout(&mut self) {
        let mut rect = RECT::default();
        if unsafe { GetClientRect(self.window, &mut rect) }.is_err() {
            return;
        }
        let dpi = unsafe { GetDpiForWindow(self.window) }.max(96);
        if dpi != self.dpi {
            self.dpi = dpi;
            let old_fonts = [self.regular, self.small, self.heading, self.action];
            self.regular = create_font(self.px(14), 400);
            self.small = create_font(self.px(12), 400);
            self.heading = create_font(self.px(16), 600);
            self.action = create_font(self.px(13), 600);
            for control in [self.ui.list, self.ui.detail] {
                send(control, WM_SETFONT, self.regular.0 as usize, 1);
            }
            for control in [
                self.ui.close,
                self.ui.origin,
                self.ui.today,
                self.ui.tomorrow,
                self.ui.submit,
                self.ui.history,
                self.ui.work,
                self.ui.menu,
                self.ui.all_dates,
                self.ui.jump_today,
                self.ui.previous,
                self.ui.next,
                self.ui.save,
                self.ui.cancel,
                self.ui.day,
                self.ui.date,
                self.ui.time,
            ]
            .into_iter()
            .chain(self.ui.tabs)
            {
                send(control, WM_SETFONT, self.action.0 as usize, 1);
            }
            for control in [self.ui.agenda, self.ui.projects, self.ui.export, self.ui.assistant] {
                send(control, WM_SETFONT, self.heading.0 as usize, 1);
            }
            for control in [self.ui.updated, self.ui.status] {
                send(control, WM_SETFONT, self.small.0 as usize, 1);
            }
            if let Some(window) = self.origin_window {
                origin_window::update_font(window, self.regular);
            }
            for old in old_fonts {
                drop_font(old);
            }
            send(self.ui.list, LB_SETITEMHEIGHT, 0, self.px(ROW_DIP) as isize);
        }
        let pad = self.px(if rect.right < self.px(215) {
            8
        } else {
            PAD_DIP
        });
        let width = (rect.right - 2 * pad).max(1);
        let gap = self.px(2);
        let nav_width = self.px(54).min(((width - self.px(35)) / 4 - gap).max(1));
        for (i, control) in [self.ui.agenda, self.ui.projects, self.ui.export, self.ui.assistant].into_iter().enumerate() {
            place(control, pad + i as i32 * (nav_width + gap), self.px(4), nav_width, self.px(44));
        }
        place(
            self.ui.close,
            rect.right - pad - self.px(35),
            self.px(12),
            self.px(35),
            self.px(26),
        );
        let agenda = self.page == Page::Agenda;
        let mine = agenda && self.tab == 0;
        for control in [
            self.ui.updated,
            self.ui.origin,
            self.ui.list,
            self.ui.status,
        ]
        .into_iter()
        .chain(self.ui.tabs)
        {
            set_visible(control, agenda);
        }
        let editing = mine && self.editor.is_some();
        let schedule = agenda && self.tab == 1;
        set_visible(self.ui.detail, mine);
        for control in [
            self.ui.today,
            self.ui.tomorrow,
            self.ui.submit,
            self.ui.work,
        ] {
            set_visible(control, mine && !editing);
        }
        for control in [self.ui.menu, self.ui.history] {
            set_visible(control, mine);
        }
        for control in [
            self.ui.day,
            self.ui.previous,
            self.ui.next,
            self.ui.all_dates,
            self.ui.jump_today,
        ] {
            set_visible(control, schedule);
        }
        for control in [self.ui.date, self.ui.save, self.ui.cancel] {
            set_visible(control, editing);
        }
        set_visible(
            self.ui.time,
            editing && self.editor.as_ref().is_some_and(|e| e.action == "deadline"),
        );
        if !agenda {
            match self.page {
                Page::Projects => project_pane::resize(self.project_bounds(rect)),
                Page::Export => export_pane::resize(self.project_bounds(rect)),
                Page::Assistant => assistant_pane::resize(self.project_bounds(rect)),
                Page::Agenda => unreachable!(),
            }
            unsafe {
                let _ = RedrawWindow(
                    Some(self.window),
                    None,
                    None,
                    RDW_INVALIDATE | RDW_ALLCHILDREN,
                );
            }
            return;
        }
        let short = rect.bottom < self.px(510);
        let tab_top = self.px(if short { 69 } else { 77 });
        let tab_height = self.px(if short { 27 } else { 32 });
        place(
            self.ui.updated,
            pad,
            self.px(51),
            width,
            self.px(if short { 17 } else { 21 }),
        );
        let tools_top = tab_top + tab_height + self.px(4);
        let tools_height = self.px(if short { 22 } else { 26 });
        let side = ((width - 2 * gap) / 3).min(self.px(68));
        let middle = width - 2 * side - 2 * gap;
        if mine {
            place(self.ui.history, pad, tools_top, side, tools_height);
            place(
                self.ui.menu,
                pad + side + gap,
                tools_top,
                middle,
                tools_height,
            );
        } else if schedule {
            place(self.ui.all_dates, pad, tools_top, side, tools_height);
            place(
                self.ui.jump_today,
                pad + side + gap,
                tools_top,
                middle,
                tools_height,
            );
        }
        place(
            self.ui.origin,
            pad + width - side,
            tools_top,
            side,
            tools_height,
        );
        let track_inset = self.px(3);
        let tab_space = width - 2 * track_inset;
        for (i, control) in self.ui.tabs.iter().enumerate() {
            let start = i as i32 * tab_space / 4;
            let end = (i as i32 + 1) * tab_space / 4;
            place(
                *control,
                pad + track_inset + start,
                tab_top + track_inset,
                end - start,
                tab_height - 2 * track_inset,
            );
        }
        let footer = rect.bottom - self.px(if short { 20 } else { 28 });
        let mut list_top = tools_top + tools_height + self.px(5);
        if schedule {
            let arrow = self
                .px(24)
                .min(((width - self.px(105)) / 2 - gap).max(self.px(15)));
            let h = self.px(26);
            place(self.ui.previous, pad, list_top, arrow, h);
            place(
                self.ui.day,
                pad + arrow + gap,
                list_top,
                width - 2 * (arrow + gap),
                h,
            );
            place(self.ui.next, pad + width - arrow, list_top, arrow, h);
            list_top += h + self.px(4);
        }
        let action_height = self.px(if short { 23 } else { 30 });
        let action_gap = self.px(if short { 3 } else { 6 });
        let stacked = editing
            && width < self.px(208)
            && self.editor.as_ref().is_some_and(|e| e.action == "deadline");
        let actions_y =
            footer - (if stacked { 3 } else { 2 }) * (action_height + action_gap) - self.px(2);
        let detail_height = ((actions_y - list_top) / 3).clamp(self.px(20), self.px(180));
        let list_bottom = if mine {
            actions_y - detail_height - self.px(6)
        } else {
            footer
        };
        place(
            self.ui.list,
            1,
            list_top,
            rect.right - 2,
            (list_bottom - list_top).max(1),
        );
        place(
            self.ui.detail,
            pad,
            list_bottom + self.px(6),
            width,
            detail_height,
        );
        let button_width = (width - self.px(8)) / 2;
        if editing {
            let timed = self.editor.as_ref().is_some_and(|e| e.action == "deadline");
            let time_width = self.px(88);
            let day_width = if timed && !stacked {
                width - time_width - gap
            } else {
                width
            };
            place(self.ui.date, pad, actions_y, day_width, action_height);
            if timed {
                let (x, y, w) = if stacked {
                    (pad, actions_y + action_height + action_gap, width)
                } else {
                    (pad + width - time_width, actions_y, time_width)
                };
                place(self.ui.time, x, y, w, action_height);
            }
            let last = footer - action_height - action_gap - self.px(2);
            place(self.ui.save, pad, last, button_width, action_height);
            place(
                self.ui.cancel,
                pad + width - button_width,
                last,
                button_width,
                action_height,
            );
        }
        place(self.ui.today, pad, actions_y, button_width, action_height);
        place(
            self.ui.tomorrow,
            pad + button_width + self.px(8),
            actions_y,
            button_width,
            action_height,
        );
        place(
            self.ui.work,
            pad,
            actions_y + action_height + action_gap,
            button_width,
            action_height,
        );
        place(
            self.ui.submit,
            pad + button_width + self.px(8),
            actions_y + action_height + action_gap,
            button_width,
            action_height,
        );
        place(
            self.ui.status,
            pad,
            footer + self.px(2),
            width,
            self.px(if short { 16 } else { 20 }),
        );
        unsafe {
            let _ = RedrawWindow(
                Some(self.window),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    fn position(&self) -> AgendaPosition {
        AgendaPosition {
            tab: self.tab,
            history: self.show_submitted,
            day: self.schedule_day.clone(),
            id: self.selected_task().and_then(|t| t.id.clone()),
            row: send(self.ui.list, LB_GETCURSEL, 0, 0).0,
            top: send(self.ui.list, LB_GETTOPINDEX, 0, 0).0,
        }
    }

    fn restore_position(&mut self, position: Option<AgendaPosition>) {
        if let Some(saved) = &position {
            self.tab = saved.tab;
            self.show_submitted = saved.history;
            self.schedule_day = saved.day.clone();
            calendar::set_day(
                self.ui.day,
                self.schedule_day.as_deref().unwrap_or(&self.today),
            );
            self.layout();
        }
        self.refresh_rows(None);
        self.refresh_agenda();
        if let Some(saved) = position
            && let Some(id) = saved.id
        {
            self.reselect(&id);
            let row = send(self.ui.list, LB_GETCURSEL, 0, 0).0;
            if row >= 0 {
                restore_list_position(self.ui.list, saved.row, saved.top, row as usize);
            }
        }
    }

    fn reselect(&self, id: &str) {
        let mut matches = self.rows.iter().enumerate().filter(|(_, r)| {
            self.agenda
                .task(**r)
                .is_some_and(|t| t.id.as_deref() == Some(id))
        });
        if let (Some((row, _)), None) = (matches.next(), matches.next()) {
            send(self.ui.list, LB_SETCURSEL, row, 0);
        } else {
            send(self.ui.list, LB_SETCURSEL, usize::MAX, 0);
            set_text(self.ui.status, "原事项已变化，请重新选择");
        }
        self.update_origin_availability();
    }

    fn refresh_agenda(&mut self) {
        let selected = self.selected_task().and_then(|task| task.id.clone());
        let current_day = today();
        let new_day = current_day != self.today;
        self.today = current_day;
        if new_day {
            if self.schedule_day.is_none() {
                calendar::set_day(self.ui.day, &self.today);
            }
            // Expire cached events even if the next sync is late or unreadable.
            self.refresh_rows(selected.as_deref());
        }
        let agenda_path = self.agenda_dir.join("agenda.json");
        let actions_path = self.agenda_dir.join("project-task-actions.json");
        let stamp = |path: &Path| match fs::metadata(path) {
            Ok(m) => m.modified().map(|at| Some((at, m.len()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        let (Ok(Some(agenda_stamp)), Ok(actions_stamp)) =
            (stamp(&agenda_path), stamp(&actions_path))
        else {
            self.unavailable_agenda();
            return;
        };
        if self.stamp == Some(agenda_stamp)
            && self.actions_stamp == actions_stamp
            && self.actions_readable
        {
            return;
        }
        // The script writes the actions and their materialized view under a
        // single lock. Bind the visible data and later mutation to these bytes.
        let load = || -> Option<_> {
            let bytes = fs::read(&agenda_path).ok()?;
            let agenda = serde_json::from_slice::<Agenda>(&bytes).ok()?;
            let (mut actions, actions_hash) = if actions_stamp.is_some() {
                let raw = fs::read(&actions_path).ok()?;
                (
                    serde_json::from_slice::<Actions>(&raw).ok()?,
                    task_menu::hash(&raw),
                )
            } else {
                (Actions::new(), "none".into())
            };
            if stamp(&agenda_path).ok()? != Some(agenda_stamp)
                || stamp(&actions_path).ok()? != actions_stamp
            {
                return None;
            }
            for task in &agenda.project_tasks {
                if let Some(id) = &task.task.id
                    && let Some(planned) = task.personal.get("planned_date")
                {
                    actions.entry(id.clone()).or_default().planned_date =
                        planned.as_str().map(str::to_owned);
                }
            }
            Some((agenda, task_menu::hash(&bytes), actions, actions_hash))
        };
        let Some((agenda, agenda_hash, actions, actions_hash)) = load() else {
            self.unavailable_agenda();
            return;
        };
        self.agenda = agenda;
        self.actions = actions;
        self.actions_hash = actions_hash;
        self.agenda_hash = Some(agenda_hash);
        self.stamp = Some(agenda_stamp);
        self.actions_stamp = actions_stamp;
        self.actions_readable = true;
        set_text(self.ui.updated, &self.agenda.updated_caption(self.tab == 0));
        self.refresh_rows(selected.as_deref());
        if let Some(id) = selected {
            self.reselect(&id);
        }
        if let Some(editor) = self.editor.as_ref()
            && (self.agenda_hash.as_ref() != Some(&editor.target.agenda_hash)
                || self.actions_hash != editor.target.actions_hash)
        {
            self.stale_action();
        }
    }

    fn unavailable_agenda(&mut self) {
        self.agenda_hash = None;
        self.actions_readable = false;
        set_text(
            self.ui.updated,
            if self.stamp.is_some() {
                "更新暂不可读，保留原安排"
            } else {
                "等待首次同步"
            },
        );
        if self.editor.is_some() {
            self.stale_action();
        } else {
            self.update_origin_availability();
        }
    }

    fn refresh_rows(&mut self, selected_id: Option<&str>) {
        let old_row = send(self.ui.list, LB_GETCURSEL, 0, 0).0;
        let old_top = send(self.ui.list, LB_GETTOPINDEX, 0, 0).0;
        set_text(
            self.ui.history,
            if self.show_submitted {
                "返回待办"
            } else {
                "处理记录"
            },
        );
        self.rows = if self.tab == 0 && self.show_submitted {
            self.agenda
                .project_tasks
                .iter()
                .enumerate()
                .filter_map(|(i, task)| {
                    (!task.status(&self.actions).open()).then_some(Row::Project(i))
                })
                .collect()
        } else if self.tab == 0 {
            project_rows(&self.agenda.project_tasks, &self.actions, &self.today)
        } else {
            event_rows(
                &self.agenda.events,
                self.tab,
                &self.today,
                self.schedule_day.as_deref(),
            )
        };
        let redraw = self.page == Page::Agenda;
        if redraw {
            send(self.ui.list, WM_SETREDRAW, 0, 0);
        }
        send(self.ui.list, LB_RESETCONTENT, 0, 0);
        for row in &self.rows {
            let Some(task) = self.agenda.task(*row) else {
                continue;
            };
            let label = wide(&format!("{} {}", task.title(), task.timing()));
            send(self.ui.list, LB_ADDSTRING, 0, label.as_ptr() as isize);
        }
        if self.rows.is_empty() {
            let empty = wide(self.empty_label());
            send(self.ui.list, LB_ADDSTRING, 0, empty.as_ptr() as isize);
        }
        if let Some(id) = selected_id
            && let Some(row) = self.rows.iter().position(|row| {
                self.agenda
                    .task(*row)
                    .is_some_and(|task| task.id.as_deref() == Some(id))
            })
        {
            send(self.ui.list, LB_SETCURSEL, row, 0);
            restore_list_position(self.ui.list, old_row, old_top, row);
        } else if !self.rows.is_empty() {
            send(self.ui.list, LB_SETCURSEL, 0, 0);
        }
        if redraw {
            send(self.ui.list, WM_SETREDRAW, 1, 0);
        }
        self.schedule_status();
        self.update_origin_availability();
        unsafe {
            let _ = InvalidateRect(Some(self.ui.list), None, true);
            for control in self.ui.tabs {
                let _ = InvalidateRect(Some(control), None, true);
            }
        }
    }

    fn selected_task(&self) -> Option<&Task> {
        self.selected_row().and_then(|row| self.agenda.task(row))
    }

    fn empty_label(&self) -> &str {
        if self.tab == 0 && self.show_submitted {
            "暂无处理记录"
        } else if self.tab == 1 && self.schedule_day.is_some() {
            "当天暂无安排"
        } else {
            EMPTY_LABELS[self.tab]
        }
    }

    fn selected_row(&self) -> Option<Row> {
        let selected = send(self.ui.list, LB_GETCURSEL, 0, 0).0 as usize;
        self.rows.get(selected).copied()
    }

    fn selected_project_task(&self) -> Option<&ProjectTask> {
        match self.selected_row()? {
            Row::Project(index) => self.agenda.project_tasks.get(index),
            Row::Event(_) => None,
        }
    }

    fn update_origin_availability(&self) {
        set_enabled(self.ui.origin, self.selected_task().is_some());
        let selected = self.selected_project_task();
        let ready = selected
            .is_some_and(|task| task.task.id.as_deref().is_some_and(|id| !id.is_empty()))
            && self.task_result.is_none()
            && self.actions_readable
            && self.editor.is_none();
        let enabled = ready && !self.show_submitted;
        let owned = selected.is_some_and(|task| task.status(&self.actions) == Status::Mine);
        set_enabled(self.ui.menu, ready);
        set_enabled(self.ui.history, self.editor.is_none());
        set_enabled(self.ui.list, self.editor.is_none());
        set_text(
            self.ui.today,
            if selected.is_some() && !owned && !self.show_submitted {
                "确认我负责"
            } else {
                "安排到今天"
            },
        );
        set_enabled(
            self.ui.today,
            enabled
                && (!owned
                    || !selected
                        .is_some_and(|task| task.planned_today(&self.actions, &self.today))),
        );
        set_enabled(
            self.ui.tomorrow,
            enabled
                && owned
                && !selected.is_some_and(|task| {
                    task.state(&self.actions)
                        .and_then(|state| state.planned_date.as_deref())
                        == Some(day_after(1).as_str())
                }),
        );
        set_enabled(self.ui.submit, enabled && owned);
        set_enabled(
            self.ui.work,
            ready && selected.is_some_and(|t| t.status(&self.actions) != Status::Review),
        );
        set_text(
            self.ui.detail,
            &selected
                .map(|task| task.detail(&self.actions, &self.today))
                .unwrap_or_else(|| {
                    "当前没有可显示的任务，提取范围以同步状态为准。可通过处理记录核对来源证据。"
                        .into()
                }),
        );
        send(self.ui.detail, EM_SETSEL, 0, 0);
    }

    fn task_action(&mut self, action: &'static str) {
        if let Some(target) = self.task_target() {
            self.choose_action(target, action);
        }
    }

    fn receive_task_action(&mut self) {
        let Some(receiver) = &self.task_result else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("操作中断，请核对最新状态".into()),
        };
        self.task_result = None;
        self.actions_readable = false;
        self.refresh_agenda();
        let message = match result {
            Err(error) => error,
            Ok(receipt) if receipt.action == "work" => receipt.caption(),
            Ok(receipt) => {
                let saved = self.actions_readable
                    && self
                        .agenda
                        .project_tasks
                        .iter()
                        .filter(|t| t.task.id.as_ref() == Some(&receipt.task_id))
                        .filter(|t| t.personal == receipt.personal)
                        .count()
                        == 1;
                if saved {
                    receipt.caption()
                } else {
                    "状态又有变化，请核对最新结果".into()
                }
            }
        };
        if self.tab == 0 {
            set_text(self.ui.status, &message);
        }
        self.update_origin_availability();
    }

    fn request_origin(&mut self, locate: bool) {
        if let Some(task) = self.selected_task() {
            self.start_origin(task.origin_request(), locate);
        }
    }

    fn origin_status(&self, message: &str) {
        if self.page == Page::Projects {
            project_pane::origin_status(message);
        } else {
            set_text(self.ui.status, message);
        }
    }

    fn start_origin(&mut self, request: origin::DocumentRequest, locate: bool) {
        if locate && self.mode_check.is_some() {
            self.origin_status("请等微信读屏设置检查结束后再定位");
            return;
        }
        if self.origin_result.is_some() {
            self.origin_status("正在处理上一条来源");
            return;
        }
        let selected = if locate {
            let labels: Vec<_> = request.origins.iter().map(origin::Origin::menu_label).collect();
            match navigation::choose(self.window, &labels) {
                Ok(Some(n)) => Some(n),
                Ok(None) => return,
                Err(error) => { self.origin_status(&error); return; }
            }
        } else { None };
        match navigation::start(request, selected, self.dock.navigation_target()) {
            Ok(rx) => {
                self.close_origin();
                self.discard_origin = false;
                self.origin_result = Some(rx);
                self.origin_status(if locate { "正在微信中定位所选来源…" } else { "正在读取来源…" });
            }
            Err(error) => self.origin_status(&error),
        }
    }

    fn receive_origin(&mut self) {
        let Some(rx) = &self.origin_result else { return };
        let outcome = match rx.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.origin_result = None;
                self.origin_status("来源查询中断，请重试");
                return;
            }
        };
        self.origin_result = None;
        // A late read must not reopen a source window over another page or
        // after the user has explicitly collapsed the sidebar.
        if self.discard_origin || self.panel_state != PanelState::Open {
            return;
        }
        match outcome {
            navigation::Outcome::Located(detail) => self.origin_status(&detail),
            navigation::Outcome::Archive(content) => self.show_archive(&content, false),
            navigation::Outcome::Fallback(content) => self.show_archive(&content, true),
        }
    }

    fn show_archive(&mut self, content: &str, from_wechat: bool) {
        self.close_origin();
        self.origin_generation = self.origin_generation.wrapping_add(1);
        match origin_window::open(self.window, self.regular, content, from_wechat) {
            Ok(window) => {
                self.origin_window = Some(window);
                self.origin_status("已打开本机来源原文");
            }
            Err(_) => self.origin_status("无法打开来源原文"),
        }
    }

    fn check_read_mode(&mut self, window: HWND, action: read_mode::Mode) {
        if self.origin_window != Some(window) || self.mode_check.is_some() || self.origin_result.is_some() { return; }
        let Some((hwnd, pid)) = self.dock.navigation_target() else {
            origin_window::mode_feedback(window, "找不到侧栏所属的微信窗口", false, false);
            return;
        };
        match read_mode::start(hwnd, pid, action) {
            Ok(rx) => {
                self.mode_check = Some((self.origin_generation, rx));
                origin_window::mode_feedback(window, "正在核对微信读屏设置…", true, false);
            }
            Err(error) => origin_window::mode_feedback(window, &error, false, false),
        }
    }

    fn receive_read_mode(&mut self) {
        let Some((generation, rx)) = &self.mode_check else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("设置检查中断，请重试".into()),
        };
        let current = *generation == self.origin_generation;
        self.mode_check = None;
        if current && let Some(window) = self.origin_window {
            match result {
                Ok((state, detail)) => origin_window::mode_feedback(window, &detail, false, matches!(state, read_mode::State::AvailableOff)),
                Err(error) => origin_window::mode_feedback(window, &error, false, false),
            }
        }
    }

    fn close_origin(&mut self) {
        if let Some(window) = self.origin_window.take()
            && unsafe { IsWindow(Some(window)) }.as_bool()
        {
            let _ = unsafe { DestroyWindow(window) };
        }
    }

    fn heartbeat(&mut self) {
        self.dock.refresh_target(self.window, self.launcher);
        self.reposition(true);
        if self.panel_state == PanelState::Standby {
            return;
        }
        if self.panel_state == PanelState::Open
            && self.panel_rect.is_some()
            && self.page == Page::Agenda
        {
            self.refresh_agenda();
        }
        self.receive_task_action();
        self.receive_origin();
        self.receive_read_mode();
        if self.exit_hint && !self.exit_busy() && !project_pane::editing() {
            self.exit_hint = false;
            set_text(self.ui.close, "更多");
            set_text(self.ui.status, "可在“更多”中停止面板或退出侧栏");
            unsafe {
                let _ = InvalidateRect(Some(self.ui.close), None, true);
            }
        }
    }

    fn reposition(&mut self, refresh: bool) {
        if self.dock.owner_minimized() {
            return;
        }
        if let Some(placement) = self.dock.placement(refresh) {
            let opened = self.panel_state == PanelState::Open;
            let previous = self.panel_rect;
            let stack = self.dock.stack(self.window, self.launcher, opened);
            place_tool(
                self.window,
                opened.then_some(placement.panel),
                &mut self.panel_rect,
                stack,
            );
            place_tool(
                self.launcher,
                Some(placement.launcher),
                &mut self.launcher_rect,
                stack,
            );
            if let Some(rect) = self.panel_rect.filter(|rect| Some(*rect) != previous) {
                if previous.map(window_size) != Some(window_size(rect))
                    || self.dpi != unsafe { GetDpiForWindow(self.window) }.max(96)
                {
                    self.layout();
                }
            }
        } else {
            place_tool(self.window, None, &mut self.panel_rect, None);
            place_tool(self.launcher, None, &mut self.launcher_rect, None);
        }
    }

    fn change_panel_state(&mut self, next: PanelState) {
        if self.panel_state == PanelState::Open
            && next != PanelState::Open
            && unsafe { GetForegroundWindow() } == self.window
        {
            self.dock.restore_focus();
        }
        if next != PanelState::Open {
            self.discard_origin = self.origin_result.is_some();
            self.close_origin();
        }
        self.panel_state = next;
        set_text(self.launcher, next.caption());
        if next == PanelState::Open {
            if self.page == Page::Agenda {
                self.refresh_agenda();
            }
        }
        self.reposition(false);
        unsafe {
            let _ = InvalidateRect(Some(self.launcher), None, true);
        }
    }

    fn stop_panel(&mut self) {
        if self.exit_busy() || project_pane::editing() {
            self.show_exit_busy();
            return;
        }
        export_pane::close();
        assistant_pane::close();
        project_pane::close();
        self.page = Page::Agenda;
        self.change_panel_state(PanelState::Standby);
        self.agenda = Agenda::default();
        self.stamp = None;
        self.actions.clear();
        self.agenda_hash = None;
        self.actions_hash = "none".into();
        self.schedule_day = None;
        self.editor = None;
        calendar::set_day(self.ui.day, &self.today);
        self.actions_stamp = None;
        self.actions_readable = true;
        self.show_submitted = false;
        self.exit_hint = false;
        set_text(self.ui.close, "更多");
        self.tab = 0;
        self.layout();
        self.refresh_rows(None);
        set_text(self.ui.updated, "等待首次同步");
        set_text(self.ui.status, "");
    }

    fn exit_busy(&self) -> bool {
        export_pane::busy()
            || assistant_pane::busy()
            || self.editor.is_some()
            || self.task_result.is_some()
            || self.origin_result.is_some()
            || self.mode_check.is_some()
            || project_pane::busy()
    }

    fn show_exit_busy(&mut self) {
        self.exit_hint = true;
        if self.editor.is_some() {
            self.select_page(Page::Agenda);
            set_text(self.ui.status, "请先确认或取消选日");
        } else if project_pane::editing() {
            self.select_page(Page::Projects);
            project_pane::origin_status("请先保存或取消编辑，再停止面板或退出侧栏。");
        } else {
            self.origin_status("操作完成后可在“更多”中停止面板或退出侧栏");
        }
        set_text(self.ui.close, "忙碌");
        unsafe {
            let _ = InvalidateRect(Some(self.ui.close), None, true);
        }
    }

    fn draw(&self, item: &DRAWITEMSTRUCT) {
        let dc = item.hDC;
        let rect = item.rcItem;
        let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
        let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
        if item.CtlID as u16 == ITEMS {
            fill(dc, rect, WHITE);
            let i = item.itemID as usize;
            let Some(task) = self.rows.get(i).and_then(|row| self.agenda.task(*row)) else {
                draw_text(
                    dc,
                    self.empty_label(),
                    rect,
                    self.regular,
                    MUTED,
                    DT_SINGLELINE | DT_CENTER | DT_VCENTER,
                );
                return;
            };
            if selected {
                fill_round(
                    dc,
                    RECT {
                        left: rect.left + self.px(7),
                        top: rect.top + self.px(2),
                        right: rect.right - self.px(3),
                        bottom: rect.bottom - self.px(2),
                    },
                    self.px(12),
                    SOFT,
                );
                if focused {
                    fill_round(
                        dc,
                        RECT {
                            left: rect.left + self.px(7),
                            top: rect.top + self.px(18),
                            right: rect.left + self.px(10),
                            bottom: rect.bottom - self.px(18),
                        },
                        self.px(3),
                        GREEN,
                    );
                }
            }
            let left = rect.left + self.px(PAD_DIP);
            let right = rect.right - self.px(12);
            let line_height = self.px(19);
            let title = RECT {
                left,
                right,
                top: rect.top + self.px(3),
                bottom: rect.top + self.px(3) + 2 * line_height,
            };
            let stacked = if matches!(self.rows[i], Row::Event(_)) {
                task.stacked_range((right - left) * 96 / self.dpi as i32)
            } else {
                None
            };
            let after_title = if stacked.is_some() {
                let line = RECT {
                    bottom: title.top + line_height,
                    ..title
                };
                draw_text(
                    dc,
                    task.title(),
                    line,
                    self.regular,
                    INK,
                    DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                );
                line.bottom
            } else {
                draw_title(dc, task.title(), title, self.regular, line_height)
            };
            let detail = RECT {
                left,
                right,
                top: after_title + self.px(3),
                bottom: after_title + self.px(20),
            };
            let timing = stacked.unwrap_or_else(|| {
                let text = match self.rows[i] {
                    Row::Project(index) => {
                        self.agenda.project_tasks[index].summary(&self.actions, &self.today)
                    }
                    Row::Event(_) => task.timing(),
                };
                (text, String::new())
            });
            let draw_line = |text: &str, rect| {
                draw_text(
                    dc,
                    text,
                    rect,
                    self.small,
                    if selected { GREEN } else { MUTED },
                    DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            };
            draw_line(&timing.0, detail);
            if !timing.1.is_empty() {
                draw_line(
                    &timing.1,
                    RECT {
                        top: detail.top + line_height,
                        bottom: detail.bottom + line_height,
                        ..detail
                    },
                );
            }
            if !selected {
                fill(
                    dc,
                    RECT {
                        left,
                        right,
                        top: rect.bottom - 1,
                        bottom: rect.bottom,
                    },
                    LINE,
                );
            }
            return;
        }
        let id = item.CtlID as u16;
        if matches!(id, AGENDA | PROJECTS | EXPORT | ASSISTANT) {
            let (page, label) = match id {
                ASSISTANT => (Page::Assistant, "助手"),
                AGENDA => (Page::Agenda, "日程"),
                PROJECTS => (Page::Projects, "项目"),
                _ => (Page::Export, "导出"),
            };
            let active = self.page == page;
            fill(dc, rect, if selected { TRACK } else { PAPER });
            draw_text(
                dc,
                label,
                rect,
                match rect.right - rect.left {
                    width if width < self.px(28) => self.small,
                    width if width < self.px(36) => self.action,
                    _ => self.heading,
                },
                if active { INK } else { MUTED },
                DT_SINGLELINE | DT_VCENTER | DT_CENTER,
            );
            if active {
                let center = (rect.left + rect.right) / 2;
                fill_round(
                    dc,
                    RECT {
                        left: center - self.px(10),
                        right: center + self.px(10),
                        top: rect.bottom - self.px(4),
                        bottom: rect.bottom - self.px(1),
                    },
                    self.px(3),
                    GREEN,
                );
            }
            if focused && item.itemState.0 & ODS_NOFOCUSRECT.0 == 0 {
                unsafe {
                    let _ = DrawFocusRect(dc, &rect);
                }
            }
            return;
        }
        let tab = TABS.iter().position(|tab| *tab == id);
        let (label, color, back, surface) = if let Some(index) = tab {
            (
                if rect.right - rect.left < self.px(45) {
                    ["待办", "安排", "待核", "自愿"][index]
                } else {
                    TAB_LABELS[index]
                },
                if index == self.tab { GREEN } else { MUTED },
                if index == self.tab {
                    SOFT
                } else if selected {
                    STROKE
                } else {
                    TRACK
                },
                TRACK,
            )
        } else if id == ORIGIN {
            let caption=if rect.right-rect.left<self.px(60) {"原文"} else {"查看原文"};
            if item.itemState.0 & ODS_DISABLED.0 != 0 {
                (caption, MUTED, TRACK, PAPER)
            } else {
                (
                    caption,
                    GREEN,
                    if selected { STROKE } else { SOFT },
                    PAPER,
                )
            }
        } else if id == HISTORY {
            (
                match (self.show_submitted, rect.right - rect.left < self.px(60)) {
                    (true, true) => "返回",
                    (true, false) => "返回待办",
                    (false, true) => "记录",
                    (false, false) => "处理记录",
                },
                GREEN,
                if selected { STROKE } else { SOFT },
                PAPER,
            )
        } else if matches!(
            id,
            TODAY
                | TOMORROW
                | SUBMIT
                | WORK
                | task_menu::MENU
                | task_menu::SAVE
                | task_menu::CANCEL
                | calendar::ALL
                | calendar::TODAY
                | calendar::PREVIOUS
                | calendar::NEXT
        ) {
            let label = match id {
                task_menu::MENU => "操作",
                task_menu::SAVE => match self.editor.as_ref().map(|e| e.action) {
                    Some("deadline") => "设截止",
                    Some("defer") => "确认延后",
                    _ => "设动手日",
                },
                task_menu::CANCEL => "取消",
                calendar::ALL => "全部",
                calendar::TODAY => "今天",
                calendar::PREVIOUS => "‹",
                calendar::NEXT => "›",
                TODAY
                    if !self.show_submitted
                        && self
                            .selected_project_task()
                            .is_some_and(|task| task.status(&self.actions) == Status::Review) =>
                {
                    if rect.right - rect.left < self.px(75) {
                        "认领"
                    } else {
                        "确认我负责"
                    }
                }
                TODAY if rect.right - rect.left < self.px(75) => "今天处理",
                TODAY => "安排到今天",
                TOMORROW => "明天处理",
                WORK => "工作底稿",
                _ => "已提交",
            };
            if id == calendar::ALL && self.schedule_day.is_none() || id == task_menu::SAVE {
                (label, WHITE, GREEN, PAPER)
            } else if item.itemState.0 & ODS_DISABLED.0 != 0 {
                (label, MUTED, DISABLED, PAPER)
            } else {
                (label, GREEN, if selected { STROKE } else { SOFT }, PAPER)
            }
        } else {
            (
                if self.exit_hint { "忙碌" } else { "更多" },
                MUTED,
                if selected { STROKE } else { PAPER },
                PAPER,
            )
        };
        fill(dc, rect, surface);
        let shape = if tab.is_some() {
            RECT {
                left: rect.left + self.px(1),
                right: rect.right - self.px(1),
                ..rect
            }
        } else {
            rect
        };
        fill_round(dc, shape, self.px(7), back);
        draw_text(
            dc,
            label,
            rect,
            self.action,
            color,
            DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX,
        );
        if focused && item.itemState.0 & ODS_NOFOCUSRECT.0 == 0 {
            let inner = RECT {
                left: rect.left + 3,
                top: rect.top + 3,
                right: rect.right - 3,
                bottom: rect.bottom - 3,
            };
            unsafe {
                let _ = DrawFocusRect(dc, &inner);
            }
        }
    }
}

fn forget_origin(window: HWND) {
    APP.with(|state| {
        if let Ok(mut state) = state.try_borrow_mut()
            && let Some(app) = state.as_mut()
            && app.origin_window == Some(window)
        {
            app.origin_window = None;
        }
    });
}

impl Drop for Sidebar {
    fn drop(&mut self) {
        for font in [self.regular, self.small, self.heading, self.action] {
            drop_font(font);
        }
    }
}

fn paint_surface(window: HWND, dc: HDC) {
    let mut rect = RECT::default();
    if unsafe { GetClientRect(window, &mut rect) }.is_err() {
        return;
    }
    fill(dc, rect, PAPER);
    unsafe {
        let edge = CreateSolidBrush(STROKE);
        FrameRect(dc, &rect, edge);
        let _ = DeleteObject(edge.into());
    }
    let dpi = unsafe { GetDpiForWindow(window) }.max(96) as i32;
    let px = |dip| dip * dpi / 96;
    let line = px(HEADER_DIP) - 1;
    fill(
        dc,
        RECT {
            left: 1,
            right: rect.right - 1,
            top: line,
            bottom: line + 1,
        },
        LINE,
    );
}

// This menu belongs to our sidebar window. The launcher cannot survive
// process exit, and neither action controls the scheduled agenda task.
fn sidebar_menu(window: HWND) -> windows::core::Result<()> {
    let Some((button, busy, editing_date)) = APP.with(|state| {
        let state = state.try_borrow().ok()?;
        let app = state
            .as_ref()
            .filter(|a| a.panel_state == PanelState::Open)?;
        Some((app.ui.close, app.exit_busy(), app.editor.is_some()))
    }) else {
        return Ok(());
    };
    let reason = if editing_date {
        Some(w!("请先确认或取消选日"))
    } else if project_pane::editing() {
        Some(w!("请先保存或取消项目编辑"))
    } else if busy {
        Some(w!("请等待当前操作完成"))
    } else {
        None
    };
    let enabled = if reason.is_none() {
        MF_STRING
    } else {
        MF_GRAYED
    };
    let mut rect = RECT::default();
    unsafe {
        GetWindowRect(button, &mut rect)?;
        let menu = CreatePopupMenu()?;
        let result = (|| -> windows::core::Result<i32> {
            AppendMenuW(menu, MF_STRING, 1, w!("收起侧栏，保留当前页面"))?;
            AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())?;
            if let Some(reason) = reason {
                AppendMenuW(menu, MF_GRAYED, 0, reason)?;
            }
            AppendMenuW(menu, enabled, 2, w!("停止面板读取，保留侧栏进程和入口"))?;
            AppendMenuW(menu, enabled, 3, w!("退出侧栏进程，入口随之关闭"))?;
            AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())?;
            AppendMenuW(menu, MF_GRAYED, 0, w!("以上操作不影响项目跟踪和早晚调度"))?;
            Ok(TrackPopupMenu(
                menu,
                TPM_RIGHTALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
                rect.right,
                rect.bottom,
                Some(0),
                window,
                None,
            )
            .0)
        })();
        let _ = DestroyMenu(menu);
        // TrackPopupMenu runs a nested message loop. Do not hold a RefCell
        // borrow across it and recheck current state before acting.
        match result? {
            3 => PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0))?,
            choice @ (1 | 2) => APP.with(|state| {
                if let Ok(mut state) = state.try_borrow_mut()
                    && let Some(app) = state.as_mut()
                    && app.panel_state == PanelState::Open
                {
                    if choice == 1 {
                        app.change_panel_state(PanelState::Collapsed);
                    } else {
                        app.stop_panel();
                    }
                }
            }),
            _ => {}
        }
    }
    Ok(())
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Showing or resizing a window can request paint while layout holds app state.
    match message {
        WM_COMMAND if wparam.0 == task_menu::MENU as usize => {
            if task_menu::show(window, None).is_err() {
                task_menu::failed();
            }
            return LRESULT(0);
        }
        WM_CONTEXTMENU
            if APP.with(|s| {
                s.try_borrow().ok().is_some_and(|s| {
                    s.as_ref()
                        .is_some_and(|a| a.ui.list.0 as usize == wparam.0 && a.tab == 0)
                })
            }) =>
        {
            if task_menu::show(window, Some((HWND(wparam.0 as *mut _), lparam))).is_err() {
                task_menu::failed();
            }
            return LRESULT(0);
        }
        WM_COMMAND if wparam.0 == CLOSE as usize => {
            if sidebar_menu(window).is_err() {
                APP.with(|state| {
                    if let Ok(state) = state.try_borrow()
                        && let Some(app) = state.as_ref()
                    {
                        app.origin_status("无法打开侧栏菜单，请重试");
                    }
                });
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            APP.with(|state| {
                if let Ok(mut state) = state.try_borrow_mut()
                    && let Some(app) = state.as_mut()
                    && !app.exiting
                    && app.window == window
                    && app.stamp.is_some()
                {
                    app.position_before_destroy = Some(app.position());
                }
            });
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(window, &mut paint) };
            paint_surface(window, dc);
            unsafe {
                let _ = EndPaint(window, &paint);
            }
            return LRESULT(0);
        }
        WM_ERASEBKGND | WM_PRINTCLIENT => {
            paint_surface(window, HDC(wparam.0 as *mut _));
            return LRESULT(1);
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORLISTBOX => {
            let dc = HDC(wparam.0 as *mut _);
            let control_id = unsafe { GetDlgCtrlID(HWND(lparam.0 as *mut _)) };
            let color = if message == WM_CTLCOLORSTATIC && control_id != i32::from(DETAIL) {
                PAPER
            } else {
                WHITE
            };
            let text = if message == WM_CTLCOLORSTATIC && control_id != i32::from(DETAIL) {
                MUTED
            } else {
                INK
            };
            return unsafe {
                SetTextColor(dc, text);
                SetBkColor(dc, color);
                SetDCBrushColor(dc, color);
                LRESULT(GetStockObject(DC_BRUSH).0 as isize)
            };
        }
        _ => {}
    }
    let handled = APP.with(|state| {
        let mut state = state.try_borrow_mut().ok()?;
        let app = state.as_mut()?;
        match message {
            WM_SIZE | WM_DPICHANGED => app.layout(),
            WM_CLOSE => {
                if app.exit_busy() || project_pane::editing() {
                    app.show_exit_busy();
                } else {
                    app.exiting = true;
                    unsafe {
                        let _ = DestroyWindow(window);
                    }
                }
            }
            WM_TIMER if wparam.0 == FOLLOW_TIMER => app.heartbeat(),
            WM_TIMER if wparam.0 == FALLBACK_TIMER => app.reposition(false),
            WM_TIMER if wparam.0 == DRAG_TIMER => {
                if app.dock.drag_tick() {
                    app.reposition(false);
                }
            }
            DOCK_CHANGED => {
                app.dock.clear_pending_event();
                app.reposition(false);
            }
            WM_NOTIFY if wparam.0 == calendar::DAY as usize && lparam.0 != 0 => {
                let notification = unsafe { &*(lparam.0 as *const NMHDR) };
                if notification.hwndFrom == app.ui.day
                    && notification.code == DTN_DATETIMECHANGE
                    && app.page == Page::Agenda
                    && app.tab == 1
                    && app.panel_state == PanelState::Open
                    && let Ok(day) = calendar::read_day(app.ui.day)
                {
                    app.set_day_filter(Some(day));
                }
            }
            WM_COMMAND => {
                if app.panel_state != PanelState::Open {
                    return Some(LRESULT(0));
                }
                let id = wparam.0 as u16;
                if id != ITEMS && (wparam.0 >> 16) as u32 != BN_CLICKED {
                    return None;
                }
                if matches!(id, AGENDA | PROJECTS | EXPORT | ASSISTANT) {
                    app.select_page(match id {
                        ASSISTANT => Page::Assistant,
                        AGENDA => Page::Agenda,
                        PROJECTS => Page::Projects,
                        _ => Page::Export,
                    });
                } else if app.page != Page::Agenda {
                    return None;
                } else if matches!(
                    id,
                    calendar::ALL | calendar::TODAY | calendar::PREVIOUS | calendar::NEXT
                ) {
                    app.calendar_command(id);
                } else if id == task_menu::SAVE {
                    app.confirm_date();
                } else if id == task_menu::CANCEL {
                    app.editor = None;
                    app.layout();
                    app.update_origin_availability();
                    set_text(app.ui.status, "");
                } else if id == ORIGIN {
                    app.request_origin(false);
                } else if id == TODAY {
                    let action = if app
                        .selected_project_task()
                        .is_some_and(|task| task.status(&app.actions) == Status::Review)
                    {
                        "claim"
                    } else {
                        "today"
                    };
                    app.task_action(action);
                } else if id == TOMORROW {
                    app.task_action("tomorrow");
                } else if id == SUBMIT {
                    app.task_action("submit");
                } else if id == WORK {
                    app.task_action("work");
                } else if id == HISTORY && app.tab == 0 && app.editor.is_none() {
                    app.show_submitted = !app.show_submitted;
                    set_text(app.ui.status, "");
                    app.refresh_rows(None);
                } else if id == ITEMS && (wparam.0 >> 16) as u32 == LBN_DBLCLK {
                    app.request_origin(true);
                } else if id == ITEMS && (wparam.0 >> 16) as u32 == LBN_SELCHANGE {
                    app.update_origin_availability();
                } else if let Some(index) = TABS.iter().position(|tab| *tab == id) {
                    app.editor = None;
                    app.tab = index;
                    app.show_submitted = false;
                    set_text(app.ui.status, "");
                    set_text(app.ui.updated, &app.agenda.updated_caption(index == 0));
                    app.refresh_rows(None);
                    app.layout();
                }
            }
            WM_DRAWITEM => {
                app.draw(unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) });
                return Some(LRESULT(1));
            }
            _ => return None,
        }
        Some(LRESULT(0))
    });
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(window, message, wparam, lparam) })
}

unsafe extern "system" fn launcher_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if message == WM_LBUTTONUP {
        APP.with(|state| {
            if let Ok(mut state) = state.try_borrow_mut() {
                if let Some(app) = state.as_mut() {
                    app.change_panel_state(app.panel_state.after_launcher_click());
                }
            }
        });
        return LRESULT(0);
    }
    if message == WM_PAINT {
        let mut paint = PAINTSTRUCT::default();
        let dc = unsafe { BeginPaint(window, &mut paint) };
        APP.with(|state| {
            if let Ok(state) = state.try_borrow() {
                if let Some(app) = state.as_ref() {
                    let mut rect = RECT::default();
                    let _ = unsafe { GetClientRect(window, &mut rect) };
                    fill(dc, rect, CAPTION);
                    let inset = app.px(2);
                    fill_round(
                        dc,
                        RECT {
                            left: rect.left + inset,
                            top: rect.top + inset,
                            right: rect.right - inset,
                            bottom: rect.bottom - inset,
                        },
                        app.px(6),
                        match app.panel_state {
                            PanelState::Standby => GREEN,
                            PanelState::Collapsed => PAPER,
                            PanelState::Open => SOFT,
                        },
                    );
                    draw_text(
                        dc,
                        app.panel_state.caption(),
                        rect,
                        app.small,
                        if app.panel_state == PanelState::Standby {
                            WHITE
                        } else {
                            GREEN
                        },
                        DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX,
                    );
                }
            }
        });
        let _ = unsafe { EndPaint(window, &paint) };
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn run_task_action(id: &str, action: &str) -> Result<(), String> {
    let output = Command::new("pwsh.exe")
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(project().join("scripts/project-task-action.ps1"))
        .args(["-TaskId", id, "-Action", action])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|_| "无法启动任务状态脚本".to_owned())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(if action == "work" {
            "打开工作底稿失败，请重试"
        } else {
            "保存任务状态失败，请重试"
        }
        .into())
    }
}

fn today() -> String {
    day_after(0)
}

fn day_after(days: i64) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);
    origin::china_time(millis + days * 86_400_000)
        .and_then(|time| time.get(..10).map(str::to_owned))
        .unwrap_or_default()
}

fn create_font(height: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Microsoft YaHei UI"),
        )
    }
}

fn drop_font(font: HFONT) {
    if !font.is_invalid() {
        unsafe {
            let _ = DeleteObject(font.into());
        }
    }
}

fn draw_text(
    dc: HDC,
    text: &str,
    rect: RECT,
    font: HFONT,
    color: COLORREF,
    flags: DRAW_TEXT_FORMAT,
) {
    let mut units: Vec<_> = text.encode_utf16().take(512).collect();
    draw_units(dc, &mut units, rect, font, color, flags);
}

fn draw_units(
    dc: HDC,
    units: &mut [u16],
    mut rect: RECT,
    font: HFONT,
    color: COLORREF,
    flags: DRAW_TEXT_FORMAT,
) {
    unsafe {
        let old = SelectObject(dc, font.into());
        SetTextColor(dc, color);
        SetBkMode(dc, TRANSPARENT);
        let _ = DrawTextW(dc, units, &mut rect, flags | DT_NOPREFIX);
        SelectObject(dc, old);
    }
}

fn draw_title(dc: HDC, text: &str, rect: RECT, font: HFONT, line_height: i32) -> i32 {
    let mut units: Vec<_> = text.encode_utf16().take(512).collect();
    let mut fit = 0;
    let mut size = SIZE::default();
    let measured = unsafe {
        let old = SelectObject(dc, font.into());
        let result = GetTextExtentExPointW(
            dc,
            PCWSTR(units.as_ptr()),
            units.len() as i32,
            rect.right - rect.left,
            Some(&mut fit),
            None,
            &mut size,
        );
        SelectObject(dc, old);
        result.as_bool()
    };
    let mut split = fit.max(0) as usize;
    if units
        .get(split)
        .is_some_and(|unit| (0xDC00..=0xDFFF).contains(unit))
    {
        split = split.saturating_sub(1);
    }
    let flags = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
    if !measured || split == 0 || split >= units.len() {
        let top = rect.top + line_height / 3;
        let bottom = top + line_height;
        draw_units(
            dc,
            &mut units,
            RECT {
                top,
                bottom,
                ..rect
            },
            font,
            INK,
            flags,
        );
        return bottom;
    }

    let (first, second) = units.split_at_mut(split);
    let middle = rect.top + line_height;
    draw_units(
        dc,
        first,
        RECT {
            bottom: middle,
            ..rect
        },
        font,
        INK,
        flags,
    );
    draw_units(
        dc,
        second,
        RECT {
            top: middle,
            ..rect
        },
        font,
        INK,
        flags,
    );
    rect.bottom
}

fn fill(dc: HDC, rect: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

fn fill_round(dc: HDC, rect: RECT, radius: i32, color: COLORREF) {
    unsafe {
        let region =
            CreateRoundRectRgn(rect.left, rect.top, rect.right, rect.bottom, radius, radius);
        let brush = CreateSolidBrush(color);
        let _ = FillRgn(dc, region, brush);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(region.into());
    }
}

fn place(window: HWND, x: i32, y: i32, width: i32, height: i32) {
    let _ = unsafe {
        SetWindowPos(
            window,
            None,
            x,
            y,
            width.max(1),
            height.max(1),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW,
        )
    };
}

fn restore_list_position(list: HWND, old_row: isize, old_top: isize, row: usize) {
    let mut rect = RECT::default();
    let height = send(list, LB_GETITEMHEIGHT, 0, 0).0;
    if old_row < old_top
        || old_top < 0
        || height <= 0
        || unsafe { GetClientRect(list, &mut rect) }.is_err()
    {
        return;
    }
    let offset = old_row - old_top;
    if offset * height < rect.bottom as isize {
        send(list, LB_SETTOPINDEX, row.saturating_sub(offset as usize), 0);
    }
}

fn send(window: HWND, message: u32, wparam: usize, lparam: isize) -> LRESULT {
    unsafe { SendMessageW(window, message, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }
}

fn set_visible(window: HWND, visible: bool) {
    unsafe {
        if (GetWindowLongW(window, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0) != visible {
            let _ = ShowWindow(window, if visible { SW_SHOWNA } else { SW_HIDE });
        }
    }
}

fn set_enabled(window: HWND, enabled: bool) {
    unsafe {
        let _ = EnableWindow(window, enabled);
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16()
        .filter(|unit| *unit != 0)
        .chain([0])
        .collect()
}

fn set_text(window: HWND, text: &str) {
    let units = wide(text);
    let _ = unsafe { SetWindowTextW(window, PCWSTR(units.as_ptr())) };
}

#[cfg(test)]
mod task_controls_tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

    struct HiddenWindow(HWND);
    impl Drop for HiddenWindow {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    fn hidden_window(instance: HINSTANCE) -> HiddenWindow {
        // Own hidden controls only: no desktop enumeration, focus change or WeChat access.
        HiddenWindow(unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("sidebar task fixture"),
                WS_POPUP,
                0,
                0,
                WIDTH_DIP,
                570,
                None,
                None,
                Some(instance),
                None,
            )
            .unwrap()
        })
    }

    fn text(window: HWND) -> String {
        let mut buffer = vec![0; unsafe { GetWindowTextLengthW(window) } as usize + 1];
        let len = unsafe { GetWindowTextW(window, &mut buffer) } as usize;
        String::from_utf16_lossy(&buffer[..len])
    }

    fn hidden_app(initial: PanelState) -> (HiddenWindow, HiddenWindow, Sidebar) {
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
        let window = hidden_window(instance);
        let launcher = hidden_window(instance);
        let app = Sidebar::new(
            window.0,
            launcher.0,
            instance,
            SidebarSession {
                panel_state: initial,
                position: None,
                page: Page::Agenda,
                task_result: None,
                origin_result: None,
            },
        )
        .unwrap();
        (window, launcher, app)
    }

    #[test]
    fn single_instance_commands_use_only_the_hidden_fixture_and_refuse_exit_while_busy() {
        use instance::Mode;
        use std::time::{Duration, Instant};
        const KEY: &str = "WECHAT_SIDEBAR_TEST_TOKEN";
        if let Ok(token) = std::env::var(KEY) {
            assert!(token.starts_with("fixture-"));
            let _guard = instance::single(&token).unwrap().unwrap();
            let _control = instance::listen(&token).unwrap();
            let (window, _launcher, mut app) = hidden_app(PanelState::Collapsed);
            let (_tx, rx) = mpsc::channel();
            app.task_result = Some(rx);
            APP.with(|state| *state.borrow_mut() = Some(app));
            let mut msg = MSG::default();
            let start = Instant::now();
            loop {
                assert!(start.elapsed() < Duration::from_secs(15));
                if unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    if msg.hwnd == window.0 && msg.message == WM_CLOSE {
                        APP.with(|state| assert!(!state.borrow().as_ref().unwrap().exit_busy()));
                        break;
                    }
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
                APP.with(|state| {
                    let mut state = state.borrow_mut();
                    let app = state.as_mut().unwrap();
                    if app.panel_state == PanelState::Open {
                        app.task_result = None;
                    }
                });
            }
            assert_hidden_host(window.0);
            APP.with(|state| state.borrow_mut().take());
            return;
        }
        let token = format!("fixture-{:016x}", getrandom::u64().unwrap());
        assert_eq!(instance::dispatch(&token, Mode::Status).unwrap(), 3);
        assert_eq!(instance::dispatch(&token, Mode::Exit).unwrap(), 0);
        let mut child=Command::new(std::env::current_exe().unwrap())
            .creation_flags(CREATE_NO_WINDOW).env(KEY,&token)
            .args(["--exact","sidebar::task_controls_tests::single_instance_commands_use_only_the_hidden_fixture_and_refuse_exit_while_busy"])
            .spawn().unwrap();
        let (pid, value, _process) = instance::request(&token, Mode::Status).unwrap();
        assert_eq!(pid, child.id());
        assert_eq!(value, 2 | 8);
        assert!(instance::single(&token).unwrap().is_none());
        assert_eq!(instance::dispatch(&token, Mode::Exit).unwrap(), 4);
        assert_eq!(
            instance::request(&token, Mode::Background).unwrap().1,
            2 | 8
        );
        assert_eq!(instance::request(&token, Mode::Open).unwrap().1 & 7, 1);
        let start = Instant::now();
        while instance::request(&token, Mode::Status).unwrap().1 != 1 {
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(instance::request(&token, Mode::Background).unwrap().1, 1);
        assert_eq!(instance::dispatch(&token, Mode::Exit).unwrap(), 0);
        assert!(child.wait().unwrap().success());
        assert_eq!(instance::dispatch(&token, Mode::Status).unwrap(), 3);
        assert!(instance::single(&token).unwrap().is_some());
    }

    struct TestAgenda(PathBuf);
    impl TestAgenda {
        fn new() -> Self {
            let root = project_files().join(".tmp").canonicalize().unwrap();
            let dir = root.join(format!(
                "sidebar-actions-{:016x}",
                getrandom::u64().unwrap()
            ));
            fs::create_dir(&dir).unwrap();
            let fixture = Self(dir);
            fixture.write(serde_json::json!({
                "updated":"fixture","events":[
                    {"id":"first","title":"上午","category":"安排","date":today()},
                    {"id":"second","title":"明天","category":"安排","date":day_after(1)},
                    {"id":"third","title":"下午","category":"安排","date":today()},
                    {"id":"extra","title":"选修","category":"自愿","date":today()}
                ],
                "project_tasks":[{"id":"c".repeat(64),"project":"测试项目","title":"合成任务",
                    "category":"待确认","ownership":"review","evidence_status":"open","date":"2026-11-26",
                    "next_step":"整理","personal":{"status":"open","ownership":"review","needs_review":true}}]
            }));
            fixture
        }
        fn write(&self, value: serde_json::Value) {
            fs::write(
                self.0.join("agenda.json"),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
        }
    }
    impl Drop for TestAgenda {
        fn drop(&mut self) {
            if self.0.canonicalize().is_ok_and(|p| p == self.0)
                && self
                    .0
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("sidebar-actions-")
            {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn both_clocks_fit_the_native_schedule_rows_on_narrow_and_normal_panels() {
        let (window, _launcher, mut app) = hidden_app(PanelState::Open);
        app.tab = 1;
        app.today = "2026-12-28".into();
        let event = serde_json::json!({
            "title":"跨年培训","date":"2026-12-30","time":"09:00",
            "end_date":"2027-01-02","end_time":"11:20","group":"通知群"
        });
        app.agenda.events = (0..16)
            .map(|_| serde_json::from_value(event.clone()).unwrap())
            .collect();
        app.refresh_rows(None);
        for width in [155, WIDTH_DIP] {
            place(app.window, 0, 0, app.px(width), app.px(400));
            app.layout();
            let mut bounds = RECT::default();
            unsafe { GetClientRect(app.ui.list, &mut bounds) }.unwrap();
            let available = bounds.right - app.px(PAD_DIP) - app.px(12);
            let event = app.selected_task().unwrap();
            let lines = if let Some((a, b)) = event.stacked_range(available * 96 / app.dpi as i32) {
                vec![a, b]
            } else {
                vec![event.timing()]
            };
            for line in lines {
                let stamp = line.split(" · ").next().unwrap();
                let stamp = if stamp == line {
                    stamp.to_owned()
                } else {
                    format!("{stamp}…")
                };
                let mut label: Vec<_> = stamp.encode_utf16().collect();
                let mut rect = RECT::default();
                unsafe {
                    let dc = GetDC(Some(app.ui.list));
                    assert!(!dc.is_invalid());
                    let prior = SelectObject(dc, app.small.into());
                    DrawTextW(
                        dc,
                        &mut label,
                        &mut rect,
                        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
                    );
                    SelectObject(dc, prior);
                    ReleaseDC(Some(app.ui.list), dc);
                }
                assert!(
                    rect.right > 0 && rect.right <= available,
                    "{stamp}: {} > {available}",
                    rect.right
                );
            }
        }
        assert_hidden_host(window.0);
    }

    #[test]
    fn schedule_tab_click_and_reopen_preserve_an_ongoing_event_after_reordering() {
        let input = TestAgenda::new();
        let write = |inserts: usize| {
            let mut events: Vec<_> = (0..18 + inserts).map(|i| {
                serde_json::json!({"id":format!("item-{i}"), "title":"其他安排", "date":today()})
            }).collect();
            events.insert(
                6 + inserts,
                serde_json::json!({"id":"trip","title":"多日活动",
                "date":day_after(-1),"time":"14:00","end_date":day_after(1),"end_time":"09:30"}),
            );
            events.push(serde_json::json!({"id":"past","title":"过期活动","date":day_after(-2),"end_date":day_after(-1)}));
            events.push(serde_json::json!({"id":"optional","title":"自愿参加","category":"自愿","date":day_after(-1),"end_date":day_after(1)}));
            input.write(serde_json::json!({"updated":"fixture","events":events}));
        };
        write(0);
        let (window, launcher, mut app) = hidden_app(PanelState::Open);
        app.agenda_dir = input.0.clone();
        app.refresh_agenda();
        let schedule = app.ui.tabs[1];
        let id = unsafe { GetDlgCtrlID(schedule) };
        assert_ne!(id, unsafe { GetDlgCtrlID(app.ui.assistant) });
        APP.with(|state| *state.borrow_mut() = Some(app));
        unsafe {
            window_proc(
                window.0,
                WM_COMMAND,
                WPARAM(id as usize),
                LPARAM(schedule.0 as isize),
            );
        }
        let mut app = APP.with(|state| state.borrow_mut().take().unwrap());
        assert!(app.page == Page::Agenda && app.tab == 1);
        assert_eq!(app.rows.len(), 19);
        app.calendar_command(calendar::TODAY);
        assert_eq!(app.rows.len(), 19);
        send(app.ui.list, LB_SETCURSEL, 6, 0);
        send(app.ui.list, LB_SETTOPINDEX, 5, 0);
        let previous = app.position();
        assert_eq!(previous.id.as_deref(), Some("trip"));
        app.change_panel_state(PanelState::Collapsed);
        write(3);
        app.change_panel_state(PanelState::Open);
        let current = app.position();
        assert_eq!(current.id, previous.id);
        assert_eq!(current.row, previous.row + 3);
        assert_eq!(current.row - current.top, previous.row - previous.top);
        let row = current.row as usize;
        let mut caption = vec![0u16; send(app.ui.list, LB_GETTEXTLEN, row, 0).0 as usize + 1];
        send(app.ui.list, LB_GETTEXT, row, caption.as_mut_ptr() as isize);
        let label = String::from_utf16_lossy(&caption);
        assert!(label.contains("14:00–") && label.contains("09:30"));
        app.calendar_command(calendar::NEXT);
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.position().id, previous.id);
        app.calendar_command(calendar::NEXT);
        assert!(app.rows.is_empty());
        app.tab = 3;
        app.refresh_rows(None);
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.position().id.as_deref(), Some("optional"));
        app.agenda.events.push(
            serde_json::from_value(serde_json::json!({
                "id":"yesterday","title":"已结束","date":day_after(-1),"category":"自愿"
            }))
            .unwrap(),
        );
        app.today = day_after(-1);
        app.refresh_rows(None);
        assert_eq!(app.rows.len(), 2);
        input.write(serde_json::json!({"incomplete":true}));
        app.refresh_agenda();
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.position().id.as_deref(), Some("optional"));
        assert!(text(app.ui.updated).contains("保留原安排"));
        assert_hidden_host(window.0);
        assert_hidden_host(launcher.0);
    }

    #[test]
    fn schedule_filters_preserve_the_day_and_selected_id_across_recreation() {
        let input = TestAgenda::new();
        let (window, _launcher, mut app) = hidden_app(PanelState::Open);
        app.agenda_dir = input.0.clone();
        app.tab = 1;
        app.refresh_agenda();
        app.layout();
        assert_eq!(app.rows.len(), 3);
        app.calendar_command(calendar::TODAY);
        assert_eq!(app.rows.len(), 2);
        app.calendar_command(calendar::NEXT);
        assert_eq!(app.selected_task().unwrap().title, "明天");
        app.calendar_command(calendar::PREVIOUS);
        send(app.ui.list, LB_SETCURSEL, 1, 0);
        let position = app.position();
        let (other, _button, mut restored) = hidden_app(PanelState::Open);
        restored.agenda_dir = input.0.clone();
        restored.restore_position(Some(position));
        assert_eq!(restored.tab, 1);
        assert_eq!(restored.selected_task().unwrap().title, "下午");
        assert_eq!(calendar::read_day(restored.ui.day).unwrap(), today());
        assert_eq!(restored.rows.len(), 2);
        restored.calendar_command(calendar::ALL);
        assert_eq!(restored.rows.len(), 3);
        restored.calendar_command(calendar::PREVIOUS);
        assert!(restored.rows.is_empty());
        assert_eq!(restored.empty_label(), "当天暂无安排");
        let visible = |w| unsafe { GetWindowLongW(w, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 };
        for width in [155, WIDTH_DIP] {
            place(app.window, 0, 0, app.px(width), app.px(331));
            for page in [Page::Agenda, Page::Export, Page::Projects, Page::Assistant] {
                app.page = page;
                app.layout();
                for control in [
                    app.ui.day,
                    app.ui.previous,
                    app.ui.next,
                    app.ui.jump_today,
                    app.ui.all_dates,
                ] {
                    assert_eq!(visible(control), page == Page::Agenda);
                    assert!(window_size_for_test(control).0 > 0);
                }
                assert!(!visible(app.ui.save));
                assert!(!visible(app.ui.time));
            }
        }
        assert_hidden_host(window.0);
        assert_hidden_host(other.0);
    }

    fn window_size_for_test(control: HWND) -> (i32, i32) {
        let mut rect = RECT::default();
        unsafe {
            GetWindowRect(control, &mut rect).unwrap();
        }
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    #[test]
    fn hidden_task_commands_save_reopen_and_reject_stale_changes() {
        let input = TestAgenda::new();
        let (window, _button, mut app) = hidden_app(PanelState::Open);
        app.agenda_dir = input.0.clone();
        app.refresh_agenda();
        let wait = |app: &mut Sidebar| {
            let start = std::time::Instant::now();
            assert!(app.task_result.is_some(), "{}", text(app.ui.status));
            assert!(app.exit_busy());
            while app.task_result.is_some() {
                assert!(start.elapsed().as_secs() < 30);
                app.receive_task_action();
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            assert!(app.actions_readable);
            assert_hidden_host(window.0);
        };
        assert_eq!(text(app.ui.today), "确认我负责");
        assert!(!unsafe { IsWindowEnabled(app.ui.submit) }.as_bool());
        app.task_action("complete");
        assert!(app.task_result.is_none());
        app.task_action("claim");
        wait(&mut app);
        assert_eq!(
            app.selected_project_task().unwrap().status(&app.actions),
            Status::Mine,
            "{}",
            text(app.ui.status)
        );
        for (action, days) in [("plan", 2), ("defer", 3), ("deadline", 5)] {
            app.task_action(action);
            assert!(app.editor.is_some() && app.exit_busy());
            if action == "defer" {
                calendar::set_day(app.ui.date, &today());
                app.confirm_date();
                assert!(app.editor.is_some() && app.task_result.is_none());
            }
            if action == "deadline" {
                assert_eq!(calendar::read_time(app.ui.time).unwrap(), None);
                calendar::set_time(app.ui.time, Some("10:30"));
                place(app.window, 0, 0, app.px(155), app.px(331));
                app.layout();
                assert!(window_size_for_test(app.ui.date).0 >= app.px(105));
            }
            calendar::set_day(app.ui.date, &day_after(days));
            app.confirm_date();
            wait(&mut app);
            let task = app.selected_project_task().unwrap();
            assert_eq!(task.task.date.as_deref(), Some("2026-11-26"));
            assert_eq!(
                task.personal["planned_date"],
                day_after(days.min(3)),
                "{}",
                text(app.ui.status)
            );
            if action == "deadline" {
                assert_eq!(task.personal["date"], day_after(5));
                assert_eq!(task.personal["time"], "10:30");
            }
        }
        app.task_action("clear-deadline");
        wait(&mut app);
        assert_eq!(
            app.selected_project_task().unwrap().personal["date"],
            "2026-11-26"
        );
        for (action, state) in [
            ("complete", Status::Completed),
            ("reopen", Status::Mine),
            ("cancel", Status::Cancelled),
            ("reopen", Status::Mine),
        ] {
            app.task_action(action);
            wait(&mut app);
            assert!(app.rows.is_empty(), "{}", text(app.ui.status));
            app.show_submitted = !state.open();
            app.refresh_rows(None);
            assert_eq!(
                app.selected_project_task().unwrap().status(&app.actions),
                state
            );
        }
        let old = app.task_target().unwrap();
        let states = input.0.join("project-task-actions.json");
        let before = fs::read(&states).unwrap();
        let path = input.0.join("agenda.json");
        let updated = fs::read_to_string(path)
            .unwrap()
            .replace("合成任务", "最新任务");
        fs::write(input.0.join("agenda.json"), updated).unwrap();
        app.choose_action(old, "cancel");
        wait(&mut app);
        assert_eq!(fs::read(&states).unwrap(), before);
        assert_eq!(app.selected_task().unwrap().title, "最新任务");
        assert!(
            text(app.ui.status).contains("重新选择"),
            "{}",
            text(app.ui.status)
        );
        app.task_action("plan");
        input.write(serde_json::json!({"updated":"next","project_tasks":[
            {"id":"d".repeat(64),"title":"另一事项","ownership":"mine","evidence_status":"open"}]}));
        app.refresh_agenda();
        assert!(app.editor.is_none() && app.task_target().is_none());
        assert!(!unsafe { IsWindowEnabled(app.ui.today) }.as_bool());
        assert_hidden_host(window.0);
    }

    #[test]
    fn collapse_keeps_current_agenda_and_stop_waits_for_work_then_clears_it() {
        let foreground = unsafe { GetForegroundWindow() };
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
        let window = hidden_window(instance);
        let launcher = hidden_window(instance);
        let (tx, rx) = mpsc::channel();
        let mut app = Sidebar::new(
            window.0,
            launcher.0,
            instance,
            SidebarSession {
                panel_state: PanelState::Open,
                position: None,
                page: Page::Agenda,
                task_result: Some(rx),
                origin_result: None,
            },
        )
        .unwrap();
        app.agenda = serde_json::from_value(serde_json::json!({
            "updated":"fixture", "events":[
                {"id":"first","title":"原事项","date":today()},
                {"id":"second","title":"跟踪中","date":day_after(1)}
            ]
        }))
        .unwrap();
        app.tab = 1;
        app.refresh_rows(None);
        send(app.ui.list, LB_SETCURSEL, 1, 0);
        assert_eq!(app.position().id.as_deref(), Some("second"));
        app.agenda.events.swap(0, 1);
        app.refresh_rows(Some("second"));
        assert_eq!(app.selected_task().unwrap().title, "跟踪中");
        app.stop_panel();
        assert_eq!(app.panel_state, PanelState::Open);
        assert_eq!(text(app.ui.close), "忙碌");
        app.change_panel_state(app.panel_state.after_launcher_click());
        assert_eq!(text(app.launcher), "展开侧栏");
        assert!(app.task_result.is_some());
        assert_eq!(app.selected_task().unwrap().title, "跟踪中");
        app.change_panel_state(app.panel_state.after_launcher_click());
        assert_eq!(text(app.launcher), "收起侧栏");
        assert_eq!(app.selected_task().unwrap().title, "跟踪中");
        assert!(tx.send(Err("测试中止".into())).is_ok());
        app.receive_task_action();
        assert!(!app.exit_busy());
        app.stop_panel();
        assert_eq!(app.panel_state, PanelState::Standby);
        assert_eq!(app.panel_state.after_launcher_click(), PanelState::Open);
        assert_eq!(text(app.launcher), "启动侧栏");
        assert!(!app.exiting && app.rows.is_empty() && app.agenda.events.is_empty());
        assert!(app.page == Page::Agenda && app.tab == 0);
        assert!(!unsafe { IsWindowVisible(window.0) }.as_bool());
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
    }

    #[test]
    fn actual_controls_show_task_details_restore_selection_and_keep_class_tabs() {
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
        let window = hidden_window(instance);
        let launcher = hidden_window(instance);
        let mut app = Sidebar::new(
            window.0,
            launcher.0,
            instance,
            SidebarSession {
                panel_state: PanelState::Open,
                position: None,
                page: Page::Agenda,
                task_result: None,
                origin_result: None,
            },
        )
        .unwrap();
        app.today = "2026-12-02".into();
        app.agenda = serde_json::from_value(serde_json::json!({
            "updated":"2026-12-02", "events":[
                {"title":"班群安排","category":"安排","group":"通知群","date":"2026-12-03"},
                {"title":"待确认安排","category":"待确认","group":"通知群"},
                {"title":"自愿活动","category":"自愿","group":"通知群","date":"2026-12-03"}
            ], "project_tasks":[
                {"id":"review","title":"别人的事项","ownership":"review","evidence_status":"open","group":"协作群"},
                {"id":"mine","title":"我的逾期事项","ownership":"mine","evidence_status":"open","date":"2026-11-30",
                 "group":"项目群","next_step":"先补签字页","requirements":["全员签字","PDF提交"]},
                {"id":"evidence","title":"已发送的周报","ownership":"mine","evidence_status":"submitted",
                 "group":"项目群","source":"本周周报已发，请查收"}
            ]
        })).unwrap();
        app.refresh_rows(None);
        assert_eq!(app.tab, 0);
        assert_eq!(send(app.ui.list, LB_GETCOUNT, 0, 0).0, 2);
        assert_eq!(app.selected_task().unwrap().id.as_deref(), Some("mine"));
        for expected in ["先补签字页", "全员签字", "PDF提交", "项目群", "已过期"] {
            assert!(text(app.ui.detail).contains(expected), "missing {expected}");
        }
        assert!(unsafe { IsWindowEnabled(app.ui.today) }.as_bool());
        assert!(unsafe { IsWindowEnabled(app.ui.submit) }.as_bool());
        assert!(!unsafe { IsWindowVisible(window.0) }.as_bool());

        app.actions =
            serde_json::from_str(r#"{"mine":{"planned_date":"2026-12-02","submitted":false}}"#)
                .unwrap();
        app.refresh_rows(Some("mine"));
        assert!(text(app.ui.detail).contains("今天处理"));
        assert!(!unsafe { IsWindowEnabled(app.ui.today) }.as_bool());
        assert!(unsafe { IsWindowEnabled(app.ui.submit) }.as_bool());

        app.actions = serde_json::from_str(r#"{"mine":{"submitted":true}}"#).unwrap();
        app.refresh_rows(Some("mine"));
        assert_eq!(send(app.ui.list, LB_GETCOUNT, 0, 0).0, 1);
        assert!(text(app.ui.detail).contains("归属待核对"));
        assert_eq!(text(app.ui.today), "确认我负责");
        assert!(unsafe { IsWindowEnabled(app.ui.today) }.as_bool());
        assert!(!unsafe { IsWindowEnabled(app.ui.submit) }.as_bool());

        app.actions =
            serde_json::from_str(r#"{"mine":{"submitted":true},"review":{"claimed":true}}"#)
                .unwrap();
        app.refresh_rows(Some("review"));
        assert_eq!(text(app.ui.today), "安排到今天");
        assert!(unsafe { IsWindowEnabled(app.ui.submit) }.as_bool());

        app.show_submitted = true;
        app.refresh_rows(None);
        assert_eq!(send(app.ui.list, LB_GETCOUNT, 0, 0).0, 2);
        assert!(text(app.ui.detail).contains("人工记录"));
        assert!(unsafe { IsWindowEnabled(app.ui.work) }.as_bool());
        assert!(!unsafe { IsWindowEnabled(app.ui.submit) }.as_bool());
        send(app.ui.list, LB_SETCURSEL, 1, 0);
        app.update_origin_availability();
        assert!(text(app.ui.detail).contains("本周周报已发，请查收"));
        assert!(text(app.ui.detail).contains("来源"));
        app.show_submitted = false;

        for tab in 1..=3 {
            app.tab = tab;
            app.refresh_rows(None);
            app.layout();
            assert_eq!(send(app.ui.list, LB_GETCOUNT, 0, 0).0, 1);
            assert_eq!(app.selected_task().unwrap().tab(), tab);
            assert!(!unsafe { IsWindowVisible(app.ui.detail) }.as_bool());
            assert!(!unsafe { IsWindowEnabled(app.ui.submit) }.as_bool());
        }

        // The host can receive an agenda result or a size change while a project is open.
        // Neither may uncover the agenda list and footer behind the embedded page.
        let styled_visible =
            |control| unsafe { GetWindowLongW(control, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 };
        for width in [155, WIDTH_DIP] {
            place(app.window, 0, 0, app.px(width), app.px(331));
            app.page = Page::Projects;
            app.layout();
            app.refresh_rows(None);
            assert!(
                styled_visible(app.ui.agenda)
                    && styled_visible(app.ui.projects)
                    && styled_visible(app.ui.export)
            );
            for control in [app.ui.list, app.ui.detail, app.ui.origin, app.ui.tabs[3]] {
                assert!(!styled_visible(control));
            }
            app.page = Page::Agenda;
            app.layout();
            assert_eq!(app.tab, 3);
            assert!(
                styled_visible(app.ui.tabs[3])
                    && styled_visible(app.ui.list)
                    && styled_visible(app.ui.export)
            );
            assert!(!styled_visible(app.ui.detail));
        }
    }
}
