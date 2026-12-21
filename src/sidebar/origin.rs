use super::archive::{Archive, MINUTE_LIMIT};
use crate::{
    core::archive_text::structured_text,
    domain::{Direction, Message, MessageKind},
};
use serde::Deserialize;
use std::{fmt::Write, path::Path};
use windows::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::Time::FileTimeToSystemTime,
};

#[path = "origin_anchor.rs"]
mod anchor;
#[path = "origin_files.rs"]
pub(super) mod files;
#[path = "origin_images.rs"]
pub(super) mod images;
#[path = "origin_record.rs"]
mod record;
pub(super) use anchor::{Document, DocumentRequest};

#[derive(Clone, Default, Deserialize, PartialEq)]
pub(super) struct Origin {
    // Accept the archive evidence emitted in summary findings as well as
    // agenda and project origins. Never bind using a model's display text.
    #[serde(alias = "account_id")]
    account: Option<String>,
    conversation_id: Option<String>,
    message_id: Option<String>,
    selection_id: Option<String>,
    selection_mode: Option<String>,
    #[serde(alias = "conversation_name")]
    group: Option<String>,
    sent_at: Option<String>,
    outer_timestamp_ms: Option<i64>,
    // Project origins retain the actual send time of the inner record.
    #[serde(alias = "source_timestamp_ms")]
    timestamp_ms: Option<i64>,
    forward_id: Option<String>,
    #[serde(alias = "quote")]
    source: Option<String>,
    source_type: Option<String>,
    kind: Option<String>,
    message_kind: Option<String>,
    attachment_name: Option<String>,
    #[serde(default)]
    media_sha256: Vec<String>,
    outer_sender_id: Option<String>,
    outer_direction: Option<String>,
    outer_sender_name: Option<String>,
    source_sender_name: Option<String>,
    nested_path: Option<String>,
    action: Option<String>,
    excerpt: Option<String>,
    #[serde(skip)]
    choice_hint: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Statement {
    Submission,
    PersonalRequest,
    IncomingRequest,
}

impl Origin {
    fn image(&self) -> bool {
        self.message_kind.as_deref() == Some("image")
            || self.source_type.as_deref() == Some("image")
    }

    fn snapshot(&self) -> bool {
        self.selection_id.is_some()
            || self
                .selection_mode
                .as_deref()
                .is_some_and(|m| !matches!(m, "message_ids" | "server_ids"))
    }

    // These labels describe explicit words, never task status, acceptance
    // or who a group sender was addressing. Do not infer an inner author's
    // identity from the direction of a forwarded card.
    fn statement(&self) -> Option<Statement> {
        if self.path().is_some()
            || self.action.is_some()
            || self.source_type.is_some()
            || !matches!(self.message_kind.as_deref(), Some("text" | "quote"))
        {
            return None;
        }
        let words = self.source.as_deref()?.trim();
        if words.contains(['?', '？'])
            || [
                "如果",
                "未交",
                "没交",
                "未提交",
                "没提交",
                "还没",
                "并非",
                "不是",
                "撤回",
                "作废",
                "重交",
                "重新提交",
            ]
            .iter()
            .any(|p| words.contains(p))
        {
            return None;
        }
        let starts = |prefixes: &[&str]| prefixes.iter().any(|p| words.starts_with(p));
        match self.outer_direction.as_deref() {
            Some("outgoing")
                if starts(&[
                    "我已提交",
                    "我已经提交",
                    "我已交了",
                    "我已交给",
                    "我已交。",
                    "已交。",
                ]) && ![
                    "提交的",
                    "请",
                    "改为",
                    "要求",
                    "需要",
                    "还要",
                    "补交",
                    "补充",
                    "更正",
                    "，",
                    "。请",
                    "\n",
                ]
                .iter()
                .any(|p| words.contains(p))
                    || matches!(
                        words.trim_end_matches(['。', '！', '!']),
                        "已交" | "我已交" | "已提交"
                    ) =>
            {
                Some(Statement::Submission)
            }
            Some("outgoing") if starts(&["我要求", "我的要求是", "我的要求：", "请你负责"]) => {
                Some(Statement::PersonalRequest)
            }
            Some("incoming") if starts(&["请你负责", "请你提交", "你负责", "请你把"]) => {
                Some(Statement::IncomingRequest)
            }
            _ => None,
        }
    }

    fn saved_time(&self) -> Option<i64> {
        self.timestamp_ms.or_else(|| {
            if self.path().is_some() {
                self.sent_at
                    .as_deref()?
                    .strip_suffix(" +08:00")
                    .and_then(record::local_time)
            } else {
                self.outer_timestamp_ms
            }
        })
    }

    pub(super) fn menu_label(&self) -> String {
        let short = |text: &str, limit| {
            text.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(limit)
                .collect::<String>()
        };
        let time = self
            .outer_timestamp_ms
            .and_then(china_time)
            .or_else(|| self.sent_at.clone())
            .unwrap_or_else(|| "时间未知".into());
        let excerpt = self
            .excerpt
            .as_deref()
            .or(self.source.as_deref())
            .filter(|text| !text.trim_start().starts_with('<'))
            .map(|text| short(text, 24))
            .unwrap_or_default();
        let nested = self
            .path()
            .map(|p| {
                let author = short(
                    self.source_sender_name.as_deref().unwrap_or("作者待核对"),
                    12,
                );
                let time = self
                    .timestamp_ms
                    .and_then(china_time)
                    .or_else(|| self.sent_at.clone())
                    .unwrap_or_else(|| "原时间待核对".into());
                if p == "quote" {
                    format!(" · 引用 · {author} · {time}")
                } else {
                    format!(" · 转发{p} · {author} · {time}")
                }
            })
            .unwrap_or_default();
        format!(
            "{} · {} · {} · {}{}{}{}",
            self.label(),
            short(self.group.as_deref().unwrap_or("来源会话未知"), 24),
            short(
                self.outer_sender_name
                    .as_deref()
                    .unwrap_or("发送人待归档核对"),
                16
            ),
            time,
            nested,
            if excerpt.is_empty() {
                String::new()
            } else {
                format!(" · {excerpt}")
            },
            self.choice_hint
        )
    }

    pub fn legacy(group: &str, sent_at: Option<&str>, excerpt: Option<&str>) -> Self {
        Self {
            group: Some(group.into()),
            sent_at: sent_at.map(str::to_owned),
            excerpt: excerpt.map(str::to_owned),
            ..Self::default()
        }
    }

    fn key(&self) -> Option<(&str, &str, &str)> {
        Some((
            self.account.as_deref().filter(|s| !s.trim().is_empty())?,
            self.conversation_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())?,
            self.message_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())?,
        ))
    }

    fn archived(&self, archive: Option<&Archive>) -> Result<Message, &'static str> {
        if self.snapshot() {
            return Err("本次选择的临时编号尚未关联归档，不能跳转到微信。未按相同编号或文字补绑。");
        }
        let (account, chat, id) = self.key().ok_or("这条旧日程缺少精确的来源标识。")?;
        let archive = archive.ok_or("本机归档暂时无法读取。")?;
        let message = match archive.message(account, chat, id) {
            Ok(message) => message,
            Err(error) => {
                return Err(match archive.message_exists(account, chat, id) {
                    Ok(false) => "本机归档中不存在这条精确来源记录；不能据此判断微信内已删除。",
                    Ok(true) if error.code == "E_JSON" => {
                        "本机归档中存在这条来源记录，但记录正文或关联数据解析失败。"
                    }
                    Ok(true) => "本机归档中存在这条来源记录，但本次读取失败。",
                    Err(_) => "本机归档读取失败，未能核实这条精确来源记录是否存在。",
                });
            }
        };
        if (
            message.account_id.as_str(),
            message.conversation_id.as_str(),
            message.id.as_str(),
        ) != (account, chat, id)
        {
            return Err("归档正文的账号、会话或消息标识与日程来源不一致。");
        }
        if let Some(expected) = self.outer_timestamp_ms {
            match message.timestamp_ms {
                Some(actual) if actual != expected => {
                    return Err("本机归档记录的外层发送时间与日程保存值不一致。");
                }
                None => return Err("日程保存了外层发送时间，但本机归档记录缺失此时间，无法核实。"),
                _ => {}
            }
        }
        if self
            .outer_sender_id
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
            && self
                .outer_sender_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .is_some_and(|name| Some(name) != message.sender_name.as_deref())
        {
            return Err("未保存外层发送人标识，姓名已变或缺失，无法确认。");
        }
        if let Some(sender) = self.outer_sender_id.as_deref().filter(|s| !s.is_empty())
            && message.sender_id.as_deref() != Some(sender)
        {
            return Err("日程保存的外层发送人标识与归档不一致或归档缺失标识。");
        }
        match self.outer_direction.as_deref() {
            None | Some("" | "unknown") => {}
            Some("incoming") if message.direction == Direction::Incoming => {}
            Some("outgoing") if message.direction == Direction::Outgoing => {}
            _ => return Err("无法核实日程保存的外层收发方向。"),
        }
        Ok(message)
    }

    fn body(&self, message: &Message) -> Result<Body, &'static str> {
        let body = read_body(message, self.path())?;
        if self.image() != (body.kind == "image") {
            return Err("图片来源类型已变，未按时间或“[图片]”占位文字替代。");
        }
        if let Some(kind) = self.source_type.as_deref() {
            let expected = match kind {
                "text" => matches!(body.kind, "text" | "quote"),
                "quote" => body.kind == "quoted",
                "forward" => body.kind == "forwarded",
                "file_title" => body.kind == "file",
                "image" => body.kind == "image",
                _ => false,
            };
            if !expected
                || (body.kind != "image"
                    && self.source.as_deref().is_none_or(|s| s.trim().is_empty()))
            {
                return Err("总结来源类型、引用路径或保存的原话无法核实。");
            }
        }
        if self.path().is_some()
            && self.forward_id.as_deref().is_none_or(str::is_empty)
            && (body.ambiguous_inner || self.timestamp_ms.is_none() && body.ambiguous_minute)
        {
            return Err(
                "同一转发内无法排除同作者、同时间、同文条目，缺少可区分的原消息编号。请按保存的路径复查。",
            );
        }
        if self
            .message_kind
            .as_deref()
            .is_some_and(|kind| kind != body.kind)
            || self
                .attachment_name
                .as_deref()
                .is_some_and(|name| body.kind != "file" || name != body.text)
        {
            return Err("来源消息类型或附件名称已变，未使用同名内容代替。");
        }
        if self
            .forward_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .is_some_and(|id| Some(id) != body.forward_id.as_deref())
        {
            return Err("所选位置的转发原消息编号已变或缺失，未改用同文条目。");
        }
        if self.path().is_some()
            && self
                .source_sender_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .is_some_and(|saved| Some(saved) != body.sender.as_deref())
        {
            return Err("所选条目的作者与保存值不一致或缺失，未使用其他条目代替。");
        }
        let clock = if self.path().is_some() {
            body.time_ms
        } else {
            message.timestamp_ms
        };
        if self.timestamp_ms.is_some_and(|saved| Some(saved) != clock) {
            return Err("来源发送时间与保存值不一致或缺失，未改用同分钟的其他消息。");
        }
        if let Some(saved) = self.sent_at.as_deref().filter(|time| !time.is_empty()) {
            // Older agendas used the outer send time when the inner clock
            // was unavailable. Never present that fallback as the author's time.
            let actual = clock.or(message.timestamp_ms).and_then(china_time);
            if !actual.is_some_and(|actual| {
                saved == format!("{} +08:00", &actual[..16])
                    || saved == format!("{} +08:00", &actual[..19])
                    || saved == actual
            }) {
                return Err("来源时间与保存的北京时间不一致或无法核实。");
            }
        }
        if body.kind == "image" {
            if [self.source.as_deref(), self.excerpt.as_deref()]
                .into_iter()
                .flatten()
                .any(|value| !matches!(value.trim(), "" | "[图片]" | "图片"))
            {
                return Err("此图片来源保存的内容与消息类型不符，未显示其他图片。");
            }
            return Ok(body);
        }
        // Project sources keep the full text. Agenda references keep one
        // transformed line. Neither is permission to bind by substring.
        let changed = "精确来源的正文与生成日程时的摘录不一致，未搜索其他消息代替。";
        if self
            .source
            .as_ref()
            .is_some_and(|saved| saved != &body.text)
        {
            return Err(changed);
        }
        if let Some(excerpt) = self.excerpt.as_deref().filter(|s| !s.trim().is_empty()) {
            let matches = match self.action.as_deref() {
                Some("announce" | "move" | "cancel" | "review") => {
                    excerpt == body.text
                        || agenda_line_matches(
                            &body.text,
                            excerpt,
                            self.action.as_deref() == Some("review"),
                        )
                }
                _ => excerpt == body.text,
            };
            if !matches {
                return Err(changed);
            }
        }
        Ok(body)
    }

    fn path(&self) -> Option<&str> {
        self.nested_path.as_deref().filter(|s| !s.is_empty())
    }

    fn label(&self) -> &'static str {
        if self.snapshot() {
            return "选择快照";
        }
        if let Some(role) = self.statement() {
            return match role {
                Statement::Submission => "本人表示已交",
                Statement::PersonalRequest => "本人提出的要求",
                Statement::IncomingRequest if self.kind.as_deref() == Some("direct") => {
                    "对本人的要求"
                }
                Statement::IncomingRequest => "收到的分工要求",
            };
        }
        match self.action.as_deref() {
            Some("move") => "改期通知",
            Some("cancel") => "取消通知",
            Some("review") => "待核对的通知",
            Some("propose") => "提议",
            Some("confirm") => "确认",
            Some("details") => "补充说明",
            _ if self.image() => "图片依据",
            _ if self.message_kind.as_deref() == Some("file")
                || self.source_type.as_deref() == Some("file_title") =>
            {
                "文件消息"
            }
            _ if self.path() == Some("quote") => "引用原话",
            _ if self.source_type.is_some() => "总结来源",
            _ if self.path().is_some() => "转发原话",
            _ if self.selection_mode.is_some() => "所选原话",
            _ => "通知来源",
        }
    }
}

// Match Read-AgendaNotice's URL removal and 280 UTF-16 unit line limit.
// A URL in another line must never exempt the whole message from checking.
fn agenda_line_matches(text: &str, excerpt: &str, review: bool) -> bool {
    text.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        let mut clean = String::new();
        let mut start = 0;
        while let Some(pos) = lower[start..].find("http") {
            let pos = start + pos;
            clean.push_str(&line[start..pos]);
            start = pos + 4;
            if lower[pos..].starts_with("https://") || lower[pos..].starts_with("http://") {
                start = line[pos..]
                    .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>'))
                    .map_or(line.len(), |n| pos + n);
            } else {
                clean.push_str(&line[pos..start]);
            }
        }
        clean.push_str(&line[start..]);
        let line = clean.trim();
        let display = line.trim_start_matches(|c: char| !c.is_alphanumeric());
        line == excerpt
            || (excerpt.encode_utf16().count() == 280 && line.starts_with(excerpt))
            || (review
                && (display == excerpt
                    || excerpt.strip_suffix('…').is_some_and(|prefix| {
                        prefix.encode_utf16().count() == 68
                            && display.starts_with(prefix)
                            && display != prefix
                    })))
    })
}

pub(super) fn load(root: &Path, request: DocumentRequest) -> Document {
    anchor::load(root, request, None)
}

pub(super) fn review_files(
    root: &Path,
    request: DocumentRequest,
    only: Option<usize>,
) -> (Document, Vec<images::ViewItem>) {
    let mut review = files::Review::new(only);
    let images = images::candidates(&request, only);
    let document = anchor::load(root, request, Some(&mut review));
    let mut items: Vec<_> = review
        .verified
        .into_iter()
        .map(images::ViewItem::File)
        .collect();
    if let Some(gallery) = images::prepare(root, images, &document, only) {
        items.push(images::ViewItem::Pictures(gallery));
    }
    (document, items)
}

#[cfg(test)]
fn render(root: &Path, title: &str, timing: &str, origins: &[Origin]) -> String {
    load(root, DocumentRequest::new(title, timing, origins)).text
}

