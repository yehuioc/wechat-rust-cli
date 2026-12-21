use super::*;
use crate::domain::{ProcessInstance, SendPhase};
use windows::Win32::{
    Foundation::{LPARAM, POINT, WPARAM},
    UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, IsWindowEnabled, VK_CONTROL, VK_LWIN, VK_MENU, VK_RETURN, VK_RWIN,
        VK_SHIFT,
    },
};

const SUFFIX: &str = " 微信 CLI 测试";

fn stop(code: &str, message: &str) -> Diagnostic {
    Diagnostic::new(
        code,
        "filehelper_trial",
        "test",
        message,
        "保留当前草稿与操作阶段，不自动重试",
    )
}

impl Observation {
    fn exact_draft(&self) -> Option<[i32; 4]> {
        self.unique_marker_rect
            .filter(|_| self.header_visible && self.marker_in_lower_pane && self.exact_pane_line)
    }
    fn in_outgoing_history(&self) -> bool {
        self.header_visible
            && self
                .unique_marker_rect
                .zip(self.lower_pane_divider_y)
                .is_some_and(|(r, y)| r[0] > self.width / 2 && r[1] > self.height / 12 && r[3] < y)
    }
}

#[derive(Serialize)]
pub(crate) struct TrialResult {
    frames: u8,
    draft_verified_after_append: bool,
    submission_requested: bool,
    outgoing_text_visible: bool,
    matching_bubbles_before: Option<usize>,
    matching_bubbles_after: Option<usize>,
}

pub(crate) fn trial(
    process: &ProcessInstance,
    handle: usize,
    marker: &str,
    submit_existing: bool,
    checkpoint: &mut impl FnMut(SendPhase) -> Result<()>,
) -> Result<TrialResult> {
    if marker.len() != 8 || !marker.bytes().all(|b| b.is_ascii_digit()) {
        return Err(stop("WX_FRAME_MARKER", "必须提供本人已确认的八位草稿数字"));
    }
    checkpoint(SendPhase::Preflight)?;
    let hwnd = HWND(handle as *mut _);
    let target = DoctorTarget {
        process_id: process.pid,
        creation_filetime: process.creation_filetime,
        expected_talker: "filehelper".into(),
    };
    target.validate()?;
    let verified = verify_process(process.pid, ExecutableKind::Weixin)?;
    let check = || {
        verify_requested_instance(&target, process.pid, &verified)?;
        ready(hwnd, process.pid)?;
        input_target_ready(hwnd)
    };
    check()?;
    confirm_unique_window(hwnd, process.pid)?;
    let frame = |expected: &str, row| {
        inspect_expected(
            process.pid,
            process.creation_filetime,
            handle,
            expected,
            row,
        )
    };
    let expected = compact(&format!("{marker}{SUFFIX}"));
    if submit_existing {
        let observed = frame(&expected, Some(TrialRow::Locate))?;
        if observed.exact_draft().is_none() || !single_draft(&observed) {
            return Err(stop(
                "WX_TRIAL_DRAFT_UNVERIFIED",
                "未确认唯一、完整的现有草稿，未提交",
            ));
        }
        return submit(
            &expected, hwnd, process, handle, check, checkpoint, 2, &observed,
        );
    }
    let before = frame(marker, Some(TrialRow::Locate))?;
    let draft = before.exact_draft().ok_or_else(|| {
        stop(
            "WX_TRIAL_DRAFT_UNVERIFIED",
            "首帧未同时确认助手标题与唯一的整行数字草稿，未写入",
        )
    })?;
    let point = draft_end_point(hwnd, &before, draft)?;
    check()?;
    confirm_unique_window(hwnd, process.pid)?;
    checkpoint(SendPhase::DraftWriteStarted)?;
    // Address the blank space immediately after the verified text. No deletion,
    // selection, clipboard, window activation, or system-wide input.
    addressed(hwnd, WM_LBUTTONDOWN, 1, point)?;
    ready(hwnd, process.pid)?;
    addressed(hwnd, WM_LBUTTONUP, 0, point)?;
    for unit in SUFFIX.encode_utf16() {
        check()?;
        addressed(hwnd, WM_CHAR, unit as usize, 1)?;
    }
    std::thread::sleep(Duration::from_millis(220));
    let after = frame(&expected, Some(TrialRow::At(draft)))?;
    let confirmed = after.exact_draft().is_some_and(|r| {
        (r[0] - draft[0]).abs() <= 6 && (r[1] - draft[1]).abs() <= 6 && r[2] > draft[2]
    }) && before.width == after.width
        && before.height == after.height
        && before.lower_pane_divider_y == after.lower_pane_divider_y;
    if !confirmed || !single_draft(&after) {
        return Ok(TrialResult {
            frames: 2,
            draft_verified_after_append: false,
            submission_requested: false,
            outgoing_text_visible: false,
            matching_bubbles_before: after.outgoing_test_bubbles,
            matching_bubbles_after: None,
        });
    }
    submit(
        &expected, hwnd, process, handle, check, checkpoint, 3, &after,
    )
}

