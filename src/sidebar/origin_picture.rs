//! In-place viewer in the existing read-only origin window.
use super::*;
use crate::sidebar::origin::images::Frame;
use windows::Win32::{
    Foundation::{COLORREF, POINT},
    UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
};

const TIMER: usize = 710;
const INFO: i32 = 711;
const PREV: i32 = 712;
const NEXT: i32 = 713;
const MINUS: i32 = 714;
const PLUS: i32 = 715;
const ACTUAL: i32 = 716;
const FIT: i32 = 717;
const FOCUS: i32 = 718;

type Loaded = std::result::Result<Frame, String>;
#[derive(Default)]
struct View {
    area: RECT,
    scale: Option<f64>,
    dx: f64,
    dy: f64,
    expanded: bool,
    drag: Option<(i32, i32, bool)>,
}

impl View {
    fn inside(&self, x: i32, y: i32) -> bool {
        x >= self.area.left && x < self.area.right && y >= self.area.top && y < self.area.bottom
    }
    fn size(&self) -> (f64, f64) {
        (
            f64::from((self.area.right - self.area.left).max(1)),
            f64::from((self.area.bottom - self.area.top).max(1)),
        )
    }
    fn zoom(&self, frame: &Frame) -> f64 {
        let (w, h) = self.size();
        self.scale.unwrap_or_else(|| {
            (w / frame.width as f64)
                .min(h / frame.height as f64)
                .min(1.)
        })
    }
    fn rect(&mut self, f: &Frame) -> RECT {
        let (w, h) = self.size();
        let s = self.zoom(f);
        let width = (f.width as f64 * s).round().max(1.);
        let height = (f.height as f64 * s).round().max(1.);
        let mx = ((width - w) * 0.5).max(0.);
        let my = ((height - h) * 0.5).max(0.);
        self.dx = self.dx.clamp(-mx, mx);
        self.dy = self.dy.clamp(-my, my);
        let left = self.area.left + ((w - width) * 0.5 + self.dx).round() as i32;
        let top = self.area.top + ((h - height) * 0.5 + self.dy).round() as i32;
        RECT {
            left,
            top,
            right: left + width as i32,
            bottom: top + height as i32,
        }
    }
    fn change(&mut self, frame: &Frame, scale: Option<f64>, point: Option<(i32, i32)>) {
        let old = self.zoom(frame);
        self.scale = scale.map(|s| s.clamp(0.01, 8.));
        let ratio = self.zoom(frame) / old;
        let (x, y) = point
            .map(|(x, y)| {
                (
                    f64::from(x) - f64::from(self.area.left + self.area.right) / 2.,
                    f64::from(y) - f64::from(self.area.top + self.area.bottom) / 2.,
                )
            })
            .unwrap_or((0., 0.));
        self.dx = x + (self.dx - x) * ratio;
        self.dy = y + (self.dy - y) * ratio;
        self.rect(frame);
    }
}

fn bitmap_info(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}
fn draw(dc: HDC, view: &mut View, f: &Frame) -> i32 {
    unsafe {
        let dst = view.rect(f);
        let bitmap = bitmap_info(f.width, f.height);
        let _ = SetStretchBltMode(
            dc,
            if view.zoom(f) < 1. {
                HALFTONE
            } else {
                COLORONCOLOR
            },
        );
        let _ = SetBrushOrgEx(dc, 0, 0, None);
        StretchDIBits(
            dc,
            dst.left,
            dst.top,
            dst.right - dst.left,
            dst.bottom - dst.top,
            0,
            0,
            f.width,
            f.height,
            Some(f.pixels.as_ptr().cast()),
            &bitmap,
            DIB_RGB_COLORS,
            SRCCOPY,
        )
    }
}
struct Viewer {
    hwnd: HWND,
    gallery: Gallery,
    frame: Option<Frame>,
    pending: Option<(Instant, Receiver<Loaded>)>,
    error: Option<String>,
    view: View,
}
thread_local! {static ACTIVE:RefCell<Option<Viewer>>=const {RefCell::new(None)};}

