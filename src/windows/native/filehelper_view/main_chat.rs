//! Main-window, light-theme personal chat. No screen or clipboard reads.
//! Only the two name labels, composer and send button are compared locally.
use super::*;
use crate::domain::ProcessInstance;
use trial::window_crop;
use windows::Win32::UI::HiDpi::GetDpiForWindow;

mod locate;
pub(crate) use locate::open_from;

fn refuse() -> Diagnostic {
    Diagnostic::new(
        "WX_MAIN_MISMATCH",
        "main_chat",
        "check",
        "未核对到唯一的微信主窗口或当前会话布局",
        "保留微信现场，检查目标和草稿，勿自动重发",
    )
}

fn ready_main(p: &ProcessInstance, h: HWND) -> Result<(i32, i32)> {
    super::super::verify_send_process(p)?;
    let mut pid = 0;
    let mut title = [0u16; 32];
    let mut r = RECT::default();
    unsafe {
        let n = GetWindowTextW(h, &mut title) as usize;
        if GetWindowThreadProcessId(h, Some(&mut pid)) == 0
            || pid != p.pid
            || !IsWindowVisible(h).as_bool()
            || IsIconic(h).as_bool()
            || GetAncestor(h, GA_ROOT) != h
            || GetDpiForWindow(h) != 96
            || !matches!(
                String::from_utf16_lossy(&title[..n]).as_str(),
                "微信" | "Weixin" | "WeChat"
            )
        {
            return Err(refuse());
        }
        GetWindowRect(h, &mut r).map_err(win_error("主窗口尺寸"))?;
    }
    let size = (r.right - r.left, r.bottom - r.top);
    if !(760..=3800).contains(&size.0) || !(500..=2150).contains(&size.1) {
        return Err(refuse());
    }
    Ok(size)
}

