use super::{ExecutableKind, has_filehelper_caption, verify_process, verify_requested_instance};
use crate::{
    domain::{Diagnostic, Result},
    windows::DoctorTarget,
};
use serde::Serialize;
use std::{mem::size_of, sync::mpsc, time::Duration};
use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::Gdi::*,
        Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::*,
        },
    },
    core::{Error, HSTRING},
};
mod trial;
pub(crate) mod main_chat;
pub(crate) use trial::trial;

#[derive(Serialize)]
pub(crate) struct Observation {
    width: i32,
    height: i32,
    pixels_vary: bool,
    header_visible: bool,
    send_label_visible: bool,
    marker_matches: usize,
    // An exact line's rectangle in the window image. It is not a UIA control or a click target.
    unique_marker_rect: Option<[i32; 4]>,
    // This full-width divider is found before OCR. A draft marker below it
    // can corroborate the pane; neither observation authorizes input.
    lower_pane_divider_y: Option<i32>,
    marker_in_lower_pane: bool,
    whole_frame_marker_matches: usize,
    pane_ocr_lines: Option<u32>,
    pane_digit_lines: usize,
    #[serde(skip)]
    exact_pane_line: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    test_line: Option<TestLine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    composer_bands: Option<Vec<[i32; 4]>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    composer_band_spans: Option<Vec<Vec<[i32; 2]>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    footer_label_rect: Option<[i32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outgoing_test_bubbles: Option<usize>,
}

#[derive(Default, Serialize)]
struct TestLine {
    original_digits_alone: bool,
    digits_seen: bool,
    wechat_word_seen: bool,
    cli_seen: bool,
    test_word_seen: bool,
    complete_line: bool,
    reversed_line: bool,
    ink_columns_after_digits: Option<usize>,
    #[serde(skip)]
    digits_row: Option<[i32; 4]>,
    #[serde(skip)]
    ambiguous_row: bool,
}

#[derive(Clone, Copy)]
enum TrialRow {
    Locate,
    At([i32; 4]),
}

impl TestLine {
    fn record(&mut self, compact_line: &str, digits: &str) {
        let line = compact_line.trim_matches('|');
        self.original_digits_alone |= line == digits;
        self.digits_seen |= line.contains(digits);
        self.wechat_word_seen |= line.contains("微信");
        self.cli_seen |= line.contains("CLI");
        self.test_word_seen |= line.contains("测试");
        self.complete_line |= line == format!("{digits}微信CLI测试");
        self.reversed_line |= line == format!("微信CLI测试{digits}");
    }
}

fn failure(code: &str, message: &str) -> Diagnostic {
    Diagnostic::new(
        code,
        "filehelper_view",
        "inspect",
        message,
        "核对目标小窗与取帧条件；试发中的写入和提交另按持久阶段判断",
    )
}

fn win_error(stage: &'static str) -> impl FnOnce(Error) -> Diagnostic {
    move |e| {
        failure(
            "WX_FRAME_API",
            &format!("{stage} 失败 ({:#010x})", e.code().0),
        )
    }
}

pub(crate) fn inspect(pid: u32, creation: u64, hwnd: usize, marker: &str) -> Result<Observation> {
    if marker.len() != 8 || !marker.bytes().all(|b| b.is_ascii_digit()) {
        return Err(failure("WX_FRAME_MARKER", "草稿标记必须是八位 ASCII 数字"));
    }
    inspect_expected(pid, creation, hwnd, marker, None)
}

pub(crate) fn inspect_test_line(
    pid: u32,
    creation: u64,
    hwnd: usize,
    marker: &str,
) -> Result<Observation> {
    if marker.len() != 8 || !marker.bytes().all(|b| b.is_ascii_digit()) {
        return Err(failure("WX_FRAME_MARKER", "草稿标记必须是八位 ASCII 数字"));
    }
    inspect_expected(
        pid,
        creation,
        hwnd,
        &format!("{marker}微信CLI测试"),
        Some(TrialRow::Locate),
    )
}

fn inspect_expected(
    pid: u32,
    creation: u64,
    hwnd: usize,
    marker: &str,
    trial_row: Option<TrialRow>,
) -> Result<Observation> {
    let marker = marker.to_owned();
    let (tx, rx) = mpsc::channel();
    // PrintWindow is synchronous. Bound this one-shot CLI operation even if the
    // target stops responding. The CLI exits on timeout, terminating its worker.
    std::thread::spawn(move || {
        let result = inspect_once(pid, creation, hwnd, &marker, trial_row);
        let _ = tx.send(result);
    });
    rx.recv_timeout(Duration::from_secs(20)).map_err(|_| {
        failure(
            "WX_FRAME_INCOMPLETE",
            "未在时限内取得完整结果；不自动重取画面",
        )
    })?
}

fn ready(hwnd: HWND, pid: u32) -> Result<()> {
    let mut owner = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
    if owner != pid
        || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd
        || !unsafe { IsWindowVisible(hwnd) }.as_bool()
        || unsafe { IsIconic(hwnd) }.as_bool()
        || !has_filehelper_caption(hwnd)
    {
        return Err(failure(
            "WX_FRAME_TARGET",
            "指定窗口不是当前实例中已展开且标题精确匹配的助手小窗",
        ));
    }
    Ok(())
}

struct Runtime;
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

fn inspect_once(
    pid: u32,
    creation: u64,
    handle: usize,
    marker: &str,
    trial_row: Option<TrialRow>,
) -> Result<Observation> {
    let target = DoctorTarget {
        process_id: pid,
        creation_filetime: creation,
        expected_talker: "filehelper".into(),
    };
    target.validate()?;
    let verified = verify_process(pid, ExecutableKind::Weixin)?;
    verify_requested_instance(&target, pid, &verified)?;
    let hwnd = HWND(handle as *mut _);
    ready(hwnd, pid)?;
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(win_error("WinRT"))?;
    let _runtime = Runtime;
    let chinese =
        Language::CreateLanguage(&HSTRING::from("zh-Hans")).map_err(win_error("OCR 语言"))?;
    let engine = OcrEngine::TryCreateFromLanguage(&chinese)
        .or_else(|_| OcrEngine::TryCreateFromUserProfileLanguages())
        .map_err(win_error("本机 OCR"))?;
    let max = OcrEngine::MaxImageDimension().map_err(win_error("OCR 图像上限"))? as i32;
    // This dedicated worker terminates after one capture, including its thread DPI context.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.map_err(win_error("窗口尺寸"))?;
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    if !(1..=max.min(4096)).contains(&width) || !(1..=max.min(4096)).contains(&height) {
        return Err(failure("WX_FRAME_SIZE", "窗口尺寸超出本机 OCR 范围"));
    }
    ready(hwnd, pid)?;
    let pixels = capture(hwnd, width, height)?;
    ready(hwnd, pid)?;
    verify_requested_instance(&target, pid, &verified)?;
    let mut view = recognize(&engine, width, height, &pixels, marker)?;
    if let Some(hint) = trial_row {
        let row = match hint {
            TrialRow::Locate => view.unique_marker_rect.or_else(|| {
                view.test_line
                    .as_ref()
                    .filter(|t| !t.ambiguous_row)
                    .and_then(|t| t.digits_row)
            }),
            TrialRow::At(r) => Some(r),
        };
        if let Some(r) = row.filter(|r| {
            view.lower_pane_divider_y.is_some_and(|d| r[1] > d)
                && view.marker_matches <= 1
                && !view.exact_pane_line
        }) {
            if let Some(bounds) = trial::match_row(&engine, width, height, &pixels, marker, r)? {
                if view
                    .unique_marker_rect
                    .is_none_or(|old| old[1] < bounds[3] && old[3] > bounds[1])
                {
                    view.marker_matches = 1;
                    view.unique_marker_rect = Some(bounds);
                    view.exact_pane_line = true;
                    view.marker_in_lower_pane = true;
                    if let Some(flags) = &mut view.test_line {
                        flags.complete_line = true;
                    }
                }
            }
        }
    }
    if view.test_line.is_some() {
        if let Some(divider) = view.lower_pane_divider_y {
            view.outgoing_test_bubbles =
                trial::outgoing_matches(&engine, width, height, divider, &pixels, marker)?;
            let bands = trial::ink_bands(&pixels, width, height, divider);
            for &r in bands.iter().filter(|r| {
                r[0] < width / 3
                    && r[2] > width * 2 / 3
                    && r[1] > height * 4 / 5
                    && (10..=48).contains(&(r[3] - r[1]))
            }) {
                view.footer_label_rect = trial::footer_label(&engine, width, height, &pixels, r)?;
                if view.footer_label_rect.is_some() {
                    break;
                }
            }
            view.composer_band_spans = Some(
                bands
                    .iter()
                    .map(|b| trial::band_spans(width, *b, &pixels))
                    .collect(),
            );
            view.composer_bands = Some(bands);
        }
    }
    Ok(view)
}

struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.dc);
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap.into());
            }
        }
    }
}

