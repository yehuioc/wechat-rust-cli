use super::{PAPER, place, read_mode, send, set_enabled, set_text, set_visible};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        UI::{Controls::EM_SETSEL, HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
    core::{Result, w},
};

#[path = "origin_picture.rs"]
pub(super) mod picture;
#[cfg(test)]
pub(super) static TEST_VIEW: Mutex<()> = Mutex::new(());
use super::origin::images::{Gallery, ViewItem};

pub(super) const CLASS: windows::core::PCWSTR = w!("WeChatAgendaOrigin");
const EDIT: i32 = 160;
const MODE_CHECK: i32 = 161;
const MODE_ENABLE: i32 = 162;
const MODE_STATUS: i32 = 163;

const FILE_BUTTON: i32 = 164;
const FILE_STATUS: i32 = 165;
const FILE_TIMER: usize = 166;
use super::origin::files::{Pinned, Verified};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    sync::{
        Mutex,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

// The owner passes plain text through show_archive and permits one pending
// read. Bind the actual objects to exactly that response, never parse paths
// or commands from chat text, and consume the hand-off at most once.
type FileBinding = ([u8; 32], Vec<ViewItem>);
static NEXT_FILES: Mutex<Option<FileBinding>> = Mutex::new(None);
pub(super) fn bind_files(content: &str, files: Vec<ViewItem>) {
    if let Ok(mut current) = NEXT_FILES.lock() {
        *current = (!files.is_empty()).then(|| (Sha256::digest(content).into(), files));
    }
}
#[cfg(test)]
pub(super) fn take_files(content: &str) -> Vec<Verified> {
    take_content(content).0
}
pub(super) fn take_content(content: &str) -> (Vec<Verified>, Option<Gallery>) {
    let items = NEXT_FILES
        .lock()
        .ok()
        .and_then(|mut entry| entry.take())
        .filter(|(digest, _)| *digest == <[u8; 32]>::from(Sha256::digest(content)))
        .map(|(_, files)| files)
        .unwrap_or_default();
    let mut files = Vec::new();
    let mut gallery = None;
    for item in items {
        match item {
            ViewItem::File(file) => files.push(file),
            ViewItem::Pictures(g) => gallery = Some(g),
        }
    }
    (files, gallery)
}

struct Files {
    hwnd: HWND,
    items: Vec<Verified>,
    pending: Option<(Instant, Receiver<std::result::Result<Pinned, &'static str>>)>,
}
thread_local! {
    static FILES: RefCell<Option<Files>> = const {RefCell::new(None)};
}

fn select_file(window: HWND, files: &[Verified]) -> Option<Verified> {
    if files.len() == 1 {
        return files.first().cloned();
    }
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        let result = (|| {
            for (index, file) in files.iter().enumerate() {
                let caption = super::wide(&file.label().replace('&', "&&"));
                AppendMenuW(
                    menu,
                    MF_STRING,
                    index + 1,
                    windows::core::PCWSTR(caption.as_ptr()),
                )
                .ok()?;
            }
            let mut point = windows::Win32::Foundation::POINT::default();
            GetCursorPos(&mut point).ok()?;
            let id = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                Some(0),
                window,
                None,
            )
            .0;
            files.get((id as usize).checked_sub(1)?).cloned()
        })();
        let _ = DestroyMenu(menu);
        result
    }
}

fn file_status(window: HWND, message: &str, busy: bool) {
    if let Ok(button) = unsafe { GetDlgItem(Some(window), FILE_BUTTON) } {
        set_enabled(button, !busy);
    }
    if let Ok(status) = unsafe { GetDlgItem(Some(window), FILE_STATUS) } {
        set_text(status, message);
    }
}

fn request_directory(window: HWND) {
    let Some(items) = FILES.with_borrow(|current| {
        current
            .as_ref()
            .filter(|f| f.hwnd == window && f.pending.is_none())
            .map(|f| f.items.clone())
    }) else {
        return;
    };
    let Some(file) = select_file(window, &items) else {
        return;
    };
    if unsafe { GetForegroundWindow() } != window {
        return;
    }
    let (tx, rx) = mpsc::channel();
    let started = Instant::now();
    if unsafe { SetTimer(Some(window), FILE_TIMER, 100, None) } == 0 {
        file_status(window, "无法启动核对，未打开目录。", false);
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("origin-file".into())
        .spawn(move || {
            let _ = tx.send(file.recheck(&super::project().join("data")));
        });
    if spawned.is_err() {
        let _ = unsafe { KillTimer(Some(window), FILE_TIMER) };
        file_status(window, "无法启动核对，未打开目录。", false);
        return;
    }
    FILES.with_borrow_mut(|current| {
        if let Some(f) = current.as_mut().filter(|f| f.hwnd == window) {
            f.pending = Some((started, rx));
        }
    });
    file_status(window, "正在重新核对原消息和附件…", true);
}

fn open_directory(pin: Pinned) -> &'static str {
    use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
    let mut dir = [0u16; 32768];
    let n = unsafe { GetWindowsDirectoryW(Some(&mut dir)) } as usize;
    if n > 0 && n < dir.len() {
        let explorer =
            std::path::PathBuf::from(String::from_utf16_lossy(&dir[..n])).join("explorer.exe");
        if std::process::Command::new(explorer)
            .arg(&pin.directory)
            .spawn()
            .is_ok()
        {
            return "已请求打开本机附件目录。";
        }
    }
    "无法打开本机附件目录。"
}

