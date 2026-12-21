use super::{Store, decode, encode, local_media, sql_error};
use crate::core::{config::SourceConfig, error, io_error};
use crate::domain::{Diagnostic, Direction, MediaQuality, MediaRef, Message, MessageKind, Result};
use rusqlite::params;
use serde::{Deserialize, Deserializer, Serialize, de::IntoDeserializer};
use std::{collections::BTreeSet, io::Read, path::Path, time::Duration};

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum ScopedSelection {
    Archive {
        account_id: String,
        conversation_id: String,
        message_ids: Vec<String>,
    },
    Source {
        account_id: String,
        conversation_id: String,
        server_ids: Vec<String>,
    },
    Snapshot {
        account_id: String,
        conversation_id: String,
        selection_id: String,
        expected_count: usize,
        messages: Vec<SnapshotMessage>,
    },
}

// The archive types tolerate unknown fields for compatibility. At this input
// boundary, only named Message / MediaRef fields are legal, even inside arrays.
// In particular, never silently discard credentials, paths or identity claims.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum SnapshotMessage {
    Item {
        account_id: String,
        conversation_id: String,
        id: String,
        sender_id: String,
        sender_name: Option<String>,
        timestamp_ms: i64,
        sequence: Option<i64>,
        #[serde(deserialize_with = "enum_string")]
        direction: Direction,
        #[serde(deserialize_with = "enum_string")]
        kind: MessageKind,
        text: Option<String>,
        media: Vec<SnapshotMedia>,
    },
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum SnapshotMedia {
    Item {
        id: String,
        locator: String,
        #[serde(deserialize_with = "enum_string")]
        quality: MediaQuality,
        mime_type: Option<String>,
        unavailable_reason: Option<String>,
    },
}

// Serde also accepts {"incoming":null} for a unit variant. Require the wire
// representation emitted by Message, then reuse the domain enum's variants.
fn enum_string<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> std::result::Result<T, D::Error> {
    T::deserialize(String::deserialize(input)?.into_deserializer())
}

#[derive(Serialize)]
pub(crate) struct SelectedMessages {
    selection_mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    selection_id: Option<String>,
    selected_message_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    archive_sha256: Option<String>,
    messages: Vec<Message>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    missing_media: Vec<MissingMedia>,
}

#[derive(Serialize)]
struct MissingMedia {
    message_id: String,
    unavailable_reason: &'static str,
}

fn invalid(reason: &str) -> Diagnostic {
    error(
        "E_MESSAGE_SELECTION",
        "selection",
        reason,
        "核对范围并重新选择消息",
    )
}

fn malformed() -> Diagnostic {
    invalid(
        "选择格式无效，请提供 message_ids、server_ids 或带有 selection_id、expected_count 的完整消息快照",
    )
}

fn snapshot_id(id: &str) -> bool {
    !matches!(id, "" | "." | "..")
        && id.chars().count() <= 4096
        && id
            .chars()
            .all(|c| c.is_alphanumeric() || "-_.:@".contains(c))
        && !(id.as_bytes().get(1) == Some(&b':') && id.as_bytes()[0].is_ascii_alphabetic())
}

fn snapshot_media(items: Vec<SnapshotMedia>) -> Result<Vec<MediaRef>> {
    let mut seen = BTreeSet::new();
    let mut refs = Vec::with_capacity(items.len());
    for SnapshotMedia::Item {
        id,
        locator,
        quality,
        mime_type,
        unavailable_reason,
    } in items
    {
        if !snapshot_id(&id) || !seen.insert(id.clone()) || !locator.is_empty() {
            return Err(invalid(
                "快照附件须有唯一标识，locator 必须为空，不能提供文件或凭证",
            ));
        }
        // This transport has no bytes. Do not treat a claimed quality as an
        // acquisition or look up coincident IDs in the archive.
        refs.push(local_media(
            MediaRef {
                id,
                locator,
                quality,
                mime_type,
                unavailable_reason: unavailable_reason
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| Some("本次快照未提供附件内容".into())),
            },
            None,
            None,
        ));
    }
    Ok(refs)
}