fn capture(hwnd: HWND, width: i32, height: i32) -> Result<Vec<u8>> {
    render(width, height, |dc| {
        if !unsafe { PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)) }.as_bool() {
            return Err(failure("WX_FRAME_RENDER", "微信窗口未完成本次绘制"));
        }
        Ok(())
    })
}

fn render(width: i32, height: i32, paint: impl FnOnce(HDC) -> Result<()>) -> Result<Vec<u8>> {
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return Err(failure("WX_FRAME_GDI", "未取得内存绘图区"));
    }
    let mut surface = Surface {
        dc,
        bitmap: HBITMAP::default(),
    };
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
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
    surface.bitmap =
        unsafe { CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) }
            .map_err(win_error("窗口像素缓冲"))?;
    if bits.is_null() || unsafe { SelectObject(dc, surface.bitmap.into()) }.is_invalid() {
        return Err(failure("WX_FRAME_GDI", "无法选择有效的像素缓冲"));
    }
    let size = width as usize * height as usize * 4;
    unsafe { std::ptr::write_bytes(bits.cast::<u8>(), 0, size) };
    paint(dc)?;
    if !unsafe { GdiFlush() }.as_bool() {
        return Err(failure("WX_FRAME_RENDER", "像素缓冲未完成绘制"));
    }
    let mut pixels = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), size) }.to_vec();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    Ok(pixels)
}

