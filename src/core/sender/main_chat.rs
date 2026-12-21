//! Targeted text send on an already selected friend. Dialog replies additionally
//! require a live lease and an authenticated inbound record.
use super::*;
use crate::core::{io_error, runtime, watch};
use crate::source::discovery::discover;
use crate::windows::filehelper_view::main_chat as ui;
use serde_json::{Value, json};
use std::io::Read;

pub(crate) fn open(
    db: &Store,
    c: &Conversation,
    p: &ProcessInstance,
    h: usize,
    path: &std::path::Path,
) -> Result<Value> {
    let SourceConfig::Database(cfg) = db.source_config()? else {
        return Err(invalid());
    };
    let root = cfg.db_storage_root.canonicalize().map_err(io_error)?;
    let revision = db.control_revision()?;
    if !unique(&db.conversations(None)?, c)
        || !db.sender_control_status()?.manual_ready
        || watch::mapped(&discover(Default::default())?, &root, &c.account_id)? != p.pid
    {
        return Err(invalid());
    }
    ui::open_from(p, h, &c.display_name, path, || {
        if db.control_revision()? != revision {
            Err(paused())
        } else {
            Ok(())
        }
    })
}

fn invalid() -> Diagnostic {
    error(
        "E_MAIN_TARGET",
        "main_chat",
        "未核实唯一好友、微信进程或单行正文",
        "核对已登录账号、联系人、输入及客户端状态",
    )
}
pub(crate) fn body(r: impl Read) -> Result<String> {
    let mut s = String::new();
    r.take(513).read_to_string(&mut s).map_err(io_error)?;
    if s.ends_with('\n') {
        s.pop();
        if s.ends_with('\r') {
            s.pop();
        }
    }
    if s.trim()!=s || !(2..=60).contains(&s.chars().count()) ||
      s.chars().any(|c|!matches!(c,' '..='~'|'一'..='鿿'|'，'|'。'|'「'|'」'|'？'|'！'|'、'|'：'|'（'|'）')) {return Err(invalid())}
    Ok(s)
}
fn unique(list: &[Conversation], c: &Conversation) -> bool {
    let norm = |s: &str| {
        s.chars()
            .filter(|x| !x.is_whitespace())
            .collect::<String>()
            .to_lowercase()
    };
    let name = norm(&c.display_name);
    let mut found = list
        .iter()
        .filter(|x| x.account_id == c.account_id && norm(&x.display_name) == name);
    c.identity_verified
        && c.kind == ConversationKind::Friend
        && (2..=6).contains(&name.chars().count())
        && !c.display_name.chars().any(char::is_whitespace)
        && found.next() == Some(c)
        && found.next().is_none()
}
fn finish(db: &Store, id: &str, ok: bool, verification: Value) -> Result<()> {
    let tx = immediate(db)?;
    let mut s = status(&tx)?;
    if s.kind != "main_chat" || s.active_operation.as_deref() != Some(id) {
        return Err(paused());
    }
    s.active_operation = None;
    s.needs_attention = !ok;
    if ok {
        s.attention_process = None;
        s.ui_quiescence = Some(UiQuiescence::Drained);
        s.input_empty = Some(true);
        if revision(&tx)? == s.admitted_revision {
            s.acknowledged_revision = Some(s.admitted_revision)
        }
    } else {
        s.attention_process = s.bound_process().cloned()
    }
    put(
        &tx,
        id,
        &encode(&json!({"phase":s.phase,"verification":verification}))?,
    )?;
    put(&tx, STATUS, &encode(&s)?)?;
    tx.commit().map_err(sql_error)
}