// IDs describe this input only. A read-only query can validate the supplied
// scope and membership, but cannot attest a live selection or consume a nonce.
fn snapshot(
    account: &str,
    chat: &str,
    (since, before): (Option<i64>, Option<i64>),
    selection_id: String,
    expected_count: usize,
    items: Vec<SnapshotMessage>,
) -> Result<SelectedMessages> {
    if !snapshot_id(account) || !snapshot_id(chat) || !snapshot_id(&selection_id) {
        return Err(invalid("快照账号、会话或选择标识无效"));
    }
    if items.is_empty() || items.len() != expected_count {
        return Err(invalid("快照为空或条数与所选数量不一致，已停止整次导出"));
    }
    let mut seen = BTreeSet::new();
    let mut messages = Vec::with_capacity(items.len());
    let mut missing_media = Vec::new();
    for SnapshotMessage::Item {
        account_id,
        conversation_id,
        id,
        sender_id,
        sender_name,
        timestamp_ms,
        sequence,
        direction,
        kind,
        text,
        media,
    } in items
    {
        if account_id != account
            || conversation_id != chat
            || !snapshot_id(&id)
            || !seen.insert(id.clone())
        {
            return Err(invalid("快照含其他账号、会话、无效或重复的消息标识"));
        }
        // Milliseconds must also be representable by the exporter's UTC+8 clock.
        if !(1..=253_402_271_999_999).contains(&timestamp_ms)
            || since.is_some_and(|s| timestamp_ms < s)
            || before.is_some_and(|b| timestamp_ms >= b)
        {
            return Err(invalid("快照消息时间无效或超出本次范围"));
        }
        if !snapshot_id(&sender_id)
            || direction == Direction::Unknown
            || (direction == Direction::Outgoing) != (sender_id == account)
        {
            return Err(invalid("快照消息缺少作者身份，或方向与作者不符"));
        }
        if text.as_deref().is_none_or(|s| s.trim().is_empty())
            && (kind == MessageKind::Text || (kind == MessageKind::Other && media.is_empty()))
        {
            return Err(invalid("快照消息缺少正文或附件信息"));
        }
        if kind == MessageKind::Image && media.is_empty() {
            // Do not generate a fake media ID for an absent reference.
            missing_media.push(MissingMedia {
                message_id: id.clone(),
                unavailable_reason: "本次快照未提供图片内容及附件标识",
            });
        }
        messages.push(Message {
            account_id,
            conversation_id,
            id,
            sender_id: Some(sender_id),
            sender_name,
            timestamp_ms: Some(timestamp_ms),
            sequence,
            direction,
            kind,
            text,
            media: snapshot_media(media)?,
        });
    }
    Ok(SelectedMessages {
        selection_mode: "snapshot",
        selection_id: Some(selection_id),
        selected_message_ids: messages.iter().map(|m| m.id.clone()).collect(),
        archive_sha256: None,
        messages,
        missing_media,
    })
}

