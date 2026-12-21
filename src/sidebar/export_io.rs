use super::{CREATE_NO_WINDOW, archive::Archive, project_files};
use crate::domain::ConversationKind;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{BufReader, Seek, Write},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use windows::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::Time::{FileTimeToSystemTime, SystemTimeToFileTime},
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ExportSession {
    pub account_id: String,
    pub id: String,
    pub display_name: String,
    pub kind: String,
    pub archived: bool,
    pub load_kind: Option<&'static str>,
}
#[derive(Clone)]
pub(super) struct ExportRequest {
    pub account_id: String,
    pub conversation_id: String,
    pub range: TimeRange,
    pub selected_ids: Option<Vec<String>>,
}
pub(super) struct ExportPreview {
    pub messages: Vec<ExportMessage>,
    pub total: usize,
    pub truncated: bool,
}
pub(super) struct ExportMessage {
    pub id: String,
    pub time: String,
    pub sender: String,
    pub kind: String,
    pub text: String,
    pub unavailable_reason: Option<String>,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ExportResult {
    pub directory: PathBuf,
    pub summary: String,
    pub account: String,
    pub chat: String,
    pub range: TimeRange,
    pub count: usize,
    pub checked: bool,
    pub manifest_hash: String,
    markdown_hash: String,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ModelTarget {
    pub data: PathBuf,
    pub session: ExportSession,
    pub export: Option<ExportResult>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
pub(super) struct ModelState {
    pub local_model: bool,
    pub auto_reply: bool,
    pub custom: bool,
    pub reply_generation: u64,
}

impl ModelState {
    pub fn editable(self) -> bool {
        !self.custom && !self.auto_reply
    }
}

pub(super) use project_cli as model_cli;

pub(super) fn project_cli() -> Command {
    let cli = project_files()
        .join("target/x86_64-pc-windows-msvc")
        .join(if cfg!(test) { "debug" } else { "release" })
        .join("wechat-cli.exe");
    let mut cmd = Command::new(cli);
    cmd.current_dir(project_files())
        .creation_flags(CREATE_NO_WINDOW);
    cmd
}

impl ModelTarget {
    // A read always omits --enabled. Only a click on a previously read state
    // may supply it. The CLI also checks the identity and config in its write transaction.
    pub fn model(&self, change: Option<ModelState>) -> Result<ModelState, String> {
        let session = &self.session;
        let _documents = self
            .export
            .as_ref()
            .map(|e| e.verify(&self.data))
            .transpose()?;
        let (chat, _) = Archive::open(&self.data)
            .and_then(|db| db.conversation(&session.account_id, &session.id))
            .map_err(|_| "无法核对归档会话，请返回并刷新会话列表。")?;
        if !chat.identity_verified
            || chat.display_name != session.display_name
            || !matches!(
                (chat.kind, session.kind.as_str()),
                (ConversationKind::Group, "群聊") | (ConversationKind::Friend, "私聊")
            )
        {
            return Err("会话身份未核实或已变化，请返回并刷新会话列表。".into());
        }
        let current = self.run_model_cli(None)?;
        let Some(shown) = change else {
            return Ok(current);
        };
        if current != shown || !current.editable() {
            return Err("会话设置已变化，未覆盖。请返回后重新查看本机模型。".into());
        }
        let expected = ModelState {
            local_model: !shown.local_model,
            reply_generation: shown.reply_generation.saturating_add(1),
            ..shown
        };
        let stored = self.run_model_cli(Some(expected.local_model))?;
        if stored != expected {
            return Err("无法确认本机模型设置，请返回后重新查看。".into());
        }
        Ok(stored)
    }

    fn run_model_cli(&self, enabled: Option<bool>) -> Result<ModelState, String> {
        let mut cmd = model_cli();
        cmd.arg("--data-dir")
            .arg(&self.data)
            .arg("local-model")
            .arg(format!("--account={}", self.session.account_id))
            .arg(format!("--chat={}", self.session.id));
        if let Some(value) = enabled {
            cmd.arg("--enabled").arg(value.to_string());
        }
        let output = cmd
            .output()
            .map_err(|_| "无法启动本机模型设置，请检查项目的 wechat-cli.exe。")?;
        if !output.status.success() {
            let diagnostic = serde_json::from_slice::<crate::domain::Diagnostic>(&output.stderr)
                .map_err(|_| "本机模型设置不可用，请核对 CLI 版本是否支持 local-model。")?;
            let reason = match diagnostic.code.as_str() {
                "E_MODEL_SCOPE" | "E_TARGET_UNKNOWN" => "无法确认会话身份，请刷新会话列表。",
                "E_MODEL_ACTIVE" | "E_MODEL_EXISTS" => {
                    "已有回复或自定义配置，已保留。请用 CLI 核对。"
                }
                _ => "无法确认本机模型设置，请返回后重新查看。",
            };
            return Err(format!("{reason}（{}）", diagnostic.code));
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|_| "无法核对本机模型设置，请检查 CLI 版本并重新查看。".into())
    }
}

// The directory name alone is not a receipt. Bind follow-up actions to both
// documents and keep read-only handles through the script's validation/write.
pub(super) fn read_document(path: &Path) -> Result<(fs::File, String), String> {
    let mut file = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(path)
        .map_err(|_| "本次导出文件缺失或正在修改，请重新核对")?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).map_err(|_| "无法核对本次导出文件")?;
    file.rewind().map_err(|_| "无法读取导出文件")?;
    Ok((file, format!("{:x}", hash.finalize())))
}

impl ExportResult {
    pub fn verify(&self, data: &Path) -> Result<[fs::File; 2], String> {
        validate_directory(&self.directory, data)?;
        let (manifest, manifest_hash) = read_document(&self.directory.join("messages.json"))?;
        let (markdown, markdown_hash) = read_document(&self.directory.join("对话.md"))?;
        if self.manifest_hash != manifest_hash || self.markdown_hash != markdown_hash {
            return Err("本次导出已被修改，请重新导出。".into());
        }
        Ok([manifest, markdown])
    }
}

// The archive script renders message times in Beijing time, even if the PC
// changes time zones. Bind both the displayed range and its arguments to +08.
const OFFSET: i64 = 8 * 3600;
const DAY: i64 = 86400;
pub(super) const TIME_ZONE: &str = "北京时间 UTC+08:00";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TimeRange {
    AllArchived,
    Between { start: String, end: String },
}

impl TimeRange {
    pub(super) fn load_bounds(&self) -> Result<std::ops::Range<i64>, String> {
        let range = self
            .bounds()?
            .ok_or("「全部已归档」只可预览，请选择有起止时间的范围。")?;
        if range.start < 0 {
            return Err("载入起点不能早于北京时间 1970-01-01 08:00:00。".into());
        }
        Ok(range)
    }

    fn bounds(&self) -> Result<Option<std::ops::Range<i64>>, String> {
        let Self::Between { start, end } = self else {
            return Ok(None);
        };
        let since = parse_beijing(start)?.1;
        let before = parse_beijing(end)?.1;
        if since >= before {
            return Err("结束时间必须晚于开始时间".into());
        }
        Ok(Some(since..before))
    }

    pub fn caption(&self) -> String {
        match self {
            Self::AllArchived => "全部已归档 · 不限时间".into(),
            Self::Between { start, end } => format!("起 {start}（含）\r\n止 {end}（不含）"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Preset {
    Last24Hours,
    Today,
    Yesterday,
    SevenDays,
    ThirtyDays,
    AllArchived,
    Custom,
}

impl Preset {
    pub const OPTIONS: [(Self, &'static str); 7] = [
        (Self::Last24Hours, "最近 24 小时"),
        (Self::Today, "今天"),
        (Self::Yesterday, "昨天"),
        (Self::SevenDays, "最近七天（含今天）"),
        (Self::ThirtyDays, "最近三十天（含今天）"),
        (Self::AllArchived, "全部已归档"),
        (Self::Custom, "自定义到秒"),
    ];

    pub fn resolve(self, start: &str, end: &str) -> Result<TimeRange, String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "请检查系统时间")?
            .as_secs();
        self.resolve_at(now as i64, start, end)
    }

    fn resolve_at(self, now: i64, start: &str, end: &str) -> Result<TimeRange, String> {
        // Calendar ranges start at midnight. An exclusive next-second bound
        // includes all subsecond timestamps in the current second for 24 h.
        let today = (now + OFFSET).div_euclid(DAY) * DAY;
        let (first, last) = match self {
            Self::Last24Hours => (now + OFFSET + 1 - DAY, now + OFFSET + 1),
            Self::Today => (today, today + DAY),
            Self::Yesterday => (today - DAY, today),
            Self::SevenDays => (today - 6 * DAY, today + DAY),
            Self::ThirtyDays => (today - 29 * DAY, today + DAY),
            Self::AllArchived => return Ok(TimeRange::AllArchived),
            Self::Custom => {
                let start = parse_timestamp(start)?;
                let end = parse_timestamp(end)?;
                if start >= end {
                    return Err("结束时间必须晚于开始时间".into());
                }
                return Ok(TimeRange::Between { start, end });
            }
        };
        Ok(TimeRange::Between {
            start: clock_text(first).ok_or("无法计算开始时间")?,
            end: clock_text(last).ok_or("无法计算结束时间")?,
        })
    }
}

fn clock_text(seconds: i64) -> Option<String> {
    let ticks = seconds
        .checked_add(11_644_473_600)?
        .checked_mul(10_000_000)?;
    let filetime = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut local = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(&filetime, &mut local).ok()?;
    }
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute, local.wSecond
    ))
}

pub(super) fn sessions(data: &Path) -> Result<Vec<ExportSession>, String> {
    read_sessions(data, None)
}

fn read_sessions(data: &Path, only: Option<(&str, &str)>) -> Result<Vec<ExportSession>, String> {
    let chats = Archive::open(data)
        .and_then(|db| db.chats(only))
        .map_err(|error| error.message)?;
    Ok(chats
        .into_iter()
        .filter_map(|row| {
            let chat = row.conversation;
            let load_kind = match chat.kind {
                _ if !row.listed || !crate::adapter::archive_range_target(&chat) => None,
                ConversationKind::Group => Some("group"),
                ConversationKind::Friend => Some("friend"),
                ConversationKind::Other if chat.id == "filehelper" => Some("filehelper"),
                ConversationKind::Other => None,
            };
            (row.archived || load_kind.is_some()).then_some(ExportSession {
                archived: row.archived,
                load_kind,
                id: chat.id,
                account_id: chat.account_id,
                display_name: chat.display_name,
                kind: match chat.kind {
                    ConversationKind::Group => "群聊",
                    ConversationKind::Friend => "私聊",
                    ConversationKind::Other if load_kind == Some("filehelper") => "助手",
                    ConversationKind::Other => "其他",
                }
                .into(),
            })
        })
        .collect())
}

#[derive(Deserialize)]
struct RangeReceipt {
    account_id: String,
    conversation_id: String,
    since: i64,
    before: i64,
    count: usize,
    coverage: crate::domain::Coverage,
}

pub(super) struct LoadedRange {
    pub count: usize,
    pub gaps: usize,
    pub archived: bool,
    pub preview: Result<ExportPreview, String>,
}

impl ExportSession {
    // A new message can change the archive badge, but must never change
    // which identity the user selected or grant source access on refresh.
    pub fn same_target(&self, other: &Self) -> bool {
        self.account_id == other.account_id
            && self.id == other.id
            && self.kind == other.kind
            && self.display_name == other.display_name
            && self.load_kind == other.load_kind
    }

    fn verify_source(&self, data: &Path) -> Result<bool, String> {
        let rows = read_sessions(data, Some((&self.account_id, &self.id)))?;
        if let [current] = rows.as_slice()
            && current.load_kind.is_some()
            && current.same_target(self)
        {
            return Ok(current.archived);
        }
        Err("该会话已不在已核实名单中，或身份、名称已变。请返回并刷新会话。".into())
    }

    pub fn load_range(&self, data: &Path, request: &ExportRequest) -> Result<LoadedRange, String> {
        self.load_range_with(data, request, |cmd| {
            let output = cmd
                .output()
                .map_err(|error| format!("无法启动 wechat-cli.exe，请核对项目版本。{error}"))?;
            if !output.status.success() {
                let diagnostic =
                    serde_json::from_slice::<crate::domain::Diagnostic>(&output.stderr)
                        .map_err(|_| "载入未成功，请核对项目 CLI 是否支持 archive-range。")?;
                return Err(format!(
                    "载入未成功（{}）\r\n{}\r\n{}",
                    diagnostic.code, diagnostic.message, diagnostic.recovery
                ));
            }
            Ok(output.stdout)
        })
    }

    fn load_range_with(
        &self,
        data: &Path,
        request: &ExportRequest,
        run: impl FnOnce(&mut Command) -> Result<Vec<u8>, String>,
    ) -> Result<LoadedRange, String> {
        let bounds = request.range.load_bounds()?;
        let kind = self.load_kind.ok_or("当前会话仅可预览已有归档。")?;
        if request.account_id != self.account_id
            || request.conversation_id != self.id
            || request.selected_ids.is_some()
            || self.display_name.trim().is_empty()
        {
            return Err("请重新选择要载入的会话和时段。".into());
        }
        self.verify_source(data)?;
        let mut cli = project_cli();
        cli.arg("--data-dir")
            .arg(data)
            .arg("archive-range")
            .arg(format!("--account={}", self.account_id))
            .arg(format!("--chat={}", self.id))
            .arg(format!("--since={}", bounds.start))
            .arg(format!("--before={}", bounds.end))
            .arg(format!("--expected-name={}", self.display_name))
            .arg(format!("--expected-kind={kind}"));
        let receipt: RangeReceipt = serde_json::from_slice(&run(&mut cli)?)
            .map_err(|_| "无法核对载入结果，请先返回并刷新本机归档。")?;
        if receipt.account_id != self.account_id
            || receipt.conversation_id != self.id
            || receipt.since != bounds.start
            || receipt.before != bounds.end
        {
            return Err("载入结果与所选账号、会话或时段不符，已停止预览。请刷新核对。".into());
        }
        match (
            receipt.coverage.oldest_timestamp_ms,
            receipt.coverage.newest_timestamp_ms,
        ) {
            (None, None) if receipt.count == 0 => {}
            (Some(first), Some(last))
                if receipt.count > 0
                    && first <= last
                    && bounds.contains(&first)
                    && bounds.contains(&last) => {}
            _ => return Err("载入记录与所选时段不符，已停止预览。请刷新核对。".into()),
        }
        let preview = preview(request, data).and_then(|view| {
            if view.total < receipt.count {
                return Err(format!(
                    "该段归档仅能核对 {} 条，请刷新后查看。",
                    view.total
                ));
            }
            Ok(view)
        });
        let archived = self.verify_source(data)?;
        Ok(LoadedRange {
            count: receipt.count,
            gaps: receipt.coverage.gaps.len(),
            archived,
            preview,
        })
    }
}

struct SelectionFile(PathBuf);
impl Drop for SelectionFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn selection_file(req: &ExportRequest, ids: &[String]) -> Result<SelectionFile, String> {
    if ids.is_empty() {
        return Err("请先勾选消息".into());
    }
    let dir = project_files().join(".tmp");
    fs::create_dir_all(&dir).map_err(|_| "无法创建本机临时目录")?;
    let nonce = getrandom::u64().map_err(|_| "无法生成选择文件名")?;
    let path = dir.join(format!("export-selection-{nonce:016x}.json"));
    let mut file = fs::File::create_new(&path).map_err(|_| "无法创建所选消息清单")?;
    let guard = SelectionFile(path);
    let result = serde_json::to_writer(
        &mut file,
        &serde_json::json!({
            "account_id":req.account_id,"conversation_id":req.conversation_id,"message_ids":ids
        }),
    )
    .is_ok()
        && file.flush().is_ok();
    drop(file);
    if !result {
        return Err("写入所选消息清单失败".into());
    }
    Ok(guard)
}

pub(super) fn script(name: &str) -> Command {
    script_in(project_files(), name)
}

fn script_in(root: &Path, name: &str) -> Command {
    let mut cmd = Command::new("pwsh.exe");
    cmd.creation_flags(CREATE_NO_WINDOW)
        .current_dir(root)
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-File"])
        .arg(root.join("scripts").join(name));
    cmd
}

fn run_script<T: serde::de::DeserializeOwned>(
    req: &ExportRequest,
    preview: bool,
    data: &Path,
) -> Result<T, String> {
    let root = project_files();
    #[cfg(test)]
    let isolated = data.join("test-exporter");
    #[cfg(test)]
    let root = if data
        .canonicalize()
        .map_err(|_| "无法核对测试目录")?
        .parent()
        == Some(
            root.join(".tmp")
                .canonicalize()
                .map_err(|_| "找不到项目测试目录")?
                .as_path(),
        ) {
        isolated.as_path()
    } else {
        root
    };
    let mut cmd = script_in(root, "export-chat.ps1");
    cmd.args([
        "-Account",
        &req.account_id,
        "-ConversationId",
        &req.conversation_id,
    ])
    .arg("-DataDirectory")
    .arg(data);
    if let TimeRange::Between { start, end } = &req.range {
        let start = parse_timestamp(start)?;
        let end = parse_timestamp(end)?;
        if start >= end {
            return Err("结束时间必须晚于开始时间".into());
        }
        cmd.arg("-Since")
            .arg(format!("{}+08:00", start.replace(' ', "T")))
            .arg("-Before")
            .arg(format!("{}+08:00", end.replace(' ', "T")));
    }
    let selection;
    if preview {
        cmd.arg("-PreviewOnly");
    } else {
        let ids = req
            .selected_ids
            .as_deref()
            .ok_or("未确认预览消息，请重新预览")?;
        selection = selection_file(req, ids)?;
        cmd.arg("-MessageIdsFile").arg(&selection.0);
    }
    run_json(&mut cmd, "导出")
}

pub(super) fn run_json<T: serde::de::DeserializeOwned>(
    cmd: &mut Command,
    action: &str,
) -> Result<T, String> {
    let output = cmd
        .output()
        .map_err(|_| format!("无法启动{action}脚本，请检查 PowerShell 7"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        let detail = err
            .lines()
            .filter(|s| !s.trim().is_empty())
            .last()
            .unwrap_or("未返回错误说明");
        return Err(format!(
            "{action}操作失败。{}",
            detail.trim().chars().take(260).collect::<String>()
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|_| format!("无法核对{action}结果，请刷新后检查。"))
}

fn parse_timestamp(input: &str) -> Result<String, String> {
    parse_beijing(input).map(|(value, _)| value)
}

fn parse_beijing(input: &str) -> Result<(String, i64), String> {
    let input = input.trim();
    let value = if input.len() == 16 {
        format!("{input}:00")
    } else {
        input.to_owned()
    };
    if value.len() != 19
        || !value.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b'-',
            10 => c == b' ',
            13 | 16 => c == b':',
            _ => c.is_ascii_digit(),
        })
    {
        return Err("请按 年-月-日 时:分:秒 填写时间".into());
    }
    let number = |s: &str| s.parse::<u16>().unwrap_or_default();
    let stamp = SYSTEMTIME {
        wYear: number(&value[..4]),
        wMonth: number(&value[5..7]),
        wDay: number(&value[8..10]),
        wHour: number(&value[11..13]),
        wMinute: number(&value[14..16]),
        wSecond: number(&value[17..]),
        ..Default::default()
    };
    let mut time = FILETIME::default();
    unsafe { SystemTimeToFileTime(&stamp, &mut time) }
        .map_err(|_| "日期或时间无效，请检查年月日和时分秒")?;
    let ticks = (i64::from(time.dwHighDateTime) << 32) | i64::from(time.dwLowDateTime);
    Ok((value, ticks / 10_000 - (11_644_473_600 + OFFSET) * 1_000))
}

#[derive(Deserialize)]
struct PreviewItem {
    id: String,
    timestamp_ms: Option<i64>,
    time: String,
    sender_name: Option<String>,
    sender_id: Option<String>,
    kind_label: String,
    summary: String,
    unavailable_reason: Option<String>,
}
#[derive(Deserialize)]
struct PreviewReceipt {
    account_id: String,
    conversation_id: String,
    count: usize,
    messages: Vec<PreviewItem>,
}

pub(super) fn preview(req: &ExportRequest, data: &Path) -> Result<ExportPreview, String> {
    let bounds = req.range.bounds()?;
    let result: PreviewReceipt = run_script(req, true, data)?;
    if let Some(bounds) = bounds
        && result
            .messages
            .iter()
            .any(|m| !m.timestamp_ms.is_some_and(|ms| bounds.contains(&ms)))
    {
        return Err("无法确认预览中的消息均在选定时段，请重新预览。".into());
    }
    let ids: HashSet<_> = result.messages.iter().map(|m| m.id.as_str()).collect();
    if result.account_id != req.account_id
        || result.conversation_id != req.conversation_id
        || result.count != result.messages.len()
        || ids.len() != result.count
        || ids.iter().any(|id| id.trim().is_empty())
    {
        return Err("预览条目与所选会话不一致，请重新读取".into());
    }
    Ok(ExportPreview {
        total: result.count,
        truncated: false,
        messages: result
            .messages
            .into_iter()
            .map(|m| ExportMessage {
                id: m.id,
                time: m.time,
                sender: m
                    .sender_name
                    .filter(|s| !s.is_empty())
                    .or(m.sender_id)
                    .unwrap_or_else(|| "发送者未知".into()),
                kind: m.kind_label,
                text: m.summary,
                unavailable_reason: m.unavailable_reason.filter(|s| !s.trim().is_empty()),
            })
            .collect(),
    })
}

#[derive(Deserialize)]
struct Receipt {
    output: PathBuf,
    messages: usize,
    files: usize,
    images: usize,
    missing_attachments: usize,
    incomplete_entries: usize,
}

#[derive(Deserialize)]
struct Manifest {
    account_id: String,
    conversation_id: String,
    selection_mode: String,
    since: Option<String>,
    before: Option<String>,
    messages: Vec<ManifestMessage>,
}

#[derive(Deserialize)]
struct ManifestMessage {
    id: String,
    timestamp_ms: Option<i64>,
}

impl Manifest {
    // The script uses DateTimeOffset.ToString("o"). The pane always supplies
    // whole seconds in +08:00. A changed end, even one containing the same
    // messages, must not be accepted as the user's confirmed export.
    fn matches_range(&self, range: &TimeRange) -> Result<bool, String> {
        let TimeRange::Between { start, end } = range else {
            return Ok(self.since.is_none() && self.before.is_none());
        };
        let (start, first) = parse_beijing(start)?;
        let (end, last) = parse_beijing(end)?;
        let stamp = |s: &str| format!("{}.0000000+08:00", s.replace(' ', "T"));
        let bounds = first..last;
        Ok(!bounds.is_empty()
            && self.since.as_deref() == Some(stamp(&start).as_str())
            && self.before.as_deref() == Some(stamp(&end).as_str())
            && self
                .messages
                .iter()
                .all(|m| m.timestamp_ms.is_some_and(|ms| bounds.contains(&ms))))
    }
}

// Keep the official exporter and this build of the CLI together without
// replacing or executing an installed release. The test fixture owns root.
#[cfg(test)]
pub(super) fn install_export_fixture(data: &Path) {
    let tmp = project_files().join(".tmp").canonicalize().unwrap();
    assert_eq!(data.canonicalize().unwrap().parent(), Some(tmp.as_path()));
    let root = data.join("test-exporter");
    let scripts = root.join("scripts");
    let bin = root.join("target/x86_64-pc-windows-msvc/release");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&scripts).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::copy(model_cli().get_program(), bin.join("wechat-cli.exe")).unwrap();
    for file in [
        "export-chat.ps1",
        "export-chat-attachments.ps1",
        "export-chat-local.cs",
    ] {
        fs::copy(
            project_files().join("scripts").join(file),
            scripts.join(file),
        )
        .unwrap();
    }
}

#[cfg(test)]
pub(super) fn export_fixture(req: &ExportRequest, data: &Path) -> ExportResult {
    install_export_fixture(data);
    export(req, data, true).unwrap()
}

pub(super) fn export(
    req: &ExportRequest,
    data: &Path,
    checked: bool,
) -> Result<ExportResult, String> {
    let receipt: Receipt = run_script(req, false, data)?;
    validate_directory(&receipt.output, data)?;
    let (file, manifest_hash) = read_document(&receipt.output.join("messages.json"))?;
    let (_markdown, markdown_hash) = read_document(&receipt.output.join("对话.md"))?;
    let manifest: Manifest =
        serde_json::from_reader(BufReader::new(file)).map_err(|_| "无法核对本次消息清单")?;
    if manifest.account_id != req.account_id
        || manifest.conversation_id != req.conversation_id
        || manifest.selection_mode != "message_ids"
        || !manifest.matches_range(&req.range)?
        || manifest.messages.len() != receipt.messages
        || !req
            .selected_ids
            .as_ref()
            .is_some_and(|ids| manifest.messages.iter().map(|m| &m.id).eq(ids.iter()))
    {
        return Err("导出清单与预览的会话、时段或消息编号不一致，请重新预览并核对归档".into());
    }
    Ok(ExportResult {
        directory: receipt.output,
        account: manifest.account_id,
        chat: manifest.conversation_id,
        range: req.range.clone(),
        count: receipt.messages,
        checked,
        manifest_hash,
        markdown_hash,
        summary: format!(
            "{} 条消息，已复制 {} 个文件和 {} 张图片，{} 个附件缺失，{} 个条目内容不完整。",
            receipt.messages,
            receipt.files,
            receipt.images,
            receipt.missing_attachments,
            receipt.incomplete_entries
        ),
    })
}
fn validate_directory(path: &Path, data: &Path) -> Result<(), String> {
    let root = data
        .join("exports")
        .canonicalize()
        .map_err(|_| "找不到导出目录")?;
    if !path.is_dir()
        || path
            .canonicalize()
            .ok()
            .and_then(|p| p.parent().map(Path::to_owned))
            .as_ref()
            != Some(&root)
    {
        return Err("导出目录已经变化".into());
    }
    Ok(())
}

pub(super) fn open_directory(path: &Path, data: &Path) -> Result<(), String> {
    validate_directory(path, data)?;
    Command::new("explorer.exe")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|_| "无法打开导出目录".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        core::store::Store,
        domain::{Conversation, ConversationKind},
    };

    #[test]
    fn presets_follow_beijing_midnight_even_on_leap_day_and_new_year() {
        let march = 1_709_222_400;
        for (preset, date, start, end) in [
            (Preset::Today, march - 1, "2024-02-29", "2024-03-01"),
            (Preset::Today, march, "2024-03-01", "2024-03-02"),
            (Preset::Yesterday, march, "2024-02-29", "2024-03-01"),
            (Preset::SevenDays, march, "2024-02-24", "2024-03-02"),
            (Preset::ThirtyDays, march, "2024-02-01", "2024-03-02"),
            (Preset::Yesterday, 1_767_196_800, "2025-12-31", "2026-01-01"),
        ] {
            assert_eq!(
                preset.resolve_at(date, "", "").unwrap(),
                TimeRange::Between {
                    start: format!("{start} 00:00:00"),
                    end: format!("{end} 00:00:00")
                }
            );
        }
        assert_eq!(
            Preset::AllArchived.resolve("", "").unwrap(),
            TimeRange::AllArchived
        );
        for invalid in [
            "",
            "2023-02-29 00:00:00",
            "2024-02-29 23:60:00",
            "2024-02-29 23:59:60",
            "2024-03-01 00:00:00",
        ] {
            assert!(
                Preset::Custom
                    .resolve(invalid, "2024-03-01 00:00:00")
                    .is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn sidebar_preview_and_checked_export_use_the_same_scoped_archive() {
        // Like the production project_files() path, use the drive-letter form
        // for pwsh -File. Canonicalize only for containment comparisons.
        let base = project_files().join(".tmp");
        let script = script_in(project_files(), "export-chat.ps1");
        let program = Path::new(script.get_args().last().unwrap());
        assert!(matches!(program.components().next(),
            Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_))));
        let data = base.join(format!("export-io-test-{:016x}", getrandom::u64().unwrap()));
        fs::create_dir(&data).unwrap();
        install_export_fixture(&data);
        let mut store = Store::open(&data).unwrap();
        let chat = Conversation {
            account_id: "account".into(),
            id: "group".into(),
            display_name: "离线测试".into(),
            kind: ConversationKind::Group,
            identity_verified: true,
        };
        let helper = Conversation {
            account_id: "account".into(),
            id: "filehelper".into(),
            display_name: "--测试助手".into(),
            kind: ConversationKind::Other,
            identity_verified: true,
        };
        store
            .replace_conversation_list("account", &[chat, helper])
            .unwrap();
        let seconds = 1760000000i64;
        for (i, text) in ["起点", "跳过的中间消息", "所选消息", "止点不应出现"]
            .iter()
            .enumerate()
        {
            let ms = (seconds + i as i64) * 1000;
            let id = format!("stable-{i}");
            let msg = serde_json::json!({"account_id":"account","conversation_id":"group","id":id,
                "timestamp_ms":ms,"sequence":i,"sender_id":"sender", "sender_name":"合成发言人",
                "direction":"incoming","kind":"text","text":text,"media":[]});
            store.conn.execute("INSERT INTO messages(account,conversation,id,ts,seq,json,observed) VALUES(?1,?2,?3,?4,?5,?6,?4)",
                rusqlite::params!["account","group",id,ms,i as i64,msg.to_string()]).unwrap();
        }
        drop(store);
        let mut req = ExportRequest {
            account_id: "account".into(),
            conversation_id: "group".into(),
            range: TimeRange::Between {
                start: clock_text(seconds + OFFSET).unwrap(),
                end: clock_text(seconds + 3 + OFFSET).unwrap(),
            },
            selected_ids: None,
        };
        let preview = preview(&req, &data).unwrap();
        assert_eq!(preview.total, 3);
        assert_eq!(preview.messages[0].text, "起点");
        let rows = sessions(&data).unwrap();
        let [target, helper] = rows.as_slice() else {
            panic!("应包含群聊和文件传输助手")
        };
        assert!(target.archived && !helper.archived);
        let receipt = serde_json::json!({
            "account_id":"account", "conversation_id":"group",
            "since": seconds * 1000, "before": (seconds + 3) * 1000, "count": 1,
            "coverage": {"gaps":["SOURCE_CLIENT_LOAD_UNVERIFIED"], "reached_start":true,
                         "reached_end":true, "oldest_timestamp_ms":seconds*1000,
                         "newest_timestamp_ms":seconds*1000}
        });
        for field in ["account_id", "conversation_id", "since", "before"] {
            let mut changed = receipt.clone();
            changed[field] = match field {
                "account_id" | "conversation_id" => "other".into(),
                _ => 0.into(),
            };
            assert!(
                target
                    .load_range_with(&data, &req, |_| Ok(changed.to_string().into_bytes()))
                    .is_err()
            );
        }
        let mut wrong = receipt.clone();
        wrong["coverage"]["newest_timestamp_ms"] = wrong["before"].clone();
        assert!(
            target
                .load_range_with(&data, &req, |_| Ok(wrong.to_string().into_bytes()))
                .is_err()
        );
        let empty = helper
            .load_range_with(
                &data,
                &ExportRequest {
                    conversation_id: "filehelper".into(),
                    ..req.clone()
                },
                |command| {
                    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
                    assert!(
                        args.contains(&"--chat=filehelper")
                            && args.contains(&"--expected-name=--测试助手")
                            && args.contains(&"--expected-kind=filehelper")
                    );
                    let mut empty = receipt.clone();
                    empty["conversation_id"] = "filehelper".into();
                    empty["count"] = 0.into();
                    empty["coverage"]["oldest_timestamp_ms"] = serde_json::Value::Null;
                    empty["coverage"]["newest_timestamp_ms"] = serde_json::Value::Null;
                    Ok(empty.to_string().into_bytes())
                },
            )
            .unwrap();
        assert!(!empty.archived && empty.preview.unwrap().messages.is_empty());
        let view = target
            .load_range_with(&data, &req, |command| {
                let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
                assert_eq!(
                    args,
                    [
                        "--data-dir",
                        data.to_str().unwrap(),
                        "archive-range",
                        "--account=account",
                        "--chat=group",
                        "--since=1760000000000",
                        "--before=1760000003000",
                        "--expected-name=离线测试",
                        "--expected-kind=group"
                    ]
                );
                Ok(receipt.to_string().into_bytes())
            })
            .unwrap();
        assert_eq!((view.count, view.gaps, view.archived), (1, 1, true));
        let stored = view.preview.unwrap();
        assert_eq!(stored.total, 3, "此前已归档的消息仍可预览");
        assert_eq!(stored.messages.last().unwrap().id, "stable-2");
        assert!(TimeRange::AllArchived.load_bounds().is_err());
        assert!(
            Preset::Custom
                .resolve("1970-01-01 07:59:59", "1970-01-01 08:00:01")
                .unwrap()
                .load_bounds()
                .is_err()
        );
        assert!(
            export(&req, &data, false).is_err(),
            "未交付确切编号不能扩成时间段"
        );
        req.selected_ids = Some(vec![]);
        assert!(
            target
                .load_range_with(&data, &req, |_| unreachable!())
                .is_err()
        );
        assert!(export(&req, &data, true).is_err(), "空选择不能扩成时间段");
        req.selected_ids = Some(vec![
            preview.messages[0].id.clone(),
            preview.messages[2].id.clone(),
        ]);
        let result = export(&req, &data, true).unwrap();
        let mut manifest: Manifest = serde_json::from_reader(
            fs::File::open(result.directory.join("messages.json")).unwrap(),
        )
        .unwrap();
        assert!(manifest.matches_range(&req.range).unwrap());
        assert!(!manifest.matches_range(&TimeRange::AllArchived).unwrap());
        let before = manifest.before.take();
        assert!(!manifest.matches_range(&req.range).unwrap());
        manifest.before = before;
        manifest.messages[1].timestamp_ms = Some((seconds + 3) * 1000);
        assert!(!manifest.matches_range(&req.range).unwrap());
        let md = fs::read_to_string(result.directory.join("对话.md")).unwrap();
        assert!(md.contains("起点") && md.contains("所选消息"));
        assert!(!md.contains("跳过的中间消息") && !md.contains("止点不应出现"));
        assert_eq!(
            data.canonicalize().unwrap().parent(),
            Some(base.canonicalize().unwrap().as_path())
        );
        fs::remove_dir_all(data).unwrap();
    }
}
