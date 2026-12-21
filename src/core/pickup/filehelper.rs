//! Receive-only boundary. A database row alone cannot attest a manual send.
//! The native caller supplies evidence for this exact event, never from JSON,
//! message text, display names, or the absence of a matching send receipt.
use crate::{
    core::store::{Store, key, sql_error},
    domain::{Conversation, ConversationKind, Direction, Message, MessageKind, Result},
};

const HELPER: &str = "filehelper";
const IDLE_MS: i64 = 5 * 60 * 1000;

#[derive(Clone, Copy)]
pub(super) enum Origin {
    ManualPhone,
    ManualOther,
    ProgramReceipt,
    Unknown,
}

#[derive(Clone, Copy)]
pub(super) enum Content {
    Direct,
    Material,
    Forwarded,
    Quoted,
    Unknown,
}

#[derive(Clone, Copy)]
pub(super) enum Observation {
    Live,
    History,
    Backfill,
    Unknown,
}

#[derive(Clone, Copy)]
pub(super) struct Event<'a> {
    pub active_account: Option<&'a str>,
    pub conversation: &'a Conversation,
    pub message: &'a Message,
    pub origin: Origin,
    pub content: Content,
    pub observation: Observation,
    /// Verified original request identity, shared by redeliveries. Never
    /// assume that a database ID and an iLink envelope ID are interchangeable.
    pub original_id: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Entered,
    Exited,
    Queued { request_id: String },
    Inactive,
    Unverified,
    Stale,
    Replay,
}

