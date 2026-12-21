use std::{
    cell::Cell,
    path::Path,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::{
                GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
            },
        },
        System::Threading::{
            OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, PWSTR},
};

pub(super) const WIDTH_DIP: i32 = 272;
pub(super) const DOCK_CHANGED: u32 = WM_APP + 1;
pub(super) const DRAG_TIMER: usize = 2;
pub(super) const FALLBACK_TIMER: usize = 3;
const DRAG_INTERVAL_MS: u32 = 16;
const DRAG_IDLE: Duration = Duration::from_millis(150);

#[derive(Copy, Clone)]
struct Motion {
    last_change: Instant,
    last_rect: Option<RECT>,
}

#[derive(Copy, Clone)]
struct Watch {
    target: HWND,
    receiver: HWND,
    pending: bool,
    motion: Option<Motion>,
}

impl Watch {
    fn start_motion(&mut self) {
        // Rearming an existing Win32 timer on every location event postpones its tick.
        if self.motion.is_none()
            && unsafe { SetTimer(Some(self.receiver), DRAG_TIMER, DRAG_INTERVAL_MS, None) } != 0
        {
            self.motion = Some(Motion {
                last_change: Instant::now(),
                last_rect: None,
            });
        }
    }

    fn stop_motion(&mut self) {
        if self.motion.take().is_some() {
            let _ = unsafe { KillTimer(Some(self.receiver), DRAG_TIMER) };
        }
    }
}

thread_local! {
    static WATCH: Cell<Option<Watch>> = const { Cell::new(None) };
}

struct WindowEvents([HWINEVENTHOOK; 4]);

impl WindowEvents {
    fn new(target: HWND, receiver: HWND, pid: u32) -> Self {
        let thread = unsafe { GetWindowThreadProcessId(target, None) };
        WATCH.set(Some(Watch {
            target,
            receiver,
            pending: false,
            motion: None,
        }));
        // Geometry is scoped to WeChat. One global foreground event also reports leaving it.
        let events = Self(unsafe {
            [
                SetWinEventHook(
                    EVENT_OBJECT_DESTROY,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(window_event),
                    pid,
                    thread,
                    WINEVENT_OUTOFCONTEXT,
                ),
                SetWinEventHook(
                    EVENT_SYSTEM_MOVESIZESTART,
                    EVENT_SYSTEM_MOVESIZEEND,
                    None,
                    Some(window_event),
                    pid,
                    thread,
                    WINEVENT_OUTOFCONTEXT,
                ),
                SetWinEventHook(
                    EVENT_SYSTEM_MINIMIZESTART,
                    EVENT_SYSTEM_MINIMIZEEND,
                    None,
                    Some(window_event),
                    pid,
                    thread,
                    WINEVENT_OUTOFCONTEXT,
                ),
                SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    None,
                    Some(window_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                ),
            ]
        });
        if !events.ready() {
            unsafe { SetTimer(Some(receiver), FALLBACK_TIMER, 48, None) };
        }
        events
    }

    fn ready(&self) -> bool {
        self.0.iter().all(|hook| !hook.is_invalid())
    }
}

impl Drop for WindowEvents {
    fn drop(&mut self) {
        if let Some(mut state) = WATCH.take() {
            state.stop_motion();
            let _ = unsafe { KillTimer(Some(state.receiver), FALLBACK_TIMER) };
        }
        for hook in self.0 {
            if !hook.is_invalid() {
                unsafe {
                    let _ = UnhookWinEvent(hook);
                }
            }
        }
    }
}

