//! Match a user-supplied selected-chat reference, without touching search or the keyboard.
use super::*;
use serde_json::{Value, json};

fn same_avatar(a: &View, origin: [i32; 4], b: &View, x: i32, y: i32) -> bool {
    let mut diff = 0u32;
    for dy in (18..46).step_by(2) {
        for dx in (16..44).step_by(2) {
            let i = (((origin[1] + dy) * a.w + origin[0] + dx) * 4) as usize;
            let j = (((y + dy) * b.w + x + dx) * 4) as usize;
            for ch in 0..3 {
                diff += u32::from(a.b[i + ch].abs_diff(b.b[j + ch]));
            }
        }
        if diff > 588 * 3 {
            return false;
        }
    }
    true
}

pub(crate) fn open_from(
    p: &ProcessInstance,
    handle: usize,
    name: &str,
    path: &std::path::Path,
    live: impl Fn() -> Result<()>,
) -> Result<Value> {
    let h = HWND(handle as *mut _);
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(win_error("WinRT"))?;
    let _rt = Runtime;
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let engine = Language::CreateLanguage(&HSTRING::from("zh-Hans"))
        .and_then(|l| OcrEngine::TryCreateFromLanguage(&l))
        .map_err(win_error("中文识别"))?;
    let (w, height) = ready_main(p, h)?;
    if !path.is_file() || path.metadata().map_err(|_| refuse())?.len() > 16_000_000 {
        return Err(refuse());
    }
    let mut decoder = image::ImageReader::open(path).map_err(|_| refuse())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(3800);
    limits.max_image_height = Some(2150);
    decoder.limits(limits);
    let mut im = decoder.decode().map_err(|_| refuse())?.into_rgba8();
    if im.width() < 760 || im.height() < 500 || im.width() > 3800 || im.height() > 2150 {
        return Err(refuse());
    }
    for pixel in im.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let a = View {
        w: im.width() as i32,
        h: im.height() as i32,
        b: im.into_raw(),
    };
    let check = a.observe(&engine, name, "")?;
    if !check.header || !check.selected {
        return Err(refuse());
    }
    let origin = check.row.ok_or_else(refuse)?;
    let foreground = unsafe { GetForegroundWindow() };
    let guard = || {
        live()?;
        trial::input_target_ready(h)?;
        let mut owner = 0;
        if foreground.is_invalid()
            || unsafe { GetForegroundWindow() } != foreground
            || unsafe { GetWindowThreadProcessId(foreground, Some(&mut owner)) } == 0
            || owner == p.pid
            || ready_main(p, h)? != (w, height)
        {
            return Err(refuse());
        }
        Ok(())
    };
    let frame = || -> Result<View> {
        guard()?;
        Ok(View {
            w,
            h: height,
            b: capture(h, w, height)?,
        })
    };
    let first = frame()?;
    // When the selection is outside the visible list, anchor the column
    // to the reference's empty search box, never to a guessed screen point.
    let mut anchors = Vec::new();
    for left in 60..=71 {
        let mut d = 0usize;
        for y in 41..72 {
            for x in 11..154 {
                let i = ((y * a.w + origin[0] + x) * 4) as usize;
                let j = ((y * first.w + left + x) * 4) as usize;
                d += usize::from(a.b[i + 1].abs_diff(first.b[j + 1]) > 24);
            }
        }
        anchors.push((d, left));
    }
    anchors.sort();
    let left = if anchors[0].0 < 55 && anchors[1].0 > anchors[0].0 + 40 {
        anchors[0].1
    } else {
        first.active().ok_or_else(refuse)?[0]
    };
    let right = left + origin[2] - origin[0];
    if !(60..=71).contains(&left) || !(180..=410).contains(&(right - left)) {
        return Err(refuse());
    }
    let locate = |v: &View| -> Result<Option<i32>> {
        let mut found = None;
        for y in 78..height - 55 {
            if same_avatar(&a, origin, v, left, y) {
                if !v.matches(
                    &engine,
                    [left + 52, y + 8, right - left - 106, 29],
                    v.green(left + 5, y + 10),
                    name,
                )? {
                    continue;
                }
                if found.is_some_and(|prior: i32| (prior - y).abs() > 3) {
                    return Err(refuse());
                }
                found = Some(y)
            }
        }
        Ok(found)
    };
    let mut prev = None;
    for n in 0..=16 {
        let v = frame()?;
        if let Some(y) = locate(&v)? {
            if !v.green(left + 5, y + 10) {
                let now = frame()?;
                if locate(&now)? != Some(y) {
                    return Err(refuse());
                }
                guard()?;
                click(h, left + 83, y + 23)?;
                std::thread::sleep(Duration::from_millis(400));
            }
            let selected = frame()?;
            let view = selected.observe(&engine, name, "")?;
            let verified = view.header
                && view.selected
                && view
                    .row
                    .is_some_and(|r| same_avatar(&a, origin, &selected, r[0], r[1]));
            return Ok(json!({"matched":true,"opened":verified,"pages":n+1,"submitted":false}));
        }
        let marker = window_crop(&v.b, w, left + 12, 90, 36, height - 150);
        if n == 16 || prev.as_ref() == Some(&marker) {
            return Ok(json!({"matched":false,"pages":n+1,"submitted":false}));
        }
        prev = Some(marker);
        let mut r = RECT::default();
        unsafe { GetWindowRect(h, &mut r) }.map_err(win_error("窗口尺寸"))?;
        let point = (((r.top + height / 2) & 65535) << 16) | ((r.left + left + 80) & 65535);
        guard()?;
        trial::addressed(h, WM_MOUSEWHEEL, (240usize) << 16, point as isize)?;
        std::thread::sleep(Duration::from_millis(340));
    }
    Err(refuse())
}
