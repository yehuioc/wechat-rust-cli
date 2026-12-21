use super::{CREATE_NO_WINDOW, project};
use crate::domain::{Conversation, ConversationKind};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, os::windows::process::CommandExt, process::Command};

pub(super) fn null_default<'de, D: serde::Deserializer<'de>, T: Deserialize<'de> + Default>(
    d: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Clone, Default, Deserialize)]
pub(super) struct Project {
    pub name: String,
    #[serde(default, deserialize_with = "null_default")]
    pub enabled: bool,
    #[serde(default)]
    pub account: String,
    #[serde(default)]
    pub targets: Vec<Target>,
}

#[derive(Clone, Deserialize)]
pub(super) struct Target {
    pub chat: String,
    #[serde(default)]
    pub configured_name: String,
    #[serde(default)]
    pub kind: String,
}

#[derive(Clone, Default, Deserialize)]
pub(super) struct Snapshot {
    pub project: String,
    #[serde(default, deserialize_with = "null_default")]
    pub updated: String,
    #[serde(default, deserialize_with = "null_default")]
    pub enabled: bool,
    #[serde(default, deserialize_with = "null_default")]
    pub changes: Vec<Change>,
    #[serde(default)]
    pub summary: Option<Summary>,
    #[serde(default, deserialize_with = "null_default")]
    pub refresh_state: String,
    #[serde(default)]
    pub changes_current: Option<bool>,
    #[serde(default)]
    pub baseline: Option<bool>,
    #[serde(default)]
    pub error: Option<serde_json::Value>,
}

#[derive(Clone, Default, Deserialize)]
pub(super) struct Summary {
    #[serde(default, deserialize_with = "null_default")]
    pub open: usize,
    #[serde(default, deserialize_with = "null_default")]
    pub mine: usize,
    #[serde(default, deserialize_with = "null_default")]
    pub review: usize,
    #[serde(default, deserialize_with = "null_default")]
    pub submitted: usize,
    #[serde(default, deserialize_with = "null_default")]
    pub cancelled: usize,
}

#[derive(Clone, Deserialize)]
pub(super) struct Change {
    #[serde(default, deserialize_with = "null_default")]
    pub kind: String,
    #[serde(default, deserialize_with = "null_default")]
    pub label: String,
    #[serde(default, deserialize_with = "null_default")]
    pub task_id: String,
    #[serde(default, deserialize_with = "null_default")]
    pub title: String,
    #[serde(default, deserialize_with = "null_default")]
    pub detail: String,
}

impl Change {
    pub fn label(&self) -> &str {
        if !self.label.is_empty() {
            return &self.label;
        }
        match self.kind.as_str() {
            "new" | "added" => "新增",
            "changed" | "updated" | "modified" => "变更",
            "cancelled" | "canceled" => "取消",
            "submitted" => "已交",
            _ => "变更",
        }
    }
}

impl Snapshot {
    pub fn current_changes(&self) -> bool {
        self.changes_current == Some(true)
            && !matches!(
                self.refresh_state.as_str(),
                "failed" | "paused" | "retained"
            )
    }
    pub fn changes_caption(&self) -> &str {
        if self.refresh_state == "failed" {
            "本轮更新失败；没有可用的本轮变更"
        } else if self.refresh_state == "paused" {
            "项目已暂停；保留上次取样"
        } else if self.baseline == Some(true) {
            "首次建立基线，后续同步将对照变更"
        } else if self.refresh_state == "retained" || self.changes_current == Some(false) {
            "本轮未更新；保留上次取样"
        } else if self.current_changes() {
            "本轮没有记录到变更"
        } else {
            "此取样未标明变更时效，可查看当前安排"
        }
    }

    pub fn glance(&self) -> String {
        let stamp = self.updated.get(5..16).unwrap_or("").replace('T', " ");
        let last = if stamp.is_empty() {
            "尚无取样".to_owned()
        } else {
            format!("上次 {stamp}")
        };
        match self.refresh_state.as_str() {
            "failed" => return format!("本轮更新失败\r\n{last}"),
            "paused" => return format!("已暂停跟踪\r\n{last}"),
            "retained" => return format!("等待下次更新\r\n{last}"),
            _ => {}
        }
        let state = match self.refresh_state.as_str() {
            "archive" => "归档取样",
            "updated" => "更新",
            _ => "取样",
        };
        let time = if stamp.is_empty() {
            "取样时间未知".into()
        } else {
            format!("{stamp} {state}")
        };
        let Some(count) = &self.summary else {
            return time;
        };
        let mut counts = Vec::new();
        for (label, n) in [
            ("我的", count.mine),
            ("待核对", count.review),
            ("已交", count.submitted),
            ("取消", count.cancelled),
        ] {
            if n > 0 {
                counts.push(format!("{label} {n}"));
            }
        }
        if counts.is_empty() {
            counts.push(format!("未结 {}", count.open));
        }
        format!("{time}\r\n{}", counts.join(" · "))
    }

    pub fn caption(&self) -> String {
        let time = if self.updated.is_empty() {
            "取样时间未知".into()
        } else {
            self.updated
                .get(..16)
                .unwrap_or(&self.updated)
                .replace('T', " ")
        };
        let state = match self.refresh_state.as_str() {
            "failed" => "本轮更新失败，显示上次结果",
            "paused" => "已暂停，保留上次结果",
            "retained" => "本轮未更新，保留上次结果",
            "archive" => "已有归档取样",
            "updated" => "已更新",
            _ if self.enabled => "跟踪中，更新范围以回执为准",
            _ => "历史取样",
        };
        let error = self
            .error
            .as_ref()
            .filter(|e| !e.is_null())
            .map(|e| {
                format!(
                    " · {}",
                    e.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| e.to_string())
                )
            })
            .unwrap_or_default();
        let summary = self
            .summary
            .as_ref()
            .map(|s| {
                format!(
                    "未结 {}（我的 {} / 待核对 {}） · 已交 {} · 取消 {}",
                    s.open, s.mine, s.review, s.submitted, s.cancelled
                )
            })
            .unwrap_or_else(|| "尚无可用统计".into());
        format!("取样 {time} · {state} · {summary}{error}")
    }
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub(super) struct SaveInput {
    pub name: String,
    pub account: String,
    pub chat_ids: Vec<String>,
}

