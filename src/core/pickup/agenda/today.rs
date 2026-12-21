//! A personal view is a read of the current local snapshot, never a chat
//! search or a numbered selection across several projects.
use super::*;
use crate::core::agenda_state::{clock, parse_date};
use query::{Days, Source, View};

impl Days {
    pub(super) fn label(self, doc: &Snapshot) -> String {
        match self {
            Self::Today => doc.today.clone(),
            Self::Tomorrow => doc.tomorrow.clone(),
            Self::Both | Self::Todos => format!("{} 和 {}", doc.today, doc.tomorrow),
        }
    }

    pub(super) fn includes_span(self, doc: &Snapshot, span: Period<'_>) -> bool {
        self != Self::Tomorrow && span.includes(&doc.today)
            || self != Self::Today && span.includes(&doc.tomorrow)
    }

    fn includes(self, doc: &Snapshot, day: &str) -> bool {
        self != Self::Tomorrow && day == doc.today || self != Self::Today && day == doc.tomorrow
    }
}

impl View {
    pub(super) fn requested(self, scope: &Access) -> DataUse {
        let classes = self.source != Source::Projects && !scope.classes.is_empty();
        if self.source != Source::Classes && !scope.projects.is_empty() {
            DataUse::Daily {
                projects: scope.projects.keys().cloned().collect(),
                classes,
            }
        } else if classes {
            DataUse::Classes
        } else {
            DataUse::None
        }
    }
}

fn disabled() -> Diagnostic {
    issue(
        "E_OWNER_AGENDA_DISABLED",
        "此助手尚未获准读取所问的日程。可在电脑上单独配置项目和班群。",
    )
}

pub(super) fn answer(
    db: &Store,
    access: Option<&Access>,
    view: View,
) -> Result<(Response, DataUse)> {
    let scope = access.ok_or_else(disabled)?;
    let (mut projects, classes) = match view.requested(scope) {
        DataUse::Daily { projects, classes } => (projects, classes),
        DataUse::Classes => (BTreeSet::new(), true),
        _ => return Err(disabled()),
    };
    let expected = projects.len();
    let doc = match Snapshot::load_for(db, expected > 0) {
        Ok(doc) => doc,
        // A broken project actions file must not disable an independent calendar.
        Err(_) if classes && expected > 0 => {
            projects.clear();
            Snapshot::load_for(db, false)?
        }
        Err(e) => return Err(e),
    };
    let mut stale = Vec::new();
    projects.retain(|name| match scope.project(db, &doc, name) {
        Ok(snap) => {
            let updated = s(snap, "updated");
            if s(snap, "refresh_state") != "updated" || updated.is_empty() {
                let at = updated.get(..16).unwrap_or("时间待核对").replace('T', " ");
                stale.push(format!("{} {at}", short(name, 24)));
            }
            true
        }
        Err(_) => false,
    });
    let calendar = if classes {
        match scope
            .class_scope(db, &doc)
            .and_then(|()| doc.calendar(scope, view.days))
        {
            Ok(lines) => Some(lines),
            Err(e) if projects.is_empty() => return Err(e),
            Err(_) => None,
        }
    } else {
        None
    };
    if projects.is_empty() && calendar.is_none() {
        return Err(changed());
    }
    let mut lines = vec!["北京时间 · 仅限已授权的本机记录".to_owned()];
    if projects.len() != expected {
        lines.push("部分项目已暂停、范围变化或读取失败，未列出。".into());
    }
    if classes && calendar.is_none() {
        lines.push("班群来源变化或读取失败，未列出班群日程。".into());
    }
    if !projects.is_empty() {
        let heading = match view.days {
            Days::Todos => "我的待办".to_owned(),
            days => format!("项目安排 · {}", days.label(&doc)),
        };
        lines.push(heading);
        if !stale.is_empty() {
            lines.push(format!(
                "部分项目未更新，上次取样 {}。",
                short(&stale.join("、"), 88)
            ));
        }
        let mut rows = Vec::new();
        for project in &projects {
            for t in doc.tasks(project).filter(|t| scope.visible_task(db, t)) {
                if let Some(row) = task(&doc, view.days, t) {
                    rows.push(row);
                }
            }
        }
        rows.sort();
        if rows.is_empty() {
            lines.push("当前取样中没有匹配的项目事项。".into());
        }
        let reserve = calendar.as_ref().map_or(0, |c| c.chars().count().min(450));
        for (_, _, line) in rows {
            if !append(&mut lines, line, 1090 - reserve) {
                lines.push("其他事项请按项目名查看。".into());
                break;
            }
        }
        lines.push("回复项目名查看编号，再选单项。".into());
    }
    let used = if projects.is_empty() {
        DataUse::Classes
    } else {
        DataUse::Daily {
            projects,
            classes: calendar.is_some(),
        }
    };
    if let Some(calendar) = calendar {
        for line in calendar.lines() {
            if !append(&mut lines, line.to_owned(), 1150) {
                lines.push("还有班群安排，请按单日查班群日程。".into());
                break;
            }
        }
    }
    Ok((text_response(lines.join("\n")), used))
}

// Do not split a status from the title it qualifies on a long mobile reply.
fn append(out: &mut Vec<String>, line: String, budget: usize) -> bool {
    if out.iter().map(|s| s.chars().count() + 1).sum::<usize>() + line.chars().count() > budget {
        return false;
    }
    out.push(line);
    true
}

fn date(value: &str) -> Option<&str> {
    parse_date(value).map(|_| value)
}

fn stamp(row: &Value) -> String {
    let mut result = date(s(row, "date")).unwrap_or_default().to_owned();
    let time = s(row, "time");
    if !result.is_empty() && clock(time).is_some() {
        result.push(' ');
        result.push_str(time);
    }
    result
}