// A successful click moves the conversation to the top. Wait for the list
// animation to settle. Never click again to obtain a stronger receipt.
pub(crate) fn confirm_clear(
    db: &Store,
    c: &Conversation,
    id: &str,
    text: &str,
    binding: &SendBinding,
    h: usize,
) -> Result<Value> {
    if !unique(&db.conversations(None)?, c)
        || !ui::inspect(&binding.process, h, &c.display_name, "")?.empty()
    {
        return Err(invalid());
    }
    let tx = immediate(db)?;
    let mut s = status(&tx)?;
    let mut saved: Value =
        serde_json::from_str(&get(&tx, id)?.ok_or_else(invalid)?).map_err(json_error)?;
    let v = &mut saved["verification"];
    if s.kind != "main_chat"
        || s.session != id
        || s.active_operation.is_some()
        || !s.needs_attention
        || s.binding.as_ref() != Some(binding)
        || s.attention_process.as_ref() != Some(&binding.process)
        || s.phase != Some(SendPhase::InvokeReturned)
        || s.admitted_revision != revision(&tx)?
        || get(&tx, "control")?.as_deref() != Some("stopped")
        || get(&tx, &format!("body:{id}"))? != Some(key(&[text]))
        || v["operation"] != id
        || v["phase"] != "invoke_returned"
        || v["source"] != "unique_observed"
        || v["draft_cleared"] != false
        || !v["error_code"].is_null()
    {
        return Err(invalid());
    }
    v["draft_cleared"] = json!(true);
    v["local_verified"] = json!(true);
    v["late_check"] = json!(true);
    s.needs_attention = false;
    s.attention_process = None;
    s.ui_quiescence = Some(UiQuiescence::Drained);
    s.input_empty = Some(true);
    s.acknowledged_revision = Some(s.admitted_revision);
    put(&tx, id, &encode(&saved)?)?;
    put(&tx, STATUS, &encode(&s)?)?;
    tx.commit().map_err(sql_error)?;
    Ok(saved["verification"].clone())
}

pub(crate) struct Reply<'a> {
    pub inbound: &'a str,
    pub original: &'a str,
    pub time: i64,
    pub since: i64,
    pub alive: &'a dyn Fn() -> bool,
}

pub(crate) fn operation(c: &Conversation, inbound: &str) -> String {
    format!(
        "main-chat:{}",
        key(&["reply", &c.account_id, &c.id, inbound])
    )
}

