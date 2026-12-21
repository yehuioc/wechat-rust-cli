//! Explicit experimental submission only. No cursor, keyboard, activation,
//! window restoration, fallback, or retry.
use super::*;
use crate::windows::sender::{diagnostic, geometry_diagnostic::invalid as invalid_geometry};
use windows::Win32::{
    Foundation::{ERROR_SUCCESS, ERROR_TIMEOUT, GetLastError, POINT, RECT, WPARAM, WIN32_ERROR},
    Graphics::Gdi::ScreenToClient,
    UI::{
        HiDpi::{
            DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            DPI_AWARENESS_PER_MONITOR_AWARE, GetAwarenessFromDpiAwarenessContext,
            GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext,
        },
        WindowsAndMessaging::{
            GA_ROOT, GUITHREADINFO, GWL_EXSTYLE, GWL_STYLE, GW_ENABLEDPOPUP, GW_OWNER,
            GetAncestor, GetClientRect, GetForegroundWindow, GetGUIThreadInfo, GetWindow,
            GetWindowLongPtrW, PostMessageW,
            SMTO_BLOCK, SMTO_ERRORONEXIT, SendMessageTimeoutW,
            WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
            WS_DISABLED, WS_EX_LAYOUTRTL,
        },
    },
};

#[derive(Clone, Copy)]
pub(super) struct Context {
    hwnd: HWND,
    pid: u32,
    thread: u32,
    foreground: HWND,
    minimized: bool,
}
impl Context {
    pub(super) fn new(hwnd: HWND, pid: u32, minimized: bool) -> Result<Self> {
        let mut owner = 0;
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
        if thread == 0 || owner != pid {
            return Err(diagnostic("WX_SEND_POST_OWNER_CHANGED"));
        }
        let this = Self {
            hwnd,
            pid,
            thread,
            foreground: unsafe { GetForegroundWindow() },
            minimized,
        };
        if !this.released()? {
            return Err(diagnostic("WX_SEND_POST_INPUT_BUSY"));
        }
        Ok(this)
    }

    pub(super) fn check(&self) -> Result<()> {
        let mut owner = 0;
        let thread = unsafe { GetWindowThreadProcessId(self.hwnd, Some(&mut owner)) };
        if thread != self.thread
            || owner != self.pid
            || !unsafe { IsWindow(Some(self.hwnd)) }.as_bool()
        {
            return Err(diagnostic("WX_SEND_POST_OWNER_CHANGED"));
        }
        require_window_state(
            unsafe { IsWindowVisible(self.hwnd) }.as_bool(),
            unsafe { IsIconic(self.hwnd) }.as_bool(),
            self.minimized,
        )?;
        require_enabled_window(self.hwnd, self.pid)?;
        require_non_target_foreground(self.hwnd, self.foreground, unsafe { GetForegroundWindow() })
    }

    pub(super) fn released(&self) -> Result<bool> {
        self.check()?;
        let mut gui = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetGUIThreadInfo(self.thread, &mut gui) }
            .map_err(|e| os_error("send_post_gui_thread", e))?;
        // Moving/sizing and menu modes are independent of keyboard focus. Do
        // not confuse a thread's remembered focus HWND with system foreground.
        Ok(gui.hwndCapture.0.is_null() && gui.flags.0 & 0x1e == 0)
    }
}

fn require_non_target_foreground(target: HWND, expected: HWND, foreground: HWND) -> Result<()> {
    if foreground.0.is_null() || foreground != expected {
        return Err(diagnostic("WX_SEND_POST_FOREGROUND_CHANGED"));
    }
    // A sibling chat can share this process and the main window as an owner.
    // Follow ownership from the foreground towards its owners, so the target's
    // own popups block the click without treating its siblings as the target.
    let mut window = unsafe { GetAncestor(foreground, GA_ROOT) };
    for _ in 0..16 {
        if window == target {
            return Err(diagnostic("WX_SEND_POST_TARGET_FOREGROUND"));
        }
        if !unsafe { IsWindow(Some(window)) }.as_bool() {
            break;
        }
        let owner = unsafe {
            SetLastError(ERROR_SUCCESS);
            GetWindow(window, GW_OWNER)
        };
        match owner {
            Ok(owner) => window = owner,
            Err(e) if e.code().0 == 0 => return Ok(()),
            Err(_) => break,
        }
    }
    Err(diagnostic("WX_SEND_POST_FOREGROUND_UNVERIFIED"))
}

