use windows::Win32::Foundation::COLORREF;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | ((g as u32) << 8) | ((b as u32) << 16))
}

pub(super) const PAPER: COLORREF = rgb(245, 245, 245);
pub(super) const WHITE: COLORREF = rgb(255, 255, 255);
pub(super) const INK: COLORREF = rgb(26, 26, 26);
pub(super) const MUTED: COLORREF = rgb(95, 98, 101);
pub(super) const GREEN: COLORREF = rgb(0, 124, 68);
pub(super) const GREEN_PRESSED: COLORREF = rgb(0, 102, 55);
pub(super) const SOFT: COLORREF = rgb(226, 244, 232);
pub(super) const TRACK: COLORREF = rgb(235, 236, 237);
pub(super) const LINE: COLORREF = rgb(236, 237, 238);
pub(super) const STROKE: COLORREF = rgb(222, 224, 225);
pub(super) const DISABLED: COLORREF = rgb(231, 233, 232);
pub(super) const CAPTION: COLORREF = rgb(222, 222, 222);
