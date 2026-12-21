//! Worker-thread actions scoped to the export receipt displayed by the sidebar.
use super::{
    export_io::{ExportResult, model_cli, run_json, script},
    origin::china_time,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufReader, Write},
    path::Path,
    process::{Command, Stdio},
};

const MISMATCH: &str = "无法将结果对应到本次导出的消息和附件，请重新导出。";
type MessageIndex<'a> = HashMap<&'a str, (usize, &'a Value)>;

#[derive(Deserialize)]
struct Manifest {
    account_id: String,
    conversation_id: String,
    display_name: Option<String>,
    count: usize,
    selection_mode: String,
    selected_message_ids: Option<Vec<String>>,
    archive_sha256: Option<String>,
    messages: Vec<Value>,
    missing_attachments: Vec<Value>,
    incomplete_entries: usize,
}

impl Manifest {
    fn read(file: &File, export: &ExportResult) -> Result<Self, String> {
        let manifest: Self = serde_json::from_reader(BufReader::new(file)).map_err(|_| MISMATCH)?;
        if manifest.account_id != export.account
            || manifest.conversation_id != export.chat
            || manifest.count == 0
            || manifest.count != export.count
            || manifest.messages.len() != export.count
        {
            return Err(MISMATCH.into());
        }
        Ok(manifest)
    }

    fn index(&self) -> Result<MessageIndex<'_>, String> {
        let mut index = HashMap::new();
        for (n, message) in self.messages.iter().enumerate() {
            let id = field(message, "id").ok_or(MISMATCH)?;
            if index.insert(id, (n + 1, message)).is_some() {
                return Err(MISMATCH.into());
            }
        }
        Ok(index)
    }

    fn heading(&self, action: &str) -> String {
        let chat = self
            .display_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.conversation_id);
        format!(
            "{action} · {} · 本次导出 {} 条消息",
            plain(chat),
            self.count
        )
    }

    fn gaps(&self) -> String {
        format!(
            "导出中缺少 {} 份附件，{} 个条目不完整。",
            self.missing_attachments.len(),
            self.incomplete_entries
        )
    }
}

// Keep content inside the current line. Never interpret markup or a command
// embedded in an attachment, OCR result, speaker name or model response.
fn plain(text: &str) -> String {
    text.replace(
        |c: char| c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'),
        " ",
    )
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key].as_str().filter(|s| !s.trim().is_empty())
}

fn author(node: &Value) -> String {
    let name = field(node, "sender_name")
        .or_else(|| field(node, "sender"))
        .or_else(|| field(node, "sender_id"))
        .unwrap_or("发言人未知");
    let time = node["timestamp_ms"]
        .as_i64()
        .or_else(|| {
            field(node, "source_time_seconds")?
                .parse::<i64>()
                .ok()?
                .checked_mul(1000)
        })
        .and_then(china_time)
        .or_else(|| field(node, "source_time").map(plain))
        .unwrap_or_else(|| "原时间未知".into());
    format!("{} · {time}", plain(name))
}

fn origin<'a>(
    messages: &MessageIndex<'a>,
    id: &str,
    path: &str,
    quote: bool,
) -> Result<(&'a Value, String), String> {
    let (n, message) = *messages.get(id).ok_or(MISMATCH)?;
    let mut node = message;
    let mut line = format!(
        "对话.md 第 {n} 条 · {} · 消息 {}",
        author(message),
        plain(id)
    );
    if !path.is_empty() {
        let mut prefix = String::new();
        for part in path.strip_prefix('/').ok_or(MISMATCH)?.split('/') {
            let index = part.parse::<usize>().map_err(|_| MISMATCH)?;
            prefix.push_str(&format!("/{index}"));
            node = node["forwarded"]["records"].get(index).ok_or(MISMATCH)?;
            if node["nested_path"] != prefix {
                return Err(MISMATCH.into());
            }
        }
        if prefix != path {
            return Err(MISMATCH.into());
        }
        line.push_str(&format!("\r\n  转发内层 {path} · {}", author(node)));
    }
    if quote {
        node = node
            .get("quote")
            .filter(|v| v.is_object())
            .ok_or(MISMATCH)?;
        line.push_str(&format!("\r\n  引文 · {}", author(node)));
    }
    if let Some(gap) = field(node, "unavailable_reason")
        .or_else(|| field(&node["forwarded"], "unavailable_reason"))
    {
        line.push_str(&format!("\r\n  缺项 · {}", plain(gap)));
    }
    Ok((message, line))
}

#[derive(Deserialize)]
struct SearchResults {
    account_id: String,
    conversation_id: String,
    manifest_sha256: String,
    matches: Vec<Value>,
    missing_attachments: usize,
    incomplete_entries: usize,
    unreadable_files: Vec<Value>,
    truncated: bool,
}

fn attachment_line(message: &Value, row: &Value, path: &str) -> Result<String, String> {
    let item = message["media"]
        .as_array()
        .ok_or(MISMATCH)?
        .iter()
        .find(|a| {
            a["nested_path"].as_str().unwrap_or_default() == path
                && a["path"] == row["attachment"]
                && a["name"] == row["attachment_name"]
                && a["quality"] == row["quality"]
                && row
                    .get("sha256")
                    .is_none_or(|digest| digest == &a["sha256"])
        })
        .ok_or(MISMATCH)?;
    let name = field(item, "name").unwrap_or("附件");
    let file = field(item, "path").unwrap_or("未取得文件");
    let quality = field(item, "quality_label").unwrap_or("质量未知");
    Ok(format!(
        "{} · {} · {}",
        plain(name),
        plain(file),
        plain(quality)
    ))
}