fn recognize(
    engine: &OcrEngine,
    width: i32,
    height: i32,
    pixels: &[u8],
    marker: &str,
) -> Result<Observation> {
    let mut view = Observation {
        composer_bands: None,
        composer_band_spans: None,
        footer_label_rect: None,
        outgoing_test_bubbles: None,
        width,
        height,
        pixels_vary: pixels.chunks_exact(4).any(|p| p[..3] != pixels[..3]),
        header_visible: false,
        send_label_visible: false,
        marker_matches: 0,
        unique_marker_rect: None,
        lower_pane_divider_y: lower_divider(pixels, width, height),
        marker_in_lower_pane: false,
        whole_frame_marker_matches: 0,
        pane_ocr_lines: None,
        pane_digit_lines: 0,
        exact_pane_line: false,
        test_line: (marker
            .as_bytes()
            .get(..8)
            .is_some_and(|b| b.iter().all(u8::is_ascii_digit))
            && marker.get(8..) == Some("微信CLI测试"))
        .then(TestLine::default),
    };
    if !view.pixels_vary {
        return Ok(view);
    }
    let result = read_bitmap(engine, width, height, pixels)?;
    let lines = result.Lines().map_err(win_error("读取行"))?;
    let mut matches = Vec::new();
    for i in 0..lines.Size().map_err(win_error("行数"))? {
        let line = lines.GetAt(i).map_err(win_error("读取识别行"))?;
        let text = compact(&line.Text().map_err(win_error("比对标签"))?.to_string());
        if text == marker {
            view.whole_frame_marker_matches += 1;
            matches.push(line_bounds(&line)?);
        } else if text == "文件传输助手" {
            view.header_visible |= line_bounds(&line)?[1] < height / 4;
        } else if matches!(text.as_str(), "发送" | "发送(S)" | "发送（S）") {
            let bounds = line_bounds(&line)?;
            view.send_label_visible |= bounds[0] > width / 2 && bounds[1] > height / 2;
        }
    }
    if let Some(divider) = view.lower_pane_divider_y {
        let offset = divider + 1;
        let pane_height = height - offset;
        let max = OcrEngine::MaxImageDimension().map_err(win_error("OCR 图像上限"))? as i32;
        let scale = 3.min(max / width).min(max / pane_height);
        let pane_image = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(
            width as u32,
            pane_height as u32,
            &pixels[(offset * width * 4) as usize..],
        )
        .ok_or_else(|| failure("WX_FRAME_SIZE", "输入区尺寸不一致"))?;
        let larger = image::imageops::resize(
            &pane_image,
            (width * scale) as u32,
            (pane_height * scale) as u32,
            image::imageops::FilterType::CatmullRom,
        );
        let english = Language::CreateLanguage(&HSTRING::from("en-US"))
            .and_then(|l| OcrEngine::TryCreateFromLanguage(&l));
        let engines = std::iter::once(engine).chain(english.as_ref().ok());
        for pane_engine in engines {
            let cropped = read_bitmap(
                pane_engine,
                width * scale,
                pane_height * scale,
                larger.as_raw(),
            )?;
            let lines = cropped.Lines().map_err(win_error("读取输入区行"))?;
            let count = lines.Size().map_err(win_error("输入区行数"))?;
            view.pane_ocr_lines = Some(view.pane_ocr_lines.unwrap_or(0).max(count));
            let mut digit_lines = 0;
            for i in 0..count {
                let line = lines.GetAt(i).map_err(win_error("读取输入区识别行"))?;
                let text = compact(&line.Text().map_err(win_error("输入区标签"))?.to_string());
                if let Some(flags) = &mut view.test_line {
                    flags.record(&text, &marker[..8]);
                    if text.contains(&marker[..8]) {
                        let b = line_bounds(&line)?;
                        let row = [
                            b[0] / scale,
                            offset + b[1] / scale,
                            (b[2] + scale - 1) / scale,
                            offset + (b[3] + scale - 1) / scale,
                        ];
                        flags.ambiguous_row |= flags
                            .digits_row
                            .is_some_and(|r| r[1] >= row[3] || row[1] >= r[3]);
                        flags.digits_row = Some(row);
                    }
                    if text.trim_matches('|') == &marker[..8] {
                        let r = line_bounds(&line)?;
                        let from_x = (r[2] / scale + 4).clamp(0, width);
                        let to_x = (from_x + 160).min(width);
                        let top = (offset + r[1] / scale).clamp(0, height);
                        let bottom = (offset + (r[3] + scale - 1) / scale).clamp(0, height);
                        if to_x - from_x >= 30 && bottom > top {
                            let brightness = |x: i32, y: i32| {
                                let i = ((y * width + x) * 4) as usize;
                                (i32::from(pixels[i])
                                    + i32::from(pixels[i + 1])
                                    + i32::from(pixels[i + 2]))
                                    / 3
                            };
                            let mut baseline: Vec<_> =
                                (from_x..to_x).map(|x| brightness(x, top)).collect();
                            baseline.sort_unstable();
                            let background = baseline[baseline.len() / 2];
                            let ink = (from_x..to_x)
                                .filter(|&x| {
                                    (top..bottom)
                                        .filter(|&y| (brightness(x, y) - background).abs() >= 35)
                                        .count()
                                        >= 2
                                })
                                .count();
                            flags.ink_columns_after_digits =
                                Some(flags.ink_columns_after_digits.unwrap_or(0).max(ink));
                        }
                    }
                }
                if text.chars().any(|c| c.is_ascii_digit()) {
                    digit_lines += 1;
                }
                if matches!(text.as_str(), "发送" | "发送(S)" | "发送（S）") {
                    let bounds = line_bounds(&line)?;
                    view.send_label_visible |=
                        bounds[0] > width * scale / 2 && (bounds[1] / scale + offset) > height / 2;
                }
                let mut hits = Vec::new();
                if text.trim_matches('|') == marker {
                    view.exact_pane_line = true;
                    hits.push(line_bounds(&line)?);
                } else {
                    let words = line.Words().map_err(win_error("输入区词"))?;
                    for j in 0..words.Size().map_err(win_error("词数"))? {
                        let word = words.GetAt(j).map_err(win_error("读取词"))?;
                        if word
                            .Text()
                            .map_err(win_error("比对草稿标记"))?
                            .to_string()
                            .trim_matches('|')
                            == marker
                        {
                            hits.push(word_bounds(&word)?);
                        }
                    }
                }
                for hit in hits {
                    let b = [
                        hit[0] / scale,
                        offset + hit[1] / scale,
                        (hit[2] + scale - 1) / scale,
                        offset + (hit[3] + scale - 1) / scale,
                    ];
                    if !matches
                        .iter()
                        .any(|a| a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3])
                    {
                        matches.push(b);
                    }
                }
            }
            view.pane_digit_lines = view.pane_digit_lines.max(digit_lines);
        }
    }
    view.marker_matches = matches.len();
    if matches.len() == 1 {
        view.unique_marker_rect = matches.first().copied();
        view.marker_in_lower_pane = view.lower_pane_divider_y.is_some_and(|y| matches[0][1] > y);
    }
    Ok(view)
}

fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn word_bounds(word: &windows::Media::Ocr::OcrWord) -> Result<[i32; 4]> {
    let r = word.BoundingRect().map_err(win_error("识别矩形"))?;
    Ok([
        r.X.floor() as i32,
        r.Y.floor() as i32,
        (r.X + r.Width).ceil() as i32,
        (r.Y + r.Height).ceil() as i32,
    ])
}

fn line_bounds(line: &windows::Media::Ocr::OcrLine) -> Result<[i32; 4]> {
    let words = line.Words().map_err(win_error("识别位置"))?;
    let mut bounds = [i32::MAX, i32::MAX, 0, 0];
    for j in 0..words.Size().map_err(win_error("词数"))? {
        let b = word_bounds(&words.GetAt(j).map_err(win_error("读取词"))?)?;
        bounds = [
            bounds[0].min(b[0]),
            bounds[1].min(b[1]),
            bounds[2].max(b[2]),
            bounds[3].max(b[3]),
        ];
    }
    if bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
        return Err(failure("WX_FRAME_OCR_RECT", "识别行缺少位置"));
    }
    Ok(bounds)
}

fn read_bitmap(
    engine: &OcrEngine,
    width: i32,
    height: i32,
    pixels: &[u8],
) -> Result<windows::Media::Ocr::OcrResult> {
    let writer = DataWriter::new().map_err(win_error("本机像素写入器"))?;
    writer.WriteBytes(pixels).map_err(win_error("复制像素"))?;
    let buffer = writer.DetachBuffer().map_err(win_error("像素缓冲"))?;
    let bitmap =
        SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Bgra8, width, height)
            .map_err(win_error("构造位图"))?;
    engine
        .RecognizeAsync(&bitmap)
        .and_then(|op| op.join())
        .map_err(win_error("识别"))
}

