use super::{Request, Store, scope_error, selection_error, sql_error};
use crate::{
    core::{
        archive_text::structured_text,
        conversation_reply::{direct_images, media_digests},
    },
    domain::{Conversation, Direction, MediaQuality, Message, MessageKind, Result},
};
use rusqlite::params;
use serde::Serialize;
use serde_json::{Value, json};

// A file excerpt gets the author, time and position of the actual file node.
// In particular, a forwarder's identity cannot fill a missing nested author.
pub(super) fn add_documents(rows:&mut Vec<Evidence>, documents:&[super::DocumentLine]) -> Result<()> {
    let mut by_source = std::collections::HashMap::<(String,String),Vec<&super::DocumentLine>>::new();
    for line in documents {
        by_source.entry((line.message_id.clone(),line.nested_path.clone())).or_default().push(line);
    }
    let original = std::mem::take(rows);
    rows.reserve(original.len()+documents.len());
    for entry in original {
        if !matches!(entry.source_type,"file"|"forward"|"other")
            || entry.unavailable_reason.is_none()
        {
            rows.push(entry);
            continue;
        }
        let key = (entry.message_id.clone(),entry.nested_path.clone().unwrap_or_default());
        let Some(lines)=by_source.remove(&key) else {
            rows.push(entry);
            continue;
        };
        for line in lines {
            let mut record=entry.clone();
            record.source_type="document";
            record.document=Some(line.source.clone());
            record.quote=line.text.clone();
            record.unavailable_code=line.source.code.clone();
            record.unavailable_reason=match line.source.code.as_deref() {
                None if record.quote.as_deref().is_some_and(|t|!t.trim().is_empty())=>None,
                Some("missing")=>Some("附件在本次导出中缺失"),
                Some("protected")=>Some("材料含受保护的信息，相关段落未用于总结"),
                Some("unsupported")=>Some("这种文件尚不能读取正文"),
                Some("limit"|"timeout")=>Some("超出本次读取范围，附件正文有缺项"),
                Some("empty")=>Some("未取得可读文件正文"),
                _=>Some("附件正文未能完整核实"),
            };
            rows.push(record);
        }
    }
    if !by_source.is_empty(){return Err(selection_error());}
    Ok(())
}


// All source attributes are taken from the archive. The model can select an
// evidence number but cannot provide any of the fields used for navigation.
#[derive(Clone, Serialize)]
pub(super) struct Evidence {
    #[serde(skip)]
    chat_index: usize,
    #[serde(skip)]
    message_index: usize,
    account_id: String,
    conversation_id: String,
    conversation_name: String,
    message_id: String,
    pub(super) outer_timestamp_ms: Option<i64>,
    pub(super) outer_sender_id: Option<String>,
    pub(super) outer_sender_name: Option<String>,
    pub(super) outer_direction: Direction,
    nested_path: Option<String>,
    source_sender_name: Option<String>,
    source_timestamp_ms: Option<i64>,
    pub(super) source_type: &'static str,
    pub(super) quote: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) unavailable_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable_code: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    media_quality: Vec<MediaQuality>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    media_sha256: Vec<String>,
    #[serde(skip)]
    image: Option<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    document: Option<super::DocumentSource>,
}

impl Evidence {
    fn new(chat: &Conversation, position: (usize, usize), message: &Message, kind: &'static str) -> Self {
        Self {
            chat_index: position.0,
            message_index: position.1,
            account_id: chat.account_id.clone(),
            conversation_id: chat.id.clone(),
            conversation_name: chat.display_name.clone(),
            message_id: message.id.clone(),
            outer_timestamp_ms: message.timestamp_ms,
            outer_sender_id: message.sender_id.clone(),
            outer_sender_name: message.sender_name.clone(),
            outer_direction: message.direction.clone(),
            nested_path: None,
            source_sender_name: message.sender_name.clone(),
            source_timestamp_ms: message.timestamp_ms,
            source_type: kind,
            quote: None,
            unavailable_reason: None,
            unavailable_code: None,
            media_quality: vec![],
            media_sha256: vec![],
            image: None,
            document: None,
        }
    }

    pub(super) fn model_line(&self, number: usize, participant: Option<usize>) -> Value {
        let mut row = json!({
            "source":number, "chat":self.chat_index, "outer_message":self.message_index,
            "outer_time_ms":self.outer_timestamp_ms, "outer_sender":self.outer_sender_name,
            "outer_direction":self.outer_direction, "outer_participant":participant, "speaker":self.source_sender_name,
            "source_time_ms":self.source_timestamp_ms, "nested_path":self.nested_path,
            "type":self.source_type, "body":self.quote, "image_quality":self.media_quality,
        });
        if let Some(doc)=&self.document {
            row["location"]=json!(doc.location);
            row["excerpted"]=json!(doc.excerpted);
            // The sender shared the file. The author of a paragraph cannot be
            // inferred from that fact, even in a two-person conversation.
            row["speaker"]=Value::Null;
        } else if self.nested_path.is_none() && self.source_type=="file_title" {
            row["file_delivery"]=match self.outer_direction {
                Direction::Outgoing=>json!("本人发出此文件"),
                Direction::Incoming=>json!("对方发来此文件"),
                _=>Value::Null,
            };
        }
        row
    }