fn render_search(
    export: &ExportResult,
    manifest: &Manifest,
    result: SearchResults,
) -> Result<String, String> {
    if result.account_id != export.account
        || result.conversation_id != export.chat
        || result.manifest_sha256 != export.manifest_hash
        || result.missing_attachments != manifest.missing_attachments.len()
        || result.incomplete_entries != manifest.incomplete_entries
    {
        return Err(MISMATCH.into());
    }
    let messages = manifest.index()?;
    let mut lines = vec![
        manifest.heading("本机全文检索"),
        format!(
            "已命中 {} 处。{}有 {} 份文件未读到全部正文。",
            result.matches.len(),
            manifest.gaps(),
            result.unreadable_files.len()
        ),
    ];
    if result.truncated {
        lines.push("检索达到上限，仅列出部分结果或缺项。请缩小范围。".into());
    }
    if result.matches.is_empty() {
        lines.push("在已读取的材料中没有找到该文字。".into());
    }
    for (i, hit) in result.matches.iter().enumerate() {
        let kind = field(hit, "kind").ok_or(MISMATCH)?;
        let path = hit["nested_path"].as_str().ok_or(MISMATCH)?;
        let (message, source) = origin(
            &messages,
            field(hit, "message_id").ok_or(MISMATCH)?,
            path,
            kind == "quote",
        )?;
        lines.push(format!("\r\n{}. {source}", i + 1));
        if hit.get("quality").is_some() {
            lines.push(format!("  {}", attachment_line(message, hit, path)?));
        }
        let location = plain(field(hit, "location").ok_or(MISMATCH)?);
        let text = plain(field(hit, "text").ok_or(MISMATCH)?);
        let note = if kind == "ocr" {
            "（识别文字，请核对原图）"
        } else {
            ""
        };
        lines.push(format!("  {location}{note}　{text}"));
    }
    for (label, entries) in [
        ("缺失附件", &manifest.missing_attachments),
        ("未读全的文件", &result.unreadable_files),
    ] {
        if !entries.is_empty() {
            lines.push(format!("\r\n{label}"));
        }
        for row in entries {
            let path = row["nested_path"].as_str().unwrap_or_default();
            let (message, source) = origin(
                &messages,
                field(row, "message_id").ok_or(MISMATCH)?,
                path,
                false,
            )?;
            lines.push(source);
            if let Some(reason) = field(row, "unavailable_reason") {
                lines.push(format!(
                    "  {} · {}",
                    plain(field(row, "name").unwrap_or("附件")),
                    plain(reason)
                ));
            } else {
                lines.push(format!(
                    "  {} · {}",
                    attachment_line(message, row, path)?,
                    plain(field(row, "reason").ok_or(MISMATCH)?)
                ));
            }
        }
    }
    Ok(lines.join("\r\n"))
}

pub(super) fn search(export: &ExportResult, data: &Path, keyword: &str) -> Result<String, String> {
    let keyword = keyword.trim();
    if keyword.is_empty() || keyword.encode_utf16().count() > 256 || keyword.contains('\0') {
        return Err("请输入要检索的文字，最多 256 个字符。".into());
    }
    let documents = export.verify(data)?;
    let manifest = Manifest::read(&documents[0], export)?;
    let result = run_json(
        script("search-material.ps1")
            .arg("-DataDirectory")
            .arg(data)
            .arg("-Directory")
            .arg(&export.directory)
            .arg(format!("-Search:{keyword}")),
        "本机全文检索",
    )?;
    render_search(export, &manifest, result)
}

// The exporter keeps selected_message_ids in ID order, and messages in
// archive order. Verify both membership and uniqueness, not just the count.
fn exact_ids(index: &MessageIndex<'_>, ids: &[String]) -> bool {
    index.len() == ids.len()
        && ids.iter().collect::<HashSet<_>>().len() == ids.len()
        && ids.iter().all(|id| index.contains_key(id.as_str()))
}

#[derive(Deserialize)]
struct Finding {
    text: String,
    sources: Vec<Value>,
}

#[derive(Deserialize)]
struct Summary {
    question: String,
    account_id: String,
    conversation_id: String,
    selected_message_ids: Vec<String>,
    archive_messages: usize,
    #[serde(default)]
    worksheet_scope: Option<String>,
    status: String,
    conclusions: Vec<Finding>,
    changes: Vec<Finding>,
    responsibilities: Vec<Finding>,
    pending: Vec<Finding>,
    missing_materials: Vec<Value>,
}

