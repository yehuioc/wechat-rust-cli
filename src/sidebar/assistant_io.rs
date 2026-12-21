//! Commands used by the owner's sidebar page. No binding, scope changes, requests or sends.
use super::super::{CREATE_NO_WINDOW, origin::china_time, project};
use serde::Deserialize;
use std::{
    io::Read,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Status,
    Run,
    Pause,
    Resume,
    Stop,
}

impl Action {
    pub fn caption(self) -> &'static str {
        match self {
            Self::Status => "刷新",
            Self::Run => "启动",
            Self::Pause => "暂停",
            Self::Resume => "继续",
            Self::Stop => "停止",
        }
    }

    fn command(self) -> Command {
        let verb = match self {
            Self::Status => "status",
            Self::Run => "run",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Stop => "stop",
        };
        let root = project();
        let mut cmd =
            Command::new(root.join("target/x86_64-pc-windows-msvc/release/wechat-cli.exe"));
        cmd.current_dir(root)
            .creation_flags(CREATE_NO_WINDOW)
            .arg("--data-dir")
            .arg(root.join("data"))
            .args(["pickup", verb])
            .stdin(Stdio::null())
            .stdout(if self == Self::Status {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::null());
        cmd
    }

    // A short-lived CLI can block on the data store. Do not hold the sidebar's
    // control lock indefinitely. This watchdog never owns a pickup run process.
    fn request(self) -> Result<Vec<u8>, String> {
        if self == Self::Run || cfg!(test) {
            return Err("不可启动此控制命令。".into());
        }
        let mut child = self
            .command()
            .spawn()
            .map_err(|_| "无法启动项目内的微信 CLI，请检查正式构建。")?;
        let stdout = child.stdout.take();
        thread::scope(|scope| {
            let reader = stdout.map(|mut pipe| {
                scope.spawn(move || {
                    let mut content = Vec::new();
                    pipe.read_to_end(&mut content).map(|_| content)
                })
            });
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match child.try_wait() {
                    Ok(Some(status)) if status.success() => break,
                    Ok(Some(_)) => {
                        return Err(format!("{}失败，请刷新核对本机助手状态。", self.caption()));
                    }
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(25))
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(format!("{}超时，结果未知。请先刷新核对。", self.caption()));
                    }
                }
            }
            match reader {
                None => Ok(Vec::new()),
                Some(reader) => reader
                    .join()
                    .ok()
                    .and_then(Result::ok)
                    .ok_or_else(|| "助手状态读取中断，请刷新。".into()),
            }
        })
    }
}

#[derive(Deserialize)]
struct Scope {
    projects: Vec<String>,
    class_chats: usize,
    prepare: bool,
    edit: bool,
    chat_query: bool,
    #[serde(default)]
    class_query: bool,
    export: bool,
    #[serde(default)]
    sidebar: bool,
}

#[derive(Deserialize)]
struct Attempt {
    kind: AttemptKind,
}

#[derive(Deserialize)]
struct AttemptKind {
    r#type: String,
}

// Decode only fields needed by the page. The receipt may also contain attempt IDs and hashes.
#[derive(Deserialize)]
pub(super) struct Status {
    bound: bool,
    running: bool,
    paused: bool,
    paused_ready: bool,
    mobile_paused: Option<bool>,
    stop_requested: bool,
    last_poll_ms: Option<i64>,
    last_error: Option<String>,
    pending: u64,
    in_flight: bool,
    review_required: bool,
    review_started_ms: Option<i64>,
    local_state: Option<String>,
    last_outcome: Option<String>,
    last_attempt: Option<Attempt>,
    unknown_count: u64,
    roots: Vec<String>,
    agenda: Option<Scope>,
}