// Look for one nearly full-width horizontal color transition below the
// history pane. Ignore short edges (including bubbles) and reject competing
// dividers. Coordinates are window pixels, never desktop coordinates.
fn lower_divider(pixels: &[u8], width: i32, height: i32) -> Option<i32> {
    if width < 120 || height < 100 {
        return None;
    }
    let inset = width / 12;
    let mut candidate = None;
    let mut previous_edge = -10;
    for y in (height * 3 / 10)..(height * 9 / 10) {
        let mut changed = 0;
        let mut sampled = 0;
        for x in (inset..width - inset).step_by(4) {
            let here = ((y * width + x) * 4) as usize;
            let above = here - width as usize * 4;
            if (0..3).any(|c| pixels[here + c].abs_diff(pixels[above + c]) >= 4) {
                changed += 1;
            }
            sampled += 1;
        }
        if changed * 100 < sampled * 92 {
            continue;
        }
        if candidate.is_some() && y - previous_edge > 3 {
            return None;
        }
        previous_edge = y;
        candidate = Some(y);
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_full_width_lower_divider_is_usable() {
        let (width, height) = (180usize, 180usize);
        let mut pixels = vec![255; width * height * 4];
        let stripe = |pixels: &mut [u8], y: usize, end: usize| {
            for x in 0..end {
                pixels[(y * width + x) * 4..(y * width + x) * 4 + 3].fill(225);
            }
        };
        stripe(&mut pixels, 70, width / 2);
        assert_eq!(lower_divider(&pixels, width as i32, height as i32), None);
        stripe(&mut pixels, 100, width);
        assert_eq!(
            lower_divider(&pixels, width as i32, height as i32),
            Some(101)
        );
        stripe(&mut pixels, 131, width);
        assert_eq!(lower_divider(&pixels, width as i32, height as i32), None);
    }

    #[test]
    fn local_ocr_locates_known_line_and_rejects_an_ambiguous_marker() {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.unwrap();
        let _runtime = Runtime;
        let engine = OcrEngine::TryCreateFromUserProfileLanguages().unwrap();
        let marker = "24681012";
        for lines in [1, 2] {
            let pixels = render(580, 280, |dc| {
                assert!(unsafe { PatBlt(dc, 0, 0, 580, 280, WHITENESS) }.as_bool());
                assert!(unsafe { PatBlt(dc, 0, 125, 580, 1, BLACKNESS) }.as_bool());
                let font = unsafe {
                    CreateFontW(
                        -32,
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
                        windows::core::w!("Segoe UI"),
                    )
                };
                assert!(!font.is_invalid());
                let old = unsafe { SelectObject(dc, font.into()) };
                for n in 0..lines {
                    let text: Vec<_> = marker.encode_utf16().collect();
                    assert!(unsafe { TextOutW(dc, 24, 166 - n * 130, &text) }.as_bool());
                }
                unsafe {
                    SelectObject(dc, old);
                    let _ = DeleteObject(font.into());
                }
                Ok(())
            })
            .unwrap();
            let result = recognize(&engine, 580, 280, &pixels, marker).unwrap();
            assert_eq!(result.marker_matches, lines as usize);
            assert_eq!(result.unique_marker_rect.is_some(), lines == 1);
            assert_eq!(result.marker_in_lower_pane, lines == 1);
            if let Some(bounds) = result.unique_marker_rect {
                assert!(
                    trial::match_row(&engine, 580, 280, &pixels, marker, bounds)
                        .unwrap()
                        .is_some()
                );
                assert!(
                    trial::match_row(&engine, 580, 280, &pixels, "6284173", bounds)
                        .unwrap()
                        .is_none()
                );
            }
        }
    }
}