fn poll_directory(window: HWND) {
    let result = FILES.with_borrow_mut(|current| {
        let f = current.as_mut().filter(|f| f.hwnd == window)?;
        let (started, rx) = f.pending.as_ref()?;
        let result = if started.elapsed() >= Duration::from_secs(5) {
            Err("复核超时，未打开目录。")
        } else {
            match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => Err("复核中断，未打开目录。"),
            }
        };
        f.pending = None;
        Some(result)
    });
    let Some(result) = result else {
        return;
    };
    let _ = unsafe { KillTimer(Some(window), FILE_TIMER) };
    let message = match result {
        Ok(pin)
            if unsafe { GetForegroundWindow() } == window
                && unsafe { IsWindowVisible(window) }.as_bool() =>
        {
            open_directory(pin)
        }
        Ok(_) => "窗口已切换，未打开目录。",
        Err(reason) => reason,
    };
    file_status(window, message, false);
}

pub(super) fn open(owner: HWND, font: HFONT, content: &str, settings: bool) -> Result<HWND> {
    create(owner, font, content, settings, CLASS, true)
}
fn create(
    owner: HWND,
    font: HFONT,
    content: &str,
    settings: bool,
    class: windows::core::PCWSTR,
    show: bool,
) -> Result<HWND> {
    unsafe {
        let (files, gallery) = take_content(content);
        let pictures = gallery.is_some();
        let instance = HINSTANCE(GetWindowLongPtrW(owner, GWLP_HINSTANCE) as *mut _);
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            w!("日程原文"),
            WS_CAPTION
                | WS_SYSMENU
                | WS_THICKFRAME
                | WS_CLIPCHILDREN
                | if pictures {
                    WS_MAXIMIZEBOX
                } else {
                    WINDOW_STYLE(0)
                },
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            if pictures { 820 } else { 600 },
            if pictures { 640 } else { 460 },
            Some(owner),
            None,
            Some(instance),
            None,
        )?;
        let editor = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_READONLY) as u32),
            0,
            0,
            0,
            0,
            Some(window),
            Some(HMENU(EDIT as usize as *mut _)),
            Some(instance),
            None,
        );
        let editor = match editor {
            Ok(editor) => editor,
            Err(error) => {
                let _ = DestroyWindow(window);
                return Err(error);
            }
        };
        send(editor, WM_SETFONT, font.0 as usize, 0);
        if settings || !files.is_empty() {
            for (id, class, caption, style) in [
                (
                    MODE_CHECK,
                    w!("BUTTON"),
                    w!("检查微信读屏设置"),
                    WS_VISIBLE | WS_TABSTOP,
                ),
                (
                    MODE_ENABLE,
                    w!("BUTTON"),
                    w!("启用读屏优化模式"),
                    WS_TABSTOP,
                ),
                (MODE_STATUS, w!("STATIC"), w!(""), WS_VISIBLE),
                (
                    FILE_BUTTON,
                    w!("BUTTON"),
                    w!("打开原件所在目录"),
                    WS_VISIBLE | WS_TABSTOP,
                ),
                (
                    FILE_STATUS,
                    w!("STATIC"),
                    w!("仅打开本机目录，不启动文档。"),
                    WS_VISIBLE,
                ),
            ] {
                if (id >= FILE_BUTTON && files.is_empty()) || (id < FILE_BUTTON && !settings) {
                    continue;
                }
                match CreateWindowExW(
                    Default::default(),
                    class,
                    caption,
                    WS_CHILD | style,
                    0,
                    0,
                    0,
                    0,
                    Some(window),
                    Some(HMENU(id as usize as *mut _)),
                    Some(instance),
                    None,
                ) {
                    Ok(control) => {
                        send(control, WM_SETFONT, font.0 as usize, 0);
                    }
                    Err(error) => {
                        let _ = DestroyWindow(window);
                        return Err(error);
                    }
                }
            }
        }
        if !files.is_empty() {
            FILES.with_borrow_mut(|current| {
                *current = Some(Files {
                    hwnd: window,
                    items: files,
                    pending: None,
                })
            });
        }
        let lines = content
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\n', "\r\n");
        set_text(editor, &lines);
        send(editor, EM_SETSEL, 0, 0);
        if let Some(g) = gallery
            && let Err(error) = picture::attach(window, instance, font, g)
        {
            let _ = DestroyWindow(window);
            return Err(error);
        }
        layout(window, editor);
        // The asynchronous read may finish after the user has switched apps.
        if show {
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        }
        Ok(window)
    }
}

