//! Shared by the sidebar and the owner's WeChat conversation. An action is
//! local intent. It must never turn a request for materials into a deadline.
use serde::Deserialize;
use std::collections::HashMap;
use windows::Win32::{Foundation::{FILETIME,SYSTEMTIME},System::Time::SystemTimeToFileTime};

pub(crate) fn parse_date(value: &str) -> Option<SYSTEMTIME> {
    if value.len() != 10
        || !value.bytes().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
    {
        return None;
    }
    let date = SYSTEMTIME {
        wYear: value[..4].parse().ok()?,
        wMonth: value[5..7].parse().ok()?,
        wDay: value[8..].parse().ok()?,
        ..Default::default()
    };
    unsafe {
        SystemTimeToFileTime(&date, &mut FILETIME::default()).ok()?;
    }
    Some(date)
}

pub(crate) fn clock(value: &str) -> Option<(u16, u16)> {
    let (hour, minute) = value.split_once(':')?;
    if !(1..=2).contains(&hour.len())
        || minute.len() != 2
        || !hour
            .bytes()
            .chain(minute.bytes())
            .all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let (h, m) = (hour.parse().ok()?, minute.parse().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}

// The producer uses Beijing civil dates and HH:mm. An end date includes
// that whole calendar day in the filter, even when the end clock is unknown.
#[derive(Clone, Copy)]
pub(crate) struct Period<'a> {
    pub start: &'a str,
    pub time: Option<&'a str>,
    pub end: &'a str,
    pub end_time: Option<&'a str>,
}

impl<'a> Period<'a> {
    pub fn from_fields(
        start: &'a str, time: Option<&'a str>, end: Option<&'a str>, end_time: Option<&'a str>,
    ) -> Option<Self> {
        let end = end.filter(|s| !s.is_empty()).unwrap_or(start);
        let time = time.filter(|s| !s.is_empty());
        let end_time = end_time.filter(|s| !s.is_empty());
        parse_date(start)?;
        if start != end {
            parse_date(end)?;
        }
        // 14:00–24:00 means the availability window ends at midnight.
        // Treat midnight as a closing bound only and keep the printed day.
        let closing_clock = |t: &str| if t == "24:00" { Some((24, 0)) } else { clock(t) };
        if end < start
            || time.is_some_and(|t| clock(t).is_none())
            || end_time.is_some_and(|t| closing_clock(t).is_none())
            || start == end
                && time
                    .zip(end_time)
                    .is_some_and(|(a, b)| closing_clock(b) <= clock(a))
        {
            return None;
        }
        Some(Self {
            start,
            time,
            end,
            end_time,
        })
    }

    pub fn includes(self, day: &str) -> bool {
        self.start <= day && day <= self.end
    }

    pub fn labels(self, compact: bool) -> (String, Option<String>) {
        let same_year = self.start[..4] == self.end[..4];
        let date = |s: &str| if compact || same_year { &s[5..] } else { s }.replace('-', "/");
        let stamp = |day: &str, time: Option<&str>| match time {
            Some(time) => format!("{} {time}", date(day)),
            None => date(day),
        };
        if self.start != self.end {
            return (
                stamp(self.start, self.time),
                Some(stamp(self.end, self.end_time)),
            );
        }
        let clocks = match (self.time, self.end_time) {
            (Some(a), Some(b)) => format!("{a}–{b}"),
            (Some(a), None) => a.into(),
            (None, Some(b)) => format!("{b} 止"),
            (None, None) => "时间待定".into(),
        };
        (format!("{} {clocks}", date(self.start)), None)
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct ActionState {
    pub planned_date: Option<String>,
    pub submitted: bool,
    pub claimed: bool,
    pub status: Option<String>,
}

pub(crate) type Actions = HashMap<String, ActionState>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Mine,
    Review,
    Submitted,
    Completed,
    Accepted,
    Cancelled,
}

impl Status {
    pub fn resolve(
        ownership: &str,
        evidence: &str,
        action: Option<&ActionState>,
        personal: &serde_json::Value,
    ) -> Self {
        // project-personal.ps1 has already resolved manual completion vs a
        // later resubmission request. Do not apply an old action a second time.
        if let Some(status) = personal["status"].as_str() {
            return match status {
                "submitted" => Self::Submitted,
                "accepted" => Self::Accepted,
                "cancelled" => Self::Cancelled,
                "completed" => Self::Completed,
                "open" if personal["ownership"] == "mine" && personal["needs_review"] != true => {
                    Self::Mine
                }
                _ => Self::Review,
            };
        }
        // Compatibility with old agendas without the materialized personal view.
        let mine = ownership == "mine" || action.is_some_and(|a| a.claimed);
        match action.and_then(|a| a.status.as_deref()).unwrap_or(evidence) {
            "cancelled" => return Self::Cancelled,
            "accepted" => return Self::Accepted,
            "completed" => return Self::Completed,
            "submitted" => return Self::Submitted,
            _ => {}
        }
        if action.is_some_and(|a| a.submitted) {
            Self::Submitted
        } else if mine {
            Self::Mine
        } else {
            Self::Review
        }
    }

    pub fn open(self) -> bool {
        matches!(self, Self::Mine | Self::Review)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mine => "我负责",
            Self::Review => "归属待核对",
            Self::Submitted => "已提交，验收待核对",
            Self::Completed => "已完成",
            Self::Accepted => "已验收",
            Self::Cancelled => "已取消",
        }
    }
}

pub(crate) fn priority<'a>(
    status: Status,
    planned: Option<&str>,
    deadline: Option<&'a str>,
    today: &str,
) -> (bool, bool, &'a str) {
    (
        status != Status::Mine,
        planned != Some(today),
        deadline.unwrap_or("9999-12-31"),
    )
}