#[cfg(test)]
fn render_source(
    output: &mut String,
    origin: &Origin,
    archived: Result<Message, &'static str>,
    archive: Option<&Archive>,
) {
    let body = archived
        .as_ref()
        .map_err(|reason| *reason)
        .and_then(|message| origin.body(message));
    render_source_with_guide(
        output,
        origin,
        archived.as_ref().ok(),
        body.as_ref().map_err(|reason| *reason),
        archive,
        None,
    )
}

fn render_source_with_guide(
    output: &mut String,
    origin: &Origin,
    message: Option<&Message>,
    result: Result<&Body, &'static str>,
    archive: Option<&Archive>,
    guide: Option<&str>,
) {
    let sender = message
        .and_then(|message| message.sender_name.as_deref())
        .or(origin.outer_sender_name.as_deref())
        .or_else(|| message.and_then(|message| message.sender_id.as_deref()))
        .unwrap_or("发言人未知");
    let outer_time = origin
        .outer_timestamp_ms
        .or_else(|| message.and_then(|message| message.timestamp_ms))
        .and_then(china_time);
    let sent = outer_time
        .as_deref()
        .or_else(|| {
            origin
                .path()
                .is_none()
                .then_some(origin.sent_at.as_deref())
                .flatten()
        })
        .unwrap_or("发送时间未知");
    let _ = writeln!(output, "外层消息  {sender} · {sent}");
    if origin.snapshot() {
        let _ = writeln!(output, "本次选择的临时编号尚未关联归档，不能跳转到微信。");
        if origin.path().is_some() {
            let author = origin.source_sender_name.as_deref().unwrap_or("作者未知");
            let saved = origin.timestamp_ms.and_then(china_time);
            let time = saved
                .as_deref()
                .or(origin.sent_at.as_deref())
                .unwrap_or("原始时间未知");
            let _ = writeln!(output, "转发内发言  {author} · {time}");
        }
        let saved = origin
            .source
            .as_deref()
            .or(origin.excerpt.as_deref())
            .filter(|s| !s.trim().is_empty())
            .or(origin.attachment_name.as_deref())
            .unwrap_or("此条未保存可读文字，请查看选取时的材料。");
        let note = if origin.message_kind.as_deref() == Some("file") {
            "选取时的文件名（未核对文件内容）"
        } else {
            "选取时保存的内容"
        };
        let _ = writeln!(output, "\n{note}\n{saved}\n\n选择快照核对信息");
        render_identifiers(output, origin, None);
        return;
    }
    match result {
        Ok(body) => {
            match origin.statement() {
                Some(Statement::Submission) => {
                    output.push_str("本人在消息中表示已提交。送达和验收需另行核对。\n")
                }
                Some(Statement::IncomingRequest) if origin.kind.as_deref() != Some("direct") => {
                    output.push_str("仅凭消息里的“你”无法确认负责人，请核对收件人和上下文。\n")
                }
                _ => {}
            }
            if let Some(card) = body.card_title.as_deref() {
                let label = if body.kind == "quoted" {
                    "外层发言"
                } else {
                    "转发卡片"
                };
                let _ = writeln!(output, "{label}  {card}");
            }
            if origin.path().is_some() {
                let author = body
                    .sender
                    .as_deref()
                    .or(origin.source_sender_name.as_deref())
                    .unwrap_or("内层发言人未知");
                let original_time = body.time_ms.and_then(china_time).map(|time| {
                    if body.minute_only {
                        format!("{} 北京时间（仅到分钟）", &time[..16])
                    } else {
                        time
                    }
                });
                let inner_sent = original_time
                    .as_deref()
                    .unwrap_or("内层时间未从转发条目核实");
                let label = if body.kind == "quoted" {
                    "被引用的发言"
                } else {
                    "转发内发言"
                };
                let _ = writeln!(output, "{label}  {author} · {inner_sent}");
            }
            if body.kind == "image" {
                output.push_str(
                    "\n本机图片依据，按来源编号查看。相同时间和“[图片]”占位文字不能区分图片。\n",
                );
            } else if body.kind == "file" {
                let _ = writeln!(output, "\n本机归档文件名（未读取文档正文）\n{}", body.text);
            } else {
                let _ = writeln!(output, "\n本机归档原文\n{}", body.text);
            }
            if let Some(quote) = body.quote.as_deref() {
                let _ = writeln!(output, "\n通知中的引用\n{quote}");
            }
            if body.kind == "image" {
                if guide.is_none() {
                    output.push_str("微信气泡和高亮未核实。\n");
                }
            } else if body.kind == "quoted" {
                let _ = writeln!(
                    output,
                    "\n微信查找  按外层发言人和时间查找引用消息，再核对引用中的作者和内容。仅能核对此处的引用副本。"
                );
            } else if origin.path().is_some() {
                let _ = writeln!(
                    output,
                    "\n微信查找  在该会话按外层发送人和时间查找卡片，再核对内层原文；不能仅凭卡片标题认定。"
                );
            } else if body.kind == "file" {
                output.push_str("\n微信查找  在原会话的文件记录中核对发送人、发送时间和完整文件名。同名不能证明文件相同。\n");
            } else if let Some(phrase) = body.text.lines().find(|line| !line.trim().is_empty()) {
                let phrase: String = phrase.trim().chars().take(36).collect();
                let _ = writeln!(
                    output,
                    "\n微信查找  会话内搜索「{phrase}」，再核对发送人、时间及全文。"
                );
            }
        }
        Err(reason) => {
            if origin.path().is_some() {
                if let Some(author) = origin.source_sender_name.as_deref() {
                    let saved_time = origin.timestamp_ms.and_then(china_time);
                    let time = saved_time
                        .as_deref()
                        .or(origin.sent_at.as_deref())
                        .unwrap_or("时间未知");
                    let _ = writeln!(output, "保存的作者和时间（未核实）  {author} · {time}");
                }
                let target = if origin.path() == Some("quote") {
                    "引用消息"
                } else {
                    "转发卡片"
                };
                let _ = writeln!(
                    output,
                    "微信核对  在该会话按外层发送人和时间查找{target}，本次未成功读回明细，不能认定已匹配。"
                );
            }
            let _ = writeln!(output, "{reason}");
            if let Some(saved) = origin.source.as_deref().filter(|s| !s.trim().is_empty()) {
                let _ = writeln!(output, "\n建立事项时保存的内容（当前未核实）\n{saved}");
            } else if let Some(excerpt) = origin.excerpt.as_deref().filter(|s| !s.is_empty()) {
                let _ = writeln!(output, "\n生成日程时的摘录\n{excerpt}");
            }
        }
    }
    if let Some(guide) = guide {
        output.push_str(guide);
    }
    if let Some(message) = message.filter(|_| result.is_ok() && !origin.image()) {
        render_minute_matches(output, message, archive, origin.selection_mode.is_none());
    } else if !origin.image() {
        let _ = writeln!(
            output,
            "同分钟归档核对未完成：来源未精确读回，不能判断是否有相同消息。"
        );
    }
    let _ = writeln!(output, "\n归档核对信息（仅供本机定位）");
    render_identifiers(output, origin, message);
}

fn render_identifiers(output: &mut String, origin: &Origin, message: Option<&Message>) {
    for (label, value) in [
        ("账号标识", origin.account.as_deref()),
        ("会话标识", origin.conversation_id.as_deref()),
        (
            if origin.snapshot() {
                "快照内消息标识"
            } else {
                "外层消息标识"
            },
            origin.message_id.as_deref(),
        ),
    ] {
        let _ = writeln!(
            output,
            "{label}：{}",
            value
                .filter(|s| !s.is_empty())
                .unwrap_or("缺失，无法精确定位")
        );
    }
    if let Some(selection) = &origin.selection_id {
        let _ = writeln!(output, "本次选择标识（仅快照内有效）：{selection}");
    }
    if origin.path() == Some("quote") {
        let _ = writeln!(output, "引用路径：quote（位于上述外层消息内）");
    } else if let Some(path) = origin.path() {
        let _ = writeln!(output, "转发明细路径：{path}（位于上述外层消息内）");
        if let Ok(slots) = record::positions(path) {
            let route = slots
                .iter()
                .map(|slot| format!("第 {} 条", slot + 1))
                .collect::<Vec<_>>()
                .join(" → ");
            let _ = writeln!(
                output,
                "按{}顺序打开外层卡片 → {route}（图片、文件和缺失条目也占位置）",
                if origin.snapshot() {
                    "快照"
                } else {
                    "归档"
                }
            );
        }
        if let Some(id) = origin.forward_id.as_deref().filter(|s| !s.is_empty()) {
            let _ = writeln!(output, "保存的内层原消息标识：{id}");
        }
    }
    if let Some(timestamp) = origin
        .outer_timestamp_ms
        .or_else(|| message.and_then(|m| m.timestamp_ms))
    {
        let _ = writeln!(output, "外层时间戳（毫秒）：{timestamp}");
    }
}

#[derive(PartialEq, Eq)]
enum OuterContent {
    Text(String, Option<String>),
    ForwardTitle(String),
    FileName(String),
}

impl OuterContent {
    fn matches(&self, message: &Message) -> bool {
        let Some(candidate) = outer_content(message) else {
            return false;
        };
        match (self, &candidate) {
            // A plain message can also display just the file name.
            (Self::FileName(name), Self::Text(text, None))
            | (Self::Text(text, None), Self::FileName(name)) => text.to_lowercase() == *name,
            _ => *self == candidate,
        }
    }
}

fn normalized(text: &str) -> String {
    // The UIA helper folds whitespace, so count its possible collisions here.
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn outer_content(message: &Message) -> Option<OuterContent> {
    if let Some(card) = structured_text(message).filter(|card| card.kind == "合并转发") {
        return Some(OuterContent::ForwardTitle(normalized(
            card.title.as_deref().unwrap_or(""),
        )));
    }
    let body = read_body(message, None).ok()?;
    if body.kind == "file" {
        // Native rows can show only the name, not the digest. Distinct
        // attachment contents do not disambiguate two such visible rows.
        return Some(OuterContent::FileName(
            normalized(&body.text).to_lowercase(),
        ));
    }
    Some(OuterContent::Text(
        normalized(&body.text),
        body.quote.as_deref().map(normalized),
    ))
}

// Local media enrichment changes quality/MIME after the message was saved.
// It must not mask changes to the original message, sender, or media binding.
fn same_record(a: &Message, b: &Message) -> bool {
    a.id == b.id
        && a.account_id == b.account_id
        && a.conversation_id == b.conversation_id
        && a.timestamp_ms == b.timestamp_ms
        && a.sender_id == b.sender_id
        && a.sender_name == b.sender_name
        && a.direction == b.direction
        && a.kind == b.kind
        && a.text == b.text
        && a.sequence == b.sequence
        && a.media
            .iter()
            .map(|m| (&m.id, &m.locator))
            .eq(b.media.iter().map(|m| (&m.id, &m.locator)))
}

fn same_sender(a: &Message, b: &Message) -> bool {
    a.sender_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty() && Some(id) == b.sender_id.as_deref())
        || a.sender_name
            .as_deref()
            .zip(b.sender_name.as_deref())
            .is_some_and(|(a, b)| {
                !a.trim().is_empty() && a.split_whitespace().eq(b.split_whitespace())
            })
}

fn render_minute_matches(
    output: &mut String,
    message: &Message,
    archive: Option<&Archive>,
    include_context: bool,
) {
    let Some(timestamp) = message.timestamp_ms else {
        let _ = writeln!(
            output,
            "同分钟归档核对未完成：缺少外层发送时间，无法划定查询分钟。"
        );
        return;
    };
    let Some(content) = outer_content(message) else {
        let _ = writeln!(output, "同分钟归档核对未完成：无法读取外层正文或转发标题。");
        return;
    };
    if !same_sender(message, message) {
        let _ = writeln!(
            output,
            "同分钟归档核对未完成：缺少外层发送人标识和姓名，无法判断是否为同一发送人。"
        );
        return;
    }
    let Some(archive) = archive else {
        let _ = writeln!(output, "同分钟归档核对未完成：本机归档暂不可读。");
        return;
    };
    let minute =
        match archive.minute_messages(&message.account_id, &message.conversation_id, timestamp) {
            Ok(minute) => minute,
            Err(_) => {
                let _ = writeln!(
                    output,
                    "同分钟归档核对失败：未能完整读取该分钟，不能判断是否存在相同消息。"
                );
                return;
            }
        };
    let selected = minute
        .messages
        .iter()
        .find(|candidate| candidate.id == message.id);
    if selected.is_some_and(|candidate| !same_record(message, candidate)) {
        let _ = writeln!(
            output,
            "同分钟归档核对失败：两次读取间当前外层消息发生变化，请重新打开原文核对。"
        );
        return;
    }
    let present = selected.is_some();
    if !present && !minute.truncated {
        let _ = writeln!(
            output,
            "同分钟归档核对失败：当前外层消息不在该分钟的查询结果内，须核对归档时间。"
        );
        return;
    }
    let matching: Vec<_> = minute
        .messages
        .iter()
        .filter(|candidate| same_sender(message, candidate) && content.matches(candidate))
        .collect();
    let criterion = match content {
        OuterContent::Text(..) => "同正文",
        OuterContent::ForwardTitle(..) => "同转发标题（内层内容可能不同）",
        OuterContent::FileName(..) => "同文件名（附件内容可能不同）",
    };
    let _ = writeln!(
        output,
        "同分钟归档核对：同会话、同发送人标识或同显示姓名、{criterion}，{}命中 {} 条。",
        if minute.truncated {
            "已检查范围内"
        } else {
            "归档中"
        },
        matching.len()
    );
    if minute.truncated {
        let _ = writeln!(
            output,
            "该分钟超过 {MINUTE_LIMIT} 条消息，仅检查前 {MINUTE_LIMIT} 条；命中数是下限，不能认定唯一。"
        );
        if !present {
            let _ = writeln!(output, "检查范围尚未包含当前外层消息，其精确标识见上方。");
        }
    }
    if matching.len() > 1 {
        let _ = writeln!(
            output,
            "微信客户端若只显示到分钟，无法仅凭发送人、分钟与正文、转发标题或文件名唯一认定。"
        );
        if include_context {
            render_previous(output, message, archive);
        }
        if matching
            .iter()
            .filter(|m| {
                m.timestamp_ms.map(|t| t.div_euclid(1_000)) == Some(timestamp.div_euclid(1_000))
            })
            .count()
            > 1
        {
            let _ = writeln!(
                output,
                "其中存在相同显示秒的消息，秒级时间也不能区分，须用消息标识区别归档记录。"
            );
        }
    }
    if include_context && (matching.len() > 1 || minute.truncated) {
        let _ = writeln!(output, "归档中的相同候选（以下标识仅用于本机核对）：");
        for candidate in matching.iter().take(12) {
            let time = candidate
                .timestamp_ms
                .and_then(china_time)
                .unwrap_or_else(|| "时间未知".into());
            let _ = writeln!(
                output,
                "• {}{time} · 外层消息标识：{} · 发送人标识：{}",
                if candidate.id == message.id {
                    "本条 · "
                } else {
                    ""
                },
                candidate.id,
                candidate
                    .sender_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("未知")
            );
        }
        if matching.len() > 12 {
            let _ = writeln!(output, "另有 {} 条命中未逐条展开。", matching.len() - 12);
        }
    }
}