pub(super) fn update_font(window: HWND, font: HFONT) {
    picture::font(window, font);
    for id in [
        EDIT,
        MODE_CHECK,
        MODE_ENABLE,
        MODE_STATUS,
        FILE_BUTTON,
        FILE_STATUS,
    ] {
        if let Ok(control) = unsafe { GetDlgItem(Some(window), id) } {
            send(control, WM_SETFONT, font.0 as usize, 1);
        }
    }
}

pub(super) fn mode_feedback(window: HWND, message: &str, busy: bool, enable_available: bool) {
    unsafe {
        if let Ok(status) = GetDlgItem(Some(window), MODE_STATUS) {
            set_text(status, message);
        }
        if let Ok(check) = GetDlgItem(Some(window), MODE_CHECK) {
            set_enabled(check, !busy);
        }
        if let Ok(enable) = GetDlgItem(Some(window), MODE_ENABLE) {
            set_visible(enable, enable_available);
        }
        if let Ok(editor) = GetDlgItem(Some(window), EDIT) {
            layout(window, editor);
        }
    }
}

fn layout(window: HWND, editor: HWND) {
    let mut rect = RECT::default();
    if unsafe { GetClientRect(window, &mut rect) }.is_ok() {
        let dpi = unsafe { GetDpiForWindow(window) }.max(96) as i32;
        let px = |v| v * dpi / 96;
        let margin = px(12);
        let width = (rect.right - 2 * margin).max(0);
        let mut bottom = rect.bottom - margin;
        if let (Ok(check), Ok(enable), Ok(status)) = unsafe {
            (
                GetDlgItem(Some(window), MODE_CHECK),
                GetDlgItem(Some(window), MODE_ENABLE),
                GetDlgItem(Some(window), MODE_STATUS),
            )
        } {
            let button_w = px(140).min(width / 2);
            let button_h = px(28);
            let line = if unsafe { GetWindowTextLengthW(status) } > 0 {
                px(44)
            } else {
                0
            };
            place(status, margin, bottom - line, width, line);
            bottom -= line + button_h;
            place(check, margin, bottom, button_w, button_h);
            place(
                enable,
                margin + button_w + px(8),
                bottom,
                button_w,
                button_h,
            );
            bottom -= px(8);
        }
        if let (Ok(button), Ok(status)) = unsafe {
            (
                GetDlgItem(Some(window), FILE_BUTTON),
                GetDlgItem(Some(window), FILE_STATUS),
            )
        } {
            let w = px(150).min(width);
            bottom -= px(40);
            place(button, margin, bottom + px(4), w, px(30));
            place(
                status,
                margin + w + px(8),
                bottom,
                (width - w - px(8)).max(0),
                px(40),
            );
            bottom -= px(4);
        }
        let top = picture::layout(window, editor, margin, width, bottom, dpi);
        place(editor, margin, top, width, (bottom - top).max(0));
        let _ = unsafe { InvalidateRect(Some(window), None, true) };
    }
}

pub(super) unsafe extern "system" fn proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if picture::handle(window, message, wparam, lparam) {
        return LRESULT(0);
    }
    match message {
        WM_TIMER if wparam.0 == FILE_TIMER => {
            poll_directory(window);
            LRESULT(0)
        }
        WM_COMMAND
            if wparam.0 >> 16 == BN_CLICKED as usize && wparam.0 as u16 as i32 == FILE_BUTTON =>
        {
            if let Ok(button) = unsafe { GetDlgItem(Some(window), FILE_BUTTON) }
                && button.0 as isize == lparam.0
                && unsafe { IsWindowVisible(button) }.as_bool()
                && unsafe { GetForegroundWindow() } == window
            {
                request_directory(window);
            }
            LRESULT(0)
        }
        WM_COMMAND
            if wparam.0 >> 16 == BN_CLICKED as usize
                && matches!(wparam.0 as u16 as i32, MODE_CHECK | MODE_ENABLE) =>
        {
            let id = wparam.0 as u16 as i32;
            if let Ok(control) = unsafe { GetDlgItem(Some(window), id) }
                && control.0 as isize == lparam.0
                && unsafe { IsWindowVisible(control) }.as_bool()
            {
                super::APP.with(|state| {
                    if let Ok(mut state) = state.try_borrow_mut()
                        && let Some(app) = state.as_mut()
                    {
                        app.check_read_mode(
                            window,
                            if id == MODE_ENABLE {
                                read_mode::Mode::Enable
                            } else {
                                read_mode::Mode::Check
                            },
                        );
                    }
                });
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            FILES.with_borrow_mut(|current| {
                if current.as_ref().is_some_and(|f| f.hwnd == window) {
                    *current = None;
                }
            });
            super::forget_origin(window);
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
        WM_SIZE => {
            if let Ok(editor) = unsafe { GetDlgItem(Some(window), EDIT) } {
                layout(window, editor);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => {
            let mut rect = RECT::default();
            if unsafe { GetClientRect(window, &mut rect) }.is_ok() {
                super::fill(HDC(wparam.0 as *mut _), rect, PAPER);
            }
            LRESULT(1)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}
