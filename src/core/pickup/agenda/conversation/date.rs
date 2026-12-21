//! Beijing civil days. Never treat an invalid day as an omitted filter.
use super::*;

const DAY: i64 = 86_400_000;
const ZONE: i64 = 8 * 3_600_000;

fn bad_date() -> Diagnostic {
    issue(
        "E_OWNER_CHAT_DATE",
        "日期无效。可用今天、昨天、12月11日、2026-12-11、上周或本周。",
    )
}

fn outside() -> Diagnostic {
    issue(
        "E_OWNER_CHAT_RANGE",
        "所选日期早于项目授权起点或晚于今天，未查询聊天。请核对北京时间和项目授权期。",
    )
}

pub(super) fn split(address: &str) -> (&str, Option<&str>) {
    for word in ["今天", "昨天", "前天", "这周", "本周", "上周", "最近七天", "近七天", "最近7天", "近7天"] {
        if let Some(prefix) = address.strip_suffix(word) {
            return (prefix.trim_end(), Some(word));
        }
    }
    // Parse the whole trailing calendar token, including malformed dates.
    // In particular, 2026-02-30 must never become a name or a shorter date.
    let prefix = address.trim_end_matches(|c: char| {
        c.is_ascii_digit() || matches!(c, '-' | '年' | '月' | '日' | '号')
    });
    let token = &address[prefix.len()..];
    if token.bytes().any(|b| b.is_ascii_digit())
        && (token.contains('月') || token.contains('年') || token.matches('-').count() >= 2)
    {
        (prefix.trim_end(), Some(token))
    } else {
        (address, None)
    }
}

fn local_date(db: &Store, ms: i64) -> Result<String> {
    db.conn
        .query_row(
            "SELECT date(?1,'unixepoch','+8 hours')",
            [ms.div_euclid(1000)],
            |row| row.get(0),
        )
        .map_err(|_| bad_date())
}

fn calendar(db: &Store, date: &str, grant: i64, now: i64) -> Result<i64> {
    let day = |ymd: &str| start_ms(db, &format!("{ymd}T00:00:00+08:00")).map_err(|_| bad_date());
    let today = (now + ZONE).div_euclid(DAY) * DAY - ZONE;
    match date {
        "今天" => return Ok(today),
        "昨天" => return Ok(today - DAY),
        "前天" => return Ok(today - 2 * DAY),
        _ if date.contains('-') => return day(date),
        _ => {}
    }
    let date = date.strip_suffix(['日', '号']).unwrap_or(date);
    let (year, md) = match date.split_once('年') {
        Some((y, md)) if y.len() == 4 && y.bytes().all(|b| b.is_ascii_digit()) => (Some(y), md),
        Some(_) => return Err(bad_date()),
        None => (None, date),
    };
    let (m, d) = md.split_once('月').ok_or_else(bad_date)?;
    if [m, d]
        .iter()
        .any(|v| v.is_empty() || v.len() > 2 || !v.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(bad_date());
    }
    let suffix = format!("-{m:0>2}-{d:0>2}");
    if let Some(y) = year {
        return day(&format!("{y}{suffix}"));
    }
    // Check leap-day syntax once, then require exactly one possible year.
    day(&format!("2000{suffix}"))?;
    let year_at = |ms| {
        local_date(db, ms)?[..4]
            .parse::<i32>()
            .map_err(|_| bad_date())
    };
    let mut found = None;
    for y in (year_at(grant)?..=year_at(now)?).rev() {
        let Ok(start) = day(&format!("{y:04}{suffix}")) else {
            continue;
        };
        if start <= now && start + DAY > grant && found.replace(start).is_some() {
            return Err(issue(
                "E_OWNER_CHAT_YEAR",
                "授权期内有多个年份符合这个月日。请写明年份，例如 2026-12-11。",
            ));
        }
    }
    found.ok_or_else(outside)
}