impl Status {
    pub fn primary_label(&self) -> &'static str {
        if !self.running {
            "启动"
        } else if self.paused {
            "继续"
        } else {
            "暂停"
        }
    }

    pub fn primary(&self) -> Option<Action> {
        if !self.running {
            return (self.bound && !self.roots.is_empty()).then_some(Action::Run);
        }
        if self.stop_requested {
            None
        } else if self.paused {
            (self.paused_ready && !self.in_flight).then_some(Action::Resume)
        } else {
            Some(Action::Pause)
        }
    }

    pub fn can_stop(&self) -> bool {
        self.running && !self.stop_requested
    }

    pub fn allows(&self, action: Action) -> bool {
        self.primary() == Some(action) || (action == Action::Stop && self.can_stop())
    }

    pub fn headline(&self) -> &'static str {
        if !self.bound {
            "尚未绑定"
        } else if !self.running {
            if self.paused {
                "未运行 · 暂停保留"
            } else {
                "已绑定 · 未运行"
            }
        } else if self.stop_requested {
            "正在停止"
        } else if self.paused {
            if self.paused_ready && !self.in_flight {
                "已确认暂停"
            } else {
                "暂停待确认"
            }
        } else if self.last_error.is_some() {
            "运行中 · 有异常"
        } else if self.mobile_paused == Some(true) {
            "运行中 · 手机已暂停"
        } else {
            "已绑定 · 运行中"
        }
    }

    pub fn refresh_after(&self) -> Duration {
        Duration::from_secs(
            if self.running && (self.stop_requested || (self.paused && !self.paused_ready)) {
                1
            } else if self.running {
                8
            } else {
                30
            },
        )
    }

    pub fn overview(&self, now: i64, since: Option<i64>) -> String {
        let mut lines = Vec::new();
        if !self.bound {
            lines.push("尚未绑定本人 ClawBot。本页不会发起扫码或绑定。".into());
        } else if self.roots.is_empty() {
            lines.push("尚未配置取件目录，暂不能启动。".into());
        } else {
            lines.push("本人 ClawBot 已绑定".into());
        }
        if !self.running && self.paused {
            lines.push("启动后仍会保持暂停，点「继续」才恢复处理。".into());
        } else if self.running && self.stop_requested {
            lines.push("已请求停止，等待后台退出。已接收的请求会保留。".into());
        } else if self.running && self.paused {
            lines.push(
                if self.paused_ready && !self.in_flight {
                    "电脑端已暂停接收新请求。点「继续」恢复后台处理。"
                } else {
                    "电脑端已请求暂停，正在等待后台确认并结束在途操作。"
                }
                .into(),
            );
        }
        if self.mobile_paused == Some(true) {
            let prefix = if self.running && !self.paused && !self.stop_requested {
                "手机指令已暂停，仍可接收控制消息。"
            } else {
                "手机指令也已暂停。请先恢复电脑端运行。"
            };
            lines.push(format!(
                "{prefix}仅能在手机 ClawBot 私聊发送「继续助手」恢复。暂停期间发来的业务请求不会补做。"
            ));
        } else if self.bound && self.mobile_paused.is_none() {
            lines.push("当前 CLI 未报告手机端暂停状态。".into());
        }
        if let Some(error) = &self.last_error {
            let code = if error.starts_with("E_")
                && error.len() <= 56
                && error
                    .bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            {
                error.as_str()
            } else {
                "未识别的错误"
            };
            lines.push(match code {
                "E_PICKUP_NETWORK" | "E_PICKUP_TIMEOUT" => {
                    format!("轮询失败 · {code}\r\n请检查网络。")
                }
                _ => format!("上次后台错误 · {code}"),
            });
        }
        // getupdates has a 42 s deadline. A 90 s window describes observed recency only.
        if let Some(time) = self
            .last_poll_ms
            .and_then(|v| china_time(v).map(|s| (v, s)))
        {
            let age = now.saturating_sub(time.0);
            let label = if age < 0 {
                "轮询时间异常，请核对电脑时钟"
            } else if self.running
                && !self.paused
                && !self.stop_requested
                && since.is_some_and(|s| time.0 < s)
            {
                "等待本次运行的首次成功轮询"
            } else if age <= 90_000 {
                "最近 90 秒内有成功轮询"
            } else {
                "超过 90 秒没有成功轮询"
            };
            lines.push(format!("{label}\r\n上次成功  {}", time.1));
        } else {
            lines.push("尚无成功轮询记录".into());
        }
        lines.push(format!("\r\n待处理  {} 条", self.pending));
        if self.review_required || self.local_state.as_deref() == Some("review") {
            lines.push("有本地任务待核查。请先核对实际结果，避免重复执行。".into());
            if let Some(time) = self.review_started_ms.and_then(china_time) {
                lines.push(format!("开始时间  {time}"));
            }
        } else if self.local_state.as_deref() == Some("prepared") {
            lines.push("本地结果已准备，回传仍待核实。".into());
        } else if self.local_state.as_deref() == Some("started") {
            lines.push("本地任务已开始，尚未确认完成。".into());
        }
        if self.in_flight {
            lines.push(
                if self.running {
                    "有投递尚在处理中。"
                } else {
                    "上次投递被中断，结果待核查。"
                }
                .into(),
            );
        } else if let Some(outcome) = self.last_outcome.as_deref() {
            // A submitted error notice does not mean the requested file was submitted.
            let item = match self.last_attempt.as_ref().map(|a| a.kind.r#type.as_str()) {
                Some("file_unavailable") => "上次附件不可用，只有提示文字",
                Some("upload_failed") => "上次附件上传失败，只有提示文字",
                Some("text") => "上次文字回复",
                Some("file") => "上次附件",
                _ => "上次投递",
            };
            let result = match outcome {
                "submitted" => "已提交，请在手机确认收件。",
                "rejected" => "被拒绝。",
                _ => "结果待核查，不会自动重发。",
            };
            lines.push(format!("{item}{result}"));
        }
        if self.unknown_count != 0 {
            lines.push(format!(
                "累计 {} 次投递结果未知，请核对手机记录。",
                self.unknown_count
            ));
        }
        lines.push(
            "\r\n退出侧栏不停止助手。点「停止」只停本人助手，不影响微信和早晚日程更新。".into(),
        );
        lines.join("\r\n")
    }

    pub fn scope(&self) -> String {
        let mut lines = vec![format!(
            "当前授权范围（只读）\r\n取件目录  {} 个",
            self.roots.len()
        )];
        lines.extend(self.roots.iter().map(|root| format!("· {root}")));
        let enabled = |on| if on { "开" } else { "关" };
        if let Some(scope) = &self.agenda {
            lines.push(format!(
                "\r\n班群日程  {} 个群\r\n项目查询  {} 个项目",
                scope.class_chats,
                scope.projects.len()
            ));
            lines.extend(scope.projects.iter().map(|name| format!("· {name}")));
            lines.push(format!("查询和启动电脑侧栏  {}", enabled(scope.sidebar)));
            if scope.class_chats != 0 {
                lines.push(format!("班群原话查询  {}", enabled(scope.class_query)));
            }
            lines.push(format!(
                "准备底稿  {}    修改任务  {}\r\n聊天查询  {}    导出聊天  {}",
                enabled(scope.prepare),
                enabled(scope.edit),
                enabled(scope.chat_query),
                enabled(scope.export)
            ));
        } else {
            lines.push("日程、项目、聊天查询与导出均未授权。".into());
        }
        lines.push(
            if self.agenda.as_ref().is_some_and(|scope| scope.chat_query || scope.class_query) {
                "模型总结需要各会话单独授权同一本机模型，本页无法确认模型配置及可用性。"
            } else {
                "未授权聊天查询，助手不能总结聊天。"
            }
            .into(),
        );
        lines.push("\r\n手机 ClawBot 私聊例句".into());
        if self.mobile_paused.is_some() && self.bound {
            lines.push("「帮助」「查进度」「暂停助手」「继续助手」".into());
        }
        if !self.roots.is_empty() {
            lines.push("「把小李讲图形原理的文稿发给我」".into());
        }
        if let Some(scope) = &self.agenda {
            if scope.sidebar {
                lines.push("「微信侧栏状态」「启动微信侧栏」".into());
            }
            if scope.class_chats > 0 || !scope.projects.is_empty() {
                lines.push("「今天的日程」「今明两天的日程」".into());
            }
            if scope.class_chats > 0 && scope.class_query {
                lines.push("「分组表在哪个群？」「测验改到哪天？」".into());
            }
            if let Some(project) = scope.projects.first() {
                lines.push(format!("「{project}还有哪些事没做」"));
                if scope.prepare {
                    lines.push("看到待办列表后可发「准备第1项」。".into());
                }
                if scope.chat_query {
                    lines.push(format!("「{project}查原话 周报」\r\n「{project}上周有什么变化？」"));
                }
                if scope.export {
                    lines.push(format!("「导出{project} 会话全名 昨天的聊天记录」"));
                }
            }
        }
        if self.roots.is_empty() && self.agenda.is_none() {
            lines.push("暂无已配置的使用范围。".into());
        }
        lines.join("\r\n")
    }
}