fn window_is_enabled(hwnd: HWND) -> Result<bool> {
    let style = unsafe {
        SetLastError(ERROR_SUCCESS);
        GetWindowLongPtrW(hwnd, GWL_STYLE)
    };
    if style == 0 && unsafe { GetLastError() } != ERROR_SUCCESS {
        return Err(os_error("send_post_window_enabled", Error::from_thread()));
    }
    Ok(style as u32 & WS_DISABLED.0 == 0)
}

fn require_enabled_window(hwnd: HWND, pid: u32) -> Result<()> {
    if window_is_enabled(hwnd)? {
        return Ok(());
    }
    let owned_popup = unsafe { GetWindow(hwnd, GW_ENABLEDPOPUP) }.ok().is_some_and(|p| {
        if p == hwnd || !unsafe { IsWindowVisible(p) }.as_bool() {
            return false;
        }
        let mut owner_pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(p, Some(&mut owner_pid)) };
        thread != 0 && owner_pid == pid && window_is_enabled(p).unwrap_or(false)
    });
    // A disabled window is enough to stop. A same-process owned popup
    // describes the window state; it does not identify its text or purpose.
    Err(diagnostic(if owned_popup {
        "WX_SEND_POST_DISABLED_WITH_POPUP"
    } else {
        "WX_SEND_POST_WINDOW_DISABLED"
    }))
}

fn require_window_state(visible: bool, iconic: bool, expected_minimized: bool) -> Result<()> {
    if !visible || iconic != expected_minimized {
        return Err(diagnostic(if expected_minimized {
            "WX_SEND_POST_MINIMIZED_REQUIRED"
        } else {
            "WX_SEND_POST_EXPANDED_REQUIRED"
        }));
    }
    Ok(())
}

