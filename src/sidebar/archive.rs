use crate::core::store::{Store, sql_error};
use crate::domain::{Conversation, Diagnostic, Message, Result};
use rusqlite::params;
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(super) struct Neighbor {
    pub offset: i32,
    pub message: Message,
}

#[derive(Clone, Copy, Default)]
pub(super) struct PhraseCount {
    pub exact: usize,
    pub folded: usize,
}

pub(super) struct Archive(Store);

pub(super) struct ArchiveChat {
    pub conversation: Conversation,
    pub archived: bool,
    pub listed: bool,
}

pub(super) const MINUTE_LIMIT: usize = 500;

pub(super) struct MinuteMessages {
    pub messages: Vec<Message>,
    pub truncated: bool,
}

impl Archive {
    pub fn open(root: &Path) -> Result<Self> {
        Store::open_read_only(root, Duration::from_millis(350)).map(Self)
    }

    // Identity rows survive a roster refresh. Keep their archived messages
    // readable without treating a retired identity as a current source.
    pub fn chats(&self, only: Option<(&str, &str)>) -> Result<Vec<ArchiveChat>> {
        let (account, id) = only.unzip();
        let mut stmt = self.0.conn.prepare(
            "SELECT c.account, c.id, c.name, c.json, r.id IS NOT NULL,
                    EXISTS (SELECT 1 FROM messages m WHERE m.account=c.account AND m.conversation=c.id) AS archived
             FROM conversations c
             LEFT JOIN conversation_roster r ON r.account=c.account AND r.id=c.id
             WHERE (?1 IS NULL OR (c.account=?1 AND c.id=?2)) AND (r.id IS NOT NULL OR archived)
             ORDER BY archived DESC, c.name, c.account, c.id",
        ).map_err(sql_error)?;
        let rows = stmt
            .query_map(params![account, id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .map_err(sql_error)?;
        rows.map(|row| {
            let (account, id, name, json, listed, archived) = row.map_err(sql_error)?;
            let conversation: Conversation =
                serde_json::from_str(&json).map_err(crate::core::json_error)?;
            if conversation.account_id != account
                || conversation.id != id
                || conversation.display_name != name
            {
                return Err(Diagnostic::new(
                    "E_ARCHIVE_IDENTITY",
                    "sidebar",
                    "chats",
                    "本机名单与会话身份不一致",
                    "请重新核对会话来源",
                ));
            }
            Ok(ArchiveChat {
                conversation,
                archived,
                listed,
            })
        })
        .collect()
    }

    pub fn message(&self, account: &str, chat: &str, id: &str) -> Result<Message> {
        self.0.message(account, chat, id)
    }

    pub fn message_exists(&self, account: &str, chat: &str, id: &str) -> Result<bool> {
        self.0.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE account=?1 AND conversation=?2 AND id=?3)",
            params![account, chat, id], |row| row.get(0),
        ).map_err(sql_error)
    }