impl Store {
    /// Allow a snapshot to be queried even when no archive exists. Only ID
    /// lookups need the existing read-only database, never a newly created one.
    /// Preserve input order for snapshots and archive order for ID lookups.
    pub(crate) fn selected_messages_at(
        root: &Path,
        account: &str,
        chat: &str,
        (since, before): (Option<i64>, Option<i64>),
        input: impl Read,
    ) -> Result<SelectedMessages> {
        const MAX_BYTES: u64 = 16 * 1024 * 1024;
        let mut bytes = Vec::new();
        input
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(io_error)?;
        if bytes.len() as u64 > MAX_BYTES || since.zip(before).is_some_and(|(s, b)| s >= b) {
            return Err(invalid("选择文件过大或时间范围无效"));
        }
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| malformed())?
            .trim_start_matches('\u{feff}')
            .trim();
        let legacy_array = text.starts_with('[');
        let (source, ids) = if legacy_array {
            // Original array-only format always denotes archive IDs, never server IDs.
            (
                false,
                serde_json::from_str::<Vec<String>>(text).map_err(|_| malformed())?,
            )
        } else {
            let (source, a, c, ids) = match serde_json::from_str(text).map_err(|_| malformed())? {
                ScopedSelection::Archive {
                    account_id,
                    conversation_id,
                    message_ids,
                } => (false, account_id, conversation_id, message_ids),
                ScopedSelection::Source {
                    account_id,
                    conversation_id,
                    server_ids,
                } => (true, account_id, conversation_id, server_ids),
                ScopedSelection::Snapshot {
                    account_id,
                    conversation_id,
                    selection_id,
                    expected_count,
                    messages,
                } => {
                    if account_id != account || conversation_id != chat {
                        return Err(invalid("消息选择与当前账号或会话不一致"));
                    }
                    return snapshot(
                        account,
                        chat,
                        (since, before),
                        selection_id,
                        expected_count,
                        messages,
                    );
                }
            };
            if a != account || c != chat || a.trim().is_empty() || c.trim().is_empty() {
                return Err(invalid("消息选择与当前账号或会话不一致"));
            }
            (source, ids)
        };
        if ids.is_empty() {
            return Err(invalid("未选择消息，不会自动改为导出全部消息"));
        }
        if ids
            .iter()
            .any(|id| id.trim().is_empty() || id.chars().count() > 4096)
        {
            return Err(malformed());
        }
        let requested_count = ids.len();
        let db = Self::open_read_only(root, Duration::from_secs(3))?;
        let _snapshot = db.conn.unchecked_transaction().map_err(sql_error)?;
        if !legacy_array {
            // Check the archived binding in the same snapshot as the messages.
            // Matching the CLI arguments alone cannot confirm the conversation.
            let conversation = db.conversation(account, chat)?;
            if !conversation.identity_verified
                || conversation.account_id != account
                || conversation.id != chat
            {
                return Err(invalid("归档账号或会话不一致，无法确认选择"));
            }
        }
        let selected_message_ids: BTreeSet<String> = if source {
            let config = db.source_config()?;
            config.validate()?;
            let SourceConfig::Database(settings) = config else {
                return Err(invalid("当前归档未配置数据库来源，无法使用 server_ids"));
            };
            if settings.expected_account_id != account {
                return Err(invalid("来源账号或会话不一致，无法确认选择"));
            }
            crate::source::selection::resolve_servers(
                &settings.cache_root,
                &settings.db_storage_root,
                account,
                chat,
                &ids,
            )?
        } else {
            ids.into_iter().collect()
        };
        // Only legacy arrays permit de-duplication. Every scoped entry must
        // resolve to its own archive message before any content is returned.
        if !legacy_array && selected_message_ids.len() != requested_count {
            return Err(invalid("所选消息身份重复或数量不一致，已停止整次导出"));
        }
        // Match by the archive primary key, retaining the range query's ordering.
        // A broken or very large unselected message need not be read or decoded.
        let mut stmt = db
            .conn
            .prepare(
                "SELECT m.id,m.json FROM json_each(?1) AS selected
             CROSS JOIN messages m ON m.account=?2 AND m.conversation=?3 AND m.id=selected.value
             WHERE (?4 IS NULL OR m.ts>=?4) AND (?5 IS NULL OR m.ts<?5)
             ORDER BY COALESCE(m.seq,m.ts,m.observed),m.rowid",
            )
            .map_err(sql_error)?;
        let mut rows = stmt
            .query(params![
                encode(&selected_message_ids)?,
                account,
                chat,
                since,
                before
            ])
            .map_err(sql_error)?;
        let mut messages = Vec::with_capacity(selected_message_ids.len());
        while let Some(row) = rows.next().map_err(sql_error)? {
            let id: String = row.get(0).map_err(sql_error)?;
            let msg: Message = decode(&row.get::<_, String>(1).map_err(sql_error)?)?;
            if !selected_message_ids.contains(&id)
                || msg.id != id
                || msg.account_id != account
                || msg.conversation_id != chat
                || since.is_some_and(|s| msg.timestamp_ms.is_none_or(|t| t < s))
                || before.is_some_and(|b| msg.timestamp_ms.is_none_or(|t| t >= b))
            {
                return Err(invalid("归档消息与所选身份或时间范围不一致"));
            }
            messages.push(db.with_local_media(msg)?);
        }
        if messages.len() != selected_message_ids.len() {
            return Err(invalid("部分所选消息不在当前账号、会话或时间范围中"));
        }
        Ok(SelectedMessages {
            selection_mode: if source { "server_ids" } else { "message_ids" },
            selection_id: None,
            selected_message_ids: selected_message_ids.into_iter().collect(),
            archive_sha256: Some(crate::core::export_summary::fingerprint(messages.iter())?),
            messages,
            missing_media: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn snapshot_needs_no_store_and_rejects_the_entire_invalid_batch() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .join(format!("snapshot-no-store-{}", std::process::id()));
        assert!(!root.exists());
        let read = |s: &str| {
            Store::selected_messages_at(
                &root,
                "self",
                "chat",
                (Some(1000), Some(2000)),
                s.as_bytes(),
            )
        };
        let base = json!({
            "account_id":"self", "conversation_id":"chat",
            "selection_id":"one", "expected_count":2,
            "messages":[
                {"account_id":"self","conversation_id":"chat","id":"first","sender_id":"self",
                 "timestamp_ms":1000,"direction":"outgoing","kind":"text","text":"PRIVATE","media":[]},
                {"account_id":"self","conversation_id":"chat","id":"last","sender_id":"peer",
                 "timestamp_ms":1999,"direction":"incoming","kind":"other","text":"<msg/>",
                 "media":[{"id":"file:1","locator":"","quality":"missing","unavailable_reason":"离线"}]}
            ]
        });
        let valid = read(&base.to_string()).unwrap();
        assert_eq!(
            valid.messages[1].media[0].unavailable_reason.as_deref(),
            Some("离线")
        );
        let reject = |s: &str| {
            let err = read(s).err().expect("invalid snapshot accepted");
            assert_eq!(err.code, "E_MESSAGE_SELECTION");
            assert!(!err.to_string().contains("PRIVATE"));
        };
        for (path, value) in [
            ("/selection_id", json!(" ")),
            ("/selection_id", json!("../file")),
            ("/account_id", json!("other")),
            ("/conversation_id", json!("other")),
            ("/expected_count", json!(1)),
            ("/expected_count", json!(3)),
            ("/expected_count", json!("2")),
            ("/messages", json!([])),
            ("/messages/1/account_id", json!("other")),
            ("/messages/1/conversation_id", json!("other")),
            ("/messages/1/id", json!("first")),
            ("/messages/1/id", json!("last ")),
            ("/messages/1/id", json!(9007199254740993_i64)),
            ("/messages/1/timestamp_ms", json!(999)),
            ("/messages/1/timestamp_ms", json!(2000)),
            ("/messages/1/timestamp_ms", json!(null)),
            ("/messages/1/sender_id", json!(" ")),
            ("/messages/1/sender_id", json!("self")),
            ("/messages/1/direction", json!("unknown")),
            ("/messages/1/direction", json!("outgoing")),
            ("/messages/1/direction", json!({"incoming": null})),
            ("/messages/0/kind", json!({"text": null})),
            ("/messages/1/media/0/quality", json!({"missing": null})),
            ("/messages/0/text", json!(null)),
            ("/messages/0/text", json!(" \n\t")),
            ("/messages/1/media/0/locator", json!(r"C:\PRIVATE")),
            ("/messages/1/media/0/locator", json!("https://PRIVATE/")),
            ("/messages/1/media/0/id", json!(r"\\host\PRIVATE")),
            (
                "/messages/1/media",
                json!([
                    base["messages"][1]["media"][0],
                    base["messages"][1]["media"][0]
                ]),
            ),
        ] {
            let mut request = base.clone();
            *request.pointer_mut(path).unwrap() = value;
            reject(&request.to_string());
        }
        for (path, key) in [
            ("", "message_ids"),
            ("", "server_ids"),
            ("", "identity_verified"),
            ("", "credentials"),
            ("/messages/1", "file_path"),
            ("/messages/1", "token"),
            ("/messages/1/media/0", "path"),
            ("/messages/1/media/0", "key"),
        ] {
            let mut request = base.clone();
            request.pointer_mut(path).unwrap()[key] = json!("PRIVATE");
            reject(&request.to_string());
        }
        for key in ["selection_id", "expected_count", "id", "locator"] {
            let field = format!(r#""{key}":"#);
            reject(
                &base
                    .to_string()
                    .replacen(&field, &format!(r#"{field}"PRIVATE",{field}"#), 1),
            );
        }
        assert!(!root.exists());
    }
}
