//! 按会话、日期和文件名定位一条直接文件消息。只把该条 ID 交给导出脚本。
use super::*;
use crate::{
    core::export_summary::fingerprint,
    domain::{Message, MessageKind},
};
use roxmltree::{Document, Node, ParsingOptions};
use std::io::Write;

fn usage() -> Diagnostic {
    issue(
        "E_OWNER_ATTACHMENT_REQUEST",
        "请写明项目、会话全名、北京时间日期和文件名。例如「取附件 星辰桥 Example 2026-12-11 | 问题清单」。",
    )
}

fn unavailable() -> Diagnostic {
    issue(
        "E_OWNER_ATTACHMENT_UNVERIFIED",
        "未能核实对应的附件原件。请在电脑上检查下载状态、文件名、大小和内容，未返回其他文件。",
    )
}

fn too_large() -> Diagnostic {
    issue("E_PICKUP_SIZE", "附件超过 25 MiB，未返回文件。")
}

fn body(text: &str) -> &str {
    let text = text.trim().trim_end_matches(['。', '!', '！']);
    text.strip_prefix('请').unwrap_or(text).trim_start()
}

pub(super) fn recognizes(text: &str) -> bool {
    let text = body(text);
    text.starts_with("取附件")
        || text.starts_with('把')
            && (text.contains("日的") && text.contains('月')
                || text.contains("附件") && text.contains("原件"))
}

const ALLOWED: &[&str] = &["doc", "docx", "xls", "xlsx", "pdf", "pptx", "txt", "md"];

struct Request<'a> {
    who: &'a str,
    date: &'a str,
    term: String,
    formats: &'static [&'static str],
}

fn request(text: &str) -> Result<Request<'_>> {
    if text.chars().any(char::is_control) || text.contains(['?', '？', '\u{2028}', '\u{2029}']) {
        return Err(usage());
    }
    let text = body(text);
    let (prefix, term) = if let Some(explicit) = text.strip_prefix("取附件") {
        explicit.split_once('|').ok_or_else(usage)?
    } else {
        let rest = text.strip_prefix('把').ok_or_else(usage)?.trim_end();
        let rest = ["发给我", "给我", "发我"]
            .into_iter()
            .find_map(|end| rest.strip_suffix(end))
            .ok_or_else(usage)?;
        let (prefix, term) = rest.split_once("日的").ok_or_else(usage)?;
        let term = term.trim();
        let term = term.strip_prefix("那份").unwrap_or(term).trim();
        (prefix, term.strip_suffix("原件").unwrap_or(term))
    };
    let (who, date) = prefix
        .trim()
        .rsplit_once(char::is_whitespace)
        .ok_or_else(usage)?;
    let mut term = term.trim().to_lowercase();
    let mut formats = ALLOWED;
    for (suffix, allowed) in [
        ("excel", &["xls", "xlsx"][..]),
        ("word", &["doc", "docx"][..]),
        ("pdf", &["pdf"][..]),
        ("ppt", &["pptx"][..]),
    ] {
        if let Some(label) = term.strip_suffix(suffix)
            && !label.ends_with('.')
            && !label.is_empty()
        {
            formats = allowed;
            term = label.trim().to_owned();
            break;
        }
    }
    if !term.chars().any(char::is_alphanumeric)
        || term.contains(['|', '/', '\\', ':', '*'])
        || term.ends_with(['吗', '呢', '么'])
    {
        return Err(usage());
    }
    Ok(Request {
        who: who.trim(),
        date,
        term,
        formats,
    })
}

impl Request<'_> {
    fn matches(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        let Some((stem, ext)) = name.rsplit_once('.') else {
            return false;
        };
        self.formats.contains(&ext)
            && if self
                .term
                .rsplit_once('.')
                .is_some_and(|(_, ext)| ALLOWED.contains(&ext))
            {
                self.term == name
            } else {
                stem.contains(&self.term)
            }
    }
}

