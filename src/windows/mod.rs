//! Windows UIA evidence boundary. No window access occurs at module load or in `create`.
//! Observations below are deliberately not domain Conversations or Messages: accessible
//! names, AutomationId, HWND and runtime IDs do not establish persistent WeChat identity.

use crate::{adapter::WeChatAdapter, domain::*};
use serde::{Deserialize, Serialize};
use std::{marker::PhantomData, rc::Rc};

#[cfg(windows)]
mod enumeration;
#[cfg(windows)]
mod native;
#[cfg(windows)]
pub(crate) use native::filehelper_view;
pub mod sender;
pub mod process_lifetime;

/// Construction is inert. `report` is a real read-only inspection entry, and must
/// only be called when reading live windows has been explicitly authorized.
/// This is a preflight adapter, not an implementation of production collection/send.
pub fn create() -> Result<Box<dyn WeChatAdapter>> {
    Ok(Box::new(PreflightAdapter { target: None, _thread: PhantomData }))
}

/// An explicit diagnostic expectation, not an authenticated account binding.
#[derive(Clone)]
pub struct DoctorTarget {
    pub process_id: u32,
    pub creation_filetime: u64,
    pub expected_talker: String,
}
impl DoctorTarget {
    pub fn validate(&self) -> Result<()> {
        if self.process_id == 0 || self.creation_filetime == 0
            || self.expected_talker.is_empty() || self.expected_talker.len() > 512
            || self.expected_talker.chars().any(char::is_whitespace)
            || self.expected_talker.chars().any(char::is_control)
        {
            return Err(Diagnostic::new("WX_UIA_DOCTOR_TARGET_INVALID", "windows", "doctor_options",
                "指定实例或独立窗期望参数无效", "同时提供非零PID、创建FILETIME和非空原生talker；不使用昵称"));
        }
        Ok(())
    }
    fn expected_root_id(&self) -> String {
        format!("ChatSingleWindow{}", self.expected_talker)
    }
}

pub fn create_targeted(target: DoctorTarget) -> Result<Box<dyn WeChatAdapter>> {
    target.validate()?;
    Ok(Box::new(PreflightAdapter { target: Some(target), _thread: PhantomData }))
}

struct PreflightAdapter {
    target: Option<DoctorTarget>,
    _thread: PhantomData<Rc<()>>,
}
impl WeChatAdapter for PreflightAdapter {
    fn report(&mut self) -> Result<AdapterReport> {
        let inspection = match &self.target {
            Some(target) => inspect_targeted_read_only(target)?,
            None => inspect_read_only()?,
        };
        Ok(inspection.report())
    }
    fn list_conversations(
        &mut self,
        _cursor: Option<&str>,
        _limit: usize,
    ) -> Result<ConversationPage> {
        Err(operation_blocker(
            "list",
            "缺少可靠账号与好友/群身份，不能把可见名称变成持久会话列表",
        ))
    }
    fn read_messages(&mut self, request: &ReadRequest) -> Result<MessagePage> {
        Err(operation_blocker(
            "read",
            "缺少持久消息身份、无干扰分页和实际覆盖边界；未读取消息",
        )
        .for_conversation(&request.conversation.id))
    }
    fn fetch_media(&mut self, conversation: &Conversation, _media: &MediaRef) -> Result<MediaData> {
        // Intentionally do not parse/open locator paths from persisted or caller data.
        Err(operation_blocker(
            "media",
            "尚无与可靠消息绑定的后台图片字节来源；未打开 locator 或任何聊天文件",
        )
        .for_conversation(&conversation.id))
    }
    fn send(&mut self, request: &SendRequest) -> Result<SendResult> {
        // Caller-supplied identity_verified cannot establish a UI recipient binding.
        // No invocation, input write or send attempt occurs before this error.
        Err(operation_blocker(
            "send",
            "缺少可靠收件人绑定、人工输入隔离及实际发送回执；未尝试发送",
        )
        .for_conversation(&request.conversation.id))
    }
}

fn operation_blocker(stage: &str, reason: &str) -> Diagnostic {
    Diagnostic::new(
        "WX_UIA_OPERATION_UNAVAILABLE",
        "windows",
        stage,
        reason,
        "收发路线仍待主线程与用户决定；只读结构检查不能替代真实业务能力",
    )
}

