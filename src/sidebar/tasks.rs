use super::{Task, calendar::Period};
pub(super) use crate::core::agenda_state::{ActionState, Actions};
use crate::core::agenda_state::{Status, priority};
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct ProjectTask {
    #[serde(flatten)]
    pub task: Task,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub next_step: String,
    #[serde(default)]
    pub requirements: Vec<String>,
    #[serde(default)]
    pub ownership: String,
    #[serde(default)]
    pub personal: serde_json::Value,
    #[serde(default)]
    pub evidence_status: String,
    #[serde(default)]
    pub tracking_missing: bool,
    #[serde(default, deserialize_with = "string_list")]
    pub material_clues: Vec<String>,
    #[serde(default, deserialize_with = "super::projects::null_default")]
    pub work_notes: Vec<WorkNote>,
    #[serde(default, deserialize_with = "super::projects::null_default")]
    pub collection_deadlines: Vec<CollectionDeadline>,
}

#[derive(Clone, Deserialize)]
pub(super) struct WorkNote {
    #[serde(default, deserialize_with = "super::projects::null_default")]
    pub sender: String,
    #[serde(default, deserialize_with = "super::projects::null_default")]
    pub group: String,
    #[serde(default, deserialize_with = "super::projects::null_default")]
    pub sent_at: String,
    #[serde(default, deserialize_with = "super::projects::null_default")]
    pub text: String,
    #[serde(default, deserialize_with = "super::projects::null_default")]
    pub message_id: String,
}

#[derive(Clone, Deserialize)]
pub(super) struct CollectionDeadline {
    #[serde(default, deserialize_with = "super::projects::null_default")]
    pub role: String,
    pub date: Option<String>,
    pub time: Option<String>,
    #[serde(default, deserialize_with = "super::projects::null_default")]
    pub source: String,
    #[serde(default, deserialize_with = "super::projects::null_default")]
    pub message_id: String,
}