unsafe extern "system" fn window_event(
    _: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    if object != OBJID_WINDOW.0
        || child != CHILDID_SELF as i32
        || !matches!(
            event,
            EVENT_OBJECT_DESTROY
                | EVENT_OBJECT_SHOW
                | EVENT_OBJECT_HIDE
                | EVENT_OBJECT_LOCATIONCHANGE
                | EVENT_SYSTEM_FOREGROUND
                | EVENT_SYSTEM_MOVESIZESTART
                | EVENT_SYSTEM_MOVESIZEEND
                | EVENT_SYSTEM_MINIMIZESTART
                | EVENT_SYSTEM_MINIMIZEEND
        )
    {
        return;
    }
    let Some(mut state) = WATCH
        .get()
        .filter(|state| state.target == window || event == EVENT_SYSTEM_FOREGROUND)
    else {
        return;
    };
    match event {
        EVENT_SYSTEM_MOVESIZESTART | EVENT_OBJECT_LOCATIONCHANGE => state.start_motion(),
        EVENT_SYSTEM_MOVESIZEEND
        | EVENT_SYSTEM_MINIMIZESTART
        | EVENT_OBJECT_HIDE
        | EVENT_OBJECT_DESTROY => state.stop_motion(),
        _ => {}
    }
    if !state.pending {
        state.pending =
            unsafe { PostMessageW(Some(state.receiver), DOCK_CHANGED, WPARAM(0), LPARAM(0)) }
                .is_ok();
    }
    WATCH.set(Some(state));
}

pub(super) struct Placement {
    pub panel: RECT,
    pub launcher: RECT,
}

pub(super) fn window_size(rect: RECT) -> (i32, i32) {
    (rect.right - rect.left, rect.bottom - rect.top)
}

fn placement_flags(prior: Option<RECT>, rect: RECT, reorder: bool) -> Option<SET_WINDOW_POS_FLAGS> {
    // A tool may change its own band, never its owner's position. Without
    // NOOWNERZORDER a nonactivating SetWindowPos can succeed but leave the
    // popup in its old band. Plain translations need no Z-order change.
    let mut flags = SWP_NOACTIVATE
        | if reorder {
            SWP_NOOWNERZORDER
        } else {
            SWP_NOZORDER
        };
    let Some(prior) = prior else {
        return Some(flags | SWP_SHOWWINDOW | SWP_NOCOPYBITS);
    };
    if prior == rect && !reorder {
        return None;
    }
    if prior.left == rect.left && prior.top == rect.top {
        flags |= SWP_NOMOVE;
    }
    if window_size(prior) == window_size(rect) {
        flags |= SWP_NOSIZE;
    } else {
        flags |= SWP_NOCOPYBITS;
    }
    Some(flags)
}

#[derive(Clone, Copy)]
pub(super) struct StackOrder {
    after: HWND,
    topmost: bool,
}

fn window_above(window: HWND) -> Option<HWND> {
    unsafe { GetWindow(window, GW_HWNDPREV) }.ok()
}