fn child(window: HWND, id: i32) -> Option<HWND> {
    unsafe { GetDlgItem(Some(window), id) }.ok()
}

impl Viewer {
    fn load(&mut self) {
        let slot = self.gallery.slides[self.gallery.index].clone();
        let root = self.gallery.root.clone();
        self.frame = None;
        self.error = None;
        self.pending = None;
        self.view = View {
            area: self.view.area,
            expanded: self.view.expanded,
            ..Default::default()
        };
        let (tx, rx) = mpsc::channel();
        if unsafe { SetTimer(Some(self.hwnd), TIMER, 90, None) } == 0
            || std::thread::Builder::new()
                .name("origin-image".into())
                .spawn(move || {
                    let _ = tx.send(slot.load(&root));
                })
                .is_err()
        {
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER) };
            self.error = Some("无法启动图片核对。".into());
        } else {
            self.pending = Some((Instant::now(), rx));
        }
        self.refresh();
    }
    fn refresh(&self) {
        let pos = self.gallery.index;
        let slide = &self.gallery.slides[pos];
        let total = self.gallery.slides.len();
        let status = if let Some(frame) = &self.frame {
            format!(
                "{} × {}  ·  {:.0}%  ·  {}  ·  SHA-256 {}…",
                frame.width,
                frame.height,
                self.view.zoom(frame) * 100.,
                frame.quality,
                &frame.digest[..12]
            )
        } else {
            self.error
                .clone()
                .unwrap_or_else(|| "正在核对本机图片…".into())
        };
        if let Some(info) = child(self.hwnd, INFO) {
            set_text(
                info,
                &format!(
                    "图片 {}/{}  ·  来源 {}  ·  {}  ·  {}\r\n{}",
                    pos + 1,
                    total,
                    slide.number,
                    slide.time,
                    if self.view.expanded {
                        "拖动平移，滚轮缩放"
                    } else {
                        "点击图片放大"
                    },
                    status
                ),
            );
        }
        for id in PREV..=FOCUS {
            if let Some(button) = child(self.hwnd, id) {
                set_enabled(
                    button,
                    match id {
                        PREV => self.pending.is_none() && pos > 0,
                        NEXT => self.pending.is_none() && pos + 1 < total,
                        FOCUS => self.view.expanded || self.frame.is_some(),
                        _ => self.frame.is_some(),
                    },
                );
                if id == FOCUS {
                    set_text(
                        button,
                        if self.view.expanded {
                            "返回依据"
                        } else {
                            "查看大图"
                        },
                    );
                }
            }
        }
        self.invalidate();
    }
    fn invalidate(&self) {
        let _ = unsafe { InvalidateRect(Some(self.hwnd), Some(&self.view.area), false) };
    }
    fn poll(&mut self) {
        let Some((time, rx)) = &self.pending else {
            return;
        };
        let loaded = if time.elapsed() > Duration::from_secs(12) {
            Err("图片核对超时，请重新打开依据。".into())
        } else {
            match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err("图片核对中断。".into()),
            }
        };
        self.pending = None;
        let _ = unsafe { KillTimer(Some(self.hwnd), TIMER) };
        match loaded {
            Ok(frame) => self.frame = Some(frame),
            Err(reason) => self.error = Some(reason),
        }
        self.refresh();
    }
    fn select(&mut self, id: i32) {
        if self.pending.is_some() {
            return;
        }
        let index = self.gallery.index;
        let next = match id {
            PREV if index > 0 => index - 1,
            NEXT if index + 1 < self.gallery.slides.len() => index + 1,
            _ => return,
        };
        self.gallery.index = next;
        let slot = &self.gallery.slides[next];
        if let Some(details) = &slot.details
            && let Some(editor) = child(self.hwnd, EDIT)
        {
            set_text(
                editor,
                &format!("微信定位未确认\n本机图片依据\n{details}").replace('\n', "\r\n"),
            );
            send(editor, EM_SETSEL, 0, 0);
        }
        self.load();
    }
    fn change(&mut self, id: i32, point: Option<(i32, i32)>) -> bool {
        if matches!(id, PREV | NEXT) {
            self.select(id);
            return false;
        }
        if id == FOCUS {
            self.view.expanded = !self.view.expanded;
            self.view.scale = None;
            self.view.dx = 0.;
            self.view.dy = 0.;
            return true;
        }
        let Some(frame) = &self.frame else {
            return false;
        };
        let zoom = self.view.zoom(frame);
        let next = match id {
            MINUS => Some(zoom / 1.4),
            PLUS => Some(zoom * 1.4),
            ACTUAL => Some(1.),
            _ => None,
        };
        self.view.change(frame, next, point);
        self.refresh();
        false
    }
    fn paint(&mut self) {
        let mut ps = PAINTSTRUCT::default();
        unsafe {
            let dc = BeginPaint(self.hwnd, &mut ps);
            let area = self.view.area;
            crate::sidebar::fill(dc, ps.rcPaint, PAPER);
            if area.right > area.left && area.bottom > area.top {
                let _ = IntersectClipRect(dc, area.left, area.top, area.right, area.bottom);
                crate::sidebar::fill(dc, area, COLORREF(0x00ede9e6));
                if let Some(f) = &self.frame {
                    draw(dc, &mut self.view, f);
                }
            }
            let _ = EndPaint(self.hwnd, &ps);
        }
    }
}