    pub fn conversation(&self, account: &str, chat: &str) -> Result<(Conversation, usize)> {
        let json: String = self
            .0
            .conn
            .query_row(
                "SELECT json FROM conversations WHERE account=?1 AND id=?2",
                params![account, chat],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let conversation: Conversation =
            serde_json::from_str(&json).map_err(crate::core::json_error)?;
        if conversation.account_id != account || conversation.id != chat {
            return Err(Diagnostic::new(
                "E_ARCHIVE_IDENTITY",
                "sidebar",
                "origin",
                "归档会话身份不一致",
                "重新核对会话来源",
            ));
        }
        let count: i64 = self
            .0
            .conn
            .query_row(
                "SELECT COUNT(*) FROM conversations WHERE account=?1 AND name=?2",
                params![account, conversation.display_name],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        Ok((conversation, count as usize))
    }

    pub fn neighbors(&self, account: &str, chat: &str, id: &str) -> Result<Vec<Neighbor>> {
        let (coordinate, rowid): (i64, i64) = self.0.conn.query_row(
            "SELECT COALESCE(seq,ts,observed),rowid FROM messages WHERE account=?1 AND conversation=?2 AND id=?3",
            params![account, chat, id], |r| Ok((r.get(0)?, r.get(1)?)),
        ).map_err(sql_error)?;
        let mut result = Vec::new();
        for (comparison, direction, sign) in [("<", "DESC", -1), (">", "ASC", 1)] {
            let sql = format!(
                "SELECT id,json FROM messages WHERE account=?1 AND conversation=?2 AND (COALESCE(seq,ts,observed),rowid){comparison}(?3,?4) ORDER BY COALESCE(seq,ts,observed) {direction},rowid {direction} LIMIT 20"
            );
            let mut stmt = self.0.conn.prepare(&sql).map_err(sql_error)?;
            let rows = stmt
                .query_map(params![account, chat, coordinate, rowid], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(sql_error)?;
            for (index, row) in rows.enumerate() {
                let (row_id, json) = row.map_err(sql_error)?;
                let message: Message =
                    serde_json::from_str(&json).map_err(crate::core::json_error)?;
                if message.account_id != account
                    || message.conversation_id != chat
                    || message.id != row_id
                    || message.id == id
                {
                    return Err(Diagnostic::new(
                        "E_ARCHIVE_CONTEXT",
                        "sidebar",
                        "origin",
                        "附近消息身份不一致",
                        "核对本机归档",
                    ));
                }
                result.push(Neighbor {
                    offset: sign * (index as i32 + 1),
                    message,
                });
            }
        }
        result.sort_by_key(|neighbor| neighbor.offset);
        Ok(result)
    }

    /// Count all requested fragments together in one read of the conversation.
    /// A malformed row or exceeded budget is an error, never a unique result.
    pub fn phrase_counts(
        &self,
        account: &str,
        chat: &str,
        phrases: &[String],
    ) -> Result<Vec<PhraseCount>> {
        let clock = Instant::now();
        let mut bytes = 0usize;
        let folded: Vec<_> = phrases.iter().map(|phrase| fold_text(phrase)).collect();
        let mut counts = vec![PhraseCount::default(); phrases.len()];
        let mut stmt = self
            .0
            .conn
            .prepare("SELECT id,json FROM messages WHERE account=?1 AND conversation=?2")
            .map_err(sql_error)?;
        let rows = stmt
            .query_map(params![account, chat], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(sql_error)?;
        for (index, row) in rows.enumerate() {
            let (id, json) = row.map_err(sql_error)?;
            bytes = bytes.saturating_add(json.len());
            if index >= 100_000
                || bytes > 256 * 1024 * 1024
                || clock.elapsed() > Duration::from_secs(8)
            {
                return Err(Diagnostic::new(
                    "E_ANCHOR_BUDGET",
                    "sidebar",
                    "origin",
                    "本轮未完成整会话短句核对",
                    "保留原文，稍后重新读取",
                ));
            }
            let message: Message = serde_json::from_str(&json).map_err(crate::core::json_error)?;
            if message.account_id != account || message.conversation_id != chat || message.id != id
            {
                return Err(Diagnostic::new(
                    "E_ARCHIVE_IDENTITY",
                    "sidebar",
                    "origin",
                    "整会话核对遇到身份不符的记录",
                    "核对本机归档",
                ));
            }
            let mut texts = vec![];
            if let Some(text) = message.text.as_deref() {
                texts.push(text.to_owned());
            }
            if let Some(card) = crate::core::archive_text::structured_text(&message) {
                texts.extend(card.title);
                texts.extend(card.records.into_iter().filter_map(|record| record.text));
            }
            let folded_texts: Vec<_> = texts.iter().map(|text| fold_text(text)).collect();
            for (n, phrase) in phrases.iter().enumerate() {
                counts[n].exact += usize::from(texts.iter().any(|text| text.contains(phrase)));
                counts[n].folded +=
                    usize::from(folded_texts.iter().any(|text| text.contains(&folded[n])));
            }
        }
        Ok(counts)
    }

    pub fn previous(&self, account: &str, chat: &str, id: &str) -> Result<Option<Message>> {
        let previous = self.0.context_before(account, chat, id, 1)?.pop();
        if previous.as_ref().is_some_and(|message| {
            message.account_id != account || message.conversation_id != chat || message.id == id
        }) {
            return Err(Diagnostic::new(
                "E_ARCHIVE_CONTEXT",
                "sidebar",
                "origin",
                "上一条归档消息的身份不一致",
                "核对本机归档后重试",
            ));
        }
        Ok(previous)
    }

    /// Only the selected conversation and outer send minute are inspected. A busy
    /// minute remains explicitly incomplete rather than implying a unique match.
    pub fn minute_messages(
        &self,
        account: &str,
        chat: &str,
        timestamp: i64,
    ) -> Result<MinuteMessages> {
        let invalid = || {
            Diagnostic::new(
                "E_ARCHIVE_MINUTE",
                "sidebar",
                "origin",
                "归档分钟范围或消息身份不一致",
                "核对本机归档后重试",
            )
        };
        let start = timestamp
            .div_euclid(60_000)
            .checked_mul(60_000)
            .ok_or_else(invalid)?;
        let end = start.checked_add(60_000).ok_or_else(invalid)?;
        let mut stmt = self
            .0
            .conn
            .prepare(
                "SELECT id,ts,json FROM messages
             WHERE account=?1 AND conversation=?2 AND ts>=?3 AND ts<?4
             ORDER BY ts,id LIMIT ?5",
            )
            .map_err(sql_error)?;
        let rows = stmt
            .query_map(
                params![account, chat, start, end, (MINUTE_LIMIT + 1) as i64],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .map_err(sql_error)?;
        let mut messages = Vec::new();
        for row in rows {
            let (id, timestamp, json) = row.map_err(sql_error)?;
            let message: Message = serde_json::from_str(&json).map_err(crate::core::json_error)?;
            if message.account_id != account
                || message.conversation_id != chat
                || message.id != id
                || message.timestamp_ms != Some(timestamp)
            {
                return Err(invalid());
            }
            messages.push(message);
        }
        let truncated = messages.len() > MINUTE_LIMIT;
        messages.truncate(MINUTE_LIMIT);
        Ok(MinuteMessages {
            messages,
            truncated,
        })
    }
}

fn fold_text(text: &str) -> String {
    text.split_whitespace().collect::<String>().to_lowercase()
}