    // Load pixels only for the current batch, from the same verified blobs
    // that were present at selection time. No image URL or raw XML is trusted.
    pub(super) fn is_image(&self) -> bool {
        self.image.is_some()
    }

    pub(super) fn load_images(&mut self, db: &Store) -> Result<Vec<Value>> {
        let Some(message) = self.image.as_ref() else {
            return Ok(Vec::new());
        };
        let tx = db.conn.unchecked_transaction().map_err(sql_error)?;
        let expected = std::mem::take(&mut self.media_sha256);
        let images = media_digests(db, message).and_then(|current| {
            if current != expected {
                return Err(crate::core::reply::model_error("E_IMAGE_BINDING"));
            }
            direct_images(db, message, true)
        });
        tx.commit().map_err(sql_error)?;
        match images {
            Ok(images) if !images.is_empty() => {
                self.media_sha256 = expected;
                Ok(images)
            }
            Ok(_) => {
                self.unavailable_reason = Some("本条消息没有已核实的图片");
                Ok(Vec::new())
            }
            Err(diagnostic) => {
                self.unavailable_code = Some(diagnostic.code);
                self.unavailable_reason = Some("图片内容、格式、大小或归属未通过读取校验");
                Ok(Vec::new())
            }
        }
    }
}

/// Retrieve before merging chats. A hit pins its full outer card as well as
/// nearby context. Keep possible corrections anywhere in the authorized range,
/// even when they do not repeat the title. A check must still see image
/// evidence and unreadable rows, which cannot be filtered by their text.
pub(super) fn retain_topic(rows: &mut Vec<Evidence>, terms: &[&str]) {
    if terms.is_empty() {
        return;
    }
    let mut keep = std::collections::HashSet::new();
    let mut neighbors = std::collections::HashMap::<(usize,usize),Vec<i64>>::new();
    for row in rows.iter() {
        let text = row.quote.as_deref().unwrap_or_default();
        let hit = terms.iter().any(|term| text.contains(term));
        // “报名成功后不可随意取消” is a participation rule, not a
        // rescheduling announcement. Exclude a clause, never the other
        // clauses of a message, and never veto a direct topic hit.
        let correction = text.split(['。','！','；','\n']).any(|clause|{
            let clue = ["改到","改在","改成","改为","改期","改至","调整至","调整到","调整为",
                "更改","更正","时间有变","有变动","延后","延期","推迟","提前至",
                "提前到","取消","照常","不变","不改","另行通知","以此为准"]
                .iter().any(|term|clause.contains(term));
            clue && !["随意取消","取消需","取消请","如若取消","取消该","取消资格","取消报名",
                "如需取消","昵称","领取时段","评奖资格","参赛资格","名单更改","提前到场","进群后",
                "报名时间","报名截止","活动负责人","报名群","答辩时间","礼堂正门排队","比赛时间","报名将","修改成自己的"]
                .iter().any(|s|clause.contains(s))
        });
        if row.is_image() || hit || correction {
            keep.insert((row.chat_index, row.message_index));
        }
        if hit && let Some(ms) = row.outer_timestamp_ms {
            for i in row.message_index.saturating_sub(3)..=row.message_index.saturating_add(3) {
                neighbors.entry((row.chat_index,i)).or_default().push(ms);
            }
        }
    }
    rows.retain(|row| {
        let key = (row.chat_index,row.message_index);
        row.unavailable_reason.is_some() || keep.contains(&key)
            || row.outer_timestamp_ms.is_some_and(|ms| {
                neighbors.get(&key).is_some_and(|anchors| anchors.iter().any(|t| ms.abs_diff(*t) <= 300_000))
            })
    });
}