pub(super) fn attach(
    window: HWND,
    instance: HINSTANCE,
    font: HFONT,
    gallery: Gallery,
) -> Result<()> {
    for (id, caption) in [
        (INFO, w!("")),
        (PREV, w!("上一张")),
        (NEXT, w!("下一张")),
        (MINUS, w!("缩小")),
        (PLUS, w!("放大")),
        (ACTUAL, w!("1:1")),
        (FIT, w!("适应")),
        (FOCUS, w!("查看大图")),
    ] {
        let label = id == INFO;
        let control = unsafe {
            CreateWindowExW(
                Default::default(),
                if label { w!("STATIC") } else { w!("BUTTON") },
                caption,
                WS_CHILD | WS_VISIBLE | if label { WINDOW_STYLE(0) } else { WS_TABSTOP },
                0,
                0,
                0,
                0,
                Some(window),
                Some(HMENU(id as usize as *mut _)),
                Some(instance),
                None,
            )?
        };
        send(control, WM_SETFONT, font.0 as usize, 0);
    }
    let mut viewer = Viewer {
        hwnd: window,
        gallery,
        frame: None,
        pending: None,
        error: None,
        view: View::default(),
    };
    viewer.load();
    ACTIVE.with_borrow_mut(|v| *v = Some(viewer));
    Ok(())
}

pub(super) fn font(window: HWND, font: HFONT) {
    for id in INFO..=FOCUS {
        if let Some(control) = child(window, id) {
            send(control, WM_SETFONT, font.0 as usize, 1);
        }
    }
}

pub(super) fn layout(
    window: HWND,
    editor: HWND,
    margin: i32,
    width: i32,
    bottom: i32,
    dpi: i32,
) -> i32 {
    ACTIVE.with(|state| {
        let Ok(mut state) = state.try_borrow_mut() else {
            return margin;
        };
        let Some(v) = state.as_mut().filter(|v| v.hwnd == window) else {
            return margin;
        };
        let px = |n: i32| n * dpi / 96;
        let gap = px(5);
        let h = px(30);
        let w = ((width - gap * 6) / 7).clamp(1, px(90));
        if let Some(info) = child(window, INFO) {
            place(info, margin, margin, width, px(46));
        }
        let bar = margin + px(46);
        for id in PREV..=FOCUS {
            if let Some(control) = child(window, id) {
                place(control, margin + (id - PREV) * (w + gap), bar, w, h);
            }
        }
        let top = bar + h + gap;
        let max = (bottom - top).max(0);
        let height = if v.view.expanded {
            max
        } else {
            (max * 55 / 100).min(px(360))
        };
        v.view.area = RECT {
            left: margin,
            top,
            right: margin + width,
            bottom: top + height,
        };
        set_visible(editor, !v.view.expanded);
        v.refresh();
        top + height + gap
    })
}