fn render_previous(output: &mut String, message: &Message, archive: &Archive) {
    let previous =
        match archive.previous(&message.account_id, &message.conversation_id, &message.id) {
            Ok(Some(previous)) => previous,
            Ok(None) => {
                let _ = writeln!(
                    output,
                    "归档中的上一条：未取得该会话中更早的归档消息，暂无上下文线索。"
                );
                return;
            }
            Err(_) => {
                let _ = writeln!(
                    output,
                    "归档中的上一条：读取失败，暂无上下文线索；未改用其他消息代替。"
                );
                return;
            }
        };
    let sender = previous
        .sender_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or(previous
            .sender_id
            .as_deref()
            .filter(|s| !s.trim().is_empty()))
        .unwrap_or("发言人未知");
    let time = previous
        .timestamp_ms
        .and_then(china_time)
        .unwrap_or_else(|| "发送时间未知".into());
    let _ = writeln!(
        output,
        "\n归档中的上一条（当前来源的人工核对线索）：{sender} · {time}"
    );
    let visible = if let Some(card) = structured_text(&previous) {
        card.title
            .filter(|title| !title.trim().is_empty())
            .map(|title| format!("{}：{title}", card.kind))
    } else if previous.kind == MessageKind::Image {
        Some("[图片]（无文字摘录）".into())
    } else {
        previous
            .text
            .as_deref()
            .filter(|text| !text.trim().is_empty() && !text.trim_start().starts_with('<'))
            .map(str::to_owned)
    };
    if let Some(visible) = visible {
        let single_line = visible.split_whitespace().collect::<Vec<_>>().join(" ");
        let excerpt: String = single_line.chars().take(80).collect();
        let _ = writeln!(
            output,
            "{excerpt}{}",
            if single_line.chars().count() > 80 {
                "…"
            } else {
                ""
            }
        );
    } else {
        let _ = writeln!(output, "该消息没有可读摘录或标题，未显示原始数据。");
    }
}

struct Body {
    kind: &'static str,
    forward_id: Option<String>,
    ambiguous_inner: bool,
    ambiguous_minute: bool,
    minute_only: bool,
    text: String,
    card_title: Option<String>,
    sender: Option<String>,
    time_ms: Option<i64>,
    quote: Option<String>,
}

impl Body {
    fn plain(text: String) -> Self {
        Self {
            kind: "text",
            forward_id: None,
            ambiguous_inner: false,
            ambiguous_minute: false,
            minute_only: false,
            text,
            card_title: None,
            sender: None,
            time_ms: None,
            quote: None,
        }
    }
}

fn read_body(message: &Message, path: Option<&str>) -> Result<Body, &'static str> {
    if message.kind == MessageKind::Image {
        if path.is_some() || message.text.as_deref().is_some_and(record::recalled) {
            return Err("图片不是指定的外层消息，或已被撤回。");
        }
        let mut body = Body::plain("[图片]".into());
        body.kind = "image";
        return Ok(body);
    }
    if message.kind == MessageKind::Other && message.text.as_deref().is_some_and(record::recalled) {
        return Err("此位置现为撤回提示，原消息已无法核实。");
    }
    if path == Some("quote") {
        record::verify_quote(message.text.as_deref().unwrap_or(""))?;
        let card = structured_text(message)
            .filter(|card| card.kind == "引用")
            .ok_or("无法核实外层引用消息。")?;
        let record = card
            .records
            .into_iter()
            .find(|row| row.nested_path.as_deref() == path)
            .ok_or("未找到所选引用。")?;
        let mut body = Body::plain(record.text.ok_or("引用正文不可读。")?);
        body.kind = "quoted";
        body.sender = record.sender_name;
        body.time_ms = record.time_ms;
        body.card_title = card.title;
        return Ok(body);
    }
    if let Some(path) = path {
        let metadata = record::verify(message.text.as_deref().unwrap_or(""), path)?;
        let card = structured_text(message)
            .filter(|card| card.kind == "合并转发")
            .ok_or("本机未能解析这张转发卡片。")?;
        let record = card
            .records
            .iter()
            .find(|row| row.nested_path.as_deref() == Some(path))
            .or(metadata.inline.as_ref())
            .ok_or("归档卡片中找不到这条转发明细。")?;
        let displayed = metadata.displayed_time.as_deref();
        let time_ms = record
            .time_ms
            .or_else(|| displayed.and_then(record::local_time));
        let minute_only = record.time_ms.is_none()
            && time_ms.is_some()
            && displayed.is_some_and(|s| s.matches(':').count() == 1);
        // Old agenda references saved only the minute. Two copies in that
        // minute cannot be distinguished by the seconds in today's archive.
        // Direct CDATA children are absent from the shared flat list.
        // Their uniqueness needs the saved inner ID, not a list search.
        let mut ambiguous_inner = metadata.inline.is_some();
        let mut ambiguous_minute = false;
        for other in card.records.iter().filter(|other| {
            other.nested_path != record.nested_path
                && other.sender_name == record.sender_name
                && other.text == record.text
        }) {
            let same_minute = time_ms
                .zip(other.time_ms)
                .is_none_or(|(a, b)| a.div_euclid(60_000) == b.div_euclid(60_000));
            ambiguous_minute |= same_minute;
            ambiguous_inner |= other.time_ms.is_none()
                || time_ms.is_none()
                || time_ms == other.time_ms
                || minute_only && same_minute;
        }
        return Ok(Body {
            kind: "forwarded",
            forward_id: metadata.id,
            ambiguous_inner,
            ambiguous_minute,
            minute_only,
            text: record
                .text
                .clone()
                .ok_or("归档中只有这条转发的条目或附件说明。")?,
            card_title: card.title,
            sender: record.sender_name.clone(),
            time_ms,
            quote: metadata.quote,
        });
    }
    if let Some(content) = message.text.as_ref().filter(|text| {
        !text.trim().is_empty()
            && (message.kind == MessageKind::Text
                || message.kind == MessageKind::Other && !text.trim_start().starts_with('<'))
    }) {
        let mut result = Body::plain(content.clone());
        if message.kind == MessageKind::Other {
            result.kind = "other";
        }
        return Ok(result);
    }
    if let Some(mut quote) = structured_text(message).filter(|card| card.kind == "引用")
        && let Some(title) = quote.title.take()
    {
        let mut result = Body::plain(title);
        result.kind = "quote";
        result.quote = quote.records.into_iter().next().and_then(|row| row.text);
        return Ok(result);
    }
    if message.kind == MessageKind::Other
        && let Some(name) = message.text.as_deref().and_then(record::file_title)
    {
        let mut file = Body::plain(name);
        file.kind = "file";
        return Ok(file);
    }
    Err("本机归档中没有这条通知的可读正文。")
}

