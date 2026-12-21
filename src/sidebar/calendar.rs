//! Inline date pickers used by the schedule filter and project task commands.
use super::*;
use windows::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::Time::{FileTimeToSystemTime, SystemTimeToFileTime},
};

pub(super) const ALL: u16 = 131;
pub(super) const TODAY: u16 = 132;
pub(super) const PREVIOUS: u16 = 133;
pub(super) const NEXT: u16 = 134;
pub(super) const DAY: u16 = 135;
pub(super) const DATE: u16 = 136;
pub(super) const TIME: u16 = 137;

pub(super) fn init() -> windows::core::Result<()> {
    unsafe {
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_DATE_CLASSES,
        })
        .ok()
    }
}

use crate::core::agenda_state::{clock, parse_date};
pub(super) use crate::core::agenda_state::Period;

fn format_date(day: &SYSTEMTIME) -> String {
    format!("{:04}-{:02}-{:02}", day.wYear, day.wMonth, day.wDay)
}

impl<'a> Period<'a> {
    pub(super) fn from_event(event: &'a Task) -> Option<Self> {
        Self::from_fields(
            event.date.as_deref()?, event.time.as_deref(),
            event.end_date.as_deref(), event.end_time.as_deref(),
        )
    }
}

// A calendar day is a civil date, independent of the computer's local zone.
pub(super) fn shift(value: &str, delta: i32) -> Option<String> {
    let mut ticks = FILETIME::default();
    unsafe {
        SystemTimeToFileTime(&parse_date(value)?, &mut ticks).ok()?;
    }
    let raw = (u64::from(ticks.dwHighDateTime) << 32) | u64::from(ticks.dwLowDateTime);
    let next = raw.checked_add_signed(i64::from(delta).checked_mul(864_000_000_000)?)?;
    let mut day = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(
            &FILETIME {
                dwHighDateTime: (next >> 32) as u32,
                dwLowDateTime: next as u32,
            },
            &mut day,
        )
        .ok()?;
    }
    (day.wYear <= 9999).then(|| format_date(&day))
}

pub(super) fn configure(day: HWND, date: HWND, time: HWND) {
    for control in [day, date] {
        send(
            control,
            DTM_SETFORMATW,
            0,
            w!("yyyy-MM-dd").as_ptr() as isize,
        );
    }
    send(time, DTM_SETFORMATW, 0, w!("HH:mm").as_ptr() as isize);
}

pub(super) fn set_day(control: HWND, date: &str) -> bool {
    parse_date(date).is_some_and(|value| {
        send(
            control,
            DTM_SETSYSTEMTIME,
            GDT_VALID.0 as usize,
            &value as *const _ as isize,
        )
        .0 != 0
    })
}

pub(super) fn set_time(control: HWND, time: Option<&str>) {
    let parsed = time.and_then(clock);
    let (hour, minute) = parsed.unwrap_or((18, 0));
    let value = SYSTEMTIME {
        wHour: hour,
        wMinute: minute,
        wYear: 2000,
        wMonth: 1,
        wDay: 1,
        ..Default::default()
    };
    send(
        control,
        DTM_SETSYSTEMTIME,
        GDT_VALID.0 as usize,
        &value as *const _ as isize,
    );
    if parsed.is_none() {
        send(control, DTM_SETSYSTEMTIME, GDT_NONE.0 as usize, 0);
    }
}

fn read(control: HWND) -> Result<Option<SYSTEMTIME>, String> {
    let mut value = SYSTEMTIME::default();
    let code = send(control, DTM_GETSYSTEMTIME, 0, &mut value as *mut _ as isize).0 as u32;
    if code == GDT_VALID.0 {
        Ok(Some(value))
    } else if code == GDT_NONE.0 {
        Ok(None)
    } else {
        Err("无法读取日期或时间，请重新选择".into())
    }
}

pub(super) fn read_day(control: HWND) -> Result<String, String> {
    read(control)?
        .map(|day| format_date(&day))
        .ok_or_else(|| "请选择日期".into())
}

pub(super) fn read_time(control: HWND) -> Result<Option<String>, String> {
    Ok(read(control)?.map(|t| format!("{:02}:{:02}", t.wHour, t.wMinute)))
}

impl Sidebar {
    pub(super) fn set_day_filter(&mut self, day: Option<String>) {
        let focus = day.as_deref().unwrap_or(&self.today);
        if !set_day(self.ui.day, focus) {
            set_text(self.ui.status, "所选日期不可用");
            return;
        }
        let selected = self.selected_task().and_then(|t| t.id.clone());
        self.schedule_day = day;
        self.refresh_rows(selected.as_deref());
        unsafe {
            let _ = InvalidateRect(Some(self.ui.all_dates), None, true);
        }
    }

    pub(super) fn schedule_status(&self) {
        if self.tab != 1 {
            return;
        }
        let count = self.rows.len();
        let caption = match self.schedule_day.as_deref() {
            Some(date) => format!("{date} · {count} 项"),
            None => format!("全部安排 · {count} 项，选日期筛选"),
        };
        set_text(self.ui.status, &caption);
    }

    pub(super) fn calendar_command(&mut self, id: u16) {
        if self.tab != 1 {
            return;
        }
        match id {
            ALL => self.set_day_filter(None),
            TODAY => self.set_day_filter(Some(self.today.clone())),
            PREVIOUS | NEXT => {
                let current = self.schedule_day.as_deref().unwrap_or(&self.today);
                if let Some(day) = shift(current, if id == PREVIOUS { -1 } else { 1 }) {
                    self.set_day_filter(Some(day));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adjacent_days_cross_calendar_boundaries_without_local_time_conversion() {
        assert_eq!(shift("2024-03-01", -1).as_deref(), Some("2024-02-29"));
        assert_eq!(shift("2026-12-31", 1).as_deref(), Some("2027-01-01"));
        assert_eq!(shift("2025-02-29", 1), None);
    }
}