pub(super) fn handle(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    if !matches!(
        message,
        WM_NCDESTROY
            | WM_PAINT
            | WM_COMMAND
            | WM_TIMER
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_MOUSEMOVE
            | WM_MOUSEWHEEL
            | WM_CAPTURECHANGED
    ) {
        return false;
    }
    let mut relayout = false;
    let handled = ACTIVE.with(|cell| {
        let Ok(mut current) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(v) = current.as_mut().filter(|v| v.hwnd == window) else {
            return false;
        };
        let mut x = lparam.0 as i16 as i32;
        let mut y = (lparam.0 >> 16) as i16 as i32;
        match message {
            WM_NCDESTROY => {
                let _ = unsafe { KillTimer(Some(window), TIMER) };
                *current = None;
                return false;
            }
            WM_TIMER if wparam.0 == TIMER => v.poll(),
            WM_PAINT => v.paint(),
            WM_COMMAND if wparam.0 >> 16 == BN_CLICKED as usize => {
                let id = wparam.0 as u16 as i32;
                if !(PREV..=FOCUS).contains(&id)
                    || !child(window, id).is_some_and(|c| c.0 as isize == lparam.0)
                {
                    return false;
                }
                relayout = v.change(id, None);
            }
            WM_MOUSEWHEEL if v.frame.is_some() => {
                let mut pt = POINT { x, y };
                if !unsafe { ScreenToClient(window, &mut pt) }.as_bool() {
                    return false;
                }
                x = pt.x;
                y = pt.y;
                if !v.view.inside(x, y) {
                    return false;
                }
                v.change(
                    if ((wparam.0 >> 16) as i16) > 0 {
                        PLUS
                    } else {
                        MINUS
                    },
                    Some((x, y)),
                );
            }
            WM_LBUTTONDOWN if v.view.inside(x, y) && v.frame.is_some() => {
                v.view.drag = Some((x, y, false));
                let _ = unsafe { SetCapture(window) };
            }
            WM_MOUSEMOVE if v.view.drag.is_some() => {
                if let Some((px, py, moved)) = v.view.drag {
                    if !moved && (x - px).abs() + (y - py).abs() < 4 {
                        return true;
                    }
                    v.view.dx += f64::from(x - px);
                    v.view.dy += f64::from(y - py);
                    v.view.drag = Some((x, y, true));
                    v.invalidate();
                }
            }
            WM_LBUTTONUP if v.view.drag.is_some() => {
                let moved = v.view.drag.take().unwrap().2;
                let _ = unsafe { ReleaseCapture() };
                if !moved && v.view.inside(x, y) {
                    if !v.view.expanded {
                        relayout = v.change(FOCUS, None);
                    } else {
                        v.change(
                            if v.view.scale.is_some() { FIT } else { ACTUAL },
                            Some((x, y)),
                        );
                    }
                }
            }
            WM_CAPTURECHANGED => {
                v.view.drag = None;
                return false;
            }
            _ => return false,
        }
        true
    });
    if relayout && let Some(editor) = child(window, EDIT) {
        super::layout(window, editor);
    }
    handled
}