pub(super) fn china_time(ms: i64) -> Option<String> {
    let ticks = ms
        .checked_add(11_644_473_600_000 + 8 * 60 * 60 * 1_000)?
        .checked_mul(10_000)?;
    let ticks = u64::try_from(ticks).ok()?;
    let mut time = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(
            &FILETIME {
                dwLowDateTime: ticks as u32,
                dwHighDateTime: (ticks >> 32) as u32,
            },
            &mut time,
        )
        .ok()?;
    }
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} 北京时间",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::store::Store;
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    const MINUTE: i64 = 1_700_000_000_000 / 60_000 * 60_000;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(messages: &[Message]) -> Self {
            static SERIAL: AtomicUsize = AtomicUsize::new(0);
            let root = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(".tmp/tests")
                .join(format!(
                    "origin-{}-{}-{}",
                    std::process::id(),
                    crate::domain::now_ms(),
                    SERIAL.fetch_add(1, Ordering::Relaxed),
                ));
            assert!(!root.exists());
            let fixture = Self(root);
            let mut store = Store::open(&fixture.0).unwrap();
            let conversations: std::collections::BTreeSet<_> = messages
                .iter()
                .map(|message| (message.account_id.clone(), message.conversation_id.clone()))
                .collect();
            store
                .save_conversations(
                    &conversations
                        .into_iter()
                        .map(|(account_id, id)| crate::domain::Conversation {
                            display_name: format!("合成会话-{id}"),
                            account_id,
                            id,
                            kind: crate::domain::ConversationKind::Group,
                            identity_verified: true,
                        })
                        .collect::<Vec<_>>(),
                )
                .unwrap();
            let tx = store.conn.transaction().unwrap();
            for message in messages {
                tx.execute("INSERT INTO messages(account,conversation,id,ts,seq,json,observed) VALUES(?1,?2,?3,?4,?5,?6,0)",
                    rusqlite::params![message.account_id, message.conversation_id, message.id, message.timestamp_ms,
                        message.sequence, serde_json::to_string(message).unwrap()]).unwrap();
            }
            tx.commit().unwrap();
            fixture
        }

        fn modify(&self, sql: &str) {
            let store = Store::open(&self.0).unwrap();
            store.conn.execute_batch(sql).unwrap();
        }

        fn render(&self, origins: &[Origin]) -> String {
            render(&self.0, "合成事项", "时间线索", origins)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let boundary = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp/tests");
            assert!(
                self.0.starts_with(boundary)
                    && self
                        .0
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("origin-")
            );
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn plain(id: &str, offset: i64) -> Message {
        Message {
            account_id: "test-account".into(),
            conversation_id: "test-chat".into(),
            id: id.into(),
            sender_id: Some("sender".into()),
            sender_name: Some("通知人".into()),
            timestamp_ms: Some(MINUTE + offset),
            sequence: None,
            direction: Direction::Incoming,
            kind: MessageKind::Text,
            text: Some("同一通知正文\n请核对日期".into()),
            media: vec![],
        }
    }

    fn reference(message: &Message, path: Option<&str>) -> Origin {
        Origin {
            account: Some(message.account_id.clone()),
            conversation_id: Some(message.conversation_id.clone()),
            message_id: Some(message.id.clone()),
            outer_timestamp_ms: message.timestamp_ms,
            nested_path: path.map(str::to_owned),
            group: Some("合成来源".into()),
            excerpt: Some(
                read_body(message, path)
                    .map(|body| body.text)
                    .unwrap_or_else(|_| "生成时摘录".into()),
            ),
            ..Origin::default()
        }
    }

    #[test]
    fn saved_project_evidence_rejects_edited_revoked_and_reassigned_rows() {
        let original = plain("project", 1_100);
        let saved = serde_json::json!({
            "account": original.account_id, "conversation_id":original.conversation_id,
            "message_id":original.id, "timestamp_ms":original.timestamp_ms,
            "outer_timestamp_ms":original.timestamp_ms, "outer_sender_id":"sender",
            "outer_direction":"incoming", "source":original.text, "excerpt":original.text,
            "message_kind":"text", "kind":"group"
        });
        for (kind, changed) in [
            (MessageKind::Text, "同一通知正文\n请核对日期，时间改到明年"),
            (
                MessageKind::Other,
                "<sysmsg type='revokemsg'><revokemsg><replacemsg>撤回了一条消息</replacemsg></revokemsg></sysmsg>",
            ),
            (MessageKind::Other, "通知人撤回了一条消息"),
        ] {
            let mut replaced = original.clone();
            replaced.kind = kind;
            replaced.text = Some(changed.into());
            let fixture = Fixture::new(&[replaced]);
            let origin: Origin = serde_json::from_value(saved.clone()).unwrap();
            let doc = load(&fixture.0, DocumentRequest::new("项目", "", &[origin]));
            assert!(doc.sources[0].navigation_payload().is_none());
            assert!(!doc.text.contains("本机归档原文"));
            assert!(doc.text.contains(original.text.as_deref().unwrap()));
            if changed.contains("撤回") {
                assert!(doc.text.contains("撤回"));
            }
            assert!(!doc.text.contains(changed));
        }
        let fixture = Fixture::new(&[original]);
        for (field, value) in [
            ("timestamp_ms", serde_json::json!(MINUTE + 1_101)),
            ("sent_at", "2023-11-15 06:12 +08:00".into()),
            ("kind", "direct".into()),
            ("message_kind", "quote".into()),
            ("nested_path", "/0".into()),
        ] {
            let mut item = saved.clone();
            item[field] = value;
            let origin: Origin = serde_json::from_value(item).unwrap();
            assert!(
                load(&fixture.0, DocumentRequest::new("项目", "", &[origin])).sources[0]
                    .navigation_payload()
                    .is_none(),
                "{field}"
            );
        }
    }

    #[test]
    fn saved_agenda_excerpt_does_not_accept_a_contradiction_beside_a_link() {
        let mut message = plain("link", 1_000);
        message.text = Some("【测验】 https://example.org/notice 时间改为周六\n地点不变".into());
        let fixture = Fixture::new(&[message.clone()]);
        let mut origin = reference(&message, None);
        origin.action = Some("move".into());
        for (line, valid) in [
            ("【测验】  时间改为周六", true),
            ("【测验】  时间改为周五", false),
            ("时间改为周六", false),
            ("…", false),
        ] {
            origin.excerpt = Some(line.into());
            let doc = load(
                &fixture.0,
                DocumentRequest::new("测验", "", &[origin.clone()]),
            );
            assert_eq!(
                doc.sources[0].navigation_payload().is_some(),
                valid,
                "{line}"
            );
            assert_eq!(doc.text.contains("本机归档原文"), valid);
        }
    }

    #[test]
    fn saved_nested_forward_checks_path_ancestry_leaf_id_time_and_author() {
        let mut card = plain("card", 2_000);
        card.kind = MessageKind::Other;
        let xml = concat!(
            "<msg><appmsg><type>19</type><title>两条记录</title><recorditem><![CDATA[",
            "<recordinfo><datalist count='2'><dataitem datatype='2'/><dataitem datatype='17'>",
            "<recordinfo><datalist count='2'>",
            "<dataitem datatype='1'><sourcename>原作者</sourcename><srcMsgCreateTime>1699996400</srcMsgCreateTime>",
            "<messageuuid>abc</messageuuid><datadesc>交作业</datadesc></dataitem>",
            "<dataitem datatype='1'><sourcename>原作者</sourcename><srcMsgCreateTime>1699996400</srcMsgCreateTime>",
            "<messageuuid>def</messageuuid><datadesc>交作业</datadesc></dataitem>",
            "</datalist></recordinfo></dataitem></datalist></recordinfo>]]></recorditem></appmsg></msg>"
        );
        card.text = Some(xml.into());
        let saved = serde_json::json!({
            "account":card.account_id,"conversation_id":card.conversation_id,"message_id":card.id,
            "outer_timestamp_ms":card.timestamp_ms,"outer_sender_id":"sender","outer_direction":"incoming",
            "source_sender_name":"原作者","timestamp_ms":1699996400000_i64,"sent_at":"2023-11-15 05:13 +08:00",
            "nested_path":"/1/0","source":"交作业","excerpt":"交作业","message_kind":"forwarded","forward_id":"uuid:abc"
        });
        let read = |fixture: &Fixture, value: serde_json::Value| {
            let task: crate::sidebar::Task =
                serde_json::from_value(serde_json::json!({"title":"作业","origins":[value]}))
                    .unwrap();
            load(&fixture.0, task.origin_request())
        };
        let fixture = Fixture::new(&[card.clone()]);
        let doc = read(&fixture, saved.clone());
        assert!(doc.sources[0].navigation_payload().is_some());
        assert!(doc.text.contains("第 2 条 → 第 1 条"));
        let mut legacy = saved.clone();
        legacy["forward_id"] = serde_json::Value::Null;
        let doc = read(&fixture, legacy);
        assert!(doc.sources[0].navigation_payload().is_none());
        assert!(doc.text.contains("缺少可区分的原消息编号"));
        for (field, value) in [
            ("nested_path", "/1/1".into()),
            ("nested_path", "/01/0".into()),
            ("timestamp_ms", serde_json::json!(1699996401000_i64)),
            ("forward_id", "uuid:ABC".into()),
            ("source_sender_name", "同名者".into()),
        ] {
            let mut changed = saved.clone();
            changed[field] = value;
            let doc = read(&fixture, changed);
            assert!(doc.sources[0].navigation_payload().is_none(), "{field}");
            assert!(!doc.text.contains("本机归档原文"));
        }
        for changed in [
            xml.replacen("count='2'", "count='3'", 1),
            xml.replacen("<messageuuid>abc</messageuuid>", "", 1),
            xml.replacen("<sourcename>原作者</sourcename>", "", 1),
            xml.replacen("<srcMsgCreateTime>1699996400</srcMsgCreateTime>", "", 1),
            xml.replacen("</datalist>", "</datalist><datalist/>", 1),
        ] {
            card.text = Some(changed);
            let fixture = Fixture::new(&[card.clone()]);
            let doc = read(&fixture, saved.clone());
            assert!(doc.sources[0].navigation_payload().is_none());
            assert!(!doc.text.contains("本机归档原文"));
            assert!(doc.text.contains("交作业"));
        }
    }

    #[test]
    fn summary_sources_preserve_the_outer_chat_and_the_exact_quoted_speaker() {
        let mut message = plain("outer-reply", 2_000);
        message.kind = MessageKind::Other;
        let xml = concat!(
            "<msg><appmsg><type>57</type><title>以下周一为准</title><refermsg>",
            "<type>1</type><displayname>原作者</displayname><createtime>1699996400</createtime>",
            "<content>原定周五</content></refermsg></appmsg></msg>"
        );
        message.text = Some(xml.into());
        let fixture = Fixture::new(&[message.clone()]);
        let evidence = serde_json::json!({
            "account_id": message.account_id, "conversation_id": message.conversation_id,
            "conversation_name":"测试群", "message_id":message.id,
            "outer_timestamp_ms":message.timestamp_ms, "outer_sender_id":message.sender_id,
            "outer_direction":"incoming", "source_sender_name":"原作者",
            "source_timestamp_ms":1699996400000_i64, "source_type":"quote",
            "nested_path":"quote","quote":"原定周五"
        });
        let read = |value| {
            let origin: Origin = serde_json::from_value(value).unwrap();
            load(&fixture.0, DocumentRequest::new("日程总结", "", &[origin]))
        };
        let doc = read(evidence.clone());
        let payload = doc.sources[0].navigation_payload().unwrap();
        assert_eq!(payload["message_id"], "outer-reply");
        assert_eq!(payload["text"], "以下周一为准");
        assert_eq!(payload["inner_text"], "原定周五");
        assert!(doc.text.contains("引用原话 · 测试群"));
        assert!(
            doc.text
                .contains("被引用的发言  原作者 · 2023-11-15 05:13:20")
        );
        assert!(doc.text.contains("引用路径：quote"));
        assert!(!doc.text.contains("转发卡片"));
        for (field, value) in [
            ("source_type", "forward".into()),
            ("nested_path", "/0".into()),
            ("quote", "原定周六".into()),
            ("source_sender_name", "外层作者".into()),
            ("source_timestamp_ms", serde_json::json!(1699996401000_i64)),
        ] {
            let mut stale = evidence.clone();
            stale[field] = value;
            assert!(
                read(stale).sources[0].navigation_payload().is_none(),
                "{field}"
            );
        }
        message.text = Some(xml.replace("</refermsg>", "</refermsg><refermsg/>"));
        assert!(read_body(&message, Some("quote")).is_err());
    }

    #[test]
    fn minute_precision_cannot_disambiguate_another_second_or_order_a_revision() {
        let original = plain("notice", 1_000);
        let mut card = plain("older-card", 9_000);
        card.kind = MessageKind::Other;
        let xml = concat!(
            "<msg><appmsg><type>19</type><title>作业群</title><recordinfo><datalist>",
            "<dataitem datatype='1'><sourcename>老师</sourcename><sourcetime>2023-11-15 06:13</sourcetime>",
            "<datadesc>截止时间有变</datadesc></dataitem>",
            "</datalist></recordinfo></appmsg></msg>"
        );
        card.text = Some(xml.into());
        let mut selected = reference(&card, Some("/0"));
        selected.sent_at = Some("2023-11-15 06:13 +08:00".into());
        selected.source_sender_name = Some("老师".into());
        let fixture = Fixture::new(&[original.clone(), card.clone()]);
        let doc = load(
            &fixture.0,
            DocumentRequest::new("通知", "", &[selected.clone(), reference(&original, None)]),
        );
        assert!(doc.text.contains("06:13 北京时间（仅到分钟）"));
        assert!(doc.latest().is_err() && doc.text.contains("无法判定先后"));
        let leaf = |t| {
            format!(
                "<dataitem datatype='1'><sourcename>老师</sourcename><srcMsgCreateTime>{t}</srcMsgCreateTime><datadesc>截止时间有变</datadesc></dataitem>"
            )
        };
        card.text = Some(format!(
            "<msg><appmsg><type>19</type><title>测试群</title><recordinfo><datalist>{}{}</datalist></recordinfo></appmsg></msg>",
            leaf(1_700_000_000),
            leaf(1_700_000_001)
        ));
        assert!(selected.body(&card).is_err());
        selected.timestamp_ms = Some(1_700_000_000_000);
        assert!(selected.body(&card).is_ok());
        selected.nested_path = Some("/1".into());
        assert!(selected.body(&card).is_err());
    }

    #[test]
    fn selection_snapshot_cannot_rebind_to_an_identical_archive_row() {
        let message = plain("temporary", 1_000);
        let fixture = Fixture::new(&[message.clone()]);
        let input = serde_json::json!({"title":"临时选择","origins":[{
            "account":message.account_id,"conversation_id":message.conversation_id,
            "message_id":message.id,"outer_timestamp_ms":message.timestamp_ms,
            "selection_mode":"snapshot","selection_id":"sample-session",
            "source":message.text
        }]});
        let task: crate::sidebar::Task = serde_json::from_value(input).unwrap();
        let doc = load(&fixture.0, task.origin_request());
        assert!(doc.latest().is_err() && doc.sources[0].navigation_payload().is_none());
        assert!(doc.text.contains("临时编号尚未关联归档") && doc.text.contains("sample-session"));
        assert!(
            doc.text.contains(message.text.as_deref().unwrap())
                && !doc.text.contains("本机归档原文")
        );
    }

    #[test]
    fn submission_notes_do_not_assert_receipt_or_promote_quoted_or_conditional_words() {
        let mut source = Origin {
            outer_direction: Some("outgoing".into()),
            message_kind: Some("text".into()),
            kind: Some("direct".into()),
            ..Default::default()
        };
        for text in ["我已提交本周周报", "已交", "已提交。"] {
            source.source = Some(text.into());
            assert_eq!(source.label(), "本人表示已交");
        }
        for text in [
            "我没交",
            "我已提交了吗？",
            "已提交的周报请再补充风险",
            "我已提交初稿，还需要补充材料",
            "如果我已交",
        ] {
            source.source = Some(text.into());
            assert!(source.statement().is_none(), "{text}");
        }
        source.source = Some("我已提交本周周报".into());
        source.nested_path = Some("/0".into());
        assert!(source.statement().is_none());
        source.nested_path = None;
        source.outer_direction = Some("incoming".into());
        assert!(source.statement().is_none());
        source.source = Some("请你负责周报".into());
        assert_eq!(source.label(), "对本人的要求");
        source.kind = Some("group".into());
        assert_eq!(source.label(), "收到的分工要求");
    }

    #[test]
    #[ignore = "uses the current project release CLI and PowerShell, synthetic archive only"]
    fn created_material_round_trip_distinguishes_submission_requirement_and_snapshot() {
        use crate::sidebar::navigation::{Choice, Outcome, resolve};
        use std::os::windows::process::CommandExt;
        let mut request = plain("request", 1_000);
        request.text = Some("请你负责本周周报，周五交给我".into());
        let mut mine = plain("mine", 7_000);
        mine.text = Some("我的要求是周报补充风险清单".into());
        mine.direction = Direction::Outgoing;
        mine.sender_name = Some("本人".into());
        mine.sender_id = Some("test-account".into());
        let mut done = plain("done", 9_000);
        done.text = Some("我已提交本周周报".into());
        done.direction = Direction::Outgoing;
        done.sender_name = Some("本人".into());
        done.sender_id = Some("test-account".into());
        let mut card = plain("forward", 5_000);
        card.kind = MessageKind::Other;
        card.text = Some(concat!(
            "<msg><appmsg><type>19</type><title>原始分工</title><recordinfo><datalist count='2'>",
            "<dataitem datatype='2'/><dataitem datatype='17'><![CDATA[<recordinfo><datalist count='2'>",
            "<dataitem datatype='8'><datatitle>未下载.pdf</datatitle></dataitem>",
            "<dataitem datatype='1'><sourcename>原作者</sourcename><messageuuid>inner-id</messageuuid>",
            "<srcMsgCreateTime>1699996400</srcMsgCreateTime><datadesc>周报写进度和风险</datadesc></dataitem>",
            "</datalist></recordinfo>]]></dataitem></datalist></recordinfo></appmsg></msg>"
        ).into());
        let mut unrelated = plain("unselected", 3_000);
        unrelated.text = Some("不应展示的未选中邻近消息".into());
        let fixture = Fixture::new(&[request.clone(), unrelated, card.clone(), mine, done]);
        fs::write(
            fixture.0.join("snapshot.json"),
            serde_json::to_vec(&[request, card]).unwrap(),
        )
        .unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let output = std::process::Command::new("pwsh.exe")
            .args(["-NoProfile", "-NonInteractive", "-File"])
            .arg(root.join("tests/sidebar-origin-material.ps1"))
            .arg("-DataDirectory")
            .arg(&fixture.0)
            .current_dir(root)
            .creation_flags(crate::sidebar::CREATE_NO_WINDOW)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let data: serde_json::Value =
            serde_json::from_slice(&fs::read(fixture.0.join("agenda/agenda.json")).unwrap())
                .unwrap();
        let tasks: Vec<crate::sidebar::tasks::ProjectTask> =
            serde_json::from_value(data["project_tasks"].clone()).unwrap();
        assert_eq!(tasks.len(), 2);
        let saved = tasks
            .iter()
            .find(|t| t.task.title == "message_ids")
            .unwrap();
        let doc = load(&fixture.0, saved.task.origin_request());
        assert_eq!(doc.sources.len(), 4);
        assert!(doc.sources[3].text.contains("第 2 条 → 第 2 条"));
        assert!(doc.sources[3].text.contains("原作者 · 2023-11-15 05:13:20"));
        assert_eq!(
            doc.sources[3].navigation_payload().unwrap()["nested_path"],
            "/1/1"
        );
        assert_eq!(
            doc.sources[3].navigation_payload().unwrap()["inner_text"],
            "周报写进度和风险"
        );
        assert!(doc.sources[0].text.contains("本人表示已交"));
        assert!(doc.sources[1].text.contains("本人提出的要求"));
        assert!(doc.sources[2].text.contains("收到的分工要求"));
        assert!(doc.sources[2].text.contains("无法确认负责人"));
        assert!(!doc.text.contains("不应展示的未选中邻近消息"));
        assert_eq!(doc.latest(), Ok(1));
        let Outcome::Fallback(latest) = resolve(doc.clone(), Some(Choice::Recent), None) else {
            panic!("missing fallback");
        };
        assert!(
            latest.contains("我的要求是周报补充风险清单") && !latest.contains("我已提交本周周报")
        );
        let Outcome::Fallback(one) = resolve(doc, Some(Choice::One(0)), None) else {
            panic!("missing submission");
        };
        assert!(
            one.contains("我已提交本周周报")
                && one.contains("送达和验收需另行核对")
                && !one.contains("我的要求是周报补充风险清单")
        );
        let single = tasks.iter().find(|t| t.task.title == "snapshot").unwrap();
        assert_eq!(single.personal["status"], "submitted");
        let doc = load(&fixture.0, single.task.origin_request());
        assert_eq!(doc.sources.len(), 2);
        assert!(doc.sources.iter().all(|s| s.navigation_payload().is_none()));
        for choice in [Choice::Recent, Choice::One(1)] {
            let Outcome::Archive(text) = resolve(doc.clone(), Some(choice), None) else {
                panic!("snapshot offered a native lookup")
            };
            assert!(
                text.contains("选择快照")
                    && text.contains("不能跳转到微信")
                    && text.contains("local-click")
            );
            assert!(text.contains("第 2 条 → 第 2 条") && text.contains("周报写进度和风险"));
            assert!(
                !text.contains("本机归档原文")
                    && !text.contains("微信核对")
                    && !text.contains("本人表示已交")
            );
        }
    }

    #[test]
    fn latest_local_evidence_and_manual_choice_stay_distinct_after_reopening() {
        use crate::sidebar::navigation::{Choice, Outcome, resolve};
        let mut original = plain("first", 1_000);
        original.text = Some("周五提交周报".into());
        let mut changed = plain("move", 4_000);
        changed.text = Some("周报改到下周一提交".into());
        let mut cancelled = plain("cancel", 6_000);
        cancelled.text = Some("周报取消".into());
        let mut file = plain("file", 7_000);
        file.kind = MessageKind::Other;
        file.text =
            Some("<msg><appmsg><type>6</type><title>周报.docx</title></appmsg></msg>".into());
        let fixture = Fixture::new(&[
            original.clone(),
            changed.clone(),
            cancelled.clone(),
            file.clone(),
        ]);
        let saved = serde_json::json!({"title":"周报","origins":[
            {"account":"test-account","conversation_id":"test-chat","message_id":"cancel","outer_timestamp_ms":cancelled.timestamp_ms,"action":"cancel","excerpt":cancelled.text},
            {"account":"test-account","conversation_id":"test-chat","message_id":"file","outer_timestamp_ms":file.timestamp_ms,"source":"周报.docx","message_kind":"file","attachment_name":"周报.docx"},
            {"account":"test-account","conversation_id":"test-chat","message_id":"move","outer_timestamp_ms":changed.timestamp_ms,"action":"move","excerpt":changed.text},
            {"account":"test-account","conversation_id":"test-chat","message_id":"first","outer_timestamp_ms":original.timestamp_ms,"action":"announce","excerpt":original.text}
        ]});
        let read = || {
            let task: crate::sidebar::Task = serde_json::from_value(saved.clone()).unwrap();
            load(&fixture.0, task.origin_request())
        };
        let display = |choice| {
            let Outcome::Fallback(content) = resolve(read(), Some(choice), None) else {
                panic!("no native window")
            };
            assert!(content.starts_with("微信定位未确认"));
            content
        };
        assert!(display(Choice::Recent).contains("来源 2/4 · 取消通知"));
        assert!(display(Choice::One(0)).contains("本机归档文件名（未读取文档正文）\n周报.docx"));
        let old = display(Choice::One(3));
        assert!(old.contains("来源 4/4") && old.contains("外层消息标识：first"));
        assert!(!old.contains("外层消息标识：move"));
        fixture.modify("UPDATE messages SET json=json_set(json,'$.kind','other','$.text','你撤回了一条消息') WHERE id='cancel'");
        let recent = display(Choice::Recent);
        assert!(recent.contains("撤回") && recent.contains("不能据此认定旧要求仍有效"));
        assert!(
            recent.contains("来源 3/4 · 改期通知")
                && recent.contains("本机归档原文\n周报改到下周一提交")
        );
        let selected = display(Choice::One(1));
        assert!(selected.contains("撤回") && selected.contains("生成日程时的摘录\n周报取消"));
        assert!(!selected.contains("本机归档原文") && !selected.contains("外层消息标识：move"));
        assert!(display(Choice::One(99)).contains("未改用其他来源"));
        let Outcome::Archive(all) = resolve(read(), None, None) else {
            panic!("archive")
        };
        assert!(all.contains("可先核对来源 3") && all.contains("来源 4/4"));
    }

    #[test]
    fn tied_source_times_require_a_choice_and_forwarding_does_not_reset_the_clock() {
        let first = plain("original", 1_000);
        let second = plain("copy", 1_000);
        let mut card = plain("newer-card", 8_000);
        card.kind = MessageKind::Other;
        card.text=Some(concat!(
            "<msg><appmsg><type>19</type><title>同名记录</title><recordinfo><datalist>",
            "<dataitem datatype='1'><sourcename>原作者</sourcename><sourcetime>2023-11-15 05:13:20</sourcetime>",
            "<fromnewmsgid>9007199254740993</fromnewmsgid><datadesc>早先的通知</datadesc></dataitem>",
            "</datalist></recordinfo></appmsg></msg>"
        ).into());
        let fixture = Fixture::new(&[first.clone(), second.clone(), card.clone()]);
        let mut inner = reference(&card, Some("/0"));
        inner.timestamp_ms = Some(1_699_996_400_000);
        inner.forward_id = Some("msg:9007199254740993".into());
        let read = |origins: &[Origin]| load(&fixture.0, DocumentRequest::new("活动", "", origins));
        let doc = read(&[reference(&first, None), inner.clone()]);
        assert_eq!(doc.latest(), Ok(0));
        assert!(doc.sources[0].text.contains("外层消息标识：original"));
        assert!(doc.sources[1].text.contains("原作者 · 2023-11-15 05:13:20"));
        let tie = read(&[reference(&first, None), inner, reference(&second, None)]);
        assert!(tie.latest().is_err());
        assert!(tie.text.contains("无法判定先后"));
        assert!(
            tie.sources[0].navigation_payload().is_none()
                && tie.sources[1].navigation_payload().is_none()
        );
    }

    #[test]
    fn numbered_sources_find_only_same_conversation_minute_sender_and_body() {
        let first = plain("first", 1_000);
        let second = plain("second", 45_000);
        let mut other_account = plain("other-account", 5_000);
        other_account.account_id = "another-account".into();
        let mut other_chat = plain("other-chat", 5_000);
        other_chat.conversation_id = "another-chat".into();
        let mut other_sender = plain("other-sender", 5_000);
        other_sender.sender_id = Some("someone-else".into());
        other_sender.sender_name = Some("其他人".into());
        let mut other_body = plain("other-body", 5_000);
        other_body.text = Some("其他正文".into());
        let fixture = Fixture::new(&[
            first.clone(),
            second.clone(),
            other_account,
            other_chat,
            other_sender,
            other_body,
            plain("previous-minute", -1),
            plain("next-minute", 60_000),
        ]);
        let output = fixture.render(&[reference(&first, None), reference(&second, None)]);
        assert!(output.contains("来源 1/2") && output.contains("来源 2/2"));
        assert!(output.find("本机归档原文").unwrap() < output.find("归档核对信息").unwrap());
        assert_eq!(output.matches("核对说明：").count(), 1);
        assert!(output.contains("不是微信可输入的 ID"));
        assert_eq!(output.matches("归档中命中 2 条").count(), 2);
        assert!(output.contains("外层消息标识：first") && output.contains("外层消息标识：second"));
        assert!(output.contains("只显示到分钟") && output.contains("无法仅凭"));
        assert!(output.contains(&china_time(MINUTE + 1_000).unwrap()));
        assert!(output.contains(&china_time(MINUTE + 45_000).unwrap()));
    }

    #[test]
    fn identical_display_seconds_and_same_names_never_imply_unique_messages() {
        let first = plain("same-second-a", 1_100);
        let mut second = plain("same-second-b", 1_900);
        second.sender_id = Some("different-id-with-same-name".into());
        let fixture = Fixture::new(&[first.clone(), second]);
        let output = fixture.render(&[reference(&first, None)]);
        assert!(output.contains("归档中命中 2 条"));
        assert!(output.contains("相同显示秒的消息，秒级时间也不能区分"));
        assert!(output.contains("same-second-a") && output.contains("same-second-b"));
        assert!(output.contains("客户端若不显示这些信息"));
        let document = load(
            &fixture.0,
            DocumentRequest::new("合成", "", &[reference(&first, None)]),
        );
        assert!(document.sources[0].navigation_payload().is_none());
    }

    #[test]
    fn origin_identity_conflicts_do_not_offer_other_people_or_another_forward_entry() {
        let mut card = plain("card", 1_000);
        card.kind = MessageKind::Other;
        card.text = Some(concat!(
            "<msg><appmsg><type>19</type><title>转发</title><recordinfo><datalist>",
            "<dataitem datatype='1'><sourcename>原作者</sourcename><datadesc>第一条</datadesc></dataitem>",
            "<dataitem datatype='1'><sourcename>另一人</sourcename><datadesc>第二条</datadesc></dataitem>",
            "</datalist></recordinfo></appmsg></msg>"
        ).into());
        let fixture = Fixture::new(&[card.clone()]);
        for (field, value) in [
            ("nested_path", "/9"),
            ("nested_path", "/1"),
            ("nested_path", ""),
            ("outer_sender_id", "other"),
            ("outer_direction", "outgoing"),
            ("outer_direction", "invalid"),
        ] {
            let mut item = serde_json::json!({
                "account":card.account_id, "conversation_id":card.conversation_id,
                "message_id":card.id, "outer_timestamp_ms":card.timestamp_ms,
                "outer_sender_id":"sender", "outer_direction":"incoming",
                "nested_path":"/0", "source_sender_name":"原作者"
            });
            item[field] = value.into();
            let origin: Origin = serde_json::from_value(item).unwrap();
            let doc = load(&fixture.0, DocumentRequest::new("合成", "", &[origin]));
            assert!(
                doc.sources[0].navigation_payload().is_none(),
                "{field}={value}"
            );
            assert!(!doc.text.contains("本机归档原文\n第二条"));
        }
    }

    #[test]
    fn mixed_agenda_reopens_with_outer_card_inner_path_and_cancellation_kept_separate() {
        let mut card = plain("outer-card", 1_000);
        card.kind = MessageKind::Other;
        card.text = Some(
            concat!(
                "<msg><appmsg><type>19</type><title>转发卡</title><recordinfo><datalist>",
                "<dataitem datatype='1'><datadesc>另一条</datadesc></dataitem>",
                "<dataitem datatype='17'><recordinfo><datalist><dataitem datatype='1'>",
                "<sourcename>原作者</sourcename><srcMsgCreateTime>1699996400</srcMsgCreateTime>",
                "<datadesc>周二交作业</datadesc></dataitem></datalist></recordinfo></dataitem>",
                "</datalist></recordinfo></appmsg></msg>"
            )
            .into(),
        );
        let mut cancel = plain("cancel-notice", 2_000);
        cancel.conversation_id = "other-chat".into();
        cancel.text = Some("取消周二交作业".into());
        let fixture = Fixture::new(&[card.clone(), cancel.clone()]);
        let json = serde_json::json!({"title":"合成作业","origins":[
            {"account":card.account_id,"conversation_id":card.conversation_id,"message_id":card.id,
             "outer_sender_id":"sender","outer_direction":"incoming","outer_timestamp_ms":card.timestamp_ms,
             "source_sender_name":"原作者","sent_at":"2023-11-15 05:13 +08:00","nested_path":"/1/0",
             "action":"announce","excerpt":"周二交作业"},
            {"account":cancel.account_id,"conversation_id":cancel.conversation_id,"message_id":cancel.id,
             "action":"cancel","outer_timestamp_ms":cancel.timestamp_ms,"nested_path":""}
        ]});
        let read = |value: &serde_json::Value| {
            let task: crate::sidebar::Task = serde_json::from_value(value.clone()).unwrap();
            load(&fixture.0, task.origin_request())
        };
        let document = read(&json);
        let cancelled = document.sources[0].navigation_payload().unwrap();
        assert_eq!(cancelled["message_id"], cancel.id);
        assert_eq!(cancelled["conversation_id"], cancel.conversation_id);
        assert_eq!(cancelled["source_action"], "cancel");
        assert!(cancelled["inner_text"].is_null());
        assert!(document.sources[0].text.contains("取消通知"));
        assert!(!document.sources[0].text.contains(&card.id));
        let outer = document.sources[1].navigation_payload().unwrap();
        assert_eq!(outer["message_id"], card.id);
        assert_eq!(outer["timestamp_ms"], card.timestamp_ms.unwrap());
        assert_eq!(outer["nested_path"], "/1/0");
        assert_eq!(outer["inner_text"], "周二交作业");
        assert_eq!(outer["inner_sender_name"], "原作者");
        assert_eq!(outer["inner_timestamp_ms"], 1_699_996_400_000_i64);
        assert_eq!(outer["outer_direction"], "incoming");
        assert_eq!(outer["client_verified"], false);
        let mut stale = json.clone();
        stale["origins"][0]["sent_at"] = "2023-11-15 05:14 +08:00".into();
        assert!(read(&stale).sources[1].navigation_payload().is_none());
        stale = json.clone();
        stale["origins"][0]["excerpt"] = "另一条".into();
        assert!(read(&stale).sources[1].navigation_payload().is_none());
        fixture.modify("DELETE FROM messages WHERE id='cancel-notice'");
        let reopened = read(&json);
        assert!(reopened.sources[0].navigation_payload().is_none());
        assert!(
            reopened.sources[0]
                .text
                .contains("不能据此判断微信内已删除")
        );
        assert_eq!(reopened.sources[1].navigation_payload().unwrap(), outer);
    }

    #[test]
    fn same_named_chats_do_not_navigate_by_name_or_exchange_archive_sources() {
        let a = plain("same-id", 1_000);
        let mut b = a.clone();
        b.conversation_id = "other-chat".into();
        b.text = Some("仅在另一会话出现".into());
        let fixture = Fixture::new(&[a.clone(), b.clone()]);
        fixture.modify(
            "UPDATE conversations SET name='同名', json=json_set(json,'$.display_name','同名')",
        );
        let request = DocumentRequest::new("", "", &[reference(&a, None), reference(&b, None)]);
        assert_ne!(
            request.origins[0].menu_label(),
            request.origins[1].menu_label()
        );
        let doc = load(&fixture.0, request);
        assert!(doc.sources[0].text.contains("仅在另一会话出现"));
        assert!(!doc.sources[1].text.contains("仅在另一会话出现"));
        for source in &doc.sources {
            assert!(source.navigation_payload().is_none());
            assert!(source.text.contains("同名会话"));
        }
    }

    fn index_outer(fixture: &Fixture, message: &Message) -> (PathBuf, String) {
        use crate::core::config::{DatabaseSettings, SourceConfig};
        use sha2::{Digest, Sha256};
        assert_eq!(message.id, "db:outer");
        assert_eq!(message.conversation_id, "test-chat");
        let storage = fixture.0.join("unused-storage");
        let cache = fixture.0.join("cache");
        fs::create_dir(&cache).unwrap();
        let config = SourceConfig::Database(DatabaseSettings {
            expected_account_id: message.account_id.clone(),
            db_storage_root: storage.clone(),
            key_env: "UNUSED_FIXTURE".into(),
            key_file: None,
            image_decoder: None,
            cache_root: cache.clone(),
            max_file_bytes: 1024,
        });
        let store = Store::open(&fixture.0).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO state VALUES('source_config',?1)",
                [serde_json::to_string(&config).unwrap()],
            )
            .unwrap();
        drop(store);
        let binding = format!(
            "{:x}",
            Sha256::digest(format!("{}\0{}", message.account_id, storage.display()).as_bytes())
        );
        let file = cache.join("source-index.sqlite");
        let db = rusqlite::Connection::open(&file).unwrap();
        db.execute_batch(
            "
            CREATE TABLE binding(id TEXT PRIMARY KEY);
            CREATE TABLE records(talker TEXT,alias TEXT,mid TEXT,json TEXT,current_server TEXT);
            CREATE TABLE servers(talker TEXT,server TEXT,mid TEXT);
            CREATE TABLE aliases(alias TEXT,mid TEXT);
            CREATE TABLE alias_servers(alias TEXT,server TEXT);
            INSERT INTO alias_servers VALUES('a','9007199254740993');
        ",
        )
        .unwrap();
        reset_outer_index(&db, &binding, message);
        (file, binding)
    }

    fn reset_outer_index(db: &rusqlite::Connection, binding: &str, message: &Message) {
        db.execute_batch("DELETE FROM binding; DELETE FROM records; DELETE FROM aliases; DELETE FROM servers;
                INSERT INTO aliases VALUES('a','db:outer');
                INSERT INTO servers VALUES('test-chat','9007199254740993','db:outer'),('another','9007199254740993','db:other');").unwrap();
        db.execute("INSERT INTO binding VALUES(?1)", [&binding])
            .unwrap();
        db.execute(
            "INSERT INTO records VALUES('test-chat','a','db:outer',?1,'9007199254740993')",
            [serde_json::to_string(&message).unwrap()],
        )
        .unwrap();
    }

    #[test]
    fn source_index_round_trip_is_scoped_current_and_never_claims_native_identity() {
        let message = plain("db:outer", 1_000);
        let fixture = Fixture::new(&[message.clone()]);
        let (file, binding) = index_outer(&fixture, &message);
        let read = || {
            load(
                &fixture.0,
                DocumentRequest::new("合成", "", &[reference(&message, None)]),
            )
        };
        for _ in 0..2 {
            let doc = read();
            assert!(doc.text.contains("server_id：9007199254740993"));
            let payload = doc.sources[0].navigation_payload().unwrap();
            assert_eq!(payload["message_id"], "db:outer");
            assert_eq!(payload["client_verified"], false);
            assert!(!payload.to_string().contains("9007199254740993"));
        }
        let db = rusqlite::Connection::open(&file).unwrap();
        for change in [
            "UPDATE binding SET id='another-account'",
            "UPDATE aliases SET mid='db:other'",
            "UPDATE servers SET mid='db:other' WHERE talker='test-chat'",
            "UPDATE records SET current_server='0'",
            "UPDATE records SET current_server=NULL",
            "UPDATE records SET json=json_set(json,'$.text','撤回后的不同记录')",
            "INSERT INTO records SELECT talker,'b',mid,json,'88' FROM records",
            "DELETE FROM records",
        ] {
            db.execute_batch(change).unwrap();
            let doc = read();
            assert!(doc.sources[0].navigation_payload().is_none(), "{change}");
            assert!(!doc.text.contains("server_id：9007199254740993"));
            assert!(doc.text.contains("本机归档原文"));
            reset_outer_index(&db, &binding, &message);
        }
        db.execute_batch("ALTER TABLE records DROP COLUMN current_server")
            .unwrap();
        let old = read();
        assert!(old.sources[0].navigation_payload().is_none());
        assert!(old.text.contains("版本不兼容"));
        fixture.modify("DELETE FROM state WHERE key='source_config'");
        let switched = read();
        assert!(switched.sources[0].navigation_payload().is_none());
        assert!(switched.text.contains("当前来源已切换"));
        assert!(!fixture.0.join("unused-storage").exists());
    }

    const FILE_XML: &str = "<msg><appmsg><type>6</type><title>合成稿.docx</title>\
        <appattach><totallen>512</totallen><fileext>docx</fileext>\
        <cdnattachurl>hidden-transport</cdnattachurl></appattach>\
        <md5>0123456789ABCDEF0123456789ABCDEF</md5></appmsg></msg>";

    fn file_hint() -> Message {
        Message {
            text: Some("请核对下一条消息里的合成稿".into()),
            ..plain("hint", 1_000)
        }
    }

    fn sent_file() -> (Message, Origin) {
        let mut file = plain("db:outer", 2_000);
        file.kind = MessageKind::Other;
        file.direction = Direction::Outgoing;
        file.sender_id = Some(file.account_id.clone());
        file.text = Some(FILE_XML.into());
        let origin = Origin {
            message_kind: Some("file".into()),
            outer_direction: Some("outgoing".into()),
            outer_sender_id: file.sender_id.clone(),
            timestamp_ms: file.timestamp_ms,
            attachment_name: Some("合成稿.docx".into()),
            source: Some("合成稿.docx".into()),
            ..reference(&file, None)
        };
        (file, origin)
    }

    #[test]
    fn sent_file_identity_is_bound_to_the_original_row_not_the_anchor_or_a_receipt() {
        use crate::sidebar::navigation::{Choice, Outcome, resolve};
        let (file, origin) = sent_file();
        let fixture = Fixture::new(&[file_hint(), file.clone()]);
        let (path, _) = index_outer(&fixture, &file);
        let read = |o| load(&fixture.0, DocumentRequest::new("合成", "", &[o]));
        let document = read(origin.clone());
        assert!(
            document
                .latest()
                .unwrap_err()
                .contains("文件名不能代替交付要求")
        );
        let source = &document.sources[0];
        assert!(
            source
                .text
                .contains("按会话标识核对的当前归档名称：合成会话-test-chat")
        );
        let payload = source.navigation_payload().unwrap();
        assert_eq!(payload["message_id"], file.id);
        assert_eq!(payload["timestamp_ms"], file.timestamp_ms.unwrap());
        assert_eq!(payload["outer_direction"], "outgoing");
        assert_eq!(payload["sender_id"], file.account_id);
        assert_eq!(payload["message_kind"], "file");
        assert_eq!(payload["text"], "合成稿.docx");
        assert_eq!(payload["attachment"]["name"], "合成稿.docx");
        assert_eq!(payload["attachment"]["size_bytes"], 512);
        assert_eq!(
            payload["attachment"]["md5"],
            "0123456789abcdef0123456789abcdef"
        );
        assert_eq!(payload["attachment_bytes_verified"], false);
        assert_eq!(payload["client_verified"], false);
        assert_eq!(payload["search_target"], "anchor");
        assert_eq!(payload["anchor"]["message_id"], "hint");
        assert!(!payload.to_string().contains("hidden-transport"));
        assert!(!source.text.contains("hidden-transport"));
        let Outcome::Fallback(text) = resolve(document, Some(Choice::One(0)), None) else {
            panic!("file navigation must remain unconfirmed")
        };
        assert!(text.starts_with("微信定位未确认") && text.contains("文件气泡标识和高亮"));
        assert!(text.contains("本人已发出文件") && text.contains("送达和验收需另行核对"));
        assert!(text.contains("512 字节") && text.contains("未核对附件原件字节"));
        let mut summary = origin.clone();
        summary.attachment_name = None;
        summary.message_kind = None;
        summary.source_type = Some("file_title".into());
        assert!(read(summary).sources[0].navigation_payload().is_some());
        for invalid in [
            Origin {
                attachment_name: None,
                ..origin.clone()
            },
            Origin {
                attachment_name: Some("其他.docx".into()),
                ..origin.clone()
            },
            Origin {
                outer_direction: None,
                ..origin.clone()
            },
            Origin {
                outer_sender_id: None,
                ..origin.clone()
            },
            Origin {
                outer_timestamp_ms: None,
                ..origin.clone()
            },
            Origin {
                timestamp_ms: Some(MINUTE + 3_000),
                ..origin.clone()
            },
            Origin {
                conversation_id: Some("other".into()),
                ..origin.clone()
            },
        ] {
            assert!(read(invalid).sources[0].navigation_payload().is_none());
        }
        // The title, time and server ID still agree. Different underlying
        // bytes in the source metadata invalidate the prior archive row.
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch(
            "UPDATE records SET json=replace(json,'0123456789ABCDEF','FEDCBA9876543210')",
        )
        .unwrap();
        let stale = read(origin);
        assert!(stale.sources[0].navigation_payload().is_none());
        assert!(stale.text.contains("来源索引与所选外层消息不一致"));
    }

    fn image_fixture(count: usize, large: bool) -> (Fixture, Vec<Origin>, Vec<String>) {
        use crate::domain::{MediaQuality, MediaRef};
        use sha2::{Digest, Sha256};
        let mut messages = Vec::new();
        let mut origins = Vec::new();
        for i in 0..count {
            let mut row = plain(&format!("test-photo-{i}"), 1_000);
            row.kind = MessageKind::Image;
            row.text = Some("[图片]".into());
            row.sender_id = Some(row.account_id.clone());
            row.direction = Direction::Outgoing;
            row.sequence = Some(100 + i as i64);
            row.media = vec![MediaRef {
                id: format!("p{i}"),
                locator: format!("opaque:{i}"),
                quality: MediaQuality::Unverified,
                mime_type: Some("image/png".into()),
                unavailable_reason: None,
            }];
            origins.push(Origin {
                message_kind: Some("image".into()),
                kind: Some("group".into()),
                outer_sender_id: row.sender_id.clone(),
                outer_direction: Some("outgoing".into()),
                timestamp_ms: row.timestamp_ms,
                source: Some(if i % 2 == 0 {
                    String::new()
                } else {
                    "[图片]".to_owned()
                }),
                ..reference(&row, None)
            });
            messages.push(row);
        }
        let fixture = Fixture::new(&messages);
        let db = Store::open(&fixture.0).unwrap();
        let dir = db.root.join("media");
        fs::create_dir_all(&dir).unwrap();
        let mut hashes = Vec::new();
        for (i, row) in messages.iter().enumerate() {
            let (w, h) = if large { (1440, 1000) } else { (72, 50) };
            let mut png = image::RgbImage::from_pixel(w, h, image::Rgb([31 * i as u8, 40, 90]));
            png.put_pixel(0, 0, image::Rgb([255, 0, 0]));
            let mut cursor = std::io::Cursor::new(Vec::new());
            png.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
            let hash = format!("{:x}", Sha256::digest(cursor.get_ref()));
            let path = dir.join(&hash);
            fs::write(&path, cursor.get_ref()).unwrap();
            db.conn.execute("INSERT INTO media(account,conversation,message,id,json,path,source_json,created)
                VALUES(?1,?2,?3,?4,?5,?6,?5,0)",rusqlite::params![
                    row.account_id,row.conversation_id,row.id,row.media[0].id,
                    serde_json::to_string(&row.media[0]).unwrap(),path.to_string_lossy()]).unwrap();
            hashes.push(hash);
        }
        (fixture, origins, hashes)
    }

    #[test]
    fn five_equal_time_images_in_the_hidden_source_window_stay_bound_on_zoom_and_switch() {
        use crate::sidebar::{
            navigation::{Choice, Outcome, prepare},
            origin_window,
        };
        let _guard = origin_window::TEST_VIEW.lock().unwrap();
        let (fixture, origins, hashes) = image_fixture(5, true);
        let request = DocumentRequest::new("测试", "", &origins);
        let doc = load(&fixture.0, request.clone());
        assert!(
            doc.sources
                .iter()
                .all(|s| s.image_bound && s.navigation_payload().is_none())
        );
        assert!(doc.latest().is_err() && !doc.text.contains("opaque:"));
        let Outcome::Archive(content) = prepare(&fixture.0, request.clone(), None, None) else {
            panic!("expected archive")
        };
        let frames = origin_window::picture::exercise_hidden(&content, 5);
        for (i, (number, w, h, sha, label)) in frames.iter().enumerate() {
            assert_eq!((*number, *w, *h), (i + 1, 1440, 1000));
            assert!(label.contains("原件质量未核实"));
            let k = origins
                .iter()
                .position(|o| o.message_id == request.origins[i].message_id)
                .unwrap();
            assert_eq!(sha, &hashes[k]);
        }
        let Outcome::Fallback(text) =
            prepare(&fixture.0, request.clone(), Some(Choice::One(2)), None)
        else {
            panic!("no native target")
        };
        assert!(text.starts_with("微信定位未确认"));
        let gallery = origin_window::take_content(&text).1.unwrap();
        assert_eq!(gallery.index, 2);
        assert_eq!(gallery.slides[gallery.index].number, 3);
        for slot in &gallery.slides {
            assert!(
                slot.details.as_ref().unwrap().contains(
                    request.origins[slot.number - 1]
                        .message_id
                        .as_ref()
                        .unwrap()
                )
            );
        }
        let f = gallery.slides[2].load(&fixture.0).unwrap();
        assert_eq!(f.digest, frames[2].3);
        assert_eq!(&f.pixels[..4], &[0, 0, 255, 255]);
    }

    #[test]
    #[ignore = "explicitly authorized demo images only, WECHAT_ORIGIN_TEST_IMAGE_IDS must be a JSON array of the five exact message IDs"]
    fn authorized_demo_images_hidden_view() {
        use crate::sidebar::{
            navigation::{Outcome, prepare},
            origin_window,
        };
        use std::collections::BTreeSet;
        let _guard = origin_window::TEST_VIEW.lock().unwrap();
        let ids: Vec<String> = serde_json::from_str(
            &std::env::var("WECHAT_ORIGIN_TEST_IMAGE_IDS")
                .expect("explicit authorization and exact message IDs required"),
        )
        .expect("JSON ID list");
        assert!(
            ids.len() == 5
                && ids.iter().all(|s| !s.trim().is_empty())
                && ids.iter().collect::<BTreeSet<_>>().len() == 5
        );
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let agenda: serde_json::Value =
            serde_json::from_slice(&fs::read(data.join("agenda/agenda.json")).unwrap()).unwrap();
        let mut matching = agenda["project_tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|task| {
                let selected = task["origins"]
                    .as_array()?
                    .iter()
                    .filter(|o| {
                        o["message_kind"] == "image"
                            && o["outer_direction"] == "outgoing"
                            && o["kind"] == "group"
                            && ids.iter().any(|id| o["message_id"] == *id)
                    })
                    .map(|o| serde_json::from_value::<Origin>(o.clone()).unwrap())
                    .collect::<Vec<_>>();
                (selected.len() == ids.len()).then_some(selected)
            });
        let origins = matching.next().expect("target IDs not found together");
        assert!(matching.next().is_none());
        let mut keys = BTreeSet::new();
        let first = &origins[0];
        for o in &origins {
            let (account, chat, id) = o.key().unwrap();
            assert!(
                keys.insert(id)
                    && Some(account) == first.account.as_deref()
                    && Some(chat) == first.conversation_id.as_deref()
                    && o.outer_timestamp_ms.is_some()
                    && o.outer_timestamp_ms.map(|t| t.div_euclid(1000))
                        == first.outer_timestamp_ms.map(|t| t.div_euclid(1000))
            );
        }
        let Outcome::Archive(content) = prepare(
            &data,
            DocumentRequest::new("授权图片核对", "", &origins),
            None,
            None,
        ) else {
            panic!("must stay local")
        };
        let frames = origin_window::picture::exercise_hidden(&content, origins.len());
        let mut hashes = BTreeSet::new();
        for (n, (number, w, h, hash, quality)) in frames.iter().enumerate() {
            assert!(
                *number == n + 1
                    && *w == 1440
                    && *h == 1000
                    && hashes.insert(hash)
                    && quality.contains("原件质量未核实")
            );
        }
        println!(
            "hidden_view=true distinct_images={} dimensions=1440x1000 quality=unverified",
            hashes.len()
        );
    }

    #[test]
    fn local_image_preview_rejects_changed_missing_misbound_and_non_image_blobs() {
        let (fixture, mut origins, hashes) = image_fixture(2, false);
        let get = |o: &Origin| {
            let (_, items) = review_files(
                &fixture.0,
                DocumentRequest::new("", "", std::slice::from_ref(o)),
                None,
            );
            let images::ViewItem::Pictures(g) = items.into_iter().next().unwrap() else {
                panic!("no gallery")
            };
            g.slides.into_iter().next().unwrap()
        };
        let root = &fixture.0;
        let first = get(&origins[0]);
        assert_eq!(first.load(root).unwrap().digest, hashes[0]);
        let path = root.join("media").join(&hashes[0]);
        let bytes = fs::read(&path).unwrap();
        let other = root.join("media").join(&hashes[1]);
        fs::write(&path, fs::read(&other).unwrap()).unwrap();
        assert!(first.load(root).err().unwrap().contains("SHA-256"));
        fs::remove_file(&path).unwrap();
        assert!(first.load(root).is_err());
        fs::write(&path, &bytes).unwrap();
        let link = root.join("media").join("alias");
        fs::hard_link(&path, &link).unwrap();
        assert!(first.load(root).is_err());
        fs::remove_file(link).unwrap();
        let mut stale = origins[0].clone();
        stale.conversation_id = Some("other".into());
        assert!(get(&stale).load(root).is_err());
        stale = origins[0].clone();
        stale.media_sha256 = vec![hashes[1].clone()];
        assert!(get(&stale).load(root).is_err());
        origins[0].outer_timestamp_ms = Some(MINUTE + 2_000);
        assert!(get(&origins[0]).load(root).is_err());
        fixture
            .modify("UPDATE media SET path=(SELECT path FROM media WHERE id='p1') WHERE id='p0'");
        assert!(first.load(root).is_err());
        fixture
            .modify("UPDATE media SET json=json_set(json,'$.quality','thumbnail') WHERE id='p1'");
        let thumb = get(&origins[1]);
        assert!(thumb.load(root).unwrap().quality.contains("缩略图"));
        fixture.modify(
            "UPDATE media SET source_json=json_set(source_json,'$.locator','other') WHERE id='p1'",
        );
        assert!(thumb.load(root).is_err() && get(&origins[1]).load(root).is_err());
        fixture.modify("UPDATE media SET source_json=json, id='not-the-media-id' WHERE id='p1'");
        assert!(get(&origins[1]).load(root).is_err());
        fixture.modify("UPDATE media SET id='p1' WHERE id='not-the-media-id'");
        use sha2::{Digest, Sha256};
        let malformed = b"not an image";
        let db = Store::open(root).unwrap();
        let broken = db
            .root
            .join("media")
            .join(format!("{:x}", Sha256::digest(malformed)));
        fs::write(&broken, malformed).unwrap();
        db.conn
            .execute(
                "UPDATE media SET path=?1 WHERE id='p1'",
                [broken.to_string_lossy()],
            )
            .unwrap();
        assert!(get(&origins[1]).load(root).is_err());
        fixture.modify("DELETE FROM messages WHERE id='test-photo-1'");
        assert!(thumb.load(root).is_err());
    }

    #[test]
    fn projects_recheck_selected_original_bytes_and_never_open_a_changed_or_unbound_copy() {
        use crate::sidebar::{
            navigation::{Choice, Outcome, resolve},
            origin_window,
        };
        use sha2::{Digest, Sha256};
        let _guard = origin_window::TEST_VIEW.lock().unwrap();
        let (mut file, origin) = sent_file();
        let bytes = [0x6du8; 512];
        let md5 = format!("{:x}", md5::Md5::digest(bytes));
        let sha = format!("{:x}", Sha256::digest(bytes));
        file.text = Some(FILE_XML.replace("0123456789ABCDEF0123456789ABCDEF", &md5));
        let fixture = Fixture::new(&[file_hint(), file.clone()]);
        index_outer(&fixture, &file);
        let root = &fixture.0;
        let view = || {
            review_files(
                root,
                DocumentRequest::new("合成", "", std::slice::from_ref(&origin)),
                Some(0),
            )
        };
        let dir = root.join("exports").join("合成资料");
        let attachments = dir.join("附件");
        let index_path = root.join("agenda").join("selected-materials.json");
        fs::create_dir_all(&attachments).unwrap();
        fs::create_dir_all(index_path.parent().unwrap()).unwrap();
        let original = attachments.join("000001.docx");
        let path = dir.join("messages.json");
        fs::write(&original, bytes).unwrap();
        let attachment = serde_json::json!({"message_id":file.id,"kind":"file","name":origin.attachment_name,
            "path":"附件/000001.docx","nested_path":"","quality":"original","readable_is_derivative":false,
            "size_bytes":bytes.len(),"sha256":sha,"md5":md5});
        // Selection order and transcript order differ in an existing package.
        let manifest = serde_json::json!({"account_id":file.account_id,"conversation_id":file.conversation_id,
            "selection_mode":"message_ids","selected_message_ids":[file.id,"hint"],"count":2,
            "messages":[{"id":"hint","kind":"text","direction":"incoming"},{"id":file.id,
                "sender_id":file.sender_id,"direction":"outgoing","timestamp_ms":file.timestamp_ms,"kind":"file",
                "file":{"name":origin.attachment_name,"size_bytes":"512","md5":md5,"extension":"docx","conflicting_metadata":false},
                "media":[attachment]}], "attachments":[attachment]});
        let register = |json: &serde_json::Value| {
            let data = serde_json::to_vec(json).unwrap();
            fs::write(&path, &data).unwrap();
            let index = serde_json::json!({"schema_version":1,"materials":[{
                "account":file.account_id,"conversation_id":file.conversation_id,
                "selection_mode":"message_ids","selected_message_ids":[file.id,"hint"],
                "export_name":"合成资料","id":format!("{:x}",Sha256::digest(data))}]});
            fs::write(&index_path, serde_json::to_vec(&index).unwrap()).unwrap();
            index
        };
        let (missing, actions) = view();
        assert!(actions.is_empty() && missing.text.contains("没有与此消息绑定"));
        let mut index = register(&manifest);
        let (doc, links) = view();
        assert_eq!(links.len(), 1);
        assert_eq!(
            doc.sources[0].navigation_payload().unwrap()["attachment_bytes_verified"],
            true
        );
        assert!(doc.text.contains(&sha) && doc.text.contains("000001.docx"));
        assert!(!doc.text.contains("未核对附件原件字节"));
        let Outcome::Fallback(text) = resolve(doc, Some(Choice::One(0)), None) else {
            panic!("no native landing")
        };
        assert!(text.starts_with("微信定位未确认") && text.contains("已核对本机导出原件"));
        let prepared = |choice| {
            crate::sidebar::navigation::prepare(
                root,
                DocumentRequest::new("合成", "", std::slice::from_ref(&origin)),
                choice,
                None,
            )
        };
        let Outcome::Archive(archive) = prepared(None) else {
            panic!("archive expected")
        };
        assert!(archive.contains("已核对本机导出原件") && !archive.contains("微信定位未确认"));
        assert_eq!(origin_window::take_files(&archive).len(), 1);
        let Outcome::Fallback(recent) = prepared(Some(Choice::Recent)) else {
            panic!("file is not a requirement")
        };
        assert!(origin_window::take_files(&recent).is_empty() && !recent.contains(&sha));
        let _ = prepared(Some(Choice::One(0)));
        assert!(origin_window::take_files("不是本次结果").is_empty());
        let Outcome::Fallback(confirmed) = prepared(Some(Choice::One(0))) else {
            panic!("no native landing")
        };
        assert_eq!(confirmed, text);
        let bound = origin_window::take_files(&text);
        assert_eq!(bound.len(), 1);
        assert!(origin_window::take_files(&text).is_empty());
        let link = &bound[0];
        let pins = link.recheck(root).unwrap();
        assert_eq!(pins.directory, attachments);
        drop(pins);
        fs::write(&original, [0x3au8; 512]).unwrap();
        assert!(link.recheck(root).is_err() && view().1.is_empty());
        fs::write(&original, bytes).unwrap();
        let hardlink = attachments.join("other.docx");
        fs::hard_link(&original, &hardlink).unwrap();
        assert!(link.recheck(root).is_err());
        fs::remove_file(&hardlink).unwrap();
        fs::write(&path, b"{}").unwrap();
        assert!(link.recheck(root).is_err());
        for (pointer, value) in [
            ("/account_id", serde_json::json!("other")),
            ("/conversation_id", serde_json::json!("other")),
            ("/messages/1/sender_id", serde_json::json!("other")),
            (
                "/messages/1/timestamp_ms",
                serde_json::json!(MINUTE + 2_500),
            ),
            ("/messages/1/file/name", serde_json::json!("同名替代.docx")),
            (
                "/messages/1/file/conflicting_metadata",
                serde_json::json!(true),
            ),
            ("/messages/1/id", serde_json::json!("hint")),
            ("/attachments/0/quality", serde_json::json!("thumbnail")),
            ("/attachments/0/nested_path", serde_json::json!("/0")),
            (
                "/attachments/0/readable_is_derivative",
                serde_json::json!(true),
            ),
            ("/attachments/0/size_bytes", serde_json::json!(513)),
            (
                "/attachments/0/path",
                serde_json::json!("附件/../附件/000001.docx"),
            ),
            ("/attachments/0/md5", serde_json::json!("2".repeat(32))),
            ("/attachments/0/sha256", serde_json::json!("a".repeat(64))),
        ] {
            let mut bad = manifest.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            bad["messages"][1]["media"][0] = bad["attachments"][0].clone();
            register(&bad);
            assert!(view().1.is_empty(), "{pointer}");
        }
        let mut bad = manifest.clone();
        bad["attachments"]
            .as_array_mut()
            .unwrap()
            .push(attachment.clone());
        register(&bad);
        assert!(view().1.is_empty());
        register(&manifest);
        let duplicate = index["materials"][0].clone();
        index["materials"].as_array_mut().unwrap().push(duplicate);
        fs::write(&index_path, serde_json::to_vec(&index).unwrap()).unwrap();
        assert!(view().1.is_empty());
        register(&manifest);
        let (other, ignored) = review_files(
            root,
            DocumentRequest::new("合成", "", &[origin.clone(), reference(&file_hint(), None)]),
            Some(1),
        );
        assert!(ignored.is_empty() && !other.text.contains(&sha));
        let db = rusqlite::Connection::open(root.join("cache/source-index.sqlite")).unwrap();
        db.execute_batch("UPDATE records SET current_server='1234'; UPDATE alias_servers SET server='1234'; UPDATE servers SET server='1234' WHERE talker='test-chat';").unwrap();
        assert!(link.recheck(root).is_err());
        drop(db);
        fixture.modify("DELETE FROM messages WHERE id='db:outer'");
        assert!(link.recheck(root).is_err() && view().1.is_empty());
    }

    #[test]
    fn file_name_alone_or_conflicting_metadata_cannot_authorize_navigation() {
        for xml in [
            FILE_XML
                .replace("<md5>", "<thumbmd5>")
                .replace("</md5>", "</thumbmd5>"),
            FILE_XML.replace("0123456789ABCDEF", "0000000000000000"),
            FILE_XML.replace("0123456789ABCDEF", "xyz"),
            FILE_XML.replace(
                "</appattach>",
                "<md5>fedcba9876543210fedcba9876543210</md5></appattach>",
            ),
            FILE_XML.replace(
                "</appattach>",
                "<thumbmd5>0123456789abcdef0123456789abcdef</thumbmd5></appattach>",
            ),
            FILE_XML.replace("</appattach>", "<totallen>512</totallen></appattach>"),
            FILE_XML.replace("512", "0"),
            FILE_XML.replace("512", "5.12"),
            FILE_XML.replace("<fileext>docx", "<fileext>pdf"),
            FILE_XML.replace("</title>", "</title><title>other</title>"),
            FILE_XML.replace("合成稿.docx", "../合成稿.docx"),
            FILE_XML.replace("<type>6", "<type>19"),
        ] {
            assert!(record::file_identity(&xml).is_none());
        }
        let (mut file, origin) = sent_file();
        file.text = Some(FILE_XML.replace("512", ""));
        let fixture = Fixture::new(&[file_hint(), file.clone()]);
        index_outer(&fixture, &file);
        let doc = load(&fixture.0, DocumentRequest::new("合成", "", &[origin]));
        assert!(doc.sources[0].anchor.is_some());
        assert!(doc.sources[0].navigation_payload().is_none());
        assert!(doc.text.contains("字节数或摘要缺失或冲突"));
    }

    #[test]
    fn same_second_same_named_files_cannot_be_picked_by_digest_or_neighbor() {
        let (file, origin) = sent_file();
        let mut caption = plain("caption", 2_250);
        caption.text = origin.attachment_name.clone();
        assert!(outer_content(&caption).unwrap().matches(&file));
        assert!(outer_content(&file).unwrap().matches(&caption));
        let mut other = file.clone();
        other.id = "another-file".into();
        other.timestamp_ms = Some(MINUTE + 2_500);
        other.text = Some(
            FILE_XML
                .replace("0123456789ABCDEF", "FEDCBA9876543210")
                .replace("合成稿.docx", "合成稿.DOCX"),
        );
        let fixture = Fixture::new(&[file_hint(), file.clone(), other]);
        index_outer(&fixture, &file);
        let doc = load(&fixture.0, DocumentRequest::new("合成", "", &[origin]));
        assert!(doc.sources[0].anchor.is_some());
        assert!(doc.sources[0].navigation_payload().is_none());
        assert!(doc.text.contains("同秒") && doc.text.contains("同文件名"));
    }

    #[test]
    fn ambiguous_sources_use_only_the_selected_predecessor_in_source_order() {
        let mut before_first = plain("before-first", -1_000);
        before_first.sequence = Some(1);
        before_first.text = Some("甲来源的上下文，不应展示".into());
        let mut first = plain("duplicate-first", 1_000);
        first.sequence = Some(2);
        let mut before_second = plain("before-second", -2_000);
        before_second.sequence = Some(3);
        before_second.sender_name = Some("上一条发言人乙".into());
        before_second.text = Some("乙来源紧邻的可见消息".into());
        let mut second = plain("duplicate-second", 2_000);
        second.sequence = Some(4);
        let mut wrong_chat = plain("wrong-chat-context", 1_900);
        wrong_chat.sequence = Some(3);
        wrong_chat.conversation_id = "other-chat".into();
        wrong_chat.text = Some("其他会话不可借用".into());
        let fixture = Fixture::new(&[
            before_first,
            first,
            before_second,
            second.clone(),
            wrong_chat,
        ]);
        let output = fixture.render(&[reference(&second, None)]);
        assert_eq!(output.matches("归档中的上一条").count(), 1);
        assert!(output.contains("上一条发言人乙") && output.contains("乙来源紧邻的可见消息"));
        assert!(output.contains(&china_time(MINUTE - 2_000).unwrap()));
        assert!(!output.contains("甲来源的上下文") && !output.contains("其他会话不可借用"));
        assert!(output.find("归档中的上一条").unwrap() < output.find("归档中的相同候选").unwrap());
        assert!(output.find("归档中的上一条").unwrap() < output.find("归档核对信息").unwrap());
    }

    #[test]
    fn unique_source_does_not_read_or_show_its_broken_predecessor() {
        let selected = plain("only-source", 1_000);
        let fixture = Fixture::new(&[plain("broken-before", -1), selected.clone()]);
        fixture.modify("UPDATE messages SET json='broken-json' WHERE id='broken-before'");
        let output = fixture.render(&[reference(&selected, None)]);
        assert!(output.contains("归档中命中 1 条"));
        assert!(!output.contains("归档中的上一条"));
    }

    #[test]
    fn ambiguous_predecessor_missing_failure_and_structured_previews_stay_readable() {
        let selected = plain("selected", 1_000);
        let duplicate = plain("duplicate", 2_000);
        let absent = Fixture::new(&[selected.clone(), duplicate.clone()]);
        assert!(
            absent
                .render(&[reference(&selected, None)])
                .contains("未取得该会话中更早的归档消息")
        );

        let mut previous = plain("previous", -1);
        previous.kind = MessageKind::Other;
        previous.text = Some(
            "<msg><appmsg><type>57</type><title>上一条引用的可读标题</title></appmsg></msg>".into(),
        );
        let readable = Fixture::new(&[previous.clone(), selected.clone(), duplicate.clone()]);
        let output = readable.render(&[reference(&selected, None)]);
        assert!(output.contains("引用：上一条引用的可读标题"));
        assert!(!output.contains("<msg>") && !output.contains("<appmsg>"));

        previous.text = Some("<msg><unsupported>不可展示的原始内容</unsupported></msg>".into());
        let unreadable = Fixture::new(&[previous, selected.clone(), duplicate]);
        let output = unreadable.render(&[reference(&selected, None)]);
        assert!(output.contains("没有可读摘录或标题"));
        assert!(!output.contains("不可展示的原始内容") && !output.contains("<msg>"));
        unreadable.modify("UPDATE messages SET json='broken-json' WHERE id='previous'");
        assert!(
            unreadable
                .render(&[reference(&selected, None)])
                .contains("上一条：读取失败")
        );
    }

    #[test]
    fn same_forward_titles_count_outer_cards_without_substituting_inner_text() {
        let forwarded = |id, offset, text| {
            let mut message = plain(id, offset);
            message.kind = MessageKind::Other;
            message.text = Some(format!(
                "<msg><appmsg><type>19</type><title>同名转发卡片</title><recordinfo><datalist><dataitem datatype='1'><datadesc>{text}</datadesc></dataitem></datalist></recordinfo></appmsg></msg>"
            ));
            message
        };
        let first = forwarded("card-a", 2_000, "要核对的内层通知");
        let second = forwarded("card-b", 50_000, "另一张卡片的不同正文");
        let fixture = Fixture::new(&[first.clone(), second]);
        let output = fixture.render(&[reference(&first, Some("/0"))]);
        assert!(output.contains("同转发标题（内层内容可能不同），归档中命中 2 条"));
        assert!(output.contains("转发明细路径：/0（位于上述外层消息内）"));
        assert!(output.contains("card-a") && output.contains("card-b"));
        assert!(output.contains("要核对的内层通知"));
        assert!(!output.contains("另一张卡片的不同正文"));
    }

    #[test]
    fn limited_minute_query_reports_a_lower_bound_even_when_selected_message_is_after_limit() {
        let messages: Vec<_> = (0..=MINUTE_LIMIT)
            .map(|i| plain(&format!("item-{i:04}"), i as i64))
            .collect();
        let fixture = Fixture::new(&messages);
        let output = fixture.render(&[reference(messages.last().unwrap(), None)]);
        assert!(output.contains("已检查范围内命中 500 条"));
        assert!(output.contains("命中数是下限，不能认定唯一"));
        assert!(output.contains("检查范围尚未包含当前外层消息"));
        assert!(output.contains("另有 488 条命中未逐条展开"));
    }

    #[test]
    fn bad_minute_rows_fail_visibly_without_hiding_the_exact_original() {
        let first = plain("good", 1_000);
        let fixture = Fixture::new(&[first.clone(), plain("broken", 2_000)]);
        fixture.modify("UPDATE messages SET json='broken-json' WHERE id='broken'");
        let output = fixture.render(&[reference(&first, None)]);
        assert!(output.contains("同分钟归档核对失败"));
        assert!(output.contains("本机归档原文\n同一通知正文"));
        assert!(!output.contains("归档中命中 1 条"));
    }

    #[test]
    fn a_changed_source_between_exact_read_and_minute_query_is_not_zero_matches() {
        let original = plain("changed", 1_000);
        let mut changed = original.clone();
        changed.text = Some("归档已更新的正文".into());
        let fixture = Fixture::new(&[changed]);
        let archive = Archive::open(&fixture.0).unwrap();
        let mut output = String::new();
        render_source(
            &mut output,
            &reference(&original, None),
            Ok(original),
            Some(&archive),
        );
        assert!(output.contains("两次读取间当前外层消息发生变化"));
        assert!(!output.contains("归档中命中 0 条"));
    }

    #[test]
    fn timestamp_inconsistency_and_missing_messages_never_report_no_duplicates() {
        let first = plain("current", 1_000);
        let fixture = Fixture::new(&[first.clone()]);
        fixture.modify(&format!(
            "UPDATE messages SET ts={} WHERE id='current'",
            MINUTE + 60_000
        ));
        let output = fixture.render(&[reference(&first, None)]);
        assert!(output.contains("当前外层消息不在该分钟的查询结果内"));
        assert!(!output.contains("归档中命中"));
        let missing = fixture.render(&[reference(&plain("absent", 1_000), None)]);
        assert!(missing.contains("本机归档中不存在这条精确来源记录"));
        assert!(missing.contains("生成日程时的摘录"));
        assert!(!missing.contains("本机归档原文"));
    }

    #[test]
    fn absent_exact_keys_and_bad_target_rows_report_different_facts_and_preserve_references() {
        let target = plain("target", 1_000);
        let mut other_account = target.clone();
        other_account.account_id = "other-account".into();
        let mut other_chat = target.clone();
        other_chat.conversation_id = "other-chat".into();
        let missing = Fixture::new(&[other_account, other_chat]);
        let origin = reference(&target, Some("/0/1"));
        let output = missing.render(&[origin]);
        assert!(output.contains("不存在这条精确来源记录；不能据此判断微信内已删除"));
        assert!(!output.contains("解析失败"));
        assert!(output.contains("生成日程时的摘录\n生成时摘录"));
        assert!(output.contains("外层消息标识：target") && output.contains("转发明细路径：/0/1"));

        let damaged = Fixture::new(&[target.clone()]);
        damaged.modify("UPDATE messages SET json='broken-json' WHERE id='target'");
        let output = damaged.render(&[reference(&target, Some("/0/1"))]);
        assert!(output.contains("存在这条来源记录，但记录正文或关联数据解析失败"));
        assert!(!output.contains("不存在这条精确来源记录"));
        assert!(!output.contains("本机归档原文"));
        assert!(output.contains("生成日程时的摘录\n生成时摘录"));
        assert!(output.contains("外层消息标识：target") && output.contains("转发明细路径：/0/1"));
    }

    #[test]
    fn unreadable_archives_and_outer_time_mismatches_are_not_reported_as_missing_history() {
        let target = plain("target", 1_000);
        let unavailable = reference(&target, Some("/0"));
        let mut output = String::new();
        render_source(&mut output, &unavailable, unavailable.archived(None), None);
        assert!(output.contains("本机归档暂时无法读取"));
        assert!(!output.contains("不存在这条精确来源记录"));

        let unreadable = Fixture::new(&[]);
        unreadable.modify("DROP TABLE messages");
        let output = unreadable.render(&[reference(&target, None)]);
        assert!(output.contains("未能核实这条精确来源记录是否存在"));
        assert!(!output.contains("不存在这条精确来源记录"));

        let valid = Fixture::new(&[target.clone()]);
        let mut wrong_time = reference(&target, Some("/0"));
        wrong_time.outer_timestamp_ms = target.timestamp_ms.map(|time| time + 1);
        let output = valid.render(&[wrong_time]);
        assert!(output.contains("外层发送时间与日程保存值不一致"));
        assert!(!output.contains("不存在这条精确来源记录") && !output.contains("解析失败"));
        assert!(output.contains("生成日程时的摘录") && output.contains("转发明细路径：/0"));

        let mut no_time = target.clone();
        no_time.timestamp_ms = None;
        let missing_time = Fixture::new(&[no_time]);
        assert!(
            missing_time
                .render(&[reference(&target, None)])
                .contains("本机归档记录缺失此时间")
        );
    }

    #[test]
    fn missing_time_or_sender_and_one_local_match_keep_their_verification_boundaries() {
        let one = plain("only", 1_000);
        let mut no_time = plain("no-time", 0);
        no_time.timestamp_ms = None;
        let mut no_sender = plain("no-sender", 2_000);
        no_sender.sender_id = None;
        no_sender.sender_name = None;
        let fixture = Fixture::new(&[one.clone(), no_time.clone(), no_sender.clone()]);
        let output = fixture.render(&[reference(&one, None)]);
        assert!(output.contains("归档中命中 1 条"));
        assert!(output.contains("不能证明微信客户端中唯一"));
        assert!(
            fixture
                .render(&[reference(&no_time, None)])
                .contains("缺少外层发送时间")
        );
        assert!(
            fixture
                .render(&[reference(&no_sender, None)])
                .contains("缺少外层发送人标识和姓名")
        );
    }

    #[test]
    fn search_guides_bind_each_displayed_source_and_use_unique_neighbors_for_duplicate_text() {
        let mut anchor = plain("unique-anchor", 0);
        anchor.text = Some("请先核对这段独一无二的普通原话再继续办理".into());
        let first = plain("duplicate-a", 1_000);
        let second = plain("duplicate-b", 2_000);
        let fixture = Fixture::new(&[anchor, first.clone(), second.clone()]);
        let request = DocumentRequest::new(
            "合成事项",
            "核对时间",
            &[reference(&first, None), reference(&second, None)],
        );
        assert!(request == request.clone());
        assert!(request.origins[0].menu_label().contains("合成来源"));
        let document = load(&fixture.0, request);
        assert_eq!(document.sources.len(), 2);
        for (index, (source, expected_id, offset)) in [
            (0, (&document.sources[0], "duplicate-b", 2)),
            (1, (&document.sources[1], "duplicate-a", 1)),
        ] {
            assert_eq!(source.source_number, index + 1);
            assert!(source.text.contains(&format!("来源 {}/2", index + 1)));
            assert!(!source.text.contains(&format!("来源 {}/2", 2 - index)));
            let anchor = source.anchor.as_ref().unwrap();
            assert_eq!(anchor.message_id, "unique-anchor");
            assert_eq!(anchor.record_offset_to_source, offset);
            assert_eq!(anchor.exact_match_count, 1);
            let payload = source.navigation_payload().unwrap();
            assert_eq!(payload["message_id"], expected_id);
            assert_eq!(payload["search_target"], "anchor");
            assert_eq!(payload["anchor"]["record_offset_to_source"], offset);
            assert_eq!(payload["archive_match_count"], 2);
            assert_eq!(payload["archive_second_count"], 1);
            assert_eq!(payload["conversation_name_match_count"], 1);
            assert!(
                payload["context_before"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|line| line["archive_offset"].as_i64().unwrap() < 0)
            );
        }
    }

    #[test]
    fn forward_guides_search_an_outer_neighbor_and_keep_the_exact_inner_path_without_xml() {
        let mut forward = plain("outer", 1_000);
        forward.kind = MessageKind::Other;
        forward.text = Some("<msg><appmsg><type>19</type><title>同名卡片</title><recordinfo><datalist><dataitem datatype='1'><datadesc>当前要核对的内层原文</datadesc></dataitem></datalist></recordinfo></appmsg></msg>".into());
        let mut after = plain("after-anchor", 2_000);
        after.text = Some("这段卡片之后的独特普通原话可供准确搜索".into());
        let fixture = Fixture::new(&[forward.clone(), after]);
        let document = load(
            &fixture.0,
            DocumentRequest::new("事项", "时间", &[reference(&forward, Some("/0"))]),
        );
        let payload = document.sources[0].navigation_payload().unwrap();
        assert_eq!(payload["message_kind"], "forward");
        assert_eq!(payload["nested_path"], "/0");
        assert_eq!(payload["inner_text"], "当前要核对的内层原文");
        assert_eq!(payload["anchor"]["message_id"], "after-anchor");
        assert_eq!(payload["anchor"]["record_offset_to_source"], -1);
        assert!(!payload.to_string().contains("<msg>"));
        assert!(document.text.contains("目标是外层转发卡片"));
    }

    #[test]
    fn phrase_uniqueness_is_whole_conversation_and_versioned_not_just_a_local_window() {
        let mut selected = plain("selected", 0);
        selected.text = Some("整个会话范围内才可判断这句话是否真正唯一".into());
        let mut messages = vec![selected.clone()];
        for i in 1..=25 {
            messages.push(plain(&format!("middle-{i}"), i * 1000));
        }
        let mut duplicate = selected.clone();
        duplicate.id = "distant-copy".into();
        duplicate.timestamp_ms = Some(MINUTE + 26_000);
        messages.push(duplicate);
        let fixture = Fixture::new(&messages);
        let first = load(
            &fixture.0,
            DocumentRequest::new("事项", "时间", &[reference(&selected, None)]),
        );
        assert!(first.sources[0].anchor.is_none());
        fixture.modify("DELETE FROM messages WHERE id='distant-copy'");
        let second = load(
            &fixture.0,
            DocumentRequest::new("事项", "时间", &[reference(&selected, None)]),
        );
        assert_eq!(
            second.sources[0].anchor.as_ref().unwrap().message_id,
            "selected"
        );
        let mut wrong = reference(&selected, None);
        wrong.outer_timestamp_ms = Some(MINUTE + 1);
        let invalid = load(&fixture.0, DocumentRequest::new("事项", "时间", &[wrong]));
        assert!(invalid.sources[0].navigation_payload().is_none());
        assert!(
            invalid.sources[0]
                .text
                .contains("外层发送时间与日程保存值不一致")
        );
    }

    #[test]
    fn failed_full_conversation_validation_keeps_source_navigation_but_never_claims_a_unique_anchor()
     {
        let mut selected = plain("selected", 0);
        selected.text = Some("本条看似独特的原话仍须验证整个会话记录".into());
        let mut messages = vec![selected.clone()];
        for i in 1..=25 {
            messages.push(plain(&format!("filler-{i}"), i * 1000));
        }
        messages.push(plain("unreadable", 60_000));
        let fixture = Fixture::new(&messages);
        fixture.modify("UPDATE messages SET json='broken-json' WHERE id='unreadable'");
        let document = load(
            &fixture.0,
            DocumentRequest::new("事项", "时间", &[reference(&selected, None)]),
        );
        assert!(document.sources[0].anchor.is_none());
        let payload = document.sources[0].navigation_payload().unwrap();
        assert_eq!(payload["query"]["target"], "source");
        assert_eq!(payload["query"]["archive_unique"], false);
        assert!(document.sources[0].text.contains("整会话短句核对失败"));
        assert!(document.sources[0].text.contains("本机归档原文"));
    }

    #[test]
    fn visible_outer_source_is_navigable_without_any_unique_neighbor() {
        let mut first = plain("outer-a", 1_000);
        first.kind = MessageKind::Other;
        first.text=Some("<msg><appmsg><type>19</type><title>重复卡片标题</title><recordinfo><datalist><dataitem datatype='1'><datadesc>卡片内原文</datadesc></dataitem></datalist></recordinfo></appmsg></msg>".into());
        let mut second = first.clone();
        second.id = "outer-b".into();
        second.timestamp_ms = Some(MINUTE + 2_000);
        let fixture = Fixture::new(&[first.clone(), second]);
        let document = load(
            &fixture.0,
            DocumentRequest::new("事项", "时间", &[reference(&first, Some("/0"))]),
        );
        assert!(document.sources[0].anchor.is_none());
        let payload = document.sources[0].navigation_payload().unwrap();
        assert_eq!(payload["message_id"], "outer-a");
        assert_eq!(payload["search_text"], "重复卡片标题");
        assert_eq!(payload["query"]["target"], "source");
        assert_eq!(payload["query"]["archive_unique"], false);
        assert_eq!(payload["archive_match_count"], 2);
        assert_eq!(payload["anchor"], serde_json::Value::Null);
    }

    #[test]
    #[ignore = "requires explicit authorization and WECHAT_ORIGIN_VALIDATION_EPOCHS; reads private archive only"]
    fn authorized_archive_samples_have_bound_search_guides() {
        let epochs = std::env::var("WECHAT_ORIGIN_VALIDATION_EPOCHS")
            .expect("explicit sample epochs required");
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let agenda: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("agenda/agenda.json")).unwrap()).unwrap();
        let mut failed = 0;
        let mut checked = 0;
        let mut files = 0;
        let mut conversations = std::collections::BTreeMap::<_, Vec<Origin>>::new();
        let mut samples = std::collections::BTreeMap::new();
        for (index, epoch) in epochs.split(',').enumerate() {
            let epoch: i64 = epoch.parse().expect("invalid sample time");
            let mut matched = Vec::new();
            for item in agenda["events"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(agenda["project_tasks"].as_array().into_iter().flatten())
            {
                for value in item["origins"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|value| {
                        value["outer_timestamp_ms"]
                            .as_i64()
                            .is_some_and(|t| t.div_euclid(1000) == epoch.div_euclid(1000))
                    })
                {
                    let origin: Origin = serde_json::from_value(value.clone()).unwrap();
                    matched.push(origin);
                }
            }
            // The time selects the test input only. Never let two different
            // outer rows in one second select an arbitrary private conversation.
            let key = matched.first().and_then(Origin::key);
            if key.is_none()
                || matched
                    .iter()
                    .any(|o| o.key() != key || o.outer_timestamp_ms != Some(epoch))
            {
                eprintln!("sample={} missing or ambiguous outer identity", index + 1);
                failed += 1;
                continue;
            }
            let (account, chat, _) = key.unwrap();
            samples.insert(epoch, index + 1);
            conversations
                .entry((account.to_owned(), chat.to_owned()))
                .or_default()
                .extend(matched);
        }
        let archive = Archive::open(&root).unwrap();
        // Use the same multi-source path as the sidebar. Count all phrases
        // for a conversation in one pass and under one archive revision.
        for matched in conversations.into_values() {
            let request = DocumentRequest::new("授权样本", "归档核对", &matched);
            let document = load(&root, request.clone());
            assert_eq!(document.sources.len(), matched.len());
            // Multiple agenda entries can refer to different inner paths of
            // the same message. Check each one without logging identifiers.
            for (origin, guide) in request.origins.iter().zip(&document.sources) {
                checked += 1;
                let epoch = origin.outer_timestamp_ms.unwrap();
                let Some((payload, anchor)) = guide.navigation_payload().zip(guide.anchor.as_ref())
                else {
                    eprintln!(
                        "sample={} anchor={} payload={} reason={}",
                        samples[&epoch],
                        guide.anchor.is_some(),
                        guide.navigation_payload().is_some(),
                        guide.problem.as_deref().unwrap_or("no verified anchor")
                    );
                    failed += 1;
                    continue;
                };
                let (account, chat, message) = origin.key().unwrap();
                assert!(
                    payload["account_id"] == account
                        && payload["conversation_id"] == chat
                        && payload["message_id"] == message
                        && payload["timestamp_ms"] == epoch
                        && payload["nested_path"].as_str() == origin.path()
                );
                assert!(payload["archive_verified"] == true && payload["client_verified"] == false);
                assert_eq!(anchor.exact_match_count, 1);
                assert_eq!(anchor.folded_match_count, 1);
                if origin.message_kind.as_deref() == Some("file") {
                    let row = origin.archived(Some(&archive)).unwrap();
                    let original = row
                        .text
                        .as_deref()
                        .and_then(record::file_identity)
                        .expect("missing original message metadata");
                    assert!(
                        payload["message_kind"] == "file"
                            && payload["attachment"]["name"] == original.name
                            && origin.attachment_name.as_ref() == Some(&original.name)
                            && payload["attachment"]["size_bytes"] == original.size_bytes
                            && payload["attachment"]["md5"] == original.md5
                            && payload["sender_id"].as_str() == origin.outer_sender_id.as_deref()
                            && payload["outer_direction"].as_str()
                                == origin.outer_direction.as_deref()
                            && payload["attachment_bytes_verified"] == false
                            && payload["search_target"] == "anchor"
                            && guide.text.contains("未核对附件原件字节")
                    );
                    files += 1;
                }
            }
        }
        println!(
            "outer_samples={} references_checked={checked} file_messages={files} failures={failed}",
            epochs.split(',').count()
        );
        assert_eq!(failed, 0, "unverified samples");
    }

    #[test]
    fn nested_origin_selects_the_exact_item_and_separates_send_times() {
        let message = Message {
            account_id: "account".into(), conversation_id: "group".into(), id: "message".into(),
            sender_id: None, sender_name: Some("转发人".into()), timestamp_ms: Some(1_700_000_000_000),
            sequence: None, direction: Direction::Incoming, kind: MessageKind::Other, media: vec![],
            text: Some(concat!(
                "<msg><appmsg><type>19</type><title>两条相似公告</title><recordinfo><datalist>",
                "<dataitem datatype='1'><datadesc>讲座周一见</datadesc></dataitem>",
                "<dataitem datatype='17'><recordinfo><datalist><dataitem datatype='1'>",
                "<datadesc>讲座已改到周二\n地点二楼</datadesc><sourcename>通知人</sourcename>",
                "<srcMsgCreateTime>1699996400</srcMsgCreateTime>",
                "</dataitem></datalist></recordinfo></dataitem></datalist></recordinfo></appmsg></msg>\0"
            ).into()),
        };
        let origin = Origin {
            nested_path: Some("/1/0".into()),
            ..Origin::default()
        };
        let mut output = String::new();
        render_source(&mut output, &origin, Ok(message.clone()), None);
        assert!(output.contains("转发人 · 2023-11-15 06:13:20"));
        assert!(output.contains("通知人 · 2023-11-15 05:13:20"));
        assert!(output.contains("讲座已改到周二\n地点二楼"));
        assert!(!output.contains("讲座周一见"));
        assert!(read_body(&message, Some("/1/1")).is_err());
    }

    #[test]
    fn legacy_excerpt_is_visibly_distinct_from_an_archived_original() {
        let origin = Origin::legacy("作业群", Some("08:00"), Some("缓存摘录"));
        let mut output = String::new();
        render_source(&mut output, &origin, origin.archived(None), None);
        assert!(output.contains("生成日程时的摘录\n缓存摘录"));
        assert!(!output.contains("本机归档原文"));
    }
}
