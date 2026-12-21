//! Publish a complete time window atomically, without touching subscriptions,
//! checkpoints, incremental deduplication or delivery queues.
use super::*;
use std::{collections::HashSet, ops::Range};

fn check_target(conn: &Connection, c: &Conversation) -> Result<()> {
    let selected = conn
        .query_row(
            "SELECT c.json FROM conversations c JOIN conversation_roster r
         ON r.account=c.account AND r.id=c.id WHERE c.account=?1 AND c.id=?2",
            params![c.account_id, c.id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    if !crate::adapter::archive_range_target(c)
        || selected
            .as_deref()
            .map(decode::<Conversation>)
            .transpose()?
            .as_ref()
            != Some(c)
    {
        return Err(error(
            "E_RANGE_TARGET",
            "archive_range",
            "无法在当前名单核实所选好友、群或文件传输助手",
            "刷新名单并按账号和稳定标识重新选择",
        ));
    }
    Ok(())
}

fn conflict() -> Diagnostic {
    error(
        "E_RANGE_CONFLICT",
        "archive_range",
        "来源消息与已有归档的内容或范围不一致，未覆盖已有记录",
        "核对账号、来源变更及已有归档后重试",
    )
}

impl Store {
    pub(crate) fn check_range_target(&self, c: &Conversation) -> Result<()> {
        check_target(&self.conn, c)
    }

    pub(crate) fn publish_range(
        &mut self,
        c: &Conversation,
        bounds: Range<i64>,
        messages: &[Message],
        check: impl Fn() -> Result<()>,
    ) -> Result<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        check_target(&tx, c)?;
        let mut seen = HashSet::new();
        let mut inserted = 0;
        for m in messages {
            check()?;
            if m.account_id != c.account_id
                || m.conversation_id != c.id
                || !m.timestamp_ms.is_some_and(|t| t > 0 && bounds.contains(&t))
                || m.id.trim().is_empty()
                || !seen.insert(&m.id)
                || (m.kind == MessageKind::Text && m.text.is_none())
            {
                return Err(error(
                    "E_RANGE_MESSAGE",
                    "archive_range",
                    "来源返回越界、缺少正文或身份不唯一的消息",
                    "核对来源和所选会话后重试",
                ));
            }
            if insert_message(&tx, m)? == 0 {
                let (ts, seq, json): (Option<i64>, Option<i64>, String) = tx.query_row(
                    "SELECT ts,seq,json FROM messages WHERE account=?1 AND conversation=?2 AND id=?3",
                    params![c.account_id,c.id,m.id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
                ).map_err(sql_error)?;
                let mut old: Message = decode(&json)?;
                // Display names may change independently of sender identity.
                old.sender_name.clone_from(&m.sender_name);
                if old != *m || ts != m.timestamp_ms || seq != m.sequence {
                    return Err(conflict());
                }
                continue;
            }
            inserted += 1;
            let mut media_ids = HashSet::new();
            for media in &m.media {
                if media.id.trim().is_empty() || !media_ids.insert(&media.id) {
                    return Err(error(
                        "E_RANGE_MEDIA",
                        "archive_range",
                        "消息中的附件身份缺失或重复",
                        "核对附件和消息的对应关系后重试",
                    ));
                }
                let missing = local_media(media.clone(), None, None);
                tx.execute(
                    "INSERT INTO media(account,conversation,message,id,json,source_json,created,next_attempt)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,-2)",
                    params![c.account_id,c.id,m.id,media.id,encode(&missing)?,encode(media)?,now_ms()],
                ).map_err(sql_error)?;
            }
        }
        // A range query would also return old entries now absent from the source.
        // Every requested ID was checked above, so equal cardinality proves no extras.
        let count: i64 = tx.query_row(
            "SELECT count(*) FROM messages WHERE account=?1 AND conversation=?2 AND ts>=?3 AND ts<?4",
            params![c.account_id,c.id,bounds.start,bounds.end], |r| r.get(0),
        ).map_err(sql_error)?;
        if count != seen.len() as i64 {
            return Err(conflict());
        }
        check()?;
        tx.commit().map_err(sql_error)?;
        Ok(inserted)
    }
}
