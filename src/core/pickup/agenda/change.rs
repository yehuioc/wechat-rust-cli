//! Manual changes are explicit, scoped to a recently displayed number.
//! Relative dates, action semantics and persistence live in project-task-action.
use super::{query::ordinal, *};

#[derive(Default, Debug)]
pub(super) struct Parameters {
    pub date: String,
    pub time: String,
    person: String,
    material: String,
    index: Option<usize>,
    key: String,
}

fn date(input: &str) -> bool {
    input.len() == 10
        && input.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}
fn clock(input: &str) -> bool {
    let b = input.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && (0..5).all(|i| i == 2 || b[i].is_ascii_digit())
        && &input[..2] <= "23"
        && &input[3..] <= "59"
}

pub(super) fn parse(raw: &str) -> Option<(&'static str, usize, Parameters)> {
    let raw = raw.trim().trim_end_matches(['。', '！', '!']);
    let raw = raw.strip_prefix("请").unwrap_or(raw).trim_start();
    if raw.contains(['\n', '\r', '?', '？', '「', '」', '“', '”']) {
        return None;
    }
    let verbs = [
        ("安排", "plan"),
        ("延后", "defer"),
        ("设置截止", "deadline"),
        ("截止", "deadline"),
        ("清除截止", "clear-deadline"),
        ("等材料", "wait"),
        ("已收到", "received"),
    ];
    for (verb, op) in verbs {
        let Some(suffix) = raw.strip_prefix(verb) else {
            continue;
        };
        let cleaned = if matches!(op, "plan" | "defer" | "deadline") {
            suffix.replacen('到', " ", 1)
        } else {
            suffix.to_owned()
        };
        let mut words = cleaned.split_whitespace();
        let index = ordinal(words.next()?)?;
        let rest = words.collect::<Vec<_>>();
        let mut fields = Parameters::default();
        match (op, rest.as_slice()) {
            ("defer" | "clear-deadline", []) => {}
            ("plan" | "defer" | "deadline", [d]) if date(d) => fields.date = d.to_string(),
            ("deadline", [d, t]) if date(d) && clock(t) => {
                fields.date = d.to_string();
                fields.time = t.to_string();
            }
            ("received", [n]) => fields.index = Some(ordinal(n)?.checked_sub(1)?),
            ("wait", [person, material, ..])
                if rest.len() <= 3
                    && [person, material].iter().all(|s| {
                        !s.starts_with(['-', '/'])
                            && !s.chars().any(char::is_control)
                            && s.chars().count() <= 64
                    }) =>
            {
                fields.person = person.to_string();
                fields.material = material.to_string();
                if rest.len() == 3 {
                    if !date(rest[2]) {
                        return None;
                    }
                    fields.date = rest[2].into();
                }
            }
            _ => return None,
        }
        return Some((op, index, fields));
    }
    None
}

impl Parameters {
    pub(super) fn bind(
        &mut self,
        db: &Store,
        op: &str,
        t: &Value,
        today: &str,
        planned: Option<&str>,
    ) -> Result<()> {
        if !self.date.is_empty() {
            let day: Option<String> = db
                .conn
                .query_row("select date(?1, '+0 days')", [&self.date], |r| r.get(0))
                .map_err(|_| invalid())?;
            if day.as_deref() != Some(&self.date)
                || self.date.starts_with("0000")
                || op == "defer" && self.date.as_str() <= planned.unwrap_or("").max(today)
            {
                return Err(issue(
                    "E_OWNER_ACTION_DATE",
                    "请核对日期。延后日期必须晚于今天和原动手日。",
                ));
            }
        }
        if let Some(index) = self.index {
            let item = array(&t["personal"], "waiting_for")
                .get(index)
                .ok_or_else(stale)?;
            if index >= 5 || !valid_id(s(item, "key")) {
                return Err(stale());
            }
            self.key = s(item, "key").to_owned();
        }
        Ok(())
    }

    pub(super) fn args(&self, cmd: &mut Command) {
        for (key, value) in [
            ("-Date", &self.date),
            ("-Time", &self.time),
            ("-Person", &self.person),
            ("-Material", &self.material),
            ("-MaterialKey", &self.key),
        ] {
            if !value.is_empty() {
                cmd.arg(key).arg(value);
            }
        }
    }
    pub(super) fn saved(&self, op: &str, old: &Value, new: &Value, today: &str) -> bool {
        let view = &new["personal"];
        match op {
            "plan" => s(view, "planned_date") == self.date,
            "defer" if self.date.is_empty() => {
                s(view, "planned_date") > s(&old["personal"], "planned_date").max(today)
            }
            "defer" => s(view, "planned_date") == self.date,
            "deadline" => {
                view["deadline_source"] == "manual"
                    && s(view, "date") == self.date
                    && s(view, "time") == self.time
            }
            "clear-deadline" => view["deadline_source"] != "manual",
            "wait" => array(view, "waiting_for").iter().any(|row| {
                s(row, "person") == self.person
                    && s(row, "material") == self.material
                    && s(row, "date") == self.date
            }),
            "received" => {
                !self.key.is_empty()
                    && !array(view, "waiting_for")
                        .iter()
                        .any(|row| s(row, "key") == self.key)
            }
            _ => false,
        }
    }
    pub(super) fn confirmation(&self, op: &str) -> String {
        match op {
            "wait" => format!("\n待收 · {} {} {}", self.person, self.material, self.date),
            "received" => "\n已从待收材料中移除对应条目。".into(),
            "clear-deadline" => "\n已清除本人补充的截止日，按原消息展示。".into(),
            _ => String::new(),
        }
    }
}