fn range(db: &Store, since: &str, date: &str, now: i64) -> Result<(i64, i64)> {
    let earliest = conversation::start_ms(db, since)?;
    let day = |day: &str| conversation::start_ms(db, &format!("{day}T00:00:00+08:00"));
    let overlap = |start: i64| {
        (earliest < now && start < now && start + DAY > earliest)
            .then_some((start.max(earliest), (start + DAY).min(now)))
    };
    let outside = || {
        issue(
            "E_OWNER_ATTACHMENT_RANGE",
            "所选日期不在项目授权期内，请核对日期。",
        )
    };
    if let Some((m, d)) = date.split_once('月') {
        let digits =
            |v: &str| v.len() <= 2 && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
        if !digits(m) || !digits(d) {
            return Err(usage());
        }
        let year = clock(db, now)?[..4].parse::<i32>().map_err(|_| invalid())?;
        let first = clock(db, earliest)?[..4]
            .parse::<i32>()
            .map_err(|_| invalid())?;
        day(&format!("2000-{m:0>2}-{d:0>2}")).map_err(|_| usage())?;
        let mut found = None;
        for y in (first..=year).rev() {
            let Ok(start) = day(&format!("{y:04}-{m:0>2}-{d:0>2}")) else {
                continue;
            };
            if start + DAY <= earliest {
                break;
            }
            if let Some(bounds) = overlap(start)
                && found.replace(bounds).is_some()
            {
                return Err(issue(
                    "E_OWNER_ATTACHMENT_YEAR",
                    "项目期内有多个年份符合这个日期。请用「取附件 项目名 会话全名 年-月-日 | 文件名」指定年份。",
                ));
            }
        }
        found.ok_or_else(outside)
    } else {
        if date.len() != 10 {
            return Err(usage());
        }
        overlap(day(date).map_err(|_| usage())?).ok_or_else(outside)
    }
}

// 只读最外层 appmsg 的文件元数据。不能把聊天正文、转发内的标题或本机同名文件当作命中。
#[derive(PartialEq, Eq)]
pub(super) struct Card {
    pub(super) name: String,
    pub(super) md5: String,
    pub(super) size: u64,
}

fn only<'a, 'b>(node: Node<'a, 'b>, tag: &str) -> Option<Node<'a, 'b>> {
    let mut values = node.children().filter(|x| x.has_tag_name(tag));
    let first = values.next()?;
    values.next().is_none().then_some(first)
}

pub(super) fn card(msg: &Message) -> Option<Card> {
    if msg.kind != MessageKind::Other {
        return None;
    }
    let raw = msg.text.as_deref()?.trim_end_matches('\0');
    let xml = Document::parse_with_options(
        raw,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 100_000,
            ..Default::default()
        },
    )
    .ok()?;
    let root = xml.root_element();
    let app = if root.has_tag_name("msg") {
        only(root, "appmsg")?
    } else if root.has_tag_name("appmsg") {
        root
    } else {
        return None;
    };
    if only(app, "type")?.text()?.trim() != "6" {
        return None;
    }
    let name = only(app, "title")?.text()?.to_owned();
    let attach = only(app, "appattach");
    let mut hashes = [Some(app), attach]
        .into_iter()
        .flatten()
        .flat_map(|node| node.children())
        .filter(|x| x.has_tag_name("md5") || x.has_tag_name("filemd5"))
        .filter_map(|x| x.text())
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .collect::<BTreeSet<_>>();
    let md5 = if hashes.len() == 1 {
        hashes.pop_first()?
    } else {
        String::new()
    };
    let size = attach
        .and_then(|a| only(a, "totallen"))
        .and_then(|n| n.text())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    // 未下载或缺少摘要的同名消息也要参与消歧。
    Some(Card { name, md5, size })
}