pub(super) fn range(
    db: &Store,
    date: Option<&str>,
    grant: i64,
    now: i64,
) -> Result<(i64, i64, Option<String>)> {
    let before = now.saturating_add(1);
    if grant >= before {
        return Err(outside());
    }
    let Some(date) = date else {
        return Ok((grant, before, None));
    };
    let today = (now + ZONE).div_euclid(DAY);
    let monday = today - (today + 3).rem_euclid(7);
    let span = match date {
        "这周" | "本周" => Some((monday, today + 1)),
        "上周" => Some((monday - 7, monday)),
        "最近七天" | "近七天" | "最近7天" | "近7天" => Some((today-6, today+1)),
        _ => None,
    };
    if let Some((from, until)) = span {
        let start = from * DAY - ZONE;
        let end = (until * DAY - ZONE).min(before);
        if start < grant || start >= end { return Err(outside()); }
        let label = format!("{date} {} 至 {}", local_date(db, start)?, local_date(db, end - 1)?);
        return Ok((start, end, Some(label)));
    }
    let start = calendar(db, date, grant, now)?;
    if start < grant || start >= before {
        return Err(outside());
    }
    Ok((
        start,
        (start + DAY).min(before),
        Some(local_date(db, start)?),
    ))
}

pub(super) fn class_range(db: &Store, date: Option<&str>, now: i64) -> Result<(i64, i64, String)> {
    let today = local_date(db, now)?;
    if let Some(day) = date {
        // An explicit year may predate the default lookback. Without a year
        // use the current Beijing calendar year, never wrap a future day.
        let first = if day.contains('月') && !day.contains('年') {
            start_ms(db, &format!("{}-01-01T00:00:00+08:00", &today[..4]))?
        } else {
            0
        };
        let (start, end, label) = range(db, Some(day), first, now).map_err(|err| {
            if err.code == "E_OWNER_CHAT_RANGE" {
                issue("E_OWNER_CHAT_RANGE","指定日期不在可查范围内。月日按北京时间今年理解，请用完整日期查询以前的记录，不能查询未来。")
            } else { err }
        })?;
        Ok((start, end, label.ok_or_else(bad_date)?))
    } else {
        let start = (now + ZONE).div_euclid(DAY) * DAY - ZONE - 41 * DAY;
        Ok((
            start,
            now + 1,
            format!("{} 至 {today}，近42天", local_date(db, start)?),
        ))
    }
}

// Translate unambiguous Beijing relative days only. Never anchor a forward
// to the later time somebody shared the card. Plain "周四" has no week.
pub(super) fn relative_day(db: &Store, message_ms: i64, text: &str) -> Option<String> {
    if message_ms <= 0 || text.chars().count() > 180 || text.char_indices().any(|(idx, c)| matches!(c,'月'|'号'|'日') && text[..idx].ends_with(|x: char| x.is_ascii_digit() || "一二三四五六七八九十".contains(x))) {
        return None;
    }
    if ["或者","或","至","~","～","、"].iter().any(|v|text.contains(v))
        || text.matches('周').count() + text.matches("星期").count() > 1 {
        return None;
    }
    let date = message_ms.checked_add(ZONE)?.div_euclid(DAY);
    let monday = date - (date + 3).rem_euclid(7);
    let mut day = None;
    for (i, _) in text.char_indices() {
        let rest = &text[i..];
        let (prefix, base) = if let Some(word) = ["今天","今日","明天","明日","后天","今晚","明晚"]
            .iter().find(|word| rest.starts_with(**word)) {
            if text[..i].ends_with('大') {
                return None;
            }
            let offset = match *word { "明天"|"明日"|"明晚" => 1, "后天" => 2, _ => 0 };
            ("", date + offset)
        } else if let Some(prefix) = ["这周","本周","下周","这星期","本星期","下星期","下个星期"]
            .into_iter().find(|word| rest.starts_with(word)) {
            if text[..i].ends_with('下') {
                return None;
            }
            (prefix, monday + if prefix.starts_with('下') {7} else {0})
        } else { continue };
        let value = if prefix.is_empty() { base } else {
            let c = rest[prefix.len()..].chars().next()?;
            let n = match c { '一' => 0, '二' => 1, '三' => 2, '四' => 3, '五' => 4, '六' => 5, '日'|'天' => 6, _ => return None };
            base + n
        };
        if day.replace(value).is_some_and(|old| old!=value) {return None}
    }
    let when = day?;
    let month = local_date(db, when.checked_mul(DAY)?.checked_sub(ZONE)?).ok()?;
    let day_name = "一二三四五六日".chars().nth((when+3).rem_euclid(7) as usize)?;
    let past = if when < (now_ms()+ZONE).div_euclid(DAY) { "，日期已过" } else { "" };
    Some(format!("{month}（周{day_name}{past}）"))
}