pub(super) fn task(doc: &Snapshot, days: Days, t: &Value) -> Option<(u8, String, String)> {
    let personal = &t["personal"];
    let status = doc.status(t);
    if !status.open() && status != Status::Submitted {
        return None;
    }
    let project = s(t, "project");
    let label = super::task_name(t);
    let mut line = format!("{} · {}", short(project, 28), short(label, 48));
    let deadline = if personal.get("date").is_some() {
        personal
    } else {
        t
    };
    let due = date(s(deadline, "date"));
    let planned = doc
        .planned(t)
        .or_else(|| personal["planned_date"].as_str())
        .and_then(date);
    let waiting = if personal.get("waiting_for").is_some() {
        personal
    } else {
        t
    };
    let waiting = array(waiting, "waiting_for");
    let on_day = |d: &str| days.includes(doc, d);
    let relevant = |row: &Value| on_day(s(row, "date"));
    let collection = array(t, "collection_deadlines");
    let collect = collection
        .iter()
        .filter(|row| relevant(row))
        .min_by_key(|d| s(d, "date"))
        .or_else(|| {
            collection
                .iter()
                .filter(|d| date(s(d, "date")).is_some())
                .max_by_key(|d| s(d, "date"))
        });
    let collection_note = collect
        .map(|row| format!(" · 收组员材料 {}", stamp(row)))
        .unwrap_or_default();
    if status == Status::Submitted {
        let submitted = s(t, "submitted_at");
        if days != Days::Todos
            && !submitted.get(..10).is_some_and(on_day)
            && !due.is_some_and(on_day)
        {
            return None;
        }
        if !submitted.is_empty() {
            line.push_str(&format!(
                " · {}",
                short(submitted.trim_end_matches(" +08:00"), 19)
            ));
        }
        if s(t, "submission_kind") == "relayed" {
            line.push_str(" · 本人转交");
        }
        if due.is_none() && !collection_note.is_empty() {
            line.push_str(" · 交付期限待核对");
        }
        let next = match s(personal, "next_step").trim() {
            "" => "核对回执和反馈",
            value => value,
        };
        return Some((
            6,
            String::new(),
            format!(
                "已提交，待验收 · {line}{collection_note} · 下一步 {}",
                short(next, 48)
            ),
        ));
    }
    let on_calendar = due.is_some_and(on_day) || planned.is_some_and(on_day);
    let material_day = collect.is_some_and(relevant) || waiting.iter().any(relevant);
    let past = due.is_some_and(|d| {
        d < doc.today.as_str()
            || d == doc.today
                && clock(s(deadline, "time"))
                    .zip(clock(&doc.now))
                    .is_some_and(|(a, b)| a < b)
    });
    let prepare = due.is_some_and(|d| d > doc.today.as_str() && d <= doc.soon.as_str());
    let missed_plan = planned.is_some_and(|d| d < doc.today.as_str());
    let unscheduled = due.is_none() && planned.is_none() && days != Days::Tomorrow;
    if days != Days::Todos
        && !(past || on_calendar || material_day || prepare || missed_plan || unscheduled)
    {
        return None;
    }
    let review = status == Status::Review || t["tracking_missing"] == true;
    let (rank, label) = if review {
        (5, "归属待核对")
    } else if past {
        (0, "逾期未交")
    } else if on_calendar {
        (1, "我负责")
    } else if missed_plan {
        (2, "已过动手日")
    } else if !waiting.is_empty() {
        (3, "待收材料")
    } else if material_day {
        (3, "收材料安排")
    } else if prepare || unscheduled {
        (4, "需要准备")
    } else {
        (4, "我负责")
    };
    if let Some(day) = planned {
        line.push_str(&format!(" · 动手 {day}"));
    }
    let when = stamp(deadline);
    if due.is_some() {
        let kind = if personal["deadline_source"] == "manual" {
            "本人补充截止"
        } else {
            "截止"
        };
        line.push_str(&format!(" · {kind} {when}"));
    } else {
        line.push_str(" · 交付期限待核对");
    }
    line.push_str(&collection_note);
    if !review
        && let Some(row) = waiting
            .iter()
            .find(|row| relevant(row))
            .or_else(|| waiting.first())
    {
        line.push_str(&format!(
            " · 等 {} {} {}",
            short(s(row, "person"), 16),
            short(s(row, "material"), 28),
            stamp(row)
        ));
        if waiting.len() > 1 {
            line.push_str(&format!("等 {} 项", waiting.len()));
        }
    }
    let action = if review {
        if t["tracking_missing"] == true {
            "回查原话，核实来源与分工"
        } else {
            "核对原话和负责人"
        }
    } else {
        [s(personal, "next_step"), s(t, "next_step")]
            .into_iter()
            .find(|v| !v.trim().is_empty())
            .unwrap_or("查看要求，核对缺少的材料")
    };
    // In a two-day view a plan for today comes before a deadline tomorrow,
    // regardless of how far away the planned task's final deadline is.
    let day = match (planned, due) {
        (Some(p), Some(d)) if on_day(p) && !past => p.min(d),
        (_, Some(d)) => d,
        (Some(p), None) => p,
        _ => "9999-12-31",
    };
    let (hour, minute) = clock(s(deadline, "time"))
        .filter(|_| Some(day) == due)
        .unwrap_or((24, 0));
    let order = format!("{day} {hour:02}:{minute:02}");
    Some((
        rank,
        order,
        format!(
            "{label} · {} · 下一步 {}",
            line.trim_end(),
            short(action, 48)
        ),
    ))
}
