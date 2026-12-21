//! Commands here operate on one displayed task and one revision of both local files.
use super::*;
use crate::core::agenda_state::Status;
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::POINT;

pub(super) const MENU: u16 = 138;
pub(super) const SAVE: u16 = 139;
pub(super) const CANCEL: u16 = 140;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Target {
    pub id: String,
    pub agenda_hash: String,
    pub actions_hash: String,
}

pub(super) struct Editor {
    pub target: Target,
    pub action: &'static str,
}

#[derive(Deserialize)]
pub(super) struct Receipt {
    pub task_id: String,
    pub action: String,
    pub personal: serde_json::Value,
}

pub(super) fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

impl Target {
    fn run(
        &self,
        dir: &Path,
        action: &str,
        date: Option<&str>,
        time: Option<&str>,
    ) -> Result<Receipt, String> {
        let mut command = export_io::script("project-task-action.ps1");
        command
            .args([
                "-TaskId",
                &self.id,
                "-Action",
                action,
                "-ExpectedTaskHash",
                &self.agenda_hash,
                "-ExpectedActionsHash",
                &self.actions_hash,
                "-PassThru",
            ])
            .arg("-AgendaDirectory")
            .arg(dir);
        if let Some(date) = date {
            command.args(["-Date", date]);
        }
        if let Some(time) = time {
            command.args(["-Time", time]);
        }
        let result: Receipt = export_io::run_json(&mut command, "处理待办").map_err(|e| {
            if e.contains("E_PROJECT_STALE") || e.contains("E_PROJECT_CHANGED") {
                "日程已更新，未执行。请重新选择事项。".to_owned()
            } else if e.contains("E_PROJECT_DATE") {
                "请选晚于今天和原安排的日期".to_owned()
            } else if e.contains("E_PROJECT_OWNER") {
                "请先确认是否由你负责".to_owned()
            } else if action == "work" {
                "无法打开底稿，请检查项目状态".to_owned()
            } else {
                "未确认保存结果，请刷新核对".to_owned()
            }
        })?;
        if result.task_id != self.id || result.action != action {
            return Err("待办回执不符，请刷新核对".into());
        }
        let p = &result.personal;
        let valid = match action {
            "plan" | "defer" => p["planned_date"].as_str() == date,
            "today" | "tomorrow" => p["planned_date"].is_string(),
            "deadline" => {
                p["deadline_source"] == "manual"
                    && p["date"].as_str() == date
                    && p["time"].as_str() == time
            }
            "clear-deadline" => p["deadline_source"] != "manual",
            "submit" => p["status"] == "submitted",
            "complete" => p["status"] == "completed",
            "cancel" => p["status"] == "cancelled",
            "reopen" => p["status"] == "open",
            "claim" => p["ownership"] == "mine",
            "work" => true,
            _ => false,
        };
        valid
            .then_some(result)
            .ok_or_else(|| "实际状态已变化，请核对事项".into())
    }
}

impl Receipt {
    pub fn caption(&self) -> String {
        let p = &self.personal;
        match self.action.as_str() {
            "claim" if p["needs_review"] == true => "已认领，来源仍需核对".into(),
            "claim" => "已确认由我负责".into(),
            "today" | "tomorrow" | "plan" | "defer" => format!(
                "动手日 {} · 期限未改",
                p["planned_date"].as_str().unwrap_or_default()
            ),
            "deadline" => format!(
                "个人截止 {} {}",
                p["date"].as_str().unwrap_or_default(),
                p["time"].as_str().unwrap_or_default()
            ),
            "clear-deadline" => "已恢复消息中的期限".into(),
            "submit" => "已记录提交，未代发".into(),
            "complete" => "已完成，见处理记录".into(),
            "cancel" => "已取消，见处理记录".into(),
            "reopen" => "已重开，见我的待办".into(),
            "work" => "已打开工作底稿，可继续编辑".into(),
            _ => "请核对当前状态".into(),
        }
    }
}