pub(super) fn read_archive(
    db: &Store,
    chat: &Conversation,
    index: usize,
    scope: &Request<'_>,
    vision: bool,
    mut visit: impl FnMut(Evidence),
) -> Result<usize> {
    // Keep the primary key next to the decoded message. The public paged
    // view discards that key, and the export API opens a separate snapshot.
    // The selected path starts at the IDs, never at a whole-chat scan.
    let from = if scope.selection.is_some() {
        "json_each(?5) AS selected CROSS JOIN messages AS m ON m.id=selected.value"
    } else {
        "messages AS m"
    };
    let mut stmt = db
        .conn
        .prepare(&format!(
            "SELECT m.id, m.json FROM {from}
         WHERE m.account=?1 AND m.conversation=?2
           AND (?3 IS NULL OR m.ts>=?3) AND (?4 IS NULL OR m.ts<?4)
         ORDER BY COALESCE(m.seq,m.ts,m.observed),m.rowid"
        ))
        .map_err(sql_error)?;
    let mut rows = match scope.selection {
        Some(ids) => stmt.query(params![
            chat.account_id,
            chat.id,
            scope.since,
            scope.before,
            crate::core::store::encode(&ids)?
        ]),
        None => stmt.query(params![chat.account_id, chat.id, scope.since, scope.before]),
    }
    .map_err(sql_error)?;
    let mut count = 0;
    let mut entries = Vec::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        let id: String = row.get(0).map_err(sql_error)?;
        let json: String = row.get(1).map_err(sql_error)?;
        let mut message: Message = serde_json::from_str(&json).map_err(crate::core::json_error)?;
        if message.account_id != chat.account_id
            || message.conversation_id != chat.id
            || id.trim().is_empty()
            || message.id != id
            || scope
                .since
                .is_some_and(|s| message.timestamp_ms.is_none_or(|t| t < s))
            || scope
                .before
                .is_some_and(|b| message.timestamp_ms.is_none_or(|t| t >= b))
        {
            return Err(if scope.selection.is_some() {
                selection_error()
            } else {
                scope_error()
            });
        }
        // Source quality is not the locally acquired quality.
        if message.kind == MessageKind::Image && !message.media.is_empty() {
            message = db.message(&chat.account_id, &chat.id, &id)?;
        }
        count += 1;
        collect(
            db,
            chat,
            (index, count),
            message,
            vision,
            scope.legacy_group,
            &mut entries,
        );
        for entry in entries.drain(..) {
            visit(entry);
        }
    }
    if scope.selection.is_some_and(|ids| count != ids.len()) {
        return Err(selection_error());
    }
    Ok(count)
}

fn collect(
    db: &Store,
    chat: &Conversation,
    position: (usize, usize),
    mut message: Message,
    vision: bool,
    legacy_group: bool,
    rows: &mut Vec<Evidence>,
) {
    let source = |kind| Evidence::new(chat, position, &message, kind);
    if let Some(card) = structured_text(&message) {
        if card.kind == "引用"
            && let Some(text) = card.title
        {
            let mut outer = source("text");
            outer.quote = Some(text);
            rows.push(outer);
        }
        for record in card.records {
            let mut inner = source(if card.kind == "引用" { "quote" } else { "forward" });
            inner.source_sender_name = record.sender_name;
            inner.source_timestamp_ms = record.time_ms;
            inner.nested_path = record.nested_path;
            inner.quote = record.text;
            inner.unavailable_reason = record.unavailable_reason;
            rows.push(inner);
        }
        return;
    }
    match message.kind {
        MessageKind::Text => {
            let mut row = source("text");
            row.quote = message.text.filter(|s| !s.trim().is_empty());
            row.unavailable_reason = row.quote.is_none().then_some("归档未提供可读文字");
            rows.push(row);
        }
        MessageKind::Image => {
            let mut row = source("image");
            row.media_quality = message.media.iter().map(|m| m.quality.clone()).collect();
            if message.media.is_empty() || message.media.iter().any(|m| m.quality == MediaQuality::Missing) {
                row.unavailable_reason = Some("归档中缺少已保存的图片");
            } else if !vision {
                row.unavailable_reason = Some("本次仅总结文字，未读取图片内容");
            } else {
                match media_digests(db, &message) {
                    Ok(digests) => {
                        row.media_sha256 = digests;
                        message.text = None;
                        row.image = Some(message);
                    }
                    Err(diagnostic) => {
                        row.unavailable_code = Some(diagnostic.code);
                        row.unavailable_reason = Some("归档中图片身份或本地文件未能核实");
                    }
                }
            }
            rows.push(row);
        }
        MessageKind::Other => {
            if !legacy_group && let Some(title) = message.text.as_deref().and_then(file_title) {
                let mut row = source("file_title");
                row.quote = Some(title);
                rows.push(row);
                let mut missing = source("file");
                missing.unavailable_reason = Some("已取得文件名，未读取文件正文");
                rows.push(missing);
            } else {
                let mut missing = source("other");
                missing.unavailable_reason = Some("消息或附件内容不可读，未把来源 XML 当作文字");
                rows.push(missing);
            }
        }
    }
}

// A file's visible name can answer "which group shared this file?". Do not
// send the attachment XML, transport credentials or arbitrary local paths.
fn file_title(raw: &str) -> Option<String> {
    use roxmltree::{Document, Node, ParsingOptions};
    fn only<'a, 'b>(node: Node<'a, 'b>, tag: &str) -> Option<Node<'a, 'b>> {
        let mut matches = node.children().filter(|child| child.has_tag_name(tag));
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }
    if raw.len() > 16 * 1024 * 1024 {
        return None;
    }
    let xml = Document::parse_with_options(
        raw.trim_end_matches('\0'),
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 100_000,
            ..ParsingOptions::default()
        },
    )
    .ok()?;
    let root = xml.root_element();
    let app = if root.has_tag_name("appmsg") {
        root
    } else {
        only(root, "appmsg")?
    };
    if only(app, "type")?.text()?.trim() != "6" {
        return None;
    }
    let title = only(app, "title")?.text()?.trim();
    (!title.is_empty() && !title.contains(['\\', '/']) && !title.chars().any(char::is_control))
        .then(|| title.to_owned())
}