struct DpiScope(DPI_AWARENESS_CONTEXT);
impl DpiScope {
    fn new(hwnd: HWND) -> Result<Self> {
        let awareness =
            unsafe { GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(hwnd)) };
        if awareness != DPI_AWARENESS_PER_MONITOR_AWARE {
            return Err(diagnostic("WX_SEND_POST_DPI_UNVERIFIED"));
        }
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.0.is_null() {
            return Err(diagnostic("WX_SEND_POST_DPI_UNVERIFIED"));
        }
        Ok(Self(previous))
    }
}
impl Drop for DpiScope {
    fn drop(&mut self) {
        // Only this short-lived COM worker thread was changed.
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Geometry {
    screen: [i32; 4],
    client: [i32; 4],
    bounds: [i32; 4],
    layout: Option<[i32; 4]>,
    point: u32,
}

// Reject clipped, empty, stale/off-window and unrepresentable coordinates.
// WM_* mouse lParam coordinates are signed 16-bit client coordinates.
fn point_in_client(rect: [i32; 4], client: [i32; 4]) -> Result<u32> {
    let [left, top, right, bottom] = rect;
    let [cl, ct, cr, cb] = client;
    if cl != 0 || ct != 0 || cr <= 0 || cb <= 0 {
        return Err(invalid_geometry("客户区为空或原点不符合坐标约定"));
    }
    if right <= left || bottom <= top {
        return Err(invalid_geometry("按钮矩形为空或反向"));
    }
    if left < cl || top < ct || right > cr || bottom > cb {
        return Err(invalid_geometry("按钮矩形不完全位于当前客户区内"));
    }
    let x = i64::from(left) + (i64::from(right) - i64::from(left)) / 2;
    let y = i64::from(top) + (i64::from(bottom) - i64::from(top)) / 2;
    if x > i64::from(i16::MAX) || y > i64::from(i16::MAX) {
        return Err(invalid_geometry("按钮中心超出消息的有符号16位坐标范围"));
    }
    Ok(((y as u32) << 16) | x as u32)
}

fn checked_geometry(screen: [i32; 4], bounds: [i32; 4], client: [i32; 4]) -> Result<Geometry> {
    let point = point_in_client(bounds, client).map_err(|mut error| {
        // Only numeric geometry from this query; no names, text, or cached
        // expanded-window coordinates. Keep the rejecting predicate unchanged.
        error.message.push_str(&format!(
            "；screen={screen:?}；mapped={bounds:?}；client={client:?}"
        ));
        error
    })?;
    Ok(Geometry {
        screen,
        client,
        bounds,
        layout: None,
        point,
    })
}

// Qt preserves its widget layout while the native HWND is iconic. Both UIA
// rectangles are physical screen coordinates from the same currently-bound
// widget tree; their difference is the native client-local point consumed by
// Qt's WM_* handler. Never subtract the iconic HWND's off-screen origin, use a
// saved normal placement, or reuse a previous expanded-window snapshot.
fn checked_layout_geometry(screen: [i32; 4], layout: [i32; 4]) -> Result<Geometry> {
    let subtract = |a: i32, b: i32| a.checked_sub(b)
        .ok_or_else(|| invalid_geometry("布局相对坐标超出整数范围"));
    let bounds = [subtract(screen[0], layout[0])?, subtract(screen[1], layout[1])?,
        subtract(screen[2], layout[0])?, subtract(screen[3], layout[1])?];
    let client = [0, 0, subtract(layout[2], layout[0])?, subtract(layout[3], layout[1])?];
    let mut geometry = checked_geometry(screen, bounds, client).map_err(|mut error| {
        error.message.push_str(&format!("；layout={layout:?}"));
        error
    })?;
    geometry.layout = Some(layout);
    Ok(geometry)
}

fn rectangle(rect: RECT) -> [i32; 4] {
    [rect.left, rect.top, rect.right, rect.bottom]
}

fn geometry(context: &Context, root: &IUIAutomationElement, button: &IUIAutomationElement) -> Result<Geometry> {
    context.check()?;
    let _dpi = DpiScope::new(context.hwnd)?;
    if unsafe { button.CurrentProcessId() }.map_err(|e| os_error("send_post_button_owner", e))?
        as u32
        != context.pid
    {
        return Err(invalid_geometry("按钮所属进程不再匹配"));
    }
    if unsafe { button.CurrentIsOffscreen() }
        .map_err(|e| os_error("send_post_offscreen", e))?
        .as_bool()
        && !context.minimized
    {
        return Err(invalid_geometry("展开模式的按钮被标记为屏幕外"));
    }
    unsafe { SetLastError(ERROR_SUCCESS) };
    let style = unsafe { GetWindowLongPtrW(context.hwnd, GWL_EXSTYLE) };
    if style == 0 && unsafe { GetLastError() } != ERROR_SUCCESS {
        return Err(os_error("send_post_window_style", Error::from_thread()));
    }
    if style as u32 & WS_EX_LAYOUTRTL.0 != 0 {
        return Err(invalid_geometry("镜像窗口不适用当前坐标转换"));
    }
    // Minimized controls may report offscreen. Only their fresh, bound widget
    // layout may provide coordinates; the native icon rectangle is not it.
    let layout = if context.minimized {
        if unsafe { root.CurrentProcessId() }.map_err(|e| os_error("send_post_root_owner", e))? as u32 != context.pid {
            return Err(invalid_geometry("布局所属进程不再匹配"));
        }
        Some(unsafe { root.CurrentBoundingRectangle() }
            .map_err(|e| os_error("send_post_layout_rect", e))?)
    } else { None };
    let rect = unsafe { button.CurrentBoundingRectangle() }
        .map_err(|e| os_error("send_post_button_rect", e))?;
    if let Some(layout) = layout {
        let after = unsafe { root.CurrentBoundingRectangle() }
            .map_err(|e| os_error("send_post_layout_rect", e))?;
        if rectangle(layout) != rectangle(after) {
            return Err(diagnostic("WX_SEND_POST_GEOMETRY_CHANGED"));
        }
        context.check()?;
        return checked_layout_geometry(rectangle(rect), rectangle(layout));
    }
    let mut first = POINT {
        x: rect.left,
        y: rect.top,
    };
    let mut last = POINT {
        x: rect.right,
        y: rect.bottom,
    };
    if !unsafe { ScreenToClient(context.hwnd, &mut first) }.as_bool()
        || !unsafe { ScreenToClient(context.hwnd, &mut last) }.as_bool()
    {
        return Err(os_error("send_post_screen_to_client", Error::from_thread()));
    }
    let mut client = RECT::default();
    unsafe { GetClientRect(context.hwnd, &mut client) }
        .map_err(|e| os_error("send_post_client_rect", e))?;
    let bounds = [first.x, first.y, last.x, last.y];
    let client = [client.left, client.top, client.right, client.bottom];
    checked_geometry(
        [rect.left, rect.top, rect.right, rect.bottom],
        bounds,
        client,
    )
}

pub(super) struct Click {
    context: Context,
    root: IUIAutomationElement,
    button: IUIAutomationElement,
    geometry: Geometry,
}
impl Click {
    pub(super) fn prepare(context: &Context, root: &IUIAutomationElement, button: &IUIAutomationElement) -> Result<Self> {
        if !context.released()? {
            return Err(diagnostic("WX_SEND_POST_INPUT_BUSY"));
        }
        Ok(Self {
            context: *context,
            root: root.clone(),
            button: button.clone(),
            geometry: geometry(context, root, button)?,
        })
    }

    pub(super) fn perform(self, acknowledged: bool) -> Result<()> {
        if !self.context.released()? || geometry(&self.context, &self.root, &self.button)? != self.geometry {
            return Err(diagnostic("WX_SEND_POST_GEOMETRY_CHANGED"));
        }
        // Once a down could have been delivered, failures must leave this
        // operation unresolved. In particular, timing out does not cancel a
        // message that the receiver has already begun to process.
        post_sequence(self.geometry.point, |message, buttons, point| {
            if acknowledged {
                // The move now involves a cross-thread wait. Do not use its
                // pre-wait geometry to authorize the following button-down.
                if message == WM_LBUTTONDOWN
                    && (!self.context.released()?
                        || geometry(&self.context, &self.root, &self.button)? != self.geometry)
                {
                    return Err(diagnostic("WX_SEND_POST_GEOMETRY_CHANGED"));
                }
                if message == WM_LBUTTONUP {
                    // Button-down can take capture. Check the bound HWND and
                    // window state, but don't reject expected capture here.
                    self.context.check()?;
                }
                return dispatch_and_wait(self.context.hwnd, message, buttons, point);
            }
            unsafe {
                PostMessageW(
                    Some(self.context.hwnd),
                    message,
                    WPARAM(buttons),
                    LPARAM(point as isize),
                )
            }
            .map_err(|e| os_error("send_post_message", e))
        })
    }
}

fn dispatch_and_wait(hwnd: HWND, message: u32, buttons: usize, point: u32) -> Result<()> {
    // No separate WM_NULL fence: sent messages can run ahead of posted ones.
    // Wait on each real input message, in order. The target is in another
    // process; SMTO_NOTIMEOUTIFNOTHUNG would defeat the per-message bound.
    let (acknowledged, status) = unsafe {
        SetLastError(ERROR_SUCCESS);
        let result = SendMessageTimeoutW(
            hwnd,
            message,
            WPARAM(buttons),
            LPARAM(point as isize),
            SMTO_BLOCK | SMTO_ERRORONEXIT,
            250,
            None,
        );
        (result.0 != 0, GetLastError())
    };
    if !acknowledged {
        return Err(unacknowledged(message, status));
    }
    Ok(())
}

fn unacknowledged(message: u32, status: WIN32_ERROR) -> crate::domain::Diagnostic {
    let mut error = diagnostic(match message {
        WM_MOUSEMOVE => "WX_SEND_WIN32_MOVE_UNCONFIRMED",
        WM_LBUTTONDOWN => "WX_SEND_WIN32_DOWN_UNCONFIRMED",
        WM_LBUTTONUP => "WX_SEND_WIN32_UP_UNCONFIRMED",
        _ => unreachable!("fixed click sequence"),
    });
    error.stage = match status {
        ERROR_TIMEOUT => "win32_dispatch_timeout".into(),
        ERROR_SUCCESS => "win32_dispatch_unspecified".into(),
        code => format!("win32_dispatch_error_{}", code.0),
    };
    error
}

fn post_sequence(point: u32, mut post: impl FnMut(u32, usize, u32) -> Result<()>) -> Result<()> {
    for (message, buttons) in [(WM_MOUSEMOVE, 0), (WM_LBUTTONDOWN, 1), (WM_LBUTTONUP, 0)] {
        post(message, buttons, point)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};
    use windows::{
        Win32::{
            Foundation::LRESULT,
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
                HWND_MESSAGE, MSG, PostQuitMessage, RegisterClassW, SetWindowPos,
                SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
                UnregisterClassW, WM_CLOSE, WNDCLASSW, WS_CHILD, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
        core::w,
    };

    #[test]
    fn same_process_foreground_is_checked_by_window_relationship() {
        // These windows are never shown or activated. Pass their handles
        // directly so the test has no dependency on the real foreground.
        let make = |style, owner| unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("STATIC"), w!(""), style, 0, 0, 0, 0,
                owner, None, None, None,
            ).unwrap()
        };
        let main = make(WS_POPUP, None);
        let target = make(WS_POPUP, Some(main));
        let another_chat = make(WS_POPUP, Some(main));
        let dialog = make(WS_POPUP, Some(target));
        let nested_dialog = make(WS_POPUP, Some(dialog));
        let child = make(WS_CHILD, Some(target));

        let main_foreground = require_non_target_foreground(target, main, main);
        let other_foreground = require_non_target_foreground(target, another_chat, another_chat);
        let changed = require_non_target_foreground(target, main, another_chat);
        let target_relationships = [target, dialog, nested_dialog, child].map(|window| {
            require_non_target_foreground(target, window, window)
        });
        for window in [child, nested_dialog, dialog, another_chat, target, main] {
            unsafe { DestroyWindow(window) }.unwrap();
        }
        let stale = require_non_target_foreground(target, main, main);

        main_foreground.unwrap();
        other_foreground.unwrap();
        assert_eq!(changed.unwrap_err().code, "WX_SEND_POST_FOREGROUND_CHANGED");
        for result in target_relationships {
            assert_eq!(result.unwrap_err().code, "WX_SEND_POST_TARGET_FOREGROUND");
        }
        assert_eq!(stale.unwrap_err().code, "WX_SEND_POST_FOREGROUND_UNVERIFIED");
    }

    #[test]
    fn only_an_enabled_visible_owned_popup_explains_a_disabled_target() {
        let (disabled, enabled, visible, hidden, elsewhere) = unsafe {
            let base = |style, owner| {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("STATIC"), w!(""), style, 0, 0, 0, 0,
                    owner, None, None, None,
                ).unwrap()
            };
            let disabled = base(WS_POPUP | WS_DISABLED, None);
            let enabled = base(WS_POPUP, None);
            let visible = base(WS_POPUP, Some(disabled));
            let hidden = base(WS_POPUP, Some(disabled));
            let elsewhere = base(WS_POPUP, Some(enabled));
            for popup in [visible, elsewhere] {
                SetWindowPos(
                    popup, None, 0, 0, 0, 0,
                    SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
                ).unwrap();
            }
            (disabled, enabled, visible, hidden, elsewhere)
        };
        let pid = std::process::id();
        let original = require_enabled_window(disabled, pid);
        let unrelated = require_enabled_window(enabled, pid);
        unsafe { DestroyWindow(visible) }.unwrap();
        let without = require_enabled_window(disabled, pid);
        for window in [hidden, elsewhere, disabled, enabled] {
            unsafe { DestroyWindow(window) }.unwrap();
        }
        assert_eq!(original.unwrap_err().code, "WX_SEND_POST_DISABLED_WITH_POPUP");
        assert_eq!(without.unwrap_err().code, "WX_SEND_POST_WINDOW_DISABLED");
        assert!(unrelated.is_ok());
    }