pub(super) fn trackable(chat: &Conversation) -> bool {
    chat.identity_verified
        && matches!(
            chat.kind,
            ConversationKind::Friend | ConversationKind::Group
        )
}

pub(super) fn save_input(
    name: &str,
    account: &str,
    selected: &BTreeSet<String>,
    chats: &[Conversation],
) -> Result<SaveInput, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("请填写项目名称".into());
    }
    if account.is_empty() || selected.is_empty() {
        return Err("请选择一个账号及至少一个会话".into());
    }
    if selected.iter().any(|id| {
        !chats
            .iter()
            .any(|chat| trackable(chat) && chat.account_id == account && &chat.id == id)
    }) {
        return Err("部分会话不在当前已核实名单，请重新选择；未保存".into());
    }
    Ok(SaveInput {
        name: name.into(),
        account: account.into(),
        chat_ids: selected.iter().cloned().collect(),
    })
}

fn tracking(
    action: &str,
    name: Option<&str>,
    input: Option<&SaveInput>,
) -> Result<serde_json::Value, String> {
    let mut command = Command::new("pwsh.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(project().join("scripts/project-tracking.ps1"))
        .args(["-Action", action]);
    if let Some(name) = name {
        command.args(["-Name", name]);
    }
    if let Some(input) = input {
        command
            .arg("-InputJson")
            .arg(serde_json::to_string(input).map_err(|e| e.to_string())?);
    }
    let output = command
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|_| "无法启动项目配置脚本".to_owned())?;
    if !output.status.success() {
        return Err("项目配置操作失败，未确认保存结果；请刷新后核对".into());
    }
    serde_json::from_slice(&output.stdout).map_err(|_| "无法读取项目配置结果，请重试".into())
}

pub(super) fn list() -> Result<Vec<Project>, String> {
    #[derive(Deserialize)]
    struct List {
        projects: Vec<Project>,
    }
    serde_json::from_value::<List>(tracking("list", None, None)?)
        .map(|list| list.projects)
        .map_err(|_| "项目名单格式不可读".into())
}

pub(super) fn save(input: &SaveInput) -> Result<Vec<Project>, String> {
    tracking("save", None, Some(input))?;
    let projects = list()?;
    let saved = projects
        .iter()
        .find(|p| p.name == input.name && p.account == input.account);
    if !saved.is_some_and(|p| {
        p.targets.iter().map(|t| &t.chat).collect::<BTreeSet<_>>()
            == input.chat_ids.iter().collect()
    }) {
        return Err("未能读回相同的项目配置，请刷新后核对".into());
    }
    Ok(projects)
}

pub(super) fn toggle(name: &str, enabled: bool) -> Result<Vec<Project>, String> {
    tracking(if enabled { "resume" } else { "pause" }, Some(name), None)?;
    let projects = list()?;
    if !projects
        .iter()
        .any(|p| p.name == name && p.enabled == enabled)
    {
        return Err("未能读回项目启停结果，请刷新后核对".into());
    }
    Ok(projects)
}

pub(super) fn cached_chats() -> Result<Vec<Conversation>, String> {
    #[derive(Deserialize)]
    struct Entry {
        conversation: Conversation,
    }
    let executable = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.join("wechat-cli.exe")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| project().join("target/x86_64-pc-windows-msvc/release/wechat-cli.exe"));
    let output = Command::new(executable)
        .arg("--data-dir")
        .arg(project().join("data"))
        .args(["list", "--cached"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|_| "无法启动本机名单读取".to_owned())?;
    if !output.status.success() {
        return Err("缓存名单暂不可读，请稍后重试".into());
    }
    serde_json::from_slice::<Vec<Entry>>(&output.stdout)
        .map(|entries| {
            entries
                .into_iter()
                .map(|e| e.conversation)
                .filter(trackable)
                .collect()
        })
        .map_err(|_| "缓存名单格式不可读".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ConversationKind;
    #[test]
    fn only_verified_same_account_stable_ids_can_be_saved() {
        let chats = vec![
            Conversation {
                account_id: "a".into(),
                id: "g".into(),
                display_name: "同名".into(),
                kind: ConversationKind::Group,
                identity_verified: true,
            },
            Conversation {
                account_id: "a".into(),
                id: "p".into(),
                display_name: "同名".into(),
                kind: ConversationKind::Friend,
                identity_verified: true,
            },
            Conversation {
                account_id: "b".into(),
                id: "other".into(),
                display_name: "同名".into(),
                kind: ConversationKind::Friend,
                identity_verified: true,
            },
        ];
        let selected = ["g".to_owned(), "p".to_owned()].into();
        let input = save_input(" 测试项目 ", "a", &selected, &chats).unwrap();
        assert_eq!(input.name, "测试项目");
        assert_eq!(input.chat_ids, ["g", "p"]);
        assert!(save_input("项目", "b", &selected, &chats).is_err());
        assert!(save_input("项目", "a", &BTreeSet::new(), &chats).is_err());
        let mut unverified = chats.clone();
        unverified[0].identity_verified = false;
        assert!(save_input("项目", "a", &selected, &unverified).is_err());
    }
}