fn summary_source(
    manifest: &Manifest,
    index: &MessageIndex<'_>,
    row: &Value,
    missing: bool,
) -> Result<String, String> {
    if row["account_id"] != manifest.account_id
        || row["conversation_id"] != manifest.conversation_id
    {
        return Err(MISMATCH.into());
    }
    let path = row["nested_path"].as_str().unwrap_or_default();
    let (message, mut source) = origin(
        index,
        field(row, "message_id").ok_or(MISMATCH)?,
        if path == "quote" { "" } else { path },
        path == "quote",
    )?;
    if row["outer_timestamp_ms"] != message["timestamp_ms"]
        || row["outer_sender_id"] != message["sender_id"]
        || row["outer_sender_name"] != message["sender_name"]
        || row["outer_direction"] != message["direction"]
    {
        return Err(MISMATCH.into());
    }
    if row["source_type"] == "document" {
        let doc = &row["document"];
        let file = message["media"]
            .as_array()
            .ok_or(MISMATCH)?
            .iter()
            .find(|a| {
                a["message_id"] == row["message_id"]
                    && a["kind"] == "file"
                    && a["nested_path"].as_str().unwrap_or_default() == path
                    && a["path"] == doc["attachment"]
                    && a["sha256"] == doc["sha256"]
                    && a["quality"] == doc["quality"]
            })
            .ok_or(MISMATCH)?;
        let name = field(file, "name").unwrap_or("文件");
        source.push_str(&format!("\r\n  文件 · {}", plain(name)));
        if let Some(relative) = field(file, "path") {
            source.push_str(&format!(" · {}", plain(relative)));
        }
        if let Some(quality) = field(file, "quality_label") {
            source.push_str(&format!(" · {}", plain(quality)));
        }
        if let Some(at) = field(doc, "location") {
            source.push_str(&format!(" · {}", plain(at)));
        }
        if doc["excerpted"] == true {
            source.push_str(" · 节选");
        }
        if !missing
            && (field(doc, "attachment").is_none()
                || field(doc, "sha256").is_none()
                || field(doc, "location").is_none())
        {
            return Err(MISMATCH.into());
        }
    }
    if missing {
        let reason = field(row, "unavailable_reason").ok_or(MISMATCH)?;
        source.push_str(&format!("\r\n  {}", plain(reason)));
    } else if row["source_type"] == "image" {
        let media = message["media"].as_array().ok_or(MISMATCH)?;
        for digest in row["media_sha256"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or(MISMATCH)?
        {
            let file = media
                .iter()
                .find(|item| {
                    item["kind"] == "image"
                        && item["sha256"] == *digest
                        && item["message_id"] == row["message_id"]
                        && item["nested_path"].as_str().unwrap_or_default() == path
                })
                .ok_or(MISMATCH)?;
            source.push_str(&format!(
                "\r\n  图片 · {} · {}",
                plain(field(file, "path").ok_or(MISMATCH)?),
                plain(field(file, "quality_label").ok_or(MISMATCH)?)
            ));
        }
    } else if matches!(
        field(row, "source_type"),
        Some("text" | "forward" | "quote" | "file_title" | "document")
    ) {
        let quote = field(row, "quote").ok_or(MISMATCH)?;
        if row["source_type"] == "text"
            && message["kind"] == "text"
            && (message["text"] != quote || !path.is_empty())
        {
            return Err(MISMATCH.into());
        }
        source.push_str(&format!("\r\n  「{}」", plain(quote)));
    } else {
        return Err(MISMATCH.into());
    }
    Ok(source)
}

#[derive(Debug)]
pub(super) struct Answer {
    pub text: String,
    pub citations: Vec<Citation>,
}

#[derive(Debug)]
pub(super) struct Citation {
    pub label: String,
    // Win32 EDIT indexes the displayed CRLF text in UTF-16 code units.
    pub start: usize,
    pub end: usize,
}

const DEFAULT_QUESTION: &str =
    "仅根据本次导出的消息和可读附件，总结当前结论、变化、本人责任和待确认事项，逐项引用依据。";
const SUMMARY_LIMIT: &str =
    "本次导出清单超过 64 MiB，未开始模型分析。请缩短时段或勾选较少消息后重新导出。";
pub(super) const QUESTION_BYTES: usize = 24 * 1024;
pub(super) const QUESTION_TOO_LONG: &str = "问题超过 24 KiB，请缩短后再提问。未发送问题。";

pub(super) fn validate_question(question: &str) -> Result<(), String> {
    if question.len() > QUESTION_BYTES {
        return Err(QUESTION_TOO_LONG.into());
    }
    if question.trim_start_matches('\u{feff}').trim().is_empty() || question.contains('\0') {
        return Err("请输入完整、非空的问题。".into());
    }
    Ok(())
}

fn render_summary(
    manifest: &Manifest,
    index: &MessageIndex<'_>,
    report: Summary,
    question: Option<&str>,
) -> Result<Answer, String> {
    let expected = question.unwrap_or(DEFAULT_QUESTION);
    if report.account_id != manifest.account_id
        || report.question != expected.strip_prefix('\u{feff}').unwrap_or(expected).trim()
        || report.conversation_id != manifest.conversation_id
        || report.archive_messages != manifest.count
        || !exact_ids(index, &report.selected_message_ids)
    {
        return Err(MISMATCH.into());
    }
    let title = if question.is_some() {
        "本机模型回答"
    } else {
        "本机模型总结（默认）"
    };
    let mut lines = vec![manifest.heading(title), manifest.gaps()];
    if let Some(scope) = &report.worksheet_scope {
        lines.push(plain(scope));
    }
    match report.status.as_str() {
        "summarized" => {}
        "no_supported_conclusion" => lines.push("所选材料不足以支持明确结论。".into()),
        "no_readable_evidence" => lines.push("未取得可供模型读取的依据，未生成总结。".into()),
        _ => return Err(MISMATCH.into()),
    }
    let mut citations = Vec::new();
    let mut references = HashMap::new();
    for (name, findings) in [
        ("当前结论", report.conclusions),
        ("变化", report.changes),
        ("本人责任", report.responsibilities),
        ("待确认", report.pending),
    ] {
        if !findings.is_empty() {
            lines.push(format!("\r\n{name}"));
        }
        for item in findings {
            if item.sources.is_empty() || item.text.trim().is_empty() {
                return Err(MISMATCH.into());
            }
            let mut ids = Vec::new();
            for source in item.sources {
                let citation = summary_source(manifest, index, &source, false)?;
                let number = references.entry(citation).or_insert_with_key(|text| {
                    let n = citations.len() + 1;
                    let brief = field(&source["document"], "location")
                        .or_else(|| text.lines().next())
                        .unwrap_or_default();
                    let label = format!(
                        "〔{n}〕{}",
                        plain(brief).chars().take(42).collect::<String>()
                    );
                    citations.push((label, format!("〔{n}〕{text}")));
                    n
                });
                ids.push(number.to_string());
            }
            // Only the validated sources can add reference markers to a claim.
            let claim = plain(&item.text).replace('〔', "（").replace('〕', "）");
            lines.push(format!("• {claim} 〔{}〕", ids.join("、")));
        }
    }
    let mut text = lines.join("\r\n");
    let mut offsets = Vec::with_capacity(citations.len());
    if !citations.is_empty() {
        text.push_str("\r\n\r\n原话、图片与文件依据");
        // Never locate a citation by searching untrusted prose for 〔n〕.
        let mut end = text.encode_utf16().count();
        for (label, citation) in citations {
            let start = end + 2;
            end = start + citation.encode_utf16().count();
            offsets.push(Citation { label, start, end });
            text.push_str("\r\n");
            text.push_str(&citation);
        }
    }
    if !report.missing_materials.is_empty() {
        text.push_str("\r\n\r\n模型未读到的材料");
        for row in report.missing_materials {
            text.push_str("\r\n");
            text.push_str(&summary_source(manifest, index, &row, true)?);
        }
    }
    Ok(Answer {
        text,
        citations: offsets,
    })
}

fn summary_error(stderr: &[u8]) -> String {
    let Ok(d) = serde_json::from_slice::<crate::domain::Diagnostic>(stderr) else {
        return "本机模型总结失败，无法核实导出范围。请检查 CLI 是否支持按导出清单总结。".into();
    };
    let reason = match d.code.as_str() {
        "E_SUMMARY_EXPORT_CHANGED" => {
            "导出后消息、附件或清单已变化，或旧导出缺少原文校验信息。请重新预览并导出。"
        }
        "E_SUMMARY_EXPORT_LIMIT" => SUMMARY_LIMIT,
        "E_SUMMARY_SCOPE" => "仅支持已核实的群聊或好友，请返回并重新选择会话。",
        "E_SUMMARY_LOCAL_MODEL" => {
            "该会话未配置可用的本机模型。请点右上角的模型按钮查看，无需开启自动回复。"
        }
        "E_SUMMARY_EXPORT_READER" => {
            "读取导出文件失败，未把文件名当作正文。请核对附件或缩小导出范围。"
        }
        "E_SUMMARY_REFERENCE" => "回答缺少可核对的引用，请重试或返回导出结果检索原话。",
        "E_SUMMARY_RESPONSE" => "模型没有返回带来源的有效结果，请检查模型设置后重试。",
        "E_SUMMARY_SCOPE_CHANGED" | "E_MESSAGE_SELECTION" => {
            "导出内容或模型设置有变，请核对本机模型并重新预览、导出。"
        }
        "E_SUMMARY_RECORD_LIMIT" | "E_MODEL_CONTEXT_LIMIT" => {
            "内容超过模型容量，请缩小导出范围，或打开导出目录查看长原文。"
        }
        "E_MODEL_KEY" => "本机模型缺少访问凭证。请核对配置的密钥环境变量。",
        code if code.starts_with("E_MODEL_") => "未取得有效的本机模型回答，请检查模型服务和配置。",
        "E_SUMMARY_QUESTION" => "未收到完整问题，请检查问题是否为空或超过 24 KiB。",
        _ => "请核对 CLI 版本、导出范围和本机模型设置后重试。",
    };
    format!("本机模型分析未完成（{}）。{reason}", d.code)
}

pub(super) fn summarize(
    export: &ExportResult,
    data: &Path,
    question: Option<&str>,
) -> Result<Answer, String> {
    summarize_with(export, data, question, &mut model_cli())
}

fn summarize_with(
    export: &ExportResult,
    data: &Path,
    question: Option<&str>,
    cli: &mut Command,
) -> Result<Answer, String> {
    if export.count == 0 {
        return Err("本次导出没有消息，无法进行模型分析。".into());
    }
    if let Some(question) = question {
        validate_question(question)?;
    }
    let documents = export.verify(data)?;
    if documents[0].metadata().map_err(|_| MISMATCH)?.len() > crate::core::MAX_MANIFEST {
        return Err(SUMMARY_LIMIT.into());
    }
    let manifest = Manifest::read(&documents[0], export)?;
    if manifest.selection_mode == "snapshot" {
        return Err("本次材料是即时快照，无法核对归档原文。可以使用本机全文检索。".into());
    }
    if !manifest.archive_sha256.as_deref().is_some_and(|digest| {
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return Err("本次导出缺少归档原文摘要，未调用模型。请使用当前版本重新预览并导出。".into());
    }
    let index = manifest.index()?;
    if manifest.selection_mode != "message_ids"
        || !manifest
            .selected_message_ids
            .as_deref()
            .is_some_and(|ids| exact_ids(&index, ids))
    {
        return Err(MISMATCH.into());
    }
    // Only the CLI can check the original messages in the same transaction
    // that reads the model input. Never fall back to an ID or time-range query.
    cli.arg("--data-dir")
        .arg(data)
        .arg("summary")
        .arg(format!("--account={}", export.account))
        .arg(format!("--chat={}", export.chat))
        .arg("--export-directory")
        .arg(&export.directory)
        .arg("--export-sha256")
        .arg(&export.manifest_hash);
    let start_error = "无法启动本机模型，请检查项目的 wechat-cli.exe。";
    let output = if let Some(question) = question {
        // Private questions never go in argv, the environment, or a temp file.
        let mut child = cli
            .arg("--question-stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| start_error)?;
        let sent = child
            .stdin
            .take()
            .is_some_and(|mut input| input.write_all(question.as_bytes()).is_ok());
        let output = child
            .wait_with_output()
            .map_err(|_| "无法读取本机模型回答，请重试。")?;
        if !sent && output.status.success() {
            return Err("问题未能完整传递，请重试。".into());
        }
        output
    } else {
        cli.args(["--question", DEFAULT_QUESTION])
            .output()
            .map_err(|_| start_error)?
    };
    if !output.status.success() {
        return Err(summary_error(&output.stderr));
    }
    let report = serde_json::from_slice(&output.stdout).map_err(|_| MISMATCH)?;
    render_summary(&manifest, &index, report, question)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        core::store::Store,
        domain::{Conversation, ConversationKind},
        sidebar::{
            export_io::{ExportRequest, TimeRange, export_fixture},
            project_files,
        },
    };
    use serde_json::json;
    use std::{fs, net::TcpListener, path::PathBuf, thread};

    pub struct Fixture(pub PathBuf);

    impl Drop for Fixture {
        fn drop(&mut self) {
            let base = project_files().join(".tmp").canonicalize().unwrap();
            assert_eq!(
                self.0.canonicalize().unwrap().parent(),
                Some(base.as_path())
            );
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    impl Fixture {
        pub(in crate::sidebar) fn new() -> Self {
            // Match the pane's project().join("data") spelling. Store::open
            // still canonicalizes its own media paths on Windows.
            let path = project_files()
                .join(".tmp")
                .join(format!("export-actions-{:016x}", getrandom::u64().unwrap()));
            fs::create_dir(&path).unwrap();
            let fixture = Self(path);
            let mut db = Store::open(&fixture.0).unwrap();
            db.save_conversations(&[Conversation {
                account_id: "a".into(),
                id: "chat".into(),
                display_name: "合成班群".into(),
                kind: ConversationKind::Group,
                identity_verified: true,
            }])
            .unwrap();
            let card = r#"<appmsg><type>19</type><recordinfo><datalist><dataitem datatype="17">
                <recordinfo><datalist><dataitem datatype="1">
                <sourcename>内层作者</sourcename><srcMsgCreateTime>1760000001</srcMsgCreateTime>
                <datadesc>分组表在群里</datadesc>
                <refermsgitem><type>3</type><displayname>引文作者</displayname><createtime>1760000000</createtime>
                <referdesc>分组表照片</referdesc></refermsgitem></dataitem>
                <dataitem datatype="8"><datatitle>分组表.xlsx</datatitle></dataitem>
                </datalist></recordinfo></dataitem></datalist></recordinfo></appmsg>"#;
            for (i, (id, kind, text)) in [
                ("first", "text", "请查分组表 -Directory"),
                ("skip", "text", "分组表 不属于本次选择"),
                ("last", "other", card),
            ]
            .into_iter()
            .enumerate()
            {
                let ms = 1760000010000i64 + i as i64 * 1000;
                let message = json!({"account_id":"a", "conversation_id":"chat", "id":id,
                    "timestamp_ms":ms,"sequence":i,"sender_id":"sender","sender_name":"外层发言人",
                    "direction":"incoming","kind":kind,"text":text,"media":[]});
                db.conn
                    .execute(
                        "INSERT INTO messages(account,conversation,id,ts,seq,json,observed)
                    VALUES('a','chat',?1,?2,?3,?4,?2)",
                        rusqlite::params![id, ms, i as i64, message.to_string()],
                    )
                    .unwrap();
            }
            fixture
        }

        fn selected(&self, ids: &[&str]) -> ExportResult {
            export_fixture(
                &ExportRequest {
                    account_id: "a".into(),
                    conversation_id: "chat".into(),
                    range: TimeRange::AllArchived,
                    selected_ids: Some(ids.iter().map(|id| id.to_string()).collect()),
                },
                &self.0,
            )
        }

        fn attach(&self, db: &Store, kind: &str, body: &str, mime: &str, content: &[u8]) {
            use sha2::{Digest, Sha256};
            let media = self.0.join("media");
            fs::create_dir_all(&media).unwrap();
            let path = media
                .canonicalize()
                .unwrap()
                .join(format!("{:x}", Sha256::digest(content)));
            fs::write(&path, content).unwrap();
            let item = json!({"id":"test-file","locator":"synthetic-locator","quality":"original","mime_type":mime});
            let message = json!({"account_id":"a","conversation_id":"chat","id":"media",
                "timestamp_ms":1760000013000i64,"sequence":3,"sender_id":"sender","sender_name":"附件发言人",
                "direction":"incoming","kind":kind,"text":body,"media":[item]});
            db.conn
                .execute(
                    "INSERT INTO messages(account,conversation,id,ts,seq,json,observed)
                VALUES('a','chat','media',1760000013000,3,?1,1760000013000)",
                    [message.to_string()],
                )
                .unwrap();
            db.conn.execute("INSERT INTO media(account,conversation,message,id,json,path,source_json,created)
                VALUES('a','chat','media','test-file',?1,?2,?1,1)",
                rusqlite::params![item.to_string(),path.to_str().unwrap()]).unwrap();
        }
    }

    #[test]
    fn search_only_this_export_and_preserve_origins() {
        let fixture = Fixture::new();
        let result = fixture.selected(&["first", "last"]);
        let text = search(&result, &fixture.0, "分组表").unwrap();
        for expected in [
            "本机全文检索",
            "外层发言人",
            "北京时间",
            "内层作者",
            "转发内层 /0/0",
            "引文作者",
            "分组表照片",
            "未取得引用图片原件",
            "分组表在群里",
            "缺失附件",
            "分组表.xlsx",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        assert!(!text.contains("不属于本次选择"));
        let literal = search(&result, &fixture.0, "-Directory").unwrap();
        assert!(literal.contains("请查分组表 -Directory"));
        assert!(search(&result, &fixture.0, "   ").is_err());
        fs::write(result.directory.join("对话.md"), "另一份导出").unwrap();
        assert!(search(&result, &fixture.0, "分组表").is_err());
    }

    #[test]
    fn search_returns_verified_attachment_content_and_rejects_replacement() {
        use md5::Digest;
        let fixture = Fixture::new();
        let data = &fixture.0;
        let db = Store::open(data).unwrap();
        let content = "名单在下一行\n分组表第二组为小林。".as_bytes();
        let md5 = format!("{:x}", md5::Md5::digest(content));
        let xml = format!(
            "<appmsg><type>6</type><title>通知.txt</title><appattach><fileext>txt</fileext><totallen>{}</totallen><filemd5>{md5}</filemd5></appattach></appmsg>",
            content.len()
        );
        fixture.attach(&db, "other", &xml, "text/plain", content);
        let export = fixture.selected(&["media"]);
        let text = search(&export, data, "第二组").unwrap();
        for expected in [
            "通知.txt",
            "附件/",
            "已核对原件",
            "文本 第 2 行",
            "分组表第二组为小林。",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        let file = fs::read_dir(export.directory.join("附件"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::write(file, "第二组冒名替换").unwrap();
        assert!(search(&export, data, "第二组").is_err());
    }

    #[test]
    fn range_and_checked_results_require_exact_archive_evidence() {
        let fixture = Fixture::new();
        let mut selection = fixture.selected(&["first"]);
        selection.checked = false;
        assert!(
            summarize(&selection, &fixture.0, None)
                .unwrap_err()
                .contains("E_SUMMARY_LOCAL_MODEL")
        );
        let path = selection.directory.join("messages.json");
        let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let mut manifest = original.clone();
        manifest["selection_mode"] = json!("snapshot");
        fs::write(&path, manifest.to_string()).unwrap();
        assert!(
            summarize(&selection, &fixture.0, None)
                .unwrap_err()
                .contains("修改")
        );
        for (field, value, reason) in [
            ("/selection_mode", json!("snapshot"), "快照"),
            ("/selection_mode", json!("range"), "无法将结果对应"),
            ("/archive_sha256", Value::Null, "缺少归档原文摘要"),
            ("/selected_message_ids", json!(["last"]), "无法将结果对应"),
            (
                "/messages/0/direction",
                json!("outgoing"),
                "E_SUMMARY_EXPORT_CHANGED",
            ),
            (
                "/messages/0/sender_name",
                json!("冒名"),
                "E_SUMMARY_EXPORT_CHANGED",
            ),
            (
                "/messages/0/timestamp_ms",
                json!(1760000011000i64),
                "E_SUMMARY_EXPORT_CHANGED",
            ),
        ] {
            let mut manifest = original.clone();
            *manifest.pointer_mut(field).unwrap() = value;
            fs::write(&path, manifest.to_string()).unwrap();
            selection.manifest_hash = crate::sidebar::export_io::read_document(&path).unwrap().1;
            for checked in [false, true] {
                selection.checked = checked;
                let err = summarize(&selection, &fixture.0, None).unwrap_err();
                assert!(err.contains(reason), "{field}: {err}");
            }
        }
    }

    pub(in crate::sidebar) fn serve_once(
        db: &Store,
        answer: impl FnOnce(&Value) -> Value + Send + 'static,
    ) -> thread::JoinHandle<TcpListener> {
        use crate::core::config::{ModelConfig, ReplyConfig};
        use std::{
            io::{BufRead, Read, Write},
            time::{Duration, Instant},
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut cfg = db.config("a", "chat").unwrap();
        cfg.reply = ReplyConfig::FullModel(ModelConfig {
            endpoint: format!("http://{}/chat/completions", listener.local_addr().unwrap()),
            api_key_env: "CARGO_PKG_NAME".into(),
            model: "test-local".into(),
            vision: true,
            system_prompt: String::new(),
            timeout_seconds: 5,
            context_messages: 0,
            max_reply_chars: 100,
        });
        db.save_config(&cfg).unwrap();
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10))
                    }
                    Err(e) => panic!("本机测试端未收到请求 {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line.trim().is_empty() {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse::<usize>().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            for unseen in ["不属于本次选择", "synthetic-locator", "不作为模型文字输入"]
            {
                assert!(!body.to_string().contains(unseen));
            }
            let answer = answer(&body);
            let response = json!({"choices":[{"finish_reason":"stop","message":{"content":answer.to_string()}}]}).to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.len(), response).unwrap();
            listener
        })
    }

    pub fn question_fixture(
        question: String,
    ) -> (Fixture, ExportResult, thread::JoinHandle<TcpListener>) {
        use md5::Digest;
        let fixture = Fixture::new();
        let db = Store::open(&fixture.0).unwrap();
        let content = "校对通知\n分组表第二组为小林。".as_bytes();
        let md5 = format!("{:x}", md5::Md5::digest(content));
        let xml = format!(
            "<appmsg><type>6</type><title>通知.txt</title><appattach><fileext>txt</fileext><totallen>{}</totallen><filemd5>{md5}</filemd5></appattach></appmsg>",
            content.len()
        );
        fixture.attach(&db, "other", &xml, "text/plain", content);
        let export = fixture.selected(&["first", "media"]);
        let mut cli = model_cli();
        let err = summarize_with(&export, &fixture.0, Some(&question), &mut cli).unwrap_err();
        assert!(err.contains("E_SUMMARY_LOCAL_MODEL"), "{err}");
        assert!(cli.get_args().any(|a| a == "--question-stdin"));
        assert!(
            !cli.get_args()
                .any(|a| a == "--question" || a.to_string_lossy().contains("问题末尾"))
        );
        let server = serve_once(&db, move |body| {
            let input: Value =
                serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
            assert_eq!(input["selected_only"], true);
            assert_eq!(input["question"], question);
            let rows = input["records"].as_array().unwrap();
            let message = rows
                .iter()
                .find(|r| r["body"] == "请查分组表 -Directory")
                .unwrap();
            let line = rows
                .iter()
                .find(|r| r["type"] == "document" && r["location"] == "文本 第 2 行")
                .unwrap();
            assert_eq!(line["body"], "分组表第二组为小林。");
            json!({"conclusions":[
                {"text":"请查群里的表 🧭","sources":[message["source"]]},
                {"text":"小林在第二组","sources":[line["source"]]}
            ],"pending":[]})
        });
        (fixture, export, server)
    }

    #[test]
    fn selected_export_through_cli_rejects_same_id_with_changed_text() {
        let fixture = Fixture::new();
        let data = &fixture.0;
        let db = Store::open(data).unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 4)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        fixture.attach(
            &db,
            "image",
            "不作为模型文字输入",
            "image/png",
            png.get_ref(),
        );
        let export = fixture.selected(&["first", "last", "media"]);
        let missing = summarize(&export, data, None).unwrap_err();
        assert!(missing.contains("E_SUMMARY_LOCAL_MODEL"), "{missing}");
        let server = serve_once(&db, move |body| {
            let parts = &body["messages"][1]["content"];
            let input: Value = serde_json::from_str(parts[0]["text"].as_str().unwrap()).unwrap();
            use base64::Engine;
            let image = base64::engine::general_purpose::STANDARD.encode(png.get_ref());
            assert_eq!(
                parts[2]["image_url"]["url"],
                format!("data:image/png;base64,{image}")
            );
            assert_eq!(input["selected_only"], true);
            assert_eq!(input["records"].as_array().unwrap().len(), 3);
            assert_eq!(input["records"][0]["body"], "请查分组表 -Directory");
            assert_eq!(input["records"][1]["body"], "分组表在群里");
            assert_eq!(input["question"], DEFAULT_QUESTION);
            json!({"conclusions":[{"text":"请查看群内分组表","sources":[1,2]}],
                    "pending":[{"text":"请核对图片","sources":[3]}]})
        });
        let request = || summarize(&export, data, None);
        let answer = request();
        let server = server.join();
        let text = answer.unwrap().text;
        let listener = server.unwrap();
        for expected in [
            "本机模型总结",
            "请查看群内分组表",
            "内层作者",
            "转发内层 /0/0",
            "分组表在群里",
            "模型未读到的材料",
            "附件发言人",
            "已证原图",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(!text.contains("不属于本次选择"));
        db.conn
            .execute(
                "UPDATE messages SET json=json_set(json,'$.text','原文已改') WHERE id='first'",
                [],
            )
            .unwrap();
        let changed = request().unwrap_err();
        assert!(changed.contains("E_SUMMARY_EXPORT_CHANGED"), "{changed}");
        assert!(
            search(&export, data, "分组表")
                .unwrap()
                .contains("请查分组表 -Directory")
        );
        db.conn.execute("UPDATE messages SET json=json_set(json,'$.text','请查分组表 -Directory') WHERE id='first'",[]).unwrap();
        let copied = fs::read_dir(export.directory.join("附件"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::write(copied, b"replaced").unwrap();
        let replaced = request().unwrap_err();
        assert!(replaced.contains("E_SUMMARY_EXPORT_CHANGED"), "{replaced}");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn summary_keeps_sheet_scope_word_locations_and_refuses_unbound_answers() {
        let manifest: Manifest=serde_json::from_value(json!({
            "account_id":"a","conversation_id":"chat","count":2,"selection_mode":"message_ids",
            "messages":[
                {"id":"one","sender_name":"甲","media":[{"kind":"file","message_id":"one",
                    "name":"名单.xlsx","path":"附件/1.xlsx","sha256":"sheet","quality":"original"}]},
                {"id":"two","sender_name":"乙","media":[{"kind":"file","message_id":"two",
                    "name":"进展.docx","path":"附件/2.docx","sha256":"word","quality":"original"}]}
            ],"missing_attachments":[],"incomplete_entries":0
        })).unwrap();
        let index = manifest.index().unwrap();
        let report = json!({
            "account_id":"a","conversation_id":"chat","archive_messages":2,
            "selected_message_ids":["one","two"],"question":"哪一组？","status":"summarized",
            "worksheet_scope":"仅提取编号和点名的列。其余行列不在本次结论范围内。",
            "conclusions":[{"text":"第二组〔99〕","sources":[
                {"account_id":"a","conversation_id":"chat","message_id":"one","outer_sender_name":"甲",
                    "source_type":"document","quote":"A4=K-2 | B4=第二组","document":{
                        "attachment":"附件/1.xlsx","sha256":"sheet","quality":"original","excerpted":true,
                        "location":"工作表 名单 · 第 4 行 · A4、B4"}},
                {"account_id":"a","conversation_id":"chat","message_id":"two","outer_sender_name":"乙",
                    "source_type":"document","quote":"第二组完成测试","document":{
                        "attachment":"附件/2.docx","sha256":"word","quality":"original",
                        "location":"Word 第 2–3、5 段"}}
            ]}],"changes":[],"responsibilities":[],"pending":[],"missing_materials":[]
        });
        let render = |report: Value| {
            render_summary(
                &manifest,
                &index,
                serde_json::from_value(report).unwrap(),
                Some("哪一组？"),
            )
        };
        let answer = render(report.clone()).unwrap();
        for text in [
            "其余行列不在本次结论范围内",
            "〔1、2〕",
            "附件/1.xlsx",
            "附件/2.docx",
            "工作表 名单 · 第 4 行 · A4、B4 · 节选",
            "A4=K-2 | B4=第二组",
            "Word 第 2–3、5 段",
            "第二组完成测试",
        ] {
            assert!(answer.text.contains(text), "{text}");
        }
        assert!(!answer.text.contains("〔99〕"));
        assert!(answer.citations[0].label.contains("A4、B4"));
        assert!(answer.citations[1].label.contains("Word 第 2–3、5 段"));
        for key in [
            "/question",
            "/conclusions/0/sources/0/message_id",
            "/conclusions/0/sources/0/outer_sender_name",
            "/conclusions/0/sources/0/document/sha256",
            "/conclusions/0/sources/0/document/attachment",
        ] {
            let mut changed = report.clone();
            *changed.pointer_mut(key).unwrap() = json!("stale");
            assert!(render(changed).is_err(), "{key}");
        }
    }

    #[test]
    fn private_question_limits_and_errors_do_not_expose_input() {
        for invalid in ["", " \r\n", "\u{feff}  ", "前\0后"] {
            assert!(validate_question(invalid).is_err());
        }
        assert!(validate_question(&"问".repeat(8192)).is_ok());
        assert!(validate_question(&"问".repeat(8193)).is_err());
        let diagnostic = crate::domain::Diagnostic::new(
            "E_OTHER",
            "fixture",
            "stage",
            "合成敏感问题",
            "合成敏感问题",
        );
        let error = summary_error(&serde_json::to_vec(&diagnostic).unwrap());
        assert!(error.contains("E_OTHER") && !error.contains("合成敏感问题"));
    }

    #[test]
    fn ocr_requires_matching_location_quality_and_file() {
        let item = json!({"nested_path":"/0", "name":"原名.jpg", "path":"图片/0002.jpg",
            "quality":"thumbnail", "quality_label":"缩略图，非原件", "sha256":"thumb"});
        let card = json!({"id":"one", "sender_name":"转发人",
            "forwarded":{"records":[{"sender":"原作者", "nested_path":"/0"}]},
            "media":[item]});
        let index = HashMap::from([("one", (1, &card))]);
        let (message, source) = origin(&index, "one", "/0", false).unwrap();
        assert!(source.contains("原作者"));
        let mut hit = json!({"kind":"ocr","attachment_name":"原名.jpg","attachment":"图片/0002.jpg",
            "quality":"thumbnail","sha256":"thumb"});
        let file = attachment_line(message, &hit, "/0").unwrap();
        assert!(file.contains("缩略图，非原件") && file.contains("图片/0002.jpg"));
        assert!(origin(&index, "one", "/00", false).is_err());
        assert!(origin(&index, "other", "/0", false).is_err());
        assert!(attachment_line(message, &hit, "").is_err());
        hit["quality"] = json!("original");
        assert!(attachment_line(message, &hit, "/0").is_err());
    }
}
