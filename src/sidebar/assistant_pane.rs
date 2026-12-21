//! The owner's ClawBot controls. Closing this child never stops pickup or the agenda scheduler.
#[path = "assistant_io.rs"]
mod io;

use self::io::{Action, Status};
use super::{
    DISABLED, GREEN, GREEN_PRESSED, INK, MUTED, PAPER, SOFT, WHITE, create_font, draw_text,
    drop_font, fill, fill_round, place, send, set_enabled, set_text, set_visible, wide,
};
use std::{
    cell::RefCell,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::Instant,
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        UI::{Controls::*, HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

pub(super) const CLASS: PCWSTR = w!("WeChatOwnerAssistantPane");
const REFRESH: u16 = 501;
const PRIMARY: u16 = 502;
const STOP: u16 = 503;
const DETAILS: u16 = 504;
const TIMER: usize = 1;

thread_local! {
    static PANE: RefCell<Option<Pane>> = const { RefCell::new(None) };
}

pub(super) fn busy() -> bool {
    // A read may finish after this window closes. Never interrupt a control request.
    PANE.with(|cell| {
        cell.try_borrow().ok().is_none_or(|state| {
            state
                .as_ref()
                .and_then(|p| p.job.as_ref())
                .is_some_and(|j| j.intent() != Action::Status)
        })
    })
}

pub(super) fn close() {
    if !busy() {
        let window = PANE.with(|cell| cell.borrow().as_ref().map(|p| p.window));
        if let Some(window) = window {
            let _ = unsafe { DestroyWindow(window) };
        }
    }
}

pub(super) fn hide() {
    PANE.with(|cell| {
        if let Ok(state) = cell.try_borrow()
            && let Some(pane) = state.as_ref()
        {
            set_visible(pane.window, false);
        }
    });
}

pub(super) fn resize(bounds: RECT) {
    PANE.with(|cell| {
        if let Ok(mut state) = cell.try_borrow_mut()
            && let Some(pane) = state.as_mut()
        {
            let dpi = unsafe { GetDpiForWindow(pane.window) }.max(96) as i32;
            if bounds != pane.bounds || dpi != pane.dpi {
                pane.bounds = bounds;
                place(
                    pane.window,
                    bounds.left,
                    bounds.top,
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                );
                pane.layout(dpi);
            }
        }
    });
}

pub(super) fn show(parent: HWND, bounds: RECT) -> windows::core::Result<HWND> {
    let current = PANE.with(|cell| cell.borrow().as_ref().map(|p| p.window));
    let window = if let Some(window) = current {
        resize(bounds);
        if unsafe { GetWindowLongW(window, GWL_STYLE) } as u32 & WS_VISIBLE.0 != 0 {
            return Ok(window);
        }
        window
    } else {
        let instance = HINSTANCE(unsafe { GetWindowLongPtrW(parent, GWLP_HINSTANCE) } as *mut _);
        let window = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                CLASS,
                w!("本人助手"),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                bounds.left,
                bounds.top,
                (bounds.right - bounds.left).max(1),
                (bounds.bottom - bounds.top).max(1),
                Some(parent),
                None,
                Some(instance),
                None,
            )?
        };
        let pane = match Pane::new(window, instance, bounds) {
            Ok(pane) => pane,
            Err(error) => {
                let _ = unsafe { DestroyWindow(window) };
                return Err(error);
            }
        };
        if unsafe { SetTimer(Some(window), TIMER, 250, None) } == 0 {
            let error = windows::core::Error::from_thread();
            let _ = unsafe { DestroyWindow(window) };
            return Err(error);
        }
        PANE.with(|cell| *cell.borrow_mut() = Some(pane));
        window
    };
    set_visible(window, true);
    PANE.with(|cell| {
        if let Some(pane) = cell.borrow_mut().as_mut() {
            pane.start(Action::Status);
        }
    });
    Ok(window)
}

struct Job {
    action: Action,
    after_status: Option<Action>,
    result: Receiver<Result<Status, String>>,
}

impl Job {
    fn intent(&self) -> Action {
        self.after_status.unwrap_or(self.action)
    }
}