fn status() -> Result<Status, String> {
    serde_json::from_slice(&Action::Status.request()?)
        .map_err(|_| "助手状态字段不完整，请检查本机 CLI 版本。".into())
}

pub(super) fn execute(action: Action) -> Result<Status, String> {
    if cfg!(test) {
        return Err("合成验证不启动助手命令。".into());
    }
    // Re-read on the worker before sending a control. Another CLI may have changed the state.
    let previous = status()?;
    if action == Action::Status {
        return Ok(previous);
    }
    if !previous.allows(action) {
        return Err("后台状态已变化，本次没有执行。请刷新后核对。".into());
    }
    if action == Action::Run {
        // Long-lived pickup inherits no terminal or pipe from the sidebar.
        let mut process = action.command().spawn().map_err(|_| "未能启动助手后台。")?;
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            thread::sleep(Duration::from_millis(150));
            if process
                .try_wait()
                .map_err(|_| "无法核对助手进程。")?
                .is_some()
            {
                return Err("启动进程已退出。请刷新后核对助手状态、绑定及取件目录。".into());
            }
            let observed = status()?;
            if observed.running && !observed.stop_requested {
                return Ok(observed);
            }
        }
        return Err("启动结果尚未确认。请先刷新核对，不要重复启动。".into());
    }
    action.request()?;
    let observed = status()?;
    let applied = match action {
        Action::Pause => observed.paused,
        Action::Resume => !observed.paused && !observed.stop_requested,
        Action::Stop => observed.stop_requested || !observed.running,
        _ => unreachable!(),
    };
    if !applied {
        return Err(format!(
            "未确认{}请求。请刷新后核对后台状态。",
            action.caption()
        ));
    }
    Ok(observed)
}

