//! Watch is a bounded read-only feed. Dialog uses the same verification and
//! accepts a durable consumer cursor. Only explicit reply requests can send.
use super::{
    actor::AdapterClient,
    config::SourceConfig,
    error, io_error, runtime,
    store::{Store, key},
};
use crate::{
    domain::*,
    source::discovery::{DiscoveryReport, current_account, discover},
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{self, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

fn invalid() -> Diagnostic {
    error(
        "E_WATCH_SCOPE",
        "watch",
        "当前账号、进程或所选会话未能唯一核对，已停止观察",
        "核对微信登录状态和会话名单后再试",
    )
}
pub(super) fn target(db: &Store, chat: &str, scope: Option<(&str, &str)>) -> Result<Conversation> {
    let SourceConfig::Database(cfg) = db.source_config()? else {
        return Err(invalid());
    };
    let c = db.conversation(&cfg.expected_account_id, chat)?;
    if c.account_id != cfg.expected_account_id
        || c.id != chat
        || !crate::adapter::archive_range_target(&c)
        || match scope {
            Some((a, n)) => a != c.account_id || n.trim().is_empty() || n != c.display_name,
            None => chat != "filehelper" && !db.configs()?.iter().any(|x| x.conversation == c),
        }
    {
        return Err(invalid());
    }
    db.check_range_target(&c)?;
    Ok(c)
}

pub(super) fn mapped(r: &DiscoveryReport, root: &Path, account: &str) -> Result<u32> {
    let a = current_account(r)?;
    let [pid] = a.mapped_pids.as_slice() else {
        return Err(invalid());
    };
    if *pid == 0
        || a.account_id_hint.as_deref().is_some_and(|id| id != account)
        || a.db_storage_root.canonicalize().map_err(io_error)? != root
    {
        return Err(invalid());
    }
    Ok(*pid)
}

fn emit(v: Value) -> Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{v}")
        .and_then(|_| out.flush())
        .map_err(io_error)
}

#[derive(Default)]
struct Feed {
    cursor: Option<String>,
    seen: HashSet<String>,
    ready_at: Option<i64>,
}

impl Feed {
    fn accept(&mut self, c: &Conversation, page: MessagePage, text: bool) -> Result<Vec<Value>> {
        let next = page
            .next_cursor
            .filter(|x| !x.is_empty())
            .ok_or_else(invalid)?;
        if ((page.has_more || !page.messages.is_empty()) && Some(&next) == self.cursor.as_ref())
            || page.diagnostics.iter().any(|d| d.stage == "decode")
            || page.coverage.gaps.iter().any(|g| {
                !matches!(
                    g.split(':').next(),
                    Some("SOURCE_CLIENT_LOAD_UNVERIFIED" | "SOURCE_CAPTURE_NONATOMIC")
                )
            })
        {
            return Err(error(
                "E_WATCH_INCOMPLETE",
                "watch",
                "来源分页没有推进或存在未解释的记录缺口",
                "核对来源覆盖后重新观察",
            ));
        }
        let mut events = Vec::new();
        let backfill: HashSet<_> = page.backfill_ids.into_iter().collect();
        for m in page.messages {
            if m.account_id != c.account_id || m.conversation_id != c.id || m.id.trim().is_empty() {
                return Err(invalid());
            }
            if !self.seen.insert(m.id.clone()) || backfill.contains(&m.id) {
                continue;
            }
            let Some(t) = self.ready_at else { continue };
            // Message storage has second precision. Rows at the boundary are
            // observations only, never an instruction or permission to send.
            if !m.timestamp_ms.is_some_and(|ts| ts >= t / 1000 * 1000) {
                continue;
            }
            let mut v = json!({"event":"message","id":m.id,"time_ms":m.timestamp_ms,
                "direction":m.direction,"kind":m.kind,"media_count":m.media.len(),
                "observed_ms":now_ms()});
            if text {
                v["sender_id"] = json!(m.sender_id);
                v["sender_name"] = json!(m.sender_name);
                if m.kind == MessageKind::Text {
                    v["text"] = json!(m.text);
                }
            }
            events.push(v);
        }
        self.cursor = Some(next);
        Ok(events)
    }
}

#[cfg(windows)]
pub(super) fn dialog(
    db: &mut Store,
    client: AdapterClient,
    c: Conversation,
    allow: bool,
    init_lock: runtime::InstanceLock,
) -> Result<()> {
    use super::sender::main_chat;
    use std::io::BufRead;
    #[derive(serde::Deserialize)]
    #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
    enum Request {
        Poll {
            cursor: Option<String>,
            since: Option<i64>,
        },
        Receipt {
            inbound: String,
            text: String,
        },
        Confirm {
            inbound: String,
            text: String,
            process: ProcessInstance,
            hwnd: usize,
        },
        Reply {
            inbound: String,
            original: String,
            time: i64,
            since: i64,
            until: i64,
            lease: String,
            process: ProcessInstance,
            hwnd: usize,
            text: String,
            existing: bool,
        },
    }
    if c.kind != ConversationKind::Friend || !c.identity_verified {
        return Err(invalid());
    }
    let revision = db.control_revision()?;
    let source = client.authenticated_source()?;
    if source.account_id != c.account_id || source.source_binding.is_empty() {
        return Err(invalid());
    }
    let root = source.db_storage_root.canonicalize().map_err(io_error)?;
    let check = || mapped(&discover(Default::default())?, &root, &c.account_id);
    let pid = check()?;
    drop(init_lock);
    for line in io::stdin().lock().lines() {
        let req: Request = serde_json::from_str(&line.map_err(io_error)?).map_err(|_| invalid())?;
        let handle = || -> Result<Value> {
            // Release between requests so that scheduled sync and manual
            // controls do not wait for an entire conversation or model turn.
            let _lock = runtime::InstanceLock::acquire(&db.root)?;
            if target(db, &c.id, Some((&c.account_id, &c.display_name)))? != c
                || revision != db.control_revision()?
                || pid != check()?
                // Authentication clears every cached shard. Plain polling
                // checks the pinned PID/root and source-bound cursor just as
                // watch does. Reauthenticate on delivery to the model below.
                || (!matches!(&req, Request::Poll { .. }) && client.authenticated_source()? != source)
            {
                return Err(invalid());
            }
            match req {
                Request::Poll { cursor, since } => {
                    if since.is_some() && cursor.is_none() {
                        return Err(invalid());
                    }
                    let page = client.read(ReadRequest {
                        conversation: c.clone(),
                        mode: ReadMode::Incremental,
                        cursor: cursor.clone(),
                        limit: 1000,
                    })?;
                    let more = page.has_more;
                    let mut feed = Feed {
                        cursor,
                        ready_at: since,
                        ..Default::default()
                    };
                    let mut events = feed.accept(&c, page, true)?;
                    events.retain(|e| {
                        e["direction"] == "incoming"
                            && e["sender_id"] == c.id
                            && e["kind"] == "text"
                            && e["text"].is_string()
                    });
                    if pid != check()?
                        || db.control_revision()? != revision
                        || (!events.is_empty() && client.authenticated_source()? != source)
                    {
                        return Err(invalid());
                    }
                    Ok(
                        json!({"events":events,"cursor":feed.cursor,"more":more,"pid":pid,
                        "source":key(&[&source.source_binding]),"now":now_ms()}),
                    )
                }
                Request::Confirm {
                    inbound,
                    text,
                    process,
                    hwnd,
                } => {
                    if !allow || process.pid != pid {
                        return Err(invalid());
                    }
                    let id = main_chat::operation(&c, &inbound);
                    let binding = SendBinding {
                        source: source.clone(),
                        process,
                        native_talker: c.id.clone(),
                    };
                    main_chat::confirm_clear(db, &c, &id, &text, &binding, hwnd)
                }
                Request::Receipt { inbound, text } => {
                    let id = main_chat::operation(&c, &inbound);
                    if db
                        .state(&format!("body:{id}"))?
                        .is_some_and(|d| d != key(&[&text]))
                    {
                        return Err(invalid());
                    }
                    let record = db
                        .state(&id)?
                        .map(|s| serde_json::from_str::<Value>(&s))
                        .transpose()
                        .map_err(super::json_error)?;
                    Ok(json!({"record":record,"ready":db.sender_control_status()?.manual_ready}))
                }
                Request::Reply {
                    inbound,
                    original,
                    time,
                    since,
                    until,
                    lease,
                    process,
                    hwnd,
                    text,
                    existing,
                } => {
                    if !allow
                        || pid != process.pid
                        || since <= 0
                        || time < since
                        || time >= until
                        || lease.len() != 32
                        || !lease.bytes().all(|b| b.is_ascii_hexdigit())
                        || main_chat::body(text.as_bytes())? != text
                    {
                        return Err(invalid());
                    }
                    let alive = || {
                        now_ms() < until
                            && std::fs::read_to_string("local/wechat-dialog/permit")
                                .is_ok_and(|v| v == lease)
                    };
                    main_chat::run(
                        db,
                        Some(client.clone()),
                        c.clone(),
                        process,
                        hwnd,
                        &text,
                        existing,
                        Some(main_chat::Reply {
                            inbound: &inbound,
                            original: &original,
                            time,
                            since,
                            alive: &alive,
                        }),
                    )
                }
            }
        };
        match handle() {
            Ok(v) => emit(json!({"ok":v}))?,
            Err(d) => emit(json!({"error":d.code}))?,
        }
    }
    Ok(())
}

pub(super) fn observe(
    db: &Store,
    client: &AdapterClient,
    c: Conversation,
    seconds: u64,
    text: bool,
) -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    runtime::register_shutdown(&stop)?;
    let revision = db.control_revision()?;
    let source = client.authenticated_source()?;
    if source.account_id != c.account_id || source.source_binding.is_empty() {
        return Err(invalid());
    }
    let root = source.db_storage_root.canonicalize().map_err(io_error)?;
    let check = || mapped(&discover(Default::default())?, &root, &c.account_id);
    let pid = check()?;
    let mut feed = Feed::default();
    let started = Instant::now();
    let mut until = started + Duration::from_secs(120);
    let mut count = 0;
    let mut polls = 0;
    let mut retries = 0;
    let cancelled = || -> Result<bool> {
        Ok(stop.load(Ordering::SeqCst) || db.control_revision()? != revision)
    };
    let reason = loop {
        if cancelled()? {
            break "interrupted";
        }
        if Instant::now() >= until {
            if feed.ready_at.is_none() {
                return Err(error(
                    "E_WATCH_BASELINE",
                    "watch",
                    "未能建立消息观察起点",
                    "检查本机来源读取耗时",
                ));
            }
            break "timeout";
        }
        let page = match client.read(ReadRequest {
            conversation: c.clone(),
            mode: ReadMode::Incremental,
            cursor: feed.cursor.clone(),
            limit: 1000,
        }) {
            Ok(p) => {
                retries = 0;
                p
            }
            Err(d) if d.code == "SOURCE_CHANGED" && d.retryable && retries < 2 => {
                retries += 1;
                if check()? != pid {
                    return Err(invalid());
                }
                emit(json!({"event":"snapshot_retry","attempt":retries}))?;
                thread::sleep(Duration::from_millis(300 * retries));
                continue;
            }
            Err(d) => return Err(d),
        };
        if cancelled()? {
            break "interrupted";
        }
        let more = page.has_more;
        let events = feed.accept(&c, page, text)?;
        if !events.is_empty() || !more {
            if check()? != pid || target(db, &c.id, Some((&c.account_id, &c.display_name)))? != c {
                return Err(invalid());
            }
        }
        if cancelled()? {
            break "interrupted";
        }
        for event in events {
            emit(event)?;
            count += 1;
        }
        if more {
            continue;
        }
        if feed.ready_at.is_none() {
            let at = now_ms();
            feed.ready_at = Some(at);
            until = Instant::now() + Duration::from_secs(seconds);
            emit(
                json!({"event":"ready","account_tag":&key(&[&source.account_id])[..12],
                "chat":c.id,"mapped_pid":pid,"server_online":"unverified","time_ms":at,
                "send_enabled":false,"startup_ms":started.elapsed().as_millis()}),
            )?;
            if seconds == 0 {
                break "probe";
            }
        } else {
            polls += 1
        }
        let next = (Instant::now() + Duration::from_secs(2)).min(until);
        while Instant::now() < next && !cancelled()? {
            thread::sleep(Duration::from_millis(100));
        }
    };
    emit(json!({"event":"end","reason":reason,"messages":count,"polls":polls,"sent":false}))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn friend() -> Conversation {
        Conversation {
            account_id: "owner".into(),
            id: "friend".into(),
            display_name: "测试".into(),
            kind: ConversationKind::Friend,
            identity_verified: true,
        }
    }
    fn msg(id: &str) -> Message {
        Message {
            account_id: "owner".into(),
            conversation_id: "friend".into(),
            id: id.into(),
            sender_id: Some("friend".into()),
            sender_name: None,
            timestamp_ms: Some(10000),
            sequence: None,
            direction: Direction::Incoming,
            kind: MessageKind::Text,
            text: Some("相同内容".into()),
            media: vec![],
        }
    }
    fn page(next: &str, messages: Vec<Message>) -> MessagePage {
        MessagePage {
            messages,
            backfill_ids: vec![],
            next_cursor: Some(next.into()),
            has_more: false,
            coverage: Coverage {
                reached_end: true,
                ..Default::default()
            },
            diagnostics: vec![],
        }
    }
    #[test]
    #[cfg(windows)]
    fn dialog_identity_is_scoped_to_each_incoming_message() {
        use super::super::sender::main_chat::operation;
        let c = friend();
        let op = operation(&c, "1");
        assert_eq!(op, operation(&c, "1"));
        assert_ne!(op, operation(&c, "2"));
        let mut other = c.clone();
        other.account_id.push('2');
        assert_ne!(op, operation(&other, "1"));
        other = c.clone();
        other.id.push('2');
        assert_ne!(op, operation(&other, "1"));
    }
    #[test]
    fn suppress_catchup_overlap_backfill_and_old_rows_but_keep_distinct_same_second() {
        let mut feed = Feed::default();
        let c = friend();
        assert!(
            feed.accept(&c, page("a", vec![msg("old")]), true)
                .unwrap()
                .is_empty()
        );
        feed.ready_at = Some(10001);
        let mut older = msg("delayed");
        older.timestamp_ms = Some(9000);
        let mut p = page(
            "b",
            vec![
                msg("old"),
                msg("backfill"),
                older,
                msg("1"),
                msg("2"),
                msg("2"),
            ],
        );
        p.backfill_ids.push("backfill".into());
        let got = feed.accept(&c, p, true).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0]["id"], "1");
        assert_eq!(got[1]["id"], "2");
        assert_eq!(got[1]["text"], "相同内容");
        let mut outbound = msg("3");
        outbound.direction = Direction::Outgoing;
        let hidden = feed.accept(&c, page("c", vec![outbound]), false).unwrap();
        assert_eq!(hidden[0]["direction"], "outgoing");
        assert!(hidden[0].get("text").is_none() && hidden[0].get("sender_id").is_none());
    }
    #[test]
    fn wrong_target_partial_decode_and_stalled_cursor_fail_closed() {
        let mut f = Feed::default();
        let c = friend();
        let mut other = msg("other");
        other.conversation_id = "another".into();
        assert!(f.accept(&c, page("a", vec![other]), true).is_err());
        let mut gap = page("a", vec![]);
        gap.coverage.gaps.push("DECODE_FAILED".into());
        assert!(f.accept(&c, gap, true).is_err());
        assert!(f.cursor.is_none());
        f.accept(&c, page("ok", vec![]), false).unwrap();
        assert!(f.accept(&c, page("ok", vec![msg("replay")]), true).is_err());
    }
}