fn is_topmost(window: HWND) -> bool {
    unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

fn tools_stack(target: HWND, panel: HWND, launcher: HWND, opened: bool) -> Option<StackOrder> {
    let topmost = is_topmost(target);
    let bottom = if opened { panel } else { launcher };
    let immediately_above = window_above(target);
    let visible_neighbor = if !opened && immediately_above == Some(panel) {
        window_above(panel)
    } else {
        immediately_above
    };
    if visible_neighbor == Some(bottom)
        && unsafe { IsWindowVisible(launcher).as_bool() }
        && (!opened || unsafe { IsWindowVisible(panel).as_bool() })
        && (!opened || window_above(panel) == Some(launcher))
        && is_topmost(launcher) == topmost
        && (!opened || is_topmost(panel) == topmost)
    {
        return None;
    }

    // Keep all unrelated windows already in front of WeChat ahead of its tools.
    let mut previous = immediately_above;
    while previous == Some(panel) || previous == Some(launcher) {
        previous = previous.and_then(window_above);
    }
    let after = previous
        .filter(|window| is_topmost(*window) == topmost)
        .unwrap_or(if topmost { HWND_TOPMOST } else { HWND_TOP });
    Some(StackOrder { after, topmost })
}

pub(super) fn place_tool(
    window: HWND,
    rect: Option<RECT>,
    prior: &mut Option<RECT>,
    stack: Option<StackOrder>,
) {
    if let Some(rect) = rect {
        // The owner can hide the popup independently of our rectangle cache.
        // Re-show it on restoration even if neither position nor size changed.
        let visible_prior =
            prior.filter(|_| stack.is_none() || unsafe { IsWindowVisible(window) }.as_bool());
        if let Some(flags) = placement_flags(visible_prior, rect, stack.is_some()) {
            let (width, height) = window_size(rect);
            // Insert directly behind a covering window. Promoting to the front
            // and then moving back would briefly cover other applications.
            let after = stack.map(|order| {
                if !order.topmost && order.after == HWND_TOP && is_topmost(window) {
                    HWND_NOTOPMOST
                } else {
                    order.after
                }
            });
            if unsafe { SetWindowPos(window, after, rect.left, rect.top, width, height, flags) }
                .is_ok()
            {
                *prior = Some(rect);
            }
        }
    } else if prior.take().is_some() {
        let preserve_order = unsafe { GetWindow(window, GW_OWNER) }.is_ok();
        unsafe {
            if SetWindowPos(
                window,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE
                    | SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_HIDEWINDOW
                    | if preserve_order {
                        SWP_NOZORDER
                    } else {
                        SWP_NOOWNERZORDER
                    },
            )
            .is_err()
            {
                let _ = ShowWindow(window, SW_HIDE);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Dock {
    target: Option<(HWND, u32)>,
    owned: bool,
    searched: Option<Instant>,
    events: Option<WindowEvents>,
    frame: Option<Frame>,
}

impl Dock {
    pub fn navigation_target(&self) -> Option<(usize, u32)> {
        self.target.map(|(window, pid)| (window.0 as usize, pid))
    }

    pub fn refresh_target(&mut self, panel: HWND, launcher: HWND) {
        if let Some((window, pid)) = self.target {
            let mut owner = 0;
            unsafe { GetWindowThreadProcessId(window, Some(&mut owner)) };
            if owner != pid || !main_caption(window) {
                self.target = None;
                self.owned = false;
                self.events = None;
                self.frame = None;
            }
        }
        if self.target.is_none()
            && self
                .searched
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
        {
            self.target = main_window();
            self.searched = Some(Instant::now());
            if let Some((window, pid)) = self.target {
                // Only change our own popups. Native ownership lets Windows move the
                // whole group through the stack in the same operation.
                self.owned = [panel, launcher].into_iter().all(|tool| unsafe {
                    SetWindowLongPtrW(tool, GWLP_HWNDPARENT, window.0 as isize);
                    GetWindow(tool, GW_OWNER).is_ok_and(|owner| owner == window)
                });
                if !self.owned {
                    for tool in [panel, launcher] {
                        unsafe { SetWindowLongPtrW(tool, GWLP_HWNDPARENT, 0) };
                    }
                }
                self.events = Some(WindowEvents::new(window, panel, pid));
            }
        }
    }

    pub fn drag_tick(&self) -> bool {
        let Some(mut state) = WATCH.get() else {
            return false;
        };
        let Some(mut motion) = state.motion else {
            return false;
        };
        let mut rect = RECT::default();
        let visible = unsafe {
            IsWindowVisible(state.target).as_bool()
                && !IsIconic(state.target).as_bool()
                && GetWindowRect(state.target, &mut rect).is_ok()
        };
        let changed = motion.last_rect != Some(rect);
        if !visible {
            state.stop_motion();
        } else if changed {
            motion.last_rect = Some(rect);
            motion.last_change = Instant::now();
            state.motion = Some(motion);
        } else if motion.last_change.elapsed() >= DRAG_IDLE {
            // A user can pause while still holding a native title bar. Custom title
            // bars without a move loop wake us again on the next location event.
            let thread = unsafe { GetWindowThreadProcessId(state.target, None) };
            let mut info = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            if thread != 0
                && unsafe { GetGUIThreadInfo(thread, &mut info) }.is_ok()
                && info.hwndMoveSize == state.target
            {
                motion.last_change = Instant::now();
                state.motion = Some(motion);
            } else {
                state.stop_motion();
            }
        }
        WATCH.set(Some(state));
        changed || !visible
    }

    pub fn clear_pending_event(&self) {
        if let Some(mut state) = WATCH.get() {
            state.pending = false;
            WATCH.set(Some(state));
        }
    }

    pub fn stack(&self, panel: HWND, launcher: HWND, opened: bool) -> Option<StackOrder> {
        // Assigning GWLP_HWNDPARENT after creation does not put the tool in
        // the owner's current band. Check the real order even for owned tools.
        let (target, _) = self.target?;
        tools_stack(target, panel, launcher, opened)
    }

    pub fn owner_minimized(&self) -> bool {
        self.owned
            && self
                .target
                .is_some_and(|(window, _)| unsafe { IsIconic(window).as_bool() })
    }

    pub fn restore_focus(&self) {
        if let Some((window, _)) = self.target {
            unsafe {
                let _ = SetForegroundWindow(window);
            }
        }
    }

    pub fn placement(&mut self, refresh_frame: bool) -> Option<Placement> {
        let (target, _) = self.target?;
        if unsafe { IsIconic(target).as_bool() || !IsWindowVisible(target).as_bool() }
            || is_cloaked(target)
        {
            return None;
        }
        let mut native = RECT::default();
        if unsafe { GetWindowRect(target, &mut native) }.is_err() {
            return None;
        }
        let monitor = unsafe { MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST) };
        let dpi = unsafe { GetDpiForWindow(target) }.max(96);
        let key = (
            monitor,
            dpi,
            native.right - native.left,
            native.bottom - native.top,
        );
        if refresh_frame || self.frame.as_ref().is_none_or(|frame| frame.key != key) {
            self.frame = Frame::read(target, native, key);
        }
        let frame = self.frame.as_ref()?;
        tool_rects(frame.visible(native), frame.work, dpi as i32)
    }
}

fn is_cloaked(window: HWND) -> bool {
    let mut value = 0u32;
    (unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&mut value as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    })
    .is_ok()
        && value != 0
}

fn tool_rects(frame: RECT, work: RECT, dpi: i32) -> Option<Placement> {
    let px = |n| n * dpi / 96;
    let edge = frame.right.min(work.right);
    let top = frame.top.max(work.top);
    let left = frame.left.max(work.left);
    let bottom = frame.bottom.min(work.bottom);
    if edge - left < px(310) || bottom - top < px(365) {
        return None;
    }
    let launcher = RECT {
        left: edge - px(250),
        right: edge - px(190),
        top: top + px(4),
        bottom: top + px(28),
    };
    let width = px(WIDTH_DIP);
    let panel = left_rect(frame, work, width).unwrap_or(RECT {
        left,
        right: left + width.min((edge - left) / 2),
        top: top + px(34),
        bottom,
    });
    Some(Placement { panel, launcher })
}

type FrameKey = (HMONITOR, u32, i32, i32);

struct Frame {
    key: FrameKey,
    work: RECT,
    insets: RECT,
}

impl Frame {
    fn read(target: HWND, native: RECT, key: FrameKey) -> Option<Self> {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !unsafe { GetMonitorInfoW(key.0, &mut info).as_bool() } {
            return None;
        }
        let mut visible = native;
        let _ = unsafe {
            DwmGetWindowAttribute(
                target,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut visible as *mut RECT).cast(),
                size_of::<RECT>() as u32,
            )
        };
        let insets = RECT {
            left: visible.left - native.left,
            top: visible.top - native.top,
            right: native.right - visible.right,
            bottom: native.bottom - visible.bottom,
        };
        // Reuse decoration widths for movement. Reject a compositor rectangle from an
        // earlier move/size when it would place the visible frame outside the native one.
        let bounded = [insets.left, insets.top, insets.right, insets.bottom]
            .into_iter()
            .all(|value| (0..=24 * key.1 as i32 / 96).contains(&value));
        Some(Self {
            key,
            work: info.rcWork,
            insets: if bounded { insets } else { RECT::default() },
        })
    }

    fn visible(&self, native: RECT) -> RECT {
        RECT {
            left: native.left + self.insets.left,
            top: native.top + self.insets.top,
            right: native.right - self.insets.right,
            bottom: native.bottom - self.insets.bottom,
        }
    }
}

fn left_rect(frame: RECT, work: RECT, width: i32) -> Option<RECT> {
    let left = frame.left.checked_sub(width)?;
    let top = frame.top.max(work.top);
    let bottom = frame.bottom.min(work.bottom);
    (left >= work.left && frame.left <= work.right && bottom > top).then_some(RECT {
        left,
        right: frame.left,
        top,
        bottom,
    })
}

fn main_caption(window: HWND) -> bool {
    let mut text = [0; 20];
    let size = unsafe { GetWindowTextW(window, &mut text) }.max(0) as usize;
    matches!(
        String::from_utf16_lossy(&text[..size]).as_str(),
        "微信" | "Weixin" | "WeChat"
    )
}

fn main_window() -> Option<(HWND, u32)> {
    unsafe extern "system" fn visit(window: HWND, state: LPARAM) -> BOOL {
        // EnumWindows invokes this synchronously, with the collector on the same stack.
        let matches = unsafe { &mut *(state.0 as *mut Vec<(HWND, u32)>) };
        if !unsafe { IsWindowVisible(window).as_bool() } || !main_caption(window) {
            return true.into();
        }
        if unsafe { GetWindow(window, GW_OWNER) }.is_ok_and(|owner| !owner.is_invalid()) {
            return true.into();
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        if is_wechat(pid) {
            matches.push((window, pid));
        }
        true.into()
    }

    let mut matches = Vec::new();
    unsafe {
        EnumWindows(
            Some(visit),
            LPARAM((&mut matches as *mut Vec<(HWND, u32)>) as isize),
        )
    }
    .ok()?;
    (matches.len() == 1).then(|| matches[0])
}

fn is_wechat(pid: u32) -> bool {
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
    };
    let mut name = [0u16; 1024];
    let mut size = name.len() as u32;
    let read = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_FORMAT(0),
            PWSTR(name.as_mut_ptr()),
            &mut size,
        )
    };
    let _ = unsafe { CloseHandle(process) };
    read.is_ok()
        && Path::new(&String::from_utf16_lossy(&name[..size as usize]))
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.eq_ignore_ascii_case("Weixin.exe") || name.eq_ignore_ascii_case("WeChat.exe")
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translation_preserves_pixels_size_and_stacking() {
        let before = RECT {
            left: 10,
            top: 20,
            right: 282,
            bottom: 660,
        };
        let moved = RECT {
            left: 25,
            top: 28,
            right: 297,
            bottom: 668,
        };
        assert_eq!(
            placement_flags(Some(before), moved, false),
            Some(SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE),
        );
        assert_eq!(placement_flags(Some(moved), moved, false), None);
        assert_eq!(
            placement_flags(Some(moved), moved, true),
            Some(SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOOWNERZORDER),
        );
    }

    #[test]
    fn showing_and_resizing_refresh_the_client_surface() {
        let rect = RECT {
            left: 10,
            top: 20,
            right: 282,
            bottom: 660,
        };
        assert_eq!(
            placement_flags(None, rect, false),
            Some(SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOCOPYBITS | SWP_NOZORDER),
        );
        let resized = RECT {
            bottom: 680,
            ..rect
        };
        assert_eq!(
            placement_flags(Some(rect), resized, false),
            Some(SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOCOPYBITS),
        );
    }

    fn fixture_rect() -> RECT {
        let left = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) } - 512;
        let top = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) } - 512;
        RECT {
            left,
            top,
            right: left + 80,
            bottom: top + 80,
        }
    }

    struct Fixture(HWND);
    impl Fixture {
        fn new(topmost: bool) -> Self {
            let rect = fixture_rect();
            let band = if topmost {
                WS_EX_TOPMOST
            } else {
                WINDOW_EX_STYLE(0)
            };
            Self(unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | band,
                    windows::core::w!("STATIC"),
                    windows::core::w!("Sidebar layer test"),
                    WS_POPUP,
                    rect.left,
                    rect.top,
                    80,
                    80,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            })
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    fn assert_inactive() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetFocus};
        unsafe {
            assert!(GetActiveWindow().is_invalid());
            assert!(GetFocus().is_invalid());
        }
    }

    #[test]
    fn tool_uses_the_upper_layer_only_when_shown() {
        let tool = Fixture::new(false);
        let window = tool.0;
        let rect = fixture_rect();
        let mut placed = None;
        let stack = StackOrder {
            after: HWND_TOPMOST,
            topmost: true,
        };
        for _ in 0..3 {
            place_tool(window, Some(rect), &mut placed, Some(stack));
            assert!(unsafe { IsWindowVisible(window) }.as_bool());
            assert!(
                is_topmost(window),
                "show did not switch to the requested band"
            );
            assert_eq!(placed, Some(rect));
            assert_inactive();
            place_tool(window, None, &mut placed, None);
            assert!(!unsafe { IsWindowVisible(window) }.as_bool());
            assert!(!is_topmost(window), "hidden fallback window still topmost");
            assert!(placed.is_none());
            assert_inactive();
        }
    }

    fn check_covered_tools(owned: bool, upper: bool) {
        let windows = [
            Fixture::new(upper),
            Fixture::new(false),
            Fixture::new(false),
            Fixture::new(upper),
        ];
        let [target, panel, launcher, cover] = windows.each_ref().map(|fixture| fixture.0);
        let flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
        unsafe {
            SetWindowPos(
                cover,
                Some(if upper { HWND_TOPMOST } else { HWND_TOP }),
                0,
                0,
                0,
                0,
                flags,
            )
            .unwrap();
            SetWindowPos(target, Some(cover), 0, 0, 0, 0, flags).unwrap();
            if owned {
                for tool in [panel, launcher] {
                    SetWindowLongPtrW(tool, GWLP_HWNDPARENT, target.0 as isize);
                    assert_eq!(GetWindow(tool, GW_OWNER).unwrap(), target);
                }
            }
        }
        assert_eq!(
            window_above(target),
            Some(cover),
            "fixture must have its own cover"
        );
        let dock = Dock {
            target: Some((target, std::process::id())),
            owned,
            ..Default::default()
        };
        let rect = fixture_rect();
        let mut panel_rect = None;
        let mut launcher_rect = None;
        let mut check = |open: bool, upper: bool| {
            let stack = dock.stack(panel, launcher, open);
            place_tool(panel, open.then_some(rect), &mut panel_rect, stack);
            place_tool(launcher, Some(rect), &mut launcher_rect, stack);
            assert_eq!(is_topmost(target), upper);
            assert_eq!(
                is_topmost(launcher),
                upper,
                "launcher must follow its target"
            );
            assert_eq!(unsafe { IsWindowVisible(panel) }.as_bool(), open);
            assert!(unsafe { IsWindowVisible(launcher) }.as_bool());
            if open {
                assert_eq!(is_topmost(panel), upper);
                assert_eq!(window_above(target), Some(panel));
                assert_eq!(window_above(panel), Some(launcher));
            }
            assert_eq!(
                window_above(launcher),
                Some(cover),
                "tool rose above the covering window"
            );
            assert!(
                dock.stack(panel, launcher, open).is_none(),
                "stable order should need no movement"
            );
            assert_inactive();
        };
        for open in [false, true, false, true] {
            check(open, upper);
        }
        // An owned popup may have been hidden independently of the cache.
        unsafe {
            let _ = ShowWindow(launcher, SW_HIDE);
        }
        check(true, upper);

        // The target's pinned state changes without a move or resize.
        let band = if upper { HWND_NOTOPMOST } else { HWND_TOPMOST };
        unsafe {
            SetWindowPos(target, Some(band), 0, 0, 0, 0, flags).unwrap();
            SetWindowPos(cover, Some(band), 0, 0, 0, 0, flags).unwrap();
            SetWindowPos(target, Some(cover), 0, 0, 0, 0, flags).unwrap();
        }
        check(true, !upper);
    }

    #[test]
    fn owned_tools_match_existing_target_below_a_cover_without_activation() {
        check_covered_tools(true, true);
        check_covered_tools(true, false);
    }

    #[test]
    fn target_move_posts_update_before_the_fallback_timer() {
        use windows::{Win32::System::Threading::GetCurrentProcessId, core::w};

        unsafe {
            let make_window = || {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!("Sidebar position test"),
                    WS_POPUP,
                    -10000,
                    -10000,
                    80,
                    80,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            let target = make_window();
            let receiver = make_window();
            let _ = ShowWindow(target, SW_SHOWNOACTIVATE);
            let events = WindowEvents::new(target, receiver, GetCurrentProcessId());
            let installed = events.ready();
            let moved = SetWindowPos(
                target,
                None,
                -10030,
                -10000,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .is_ok();
            let until = Instant::now() + Duration::from_millis(600);
            let mut notified = false;
            while !notified && Instant::now() < until {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    if message.hwnd == receiver && message.message == DOCK_CHANGED {
                        notified = true;
                        break;
                    }
                    DispatchMessageW(&message);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(events);
            let _ = DestroyWindow(target);
            let _ = DestroyWindow(receiver);
            assert!(installed && moved && notified);
        }
    }

    #[test]
    fn motion_sampling_starts_on_native_drag_and_stops_on_end_or_quiet() {
        use windows::{
            Win32::{System::Threading::GetCurrentProcessId, UI::Accessibility::NotifyWinEvent},
            core::w,
        };

        let dock = Dock::default();
        let await_motion = |expected: bool, tick: bool| {
            let until = Instant::now() + Duration::from_secs(2);
            loop {
                let mut msg = MSG::default();
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    if msg.message == DOCK_CHANGED {
                        dock.clear_pending_event();
                    } else if msg.message == WM_TIMER && msg.wParam.0 == DRAG_TIMER {
                        if tick {
                            dock.drag_tick();
                        }
                    } else {
                        unsafe { DispatchMessageW(&msg) };
                    }
                }
                if WATCH.get().is_some_and(|s| s.motion.is_some()) == expected {
                    return true;
                }
                if Instant::now() >= until {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        unsafe {
            let target = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Drag timer test"),
                WS_POPUP,
                -10000,
                -10000,
                60,
                60,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let _ = ShowWindow(target, SW_SHOWNOACTIVATE);
            let hooks = WindowEvents::new(target, target, GetCurrentProcessId());
            let notify = |event| NotifyWinEvent(event, target, OBJID_WINDOW.0, CHILDID_SELF as i32);
            notify(EVENT_SYSTEM_MOVESIZESTART);
            let started = await_motion(true, false);
            notify(EVENT_SYSTEM_MOVESIZEEND);
            let ended_without_a_timer_tick = await_motion(false, false);
            // Custom title bars can send only location changes, without a move-end.
            notify(EVENT_OBJECT_LOCATIONCHANGE);
            let restarted = await_motion(true, false);
            let stopped_when_quiet = await_motion(false, true);
            drop(hooks);
            let _ = DestroyWindow(target);
            assert!(started && ended_without_a_timer_tick && restarted && stopped_when_quiet);
        }
    }

    #[test]
    fn docks_to_the_outside_left_on_any_monitor() {
        let work = RECT {
            left: -1600,
            top: 0,
            right: 0,
            bottom: 900,
        };
        let wechat = RECT {
            left: -1300,
            top: 30,
            right: -100,
            bottom: 850,
        };
        let side = left_rect(wechat, work, 264).unwrap();
        assert_eq!(
            (side.left, side.right, side.top, side.bottom),
            (-1564, -1300, 30, 850)
        );
    }

    #[test]
    fn maximized_window_keeps_the_launcher_clear_of_the_caption_buttons() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1800,
            bottom: 1000,
        };
        let placement = tool_rects(work, work, 144).unwrap();
        assert_eq!(placement.panel.left, work.left);
        assert_eq!(placement.panel.top, 51);
        assert_eq!(placement.panel.right, 408);
        assert!(placement.launcher.bottom < placement.panel.top);
        assert!(work.right - placement.launcher.right >= 285);
    }

    #[test]
    fn normal_tools_are_below_the_window_covering_their_target() {
        check_covered_tools(false, false);
        check_covered_tools(false, true);
    }
}