struct View {
    w: i32,
    h: i32,
    b: Vec<u8>,
}
impl View {
    fn green(&self, x: i32, y: i32) -> bool {
        let i = ((y * self.w + x) * 4) as usize;
        let [b, g, r] = [self.b[i], self.b[i + 1], self.b[i + 2]];
        g > 125 && r < 70 && b < 155 && g.saturating_sub(b) > 25
    }
    fn active(&self) -> Option<[i32; 4]> {
        let mut rows = Vec::<[i32; 4]>::new();
        for y in 74..self.h - 4 {
            let Some(x) = (45..95).find(|&x| self.green(x, y)) else {
                continue;
            };
            let Some(right) = (x + 145..(x + 440).min(self.w - 420))
                .rev()
                .find(|&i| self.green(i, y))
            else {
                continue;
            };
            if (x..=right).filter(|&i| self.green(i, y)).count() as i32 * 100 < (right - x) * 55 {
                continue;
            }
            if let Some(r) = rows.last_mut().filter(|r| y - r[3] <= 14) {
                r[3] = y + 1;
                r[0] = r[0].max(x);
                r[2] = r[2].min(right + 1);
            } else {
                rows.push([x, y, right + 1, y + 1])
            }
        }
        rows.retain(|r| (60..=69).contains(&(r[3] - r[1])));
        (rows.len() == 1).then(|| rows[0])
    }
    // 96 DPI WeChat 4.1.9.57 light-theme 发送 label. Windows OCR often
    // returns no words on this 11 px font. Compare the ink within the button.
    fn send_label(&self, left: i32, top: i32, enabled: bool) -> bool {
        const LABEL: [&str; 11] = [
            ".##..#.##...##...#...##.",
            ".#..##...#...##..##.##..",
            ".#..##........#.########",
            ".###########.......#....",
            "....#.......###....#....",
            "...########..###########",
            "...##....#...##....#....",
            "..##.#..##...##...####..",
            "..#...###....#####....##",
            ".#...####....##.........",
            "#####....####..#########",
        ];
        (-2..=2).any(|dx| {
            (-2..=2).any(|dy| {
                let mut shared = 0;
                let mut total = 0;
                for (j, row) in LABEL.iter().enumerate() {
                    for (i, c) in row.bytes().enumerate() {
                        let x = left + 16 + dx + i as i32;
                        let y = top + 7 + dy + j as i32;
                        let k = ((y * self.w + x) * 4) as usize;
                        let actual = if enabled {
                            self.b[k + 2] > 102
                        } else {
                            self.b[k + 1] < 221
                        };
                        let expected = c == b'#';
                        total += usize::from(actual) + usize::from(expected);
                        shared += usize::from(actual && expected);
                    }
                }
                shared * 200 >= total * 85
            })
        })
    }
    fn matches(
        &self,
        engine: &OcrEngine,
        rect: [i32; 4],
        white: bool,
        expected: &str,
    ) -> Result<bool> {
        let [x, y, w, h] = rect;
        if x < 0 || y < 0 || w <= 0 || h <= 0 || x + w > self.w || y + h > self.h {
            return Err(refuse());
        }
        let mut crop = window_crop(&self.b, self.w, x, y, w, h);
        for p in crop.pixels_mut() {
            let v = if white {
                255 - p[2]
            } else if expected == "发送" {
                if p[1] < 210 { 0 } else { 255 }
            } else {
                p[1]
            };
            p.0 = [v, v, v, 255]
        }
        let max = OcrEngine::MaxImageDimension().map_err(win_error("OCR 上限"))? as i32;
        for scale in [4, 3, 2, 1] {
            if w * scale > max {
                continue;
            }
            let large = image::imageops::resize(
                &crop,
                (w * scale) as u32,
                (h * scale) as u32,
                image::imageops::FilterType::CatmullRom,
            );
            let out = read_bitmap(engine, w * scale, h * scale, large.as_raw())?;
            let s = out.Text().map_err(win_error("核对文字"))?.to_string();
            if compact(&s) == compact(expected) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    // At 96 DPI the light theme lays out full-width characters in 14px
    // cells. Compare each rendered glyph independently; a long matching
    // line must never hide a substituted or missing character.
    fn rendered_line(&self, x: i32, y: i32, bounds: [i32; 4], text: &str) -> Result<bool> {
        use windows::Win32::{Foundation::COLORREF, Graphics::Gdi::*};
        if text.is_empty()
            || !text.chars().all(|c| {
                matches!(
                    c,
                    '一'..='鿿' | '，' | '。' | '！' | '？' | '：' | '、' | '（' | '）'
                )
            })
        {
            return Ok(false);
        }
        let wide: Vec<_> = text.encode_utf16().collect();
        let width = wide.len() as i32 * 14;
        if x < 0
            || y < 0
            || x + width + 2 >= self.w
            || y + 18 >= self.h
            || bounds[0] < x - 1
            || bounds[2] > x + width + 2
            || bounds[1] < y - 1
            || bounds[3] > y + 20
        {
            return Ok(false);
        }
        let expected = render(width, 18, |dc| unsafe {
            let font = CreateFontW(
                -14,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                GB2312_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                windows::core::w!("Microsoft YaHei UI"),
            );
            if font.is_invalid() {
                return Err(refuse());
            }
            let old = SelectObject(dc, font.into());
            SetTextColor(dc, COLORREF(0x191919));
            SetBkColor(dc, COLORREF(0xfafafa));
            let drawn = TextOutW(dc, 0, 0, &wide);
            SelectObject(dc, old);
            let _ = DeleteObject(font.into());
            if !drawn.as_bool() || old.is_invalid() {
                return Err(refuse());
            }
            Ok(())
        })?;
        for col in (0..width).step_by(14) {
            let mut total = 0u32;
            let mut changed = 0;
            for dy in 0..18 {
                for dx in col..col + 14 {
                    let actual = self.b[4 * ((y + dy) * self.w + x + dx) as usize + 1];
                    let delta = expected[4 * (dy * width + dx) as usize + 1].abs_diff(actual);
                    total += u32::from(delta);
                    if delta > 64 {
                        changed += 1;
                    }
                }
            }
            if total > 14 * 18 * 5 || changed > 1 {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn observe(&self, engine: &OcrEngine, name: &str, text: &str) -> Result<Check> {
        let mut out = Check {
            size: (self.w, self.h),
            row: self.active(),
            ..Default::default()
        };
        let Some([left, y, right, _]) = out.row else {
            return Ok(out);
        };
        out.header = self.matches(
            engine,
            [right + 8, 46, (self.w - right - 165).min(190), 29],
            false,
            name,
        )?;
        out.selected = self.matches(
            engine,
            [left + 52, y + 8, right - left - 106, 29],
            true,
            name,
        )?;
        if !(out.header && out.selected) {
            return Ok(out);
        }
        let w = self.w - right;
        let pane = window_crop(&self.b, self.w, right, 0, w, self.h);
        out.divider = lower_divider(pane.as_raw(), w, self.h);
        let Some(d) = out.divider else { return Ok(out) };
        if d < self.h / 2 || d > self.h - 105 {
            return Ok(out);
        }
        let x = right + 4;
        let width = w - 28;
        let region = window_crop(&self.b, self.w, x, d, width, self.h - d - 49);
        let mut bands = trial::ink_bands(region.as_raw(), width, self.h - d - 49, 0);
        for b in &mut bands {
            b[0] += x;
            b[2] += x;
            b[1] += d;
            b[3] += d;
        }
        out.enabled = (self.h - 44..self.h - 20)
            .filter(|&yy| {
                (self.w - 93..self.w - 23)
                    .filter(|&xx| self.green(xx, yy))
                    .count()
                    > 30
            })
            .count()
            >= 10;
        let mut coords = Vec::new();
        for yy in self.h - 60..self.h - 15 {
            for xx in self.w - 94..self.w - 22 {
                let off = ((yy * self.w + xx) * 4) as usize;
                if if out.enabled {
                    self.green(xx, yy)
                } else {
                    self.b[off..off + 3].iter().all(|v| (234..=240).contains(v))
                } {
                    coords.push((xx, yy));
                }
            }
        }
        let mut xs = [0; 96];
        let mut ys = [0; 64];
        for &(xx, yy) in &coords {
            xs[(self.w - xx - 1) as usize] += 1;
            ys[(self.h - yy - 1) as usize] += 1;
        }
        coords.retain(|&(x, y)| {
            xs[(self.w - x - 1) as usize] >= 8 && ys[(self.h - y - 1) as usize] >= 20
        });
        // Exclude the main window's bottom frame, separated from the button by a blank strip.
        if let Some(split) = coords.windows(2).position(|pair| pair[1].1 > pair[0].1 + 1) {
            coords.truncate(split + 1);
        }
        if !coords.is_empty() {
            let (l, r, t, b) = (
                coords.iter().map(|p| p.0).min().unwrap(),
                coords.iter().map(|p| p.0).max().unwrap(),
                coords[0].1,
                coords.last().unwrap().1,
            );
            if (50..=60).contains(&(r - l)) && (20..=27).contains(&(b - t)) && coords.len() > 870 {
                out.button = self.send_label(l, t, out.enabled)
                    || self.matches(
                        engine,
                        [l + 6, t + 1, r - l - 11, b - t - 1],
                        out.enabled,
                        "发送",
                    )?;
                out.center = Some([(l + r) / 2, (t + b) / 2]);
            }
        }
        if let [b] = bands.as_slice() {
            if b[0] < x + 28
                && b[1] >= d + 4
                && b[1] < d + 23
                && b[3] - b[1] <= 23
                && b[2] - b[0] > 4
                && out.enabled
                && !text.is_empty()
            {
                out.exact = self.rendered_line(right + 23, d + 8, *b, text)?
                    || self.matches(
                        engine,
                        [b[0] - 5, b[1] - 5, b[2] - b[0] + 10, b[3] - b[1] + 10],
                        false,
                        text,
                    )?;
            }
        }
        out.bands = bands;
        Ok(out)
    }
}
#[derive(Debug, Default, Serialize, PartialEq)]
pub(crate) struct Check {
    size: (i32, i32),
    row: Option<[i32; 4]>,
    header: bool,
    selected: bool,
    divider: Option<i32>,
    bands: Vec<[i32; 4]>,
    enabled: bool,
    button: bool,
    center: Option<[i32; 2]>,
    exact: bool,
}
pub(crate) fn inspect(p: &ProcessInstance, handle: usize, name: &str, text: &str) -> Result<Check> {
    let h = HWND(handle as *mut _);
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(win_error("WinRT"))?;
    let _rt = Runtime;
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let engine = Language::CreateLanguage(&HSTRING::from("zh-Hans"))
        .and_then(|l| OcrEngine::TryCreateFromLanguage(&l))
        .map_err(win_error("中文识别"))?;
    let (w, height) = ready_main(p, h)?;
    let v = View {
        w,
        h: height,
        b: capture(h, w, height)?,
    };
    let out = v.observe(&engine, name, text)?;
    if ready_main(p, h)? != (w, height) {
        return Err(refuse());
    }
    Ok(out)
}

#[cfg(test)]
#[test]
#[ignore = "explicit local reference, never sends"]
fn main_reference() {
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();
    let _rt = Runtime;
    let engine = Language::CreateLanguage(&HSTRING::from("zh-Hans"))
        .and_then(|l| OcrEngine::TryCreateFromLanguage(&l))
        .unwrap();
    let mut im = image::open(std::env::var("WX_REFERENCE").unwrap())
        .unwrap()
        .into_rgba8();
    for p in im.pixels_mut() {
        p.0.swap(0, 2);
    }
    let v = View {
        w: im.width() as i32,
        h: im.height() as i32,
        b: im.into_raw(),
    };
    let name = std::env::var("WX_EXPECTED").unwrap();
    let check = v.observe(&engine, &name, "").unwrap();
    eprintln!("{check:?}");
    assert!(check.header && check.selected && check.divider.is_some());
    assert!(check.empty());
    assert!(!v.observe(&engine, "校验", "").unwrap().empty());
}

impl Check {
    fn layout(&self) -> bool {
        self.header
            && self.selected
            && self.button
            && self.row.is_some()
            && self
                .divider
                .is_some_and(|y| y >= self.size.1 / 2 && y <= self.size.1 - 105)
    }
    pub(crate) fn empty(&self) -> bool {
        self.layout() && !self.enabled && self.bands.is_empty()
    }
    pub(crate) fn confirmed(&self) -> bool {
        self.layout() && self.enabled && self.exact && self.bands.len() == 1
    }
    pub(crate) fn accepts(&self, existing: bool) -> bool {
        if existing {
            self.confirmed()
        } else {
            self.empty()
        }
    }
}

fn click(h: HWND, x: i32, y: i32) -> Result<()> {
    use windows::Win32::Foundation::POINT;
    let mut r = RECT::default();
    let mut client = RECT::default();
    unsafe { GetWindowRect(h, &mut r).and_then(|_| GetClientRect(h, &mut client)) }
        .map_err(win_error("客户区"))?;
    let mut pt = POINT {
        x: r.left + x,
        y: r.top + y,
    };
    if !unsafe { ScreenToClient(h, &mut pt) }.as_bool()
        || pt.x <= 0
        || pt.y <= 0
        || pt.x >= client.right
        || pt.y >= client.bottom
    {
        return Err(refuse());
    }
    let point = ((pt.y << 16) | pt.x) as isize;
    trial::addressed(h, WM_LBUTTONDOWN, 1, point)?;
    trial::addressed(h, WM_LBUTTONUP, 0, point)
}

pub(crate) fn prefix_len(
    p: &ProcessInstance,
    handle: usize,
    name: &str,
    text: &str,
    before: &Check,
) -> Result<usize> {
    let [b] = before.bands.as_slice() else {
        return Ok(0);
    };
    if !before.layout() || !before.enabled || before.confirmed() || text.contains(' ') {
        return Ok(0);
    }
    // Width only prioritizes probes. It cannot authorize an edit.
    let mut probes = Vec::new();
    let mut width: i32 = 0;
    for (i, ch) in text.chars().enumerate() {
        if i > 0 {
            probes.push(((b[2] - b[0] - width).abs(), i));
        }
        width += if ch.is_ascii() { 8 } else { 14 };
    }
    probes.sort();
    for (_, n) in probes.into_iter().take(5) {
        let part: String = text.chars().take(n).collect();
        let view = inspect(p, handle, name, &part)?;
        if view.confirmed() && view.row == before.row && view.divider == before.divider {
            return Ok(n);
        }
    }
    Ok(0)
}

#[cfg(test)]
#[test]
#[ignore = "read only, requires an explicitly selected test dialog and known draft"]
fn dialog_draft_check() {
    let read = |name| std::env::var(name).unwrap();
    let p = ProcessInstance {
        pid: read("WX_PID").parse().unwrap(),
        creation_filetime: read("WX_CREATION").parse().unwrap(),
    };
    let h = read("WX_HWND").parse().unwrap();
    let name = read("WX_EXPECTED");
    let text = read("WX_BODY");
    let view = inspect(&p, h, &name, &text).unwrap();
    eprintln!(
        "draft {:?} prefix={:?}",
        view,
        prefix_len(&p, h, &name, &text, &view)
    );
    assert!(view.confirmed() || prefix_len(&p, h, &name, &text, &view).unwrap() > 0);
}

pub(crate) fn execute(
    p: &ProcessInstance,
    handle: usize,
    name: &str,
    text: &str,
    existing: bool,
    prefix: usize,
    mut step: impl FnMut(crate::domain::SendPhase) -> Result<()>,
    live: impl Fn() -> Result<()>,
) -> Result<bool> {
    use crate::domain::SendPhase::*;
    let h = HWND(handle as *mut _);
    let guard = || {
        live()?;
        trial::input_target_ready(h)?;
        live()?;
        if unsafe { GetForegroundWindow() } == h {
            return Err(refuse());
        }
        ready_main(p, h)
    };
    let size = guard()?;
    let before = inspect(p, handle, name, text)?;
    if size != before.size
        || if prefix > 0 {
            !existing || prefix_len(p, handle, name, text, &before)? != prefix
        } else {
            !before.accepts(existing)
        }
    {
        return Err(refuse());
    }
    if !existing || prefix > 0 {
        let x = if prefix > 0 {
            (before.bands[0][2] + 30).min(size.0 - 40)
        } else {
            before.row.ok_or_else(refuse)?[2] + 32
        };
        let y = before.divider.ok_or_else(refuse)? + 18;
        if guard()? != size {
            return Err(refuse());
        }
        if !existing {
            step(DraftWriteStarted)?;
        }
        click(h, x, y)?;
        std::thread::sleep(Duration::from_millis(140));
        for (i, unit) in text.encode_utf16().skip(prefix).enumerate() {
            if guard()? != size {
                return Err(refuse());
            }
            trial::addressed(h, WM_CHAR, unit as usize, 1)?;
            std::thread::sleep(Duration::from_millis(if i == 0 { 85 } else { 20 }));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let mut draft = inspect(p, handle, name, text)?;
    // A blinking caret may temporarily join the OCR line. Retry only reads.
    for _ in 0..2 {
        if draft.confirmed() || !draft.header || !draft.selected || draft.size != size {
            break;
        }
        guard()?;
        std::thread::sleep(Duration::from_millis(350));
        draft = inspect(p, handle, name, text)?;
    }
    if !draft.confirmed()
        || draft.size != size
        || draft.divider != before.divider
        || draft.row != before.row
    {
        return Err(refuse());
    }
    if guard()? != size {
        return Err(refuse());
    }
    step(DraftWritten)?;
    if guard()? != size {
        return Err(refuse());
    }
    step(InvokeStarted)?;
    let [x, y] = draft.center.ok_or_else(refuse)?;
    if guard()? != size {
        return Err(refuse());
    }
    click(h, x, y)?;
    step(InvokeReturned)?;
    std::thread::sleep(Duration::from_millis(600));
    let after = inspect(p, handle, name, "")?;
    Ok(after.size == size && after.empty())
}