fn options(task: &ProjectTask, actions: &Actions) -> Vec<(&'static str, &'static str)> {
    let state = task.status(actions);
    if state == Status::Review {
        return vec![("claim", "确认我负责")];
    }
    let mut entries = vec![];
    if state == Status::Mine {
        entries.extend([
            ("plan", "指定动手日…"),
            ("defer", "延后处理…"),
            ("deadline", "设置个人截止…"),
        ]);
        if task.personal["deadline_source"] == "manual" {
            entries.push(("clear-deadline", "恢复消息中的期限"));
        }
        entries.extend([("complete", "标记完成"), ("cancel", "取消这项待办")]);
    } else if task.personal["ownership"] == "mine" || task.owned(actions) {
        entries.push(("reopen", "重开待办"));
        if state == Status::Submitted {
            entries.push(("complete", "标记完成"));
        }
    } else {
        entries.push(("claim", "确认我负责"));
    }
    entries
}

impl Sidebar {
    pub(super) fn task_target(&self) -> Option<Target> {
        if self.tab != 0
            || self.page != Page::Agenda
            || self.panel_state != PanelState::Open
            || !self.actions_readable
            || self.task_result.is_some()
        {
            return None;
        }
        let id = self
            .selected_project_task()?
            .task
            .id
            .as_ref()
            .filter(|id| !id.is_empty())?;
        if self
            .agenda
            .project_tasks
            .iter()
            .filter(|task| task.task.id.as_ref() == Some(id))
            .count()
            != 1
        {
            return None;
        }
        Some(Target {
            id: id.clone(),
            agenda_hash: self.agenda_hash.clone()?,
            actions_hash: self.actions_hash.clone(),
        })
    }

    pub(super) fn choose_action(&mut self, target: Target, action: &'static str) {
        if self.task_target().as_ref() != Some(&target) {
            self.stale_action();
            return;
        }
        if !matches!(action, "plan" | "defer" | "deadline") {
            self.start_action(target, action, None, None);
            return;
        }
        let Some(task) = self
            .selected_project_task()
            .filter(|t| t.status(&self.actions) == Status::Mine)
        else {
            return;
        };
        let planned = task
            .state(&self.actions)
            .and_then(|s| s.planned_date.as_deref())
            .unwrap_or(&self.today);
        let initial = match action {
            "deadline" => task.deadline().unwrap_or(&self.today).to_string(),
            "defer" => calendar::shift(planned.max(self.today.as_str()), 1)
                .unwrap_or_else(|| self.today.clone()),
            _ => planned.to_string(),
        };
        if !calendar::set_day(self.ui.date, &initial) {
            set_text(self.ui.status, "无法读取日期，请重新核对");
            return;
        }
        let time = if task.personal.get("time").is_some() {
            task.personal["time"].as_str()
        } else {
            task.task.time.as_deref()
        };
        calendar::set_time(self.ui.time, time);
        set_text(
            self.ui.save,
            match action {
                "deadline" => "设截止",
                "defer" => "确认延后",
                _ => "设动手日",
            },
        );
        self.editor = Some(Editor { target, action });
        set_text(
            self.ui.status,
            match action {
                "deadline" => "北京时间 · 勾选可指定时分",
                "defer" => "晚于今天和原动手日",
                _ => "只改动手日，保留交付期限",
            },
        );
        self.layout();
        self.update_origin_availability();
    }

    pub(super) fn stale_action(&mut self) {
        self.editor = None;
        self.layout();
        self.update_origin_availability();
        set_text(self.ui.status, "事项已变化，请重新选择");
    }