fn string_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Strings {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Option::<Strings>::deserialize(d)? {
        Some(Strings::One(s)) => vec![s],
        Some(Strings::Many(v)) => v,
        None => vec![],
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Row {
    Project(usize),
    Event(usize),
}

impl Task {
    pub(super) fn tab(&self) -> usize {
        match self.category.as_str() {
            _ if self.date.is_none() => 2,
            "待确认" => 2,
            "自愿" => 3,
            _ => 1,
        }
    }

    fn with_group(&self, mut label: String) -> String {
        let group = ["作业群", "通知群", "集合处"]
            .into_iter()
            .find(|part| self.group.contains(part))
            .unwrap_or(&self.group);
        if !group.is_empty() {
            label.push_str(" · ");
            label.push_str(group);
        }
        label
    }

    pub(super) fn timing(&self) -> String {
        let label = match Period::from_event(self).map(|p| p.labels(false)) {
            Some((start, Some(end))) => format!("{start}–{end}"),
            Some((start, None)) => start,
            None if self.date.is_none() && self.end_date.is_none() && self.end_time.is_none() => {
                self.time
                    .as_ref()
                    .map_or_else(|| "时间待定".into(), |time| format!("日期待定 {time}"))
            }
            None => "起止待核对".into(),
        };
        self.with_group(label)
    }

    // Give each endpoint a full line when the narrow list would clip the end.
    pub(super) fn stacked_range(&self, width_dip: i32) -> Option<(String, String)> {
        if self.end_date.is_none() && self.end_time.is_none() {
            return None;
        }
        let period = Period::from_event(self)?;
        // Two clock stamps with full years take more than a normal row.
        // The list's accessible caption and the origin keep the full dates.
        let single_line = if period.start[..4] != period.end[..4] {
            270
        } else if period.start != period.end {
            200
        } else {
            160
        };
        if width_dip >= single_line {
            return None;
        }
        let (start, end) = period.labels(width_dip < 140);
        if let Some(end) = end {
            return Some((format!("{start} 起"), self.with_group(format!("{end} 止"))));
        }
        let (from, to) = period.time.zip(period.end_time)?;
        Some((
            self.with_group(period.start[5..].replace('-', "/")),
            format!("{from}–{to}"),
        ))
    }
}

pub(super) fn event_rows(events: &[Task], tab: usize, today: &str, day: Option<&str>) -> Vec<Row> {
    events
        .iter()
        .enumerate()
        .filter_map(|(i, task)| {
            // A cached agenda can survive midnight. Expiry follows the event's
            // last day, never a project task's deadline. Unknown ranges need review.
            let visible = match Period::from_event(task) {
                Some(period) => {
                    task.tab() == tab
                        && period.end >= today
                        && (tab != 1 || day.is_none_or(|day| period.includes(day)))
                }
                None => tab == 2,
            };
            visible.then_some(Row::Event(i))
        })
        .collect()
}

impl ProjectTask {
    pub fn mine(&self) -> bool {
        self.ownership == "mine"
    }

    pub fn owned(&self, actions: &Actions) -> bool {
        if self.personal["status"] == "open" {
            return self.status(actions) == Status::Mine;
        }
        self.mine() || self.state(actions).is_some_and(|state| state.claimed)
    }

    pub fn state<'a>(&self, actions: &'a Actions) -> Option<&'a ActionState> {
        self.task.id.as_ref().and_then(|id| actions.get(id))
    }

    pub fn visible(&self, actions: &Actions) -> bool {
        self.status(actions).open()
    }

    pub fn status(&self, actions: &Actions) -> Status {
        Status::resolve(
            &self.ownership,
            &self.evidence_status,
            self.state(actions),
            &self.personal,
        )
    }

    pub fn deadline(&self) -> Option<&str> {
        self.personal["date"].as_str().or(self.task.date.as_deref())
    }

    pub fn submitted(&self, actions: &Actions) -> bool {
        self.status(actions) == Status::Submitted
    }

    pub fn planned_today(&self, actions: &Actions, today: &str) -> bool {
        self.state(actions)
            .and_then(|state| state.planned_date.as_deref())
            == Some(today)
    }

    pub fn summary(&self, actions: &Actions, today: &str) -> String {
        let status = self.status(actions);
        let ownership = if status == Status::Cancelled {
            if self
                .state(actions)
                .is_some_and(|a| a.status.as_deref() == Some("cancelled"))
            {
                "已取消（人工记录）"
            } else {
                "已取消（来源）"
            }
        } else if status == Status::Accepted {
            "已验收（来源）"
        } else if status == Status::Completed {
            "已完成"
        } else if status == Status::Submitted && self.evidence_status == "submitted" {
            "已提交/已发送（来源）"
        } else if self.submitted(actions) {
            "已提交（人工记录）"
        } else if self.owned(actions) {
            "我的"
        } else {
            "归属待核对"
        };
        let planned = match self
            .state(actions)
            .and_then(|state| state.planned_date.as_deref())
        {
            Some(date) if !status.open() => format!(" · 原安排 {date}"),
            Some(date) if date == today => " · 今天处理".to_owned(),
            Some(date) if date > today => format!(" · 安排 {date}"),
            Some(date) => format!(" · 原安排 {date}"),
            None => String::new(),
        };
        let deadline = match self.deadline() {
            Some(date) if !status.open() => format!(" · 原截止 {date}"),
            Some(date) if date < today && !self.submitted(actions) => format!(" · 已过期 {date}"),
            Some(date) => format!(" · 截止 {date}"),
            None => " · 截止待核对".into(),
        };
        format!(
            "{}{ownership}{planned}{deadline}",
            if self.tracking_missing {
                "沿用上次，来源待复核 · "
            } else {
                ""
            }
        )
    }

    pub fn detail(&self, actions: &Actions, today: &str) -> String {
        let mut text = format!(
            "{}\r\n{}\r\n",
            self.task.title,
            self.summary(actions, today)
        );
        if self.tracking_missing {
            text.push_str(
                "沿用上次，来源待复核：本轮没有重新核实这条事项，原期限与要求仅供继续核对。\r\n",
            );
        }
        if !self.project.is_empty() {
            text.push_str(&format!("项目：{}\r\n", self.project));
        }
        text.push_str("下一步：");
        let next_step = self.personal["next_step"]
            .as_str()
            .unwrap_or(&self.next_step);
        text.push_str(if next_step.trim().is_empty() {
            "待核对原话"
        } else {
            next_step
        });
        if self.personal["deadline_source"] == "manual" {
            text.push_str(&format!(
                "\r\n本人补充的期限：{} {}（与原消息分列）",
                self.deadline().unwrap_or("待定"),
                self.personal["time"].as_str().unwrap_or("")
            ));
        }
        for wait in self.personal["waiting_for"]
            .as_array()
            .into_iter()
            .flatten()
        {
            text.push_str(&format!(
                "\r\n待收：{} · {} {}",
                wait["person"].as_str().unwrap_or("待确认"),
                wait["material"].as_str().unwrap_or("待确认"),
                wait["date"].as_str().unwrap_or("")
            ));
        }
        text.push_str("\r\n要求：\r\n");
        if self.requirements.is_empty() {
            text.push_str("待核对原话\r\n");
        } else {
            for requirement in &self.requirements {
                text.push_str(&format!("• {requirement}\r\n"));
            }
        }
        text.push_str(&format!("来源：{}\r\n", self.task.group));
        if let Some(sent_at) = &self.task.sent_at {
            text.push_str(&format!("通知时间：{sent_at}\r\n"));
        }
        if let Some(source) = self
            .task
            .source
            .as_deref()
            .filter(|source| !source.trim().is_empty())
        {
            text.push_str(&format!("来源摘录：{source}\r\n"));
        }
        if let Some(date) = &self.task.date {
            text.push_str(&format!(
                "截止：{date} {}\r\n",
                self.task.time.as_deref().unwrap_or("时间待核对")
            ));
        }
        if let Some(planned) = self
            .state(actions)
            .and_then(|state| state.planned_date.as_deref())
        {
            text.push_str(&format!("人工安排：{planned}\r\n"));
        }
        if !self.owned(actions) && self.visible(actions) {
            text.push_str("归属尚待核对；确认我负责后，可安排动手日期或记录提交。\r\n");
        }
        if !self.material_clues.is_empty() {
            text.push_str("\r\n新增材料与参考线索（来源原话）：\r\n");
            for clue in &self.material_clues {
                text.push_str(&format!("• {clue}\r\n"));
            }
        }
        if !self.collection_deadlines.is_empty() {
            text.push_str("\r\n组员材料收集期限（与最终交付期限分别核对）：\r\n");
            for due in &self.collection_deadlines {
                text.push_str(&format!(
                    "• {} · {} {}\r\n  原话：{}\r\n  消息标识：{}\r\n",
                    due.role,
                    due.date.as_deref().unwrap_or("日期待核对"),
                    due.time.as_deref().unwrap_or("时间待核对"),
                    due.source,
                    due.message_id
                ));
            }
        }
        if !self.work_notes.is_empty() {
            text.push_str("\r\n群内进展与计划摘录（保留发言人，不等同于我的成果）：\r\n");
            for note in &self.work_notes {
                text.push_str(&format!(
                    "[{} · {} · {}]\r\n{}\r\n消息标识：{}\r\n",
                    note.group, note.sent_at, note.sender, note.text, note.message_id
                ));
            }
            text.push_str("工作底稿可继续人工编辑，打开已有底稿不会覆盖原有内容。\r\n");
        }
        text.push_str("查看原文可核对通知、要求和来源。已提交仅记录人工状态，不代为提交材料。");
        text
    }
}