fn valid_id(id: &str) -> bool {
    !matches!(id, "" | "0")
        && id.len() <= 4096
        && !id.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Both channels must provide the same authenticated owner and original
/// identity. Neither route, text, wall time nor retry count identifies a task.
pub(super) fn request_key(owner: &str, original_id: &str) -> Option<String> {
    (valid_id(owner) && owner != HELPER && valid_id(original_id))
        .then(|| key(&["pickup-owner-request-v1", owner, original_id]))
}

/// Claim the canonical key and (for native events) the observed row together.
/// The callback may only save pending work using this same Store connection.
/// Execute tasks and attempt deliveries only after the transaction commits.
pub(super) fn claim_request(
    db: &Store,
    request_id: &str,
    native_id: Option<&str>,
    save: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    if std::iter::once(request_id).chain(native_id).any(|s| {
        s.len() != 64
            || !s
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }) {
        return Ok(false);
    }
    let tx = db.conn.unchecked_transaction().map_err(sql_error)?;
    for id in std::iter::once(request_id).chain(native_id) {
        let inserted = tx
            .execute(
                "INSERT INTO state(key,value) VALUES(?1,'1') ON CONFLICT(key) DO NOTHING",
                [format!("pickup-claim:{id}")],
            )
            .map_err(sql_error)?;
        if inserted == 0 {
            return Ok(false);
        }
    }
    save()?;
    tx.commit().map_err(sql_error)?;
    Ok(true)
}

/// Process-local only. Construct a fresh receiver on startup, resume or rebind.
pub(super) struct Receiver {
    account: String,
    floor_ms: i64,
    clock_ms: i64,
    last_command_ms: Option<i64>,
}

impl Receiver {
    pub(super) fn new(account: &str, started_ms: i64) -> Self {
        let started_ms = if started_ms > 0 { started_ms } else { i64::MAX };
        Self {
            account: account.to_owned(),
            floor_ms: started_ms,
            clock_ms: started_ms,
            last_command_ms: None,
        }
    }

    fn close(&mut self) {
        self.last_command_ms = None;
        self.floor_ms = self.clock_ms;
    }

    pub(super) fn active(&mut self, now_ms: i64) -> bool {
        if now_ms < self.clock_ms {
            self.close();
            return false;
        }
        self.clock_ms = now_ms;
        if let Some(last) = self.last_command_ms
            && now_ms - last >= IDLE_MS
        {
            self.last_command_ms = None;
            self.floor_ms = last + IDLE_MS - 1;
        }
        self.last_command_ms.is_some()
    }

    pub(super) fn receive(
        &mut self,
        db: &Store,
        event: Event<'_>,
        now_ms: i64,
        enqueue: impl FnOnce(&str, &str) -> Result<()>,
    ) -> Result<Decision> {
        let active = self.active(now_ms);
        let chat = event.conversation;
        let msg = event.message;
        if event.active_account != Some(self.account.as_str()) {
            self.close();
            return Ok(Decision::Unverified);
        }
        if !chat.identity_verified
            || chat.kind == ConversationKind::Group
            || chat.id != HELPER
            || chat.account_id != self.account
            || msg.account_id != self.account
            || msg.conversation_id != HELPER
            || msg.sender_id.as_deref() != Some(self.account.as_str())
            || msg.direction != Direction::Outgoing
            || msg.kind != MessageKind::Text
            || !msg.media.is_empty()
            || !valid_id(&msg.id)
            || !matches!(event.origin, Origin::ManualPhone | Origin::ManualOther)
            || !matches!(event.content, Content::Direct)
            || !matches!(event.observation, Observation::Live)
        {
            return Ok(Decision::Unverified);
        }
        let Some(request_id) = event
            .original_id
            .and_then(|id| request_key(&self.account, id))
        else {
            return Ok(Decision::Unverified);
        };
        let Some(text) = msg
            .text
            .as_deref()
            .filter(|t| !t.trim().is_empty() && t.len() <= 4096 && !t.contains('\0'))
        else {
            return Ok(Decision::Unverified);
        };
        let Some(sent) = msg.timestamp_ms else {
            return Ok(Decision::Stale);
        };
        if sent <= self.floor_ms
            || sent > now_ms
            || now_ms - sent >= IDLE_MS
            || self.last_command_ms.is_some_and(|last| sent < last)
        {
            return Ok(Decision::Stale);
        }
        let decision = match text.trim() {
            "进入助手" => Decision::Entered,
            "退出助手" => Decision::Exited,
            _ if active => Decision::Queued {
                request_id: request_id.clone(),
            },
            _ => {
                // An ordinary note observed while closed must not become a
                // command if it is replayed alongside a later activation.
                self.floor_ms = sent;
                return Ok(Decision::Inactive);
            }
        };
        let native_id = key(&["pickup-filehelper-row-v1", &self.account, &msg.id]);
        let claimed = claim_request(db, &request_id, Some(&native_id), || {
            if matches!(decision, Decision::Queued { .. }) {
                enqueue(&request_id, text)?;
            }
            Ok(())
        });
        // A failed write must never keep listening after a verified exit.
        if claimed.is_err() && decision == Decision::Exited {
            self.close();
        }
        if !claimed? {
            return Ok(Decision::Replay);
        }
        if decision == Decision::Exited {
            self.last_command_ms = None;
            self.floor_ms = sent;
        } else {
            self.last_command_ms = Some(sent);
        }
        Ok(decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{MediaQuality, MediaRef};
    use std::{fs, path::PathBuf};

    const ME: &str = "fixture-owner";

    struct Local(PathBuf);

    impl Drop for Local {
        fn drop(&mut self) {
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
            assert_eq!(self.0.parent(), Some(root.as_path()));
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn fixture() -> (Local, Store, Conversation) {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .join(format!(
                "filehelper-test-{:016x}",
                getrandom::u64().unwrap()
            ));
        fs::create_dir(&path).unwrap();
        let db = Store::open(&path).unwrap();
        (
            Local(path),
            db,
            Conversation {
                account_id: ME.into(),
                id: HELPER.into(),
                display_name: "合成助手".into(),
                kind: ConversationKind::Other,
                identity_verified: true,
            },
        )
    }

    fn message(id: &str, sent: i64, body: &str) -> Message {
        Message {
            account_id: ME.into(),
            conversation_id: HELPER.into(),
            id: id.into(),
            timestamp_ms: Some(sent),
            sequence: None,
            sender_id: Some(ME.into()),
            sender_name: None,
            direction: Direction::Outgoing,
            kind: MessageKind::Text,
            text: Some(body.into()),
            media: vec![],
        }
    }

    // Positive provenance exists only in this synthetic source.
    fn event<'a>(chat: &'a Conversation, msg: &'a Message) -> Event<'a> {
        Event {
            active_account: Some(ME),
            conversation: chat,
            message: msg,
            origin: Origin::ManualPhone,
            content: Content::Direct,
            observation: Observation::Live,
            original_id: Some(&msg.id),
        }
    }

    fn control(gate: &mut Receiver, db: &Store, ev: Event<'_>, now: i64) -> Decision {
        gate.receive(db, ev, now, |_, _| panic!("unexpected command"))
            .unwrap()
    }

    #[test]
    fn manual_control_expires_without_renewal_by_replay_or_receipts() {
        let (_dir, db, chat) = fixture();
        let mut gate = Receiver::new(ME, 100);
        let note = message("note", 110, "普通备忘");
        let enter = message("open", 120, "进入助手");
        assert_eq!(
            control(&mut gate, &db, event(&chat, &note), 110),
            Decision::Inactive
        );
        assert_eq!(
            control(&mut gate, &db, event(&chat, &enter), 120),
            Decision::Entered
        );
        assert_eq!(
            control(&mut gate, &db, event(&chat, &note), 130),
            Decision::Stale
        );
        let deadline = 120 + IDLE_MS;
        assert_eq!(
            control(&mut gate, &db, event(&chat, &enter), deadline - 2),
            Decision::Replay
        );
        let receipt = message("echo", deadline - 1, "退出助手");
        let echo = Event {
            origin: Origin::ProgramReceipt,
            ..event(&chat, &receipt)
        };
        assert_eq!(
            control(&mut gate, &db, echo, deadline - 1),
            Decision::Unverified
        );
        assert!(gate.active(deadline - 1));
        assert!(!gate.active(deadline));
        let late = message("late", deadline, "查进度");
        assert_eq!(
            control(&mut gate, &db, event(&chat, &late), deadline),
            Decision::Inactive
        );

        let reopen = message("again", deadline + 1, "进入助手");
        assert_eq!(
            control(&mut gate, &db, event(&chat, &reopen), deadline + 1),
            Decision::Entered
        );
        let exit = message("off", deadline + 2, "退出助手");
        assert_eq!(
            control(&mut gate, &db, event(&chat, &exit), deadline + 2),
            Decision::Exited
        );
        assert!(!gate.active(deadline + 2));
        assert_eq!(
            control(&mut gate, &db, event(&chat, &reopen), deadline + 3),
            Decision::Stale
        );
    }

    #[test]
    fn failed_claim_cannot_enable_or_keep_the_receiver_open() {
        let (_dir, db, chat) = fixture();
        let mut gate = Receiver::new(ME, 100);
        let open = message("open", 110, "进入助手");
        let exit = message("exit", 120, "退出助手");
        db.conn.pragma_update(None, "query_only", true).unwrap();
        assert!(
            gate.receive(&db, event(&chat, &open), 110, |_, _| panic!())
                .is_err()
        );
        assert!(!gate.active(110));
        db.conn.pragma_update(None, "query_only", false).unwrap();
        assert_eq!(
            control(&mut gate, &db, event(&chat, &open), 111),
            Decision::Entered
        );
        db.conn.pragma_update(None, "query_only", true).unwrap();
        assert!(
            gate.receive(&db, event(&chat, &exit), 120, |_, _| panic!())
                .is_err()
        );
        assert!(!gate.active(120));
    }

    #[test]
    fn provenance_scope_and_freshness_are_required_even_for_controls() {
        let (_dir, db, chat) = fixture();
        let mut gate = Receiver::new(ME, 100);
        let enter = message("open", 120, "进入助手");
        let direct = event(&chat, &enter);
        let mut reject = |ev| {
            assert_eq!(control(&mut gate, &db, ev, 130), Decision::Unverified);
            assert!(!gate.active(130));
        };
        for origin in [Origin::Unknown, Origin::ProgramReceipt] {
            reject(Event { origin, ..direct });
        }
        for content in [
            Content::Unknown,
            Content::Material,
            Content::Forwarded,
            Content::Quoted,
        ] {
            reject(Event { content, ..direct });
        }
        for observation in [
            Observation::Unknown,
            Observation::History,
            Observation::Backfill,
        ] {
            reject(Event {
                observation,
                ..direct
            });
        }
        for id in [None, Some(""), Some("0"), Some(" invalid")] {
            reject(Event {
                original_id: id,
                ..direct
            });
        }
        for conversation in [
            Conversation {
                identity_verified: false,
                ..chat.clone()
            },
            Conversation {
                account_id: "other".into(),
                ..chat.clone()
            },
            Conversation {
                id: "lookalike".into(),
                ..chat.clone()
            },
            Conversation {
                kind: ConversationKind::Group,
                ..chat.clone()
            },
        ] {
            assert_eq!(
                control(&mut gate, &db, event(&conversation, &enter), 130),
                Decision::Unverified
            );
        }
        for msg in [
            Message {
                id: String::new(),
                ..enter.clone()
            },
            Message {
                account_id: "other".into(),
                ..enter.clone()
            },
            Message {
                conversation_id: "elsewhere".into(),
                ..enter.clone()
            },
            Message {
                sender_id: None,
                ..enter.clone()
            },
            Message {
                sender_id: Some("other".into()),
                ..enter.clone()
            },
            Message {
                direction: Direction::Incoming,
                ..enter.clone()
            },
            Message {
                direction: Direction::Unknown,
                ..enter.clone()
            },
            Message {
                kind: MessageKind::Other,
                ..enter.clone()
            },
            Message {
                text: None,
                ..enter.clone()
            },
            Message {
                text: Some("\0进入助手".into()),
                ..enter.clone()
            },
            Message {
                media: vec![MediaRef {
                    id: "image".into(),
                    locator: String::new(),
                    quality: MediaQuality::Missing,
                    mime_type: None,
                    unavailable_reason: None,
                }],
                ..enter.clone()
            },
        ] {
            assert_eq!(
                control(&mut gate, &db, event(&chat, &msg), 130),
                Decision::Unverified
            );
        }
        for timestamp_ms in [None, Some(99), Some(100), Some(131), Some(i64::MIN)] {
            let msg = Message {
                timestamp_ms,
                ..enter.clone()
            };
            assert_eq!(
                control(&mut gate, &db, event(&chat, &msg), 130),
                Decision::Stale
            );
        }
        assert_eq!(control(&mut gate, &db, direct, 130), Decision::Entered);
        let command = message("request", 140, "查进度");
        let switched = Event {
            active_account: Some("other"),
            ..event(&chat, &command)
        };
        assert_eq!(control(&mut gate, &db, switched, 140), Decision::Unverified);
        assert!(!gate.active(140));
        assert_eq!(
            control(&mut gate, &db, event(&chat, &command), 141),
            Decision::Stale
        );
    }

    #[test]
    fn durable_claim_and_enqueue_commit_together_across_routes_and_restart() {
        let (dir, db, chat) = fixture();
        let mut gate = Receiver::new(ME, 100);
        let enter = message("enter", 110, "进入助手");
        assert_eq!(
            control(&mut gate, &db, event(&chat, &enter), 110),
            Decision::Entered
        );
        let cmd = message("row-1", 120, " 查项目 ");
        let first = Event {
            original_id: Some("owner-1"),
            origin: Origin::ManualOther,
            ..event(&chat, &cmd)
        };
        let id = request_key(ME, "owner-1").unwrap();
        assert_ne!(request_key("other", "owner-1").unwrap(), id);
        assert!(
            gate.receive(&db, first, 120, |_, _| {
                db.set_state("test-pending", "not committed")?;
                Err(crate::core::error(
                    "TEST",
                    "test",
                    "synthetic failure",
                    "retry",
                ))
            })
            .is_err()
        );
        assert_eq!(db.state("test-pending").unwrap(), None);
        assert_eq!(
            gate.receive(&db, first, 121, |key, text| {
                assert_eq!(text, " 查项目 ");
                db.set_state("test-pending", key)
            })
            .unwrap(),
            Decision::Queued {
                request_id: id.clone()
            }
        );
        assert_eq!(control(&mut gate, &db, first, 122), Decision::Replay);
        let alias = Event {
            original_id: Some("owner-2"),
            ..first
        };
        assert_eq!(control(&mut gate, &db, alias, 122), Decision::Replay);
        let second = message("row-2", 120, " 查项目 ");
        let same_text = Event {
            message: &second,
            ..alias
        };
        assert_eq!(
            gate.receive(&db, same_text, 123, |_, _| Ok(())).unwrap(),
            Decision::Queued {
                request_id: request_key(ME, "owner-2").unwrap()
            }
        );
        assert!(gate.active(110 + IDLE_MS));
        assert!(!claim_request(&db, &id, None, || panic!("duplicate")).unwrap());
        drop(db);

        let db = Store::open(&dir.0).unwrap();
        assert_eq!(db.state("test-pending").unwrap(), Some(id.clone()));
        assert!(!claim_request(&db, &id, None, || panic!("duplicate")).unwrap());
        let mut restarted = Receiver::new(ME, 400_000);
        assert!(!restarted.active(400_000));
        assert_eq!(
            control(&mut restarted, &db, first, 400_001),
            Decision::Stale
        );
        let reopen = message("reopen", 400_010, "进入助手");
        assert_eq!(
            control(&mut restarted, &db, event(&chat, &reopen), 400_010),
            Decision::Entered
        );
        let official = request_key(ME, "owner-3").unwrap();
        assert!(
            claim_request(&db, &official, None, || db
                .set_state("test-official", &official))
            .unwrap()
        );
        let redelivery = message("changed-local-id", 400_020, "查项目");
        for original_id in ["owner-1", "owner-3"] {
            let retry = Event {
                original_id: Some(original_id),
                ..event(&chat, &redelivery)
            };
            assert_eq!(
                control(&mut restarted, &db, retry, 400_020),
                Decision::Replay
            );
        }
        assert!(restarted.active(400_020));
        assert!(
            !restarted.active(400_019),
            "clock rollback must close the gate"
        );
    }
}