#[cfg(test)]
pub(in crate::sidebar) fn exercise_hidden(
    content: &str,
    count: usize,
) -> Vec<(usize, i32, i32, String, String)> {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    let class = w!("WeChatOriginLocalHiddenTest");
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
    let wc = WNDCLASSW {
        hInstance: instance,
        lpszClassName: class,
        lpfnWndProc: Some(super::proc),
        ..Default::default()
    };
    assert_ne!(unsafe { RegisterClassW(&wc) }, 0);
    struct Guard(HWND);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
    let host = Guard(
        unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .unwrap(),
    );
    let frame =
        Guard(super::create(host.0, HFONT::default(), content, false, class, false).unwrap());
    let window = frame.0;
    let click = |id| {
        let button = child(window, id).unwrap();
        send(window, WM_COMMAND, id as usize, button.0 as isize);
    };
    let ready = || {
        let started = Instant::now();
        loop {
            send(window, WM_TIMER, TIMER, 0);
            if ACTIVE.with_borrow(|s| s.as_ref().unwrap().pending.is_none()) {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(15));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!unsafe { IsWindowVisible(window) }.as_bool());
        ACTIVE.with_borrow(|s| {
            let view = s.as_ref().unwrap();
            let slot = &view.gallery.slides[view.gallery.index];
            assert!(
                view.error.is_none(),
                "image unavailable: {}",
                view.error.as_deref().unwrap_or("")
            );
            let f = view.frame.as_ref().unwrap();
            assert_eq!(f.pixels.len(), (f.width * f.height * 4) as usize);
            assert!(
                view.view.area.right > view.view.area.left
                    && view.view.area.bottom > view.view.area.top
            );
            (
                slot.number,
                f.width,
                f.height,
                f.digest.clone(),
                f.quality.to_owned(),
            )
        })
    };
    let mut observed = vec![ready()];
    click(FOCUS);
    click(ACTUAL);
    ACTIVE.with_borrow(|s| {
        let v = s.as_ref().unwrap();
        assert!(v.view.expanded && v.view.scale == Some(1.));
    });
    click(PLUS);
    ACTIVE.with_borrow(|s| assert!(s.as_ref().unwrap().view.scale.unwrap() > 1.));
    click(FIT);
    for _ in 1..count {
        click(NEXT);
        ACTIVE.with_borrow(|s| assert!(s.as_ref().unwrap().frame.is_none()));
        observed.push(ready());
    }
    if count > 1 {
        click(PREV);
        let previous = ready();
        assert!(previous == observed[count - 2]);
    }
    click(FOCUS);
    ACTIVE.with_borrow(|s| assert!(!s.as_ref().unwrap().view.expanded));
    drop(frame);
    assert!(ACTIVE.with_borrow(Option::is_none));
    drop(host);
    unsafe { UnregisterClassW(class, Some(instance)) }.unwrap();
    observed
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn top_down_bgrx_draws_the_correct_pixels_in_an_owned_memory_bitmap() {
        // Only this synthetic 2x2 memory bitmap. Never read the desktop.
        let f = Frame {
            width: 2,
            height: 2,
            pixels: vec![
                0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255,
            ],
            quality: "",
            digest: String::new(),
        };
        let mut view = View {
            area: RECT {
                left: 0,
                top: 0,
                right: 2,
                bottom: 2,
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut ptr = std::ptr::null_mut();
            let bitmap = CreateDIBSection(
                Some(dc),
                &bitmap_info(2, 2),
                DIB_RGB_COLORS,
                &mut ptr,
                None,
                0,
            )
            .unwrap();
            let previous = SelectObject(dc, HGDIOBJ(bitmap.0));
            let lines = draw(dc, &mut view, &f);
            let values = [
                GetPixel(dc, 0, 0).0,
                GetPixel(dc, 1, 0).0,
                GetPixel(dc, 0, 1).0,
                GetPixel(dc, 1, 1).0,
            ];
            SelectObject(dc, previous);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            assert_eq!(lines.abs(), 2);
            assert_eq!(values, [0xff, 0xff00, 0xff0000, 0xffffff]);
        }
    }
    #[test]
    fn fit_native_pixels_and_drag_reach_each_corner_without_distortion() {
        let f = Frame {
            width: 1440,
            height: 1000,
            pixels: vec![],
            quality: "",
            digest: String::new(),
        };
        let mut v = View {
            area: RECT {
                left: 10,
                top: 24,
                right: 730,
                bottom: 524,
            },
            ..Default::default()
        };
        assert_eq!(v.zoom(&f), 0.5);
        v.change(&f, Some(1.), None);
        let rect = v.rect(&f);
        assert_eq!(
            (rect.right - rect.left, rect.bottom - rect.top),
            (1440, 1000)
        );
        v.dx = 9999.;
        v.dy = 9999.;
        let rect = v.rect(&f);
        assert_eq!((rect.left, rect.top), (10, 24));
        v.dx = -9999.;
        v.dy = -9999.;
        let rect = v.rect(&f);
        assert_eq!((rect.right, rect.bottom), (730, 524));
        v.change(&f, None, None);
        assert_eq!((v.dx, v.dy), (0., 0.));
    }
}