fn contract_blocker() -> Diagnostic {
    Diagnostic::new(
        "WX_UIA_CONTRACT_UNSATISFIED",
        "windows",
        "capabilities",
        "当前适配器只提供只读结构检查；公开 UI 路线尚未提供可靠账号/会话/消息标识、无干扰完整历史和图片、后台发送及实际回执",
        "先查看 src/windows/README.md 的证据缺口；由主线程决定接入路线，联合测试另行授权后可运行只读能力检查",
    )
}

/// Static availability: safe to display without touching any account or window.
pub fn availability_report() -> AdapterReport {
    AdapterReport {
        adapter: "windows-uia-preflight".into(),
        account_id: None,
        client_version: None,
        lists: Capability::unavailable(
            "可检查已暴露列表结构，但尚无可靠账号与会话身份，不能返回领域会话列表",
        ),
        full_history: Capability::unavailable(
            "上游分页使用前台键鼠；未证明无干扰遍历、持久消息标识及实际历史边界",
        ),
        incremental: Capability::unavailable("可见控件差集没有跨重启消息身份或逐条覆盖保证"),
        images: Capability::unavailable("上游媒体另开预览并保存；未建立后台字节读取与消息绑定"),
        send: Capability::unavailable("尚未建立可靠收件人绑定、人工输入隔离和实际发送回执"),
        minimized: Capability::unverified(
            "本机限时实验已观察到最小化界面的控件；持续运行与收发能力尚未验证",
        ),
        concurrent_use: Capability::unavailable(
            "上游发送/分页/媒体操作会修改交互界面，尚无满足并用条件的实现",
        ),
        stable_identity: Capability::unavailable(
            "显示名、AutomationId、HWND、UI runtime ID 均不能作为已验证的微信业务标识",
        ),
        diagnostics: vec![contract_blocker()],
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    Main,
    DetachedChat,
    Login,
    /// UIA root not identified. Only bounded root classification is allowed.
    Unknown,
}

// These are UIA ClassName values, not Win32 GetClassNameW values.
pub(crate) const UIA_WINDOW_CLASSES: &[(&str, WindowKind)] = &[
    ("mmui::MainWindow", WindowKind::Main),
    ("mmui::ChatSingleWindow", WindowKind::DetachedChat),
    ("mmui::LoginWindow", WindowKind::Login),
];

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ListRole {
    Sessions,
    Messages,
    History,
    Other,
}

// Only these static labels are submitted to UIA equality conditions. Never read an
// arbitrary element name to classify it in the client process.
pub(crate) const LIST_LABELS: &[(&str, ListRole)] = &[
    ("会话", ListRole::Sessions),
    ("Chats", ListRole::Sessions),
    ("對話", ListRole::Sessions),
    ("消息", ListRole::Messages),
    ("Messages", ListRole::Messages),
    ("訊息", ListRole::Messages),
    ("聊天记录", ListRole::History),
    ("Chat History", ListRole::History),
    ("聊天記錄", ListRole::History),
];
pub(crate) const SEND_LABELS: &[&str] = &["发送(S)", "发送", "send", "Send", "傳送", "傳送(S)"];

/// Unknown is different from an absent pattern: access/lifecycle/provider failures
/// must not turn into a false assertion that the provider lacks a capability.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PatternAvailability {
    Present,
    Absent,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListObservation {
    pub role: ListRole,
    /// Observed instantiated descendants only; never a total/history boundary.
    pub realized_items: usize,
    pub items_with_automation_id: usize,
    pub item_container: PatternAvailability,
    pub scroll: PatternAvailability,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowObservation {
    pub kind: WindowKind,
    pub process_id: u32,
    pub client_version: Option<String>,
    pub minimized: bool,
    pub nodes_visited: usize,
    /// A traversal budget, error or lifecycle change makes the observation partial.
    pub traversal_finished: bool,
    pub lists: Vec<ListObservation>,
    /// All observed Edit controls, including unmatched search/other edits.
    pub edit_nodes: usize,
    /// All observed Button controls, including unmatched ordinary buttons.
    pub button_nodes: usize,
    /// Edit controls matching the fixed chat-input selector, not all edits.
    pub input_edits: usize,
    pub inputs_with_value_pattern: usize,
    pub inputs_with_unknown_value_pattern: usize,
    /// Button controls matching a fixed send label, not all buttons.
    pub send_buttons: usize,
    pub sends_with_invoke_pattern: usize,
    pub sends_with_unknown_invoke_pattern: usize,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiInspection {
    pub windows: Vec<WindowObservation>,
    pub diagnostics: Vec<Diagnostic>,
}

impl UiInspection {
    /// Structural inspection cannot promote business capabilities to supported.
    pub fn report(&self) -> AdapterReport {
        let mut report = availability_report();
        report.diagnostics.extend(self.diagnostics.iter().cloned());
        for window in &self.windows {
            report
                .diagnostics
                .extend(window.diagnostics.iter().cloned());
        }
        let versions: std::collections::BTreeSet<_> = self
            .windows
            .iter()
            .filter_map(|w| w.client_version.as_ref())
            .collect();
        if versions.len() == 1
            && self
                .windows
                .iter()
                .all(|window| window.client_version.is_some())
        {
            report.client_version = versions.first().map(|v| (*v).clone());
        }
        // Aggregate only anonymous structural evidence, with explicit scope. Counts
        // never assert that a pattern invocation or message delivery would succeed.
        for window in &self.windows {
            report.diagnostics.push(Diagnostic::new("WX_UIA_STRUCTURE_OBSERVED", "windows", "inspect_tree",
                format!("窗口={:?}；PID={}；最小化={}；节点={}；结构遍历结束={}；列表={:?}；Edit节点={}；Button节点={}；输入候选 Value 存在={}/{}、未知={}；发送候选 Invoke 存在={}/{}、未知={}。只读观察，不证明业务支持或历史边界",
                    window.kind, window.process_id, window.minimized, window.nodes_visited,
                    window.traversal_finished, window.lists, window.edit_nodes, window.button_nodes,
                    window.inputs_with_value_pattern,
                    window.input_edits, window.inputs_with_unknown_value_pattern,
                    window.sends_with_invoke_pattern, window.send_buttons, window.sends_with_unknown_invoke_pattern),
                "联合测试核对结构差异；不得据此开启采集或发送"));
        }
        report
    }
}

/// Future explicitly authorized joint test entry. Reads only window/control metadata,
/// not titles, message bodies, account IDs, edit contents, images or local chat files.
/// It never restores/activates a window, scrolls, realizes items, selects a chat,
/// writes an edit, uses the clipboard or sends input. Call on a dedicated MTA thread.
/// COM initialization and all UIA references are scoped to the calling thread.
pub fn inspect_read_only() -> Result<UiInspection> {
    #[cfg(windows)]
    {
        native::inspect()
    }
    #[cfg(not(windows))]
    {
        Err(Diagnostic::new(
            "WX_PLATFORM_UNSUPPORTED",
            "windows",
            "inspect",
            "只读 UI 检查仅支持 Windows",
            "在 Windows 联合测试时使用",
        ))
    }
}

fn inspect_targeted_read_only(target: &DoctorTarget) -> Result<UiInspection> {
    target.validate()?;
    #[cfg(windows)]
    { native::inspect_targeted(target) }
    #[cfg(not(windows))]
    { Err(Diagnostic::new("WX_PLATFORM_UNSUPPORTED", "windows", "inspect", "只读UI检查仅支持Windows", "在获准的Windows环境检查")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selectors_are_exact_and_never_derive_business_identity() {
        let window_kind = |name| {
            UIA_WINDOW_CLASSES
                .iter()
                .find(|(label, _)| *label == name)
                .map(|(_, kind)| *kind)
        };
        assert_eq!(window_kind("mmui::MainWindow"), Some(WindowKind::Main));
        assert_eq!(
            window_kind("mmui::ChatSingleWindow"),
            Some(WindowKind::DetachedChat)
        );
        assert_eq!(window_kind("mmui::MainWindowFake"), None);
        assert_eq!(window_kind("WeChatMainWndForPC"), None);
        let role = |name| {
            LIST_LABELS
                .iter()
                .find(|(label, _)| *label == name)
                .map(|(_, role)| *role)
                .unwrap_or(ListRole::Other)
        };
        assert_eq!(role("会话"), ListRole::Sessions);
        assert_eq!(role("訊息"), ListRole::Messages);
        assert_eq!(role("private group name"), ListRole::Other);
        assert_eq!(role("消息来自张三"), ListRole::Other);
        assert!(!SEND_LABELS.contains(&"发送给张三"));
        assert!(!SEND_LABELS.contains(&"Send to private contact"));
    }
}