fn locate(
    db: &Store,
    chat: &Conversation,
    req: &Request,
    bounds: (i64, i64),
) -> Result<(Message, Card)> {
    let mut found = None;
    let mut cursor = None;
    loop {
        let page = db.message_page_in_range(
            &chat.account_id,
            &chat.id,
            100,
            (Some(bounds.0), Some(bounds.1)),
            Some("<appmsg"),
            cursor.as_deref(),
        )?;
        for msg in page.messages {
            let Some(meta) = card(&msg).filter(|c| req.matches(&c.name)) else {
                continue;
            };
            if msg.account_id != chat.account_id
                || msg.conversation_id != chat.id
                || msg.id.trim().is_empty()
                || !msg
                    .timestamp_ms
                    .is_some_and(|t| (bounds.0..bounds.1).contains(&t))
            {
                return Err(unavailable());
            }
            if found.replace((msg, meta)).is_some() {
                return Err(issue(
                    "E_OWNER_ATTACHMENT_AMBIGUOUS",
                    "当天有多条文件消息符合条件，未猜测版本。请写完整文件名，仍同名时请在电脑上核对。",
                ));
            }
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    found.ok_or_else(|| {
        issue(
            "E_OWNER_ATTACHMENT_MISSING",
            "当天该会话的已授权本机归档里没有唯一匹配的直接文件消息，请核对文件名和日期。",
        )
    })
}

pub(super) fn extension(name: &str) -> Result<String> {
    let (base, ext) = name.rsplit_once('.').ok_or_else(unavailable)?;
    let ext = ext.to_ascii_lowercase();
    if base.trim().is_empty()
        || !ALLOWED.contains(&ext.as_str())
        || name.encode_utf16().count() > 255
        || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
    {
        return Err(unavailable());
    }
    Ok(ext)
}

// Shared ID-only path for the single-file and submitted-material requests.
// Time bounds are an extra constraint on the IDs, never a fallback selection.
pub(super) fn selected_export(db: &Store, messages: &[Message], stem: &str) -> Result<Export> {
    let msg = messages.first().ok_or_else(unavailable)?;
    let mut ids = BTreeSet::new();
    let mut first = i64::MAX;
    let mut last = i64::MIN;
    for item in messages {
        let stamp = item.timestamp_ms.ok_or_else(unavailable)?;
        if item.account_id != msg.account_id || item.conversation_id != msg.conversation_id
            || item.id.trim().is_empty() || !ids.insert(&item.id) {
            return Err(unavailable());
        }
        first = first.min(stamp);
        last = last.max(stamp);
    }
    let since = clock(db, first)?;
    let before = clock(db, last.checked_add(1).ok_or_else(unavailable)?)?;
    let raw = db.root.to_str().ok_or_else(invalid)?;
    let data = Path::new(raw.strip_prefix(r"\\?\").unwrap_or(raw));
    let root = data.join("exports");
    if root.try_exists().map_err(|_| invalid())? {
        file_pickup::validate_path(&root, true)?;
    }
    let path = data.join("agenda").join(format!(".{stem}.json"));
    let ids = json!({"account_id": msg.account_id, "conversation_id": msg.conversation_id, "message_ids":ids}).to_string();
    let mut file = fs::File::create_new(&path).map_err(|_| invalid())?;
    let written = file.write_all(ids.as_bytes());
    drop(file);
    let result: Result<Export> = written.map_err(|_| invalid()).and_then(|_| {
        let selected = fs::File::options()
            .read(true)
            .share_mode(1)
            .open(&path)
            .map_err(|_| invalid())?;
        if read_file(
            &directory(db)?,
            path.file_name()
                .and_then(|v| v.to_str())
                .ok_or_else(invalid)?,
            ids.len() as u64,
        )? != ids.as_bytes()
        {
            return Err(unavailable());
        }
        let receipt = run(
            script("export-chat.ps1")
                .arg("-DataDirectory")
                .arg(data)
                .args([
                    "-Account",
                    &msg.account_id,
                    "-ConversationId",
                    &msg.conversation_id,
                    "-Since",
                    &since,
                    "-Before",
                    &before,
                    "-OutputName",
                    stem,
                ])
                .arg("-MessageIdsFile")
                .arg(&path),
            "所选消息的归档或原件无法核对，未返回附件。",
        );
        drop(selected);
        receipt
    });
    fs::remove_file(&path).map_err(|_| invalid())?;
    let receipt = result?;
    if receipt.output != root.join(stem) || receipt.messages != messages.len() {
        return Err(unavailable());
    }
    Ok(receipt)
}

fn single_export(db: &Store, msg: &Message, ext: &str) -> Result<PathBuf> {
    let stem = format!("owner-file-{:016x}", getrandom::u64().map_err(|_| invalid())?);
    let receipt = selected_export(db, std::slice::from_ref(msg), &stem)?;
    if receipt.incomplete_entries != 0 || receipt.missing_attachments != 0 {
        return Err(unavailable());
    }
    Ok(db
        .root
        .join("exports")
        .join(stem)
        .join("附件")
        .join(format!("000001.{ext}")))
}

pub(super) fn prepare(
    db: &Store,
    scope: &Access,
    project: &str,
    text: &str,
    apply: bool,
) -> Result<Response> {
    if !scope.export {
        return Err(issue(
            "E_OWNER_ACTION_DENIED",
            "尚未授权本人助手取回项目聊天附件。",
        ));
    }
    let req = request(text)?;
    let target = chat(db, scope, project, req.who)?;
    if !req
        .who
        .strip_suffix(&target.display_name)
        .is_some_and(|prefix| identifies(prefix.trim(), project))
    {
        return Err(usage());
    }
    let bounds = range(db, &scope.projects[project].since, req.date, now_ms())?;
    let (msg, meta) = locate(db, &target, &req, bounds)?;
    let ext = extension(&meta.name)?;
    if meta.size > LIMIT {
        return Err(too_large());
    }
    if meta.size == 0 || meta.md5.len() != 32 || !meta.md5.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(unavailable());
    }
    if !apply {
        return Err(issue(
            "E_OWNER_PREVIEW",
            "只找到一条文件消息，尚未核实原件，未导出或发送。需要取件时在本机指定 --apply。",
        ));
    }
    let path = single_export(db, &msg, &ext)?;
    let bytes = checked(db, &path, &meta.name, None, Some(&msg))?;
    if chat(db, scope, project, req.who)? != target || locate(db, &target, &req, bounds)?.0 != msg {
        return Err(unavailable());
    }
    Ok(Response::Prepared {
        name: meta.name,
        path,
        bytes,
    })
}

pub(super) fn read(db: &Store, path: &Path, name: &str, wanted: &str) -> Result<Vec<u8>> {
    checked(db, path, name, Some(wanted), None)
}

fn checked(
    db: &Store,
    path: &Path,
    name: &str,
    wanted: Option<&str>,
    expected: Option<&Message>,
) -> Result<Vec<u8>> {
    let ext = extension(name)?;
    let leaf = format!("000001.{ext}");
    let root = db.root.join("exports");
    let dir = path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(unavailable)?;
    let nonce = dir
        .file_name()
        .and_then(|v| v.to_str())
        .and_then(|v| v.strip_prefix("owner-file-"))
        .ok_or_else(unavailable)?;
    let assets = dir.join("附件");
    if nonce.len() != 16
        || !nonce.bytes().all(|x| x.is_ascii_hexdigit())
        || dir.parent() != Some(root.as_path())
        || path.as_os_str() != assets.join(&leaf).as_os_str()
    {
        return Err(unavailable());
    }
    for folder in [root.as_path(), dir, assets.as_path()] {
        file_pickup::validate_path(folder, true).map_err(|_| unavailable())?;
    }
    let doc = load_json(dir, "messages.json")?;
    let [msg] = array(&doc, "messages") else {
        return Err(unavailable());
    };
    let [item] = array(&doc, "attachments") else {
        return Err(unavailable());
    };
    let account = s(&doc, "account_id");
    let chat = s(&doc, "conversation_id");
    let id = s(msg, "id");
    if account != account_id(db)?
        || id.is_empty()
        || chat.is_empty()
        || doc["selection_mode"] != "message_ids"
        || doc["selected_message_ids"] != json!([id])
        || doc["count"] != 1
        || doc["missing_attachments"] != json!([])
        || doc["incomplete_entries"] != 0
        || msg["kind"] != "file"
        || !msg["unavailable_reason"].is_null()
        || msg["file"]["name"] != name
        || msg["text"] != name
        || msg["media"] != doc["attachments"]
        || item["message_id"] != id
        || item["kind"] != "file"
        || item["name"] != name
        || item["path"] != format!("附件/{leaf}")
        || item["quality"] != "original"
        || item["readable_is_derivative"] != false
        || !item["unavailable_reason"].is_null()
        || !s(item, "nested_path").is_empty()
        || !s(item, "forward_entry").is_empty()
        || !matches!(s(item, "source"), "archive" | "local")
    {
        return Err(unavailable());
    }
    let source = db.message(account, chat, id).map_err(|_| unavailable())?;
    let stamp = source.timestamp_ms.ok_or_else(unavailable)?;
    let meta = card(&source).ok_or_else(unavailable)?;
    if source.account_id != account
        || source.conversation_id != chat
        || source.id != id
        || expected.is_some_and(|m| m != &source)
        || doc["archive_sha256"] != fingerprint(std::iter::once(&source))?
        || doc["since"] != clock(db, stamp)?
        || doc["before"] != clock(db, stamp.checked_add(1).ok_or_else(unavailable)?)?
        || msg["timestamp_ms"] != stamp
        || msg["sender_id"] != json!(source.sender_id)
        || msg["sender_name"] != json!(source.sender_name)
        || msg["direction"] != json!(source.direction)
        || meta.name != name
        || meta.size == 0
        || meta.size > LIMIT
        || item["size_bytes"] != meta.size
        || item["md5"] != meta.md5
        || !s(&msg["file"], "md5").eq_ignore_ascii_case(&meta.md5)
        || s(&msg["file"], "size_bytes").trim().parse::<u64>().ok() != Some(meta.size)
    {
        return Err(unavailable());
    }
    let bytes = read_file(&assets, &leaf, LIMIT)?;
    let digest = sha(&bytes);
    if bytes.len() as u64 != meta.size
        || format!("{:x}", md5::Md5::digest(&bytes)) != meta.md5
        || item["sha256"] != digest
        || wanted.is_some_and(|v| v != digest)
        || !document(&ext, &bytes)
    {
        return Err(unavailable());
    }
    Ok(bytes)
}

// 对已核实摘要的内存字节做格式核对。既不以扩展名证明文档类型，也不解压到磁盘或启动 Office。
pub(super) fn document(ext: &str, bytes: &[u8]) -> bool {
    match ext {
        "pdf" => {
            bytes.starts_with(b"%PDF-")
                && bytes[bytes.len().saturating_sub(1024)..]
                    .windows(5)
                    .any(|w| w == b"%%EOF")
        }
        "txt" | "md" => std::str::from_utf8(bytes).is_ok_and(|text| {
            let text = text.trim_start_matches('\u{feff}').trim_start();
            !text.starts_with("#!")
                && !text.starts_with("MZ")
                && !text.chars().any(|c| c.is_control() && !c.is_whitespace())
        }),
        "doc" if bytes.starts_with(br"{\rtf") => true,
        "doc" | "xls" => {
            if bytes.len() < 1024
                || bytes.len() % 512 != 0
                || !bytes.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1")
            {
                return false;
            }
            let mut found = false;
            for entry in bytes[512..]
                .chunks_exact(128)
                .filter(|e| matches!(e[66], 1 | 2))
            {
                let len = u16::from_le_bytes([entry[64], entry[65]]) as usize;
                if !(4..=64).contains(&len) || len % 2 != 0 {
                    continue;
                }
                let label = String::from_utf16_lossy(
                    &entry[..len - 2]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect::<Vec<_>>(),
                );
                match label.as_str() {
                    "VBA" | "_VBA_PROJECT_CUR" | "Macros" => return false,
                    "WordDocument" if ext == "doc" && entry[66] == 2 => found = true,
                    "Book" | "Workbook" if ext == "xls" && entry[66] == 2 => found = true,
                    _ => {}
                }
            }
            found
        }
        "docx" | "xlsx" | "pptx" if bytes.starts_with(b"PK\x03\x04") => {
            // 沿用导出器的 ZipArchive 读法，补上 Excel、演示稿和主文档类型核对。
            let Ok(mut child) = Command::new("pwsh.exe").creation_flags(0x08000000)
                .args(["-NoLogo","-NoProfile","-NonInteractive","-Command",r#"
                $ErrorActionPreference='Stop'
                $buf=[IO.MemoryStream]::new()
                [Console]::OpenStandardInput().CopyTo($buf)
                $buf.Position=0
                $zip=[IO.Compression.ZipArchive]::new($buf,[IO.Compression.ZipArchiveMode]::Read)
                try {
                    $main=@{docx='word/document.xml';xlsx='xl/workbook.xml';pptx='ppt/presentation.xml'}[$env:WX_DOCUMENT_KIND]
                    if (!$main -or !$zip.GetEntry($main).Length -or !$zip.GetEntry('[Content_Types].xml').Length) {exit 1}
                    $expected=@{docx='document';xlsx='workbook';pptx='presentation'}[$env:WX_DOCUMENT_KIND]
                    $settings=[Xml.XmlReaderSettings]::new()
                    $settings.DtdProcessing=[Xml.DtdProcessing]::Prohibit
                    $settings.XmlResolver=$null
                    $settings.MaxCharactersInDocument=1MB
                    $settings.CloseInput=$true
                    $reader=[Xml.XmlReader]::Create($zip.GetEntry($main).Open(),$settings)
                    try {
                        if ($reader.MoveToContent() -ne 'Element' -or $reader.LocalName -cne $expected) {exit 1}
                    } finally { $reader.Dispose() }
                    $seen=[Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
                    foreach($entry in $zip.Entries) {
                        if (!$seen.Add($entry.FullName) -or $entry.FullName -match '(^|/)vbaProject\.bin$|\.(exe|msi|cmd|bat|ps1|vbs|js|lnk|scr|com|hta|zip|7z|rar)$') {exit 1}
                    }
                } finally { $zip.Dispose() }
                "#])
                .env("WX_DOCUMENT_KIND",ext).stdin(Stdio::piped()).stdout(Stdio::null())
                .stderr(Stdio::null()).spawn() else { return false; };
            let written = child
                .stdin
                .take()
                .is_some_and(|mut pipe| pipe.write_all(bytes).is_ok());
            child.wait().is_ok_and(|s| s.success()) && written
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;