struct Pane {
    window: HWND,
    title: HWND,
    headline: HWND,
    body: HWND,
    details: HWND,
    primary: HWND,
    stop: HWND,
    refresh: HWND,
    font: HFONT,
    bold: HFONT,
    dpi: i32,
    bounds: RECT,
    job: Option<Job>,
    status: Option<Status>,
    error: Option<String>,
    next_check: Option<Instant>,
    since: Option<i64>,
    show_scope: bool,
    compact: bool,
    separate_headline: bool,
    body_text: String,
}

impl Pane {
    fn new(window: HWND, instance: HINSTANCE, bounds: RECT) -> windows::core::Result<Self> {
        let child = |class, text: &str, id: u16, style| unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR(wide(text).as_ptr()),
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                0,
                0,
                Some(window),
                Some(HMENU(id as usize as *mut _)),
                Some(instance),
                None,
            )
        };
        let label = |text| {
            child(
                w!("STATIC"),
                text,
                0,
                super::STATIC_END_ELLIPSIS | WINDOW_STYLE(0x80),
            )
        };
        let button = |text, id| {
            child(
                w!("BUTTON"),
                text,
                id,
                WS_TABSTOP | WINDOW_STYLE((BS_OWNERDRAW | BS_NOTIFY) as u32),
            )
        };
        let mut pane = Self {
            window,
            title: label("ClawBot")?,
            headline: label("正在读取…")?,
            details: button("范围与例句", DETAILS)?,
            body: child(
                w!("EDIT"),
                "",
                0,
                WS_TABSTOP
                    | WS_VSCROLL
                    | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
            )?,
            refresh: button("刷新", REFRESH)?,
            primary: button("启动", PRIMARY)?,
            stop: button("停止", STOP)?,
            font: HFONT::default(),
            bold: HFONT::default(),
            dpi: 0,
            bounds,
            job: None,
            status: None,
            error: None,
            next_check: None,
            since: None,
            show_scope: false,
            compact: false,
            separate_headline: true,
            body_text: String::new(),
        };
        pane.layout(unsafe { GetDpiForWindow(window) }.max(96) as i32);
        Ok(pane)
    }

    fn px(&self, value: i32) -> i32 {
        value * self.dpi / 96
    }

    fn layout(&mut self, dpi: i32) {
        let mut rect = RECT::default();
        if unsafe { GetClientRect(self.window, &mut rect) }.is_err() {
            return;
        }
        if self.dpi != dpi {
            self.dpi = dpi;
            let font = create_font(self.px(13), 400);
            let bold = create_font(self.px(17), 600);
            for control in [
                self.headline,
                self.details,
                self.body,
                self.refresh,
                self.primary,
                self.stop,
            ] {
                send(control, WM_SETFONT, font.0 as usize, 0);
            }
            send(self.title, WM_SETFONT, bold.0 as usize, 0);
            drop_font(std::mem::replace(&mut self.font, font));
            drop_font(std::mem::replace(&mut self.bold, bold));
        }
        let (width, height) = (rect.right, rect.bottom);
        // Keep all controls reachable when WeChat is docked or very short.
        // Only the text scrolls. At small heights the two pages share that scroll area.
        self.compact = height < self.px(162) || width < self.px(192);
        let pad = if self.compact {
            self.px(5)
        } else {
            self.px(12)
        };
        let gap = self.px(if self.compact { 4 } else { 6 });
        let inner = (width - 2 * pad).max(1);
        let button = self
            .px(if self.compact { 26 } else { 32 })
            .min((height / 3).max(1));
        let bottom = height - pad - button;
        let mut y = pad;
        set_visible(self.title, !self.compact);
        set_visible(self.details, !self.compact);
        if !self.compact {
            let more = self.px(90);
            place(
                self.title,
                pad,
                y + self.px(2),
                inner - more - gap,
                self.px(27),
            );
            place(self.details, width - pad - more, y, more, self.px(27));
            y += self.px(33);
        }
        self.separate_headline = height >= self.px(102);
        set_visible(self.headline, self.separate_headline);
        if self.separate_headline {
            place(self.headline, pad, y, inner, self.px(21));
            y += self.px(24);
        }
        place(self.body, pad, y, inner, bottom - gap - y);
        let margin = self.px(if self.compact { 4 } else { 8 });
        send(
            self.body,
            EM_SETMARGINS,
            (EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize,
            (margin | (margin << 16)) as isize,
        );
        let third = (inner - 2 * gap) / 3;
        place(self.refresh, pad, bottom, third, button);
        place(
            self.primary,
            pad + third + gap,
            bottom,
            inner - 2 * (third + gap),
            button,
        );
        place(self.stop, width - pad - third, bottom, third, button);
        self.render(false);
        let _ = unsafe {
            RedrawWindow(
                Some(self.window),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            )
        };
    }

    fn start(&mut self, action: Action) {
        if let Some(job) = self.job.as_mut() {
            // A periodic read should neither swallow the click nor launch two commands.
            if job.intent() == Action::Status && action != Action::Status {
                job.after_status = Some(action);
                self.show_scope = false;
                self.render(true);
            }
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.next_check = None;
        let started = crate::domain::now_ms();
        if std::thread::Builder::new()
            .name("wechat-pickup-control".into())
            .spawn(move || {
                let _ = tx.send(io::execute(action));
            })
            .is_err()
        {
            self.finish(Err("无法启动助手控制线程，请稍后刷新。".into()));
            return;
        }
        if matches!(action, Action::Run | Action::Resume) {
            self.since = Some(started);
        }
        self.job = Some(Job {
            action,
            after_status: None,
            result: rx,
        });
        if action != Action::Status {
            self.show_scope = false;
        }
        self.render(action != Action::Status);
    }

    fn tick(&mut self) {
        if let Some(job) = self.job.as_ref() {
            match job.result.try_recv() {
                Ok(value) => self.finish(value),
                Err(TryRecvError::Disconnected) => {
                    self.finish(Err("未收到助手状态，请刷新核对。".into()))
                }
                Err(TryRecvError::Empty) => {}
            }
        } else if self.next_check.is_some_and(|due| Instant::now() >= due)
            && unsafe { IsWindowVisible(self.window) }.as_bool()
        {
            self.start(Action::Status);
        }
    }

    fn finish(&mut self, result: Result<Status, String>) {
        let job = self.job.take();
        let control = job.as_ref().is_some_and(|j| j.intent() != Action::Status);
        if let Some(action) = job.and_then(|j| j.after_status)
            && let Ok(status) = &result
        {
            if status.allows(action) {
                self.start(action);
            } else {
                self.finish(Err("后台状态已变化，本次没有执行。请刷新后核对。".into()));
            }
            return;
        }
        match result {
            Ok(status) => {
                self.error = None;
                // Only a locally issued run/resume provides a trustworthy lower bound.
                // Observing another process start does not tell us when its first poll ran.
                if !status.can_stop() {
                    self.since = None;
                }
                self.next_check = Some(Instant::now() + status.refresh_after());
                self.status = Some(status);
            }
            Err(message) => {
                // Never leave a stale enabled button after a failed read or unknown control result.
                self.status = None;
                self.error = Some(message);
                self.show_scope = false;
                self.since = None;
                self.next_check = None;
            }
        }
        self.render(control || self.error.is_some());
    }

    fn render(&mut self, reset_scroll: bool) {
        let state = self.status.as_ref();
        let primary = state.and_then(Status::primary);
        let action = self.job.as_ref().map(Job::intent);
        let idle = matches!(action, None | Some(Action::Status));
        let headline = match action {
            Some(Action::Pause) => "正在请求暂停…",
            Some(Action::Resume) => "正在请求继续…",
            Some(Action::Stop) => "正在请求停止…",
            Some(Action::Run) => "正在启动助手…",
            _ => state.map_or(
                if action == Some(Action::Status) {
                    "正在读取状态…"
                } else {
                    "状态未核实"
                },
                Status::headline,
            ),
        };
        set_text(self.headline, headline);
        set_text(self.primary, state.map_or("启动", Status::primary_label));
        set_text(
            self.details,
            if self.show_scope {
                "返回状态"
            } else {
                "范围与例句"
            },
        );
        set_enabled(self.details, idle && state.is_some());
        set_enabled(self.refresh, action.is_none());
        set_enabled(self.primary, idle && primary.is_some());
        set_enabled(self.stop, idle && state.is_some_and(Status::can_stop));
        // An owner-draw button can send WM_DRAWITEM synchronously while the page is
        // mutably borrowed. Request a normal paint after this event handler returns.
        for button in [self.primary, self.stop, self.details, self.refresh] {
            let _ = unsafe { InvalidateRect(Some(button), None, false) };
        }
        let mut text = if let Some(status) = state {
            if self.compact {
                format!(
                    "{}\r\n\r\n{}",
                    status.overview(crate::domain::now_ms(), self.since),
                    status.scope()
                )
            } else if self.show_scope {
                status.scope()
            } else {
                status.overview(crate::domain::now_ms(), self.since)
            }
        } else if let Some(error) = &self.error {
            error.clone()
        } else {
            "正在读取本机 ClawBot 状态…".into()
        };
        if !self.separate_headline {
            text.insert_str(0, &format!("{headline}\r\n"));
        } else if !self.compact {
            text.insert_str(0, "\r\n");
        }
        if self.body_text != text {
            let top = if reset_scroll {
                0
            } else {
                send(self.body, EM_GETFIRSTVISIBLELINE, 0, 0).0
            };
            set_text(self.body, &text);
            if top > 0 {
                send(self.body, EM_LINESCROLL, 0, top);
            }
            self.body_text = text;
        } else if reset_scroll {
            send(
                self.body,
                EM_LINESCROLL,
                0,
                -send(self.body, EM_GETFIRSTVISIBLELINE, 0, 0).0,
            );
        }
    }

    fn command(&mut self, id: u16, source: HWND) {
        if self
            .job
            .as_ref()
            .is_some_and(|j| j.intent() != Action::Status)
        {
            return;
        }
        if id == DETAILS && source == self.details && self.status.is_some() && !self.compact {
            self.show_scope = !self.show_scope;
            self.render(true);
            return;
        }
        let action = match id {
            REFRESH if source == self.refresh => Some(Action::Status),
            PRIMARY if source == self.primary => self.status.as_ref().and_then(Status::primary),
            STOP if source == self.stop && self.status.as_ref().is_some_and(Status::can_stop) => {
                Some(Action::Stop)
            }
            _ => None,
        };
        if let Some(action) = action {
            self.start(action);
        }
    }

    fn draw(&self, item: &DRAWITEMSTRUCT) {
        let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
        let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
        let primary = item.hwndItem == self.primary;
        let (background, ink) = if disabled {
            (DISABLED, MUTED)
        } else if primary {
            (if pressed { GREEN_PRESSED } else { GREEN }, WHITE)
        } else if pressed || item.hwndItem == self.details {
            (SOFT, GREEN)
        } else {
            (WHITE, INK)
        };
        fill(item.hDC, item.rcItem, PAPER);
        fill_round(item.hDC, item.rcItem, self.px(6), background);
        let mut text = [0u16; 32];
        let len = unsafe { GetWindowTextW(item.hwndItem, &mut text) } as usize;
        draw_text(
            item.hDC,
            &String::from_utf16_lossy(&text[..len]),
            item.rcItem,
            self.font,
            ink,
            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
        if item.itemState.0 & ODS_FOCUS.0 != 0 {
            let mut focus = item.rcItem;
            let _ = unsafe { InflateRect(&mut focus, -self.px(3), -self.px(3)) };
            let _ = unsafe { DrawFocusRect(item.hDC, &focus) };
        }
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        drop_font(self.font);
        drop_font(self.bold);
    }
}

pub(super) unsafe extern "system" fn proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_NCDESTROY => {
            PANE.with(|cell| {
                if let Ok(mut state) = cell.try_borrow_mut()
                    && state.as_ref().is_some_and(|p| p.window == window)
                {
                    state.take();
                }
            });
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
        WM_CLOSE => {
            close();
            return LRESULT(0);
        }
        WM_ERASEBKGND => {
            let mut rect = RECT::default();
            if unsafe { GetClientRect(window, &mut rect) }.is_ok() {
                fill(HDC(wparam.0 as *mut _), rect, PAPER);
            }
            return LRESULT(1);
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            let dc = HDC(wparam.0 as *mut _);
            let background = PANE
                .with(|cell| {
                    cell.try_borrow().ok().and_then(|state| {
                        state
                            .as_ref()
                            .filter(|p| p.body.0 as isize == lparam.0)
                            .map(|_| WHITE)
                    })
                })
                .unwrap_or(PAPER);
            unsafe {
                SetTextColor(dc, INK);
                SetBkColor(dc, background);
                SetDCBrushColor(dc, background);
                return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
            }
        }
        _ => {}
    }
    let handled = PANE.with(|cell| {
        let mut state = cell.try_borrow_mut().ok()?;
        let pane = state.as_mut().filter(|p| p.window == window)?;
        match message {
            WM_SIZE | WM_DPICHANGED => {
                pane.layout(unsafe { GetDpiForWindow(window) }.max(96) as i32)
            }
            WM_TIMER if wparam.0 == TIMER => pane.tick(),
            WM_COMMAND if (wparam.0 >> 16) as u32 == BN_CLICKED && lparam.0 != 0 => {
                pane.command(wparam.0 as u16, HWND(lparam.0 as *mut _))
            }
            WM_DRAWITEM if lparam.0 != 0 => {
                pane.draw(unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) });
                return Some(LRESULT(1));
            }
            _ => return None,
        }
        Some(LRESULT(0))
    });
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(window, message, wparam, lparam) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        System::LibraryLoader::GetModuleHandleW, UI::Input::KeyboardAndMouse::IsWindowEnabled,
    };

    struct Hidden(HWND);
    impl Drop for Hidden {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    fn bounds(window: HWND) -> RECT {
        let mut rect = RECT::default();
        unsafe { GetWindowRect(window, &mut rect) }.unwrap();
        rect
    }

    fn hidden_host() -> (Hidden, HINSTANCE) {
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
        let host = Hidden(
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("hidden assistant test"),
                    WS_POPUP,
                    0,
                    0,
                    600,
                    1120,
                    None,
                    None,
                    Some(instance),
                    None,
                )
            }
            .unwrap(),
        );
        super::super::assert_hidden_host(host.0);
        (host, instance)
    }

    #[test]
    fn hidden_page_commands_stay_with_their_owner_until_control_is_done() {
        let (host, instance) = hidden_host();
        let class = WNDCLASSW {
            hInstance: instance,
            lpszClassName: CLASS,
            lpfnWndProc: Some(proc),
            ..Default::default()
        };
        assert_ne!(unsafe { RegisterClassW(&class) }, 0);
        // The real show() path is safe only below the permanently hidden parent.
        // The test binary refuses all CLI execution, including the initial status read.
        let rect = RECT {
            left: 1,
            top: 50,
            right: 271,
            bottom: 550,
        };
        let window = show(host.0, rect).unwrap();
        assert_eq!(show(host.0, rect).unwrap(), window);
        assert!(!busy());
        hide();
        assert_eq!(
            unsafe { GetWindowLongW(window, GWL_STYLE) } as u32 & WS_VISIBLE.0,
            0
        );
        let small = RECT {
            bottom: 192,
            ..rect
        };
        assert_eq!(show(host.0, small).unwrap(), window);
        assert_eq!(
            bounds(window).bottom - bounds(window).top,
            small.bottom - small.top
        );
        let (tx, rx) = mpsc::channel();
        let button = PANE.with(|cell| {
            let mut state = cell.borrow_mut();
            let pane = state.as_mut().unwrap();
            pane.finish(Ok(io::sample()));
            pane.job = Some(Job {
                action: Action::Status,
                after_status: None,
                result: rx,
            });
            pane.primary
        });
        send(window, WM_COMMAND, PRIMARY as usize, button.0 as isize);
        assert!(busy());
        hide();
        close();
        assert!(unsafe { IsWindow(Some(window)) }.as_bool());
        assert!(tx.send(Err("状态读取失败".into())).is_ok());
        send(window, WM_TIMER, TIMER, 0);
        assert!(!busy());
        close();
        assert!(!unsafe { IsWindow(Some(window)) }.as_bool());
        super::super::assert_hidden_host(host.0);
        unsafe { UnregisterClassW(CLASS, Some(instance)) }.unwrap();
    }

    #[test]
    fn hidden_page_keeps_controls_and_scrolling_on_small_high_dpi_surfaces() {
        // Only synthetic status, native child controls and a hidden test host.
        let (host, instance) = hidden_host();
        let child = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                w!("STATIC"),
                w!(""),
                WS_CHILD | WS_CLIPCHILDREN,
                0,
                0,
                272,
                550,
                Some(host.0),
                None,
                Some(instance),
                None,
            )
        }
        .unwrap();
        let mut pane = Pane::new(child, instance, bounds(child)).unwrap();
        pane.finish(Ok(io::sample()));
        let enabled = |window| unsafe { IsWindowEnabled(window) }.as_bool();
        assert!(enabled(pane.primary) && enabled(pane.stop));
        for dpi in [96, 144, 192] {
            for (width, height) in [(272, 550), (200, 178), (156, 126), (176, 94)] {
                place(child, 0, 0, width * dpi / 96, height * dpi / 96);
                pane.layout(dpi);
                let rect = bounds(child);
                let mut visible = Vec::<RECT>::new();
                for control in [
                    pane.title,
                    pane.headline,
                    pane.body,
                    pane.details,
                    pane.refresh,
                    pane.primary,
                    pane.stop,
                ] {
                    if unsafe { GetWindowLongW(control, GWL_STYLE) } as u32 & WS_VISIBLE.0 == 0 {
                        assert!(
                            control == pane.title
                                || control == pane.details
                                || control == pane.headline
                        );
                        continue;
                    }
                    let r = bounds(control);
                    assert!(
                        r.left >= rect.left
                            && r.right <= rect.right
                            && r.top >= rect.top
                            && r.bottom <= rect.bottom
                    );
                    assert!(r.right - r.left >= 32 * dpi / 96 && r.bottom - r.top >= 18 * dpi / 96);
                    for other in &visible {
                        assert!(
                            r.left >= other.right
                                || r.right <= other.left
                                || r.top >= other.bottom
                                || r.bottom <= other.top
                        );
                    }
                    visible.push(r);
                }
                assert!(pane.body_text.contains("退出侧栏不停止助手"));
                if pane.compact {
                    assert!(pane.body_text.contains("测试项目查原话"));
                    send(pane.body, EM_LINESCROLL, 0, 5);
                    let top = send(pane.body, EM_GETFIRSTVISIBLELINE, 0, 0).0;
                    assert!(top > 0);
                    pane.finish(Ok(io::sample()));
                    assert_eq!(send(pane.body, EM_GETFIRSTVISIBLELINE, 0, 0).0, top);
                    pane.render(true);
                } else {
                    pane.command(DETAILS, pane.details);
                    assert!(pane.body_text.contains("测试项目查原话"));
                    pane.command(DETAILS, pane.details);
                    assert!(pane.body_text.contains("退出侧栏不停止助手"));
                }
                super::super::assert_hidden_host(host.0);
            }
        }
        let (tx, rx) = mpsc::channel();
        pane.job = Some(Job {
            action: Action::Status,
            after_status: None,
            result: rx,
        });
        pane.command(PRIMARY, pane.primary);
        pane.render(true);
        assert!(!enabled(pane.primary) && !enabled(pane.stop) && !enabled(pane.refresh));
        pane.command(REFRESH, pane.refresh);
        pane.command(STOP, pane.stop);
        assert_eq!(pane.job.as_ref().unwrap().intent(), Action::Pause);
        assert!(tx.send(Err("状态读取失败".into())).is_ok());
        pane.tick();
        assert!(pane.status.is_none() && pane.body_text.contains("读取失败"));
        assert!(enabled(pane.refresh) && !enabled(pane.primary) && !enabled(pane.stop));
        super::super::assert_hidden_host(host.0);
        drop(host);
    }
}