    pub(super) fn confirm_date(&mut self) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        if self.task_target().as_ref() != Some(&editor.target) {
            self.stale_action();
            return;
        }
        let Ok(date) = calendar::read_day(self.ui.date) else {
            set_text(self.ui.status, "请选择日期");
            return;
        };
        if editor.action == "defer" {
            let planned = self
                .selected_project_task()
                .and_then(|t| t.state(&self.actions))
                .and_then(|s| s.planned_date.as_deref())
                .unwrap_or_default();
            if date.as_str() <= planned.max(self.today.as_str()) {
                set_text(self.ui.status, "请选择晚于今天和原安排的日期");
                return;
            }
        }
        let time = if editor.action == "deadline" {
            match calendar::read_time(self.ui.time) {
                Ok(t) => t,
                Err(e) => {
                    set_text(self.ui.status, &e);
                    return;
                }
            }
        } else {
            None
        };
        let Some(editor) = self.editor.take() else {
            return;
        };
        self.layout();
        self.start_action(editor.target, editor.action, Some(date), time);
    }

    pub(super) fn start_action(
        &mut self,
        target: Target,
        action: &'static str,
        date: Option<String>,
        time: Option<String>,
    ) {
        if self.task_target().as_ref() != Some(&target) || self.editor.is_some() {
            self.stale_action();
            return;
        }
        let Some(task) = self.selected_project_task() else {
            return;
        };
        let allowed = match action {
            "work" => task.status(&self.actions) != Status::Review,
            "today" | "tomorrow" | "submit" => task.status(&self.actions) == Status::Mine,
            _ => options(task, &self.actions)
                .iter()
                .any(|&(key, _)| key == action),
        };
        if !allowed {
            set_text(self.ui.status, "请先核对事项和负责人");
            return;
        }
        let dir = self.agenda_dir.clone();
        let (tx, rx) = mpsc::channel();
        if std::thread::Builder::new()
            .name("wechat-project-task".into())
            .spawn(move || {
                let _ = tx.send(target.run(&dir, action, date.as_deref(), time.as_deref()));
            })
            .is_err()
        {
            set_text(self.ui.status, "无法启动待办操作，请重试");
            return;
        }
        self.task_result = Some(rx);
        set_text(
            self.ui.status,
            if action == "work" {
                "正在打开工作底稿…"
            } else {
                "正在保存待办…"
            },
        );
        self.update_origin_availability();
    }
}

fn hit(list: HWND, screen: POINT) -> Option<usize> {
    let mut point = screen;
    unsafe {
        ScreenToClient(list, &mut point).ok().ok()?;
    }
    let pos = ((point.y as u16 as u32) << 16) | point.x as u16 as u32;
    let index = send(list, LB_ITEMFROMPOINT, 0, pos as isize).0;
    if index < 0 || index > 0xffff {
        return None;
    }
    let mut rect = RECT::default();
    if send(
        list,
        LB_GETITEMRECT,
        index as usize,
        &mut rect as *mut _ as isize,
    )
    .0 < 0
        || point.y < rect.top
        || point.y >= rect.bottom
    {
        return None;
    }
    Some(index as usize)
}

pub(super) fn failed() {
    APP.with(|s| {
        if let Ok(s) = s.try_borrow()
            && let Some(app) = s.as_ref()
        {
            set_text(app.ui.status, "无法打开操作菜单");
        }
    });
}

pub(super) fn show(window: HWND, context: Option<(HWND, LPARAM)>) -> windows::core::Result<()> {
    let Some((target, entries, point)) = APP.with(|state| {
        let mut state = state.try_borrow_mut().ok()?;
        let app = state.as_mut()?;
        if app.editor.is_some() || app.tab != 0 || app.page != Page::Agenda {
            return None;
        }
        let mut rect = RECT::default();
        unsafe {
            GetWindowRect(app.ui.menu, &mut rect).ok()?;
        }
        let mut point = POINT {
            x: rect.left,
            y: rect.bottom,
        };
        if let Some((list, pos)) = context {
            if list != app.ui.list {
                return None;
            }
            if pos.0 != -1 {
                point = POINT {
                    x: pos.0 as i16 as i32,
                    y: (pos.0 >> 16) as i16 as i32,
                };
                let row = hit(list, point)?;
                app.rows.get(row)?;
                send(list, LB_SETCURSEL, row, 0);
                app.update_origin_availability();
            }
        }
        let target = app.task_target()?;
        Some((
            target,
            options(app.selected_project_task()?, &app.actions),
            point,
        ))
    }) else {
        return Ok(());
    };
    unsafe {
        let menu = CreatePopupMenu()?;
        let selected = (|| -> windows::core::Result<i32> {
            for (i, (_, label)) in entries.iter().enumerate() {
                let caption = wide(label);
                AppendMenuW(menu, MF_STRING, i + 1, PCWSTR(caption.as_ptr()))?;
            }
            Ok(TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY,
                point.x,
                point.y,
                Some(0),
                window,
                None,
            )
            .0)
        })();
        let _ = DestroyMenu(menu);
        if let Some(&(action, _)) = entries.get(selected?.wrapping_sub(1) as usize) {
            APP.with(|state| {
                if let Ok(mut state) = state.try_borrow_mut()
                    && let Some(app) = state.as_mut()
                {
                    app.choose_action(target, action);
                }
            });
        }
    }
    Ok(())
}