fn submit(
    expected: &str,
    hwnd: HWND,
    process: &ProcessInstance,
    handle: usize,
    check: impl Fn() -> Result<()>,
    checkpoint: &mut impl FnMut(SendPhase) -> Result<()>,
    frames: u8,
    before: &Observation,
) -> Result<TrialResult> {
    if before.outgoing_test_bubbles.is_some_and(|n| n != 0) || before.in_outgoing_history() {
        return Err(stop(
            "WX_TRIAL_ALREADY_VISIBLE",
            "聊天区已有对应消息，未提交",
        ));
    }
    check()?;
    confirm_unique_window(hwnd, process.pid)?;
    checkpoint(SendPhase::DraftWritten)?;
    checkpoint(SendPhase::InvokeStarted)?;
    // Only one Return. Never try another shortcut on an uncertain result.
    addressed(hwnd, WM_KEYDOWN, VK_RETURN.0.into(), 0x001c0001)?;
    ready(hwnd, process.pid)?;
    addressed(hwnd, WM_KEYUP, VK_RETURN.0.into(), 0xc01c0001u32 as isize)?;
    checkpoint(SendPhase::InvokeReturned)?;
    std::thread::sleep(Duration::from_millis(500));
    let after = inspect_expected(
        process.pid,
        process.creation_filetime,
        handle,
        expected,
        None,
    )?;
    let displayed = before.outgoing_test_bubbles == Some(0)
        && after.outgoing_test_bubbles == Some(1)
        && before.width == after.width
        && before.height == after.height
        && after.test_line.as_ref().is_some_and(|f| !f.digits_seen);
    Ok(TrialResult {
        frames,
        draft_verified_after_append: true,
        submission_requested: true,
        outgoing_text_visible: displayed,
        matching_bubbles_before: before.outgoing_test_bubbles,
        matching_bubbles_after: after.outgoing_test_bubbles,
    })
}

