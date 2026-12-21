//! Native paint regression using owned windows and synthetic chats only.
//! Run explicitly on an unselected desktop named ExportTest*; never switch desktops.
use super::*;
use std::ffi::c_void;
use windows::Win32::{
    Foundation::{COLORREF, POINT},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::Input::KeyboardAndMouse::IsWindowEnabled,
};

// Keep the desktop guard test-only without adding a production windows feature.
#[link(name = "user32")]
unsafe extern "system" {
    #[link_name = "GetThreadDesktop"]
    fn thread_desktop(thread: u32) -> *mut c_void;
    #[link_name = "GetUserObjectInformationW"]
    fn object_information(
        object: *mut c_void,
        index: i32,
        value: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
}

fn require_isolated_desktop() {
    let mut name = [0u16; 256];
    let mut needed = 0;
    let ok = unsafe {
        object_information(
            thread_desktop(GetCurrentThreadId()),
            2, // UOI_NAME
            name.as_mut_ptr().cast(),
            std::mem::size_of_val(&name) as u32,
            &mut needed,
        )
    };
    assert_ne!(
        ok, 0,
        "cannot verify this thread's desktop; no windows created"
    );
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    assert!(
        String::from_utf16_lossy(&name[..end]).starts_with("ExportTest"),
        "native render test requires an unselected ExportTest* desktop; no windows created"
    );
}

struct OwnedWindow(HWND);
impl Drop for OwnedWindow {
    fn drop(&mut self) {
        // Destroying the parent also invokes the real pane's WM_NCDESTROY cleanup.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

fn deliver(window: HWND, job: Job) {
    let (sender, receiver) = mpsc::channel();
    PANE.with(|state| state.borrow_mut().as_mut().unwrap().job = Some(receiver));
    assert!(sender.send(Ok(job)).is_ok());
    send(window, WM_TIMER, TIMER, 0);
}

fn relative_rect(control: HWND, pane: HWND) -> RECT {
    let mut rect = RECT::default();
    unsafe { GetClientRect(control, &mut rect) }.unwrap();
    map_rect(rect, control, pane)
}

fn map_rect(rect: RECT, from: HWND, to: HWND) -> RECT {
    let mut points = [
        POINT {
            x: rect.left,
            y: rect.top,
        },
        POINT {
            x: rect.right,
            y: rect.bottom,
        },
    ];
    unsafe { MapWindowPoints(Some(from), Some(to), &mut points) };
    RECT {
        left: points[0].x,
        top: points[0].y,
        right: points[1].x,
        bottom: points[1].y,
    }
}

struct Paint {
    width: i32,
    height: i32,
    rgba: Vec<u8>,
}
impl Paint {
    fn count(&self, mut rect: RECT, color: COLORREF) -> usize {
        // Discard borders/round corners so paper-colored glyphs are actual text.
        rect.left += 8;
        rect.top += 6;
        rect.right -= 8;
        rect.bottom -= 6;
        assert!(rect.left >= 0 && rect.top >= 0);
        assert!(rect.right <= self.width && rect.bottom <= self.height);
        assert!(rect.left < rect.right && rect.top < rect.bottom);
        let rgb = [color.0 as u8, (color.0 >> 8) as u8, (color.0 >> 16) as u8];
        (rect.top..rect.bottom)
            .flat_map(|y| (rect.left..rect.right).map(move |x| (y, x)))
            .filter(|&(y, x)| {
                let offset = ((y * self.width + x) * 4) as usize;
                self.rgba[offset..offset + 3] == rgb
            })
            .count()
    }

    fn save(&self, name: &str) {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join(name);
        image::save_buffer(
            &path,
            &self.rgba,
            self.width as u32,
            self.height as u32,
            image::ColorType::Rgba8,
        )
        .unwrap();
        println!("owned synthetic pane image: {}", path.display());
    }
}

fn native_paint(window: HWND) -> Paint {
    let mut rect = RECT::default();
    unsafe { GetClientRect(window, &mut rect) }.unwrap();
    let width = rect.right;
    let height = rect.bottom;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    unsafe {
        let dc = CreateCompatibleDC(None);
        assert!(!dc.is_invalid());
        let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .expect("owned DIB allocation");
        let previous = SelectObject(dc, HGDIOBJ(bitmap.0));
        // Poison the target first: a blank/ignored native print cannot pass.
        let bytes =
            std::slice::from_raw_parts_mut(bits.cast::<u8>(), (width * height * 4) as usize);
        bytes.fill(0x95);
        let _ = RedrawWindow(
            Some(window),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
        );
        // This sends the real controls through their native WM_PRINT handlers,
        // including WM_DRAWITEM into export_pane::proc. No screen DC is read.
        send(
            window,
            WM_PRINT,
            dc.0 as usize,
            (PRF_CLIENT | PRF_ERASEBKGND | PRF_CHILDREN) as isize,
        );
        let _ = GdiFlush();
        let mut rgba = bytes.to_vec();
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            pixel[3] = 255;
        }
        SelectObject(dc, previous);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(dc);
        Paint {
            width,
            height,
            rgba,
        }
    }
}

#[test]
#[ignore = "requires an unselected ExportTest* desktop; only synthetic owned windows are rendered"]
fn native_narrow_export_pane_renders_selected_chat_and_preview_without_activation() {
    // Must precede even hidden fixture creation; accidental --ignored on Default
    // fails safely instead of putting a visible test window on the user's desktop.
    require_isolated_desktop();
    let foreground = unsafe { GetForegroundWindow() };
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
    let class = w!("ExportTestNativePane");
    assert_ne!(
        unsafe {
            RegisterClassW(&WNDCLASSW {
                hInstance: instance,
                lpszClassName: class,
                lpfnWndProc: Some(super::proc),
                ..Default::default()
            })
        },
        0
    );
    for width in [232, 272, 360] {
        let parent = OwnedWindow(
            unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    w!("ExportTest synthetic parent"),
                    WS_POPUP | WS_CLIPCHILDREN,
                    0,
                    0,
                    width,
                    660,
                    None,
                    None,
                    Some(instance),
                    None,
                )
            }
            .unwrap(),
        );
        let window = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                class,
                w!("合成会话渲染验证"),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_VSCROLL,
                0,
                0,
                width,
                660,
                Some(parent.0),
                None,
                Some(instance),
                None,
            )
        }
        .unwrap();
        let pane = Pane::new(window, instance).unwrap();
        let sessions = pane.ui.sessions;
        let preview = pane.ui.preview;
        let info = pane.ui.session_info;
        PANE.with(|state| {
            assert!(state.borrow().is_none());
            *state.borrow_mut() = Some(pane);
        });
        deliver(
            window,
            Job::Sessions(
                [
                    ("synthetic-chat-a", "产品讨论（合成）", "群聊"),
                    ("synthetic-chat-b", "家人群（合成）", "群聊"),
                    ("synthetic-chat-c", "文件传输助手（合成）", "私聊"),
                ]
                .into_iter()
                .map(|(id, display_name, kind)| export_io::ExportSession {
                    account_id: "synthetic-account".into(),
                    id: id.into(),
                    display_name: display_name.into(),
                    kind: kind.into(),
                    archived: true,
                    load_kind: None,
                })
                .collect(),
            ),
        );
        unsafe {
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(parent.0, SW_SHOWNOACTIVATE);
        }
        assert!(!unsafe { IsWindowEnabled(preview) }.as_bool());
        let button_rect = relative_rect(preview, window);
        let unselected = native_paint(window);
        assert!(
            unselected.count(button_rect, DISABLED) > 500,
            "unselected preview button must actually paint as disabled at {width}px"
        );

        send(sessions, LB_SETCURSEL, 1, 0);
        // Follow the native notification entry point, not pane.command directly.
        send(
            window,
            WM_COMMAND,
            SESSIONS as usize | ((LBN_SELCHANGE as usize) << 16),
            sessions.0 as isize,
        );
        assert!(unsafe { IsWindowEnabled(preview) }.as_bool());
        assert!(text(preview).contains("预览"));
        assert!(text(info).contains("家人群（合成）"));
        PANE.with(|state| {
            let state = state.borrow();
            let request = state.as_ref().unwrap().prepare_request().unwrap();
            assert_eq!(request.account_id, "synthetic-account");
            assert_eq!(request.conversation_id, "synthetic-chat-b");
        });
        let mut row = RECT::default();
        assert!(send(sessions, LB_GETITEMRECT, 1, &mut row as *mut RECT as isize).0 >= 0);
        let row = map_rect(row, sessions, window);
        let selected = native_paint(window);
        selected.save(&format!("export-pane-selected-{width}.png"));
        assert!(
            selected.count(row, GREEN) > 1000,
            "selected chat background must actually paint green at {width}px"
        );
        assert!(
            selected.count(row, PAPER) > 20,
            "selected chat must paint its light title glyphs at {width}px"
        );
        assert!(
            selected.count(button_rect, GREEN) > 500,
            "enabled preview button must actually paint green at {width}px"
        );
        assert!(
            selected.count(button_rect, PAPER) > 20,
            "enabled preview button must paint its light caption at {width}px"
        );
        assert_eq!(
            unsafe { GetForegroundWindow() },
            foreground,
            "owned fixture must never activate"
        );
        drop(parent);
        PANE.with(|state| assert!(state.borrow().is_none()));
    }
    unsafe { UnregisterClassW(class, Some(instance)) }.unwrap();
}