pub(crate) fn run(
    db: &mut Store,
    client: Option<AdapterClient>,
    c: Conversation,
    p: ProcessInstance,
    h: usize,
    text: &str,
    existing: bool,
    reply: Option<Reply<'_>>,
) -> Result<Value> {
    if !unique(&db.conversations(None)?, &c) {
        return Err(invalid());
    }
    let id = match &reply {
        None => format!("main-chat:{}", key(&[&c.account_id, &c.id, text])),
        Some(r) => operation(&c, r.inbound),
    };
    let cancelled = || reply.as_ref().is_some_and(|r| !(r.alive)());
    if cancelled() {
        return Err(paused());
    }
    let previous = db.state(&id)?;
    if let Some(raw) = &previous
        && client.is_some()
        && !existing
    {
        return Ok(
            json!({"operation":id,"replayed":true,"previous":serde_json::from_str::<Value>(&raw).map_err(json_error)?}),
        );
    }
    let before = ui::inspect(&p, h, &c.display_name, text)?;
    let Some(client) = client else {
        let ctrl = db.sender_control_status()?;
        let s = &ctrl.sender;
        let pending = previous
            .as_deref()
            .and_then(|v| serde_json::from_str::<Value>(v).ok())
            .is_some_and(|r| {
                r["phase"] == "draft_write_started"
                    && r["verification"]["error_code"] == "WX_MAIN_MISMATCH"
            })
            && s.session == id
            && s.phase == Some(SendPhase::DraftWriteStarted)
            && s.needs_attention
            && s.attention_process.as_ref() == Some(&p)
            && ctrl.revision == s.admitted_revision;
        return Ok(
            json!({"operation":id,"check":before,"can_fill":previous.is_none() && !s.needs_attention && ctrl.control=="stopped" && before.empty(),"can_submit_existing":pending && before.confirmed(),"submitted":false}),
        );
    };
    // Only a bound dialog operation may complete an interrupted line.
    // Recheck the exact prefix after claim_draft and body digest validation.
    let prefix = if existing && reply.is_some() && !before.accepts(true) {
        ui::prefix_len(&p, h, &c.display_name, text, &before)?
    } else {
        0
    };
    if !before.accepts(existing) && prefix == 0 {
        return Err(error(
            "WX_MAIN_PREFLIGHT",
            "main_chat",
            "当前选中会话、草稿或发送按钮与指定动作不匹配",
            "先不带 --submit 核对，保留其他草稿",
        ));
    }
    let revision = db.control_revision()?;
    let cancel = Arc::new(AtomicBool::new(false));
    runtime::register_shutdown(&cancel)?;
    let source = client.authenticated_source()?;
    if source.account_id != c.account_id || source.source_binding.is_empty() {
        return Err(invalid());
    }
    let root = source.db_storage_root.canonicalize().map_err(io_error)?;
    let binding = SendBinding {
        source: source.clone(),
        process: p.clone(),
        native_talker: c.id.clone(),
    };
    let check = || -> Result<()> {
        if cancel.load(Ordering::SeqCst)
            || watch::mapped(&discover(Default::default())?, &root, &c.account_id)? != p.pid
            || client.authenticated_source()? != source
        {
            return Err(invalid());
        }
        Ok(())
    };
    check()?;
    if !unique(&runtime::refresh_list(db, &client)?, &c) {
        return Err(invalid());
    }
    public_step(
        db,
        &id,
        &p,
        revision,
        SendPhase::Preflight,
        Some(&binding),
        existing,
    )?;
    let token = client.prepare_send_observation(c.clone())?;
    if token.conversation != c {
        return Err(invalid());
    }
    // One-shot guards by content. A dialog can legitimately answer two
    // different messages with the same text, including across a restart.
    let now = now_ms();
    let from = reply.as_ref().map_or(now - 86_400_000, |r| r.time);
    let page = client.read_archive_range(c.clone(), from..(now + 1000), cancel.clone())?;
    if page.has_more
        || page.next_cursor.is_some()
        || !page.coverage.reached_start
        || !page.coverage.reached_end
        || page.diagnostics.iter().any(|d| d.stage == "decode")
        || page.coverage.gaps.iter().any(|g| {
            !matches!(
                g.split(':').next(),
                Some("SOURCE_CLIENT_LOAD_UNVERIFIED" | "SOURCE_CAPTURE_NONATOMIC")
            )
        })
    {
        return Err(invalid());
    }
    if let Some(r) = &reply {
        // The stop word may have arrived since the last poll (for example
        // during the independent pre-send source verification).
        if page.messages.iter().any(|m| {
            m.direction == Direction::Incoming
                && m.sender_id.as_deref() == Some(c.id.as_str())
                && m.text.as_deref().map(str::trim) == Some("13456")
        }) {
            return Err(error(
                "E_DIALOG_STOP",
                "main_chat",
                "对端已结束本次对话",
                "不再提交",
            ));
        }
        if r.time < r.since
            || r.time > now
            || r.inbound.is_empty()
            || page
                .messages
                .iter()
                .filter(|m| {
                    m.id == r.inbound
                        && m.account_id == c.account_id
                        && m.conversation_id == c.id
                        && m.kind == MessageKind::Text
                        && m.direction == Direction::Incoming
                        && m.sender_id.as_deref() == Some(c.id.as_str())
                        && m.text.as_deref() == Some(r.original)
                        && m.timestamp_ms == Some(r.time)
                })
                .count()
                != 1
        {
            return Err(invalid());
        }
        let k = format!("body:{id}");
        let digest = key(&[text]);
        match db.state(&k)? {
            Some(d) if d != digest => return Err(invalid()),
            None if existing => return Err(invalid()),
            None => db.set_state(&k, &digest)?,
            _ => {}
        }
    } else if page
        .messages
        .iter()
        .any(|m| m.direction != Direction::Incoming && m.text.as_deref() == Some(text))
    {
        return Err(error(
            "E_MAIN_DUPLICATE",
            "main_chat",
            "近期已有同文记录，未提交",
            "核对原消息",
        ));
    }
    check()?;
    let mut phase = None;
    let mut step = |next| {
        if cancelled() || cancel.load(Ordering::SeqCst) {
            return Err(paused());
        }
        public_step(db, &id, &p, revision, next, Some(&binding), existing)?;
        phase = Some(next);
        Ok(())
    };
    let result = ui::execute(
        &p,
        h,
        &c.display_name,
        text,
        existing,
        prefix,
        &mut step,
        || {
            if cancelled() || cancel.load(Ordering::SeqCst) || db.control_revision()? != revision {
                Err(paused())
            } else {
                Ok(())
            }
        },
    );
    let Some(last) = phase else {
        result?;
        return Err(invalid());
    };
    let observation = if last >= SendPhase::InvokeStarted {
        Some(observe_after_send(
            &client,
            &source,
            &token,
            text,
            &cancel,
            last == SendPhase::InvokeReturned,
        ))
    } else {
        None
    };
    let cleared = matches!(result, Ok(true))
        || (matches!(result, Ok(false))
            && last == SendPhase::InvokeReturned
            && check().is_ok()
            && ui::inspect(&p, h, &c.display_name, "").is_ok_and(|v| v.empty()));
    let verified = cleared
        && last == SendPhase::InvokeReturned
        && observation
            .as_ref()
            .is_some_and(|v| v.state == SendObservationState::UniqueObserved);
    let report = json!({"operation":id,"phase":last,"draft_cleared":cleared,"source":observation.map(|x|x.state),
        "local_verified":verified,"error_code":result.err().map(|e|e.code),"replayed":false});
    finish(db, &id, verified, report.clone())?;
    Ok(report)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_homonyms_and_shared_name_group() {
        let c = Conversation {
            account_id: "a".into(),
            id: "one".into(),
            kind: ConversationKind::Friend,
            display_name: "好友".into(),
            identity_verified: true,
        };
        let mut other = c.clone();
        other.id = "two".into();
        other.display_name = "好 友".into();
        other.kind = ConversationKind::Group;
        assert!(unique(std::slice::from_ref(&c), &c));
        assert!(!unique(&[c.clone(), other.clone()], &c));
        assert!(!unique(std::slice::from_ref(&other), &other));
    }
    #[test]
    fn main_chat_crash_cannot_replay_or_skip_draft() {
        let db = Store {
            conn: Connection::open_in_memory().unwrap(),
            root: PathBuf::new(),
        };
        db.conn
            .execute_batch("CREATE TABLE state(key TEXT PRIMARY KEY,value TEXT NOT NULL);")
            .unwrap();
        db.set_state("control", "stopped").unwrap();
        let p = ProcessInstance {
            pid: 7,
            creation_filetime: 10,
        };
        let binding = SendBinding {
            process: p.clone(),
            native_talker: "friend".into(),
            source: AuthenticatedSource {
                account_id: "owner".into(),
                db_storage_root: PathBuf::new(),
                source_binding: "local".into(),
            },
        };
        let id = "main-chat:test";
        let step = |phase| public_step(&db, id, &p, 0, phase, Some(&binding), false);
        use SendPhase::*;
        step(Preflight).unwrap();
        assert!(step(InvokeStarted).is_err());
        step(DraftWriteStarted).unwrap();
        assert!(step(InvokeStarted).is_err());
        step(DraftWritten).unwrap();
        step(InvokeStarted).unwrap();
        db.recover_sender().unwrap();
        assert!(step(Preflight).is_err());
        let s = db.sender_control_status().unwrap().sender;
        assert!(s.needs_attention);
        assert_eq!(s.attention_process, Some(p));
    }
    #[test]
    fn resume_only_own_unsubmitted_draft() {
        let db = Store {
            conn: Connection::open_in_memory().unwrap(),
            root: PathBuf::new(),
        };
        db.conn
            .execute_batch("CREATE TABLE state(key TEXT PRIMARY KEY,value TEXT NOT NULL);")
            .unwrap();
        db.set_state("control", "stopped").unwrap();
        let p = ProcessInstance {
            pid: 31,
            creation_filetime: 55,
        };
        let b = SendBinding {
            process: p.clone(),
            native_talker: "friend".into(),
            source: AuthenticatedSource {
                account_id: "account".into(),
                db_storage_root: PathBuf::new(),
                source_binding: "local".into(),
            },
        };
        let id = "main-chat:example";
        use SendPhase::*;
        let resume = |phase| public_step(&db, id, &p, 0, phase, Some(&b), true);
        assert!(resume(Preflight).is_err());
        public_step(&db, id, &p, 0, DraftWriteStarted, Some(&b), false).unwrap();
        finish(
            &db,
            id,
            false,
            json!({"phase":"draft_write_started","operation":id,"error_code":"WX_MAIN_MISMATCH"}),
        )
        .unwrap();
        let mut other = b.clone();
        other.native_talker = "other".into();
        assert!(public_step(&db, id, &p, 0, Preflight, Some(&other), true).is_err());
        assert!(resume(DraftWriteStarted).is_err());
        resume(Preflight).unwrap();
        resume(DraftWritten).unwrap();
        resume(InvokeStarted).unwrap();
        resume(InvokeReturned).unwrap();
        finish(&db, id, true, json!({"phase":"invoke_returned"})).unwrap();
        assert!(db.sender_control_status().unwrap().manual_ready);
        assert!(resume(Preflight).is_err());
        assert!(public_step(&db, id, &p, 0, Preflight, Some(&b), false).is_err());
    }
    #[test]
    fn single_line() {
        assert_eq!(body("微信 12\r\n".as_bytes()).unwrap(), "微信 12");
        for bad in ["", "x\nx", "a\tb", " a", "ab\n\n", "a\u{202e}b"] {
            assert!(body(bad.as_bytes()).is_err())
        }
    }
}