// Local OCR of single-line, right-aligned green bubbles only. The counter is
// scoped to the visible history; other themes can still require user feedback.
pub(super) fn outgoing_matches(
    engine: &OcrEngine,
    width: i32,
    height: i32,
    divider: i32,
    pixels: &[u8],
    expected: &str,
) -> Result<Option<usize>> {
    let mut boxes: Vec<[i32; 4]> = Vec::new();
    for y in (height / 12)..divider {
        let mut left = 0;
        let mut last_green = -100;
        let mut best = None;
        for x in width / 3..width - 8 {
            let i = ((y * width + x) * 4) as usize;
            let (b, g, r) = (
                i32::from(pixels[i]),
                i32::from(pixels[i + 1]),
                i32::from(pixels[i + 2]),
            );
            if g > 145 && g - r > 34 && g - b > 45 {
                if x - last_green > 12 {
                    left = x;
                }
                last_green = x;
                if best.is_none_or(|(l, h)| x + 1 - left > h - l) {
                    best = Some((left, x + 1));
                }
            }
        }
        if let Some((l, r)) = best.filter(|(l, r)| r - l >= width / 10 && *r > width * 2 / 3) {
            if let Some(last) = boxes
                .last_mut()
                .filter(|a| y == a[3] && l < a[2] && r > a[0])
            {
                last[0] = last[0].min(l);
                last[2] = last[2].max(r);
                last[3] = y + 1;
            } else {
                boxes.push([l, y, r, y + 1]);
            }
        }
    }
    let mut matches = 0;
    for b in boxes {
        let w = b[2] - b[0] - 6;
        let h = b[3] - b[1] - 4;
        if !(70..=1000).contains(&w) || !(14..=100).contains(&h) {
            continue;
        }
        let crop = window_crop(pixels, width, b[0] + 3, b[1] + 2, w, h);
        if match_row(engine, w, h, crop.as_raw(), expected, [0, 0, w, h])?.is_some() {
            matches += 1;
        }
    }
    Ok(Some(matches))
}

// Horizontal bands of visible ink in the composer. Skip the outer window
// frame; retain geometry only. Extra lines and attachment tiles must veto a send.
pub(super) fn ink_bands(pixels: &[u8], width: i32, height: i32, divider: i32) -> Vec<[i32; 4]> {
    let mut bands: Vec<[i32; 4]> = Vec::new();
    let inset = 10;
    for y in divider + 2..height - inset {
        let pixel = |x: i32| {
            let i = ((y * width + x) * 4) as usize;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        };
        let mut sample: Vec<_> = (inset..width - inset).step_by(4).map(pixel).collect();
        if sample.is_empty() {
            continue;
        }
        sample.sort_unstable();
        let bg = sample[sample.len() / 2];
        let mut xs = (inset..width - inset)
            .filter(|&x| pixel(x).iter().zip(bg).any(|(a, b)| a.abs_diff(b) > 20));
        let Some(x0) = xs.next() else { continue };
        let right = xs.next_back().unwrap_or(x0) + 1;
        if let Some(r) = bands.last_mut().filter(|r| r[3] + 1 >= y) {
            r[0] = r[0].min(x0);
            r[2] = r[2].max(right);
            r[3] = y + 1;
        } else {
            bands.push([x0, y, right, y + 1]);
        }
    }
    bands
}

pub(super) fn band_spans(width: i32, band: [i32; 4], pixels: &[u8]) -> Vec<[i32; 2]> {
    let mut spans: Vec<[i32; 2]> = Vec::new();
    for x in row_ink(width, band[1], band[3], pixels)
        .into_iter()
        .filter(|x| *x >= band[0] && *x < band[2])
    {
        if let Some(last) = spans.last_mut().filter(|last| x - last[1] <= 3) {
            last[1] = x + 1;
        } else {
            spans.push([x, x + 1]);
        }
    }
    spans
}

pub(super) fn footer_label(
    engine: &OcrEngine,
    width: i32,
    height: i32,
    pixels: &[u8],
    band: [i32; 4],
) -> Result<Option<[i32; 4]>> {
    let x = width * 2 / 3;
    let y = (band[1] - 4).max(0);
    let w = width - 10 - x;
    let h = (band[3] + 4).min(height) - y;
    let crop = window_crop(pixels, width, x, y, w, h);
    let scale =
        4.min(OcrEngine::MaxImageDimension().map_err(win_error("OCR 图像上限"))? as i32 / w);
    let large = image::imageops::resize(
        &crop,
        (w * scale) as u32,
        (h * scale) as u32,
        image::imageops::FilterType::CatmullRom,
    );
    let lines = read_bitmap(engine, w * scale, h * scale, large.as_raw())?
        .Lines()
        .map_err(win_error("工具栏识别"))?;
    for i in 0..lines.Size().map_err(win_error("行数"))? {
        let line = lines.GetAt(i).map_err(win_error("工具栏行"))?;
        let text = compact(&line.Text().map_err(win_error("比对发送标签"))?.to_string());
        if matches!(text.as_str(), "发送" | "发送(S)" | "发送（S）") {
            let b = line_bounds(&line)?;
            return Ok(Some([
                x + b[0] / scale,
                y + b[1] / scale,
                x + (b[2] + scale - 1) / scale,
                y + (b[3] + scale - 1) / scale,
            ]));
        }
    }
    Ok(None)
}