pub(super) fn project_rows(tasks: &[ProjectTask], actions: &Actions, today: &str) -> Vec<Row> {
    let mut rows: Vec<_> = tasks
        .iter()
        .enumerate()
        .filter(|(_, task)| task.visible(actions))
        .collect();
    rows.sort_by_key(|(_, task)| {
        priority(
            task.status(actions),
            task.state(actions).and_then(|a| a.planned_date.as_deref()),
            task.deadline(),
            today,
        )
    });
    rows.into_iter()
        .map(|(index, _)| Row::Project(index))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_periods_keep_their_boundaries_category_and_actual_clocks() {
        // Same schema as Merge-AgendaEvents, plus a pre-range date-only event.
        let events: Vec<Task> = serde_json::from_value(serde_json::json!([
            {"title":"班会","category":"安排","date":"2026-12-29","time":"18:30",
                "end_date":"2026-12-29","end_time":"20:00","group":"测试通知群"},
            {"title":"安全培训","date":"2026-12-30","time":"09:00",
                "end_date":"2027-01-02","end_time":"11:20"},
            {"title":"自愿活动","category":"自愿","date":"2026-12-30","time":null,
                "end_date":"2027-01-02","end_time":null},
            {"title":"安全培训","date":"2026-12-28","time":"15:00",
                "end_date":"2027-01-03","end_time":null},
            {"title":"答辩","date":"2026-12-30"},
            {"title":"待确认的比赛","date":"2026-12-30","end_date":"2027-01-02","category":"待确认"}
        ]))
        .unwrap();
        assert_eq!(events[0].timing(), "12/29 18:30–20:00 · 通知群");
        assert_eq!(events[0].stacked_range(108).unwrap().1, "18:30–20:00");
        assert_eq!(events[1].timing(), "2026/12/30 09:00–2027/01/02 11:20");
        assert_eq!(
            events[1].stacked_range(225).unwrap().1,
            "2027/01/02 11:20 止"
        );
        assert_eq!(events[1].stacked_range(108).unwrap().1, "01/02 11:20 止");
        assert_eq!(events[2].timing(), "2026/12/30–2027/01/02");
        assert_eq!(events[3].timing(), "2026/12/28 15:00–2027/01/03");
        assert_eq!(events[4].timing(), "12/30 时间待定");
        let day = |d| event_rows(&events, 1, "2026-12-29", Some(d));
        assert_eq!(day("2026-12-29"), [Row::Event(0), Row::Event(3)]);
        assert_eq!(
            day("2026-12-30"),
            [Row::Event(1), Row::Event(3), Row::Event(4)]
        );
        for d in ["2026-12-31", "2027-01-01", "2027-01-02"] {
            assert_eq!(day(d), [Row::Event(1), Row::Event(3)]);
        }
        assert_eq!(day("2027-01-03"), [Row::Event(3)]);
        assert!(day("2027-01-04").is_empty());
        assert_eq!(
            event_rows(&events, 1, "2027-01-02", None),
            [Row::Event(1), Row::Event(3)]
        );
        assert_eq!(event_rows(&events, 2, "2027-01-02", None), [Row::Event(5)]);
        assert_eq!(event_rows(&events, 3, "2027-01-02", None), [Row::Event(2)]);
        for tab in 1..=3 {
            assert!(event_rows(&events, tab, "2027-01-04", None).is_empty());
        }
    }

    #[test]
    fn an_exam_can_close_at_midnight_without_taking_up_the_next_day() {
        let event: Task = serde_json::from_value(serde_json::json!({
            "title":"线上考试","category":"安排","date":"2027-01-05","time":"14:00",
            "end_date":"2027-01-05","end_time":"24:00","conditions":["答题限时 60 分钟"]
        })).unwrap();
        assert_eq!(event.timing(), "01/05 14:00–24:00");
        let day = Period::from_event(&event).unwrap();
        assert!(day.includes("2027-01-05") && !day.includes("2027-01-06"));
    }

    #[test]
    fn invalid_ranges_require_review_instead_of_expanding_the_calendar() {
        for (start, time, end, until) in [
            ("2026-05-01", "09:00", "2026-04-30", "15:00"),
            ("2026-02-27", "08:00", "2026-02-29", "12:00"),
            ("2026-02-30", "08:00", "2026-03-01", "12:00"),
            ("2026-05-01", "19:00", "2026-05-01", "18:59"),
            ("2026-05-01", "09:00", "2026-05-02", "24:01"),
            ("2026-05-01", "24:00", "2026-05-02", "01:00"),
            ("2026-05-01", "09:00", "2026-05-02", "10:60"),
        ] {
            let rows: Vec<Task> = serde_json::from_value(serde_json::json!([{
                "title":"活动","date":start,"time":time,"end_date":end,"end_time":until
            }]))
            .unwrap();
            assert!(event_rows(&rows, 1, "2026-01-01", None).is_empty());
            assert_eq!(event_rows(&rows, 2, "2026-01-01", None), [Row::Event(0)]);
            assert_eq!(rows[0].timing(), "起止待核对");
        }
    }

    fn task(id: &str, ownership: &str, status: &str, date: &str) -> ProjectTask {
        serde_json::from_value(serde_json::json!({
            "id":id, "title":"准备提交材料", "group":"项目群", "category":"任务",
            "date":date, "ownership":ownership, "evidence_status":status,
            "next_step":"补齐签字页", "requirements":["所有成员签字", "提交PDF"],
            "project":"参赛项目", "sent_at":"2026-11-30 09:00"
        }))
        .unwrap()
    }

    #[test]
    fn overdue_remains_open_and_unknown_ownership_is_never_mine() {
        let tasks = [
            task("review", "review", "open", "2026-11-01"),
            task("old", "mine", "open", "2026-11-02"),
            task("submitted", "mine", "submitted", "2026-12-03"),
            task("cancelled", "mine", "cancelled", "2026-12-03"),
            task("unknown", "", "open", "2026-12-03"),
        ];
        assert_eq!(
            project_rows(&tasks, &Actions::new(), "2026-12-02"),
            [Row::Project(1), Row::Project(0), Row::Project(4)]
        );
        assert!(
            tasks[1]
                .summary(&Actions::new(), "2026-12-02")
                .contains("已过期")
        );
        assert!(!tasks[4].mine());
    }

    #[test]
    fn overlay_survives_new_agenda_and_today_changes_priority_without_changing_deadline() {
        let tasks = [
            task("overdue", "mine", "open", "2026-11-30"),
            task("today", "mine", "open", "2026-12-10"),
            task("done", "mine", "open", "2026-12-03"),
        ];
        let actions: Actions = serde_json::from_str(
            r#"{
            "today":{"planned_date":"2026-12-02","submitted":false},
            "done":{"submitted":true}}
        "#,
        )
        .unwrap();
        assert_eq!(
            project_rows(&tasks, &actions, "2026-12-02"),
            [Row::Project(1), Row::Project(0)]
        );
        assert_eq!(tasks[1].task.date.as_deref(), Some("2026-12-10"));
        assert_eq!(
            project_rows(&tasks, &actions, "2026-12-03"),
            [Row::Project(0), Row::Project(1)]
        );
    }

    #[test]
    fn selected_detail_contains_all_requirements_next_step_and_source() {
        let task = task("task", "mine", "open", "2026-12-10");
        let detail = task.detail(&Actions::new(), "2026-12-02");
        for text in [
            "准备提交材料",
            "补齐签字页",
            "所有成员签字",
            "提交PDF",
            "项目群",
            "2026-11-30 09:00",
            "2026-12-10",
        ] {
            assert!(detail.contains(text), "missing {text}");
        }
    }

    #[test]
    fn explicit_claim_overrides_review_without_rewriting_source_ownership() {
        let task = task("review", "review", "open", "2026-12-10");
        let actions: Actions = serde_json::from_str(r#"{"review":{"claimed":true}}"#).unwrap();
        assert!(!task.mine());
        assert!(task.owned(&actions));
        assert!(!task.summary(&actions, "2026-12-02").contains("归属待核对"));
    }

    #[test]
    fn material_strings_collection_deadlines_and_attributed_work_notes_are_visible() {
        let task:ProjectTask=serde_json::from_value(serde_json::json!({"id":"notes","title":"周报","material_clues":"签字模板已更新",
            "collection_deadlines":[{"role":"收集组员材料","date":"2026-12-02","time":null,"source":"今晚先发给我","message_id":"collect-1"}],
            "work_notes":[{"sender":"组员甲","group":"项目群","sent_at":"12-02 10:00","text":"接口已完成联调","message_id":"progress-1"}]})).unwrap();
        let detail = task.detail(&Actions::new(), "2026-12-02");
        for expected in [
            "签字模板已更新",
            "收集组员材料",
            "今晚先发给我",
            "2026-12-02",
            "组员甲",
            "接口已完成联调",
            "不等同于我的成果",
            "progress-1",
        ] {
            assert!(detail.contains(expected), "missing {expected}");
        }
        let old:ProjectTask=serde_json::from_str(r#"{"title":"旧事项","material_clues":["材料一","材料二"],"work_notes":null,"collection_deadlines":null}"#).unwrap();
        assert_eq!(old.material_clues, ["材料一", "材料二"]);
    }

    #[test]
    fn cancelled_history_does_not_instruct_today_or_claim_an_active_overdue_task() {
        let task = task("cancelled", "review", "cancelled", "2026-11-30");
        let actions: Actions =
            serde_json::from_str(r#"{"cancelled":{"planned_date":"2026-12-02"}}"#).unwrap();
        let detail = task.detail(&actions, "2026-12-02");
        assert!(detail.contains("已取消"));
        assert!(detail.contains("原截止"));
        for misleading in ["今天处理", "已过期", "确认我负责后"] {
            assert!(!detail.contains(misleading), "{misleading}");
        }
    }
}