#[cfg(test)]
pub(super) fn sample() -> Status {
    serde_json::from_value(serde_json::json!({
        "bound":true,"running":true,"paused":false,"paused_ready":false,
        "mobile_paused":false,"stop_requested":false,"last_poll_ms":1_800_000_000_000i64,
        "last_error":null,"pending":2,"in_flight":false,"review_required":false,
        "local_state":null,"last_outcome":"submitted","unknown_count":0,
        "roots":["synthetic"],"agenda":{"projects":["测试项目"],"class_chats":1,
        "prepare":true,"edit":false,"chat_query":true,"export":false}
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_targets_only_local_pickup_and_tests_never_invoke_it() {
        for (action, verb) in [
            (Action::Status, "status"),
            (Action::Run, "run"),
            (Action::Pause, "pause"),
            (Action::Resume, "resume"),
            (Action::Stop, "stop"),
        ] {
            let launch = action.command();
            assert_eq!(launch.get_current_dir(), Some(project()));
            assert_eq!(
                launch.get_program(),
                project().join("target/x86_64-pc-windows-msvc/release/wechat-cli.exe")
            );
            let data = project().join("data");
            let args: Vec<_> = launch.get_args().collect();
            assert_eq!(args.len(), 4);
            assert_eq!(args[0], "--data-dir");
            assert_eq!(args[1], data);
            assert_eq!(args[2], "pickup");
            assert_eq!(args[3], verb);
            assert!(execute(action).is_err());
        }
    }

    #[test]
    fn poll_window_is_neither_delivery_nor_authorization() {
        let mut state = sample();
        let t = state.last_poll_ms.unwrap();
        let current = state.overview(t + 90_000, None);
        assert!(current.contains("最近 90 秒内") && current.contains("请在手机确认收件"));
        assert!(state.overview(t + 90_001, None).contains("超过 90 秒"));
        assert!(state.overview(t - 1, None).contains("时钟"));
        assert!(state.overview(t + 1, Some(t + 1)).contains("等待本次运行"));
        state.last_error = Some("E_PICKUP_TIMEOUT".into());
        assert!(state.overview(t, None).contains("轮询失败"));
        state.last_error = Some("E_PRIVATE: synthetic sensitive text".into());
        assert!(!state.overview(t, None).contains("sensitive"));
        state.review_required = true;
        state.review_started_ms = Some(t);
        state.last_attempt = Some(
            serde_json::from_value(serde_json::json!({
                "kind":{"type":"upload_failed"},"client_id":"private-id"
            }))
            .unwrap(),
        );
        let notice = state.overview(t, None);
        assert!(notice.contains("附件上传失败，只有提示文字已提交"));
        assert!(notice.contains("开始时间") && !notice.contains("private-id"));
        state.last_outcome = Some("unknown".into());
        let pending = state.overview(t, None);
        assert!(pending.contains("本地任务待核查") && pending.contains("不会自动重发"));
        let scope = state.scope();
        assert!(scope.contains("测试项目查原话") && scope.contains("导出聊天  关"));
        assert!(scope.contains("无法确认模型"));
        state.agenda = None;
        assert!(!state.scope().contains("测试项目") && state.scope().contains("未授权聊天查询"));
    }

    #[test]
    fn mobile_pause_does_not_acknowledge_or_resume_the_local_worker() {
        let mut state = sample();
        state.mobile_paused = Some(true);
        assert_eq!(state.primary(), Some(Action::Pause));
        assert!(state.overview(0, None).contains("继续助手"));
        state.paused = true;
        assert_eq!(state.primary(), None);
        assert_eq!(state.headline(), "暂停待确认");
        assert!(state.overview(0, None).contains("先恢复电脑端"));
        state.paused_ready = true;
        state.in_flight = true;
        assert_eq!(state.primary(), None);
        state.in_flight = false;
        assert_eq!(state.primary(), Some(Action::Resume));
        assert_eq!(state.headline(), "已确认暂停");
        state.stop_requested = true;
        assert_eq!(state.primary(), None);
        assert!(!state.can_stop());
        state.running = false;
        assert_eq!(state.primary(), Some(Action::Run));
        state.roots.clear();
        assert_eq!(state.primary(), None);
        state.roots.push("synthetic".into());
        state.bound = false;
        assert_eq!(state.primary(), None);
    }
}