pub(super) fn window_crop(pixels: &[u8], width: i32, x: i32, y: i32, w: i32, h: i32) -> image::RgbaImage {
    image::RgbaImage::from_fn(w as u32, h as u32, |dx, dy| {
        let i = (((y + dy as i32) * width + x + dx as i32) * 4) as usize;
        image::Rgba([pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]])
    })
}

fn single_draft(view: &Observation) -> bool {
    let Some(line) = view.exact_draft() else {
        return false;
    };
    let Some(divider) = view.lower_pane_divider_y else {
        return false;
    };
    let (Some(bands), Some(spans)) = (&view.composer_bands, &view.composer_band_spans) else {
        return false;
    };
    isolated_draft(view.width, view.height, divider, line, bands, spans)
}

fn isolated_draft(
    w: i32,
    h: i32,
    divider: i32,
    line: [i32; 4],
    bands: &[[i32; 4]],
    spans: &[Vec<[i32; 2]>],
) -> bool {
    if bands.len() != spans.len() {
        return false;
    }
    let mut texts = 0;
    let mut toolbars = 0;
    for (r, ink) in bands.iter().zip(spans) {
        if r[0] >= line[0] - 3 && r[2] <= line[2] + 3 && r[1] >= line[1] - 3 && r[3] <= line[3] + 3
        {
            texts += 1;
            continue;
        }
        if helper_toolbar(w, h, *r, ink) {
            toolbars += 1;
            continue;
        }
        let rim = (r[3] <= divider + 12 && r[3] <= line[1]) || (r[1] >= h - 28 && toolbars == 1);
        if !rim || !ink.iter().all(|s| s[1] <= w / 20 || s[0] >= w - w / 20) {
            return false;
        }
    }
    texts == 1 && toolbars == 1
}

// The expanded helper's bottom toolbar has two groups pinned to opposite
// sides. The joint test verified their eight separate x-spans. Require all
// of them before excluding this row from the draft; never click these spans.
fn helper_toolbar(w: i32, h: i32, r: [i32; 4], spans: &[[i32; 2]]) -> bool {
    let height = r[3] - r[1];
    if spans.len() != 8
        || !(15..=40).contains(&height)
        || r[1] < h * 4 / 5
        || h - r[3] > 2 * height
        || h - r[3] < height / 2
        || spans[6][0] - spans[5][1] < w / 4
    {
        return false;
    }
    let left = [
        [0, 18],
        [37, 53],
        [72, 90],
        [110, 124],
        [133, 139],
        [161, 173],
    ];
    let right = [[134, 116], [84, 28]];
    let near = |pixels: i32, template: i32| (pixels * 24 - template * height).abs() <= 3 * height;
    left.iter()
        .zip(&spans[..6])
        .all(|(t, s)| near(s[0] - spans[0][0], t[0]) && near(s[1] - spans[0][0], t[1]))
        && right
            .iter()
            .zip(&spans[6..])
            .all(|(t, s)| near(w - s[0], t[0]) && near(w - s[1], t[1]))
}