    #[test]
    fn acknowledged_input_returns_after_the_target_handlers_in_order() {
        const SLOW_POINT: u32 = 0x0015000b;
        thread_local! {
            static HANDLED: std::cell::RefCell<Vec<(u32, usize, isize)>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        unsafe extern "system" fn receiver(
            hwnd: HWND, msg: u32, buttons: WPARAM, xy: LPARAM,
        ) -> LRESULT {
            match msg {
                WM_CLOSE => {
                    let _ = unsafe { DestroyWindow(hwnd) };
                    unsafe { PostQuitMessage(0) };
                    LRESULT(0)
                }
                WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
                    HANDLED.with(|log| log.borrow_mut().push((msg, buttons.0, xy.0)));
                    if msg == WM_LBUTTONDOWN && xy.0 == SLOW_POINT as isize {
                        // Deliberately start handling and remain busy after the
                        // caller's deadline, so timeout cannot mean no effect.
                        std::thread::sleep(Duration::from_millis(750));
                    }
                    // A handler returning zero is normal, distinct from an API failure.
                    LRESULT(0)
                }
                _ => unsafe { DefWindowProcW(hwnd, msg, buttons, xy) },
            }
        }
        let (ready, handle) = mpsc::sync_channel(0);
        let worker = std::thread::spawn(move || unsafe {
            let class = w!("WeChatCli_AcknowledgedClickTest");
            let instance =
                windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap().into();
            assert_ne!(RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(receiver),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            }), 0);
            let hwnd = CreateWindowExW(
                Default::default(), class, w!(""), Default::default(), 0, 0, 0, 0,
                Some(HWND_MESSAGE), None, Some(instance), None,
            ).unwrap();
            ready.send(hwnd.0 as usize).unwrap();
            let mut event = MSG::default();
            while GetMessageW(&mut event, None, 0, 0).0 > 0 {
                DispatchMessageW(&event);
            }
            UnregisterClassW(class, Some(instance)).unwrap();
            HANDLED.with(|log| log.take())
        });
        let hwnd = HWND(handle.recv_timeout(Duration::from_secs(2)).unwrap() as *mut _);
        let point = 0x0014000a;
        let result = post_sequence(point, |msg, buttons, xy| dispatch_and_wait(hwnd, msg, buttons, xy));
        let timed_out = post_sequence(SLOW_POINT, |msg, buttons, xy| {
            dispatch_and_wait(hwnd, msg, buttons, xy)
        });
        unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
        let handled = worker.join().unwrap();
        result.unwrap();
        let timeout = timed_out.unwrap_err();
        assert_eq!(timeout.code, "WX_SEND_WIN32_DOWN_UNCONFIRMED");
        assert!(matches!(timeout.stage.as_str(), "win32_dispatch_timeout" | "win32_dispatch_unspecified"));
        assert_eq!(handled, [
            (WM_MOUSEMOVE, 0, point as isize),
            (WM_LBUTTONDOWN, 1, point as isize),
            (WM_LBUTTONUP, 0, point as isize),
            (WM_MOUSEMOVE, 0, SLOW_POINT as isize),
            (WM_LBUTTONDOWN, 1, SLOW_POINT as isize),
        ]);
        assert_eq!(
            dispatch_and_wait(hwnd, WM_LBUTTONUP, 0, point).unwrap_err().code,
            "WX_SEND_WIN32_UP_UNCONFIRMED"
        );
    }

    #[test]
    fn requested_window_state_is_exact_and_hidden_is_never_accepted() {
        assert!(require_window_state(true, false, false).is_ok());
        assert!(require_window_state(true, true, true).is_ok());
        assert_eq!(
            require_window_state(true, true, false).unwrap_err().code,
            "WX_SEND_POST_EXPANDED_REQUIRED"
        );
        assert_eq!(
            require_window_state(true, false, true).unwrap_err().code,
            "WX_SEND_POST_MINIMIZED_REQUIRED"
        );
        for iconic in [false, true] {
            for expected in [false, true] {
                assert!(require_window_state(false, iconic, expected).is_err());
            }
        }
    }

    #[test]
    fn point_rejects_clipping_empty_and_signed_coordinate_overflow() {
        assert_eq!(
            point_in_client([100, 200, 180, 240], [0, 0, 800, 600]).unwrap(),
            (220 << 16) | 140
        );
        for rect in [
            [-1, 5, 20, 30],
            [5, -1, 20, 30],
            [5, 5, 801, 30],
            [5, 5, 20, 601],
            [5, 5, 5, 30],
            [5, 5, 20, 5],
        ] {
            assert!(point_in_client(rect, [0, 0, 800, 600]).is_err());
        }
        assert!(point_in_client([0, 0, 2, 2], [1, 0, 800, 600]).is_err());
        assert_eq!(
            point_in_client([32767, 32767, 32768, 32768], [0, 0, 40000, 40000]).unwrap(),
            0x7fff7fff
        );
        assert!(point_in_client([32768, 0, 32770, 2], [0, 0, 40000, 40000]).is_err());
        assert!(point_in_client([0, 32768, 2, 32770], [0, 0, 40000, 40000]).is_err());
    }

    #[test]
    fn minimized_geometry_failure_keeps_current_values_and_rejects_the_point() {
        let error = checked_geometry(
            [100, 200, 180, 240],
            [32092, 32200, 32172, 32240],
            [0, 0, 144, 20],
        )
        .unwrap_err();
        assert_eq!(error.code, "WX_SEND_POST_GEOMETRY_INVALID");
        assert!(error.message.contains("不完全位于当前客户区内"));
        assert!(error.message.contains("screen=[100, 200, 180, 240]"));
        assert!(
            error
                .message
                .contains("mapped=[32092, 32200, 32172, 32240]")
        );
        assert!(error.message.contains("client=[0, 0, 144, 20]"));
        let empty =
            checked_geometry([0; 4], [31992, 32000, 31992, 32000], [0, 0, 144, 20]).unwrap_err();
        assert!(empty.message.contains("按钮矩形为空或反向"));
        let valid =
            checked_geometry([100, 200, 180, 240], [10, 10, 90, 50], [0, 0, 800, 600]).unwrap();
        assert_eq!(valid.point, (30 << 16) | 50);
    }

    #[test]
    fn minimized_layout_uses_live_root_relative_coordinates_and_rejects_invalid_layouts() {
        let screen = [1950, 1003, 2006, 1027];
        let layout = [1429, 401, 2026, 1045];
        let actual = checked_layout_geometry(screen, layout).unwrap();
        assert_eq!(actual.bounds, [521, 602, 577, 626]);
        assert_eq!(actual.client, [0, 0, 597, 644]);
        assert_eq!(actual.point, (614 << 16) | 549);
        assert_eq!(actual.layout, Some(layout));
        // Moving to a monitor with a negative origin must retain the same local point.
        let translated = checked_layout_geometry([-1050, 3, -994, 27], [-1571, -599, -974, 45]).unwrap();
        assert_eq!(translated.point, actual.point);
        assert_ne!(translated, actual); // movement between prepare/perform is rejected
        for invalid in [[0; 4], [1429, 401, 2026, 401], [1429, 401, 1900, 1045],
            [1951, 401, 2026, 1045], [1429, 1004, 2026, 1045], [1429, 401, 2026, 1026]] {
            assert!(checked_layout_geometry(screen, invalid).is_err());
        }
        assert!(checked_layout_geometry([i32::MAX-1, 0, i32::MAX, 2], [i32::MIN, 0, i32::MAX, 3]).is_err());
        assert!(checked_layout_geometry([32768, 0, 32770, 2], [0, 0, 40000, 10]).is_err());
        assert!(checked_layout_geometry([0, 32768, 2, 32770], [0, 0, 10, 40000]).is_err());
    }

    #[test]
    fn one_addressed_sequence_and_no_retry_after_any_queue_error() {
        for fail_at in [None, Some(0), Some(1), Some(2)] {
            let mut calls = Vec::new();
            let result = post_sequence(0x0014000a, |msg, buttons, point| {
                calls.push((msg, buttons, point));
                if fail_at == Some(calls.len() - 1) {
                    Err(diagnostic("synthetic_queue_failure"))
                } else {
                    Ok(())
                }
            });
            let expected = [
                (WM_MOUSEMOVE, 0, 0x0014000a),
                (WM_LBUTTONDOWN, 1, 0x0014000a),
                (WM_LBUTTONUP, 0, 0x0014000a),
            ];
            assert_eq!(calls, expected[..fail_at.map_or(3, |n| n + 1)]);
            assert_eq!(result.is_ok(), fail_at.is_none());
        }
    }
}