// Reuse this frame when the toolbar and the text were segmented into one OCR line.
// Check the full width of the draft row, including text on either side of the marker.
pub(super) fn match_row(
    engine: &OcrEngine,
    width: i32,
    height: i32,
    pixels: &[u8],
    expected: &str,
    hint: [i32; 4],
) -> Result<Option<[i32; 4]>> {
    let y = (hint[1] - 5).max(0);
    let bottom = (hint[3] + 5).min(height);
    if width < 16 || bottom <= y {
        return Ok(None);
    }
    let row_height = bottom - y;
    let max = OcrEngine::MaxImageDimension().map_err(win_error("OCR 图像上限"))? as i32;
    let scale = 4.min(max / width).min(max / row_height);
    let bytes = &pixels[(4 * width * y) as usize..(4 * width * bottom) as usize];
    let row =
        image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(width as u32, row_height as u32, bytes)
            .ok_or_else(|| stop("WX_TRIAL_POSITION", "草稿行与窗口尺寸不一致"))?;
    let enlarged = image::imageops::resize(
        &row,
        (width * scale) as u32,
        (row_height * scale) as u32,
        image::imageops::FilterType::CatmullRom,
    );
    let english = Language::CreateLanguage(&HSTRING::from("en-US"))
        .and_then(|l| OcrEngine::TryCreateFromLanguage(&l));
    let parts = expected
        .strip_suffix("微信CLI测试")
        .filter(|s| s.len() == 8)
        .map(|digits| [digits, "微信", "CLI", "测试"]);
    let mut candidates: [Vec<[i32; 4]>; 4] = Default::default();
    for local in std::iter::once(engine).chain(english.as_ref().ok()) {
        let lines = read_bitmap(local, width * scale, row_height * scale, enlarged.as_raw())?
            .Lines()
            .map_err(win_error("读取草稿行"))?;
        let count = lines.Size().map_err(win_error("行数"))?;
        if let Some(tokens) = parts {
            for i in 0..count.min(12) {
                let words = lines
                    .GetAt(i)
                    .and_then(|l| l.Words())
                    .map_err(win_error("草稿词"))?;
                let n = words.Size().map_err(win_error("草稿词数"))?;
                if n > 40 {
                    return Ok(None);
                }
                let mut items = Vec::new();
                for j in 0..n {
                    let w = words.GetAt(j).map_err(win_error("草稿词"))?;
                    let b = word_bounds(&w)?;
                    let value = compact(&w.Text().map_err(win_error("比对固定片段"))?.to_string());
                    items.push((
                        value,
                        [
                            b[0] / scale,
                            y + b[1] / scale,
                            (b[2] + scale - 1) / scale,
                            y + (b[3] + scale - 1) / scale,
                        ],
                    ));
                }
                for (index, token) in tokens.iter().enumerate() {
                    for start in 0..items.len() {
                        let mut text = String::new();
                        let mut bounds = items[start].1;
                        for (word, b) in &items[start..] {
                            text.push_str(word);
                            if !token.starts_with(&text) {
                                break;
                            }
                            bounds = [
                                bounds[0].min(b[0]),
                                bounds[1].min(b[1]),
                                bounds[2].max(b[2]),
                                bounds[3].max(b[3]),
                            ];
                            if text == *token {
                                if !candidates[index].contains(&bounds) {
                                    candidates[index].push(bounds);
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }
        if count != 1 {
            continue;
        }
        let line = lines.GetAt(0).map_err(win_error("读取行"))?;
        let text = compact(&line.Text().map_err(win_error("比对草稿整行"))?.to_string());
        if text.trim_end_matches('|') == expected {
            let b = line_bounds(&line)?;
            return Ok(Some([
                b[0] / scale,
                y + b[1] / scale,
                (b[2] + scale - 1) / scale,
                y + (b[3] + scale - 1) / scale,
            ]));
        }
    }
    if candidates.iter().any(|v| v.is_empty() || v.len() > 8) {
        return Ok(None);
    }
    let ink = row_ink(width, y, bottom, pixels);
    Ok(ordered_draft(&candidates, &ink))
}

// Suppress uniform background and the window's outer border. Ink outside the
// four independently identified word rectangles rejects the composed result.
fn row_ink(width: i32, top: i32, bottom: i32, pixels: &[u8]) -> Vec<i32> {
    let mut columns = vec![false; width as usize];
    for y in top..bottom {
        let light = |x: i32| {
            let off = ((y * width + x) * 4) as usize;
            (i32::from(pixels[off]) + i32::from(pixels[off + 1]) + i32::from(pixels[off + 2])) / 3
        };
        let mut sample: Vec<_> = (6..width - 6).step_by(4).map(light).collect();
        sample.sort_unstable();
        let background = sample[sample.len() / 2];
        for x in 6..width - 6 {
            columns[x as usize] |= (light(x) - background).abs() > 32;
        }
    }
    (0..width).filter(|&x| columns[x as usize]).collect()
}

fn ordered_draft(words: &[Vec<[i32; 4]>; 4], ink: &[i32]) -> Option<[i32; 4]> {
    let mut line = [[0; 4]; 4];
    for (slot, candidates) in line.iter_mut().zip(words) {
        let first = *candidates.first()?;
        // Multiple engines can put the same glyph boundary one pixel apart.
        // Reject competing positions rather than selecting a convenient occurrence.
        if candidates
            .iter()
            .any(|r| (0..4).any(|n| (r[n] - first[n]).abs() > 2))
        {
            return None;
        }
        *slot = first;
    }
    let first = line[0];
    let height = first[3] - first[1];
    let ordered = line
        .windows(2)
        .all(|w| w[1][0] >= w[0][2] - 1 && w[1][0] - w[0][2] <= height);
    let same_row = line.iter().all(|r| {
        r[1].max(first[1]) < r[3].min(first[3]) && ink.iter().any(|&x| r[0] <= x && x < r[2])
    });
    let all_ink_explained = ink
        .iter()
        .all(|&x| line.iter().any(|r| r[0] - 1 <= x && x <= r[2]));
    (height > 0 && ordered && same_row && all_ink_explained).then_some([
        first[0],
        line.iter().map(|r| r[1]).min()?,
        line[3][2],
        line.iter().map(|r| r[3]).max()?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filehelper_counts_two_separate_matching_outgoing_bubbles() {
        use windows::Win32::Foundation::COLORREF;
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();
        let _runtime = Runtime;
        let language = Language::CreateLanguage(&HSTRING::from("zh-Hans")).unwrap();
        let engine = OcrEngine::TryCreateFromLanguage(&language).unwrap();
        let text: Vec<_> = "24681012 微信 CLI 测试".encode_utf16().collect();
        let pixels = render(600, 260, |dc| {
            assert!(unsafe { PatBlt(dc, 0, 0, 600, 260, WHITENESS) }.as_bool());
            let brush = unsafe { CreateSolidBrush(COLORREF(0x0069ec95)) };
            let font = unsafe {
                CreateFontW(
                    -20,
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    0,
                    windows::core::w!("Microsoft YaHei UI"),
                )
            };
            assert!(!brush.is_invalid() && !font.is_invalid());
            let old = unsafe { SelectObject(dc, font.into()) };
            unsafe {
                SetBkMode(dc, TRANSPARENT);
            }
            for y in [50, 101] {
                let b = RECT {
                    left: 290,
                    top: y,
                    right: 565,
                    bottom: y + 42,
                };
                assert_ne!(unsafe { FillRect(dc, &b, brush) }, 0);
                assert!(unsafe { TextOutW(dc, 302, y + 6, &text) }.as_bool());
            }
            unsafe {
                SelectObject(dc, old);
                let _ = DeleteObject(font.into());
                let _ = DeleteObject(brush.into());
            }
            Ok(())
        })
        .unwrap();
        for (divider, n) in [(40, 0), (98, 1), (175, 2)] {
            assert_eq!(
                outgoing_matches(&engine, 600, 260, divider, &pixels, "24681012微信CLI测试")
                    .unwrap(),
                Some(n)
            );
        }
    }
    #[test]
    fn filehelper_single_draft_rejects_extra_lines_and_attachments() {
        let text = [30, 446, 186, 460];
        let mut bands = vec![
            [16, 436, 596, 444],
            [30, 447, 185, 459],
            [29, 589, 585, 613],
            [16, 615, 603, 623],
        ];
        let mut spans = vec![
            vec![[586, 593]],
            vec![[31, 95], [100, 128], [132, 151], [157, 185]],
            vec![
                [29, 47],
                [66, 82],
                [101, 119],
                [139, 153],
                [162, 168],
                [190, 202],
                [479, 497],
                [529, 585],
            ],
            vec![],
        ];
        assert!(isolated_draft(613, 639, 434, text, &bands, &spans));
        spans[2].push([300, 312]);
        assert!(!isolated_draft(613, 639, 434, text, &bands, &spans));
        spans[2].pop();
        bands.insert(2, [30, 465, 111, 492]);
        spans.insert(2, vec![[30, 111]]);
        assert!(!isolated_draft(613, 639, 434, text, &bands, &spans));
        bands.remove(2);
        spans.remove(2);
        bands[1][2] = 230;
        assert!(!isolated_draft(613, 639, 434, text, &bands, &spans));
    }
    #[test]
    fn filehelper_reads_a_rendered_mixed_draft_and_rejects_an_extra_glyph() {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();
        let _runtime = Runtime;
        let language = Language::CreateLanguage(&HSTRING::from("zh-Hans")).unwrap();
        let engine = OcrEngine::TryCreateFromLanguage(&language).unwrap();
        for (text, expected_match) in [
            ("24681012 微信 CLI 测试", true),
            ("24681012 微信 X CLI 测试", false),
        ] {
            let pixels = render(550, 120, |dc| {
                assert!(unsafe { PatBlt(dc, 0, 0, 550, 120, WHITENESS) }.as_bool());
                let font = unsafe {
                    CreateFontW(
                        -20,
                        0,
                        0,
                        0,
                        400,
                        0,
                        0,
                        0,
                        DEFAULT_CHARSET,
                        OUT_DEFAULT_PRECIS,
                        CLIP_DEFAULT_PRECIS,
                        ANTIALIASED_QUALITY,
                        0,
                        windows::core::w!("Microsoft YaHei UI"),
                    )
                };
                assert!(!font.is_invalid());
                let old = unsafe { SelectObject(dc, font.into()) };
                assert!(
                    unsafe { TextOutW(dc, 24, 60, &text.encode_utf16().collect::<Vec<_>>()) }
                        .as_bool()
                );
                unsafe {
                    SelectObject(dc, old);
                    let _ = DeleteObject(font.into());
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(
                match_row(
                    &engine,
                    550,
                    120,
                    &pixels,
                    "24681012微信CLI测试",
                    [24, 60, 120, 87]
                )
                .unwrap()
                .is_some(),
                expected_match
            );
        }
    }

    #[test]
    fn filehelper_mixed_language_matches_require_order_and_account_for_extra_ink() {
        let boxes = [
            vec![[20, 10, 72, 22]],
            vec![[77, 9, 99, 23]],
            vec![[104, 10, 124, 22]],
            vec![[129, 9, 150, 23]],
        ];
        let ink = [22, 50, 77, 91, 104, 116, 129, 145];
        assert_eq!(ordered_draft(&boxes, &ink), Some([20, 9, 150, 23]));
        let mut swapped = boxes.clone();
        swapped.swap(1, 2);
        assert_eq!(ordered_draft(&swapped, &ink), None);
        let mut repeated = boxes.clone();
        repeated[2].push([155, 10, 175, 22]);
        assert_eq!(ordered_draft(&repeated, &ink), None);
        for extra in [12, 101, 158] {
            let mut dirty = ink.to_vec();
            dirty.push(extra);
            assert_eq!(ordered_draft(&boxes, &dirty), None);
        }
    }
}

pub(super) fn input_target_ready(hwnd: HWND) -> Result<()> {
    let modifier_down = || [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
        .iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0);
    // A quick modifier press in another program must not leave a partial
    // background draft. Wait without sending; all guards run again below.
    for _ in 0..15 {
        if !modifier_down() || unsafe { GetForegroundWindow() } == hwnd {break;}
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    let thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if thread == 0
        || unsafe { GetGUIThreadInfo(thread, &mut info) }.is_err()
        || !unsafe { IsWindowEnabled(hwnd) }.as_bool()
        || unsafe { GetLastActivePopup(hwnd) } != hwnd
        || info.flags.0
            & (GUI_INMENUMODE.0 | GUI_INMOVESIZE.0 | GUI_POPUPMENUMODE.0 | GUI_SYSTEMMENUMODE.0)
            != 0
        || [info.hwndFocus, info.hwndActive, info.hwndCapture]
            .into_iter()
            .any(|h| !h.is_invalid() && unsafe { GetAncestor(h, GA_ROOT) } != hwnd)
        || modifier_down()
    {
        return Err(stop(
            "WX_TRIAL_OTHER_INPUT",
            "窗口未就绪，或当前输入属于其他窗口、菜单或组合键",
        ));
    }
    Ok(())
}

fn confirm_unique_window(expected: HWND, pid: u32) -> Result<()> {
    struct Matching {
        pid: u32,
        expected: HWND,
        count: usize,
        saw_expected: bool,
    }
    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> windows::core::BOOL {
        let state = unsafe { &mut *(param.0 as *mut Matching) };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
        if owner == state.pid
            && unsafe { IsWindowVisible(hwnd) }.as_bool()
            && has_filehelper_caption(hwnd)
        {
            state.count += 1;
            state.saw_expected |= hwnd == state.expected;
        }
        true.into()
    }
    let mut state = Matching {
        pid,
        expected,
        count: 0,
        saw_expected: false,
    };
    let completed =
        unsafe { EnumWindows(Some(visit), LPARAM(std::ptr::from_mut(&mut state) as isize)) };
    if completed.is_err() || state.count != 1 || !state.saw_expected {
        return Err(stop(
            "WX_TRIAL_TARGET_AMBIGUOUS",
            "该实例中未核实唯一且仍为原句柄的助手小窗",
        ));
    }
    Ok(())
}

fn draft_end_point(hwnd: HWND, view: &Observation, line: [i32; 4]) -> Result<isize> {
    let invalid = || stop("WX_TRIAL_POSITION", "草稿位置或窗口物理尺寸已变化");
    let prev = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if prev.0.is_null() {
        return Err(invalid());
    }
    let pos = (|| {
        let mut rect = RECT::default();
        let mut client = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut rect) }.map_err(|_| invalid())?;
        unsafe { GetClientRect(hwnd, &mut client) }.map_err(|_| invalid())?;
        if rect.right - rect.left != view.width || rect.bottom - rect.top != view.height {
            return Err(invalid());
        }
        let mut p = POINT {
            x: rect.left + line[2] + 3,
            y: rect.top + (line[1] + line[3]) / 2,
        };
        if !unsafe { ScreenToClient(hwnd, &mut p) }.as_bool()
            || p.x < 0
            || p.y < 0
            || p.x >= client.right
            || p.y >= client.bottom
            || p.x > 32767
            || p.y > 32767
        {
            return Err(invalid());
        }
        Ok(((p.y << 16) | p.x) as isize)
    })();
    unsafe { SetThreadDpiAwarenessContext(prev) };
    pos
}

pub(super) fn addressed(hwnd: HWND, message: u32, word: usize, param: isize) -> Result<()> {
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            message,
            WPARAM(word),
            LPARAM(param),
            SMTO_BLOCK | SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            600,
            None,
        )
    };
    if ok.0 == 0 {
        return Err(stop(
            "WX_TRIAL_MESSAGE_UNCERTAIN",
            "定向窗口调用未正常返回，已停止",
        ));
    }
    Ok(())
}
