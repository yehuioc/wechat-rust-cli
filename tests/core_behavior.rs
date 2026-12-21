use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use wechat_cli::{
    adapter::{AdapterFactory, MediaFetcher, WeChatAdapter, media_cancelled},
    core::{
        actor::AdapterClient,
        config::{ConversationConfig, ModelConfig, ReplyConfig},
        reply, runtime,
        store::{Store, key},
    },
    domain::*,
};

static COUNTER: AtomicUsize = AtomicUsize::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .join(format!(
                "core-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::SeqCst)
            ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn db(&self) -> Store {
        Store::open(&self.0).unwrap()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        assert!(self.0.starts_with(root));
        for _ in 0..30 {
            if !self.0.exists() || fs::remove_dir_all(&self.0).is_ok() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("temporary test data still in use: {}", self.0.display());
    }
}
fn chat(a: &str, c: &str) -> Conversation {
    Conversation {
        account_id: a.into(),
        id: c.into(),
        display_name: c.into(),
        kind: ConversationKind::Group,
        identity_verified: true,
    }
}
fn message(c: &Conversation, id: i64, direction: Direction) -> Message {
    Message {
        account_id: c.account_id.clone(),
        conversation_id: c.id.clone(),
        id: id.to_string(),
        sender_id: Some("peer".into()),
        sender_name: Some("person".into()),
        timestamp_ms: Some(id * 1000),
        sequence: Some(id),
        direction,
        kind: MessageKind::Text,
        text: Some(format!("body-{id}")),
        media: vec![],
    }
}
fn page(ms: Vec<Message>, cursor: &str, more: bool) -> MessagePage {
    MessagePage {
        messages: ms,
        backfill_ids: vec![],
        next_cursor: Some(cursor.into()),
        has_more: more,
        coverage: Coverage {
            reached_start: !more,
            reached_end: !more,
            ..Coverage::default()
        },
        diagnostics: vec![],
    }
}
fn prepare(db: &mut Store, c: &Conversation) -> ConversationConfig {
    db.save_conversations(&[c.clone()]).unwrap();
    let mut cfg = ConversationConfig::new(c.clone());
    cfg.auto_reply = true;
    cfg.realtime = true;
    cfg.reply = ReplyConfig::Template { text: "ack".into() };
    db.save_config(&cfg).unwrap();
    cfg
}

#[test]
fn complete_reply_reviews_all_history_and_can_reopen_old_image() {
    use std::io::{BufRead, BufReader};
    use serde_json::{Value, json};

    let temp = Temp::new();
    let mut db = temp.db();
    let c = chat("a", "selected");
    let mut cfg = prepare(&mut db, &c);
    let mut history: Vec<_> = (1..=104).map(|id| message(&c, id, Direction::Incoming)).collect();
    history[0].kind = MessageKind::Image;
    history[0].text = Some("do-not-send-source-xml".into());
    history[0].sender_name = Some("较早发图的群友".into());
    history[0].media.push(MediaRef {
        id: "old-image".into(),
        locator: "private-image-locator".into(),
        mime_type: None,
        quality: MediaQuality::Original,
        unavailable_reason: None,
    });
    history[5].kind = MessageKind::Other;
    history[5].text = Some(concat!(
        "<msg><appmsg><type>19</type><url>private-forward-locator</url><recorditem>",
        "<recordinfo><datalist><dataitem datatype=\"1\"><sourcename>转发中的原作者</sourcename>",
        "<datadesc>旧约定是周二</datadesc></dataitem></datalist></recordinfo>",
        "</recorditem></appmsg></msg>\0\0"
    ).into());
    history[101].text = Some("最新更正为周三".into());
    history[102].text = Some("哪天？请看较早那张截图。".into());
    history[103].text = Some("future-text-outside-anchor".into());
    db.commit_page(&c, &ReadMode::Incremental, None, &page(history.clone(), "104", false), true).unwrap();
    db.save_media(&c, "1", &history[0].media[0], &MediaData {
        bytes: b"older-image-data".to_vec(), mime_type: "image/png".into(),
        quality: MediaQuality::Original, container: None,
    }).unwrap();

    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    cfg.reply = ReplyConfig::FullModel(ModelConfig {
        endpoint: format!("http://{}/chat/completions", server.local_addr().unwrap()),
        api_key_env: if std::env::var("USERNAME").is_ok() { "USERNAME" } else { "PATH" }.into(),
        model: "loopback".into(), vision: true,
        system_prompt: String::new(), timeout_seconds: 5, context_messages: 1, max_reply_chars: 100,
    });
    let http = thread::spawn(move || {
        for page in 0..3 {
            let (mut stream, _) = server.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line.trim().is_empty() { break; }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let payload: Value = serde_json::from_slice(&bytes).unwrap();
            let body = payload.to_string();
            for private in ["future-text-outside-anchor", "private-image-locator", "do-not-send-source-xml", "private-forward-locator"] {
                assert!(!body.contains(private));
            }
            if page == 0 || page == 2 {
                assert!(body.contains("较早发图的群友"));
                assert!(body.contains("b2xkZXItaW1hZ2UtZGF0YQ=="));
            }
            if page == 0 {
                assert!(body.contains("转发中的原作者") && body.contains("旧约定是周二"));
                assert!(body.contains("nested_path"));
            }
            if page >= 1 {
                assert!(body.contains("最新更正为周三"));
            }
            let content = match page {
                0 => "早期截图对应消息 1。".into(),
                1 => json!({"action":"review","ids":["1"]}).to_string(),
                _ => json!({"action":"reply","text":"更新后的时间是周三。"}).to_string(),
            };
            let response = json!({"choices":[{"message":{"content":content},"finish_reason":"stop"}]}).to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).unwrap();
        }
    });
    let job = db.jobs(105).unwrap().into_iter().find(|j| j.message_id == "103").unwrap();
    assert_eq!(reply::generate(&db, &job, &cfg).unwrap(), "更新后的时间是周三。");
    http.join().unwrap();
}

#[test]
fn group_summary_stays_local_and_resolves_citations_from_the_archive() {
    use serde_json::{Value, json};
    use std::{io::{BufRead, BufReader}, process::Command};

    let home = Temp::new();
    let mut db = home.db();
    let group = chat("account", "selected-group");
    let mut config = prepare(&mut db, &group);
    config.auto_reply = false;
    let mut forwarded = message(&group, 1, Direction::Incoming);
    forwarded.kind = MessageKind::Other;
    forwarded.text = Some(concat!("<appmsg><type>19</type><url>unknown-media-url</url>",
        "<recorditem><![CDATA[<recordinfo><datalist><dataitem datatype=\"1\">",
        "<sourcename>原作者</sourcename><srcMsgCreateTime>1</srcMsgCreateTime>",
        "<datadesc>最初定周二</datadesc></dataitem></datalist></recordinfo>]]></recorditem></appmsg>\0").into());
    let mut correction = message(&group, 2, Direction::Incoming);
    correction.text = Some("改到周三".into());
    let mut old_image = message(&group, 3, Direction::Incoming);
    old_image.kind = MessageKind::Image;
    old_image.text = Some("private-image-description".into());
    let mut outside = message(&group, 4, Direction::Incoming);
    outside.text = Some("outside-time-range".into());
    db.commit_page(&group, &ReadMode::History, None, &page(vec![forwarded, correction, old_image, outside], "end", false), false).unwrap();
    let other = chat("account", "other-group");
    let _ = prepare(&mut db, &other);
    let mut other_message = message(&other, 1, Direction::Incoming);
    other_message.text = Some("other-group-text".into());
    db.commit_page(&other, &ReadMode::History, None, &page(vec![other_message], "end", false), false).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut model = ModelConfig {
        endpoint: "https://remote-model.example.test/v1/chat/completions".into(),
        api_key_env: "WECHAT_SUMMARY_TEST_KEY".into(), model: "fixture".into(),
        vision: false, system_prompt: String::new(), timeout_seconds: 5, context_messages: 1,
        max_reply_chars: 200,
    };
    config.reply = ReplyConfig::FullModel(model.clone());
    db.save_config(&config).unwrap();
    let invoke = || {
        Command::new(env!("CARGO_BIN_EXE_wechat-cli"))
            .arg("--data-dir").arg(&home.0)
            .args(["summary", "--account", "account", "--chat", "selected-group", "--since", "1000", "--before", "4000"])
            .env("WECHAT_SUMMARY_TEST_KEY", "test-only")
            .output().unwrap()
    };
    let denied = invoke();
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("E_SUMMARY_LOCAL_MODEL"));

    model.endpoint = format!("http://{}/v1/chat/completions", listener.local_addr().unwrap());
    config.reply = ReplyConfig::FullModel(model);
    db.save_config(&config).unwrap();
    let model_thread = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut length = 0;
        loop {
            let mut header = String::new();
            assert!(reader.read_line(&mut header).unwrap() > 0);
            if header.trim().is_empty() { break; }
            if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut payload = vec![0; length];
        reader.read_exact(&mut payload).unwrap();
        let request: Value = serde_json::from_slice(&payload).unwrap();
        let request = request["messages"][1]["content"].as_str().unwrap();
        assert!(request.find("最初定周二").unwrap() < request.find("改到周三").unwrap());
        for excluded in ["unknown-media-url", "private-image-description", "outside-time-range", "other-group-text"] {
            assert!(!request.contains(excluded));
        }
        let content = json!({"conclusions":[{"text":"以周三为准","sources":[2,1]}],"pending":[]});
        let answer = json!({"choices":[{"finish_reason":"stop","message":{"content":content.to_string()}}]}).to_string();
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", answer.len(), answer).unwrap();
    });
    let response = invoke();
    assert!(response.status.success(), "{}", String::from_utf8_lossy(&response.stderr));
    let report: Value = serde_json::from_slice(&response.stdout).unwrap();
    assert_eq!(report["archive_messages"], 3);
    assert_eq!(report["unreadable_entries"], 1);
    assert_eq!(report["conclusions"][0]["sources"][0]["quote"], "改到周三");
    let nested = &report["conclusions"][0]["sources"][1];
    assert_eq!(nested["message_id"], "1");
    assert_eq!(nested["nested_path"], "/0");
    assert_eq!(nested["source_sender_name"], "原作者");
    assert_eq!(nested["quote"], "最初定周二");
    assert_eq!(db.jobs(10).unwrap().len(), 0);
    model_thread.join().unwrap();
}

fn supported() -> Capability {
    Capability {
        support: Support::Supported,
        detail: "test double only".into(),
    }
}
fn report() -> AdapterReport {
    AdapterReport {
        adapter: "test-double".into(),
        account_id: Some("a".into()),
        client_version: None,
        lists: supported(),
        full_history: supported(),
        incremental: supported(),
        images: supported(),
        send: supported(),
        minimized: supported(),
        concurrent_use: supported(),
        stable_identity: supported(),
        diagnostics: vec![],
    }
}
#[derive(Default)]
struct MockState {
    pages: HashMap<String, VecDeque<Result<MessagePage>>>,
    sent: Vec<SendRequest>,
    reads: usize,
    read_targets: Vec<String>,
    media_calls: usize,
    media_targets: Vec<String>,
    media_errors: HashMap<String, Diagnostic>,
    media_gate: Option<(
        std::sync::mpsc::SyncSender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    background_media_unavailable: bool,
    media_create_panics: bool,
    media_fetch_panics: bool,
    unknown: bool,
    report: Option<AdapterReport>,
}
struct MockAdapter {
    state: Arc<Mutex<MockState>>,
    owner: thread::ThreadId,
    _not_send: Rc<()>,
}
impl MockAdapter {
    fn verify(&self) {
        assert_eq!(self.owner, thread::current().id());
    }
}
impl WeChatAdapter for MockAdapter {
    fn report(&mut self) -> Result<AdapterReport> {
        self.verify();
        Ok(self
            .state
            .lock()
            .unwrap()
            .report
            .clone()
            .unwrap_or_else(report))
    }
    fn list_conversations(&mut self, _: Option<&str>, _: usize) -> Result<ConversationPage> {
        self.verify();
        Ok(ConversationPage {
            conversations: vec![chat("a", "one"), chat("a", "two")],
            next_cursor: None,
            complete: true,
            diagnostics: vec![],
        })
    }
    fn read_messages(&mut self, r: &ReadRequest) -> Result<MessagePage> {
        self.verify();
        let mut s = self.state.lock().unwrap();
        s.reads += 1;
        s.read_targets.push(r.conversation.id.clone());
        s.pages
            .entry(r.conversation.id.clone())
            .or_default()
            .pop_front()
            .unwrap_or_else(|| Ok(page(vec![], r.cursor.as_deref().unwrap_or("start"), false)))
    }
    fn fetch_media(&mut self, c: &Conversation, _: &MediaRef) -> Result<MediaData> {
        self.verify();
        fake_media(&self.state, c, &AtomicBool::new(false))
    }
    fn background_media_fetcher(&self) -> Option<Box<dyn MediaFetcher>> {
        self.verify();
        let state = self.state.lock().unwrap();
        let create_panics = state.media_create_panics;
        let unavailable = state.background_media_unavailable;
        drop(state);
        assert!(!create_panics, "synthetic media creation failure");
        if unavailable {
            None
        } else {
            Some(Box::new(MockMedia(self.state.clone())))
        }
    }
    fn send(&mut self, r: &SendRequest) -> Result<SendResult> {
        self.verify();
        let mut s = self.state.lock().unwrap();
        s.sent.push(r.clone());
        Ok(SendResult {
            operation_id: r.operation_id.clone(),
            state: if s.unknown {
                SendState::Unknown
            } else {
                SendState::Confirmed
            },
            source_message_id: None,
            evidence: "test adapter observable delivery".into(),
            diagnostic: None,
        })
    }
}
struct MockMedia(Arc<Mutex<MockState>>);
impl MediaFetcher for MockMedia {
    fn fetch(
        &mut self,
        c: &Conversation,
        _: &MediaRef,
        cancelled: &AtomicBool,
    ) -> Result<MediaData> {
        fake_media(&self.0, c, cancelled)
    }
}
fn fake_media(
    shared: &Arc<Mutex<MockState>>,
    c: &Conversation,
    cancelled: &AtomicBool,
) -> Result<MediaData> {
    let mut state = shared.lock().unwrap();
    state.media_calls += 1;
    state.media_targets.push(c.id.clone());
    let error = state.media_errors.get(&c.id).cloned();
    let panics = state.media_fetch_panics;
    let gate = state.media_gate.take();
    // Never block while holding the fixture mutex: message injection is independent.
    drop(state);
    if let Some((entered, release)) = gate {
        entered.try_send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if cancelled.load(Ordering::SeqCst) {
                return Err(media_cancelled());
            }
            match release.recv_timeout(Duration::from_millis(10)) {
                Ok(()) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
                _ => {
                    return Err(Diagnostic::new(
                        "TEST_MEDIA_GATE_TIMEOUT",
                        "test",
                        "media",
                        "bounded fixture wait expired",
                        "release fixture",
                    ));
                }
            }
        }
    }
    if cancelled.load(Ordering::SeqCst) {
        return Err(media_cancelled());
    }
    assert!(!panics, "synthetic media fetch failure");
    if let Some(error) = error {
        return Err(error);
    }
    Ok(MediaData {
        container: None,
        bytes: b"actual-image-bytes".to_vec(),
        mime_type: "image/png".into(),
        quality: MediaQuality::Original,
    })
}
fn factory(state: Arc<Mutex<MockState>>) -> AdapterFactory {
    Box::new(move || {
        Ok(Box::new(MockAdapter {
            state,
            owner: thread::current().id(),
            _not_send: Rc::new(()),
        }))
    })
}
struct RunningRuntime {
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<Result<()>>>,
}
impl RunningRuntime {
    fn start(t: &Temp, state: Arc<Mutex<MockState>>) -> Self {
        let root = t.0.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = stop.clone();
        let join = thread::spawn(move || {
            let mut db = Store::open(&root)?;
            let adapter = AdapterClient::spawn(factory(state), root)?;
            runtime::run(&mut db, adapter, shutdown)
        });
        Self {
            stop,
            join: Some(join),
        }
    }
    fn finish(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.join.take().unwrap().join().unwrap().unwrap();
    }
}
impl Drop for RunningRuntime {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}
fn image_message(c: &Conversation, id: i64) -> Message {
    let mut m = message(c, id, Direction::Incoming);
    m.kind = MessageKind::Image;
    m.media.push(MediaRef {
        id: format!("image-{id}"),
        locator: format!("synthetic-{id}"),
        quality: MediaQuality::Original,
        mime_type: Some("image/png".into()),
        unavailable_reason: None,
    });
    m
}
fn media_config(db: &mut Store, c: &Conversation, count: i64, enabled: bool) {
    db.save_conversations(&[c.clone()]).unwrap();
    let mut cfg = ConversationConfig::new(c.clone());
    cfg.realtime = enabled;
    db.save_config(&cfg).unwrap();
    db.commit_page(
        c,
        &ReadMode::History,
        None,
        &page(
            (1..=count).map(|id| image_message(c, id)).collect(),
            "seed",
            false,
        ),
        false,
    )
    .unwrap();
}
fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < timeout,
            "timed out waiting for observable state"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn transaction_scope_cursor_overlap_and_separate_modes() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    prepare(&mut db, &c);
    db.commit_page(
        &c,
        &ReadMode::History,
        None,
        &page(vec![message(&c, 1, Direction::Incoming)], "h1", false),
        false,
    )
    .unwrap();
    assert!(db.jobs(10).unwrap().is_empty());
    db.commit_page(
        &c,
        &ReadMode::Incremental,
        None,
        &page(vec![message(&c, 1, Direction::Incoming)], "i1", false),
        false,
    )
    .unwrap();
    // History may see a live message before incremental reaches it. Still reply once.
    db.commit_page(
        &c,
        &ReadMode::History,
        Some("h1"),
        &page(vec![message(&c, 2, Direction::Incoming)], "h2", false),
        false,
    )
    .unwrap();
    db.commit_page(
        &c,
        &ReadMode::Incremental,
        Some("i1"),
        &page(
            vec![
                message(&c, 1, Direction::Incoming),
                message(&c, 2, Direction::Incoming),
                message(&c, 3, Direction::Outgoing),
                message(&c, 4, Direction::Unknown),
            ],
            "i4",
            false,
        ),
        true,
    )
    .unwrap();
    db.commit_page(
        &c,
        &ReadMode::Incremental,
        Some("i4"),
        &page(vec![message(&c, 2, Direction::Incoming)], "i4", false),
        true,
    )
    .unwrap();
    assert_eq!(db.jobs(10).unwrap().len(), 1);
    assert_eq!(db.jobs(10).unwrap()[0].message_id, "2");
    assert_eq!(db.messages("a", "one", 100, None, None).unwrap().len(), 4);
    let mut bad = message(&chat("b", "one"), 5, Direction::Incoming);
    bad.text = Some("must-roll-back".into());
    assert_eq!(
        db.commit_page(
            &c,
            &ReadMode::Incremental,
            Some("i4"),
            &page(vec![message(&c, 5, Direction::Incoming), bad], "i5", false),
            true
        )
        .unwrap_err()
        .code,
        "E_SCOPE_MISMATCH"
    );
    assert_eq!(
        db.checkpoint(&c, &ReadMode::Incremental)
            .unwrap()
            .cursor
            .as_deref(),
        Some("i4")
    );
    assert!(db.message("a", "one", "5").is_err());
    let mut second = t.db();
    assert_eq!(
        second
            .commit_page(
                &c,
                &ReadMode::Incremental,
                Some("stale"),
                &page(vec![], "i6", false),
                false
            )
            .unwrap_err()
            .code,
        "E_CURSOR_CONFLICT"
    );
    assert_eq!(
        db.commit_page(
            &c,
            &ReadMode::Incremental,
            Some("i4"),
            &page(vec![message(&c, 6, Direction::Incoming)], "i4", false),
            true
        )
        .unwrap_err()
        .code,
        "E_PAGE_NO_PROGRESS"
    );
    let other = chat("b", "one");
    prepare(&mut db, &other);
    db.commit_page(
        &other,
        &ReadMode::History,
        None,
        &page(vec![message(&other, 1, Direction::Incoming)], "b1", false),
        false,
    )
    .unwrap();
    assert_eq!(db.messages("b", "one", 10, None, None).unwrap().len(), 1);
}

#[test]
fn coverage_end_is_not_complete_and_queue_survives_restart() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    prepare(&mut db, &c);
    let mut p = page(vec![message(&c, 1, Direction::Incoming)], "1", false);
    p.coverage.reached_start = false;
    p.coverage.gaps.push("source gap".into());
    db.commit_page(&c, &ReadMode::History, None, &p, false)
        .unwrap();
    let cp = db.checkpoint(&c, &ReadMode::History).unwrap();
    assert!(cp.traversed_end);
    assert!(!cp.complete);
    db.commit_page(
        &c,
        &ReadMode::Incremental,
        None,
        &page(
            vec![
                message(&c, 2, Direction::Incoming),
                message(&c, 3, Direction::Incoming),
            ],
            "3",
            false,
        ),
        true,
    )
    .unwrap();
    let jobs = db.jobs(10).unwrap();
    db.job_state(
        &jobs[0].operation_id,
        "pending",
        "sending",
        Some("reply"),
        None,
    )
    .unwrap();
    db.job_state(&jobs[1].operation_id, "pending", "generating", None, None)
        .unwrap();
    drop(db);
    let db = t.db();
    db.recover_jobs().unwrap();
    let jobs = db.jobs(10).unwrap();
    assert!(jobs.iter().any(|j| j.state == "unknown"));
    assert!(jobs.iter().any(|j| j.state == "pending"));
    assert!(
        !db.job_state(
            &jobs
                .iter()
                .find(|j| j.state == "unknown")
                .unwrap()
                .operation_id,
            "failed",
            "pending",
            None,
            None
        )
        .unwrap()
    );
}

#[test]
fn media_persists_after_page_and_corrupt_final_file_is_repaired() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    prepare(&mut db, &c);
    let mut m = message(&c, 1, Direction::Incoming);
    m.kind = MessageKind::Image;
    let reference = MediaRef {
        id: "image".into(),
        locator: "source-only-not-an-arbitrary-file".into(),
        quality: MediaQuality::Original,
        mime_type: None,
        unavailable_reason: None,
    };
    m.media.push(reference.clone());
    db.commit_page(
        &c,
        &ReadMode::History,
        None,
        &page(vec![m], "1", false),
        false,
    )
    .unwrap();
    let transient = Diagnostic {
        retryable: true,
        ..Diagnostic::new("E_TEMP_MEDIA", "mock", "read", "transient", "retry")
    };
    db.media_error(&c, "1", "image", &transient).unwrap();
    drop(db);
    let db = t.db();
    assert_eq!(db.media("a", "one", Some("1")).unwrap()[0].attempts, 1);
    db.retry_media("a", "one", None).unwrap();
    assert_eq!(db.pending_media("a", "one", 1).unwrap().len(), 1);
    let thumb = MediaData {
        container: None,
        bytes: b"thumb".to_vec(),
        mime_type: "image/png".into(),
        quality: MediaQuality::Thumbnail,
    };
    let old = db.save_media(&c, "1", &reference, &thumb).unwrap();
    assert_eq!(fs::read(old).unwrap(), b"thumb");
    db.retry_media("a", "one", None).unwrap();
    assert_eq!(db.pending_media("a", "one", 1).unwrap().len(), 1);
    let original = MediaData {
        container: None,
        bytes: vec![42; 21 * 1024 * 1024],
        mime_type: "image/png".into(),
        quality: MediaQuality::Original,
    };
    let path = db.save_media(&c, "1", &reference, &original).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().len(),
        original.bytes.len() as u64
    );
    fs::write(&path, b"interrupted-corrupt-file").unwrap();
    db.save_media(&c, "1", &reference, &original).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().len(),
        original.bytes.len() as u64
    );
    assert!(db.pending_media("a", "one", 1).unwrap().is_empty());
    assert!(!fs::read_dir(db.root.join("media")).unwrap().any(|e| {
        e.unwrap()
            .path()
            .extension()
            .is_some_and(|e| e == "partial")
    }));
}

#[test]
fn mapped_media_is_missing_until_saved_and_source_changes_rearm_only_the_fetch() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    prepare(&mut db, &c);
    let mut m = message(&c, 1, Direction::Incoming);
    m.kind = MessageKind::Image;
    let mut source = MediaRef {
        id: "image".into(),
        locator: "mapped-v2-requires-key".into(),
        quality: MediaQuality::Unverified,
        mime_type: Some("image/png".into()),
        unavailable_reason: None,
    };
    m.media.push(source.clone());
    db.commit_page(
        &c,
        &ReadMode::History,
        None,
        &page(vec![m.clone()], "1", false),
        false,
    )
    .unwrap();
    let pending = db.media("a", "one", Some("1")).unwrap().remove(0);
    assert!(pending.path.is_none());
    assert_eq!(pending.media.quality, MediaQuality::Missing);
    assert!(pending.media.mime_type.is_none());
    assert!(pending.media.unavailable_reason.is_some());
    assert_eq!(pending.source, source);
    assert_eq!(db.pending_media("a", "one", 1).unwrap()[0].source, source);
    let missing = Diagnostic::new(
        "SOURCE_MEDIA_KEY_REQUIRED",
        "synthetic",
        "media",
        "key required",
        "explicit key capture",
    );
    db.media_error(&c, "1", "image", &missing).unwrap();
    let failed = db.media("a", "one", None).unwrap().remove(0);
    assert_eq!(failed.media.quality, MediaQuality::Missing);
    assert_eq!(
        failed.media.unavailable_reason.as_deref(),
        Some("SOURCE_MEDIA_KEY_REQUIRED")
    );
    assert_eq!(failed.error.as_deref(), Some("SOURCE_MEDIA_KEY_REQUIRED"));
    assert_eq!(failed.source, source);
    assert!(db.pending_media("a", "one", 1).unwrap().is_empty());
    // A repeated page keeps the failure visible rather than restoring source quality.
    db.commit_page(
        &c,
        &ReadMode::History,
        Some("1"),
        &page(vec![m.clone()], "2", false),
        false,
    )
    .unwrap();
    let failed = db.media("a", "one", None).unwrap().remove(0);
    assert_eq!(failed.error.as_deref(), Some("SOURCE_MEDIA_KEY_REQUIRED"));
    assert_eq!(failed.media.quality, MediaQuality::Missing);
    assert_eq!(
        failed.media.unavailable_reason.as_deref(),
        Some("SOURCE_MEDIA_KEY_REQUIRED")
    );
    assert_eq!(
        db.message("a", "one", "1").unwrap().media,
        vec![failed.media.clone()]
    );
    assert_eq!(
        db.message_page("a", "one", 10, None, None, None)
            .unwrap()
            .messages[0]
            .media,
        vec![failed.media.clone()]
    );
    // New locator and expectation invalidate the old fetch failure, not the message ID.
    source.locator = "new-mapped-original".into();
    source.quality = MediaQuality::Original;
    m.media[0] = source.clone();
    db.commit_page(
        &c,
        &ReadMode::History,
        Some("2"),
        &page(vec![m.clone()], "3", false),
        false,
    )
    .unwrap();
    let retry = db.pending_media("a", "one", 1).unwrap().remove(0);
    assert_eq!(retry.source, source);
    assert_eq!(retry.media.quality, MediaQuality::Missing);
    assert!(retry.error.is_none());
    assert_ne!(
        retry.media.unavailable_reason.as_deref(),
        Some("SOURCE_MEDIA_KEY_REQUIRED")
    );
    assert_eq!(retry.attempts, 0);
    assert_eq!(
        db.image_key_references("a", "one", Some("1")).unwrap().0,
        vec![("1".into(), source.clone())]
    );
    for quality in [
        MediaQuality::Thumbnail,
        MediaQuality::Unverified,
        MediaQuality::Original,
    ] {
        let bytes = format!("saved-{quality:?}").into_bytes();
        let saved = db
            .save_media(
                &c,
                "1",
                &source,
                &MediaData {
                    container: None,
                    bytes: bytes.clone(),
                    mime_type: "image/jpeg".into(),
                    quality: quality.clone(),
                },
            )
            .unwrap();
        db.media_error(&c, "1", "image", &missing).unwrap();
        // A source refresh and a later failed upgrade must retain already acquired bytes.
        db.commit_page(
            &c,
            &ReadMode::History,
            Some("3"),
            &page(vec![m.clone()], "3", false),
            false,
        )
        .unwrap();
        let record = db.media("a", "one", None).unwrap().remove(0);
        assert_eq!(record.media.quality, quality);
        assert_eq!(record.media.mime_type.as_deref(), Some("image/jpeg"));
        assert!(record.media.unavailable_reason.is_none());
        assert_eq!(fs::read(record.path.unwrap()).unwrap(), bytes);
        assert_eq!(fs::read(saved).unwrap(), bytes);
        let queried = db
            .message_page("a", "one", 10, None, None, None)
            .unwrap()
            .messages
            .remove(0);
        assert_eq!(queried.media[0].quality, quality);
        assert_eq!(queried.media[0].locator, source.locator);
    }
    let original = db.media("a", "one", None).unwrap().remove(0);
    source.locator = "new-source-mapping-after-original-saved".into();
    m.media[0] = source.clone();
    db.commit_page(
        &c,
        &ReadMode::History,
        Some("3"),
        &page(vec![m], "3", false),
        false,
    )
    .unwrap();
    let refreshed = db.media("a", "one", None).unwrap().remove(0);
    assert_eq!(refreshed.path, original.path);
    assert_eq!(refreshed.media, original.media);
    assert_eq!(refreshed.source, source);
    assert!(refreshed.error.is_none());
    assert_eq!(
        db.message("a", "one", "1").unwrap().media[0].locator,
        source.locator
    );
}

#[test]
fn wxgf_container_and_derivative_survive_restart_failure_and_upgrade() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    prepare(&mut db, &c);
    let mut m = message(&c, 1, Direction::Incoming);
    m.kind = MessageKind::Image;
    let reference = MediaRef {
        id: "image".into(),
        locator: "selected".into(),
        quality: MediaQuality::Unverified,
        mime_type: None,
        unavailable_reason: None,
    };
    m.media.push(reference.clone());
    db.commit_page(
        &c,
        &ReadMode::History,
        None,
        &page(vec![m], "1", false),
        false,
    )
    .unwrap();
    let raw = MediaContainer {
        bytes: b"wxgf-synthetic-container".to_vec(),
        format: "wxgf".into(),
        width: Some(2),
        height: Some(1),
        frames: Some(1),
        decoder_sha256: Some("a".repeat(64)),
        decode_error: None,
        readable_is_derivative: true,
    };
    let png = |w, h| {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(w, h).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    };
    let derivative = MediaData {
        bytes: png(2, 1),
        mime_type: "image/png".into(),
        quality: MediaQuality::Unverified,
        container: Some(raw.clone()),
    };
    let path = db.save_media(&c, "1", &reference, &derivative).unwrap();
    drop(db);
    let db = t.db();
    let acquired = db.media("a", "one", Some("1")).unwrap().remove(0);
    let saved = acquired.container.unwrap();
    assert!(saved.readable_is_derivative);
    assert_eq!(fs::read(&saved.path).unwrap(), raw.bytes);
    assert_eq!(acquired.path.as_ref(), Some(&path));
    let mut smaller = derivative.clone();
    smaller.bytes = png(1, 1);
    smaller.container.as_mut().unwrap().bytes = b"wxgf-smaller-variant".to_vec();
    assert_eq!(db.save_media(&c, "1", &reference, &smaller).unwrap(), path);
    assert_eq!(db.media("a", "one", Some("1")).unwrap()[0].container.as_ref().unwrap().sha256, saved.sha256);
    let failure = Diagnostic::new("SOURCE_WXGF_TIMEOUT", "source", "wxgf", "timeout", "retry");
    let mut failed_raw = raw.clone();
    failed_raw.decode_error = Some(failure);
    failed_raw.readable_is_derivative = false;
    let fallback = MediaData {
        bytes: b"thumbnail".to_vec(),
        mime_type: "image/jpeg".into(),
        quality: MediaQuality::Thumbnail,
        container: Some(failed_raw.clone()),
    };
    db.retry_media("a", "one", Some("1")).unwrap();
    assert_eq!(db.save_media(&c, "1", &reference, &fallback).unwrap(), path);
    let acquired = db.media("a", "one", Some("1")).unwrap().remove(0);
    assert_eq!(acquired.media.quality, MediaQuality::Unverified);
    assert!(acquired.container.as_ref().unwrap().readable_is_derivative);
    assert_eq!(
        acquired.container.unwrap().decode_error.unwrap().code,
        "SOURCE_WXGF_TIMEOUT"
    );
    let failed = MediaData {
        bytes: vec![],
        mime_type: String::new(),
        quality: MediaQuality::Missing,
        container: Some(failed_raw),
    };
    let e = db.save_media(&c, "1", &reference, &failed).unwrap_err();
    assert_eq!(e.code, "SOURCE_WXGF_TIMEOUT");
    db.media_error(&c, "1", "image", &e).unwrap();
    assert_eq!(
        db.media("a", "one", Some("1")).unwrap()[0].path.as_ref(),
        Some(&path)
    );
    // Repair the container content through the same content-addressed path.
    fs::write(&saved.path, b"corrupt").unwrap();
    db.save_media(&c, "1", &reference, &derivative).unwrap();
    assert_eq!(fs::read(&saved.path).unwrap(), raw.bytes);
    let original = MediaData {
        bytes: b"original".to_vec(),
        mime_type: "image/png".into(),
        quality: MediaQuality::Original,
        container: None,
    };
    db.save_media(&c, "1", &reference, &original).unwrap();
    let acquired = db.media("a", "one", Some("1")).unwrap().remove(0);
    assert_eq!(acquired.media.quality, MediaQuality::Original);
    assert!(!acquired.container.unwrap().readable_is_derivative);
    assert!(db.pending_media("a", "one", 1).unwrap().is_empty());
    assert!(db.jobs(10).unwrap().is_empty());
}

#[test]
fn legacy_unsaved_media_is_normalized_without_rebuilding_or_overwriting_source_evidence() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    prepare(&mut db, &c);
    let mut m = message(&c, 1, Direction::Incoming);
    m.kind = MessageKind::Image;
    m.media.push(MediaRef {
        id: "image".into(),
        locator: "legacy-mapped-v2".into(),
        quality: MediaQuality::Unverified,
        mime_type: Some("image/png".into()),
        unavailable_reason: None,
    });
    db.commit_page(
        &c,
        &ReadMode::History,
        None,
        &page(
            vec![m.clone(), message(&c, 2, Direction::Incoming)],
            "2",
            false,
        ),
        false,
    )
    .unwrap();
    // Reproduce the existing on-disk shape, including a terminal key failure.
    db.conn.execute("UPDATE media SET json=source_json,path=NULL,error='SOURCE_MEDIA_KEY_REQUIRED',attempts=1,next_attempt=-1", []).unwrap();
    drop(db);
    let db = t.db();
    let record = db.media("a", "one", None).unwrap().remove(0);
    assert_eq!(record.source, m.media[0]);
    assert_eq!(record.media.quality, MediaQuality::Missing);
    assert_eq!(
        record.media.unavailable_reason.as_deref(),
        Some("SOURCE_MEDIA_KEY_REQUIRED")
    );
    let current = db.message("a", "one", "1").unwrap();
    assert_eq!(current.media[0].quality, MediaQuality::Missing);
    assert_eq!(current.media[0].locator, m.media[0].locator);
    assert_eq!(db.messages("a", "one", 10, None, None).unwrap()[0], current);
    assert_eq!(
        db.context_before("a", "one", "2", 10).unwrap(),
        vec![current]
    );
    // Exercise offline CLI consumers against only this synthetic directory. Source
    // settings are deliberately absent; neither command may initialize real WeChat.
    for command in ["images", "query"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_wechat-cli"))
            .args([
                "--data-dir",
                t.0.to_str().unwrap(),
                command,
                "--account",
                "a",
                "--chat",
                "one",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let media = if command == "images" {
            assert!(value[0]["path"].is_null());
            assert_eq!(value[0]["error"], "SOURCE_MEDIA_KEY_REQUIRED");
            assert_eq!(value[0]["source"]["quality"], "unverified");
            &value[0]["media"]
        } else {
            &value["messages"][0]["media"][0]
        };
        assert_eq!(media["quality"], "missing");
        assert_eq!(media["unavailable_reason"], "SOURCE_MEDIA_KEY_REQUIRED");
    }
    db.retry_media("a", "one", None).unwrap();
    let pending = db.pending_media("a", "one", 1).unwrap().remove(0);
    assert_eq!(pending.media.quality, MediaQuality::Missing);
    assert_eq!(pending.source, m.media[0]);
    assert_eq!(pending.error.as_deref(), Some("SOURCE_MEDIA_KEY_REQUIRED"));
}

#[test]
fn exact_context_for_old_job_ignores_newer_thousand_and_other_chat() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    prepare(&mut db, &c);
    let start = Instant::now();
    db.commit_page(
        &c,
        &ReadMode::Incremental,
        None,
        &page(
            (1..=1200)
                .map(|i| message(&c, i, Direction::Incoming))
                .collect(),
            "1200",
            false,
        ),
        true,
    )
    .unwrap();
    let ctx = db.context_before("a", "one", "10", 3).unwrap();
    assert_eq!(
        ctx.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec!["7", "8", "9"]
    );
    assert_eq!(db.jobs(1000).unwrap().len(), 1000);
    assert_eq!(db.context_before("a", "other", "10", 3).unwrap().len(), 0);
    eprintln!(
        "continuous_1200_commit_and_exact_context_ms={}",
        start.elapsed().as_millis()
    );
}

#[test]
fn bounded_actor_rechecks_pause_identity_and_capabilities_before_send() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    prepare(&mut db, &c);
    let state = Arc::new(Mutex::new(MockState::default()));
    let a = AdapterClient::spawn(factory(state.clone()), t.0.clone()).unwrap();
    let r = SendRequest {
        operation_id: key(&["a", "one", "1"]),
        conversation: c.clone(),
        in_reply_to: "1".into(),
        text: "ack".into(),
    };
    db.set_control("paused").unwrap();
    assert_eq!(a.send(r.clone()).unwrap_err().code, "E_SEND_PAUSED");
    db.set_control("running").unwrap();
    let mut report = report();
    report.concurrent_use.support = Support::Unavailable;
    state.lock().unwrap().report = Some(report);
    assert_eq!(a.send(r.clone()).unwrap_err().code, "E_CAPABILITY_REQUIRED");
    state.lock().unwrap().report = None;
    let mut cfg = db.config("a", "one").unwrap();
    cfg.conversation.identity_verified = false;
    db.save_config(&cfg).unwrap();
    assert_eq!(a.send(r.clone()).unwrap_err().code, "E_TARGET_UNKNOWN");
    cfg.conversation.identity_verified = true;
    db.save_config(&cfg).unwrap();
    db.commit_page(
        &c,
        &ReadMode::Incremental,
        None,
        &page(vec![message(&c, 1, Direction::Incoming)], "1", false),
        true,
    )
    .unwrap();
    assert_eq!(a.send(r).unwrap().state, SendState::Confirmed);
    assert_eq!(state.lock().unwrap().sent.len(), 1);
}

#[test]
fn runtime_fetches_media_only_for_enabled_tasks_even_while_paused() {
    for mode in ["history", "scheduled", "realtime", "reply"] {
        let t = Temp::new();
        let mut db = t.db();
        let disabled = chat("a", "a-disabled");
        let enabled = chat("a", "z-enabled");
        db.save_conversations(&[disabled.clone(), enabled.clone()])
            .unwrap();
        db.save_config(&ConversationConfig::new(disabled.clone()))
            .unwrap();
        let mut cfg = ConversationConfig::new(enabled.clone());
        match mode {
            "history" => cfg.history_enabled = true,
            "scheduled" => cfg.schedule_seconds = Some(60),
            "realtime" => cfg.realtime = true,
            "reply" => cfg.auto_reply = true,
            _ => unreachable!(),
        }
        db.save_config(&cfg).unwrap();
        let image = |c: &Conversation, id| {
            let mut m = message(c, id, Direction::Incoming);
            m.kind = MessageKind::Image;
            m.media.push(MediaRef {
                id: format!("image-{id}"),
                locator: format!("synthetic-{id}"),
                quality: MediaQuality::Original,
                mime_type: Some("image/png".into()),
                unavailable_reason: None,
            });
            m
        };
        for c in [&disabled, &enabled] {
            db.commit_page(
                c,
                &ReadMode::Incremental,
                None,
                &page(vec![image(c, 1)], "seed", false),
                false,
            )
            .unwrap();
        }
        let disabled_media =
            serde_json::to_value(db.media("a", &disabled.id, None).unwrap()).unwrap();
        let disabled_config = db.config("a", &disabled.id).unwrap();
        let disabled_checkpoint =
            serde_json::to_value(db.checkpoint(&disabled, &ReadMode::Incremental).unwrap())
                .unwrap();
        let state = Arc::new(Mutex::new(MockState::default()));
        state.lock().unwrap().media_errors.insert(
            disabled.id.clone(),
            Diagnostic::new(
                "TEST_DISABLED_MEDIA_READ",
                "test",
                "media",
                "disabled target must never be called",
                "stop unexpected read",
            )
            .for_conversation(&disabled.id),
        );
        let root = t.0.clone();
        let recording = state.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = stop.clone();
        let handle = thread::spawn(move || {
            let mut db = Store::open(&root).unwrap();
            let adapter = AdapterClient::spawn(factory(recording), root).unwrap();
            runtime::run(&mut db, adapter, shutdown).unwrap();
        });
        wait_until(Duration::from_secs(3), || {
            db.media("a", &enabled.id, Some("1")).unwrap()[0]
                .path
                .is_some()
        });
        // Pause affects replies; enabled archival media must continue even when no
        // text read is due (including a completed history task or a long schedule).
        db.set_control("paused").unwrap();
        let history_cursor = db.checkpoint(&enabled, &ReadMode::History).unwrap().cursor;
        db.commit_page(
            &enabled,
            &ReadMode::History,
            history_cursor.as_deref(),
            &page(vec![image(&enabled, 2)], "paused-seed", false),
            false,
        )
        .unwrap();
        wait_until(Duration::from_secs(3), || {
            db.media("a", &enabled.id, Some("2")).unwrap()[0]
                .path
                .is_some()
        });
        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap();
        let recording = state.lock().unwrap();
        assert_eq!(
            recording.media_targets,
            vec![enabled.id.clone(), enabled.id.clone()],
            "{mode}"
        );
        assert!(!recording.read_targets.is_empty(), "{mode}");
        assert!(
            recording.read_targets.iter().all(|id| id == &enabled.id),
            "{mode}"
        );
        assert!(
            recording.sent.is_empty(),
            "baseline and archival media must not reply: {mode}"
        );
        assert_eq!(
            serde_json::to_value(db.media("a", &disabled.id, None).unwrap()).unwrap(),
            disabled_media,
            "{mode}"
        );
        assert_eq!(db.config("a", &disabled.id).unwrap(), disabled_config);
        assert_eq!(
            serde_json::to_value(db.checkpoint(&disabled, &ReadMode::Incremental).unwrap())
                .unwrap(),
            disabled_checkpoint
        );
        assert!(
            db.checkpoint(&disabled, &ReadMode::History)
                .unwrap()
                .cursor
                .is_none()
        );
        assert!(
            db.state(&format!("boundary:{}", key(&["a", &disabled.id])))
                .unwrap()
                .is_none()
        );
        assert!(
            db.diagnostics()
                .unwrap()
                .iter()
                .all(|d| d.code != "TEST_DISABLED_MEDIA_READ")
        );
        assert!(db.jobs(10).unwrap().is_empty());
    }
}

#[test]
fn runtime_continuous_incoming_pause_resume_and_unknown_delivery() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    prepare(&mut db, &c);
    drop(db);
    let state = Arc::new(Mutex::new(MockState {
        unknown: true,
        ..MockState::default()
    }));
    state.lock().unwrap().pages.insert(
        "one".into(),
        VecDeque::from([Ok(page(
            vec![message(&c, 1, Direction::Incoming)],
            "1",
            false,
        ))]),
    );
    let root = t.0.clone();
    let s = state.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let handle = thread::spawn(move || {
        let mut db = Store::open(&root).unwrap();
        let a = AdapterClient::spawn(factory(s), root).unwrap();
        runtime::run(&mut db, a, shutdown).unwrap();
    });
    wait_until(Duration::from_secs(3), || state.lock().unwrap().reads >= 1);
    let db = t.db();
    db.set_control("paused").unwrap();
    state
        .lock()
        .unwrap()
        .pages
        .get_mut("one")
        .unwrap()
        .push_back(Ok(page(
            vec![
                message(&c, 2, Direction::Incoming),
                message(&c, 3, Direction::Incoming),
                message(&c, 4, Direction::Outgoing),
                message(&c, 5, Direction::Unknown),
            ],
            "5",
            false,
        )));
    wait_until(Duration::from_secs(4), || db.jobs(10).unwrap().len() == 2);
    assert!(state.lock().unwrap().sent.is_empty());
    db.set_control("running").unwrap();
    wait_until(Duration::from_secs(4), || {
        db.jobs(10).unwrap().iter().all(|j| j.state == "unknown")
    });
    assert_eq!(
        state
            .lock()
            .unwrap()
            .sent
            .iter()
            .map(|r| r.in_reply_to.as_str())
            .collect::<Vec<_>>(),
        vec!["2", "3"]
    );
    db.set_control("stopping").unwrap();
    handle.join().unwrap();
    assert_eq!(db.control().unwrap(), "stopped");
    assert!(!runtime::is_running(&t.0).unwrap());
    db.recover_jobs().unwrap();
    assert!(db.next_job().unwrap().is_none());
}

#[test]
fn model_receives_actual_image_and_only_target_scoped_prior_context() {
    const CURRENT_IMAGE_XML: &str = r#"<msg><img aeskey="current-image-aes-secret" cdnmidimgurl="current-image-fileid-secret" md5="current-image-md5" /></msg>"#;
    const PRIOR_IMAGE_XML: &str = r#"<msg><img aeskey="prior-image-aes-secret" cdnmidimgurl="prior-image-fileid-secret" md5="prior-image-md5" /></msg>"#;
    const PRIOR_OTHER_XML: &str = r#"<msg><videomsg aeskey="prior-other-aes-secret" cdnvideourl="prior-other-fileid-secret" /></msg>"#;
    const REVISED_OTHER_XML: &str = r#"<msg><videomsg aeskey="revised-other-aes-secret" cdnvideourl="revised-other-fileid-secret" /></msg>"#;
    const NORMAL_TEXT: &str = "请解释 aeskey、cdnmidimgurl、cdnvideourl 和 fileid 这些普通文字；<img> 也可能是我输入的文本。";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let http = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut all = Vec::new();
        let mut buffer = [0u8; 4096];
        let mut expected = None;
        loop {
            let n = socket.read(&mut buffer).unwrap();
            assert!(n > 0);
            all.extend_from_slice(&buffer[..n]);
            if let Some(pos) = all.windows(4).position(|w| w == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&all[..pos]);
                let size = header
                    .lines()
                    .find_map(|l| {
                        l.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap();
                expected = Some((pos + 4, size));
            }
            if let Some((offset, size)) = expected {
                if all.len() >= offset + size {
                    let value: serde_json::Value =
                        serde_json::from_slice(&all[offset..offset + size]).unwrap();
                    assert!(value["tools"].is_null());
                    assert_eq!(value["model"], "vision-test-model");
                    let serialized = value.to_string();
                    assert!(!serialized.contains("other-secret"));
                    assert!(!serialized.contains("future-secret"));
                    for internal in [
                        "current-image-aes-secret",
                        "current-image-fileid-secret",
                        "prior-image-aes-secret",
                        "prior-image-fileid-secret",
                        "current-image-md5",
                        "prior-image-md5",
                        "prior-other-aes-secret",
                        "prior-other-fileid-secret",
                        "internal-image-locator",
                    ] {
                        assert!(
                            !serialized.contains(internal),
                            "transport metadata leaked: {internal}"
                        );
                    }
                    let messages = value["messages"].as_array().unwrap();
                    assert_eq!(messages.len(), 5);
                    assert_eq!(messages[1]["role"], "user");
                    assert_eq!(messages[1]["content"], NORMAL_TEXT);
                    assert_eq!(messages[2]["role"], "assistant");
                    let prior_image = messages[2]["content"].as_str().unwrap();
                    assert!(prior_image.contains("此前"));
                    assert!(prior_image.contains("未随本次请求附带"));
                    assert_eq!(messages[3]["role"], "user");
                    let prior_other = messages[3]["content"].as_str().unwrap();
                    assert!(prior_other.contains("此前"));
                    assert!(prior_other.contains("其他类型"));
                    assert!(prior_other.contains("尚未解析"));
                    assert_eq!(messages[4]["role"], "user");
                    assert_eq!(
                        messages[4]["content"][0]["text"],
                        "请理解这条图片消息并回复。"
                    );
                    assert_eq!(messages[4]["content"].as_array().unwrap().len(), 2);
                    assert_eq!(messages[4]["content"][1]["type"], "image_url");
                    assert!(serialized.contains("data:image/png;base64,YWN0dWFsLWltYWdlLWJ5dGVz"));
                    assert!(!serialized.contains("d3hnZi1zeW50aGV0aWMtY29udGFpbmVy"));
                    break;
                }
            }
        }
        let body = r#"{"choices":[{"message":{"content":"看到了图片"},"finish_reason":"stop"}]}"#;
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
        listener
    });
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    let mut cfg = prepare(&mut db, &c);
    let mut ordinary = message(&c, 1, Direction::Incoming);
    ordinary.text = Some(NORMAL_TEXT.into());
    let mut prior_image = message(&c, 2, Direction::Outgoing);
    prior_image.kind = MessageKind::Image;
    prior_image.text = Some(PRIOR_IMAGE_XML.into());
    prior_image.media.push(MediaRef {
        id: "prior-image".into(),
        locator: "prior-internal-image-locator".into(),
        quality: MediaQuality::Original,
        mime_type: None,
        unavailable_reason: None,
    });
    let mut prior_other = message(&c, 3, Direction::Incoming);
    prior_other.kind = MessageKind::Other;
    prior_other.text = Some(PRIOR_OTHER_XML.into());
    let mut m = message(&c, 4, Direction::Incoming);
    m.kind = MessageKind::Image;
    m.text = Some(CURRENT_IMAGE_XML.into());
    m.media.push(MediaRef {
        id: "image".into(),
        locator: "current-internal-image-locator".into(),
        quality: MediaQuality::Original,
        mime_type: None,
        unavailable_reason: None,
    });
    let mut future = message(&c, 5, Direction::Incoming);
    future.text = Some("future-secret".into());
    db.commit_page(
        &c,
        &ReadMode::Incremental,
        None,
        &page(
            vec![ordinary, prior_image, prior_other, m.clone(), future],
            "5",
            false,
        ),
        true,
    )
    .unwrap();
    let other = chat("a", "two");
    let mut other_m = message(&other, 1, Direction::Incoming);
    other_m.text = Some("other-secret".into());
    db.commit_page(
        &other,
        &ReadMode::History,
        None,
        &page(vec![other_m], "1", false),
        false,
    )
    .unwrap();
    db.save_media(
        &c,
        "4",
        &m.media[0],
        &MediaData {
            container: Some(MediaContainer {
                bytes: b"wxgf-synthetic-container".to_vec(), format: "wxgf".into(),
                width: Some(2), height: Some(1), frames: Some(1), decoder_sha256: Some("a".repeat(64)),
                decode_error: None, readable_is_derivative: true,
            }),
            bytes: b"actual-image-bytes".to_vec(),
            mime_type: "image/png".into(),
            quality: MediaQuality::Unverified,
        },
    )
    .unwrap();
    // A failed later upgrade must not make acquired, unverified pixels unavailable.
    db.media_error(
        &c,
        "4",
        "image",
        &Diagnostic::new(
            "SOURCE_MEDIA_KEY_REQUIRED",
            "synthetic",
            "media",
            "upgrade failed",
            "retry explicitly",
        ),
    )
    .unwrap();
    assert_eq!(
        db.message("a", "one", "4").unwrap().media[0].quality,
        MediaQuality::Unverified
    );
    // Existing harmless environment variable supplies local stub authentication. No unsafe global env mutation.
    let env_name = if std::env::var("USERNAME").is_ok() {
        "USERNAME"
    } else {
        "PATH"
    };
    cfg.reply = ReplyConfig::Model(ModelConfig {
        endpoint,
        model: "vision-test-model".into(),
        api_key_env: env_name.into(),
        vision: true,
        system_prompt: "test".into(),
        timeout_seconds: 5,
        context_messages: 10,
        max_reply_chars: 100,
    });
    let job = db
        .jobs(10)
        .unwrap()
        .into_iter()
        .find(|j| j.message_id == "4")
        .unwrap();
    assert_eq!(reply::generate(&db, &job, &cfg).unwrap(), "看到了图片");
    let listener = http.join().unwrap();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        db.message("a", "one", "4").unwrap().text.as_deref(),
        Some(CURRENT_IMAGE_XML)
    );
    assert_eq!(
        db.message("a", "one", "2").unwrap().text.as_deref(),
        Some(PRIOR_IMAGE_XML)
    );
    assert_eq!(
        db.message("a", "one", "3").unwrap().text.as_deref(),
        Some(PRIOR_OTHER_XML)
    );
    assert_eq!(
        db.message("a", "one", "1").unwrap().text.as_deref(),
        Some(NORMAL_TEXT)
    );
    // Re-reading can revise a queued message's kind. Reject its current kind
    // at generation time rather than relying on the original queue filter.
    m.kind = MessageKind::Other;
    m.text = Some(REVISED_OTHER_XML.into());
    db.commit_page(
        &c,
        &ReadMode::Incremental,
        Some("5"),
        &page(vec![m], "6", false),
        true,
    )
    .unwrap();
    assert_eq!(
        reply::generate(&db, &job, &cfg).unwrap_err().code,
        "E_REPLY_KIND"
    );
    assert!(matches!(
        listener.accept(),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));
    assert_eq!(
        db.message("a", "one", "4").unwrap().text.as_deref(),
        Some(REVISED_OTHER_XML)
    );
}

#[test]
fn missing_image_does_not_block_other_conversation_queue() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    let mut cfg = prepare(&mut db, &c);
    cfg.reply = ReplyConfig::Model(ModelConfig {
        endpoint: "https://example.invalid/v1/chat/completions".into(),
        model: "vision".into(),
        api_key_env: if std::env::var("USERNAME").is_ok() {
            "USERNAME"
        } else {
            "PATH"
        }
        .into(),
        vision: true,
        system_prompt: "test".into(),
        timeout_seconds: 1,
        context_messages: 0,
        max_reply_chars: 10,
    });
    db.save_config(&cfg).unwrap();
    let mut m = message(&c, 1, Direction::Incoming);
    m.kind = MessageKind::Image;
    m.media.push(MediaRef {
        id: "image".into(),
        locator: "source".into(),
        quality: MediaQuality::Original,
        mime_type: None,
        unavailable_reason: None,
    });
    db.commit_page(
        &c,
        &ReadMode::Incremental,
        None,
        &page(vec![m], "1", false),
        true,
    )
    .unwrap();
    let other = chat("a", "two");
    prepare(&mut db, &other);
    db.commit_page(
        &other,
        &ReadMode::Incremental,
        None,
        &page(vec![message(&other, 1, Direction::Incoming)], "1", false),
        true,
    )
    .unwrap();
    assert_eq!(db.ready_job().unwrap().unwrap().conversation_id, "two");
    let d = Diagnostic::new(
        "E_MISSING",
        "mock",
        "media",
        "not available",
        "inspect source",
    );
    db.media_error(&c, "1", "image", &d).unwrap();
    let job = db.ready_job().unwrap().unwrap();
    assert_eq!(job.conversation_id, "one");
    assert_eq!(
        reply::generate(&db, &job, &cfg).unwrap_err().code,
        "E_IMAGE_MISSING"
    );
    cfg.reply = ReplyConfig::Template {
        text: "template remains usable".into(),
    };
    assert_eq!(
        reply::generate(&db, &job, &cfg).unwrap(),
        "template remains usable"
    );
}

#[test]
fn single_instance_and_deterministic_job_id() {
    let t = Temp::new();
    let lock = runtime::InstanceLock::acquire(&t.0).unwrap();
    assert!(runtime::is_running(&t.0).unwrap());
    assert_eq!(
        runtime::InstanceLock::acquire(&t.0).err().unwrap().code,
        "E_INSTANCE_RUNNING"
    );
    drop(lock);
    assert!(!runtime::is_running(&t.0).unwrap());
    assert_ne!(key(&["ab", "c"]), key(&["a", "bc"]));
}

#[test]
fn cached_cli_list_reads_last_commit_during_a_write_transaction() {
    let t = Temp::new();
    let db = t.db();
    let c = chat("test", "filehelper");
    let insert = |name: &str| {
        let mut item = c.clone();
        item.display_name = name.into();
        db.conn.execute("INSERT OR REPLACE INTO conversations VALUES(?1,?2,?3,?4)",
            rusqlite::params![c.account_id,c.id,name,serde_json::to_string(&item).unwrap()]).unwrap();
    };
    insert("saved");
    db.conn.execute("INSERT INTO conversation_roster VALUES(?1,?2)", [&c.account_id,&c.id]).unwrap();
    db.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    insert("pending");
    let list = || {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_wechat-cli"))
            .arg("--data-dir").arg(&t.0).args(["list","--cached","--search","filehelper"])
            .output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    assert_eq!(list()[0]["conversation"]["display_name"], "saved");
    db.conn.execute_batch("COMMIT").unwrap();
    assert_eq!(list()[0]["conversation"]["display_name"], "pending");
}

#[test]
fn actual_cli_accepts_canonical_project_path_and_refuses_escape_without_wechat() {
    let t = Temp::new();
    let nested = t.0.join("not-created-yet").join("data");
    let executable = env!("CARGO_BIN_EXE_wechat-cli");
    let out = std::process::Command::new(executable)
        .args(["--data-dir", nested.to_str().unwrap(), "status"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let status: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["instance_running"], false);
    assert!(nested.join("wechat.sqlite3").exists());
    let outside = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_owned();
    let out = std::process::Command::new(executable)
        .args(["--data-dir", outside.to_str().unwrap(), "status"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("E_DATA_BOUNDARY"));
    let out = std::process::Command::new(executable)
        .args(["--data-dir", nested.to_str().unwrap(), "run"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("E_NO_TASKS"));
}

#[test]
fn stable_cursor_traverses_timestamp_ties_without_loss_and_rejects_other_scope() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    prepare(&mut db, &c);
    let messages = (1..=37)
        .map(|i| {
            let mut m = message(&c, i, Direction::Incoming);
            m.timestamp_ms = Some(123);
            m.sequence = None;
            m
        })
        .collect();
    db.commit_page(
        &c,
        &ReadMode::History,
        None,
        &page(messages, "37", false),
        false,
    )
    .unwrap();
    let first = db.message_page("a", "one", 4, None, None, None).unwrap();
    let cursor = first.next_cursor.clone().unwrap();
    assert_eq!(
        db.message_page("a", "two", 4, None, None, Some(&cursor))
            .unwrap_err()
            .code,
        "E_QUERY_CURSOR_SCOPE"
    );
    let mut seen = first.messages.into_iter().map(|m| m.id).collect::<Vec<_>>();
    let mut cursor = Some(cursor);
    while let Some(next) = cursor {
        let p = db
            .message_page("a", "one", 4, None, None, Some(&next))
            .unwrap();
        seen.extend(p.messages.into_iter().map(|m| m.id));
        cursor = p.next_cursor;
    }
    assert_eq!(seen.len(), 37);
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 37);
    let context = db.context_before("a", "one", "20", 3).unwrap();
    assert_eq!(
        context.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec!["17", "18", "19"]
    );
}

#[test]
fn date_range_keeps_inclusive_start_and_scopes_cursor() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    prepare(&mut db, &c);
    let messages = [None, Some(99), Some(100), Some(100), Some(101)]
        .into_iter()
        .enumerate()
        .map(|(i, timestamp)| {
            let mut m = message(&c, i as i64 + 1, Direction::Incoming);
            m.timestamp_ms = timestamp;
            m.sequence = None;
            m
        })
        .collect();
    db.commit_page(
        &c,
        &ReadMode::History,
        None,
        &page(messages, "5", false),
        false,
    )
    .unwrap();

    let first = db
        .message_page_in_range("a", "one", 1, (Some(100), Some(101)), None, None)
        .unwrap();
    let cursor = first.next_cursor.as_deref().unwrap();
    let second = db
        .message_page_in_range("a", "one", 1, (Some(100), Some(101)), None, Some(cursor))
        .unwrap();
    assert_eq!(first.messages[0].id, "4");
    assert_eq!(second.messages[0].id, "3");
    assert!(second.next_cursor.is_none());
    assert_eq!(
        db.message_page_in_range("a", "one", 1, (Some(99), None), None, Some(cursor))
            .unwrap_err()
            .code,
        "E_QUERY_CURSOR_SCOPE"
    );
    assert_eq!(
        db.message_page_in_range("a", "one", 1, (Some(101), Some(101)), None, None)
            .unwrap_err()
            .code,
        "E_QUERY_RANGE"
    );
}

#[test]
fn scoped_selection_uses_only_this_batch_across_pages_and_rejects_partial_results() {
    use serde_json::{Value, json};
    use std::process::{Command, Stdio};

    let t = Temp::new();
    let mut db = t.db();
    let mut other_account = chat("b", "one");
    let mut other_chat = chat("a", "two");
    let current = chat("a", "one");
    other_account.display_name = current.display_name.clone();
    other_chat.display_name = current.display_name.clone();
    for c in [&current, &other_chat, &other_account] {
        db.save_conversations(std::slice::from_ref(c)).unwrap();
        let count = if c == &current { 1002 } else { 2 };
        let messages = (1..=count)
            .map(|i| {
                let mut m = message(c, i, Direction::Incoming);
                m.timestamp_ms = Some(123);
                m.sequence = None;
                m.text = Some(if c == &current { "同文" } else { "other-scope" }.into());
                m
            })
            .collect();
        db.commit_page(
            c,
            &ReadMode::History,
            None,
            &page(messages, "end", false),
            false,
        )
        .unwrap();
    }
    let latest = db.message_page("a", "one", 1000, None, None, None).unwrap();
    let older = db
        .message_page("a", "one", 1000, None, None, latest.next_cursor.as_deref())
        .unwrap();
    assert_eq!(older.messages.len(), 2);
    assert_eq!(latest.messages.len(), 1000);

    let query = |account: &str, chat: &str, selection: &Value| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_wechat-cli"))
            .arg("--data-dir")
            .arg(&t.0)
            .args([
                "query", "--account", account, "--chat", chat, "--selection-stdin",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(child.stdin.take().unwrap(), selection).unwrap();
        child.wait_with_output().unwrap()
    };
    let scoped = |ids: Value| json!({"account_id":"a", "conversation_id":"one", "message_ids":ids});
    let expect_ids = |input: Value, expected: &[&str]| {
        let output = query("a", "one", &input);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["selection_mode"], "message_ids");
        assert!(result["next_cursor"].is_null());
        let selected = result["selected_message_ids"].as_array().unwrap();
        assert_eq!(selected.len(), expected.len());
        let mut ids: Vec<_> = selected.iter().map(|id| id.as_str().unwrap()).collect();
        let mut expected_ids = expected.to_vec();
        ids.sort_unstable();
        expected_ids.sort_unstable();
        assert_eq!(ids, expected_ids);
        let messages = result["messages"].as_array().unwrap();
        assert_eq!(messages.len(), expected.len());
        for (msg, &id) in messages.iter().zip(expected) {
            assert_eq!(msg["id"], id);
            assert_eq!(msg["account_id"], "a");
            assert_eq!(msg["conversation_id"], "one");
            assert_eq!(msg["text"], "同文");
        }
    };
    let reject = |account: &str, chat: &str, input: Value| {
        let output = query(account, chat, &input);
        assert!(!output.status.success() && output.stdout.is_empty(), "{input}");
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["code"], "E_MESSAGE_SELECTION");
    };

    // A/C then B/D. Equal counts, timestamps and text, reversed click order.
    let last_two = latest.messages.last_chunk::<2>().unwrap();
    for (early, late) in older.messages.iter().zip(last_two) {
        expect_ids(scoped(json!([late.id, early.id])), &[&early.id, &late.id]);
    }
    let all: Vec<_> = older
        .messages
        .iter()
        .chain(&latest.messages)
        .map(|m| m.id.as_str())
        .collect();
    expect_ids(scoped(json!(all)), &all);
    reject("a", "one", scoped(json!([])));
    reject("a", "two", scoped(json!(["1"])));
    reject("b", "one", scoped(json!(["1"])));
    reject("a", "one", scoped(json!(["1", "absent"])));
    reject("a", "one", scoped(json!(["1", "1"])));
    let mut mismatched = scoped(json!(["1"]));
    mismatched["selected_count"] = json!(2);
    reject("a", "one", mismatched);
    reject(
        "a",
        "one",
        json!({"account_id":"a", "conversation_id":"one", "msg_id":"1"}),
    );
    expect_ids(scoped(json!(["2"])), &["2"]);
    // Only the original unscoped array treats repeated archive IDs as a set.
    expect_ids(json!(["1", "1"]), &["1"]);

    // The table key alone cannot vouch for a conflicting conversation or message.
    db.conn.execute(
        "UPDATE messages SET json=json_set(json,'$.id','2')
         WHERE account='a' AND conversation='one' AND id='1002'",
        [],
    )
    .unwrap();
    reject("a", "one", scoped(json!(["1", "1002"])));
    expect_ids(scoped(json!(["1", "1001"])), &["1", "1001"]);
    db.conn.execute(
        "UPDATE conversations SET json=json_set(json,'$.id','two') WHERE account='a' AND id='one'",
        [],
    )
    .unwrap();
    reject("a", "one", scoped(json!(["1"])));
    let mut unverified = current;
    unverified.identity_verified = false;
    db.save_conversations(&[unverified]).unwrap();
    reject("a", "one", scoped(json!(["1"])));
}

#[test]
fn background_media_single_slot_includes_results_waiting_for_persistence() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    media_config(&mut db, &c, 2, true);
    let state = Arc::new(Mutex::new(MockState::default()));
    let adapter = AdapterClient::spawn(factory(state.clone()), t.0.clone()).unwrap();
    let report = adapter.report().unwrap();
    let refs = db.media("a", "one", None).unwrap();
    let task = adapter
        .try_media(&report, c.clone(), refs[0].source.clone())
        .unwrap()
        .unwrap();
    let mut result = None;
    wait_until(Duration::from_secs(3), || {
        result = task.try_result().unwrap();
        result.is_some()
    });
    assert!(
        adapter
            .try_media(&report, c.clone(), refs[1].source.clone())
            .unwrap()
            .is_none()
    );
    assert_eq!(
        adapter
            .media(c.clone(), refs[1].source.clone())
            .unwrap_err()
            .code,
        "E_MEDIA_BUSY"
    );
    db.save_media(
        &c,
        &refs[0].message_id,
        &refs[0].source,
        &result.unwrap().unwrap(),
    )
    .unwrap();
    drop(task);
    let mut next = None;
    wait_until(Duration::from_secs(3), || {
        next = adapter
            .try_media(&report, c.clone(), refs[1].source.clone())
            .unwrap();
        next.is_some()
    });
    let next = next.unwrap();
    wait_until(Duration::from_secs(3), || {
        next.try_result().unwrap().is_some()
    });
    assert_eq!(state.lock().unwrap().media_calls, 2);
}

#[test]
fn background_media_stop_cancels_without_spending_attempts_and_restart_recovers() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    media_config(&mut db, &c, 1, true);
    let before = serde_json::to_value(db.media("a", "one", None).unwrap()).unwrap();
    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let (_release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
    let state = Arc::new(Mutex::new(MockState {
        media_gate: Some((entered_tx, release_rx)),
        ..MockState::default()
    }));
    let running = RunningRuntime::start(&t, state.clone());
    entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(runtime::is_running(&t.0).unwrap());
    let start = Instant::now();
    db.set_control("stopping").unwrap();
    wait_until(Duration::from_secs(2), || {
        running.join.as_ref().unwrap().is_finished()
    });
    running.finish();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "cooperative stop waited for the unreleased 5-second gate"
    );
    assert_eq!(db.control().unwrap(), "stopped");
    assert!(!runtime::is_running(&t.0).unwrap());
    assert_eq!(
        serde_json::to_value(db.media("a", "one", None).unwrap()).unwrap(),
        before
    );
    assert!(
        !db.diagnostics()
            .unwrap()
            .iter()
            .any(|d| d.code == "E_MEDIA_CANCELLED")
    );
    let running = RunningRuntime::start(&t, state.clone());
    wait_until(Duration::from_secs(3), || {
        db.media("a", "one", None).unwrap()[0].path.is_some()
    });
    running.finish();
    assert_eq!(db.media("a", "one", None).unwrap()[0].attempts, 1);
    assert_eq!(state.lock().unwrap().media_calls, 2);
}

#[test]
fn background_media_round_robin_is_fair_and_failures_do_not_block_text_or_disabled_targets() {
    let t = Temp::new();
    let mut db = t.db();
    let a = chat("a", "a-backlog");
    let b = chat("a", "b-text");
    let disabled = chat("a", "c-disabled");
    media_config(&mut db, &a, 6, true);
    media_config(&mut db, &b, 2, true);
    media_config(&mut db, &disabled, 1, false);
    let untouched = serde_json::to_value(db.media("a", &disabled.id, None).unwrap()).unwrap();
    let state = Arc::new(Mutex::new(MockState::default()));
    state.lock().unwrap().media_errors.insert(
        a.id.clone(),
        Diagnostic::new(
            "TEST_MEDIA_FAILURE",
            "test",
            "media",
            "synthetic failure",
            "explicit retry",
        ),
    );
    let running = RunningRuntime::start(&t, state.clone());
    wait_until(Duration::from_secs(3), || {
        state.lock().unwrap().media_targets.len() >= 4
    });
    state
        .lock()
        .unwrap()
        .pages
        .entry(b.id.clone())
        .or_default()
        .push_back(Ok(page(
            vec![message(&b, 100, Direction::Incoming)],
            "text-100",
            false,
        )));
    wait_until(Duration::from_secs(3), || {
        db.message("a", &b.id, "100").is_ok()
    });
    running.finish();
    let recording = state.lock().unwrap();
    assert_eq!(
        &recording.media_targets[..4],
        &[a.id.clone(), b.id.clone(), a.id.clone(), b.id.clone()]
    );
    assert!(recording.media_targets.iter().all(|id| id != &disabled.id));
    assert!(recording.read_targets.iter().all(|id| id != &disabled.id));
    assert!(recording.sent.is_empty());
    assert_eq!(
        serde_json::to_value(db.media("a", &disabled.id, None).unwrap()).unwrap(),
        untouched
    );
    assert_eq!(
        db.media("a", &a.id, Some("1")).unwrap()[0].error.as_deref(),
        Some("TEST_MEDIA_FAILURE")
    );
    assert!(
        db.media("a", &b.id, None)
            .unwrap()
            .iter()
            .all(|m| m.path.is_some())
    );
}

#[test]
fn background_media_unavailable_creation_failure_or_exit_keeps_text_and_pending_work() {
    for failure in 0..4 {
        let t = Temp::new();
        let mut db = t.db();
        let c = chat("a", "one");
        media_config(&mut db, &c, 1, true);
        let before = serde_json::to_value(db.media("a", "one", None).unwrap()).unwrap();
        let state = Arc::new(Mutex::new(MockState {
            background_media_unavailable: failure == 0,
            media_create_panics: failure == 1,
            media_fetch_panics: failure == 2,
            ..MockState::default()
        }));
        if failure == 3 {
            state.lock().unwrap().media_errors.insert(
                c.id.clone(),
                Diagnostic::new(
                    "E_MEDIA_WORKER",
                    "test",
                    "media",
                    "worker reported failure",
                    "restart explicitly",
                ),
            );
        }
        let running = RunningRuntime::start(&t, state.clone());
        let code = if failure == 0 {
            "E_BACKGROUND_MEDIA_UNAVAILABLE"
        } else {
            "E_MEDIA_WORKER"
        };
        wait_until(Duration::from_secs(3), || {
            db.diagnostics().unwrap().iter().any(|d| d.code == code)
        });
        state
            .lock()
            .unwrap()
            .pages
            .entry(c.id.clone())
            .or_default()
            .push_back(Ok(page(
                vec![message(&c, 100, Direction::Incoming)],
                "text-100",
                false,
            )));
        wait_until(Duration::from_secs(3), || {
            db.message("a", "one", "100").is_ok()
        });
        running.finish();
        assert_eq!(
            serde_json::to_value(db.media("a", "one", None).unwrap()).unwrap(),
            before
        );
        assert_eq!(state.lock().unwrap().media_calls, usize::from(failure >= 2));
        if failure == 0 {
            // Explicit synchronous entry retains original-thread compatibility for None.
            let adapter = AdapterClient::spawn(factory(state.clone()), t.0.clone()).unwrap();
            runtime::collect_media(&db, &adapter, &c, 1).unwrap();
            assert!(db.media("a", "one", None).unwrap()[0].path.is_some());
        } else {
            let adapter = AdapterClient::spawn(factory(state.clone()), t.0.clone()).unwrap();
            assert_eq!(
                runtime::collect_media(&db, &adapter, &c, 1)
                    .unwrap_err()
                    .code,
                "E_MEDIA_WORKER"
            );
            assert_eq!(
                serde_json::to_value(db.media("a", "one", None).unwrap()).unwrap(),
                before
            );
        }
    }
}

#[test]
fn background_media_discards_stale_success_and_error_without_losing_saved_quality() {
    for old_failure in [false, true] {
        let t = Temp::new();
        let mut db = t.db();
        let c = chat("a", "one");
        media_config(&mut db, &c, 1, true);
        let reference = image_message(&c, 1).media.remove(0);
        let prior = db
            .save_media(
                &c,
                "1",
                &reference,
                &MediaData {
                    container: None,
                    bytes: b"prior-thumbnail".to_vec(),
                    mime_type: "image/png".into(),
                    quality: MediaQuality::Thumbnail,
                },
            )
            .unwrap();
        db.retry_media("a", "one", None).unwrap();
        let (entered_old_tx, entered_old_rx) = std::sync::mpsc::sync_channel(1);
        let (release_old_tx, release_old_rx) = std::sync::mpsc::sync_channel(1);
        let state = Arc::new(Mutex::new(MockState {
            media_gate: Some((entered_old_tx, release_old_rx)),
            ..MockState::default()
        }));
        if old_failure {
            state.lock().unwrap().media_errors.insert(
                c.id.clone(),
                Diagnostic::new(
                    "TEST_OLD_SOURCE_FAILURE",
                    "test",
                    "media",
                    "old reference failed",
                    "read current reference",
                ),
            );
        }
        let running = RunningRuntime::start(&t, state.clone());
        entered_old_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let (entered_new_tx, entered_new_rx) = std::sync::mpsc::sync_channel(1);
        let (release_new_tx, release_new_rx) = std::sync::mpsc::sync_channel(1);
        let mut updated = image_message(&c, 1);
        updated.media[0].locator = "revised-locator".into();
        updated.media[0].mime_type = Some("image/jpeg".into());
        {
            let mut recording = state.lock().unwrap();
            recording.media_errors.clear();
            recording.media_gate = Some((entered_new_tx, release_new_rx));
            recording
                .pages
                .entry(c.id.clone())
                .or_default()
                .push_back(Ok(page(vec![updated.clone()], "revised-source", false)));
        }
        wait_until(Duration::from_secs(3), || {
            db.media("a", "one", None).unwrap()[0].source == updated.media[0]
        });
        release_old_tx.send(()).unwrap();
        entered_new_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let pending = db.media("a", "one", None).unwrap().remove(0);
        assert_eq!(pending.source, updated.media[0]);
        assert_eq!(pending.path.as_ref(), Some(&prior));
        assert_eq!(pending.media.quality, MediaQuality::Thumbnail);
        assert_eq!(pending.attempts, 0);
        assert!(pending.error.is_none());
        release_new_tx.send(()).unwrap();
        wait_until(Duration::from_secs(3), || {
            db.media("a", "one", None).unwrap()[0].media.quality == MediaQuality::Original
        });
        running.finish();
        assert_eq!(
            db.media("a", "one", None).unwrap()[0].source,
            updated.media[0]
        );
        assert_eq!(db.media("a", "one", None).unwrap()[0].attempts, 1);
        assert_eq!(std::fs::read(&prior).unwrap(), b"prior-thumbnail");
        assert!(
            !db.diagnostics()
                .unwrap()
                .iter()
                .any(|d| d.code == "TEST_OLD_SOURCE_FAILURE")
        );
    }
}

#[test]
fn slow_media_does_not_stop_other_conversation_text_collection() {
    let t = Temp::new();
    let mut db = t.db();
    let media_chat = chat("a", "a-media");
    let text_chat = chat("a", "z-text");
    db.save_conversations(&[media_chat.clone(), text_chat.clone()])
        .unwrap();
    for c in [&media_chat, &text_chat] {
        let mut cfg = ConversationConfig::new(c.clone());
        cfg.realtime = true;
        db.save_config(&cfg).unwrap();
    }
    let mut image = message(&media_chat, 1, Direction::Incoming);
    image.kind = MessageKind::Image;
    image.media.push(MediaRef {
        id: "slow-image".into(),
        locator: "synthetic-bounded-gate".into(),
        quality: MediaQuality::Original,
        mime_type: Some("image/png".into()),
        unavailable_reason: None,
    });
    db.commit_page(
        &media_chat,
        &ReadMode::History,
        None,
        &page(vec![image], "seed", false),
        false,
    )
    .unwrap();
    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
    let state = Arc::new(Mutex::new(MockState {
        media_gate: Some((entered_tx, release_rx)),
        ..MockState::default()
    }));
    let recording = state.clone();
    let root = t.0.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let handle = thread::spawn(move || -> Result<()> {
        let mut db = Store::open(&root)?;
        let adapter = AdapterClient::spawn(factory(recording), root)?;
        runtime::run(&mut db, adapter, shutdown)
    });
    // No acceptance assertion runs until the gate has been released and run joined.
    // Result errors also flow through cleanup; the fixture itself has a bounded wait.
    let observation = (|| -> Result<bool> {
        entered_rx
            .recv_timeout(Duration::from_secs(3))
            .map_err(|_| {
                Diagnostic::new(
                    "TEST_MEDIA_NOT_ENTERED",
                    "test",
                    "observe",
                    "media call did not enter gate",
                    "inspect fixture",
                )
            })?;
        state
            .lock()
            .unwrap()
            .pages
            .entry(text_chat.id.clone())
            .or_default()
            .push_back(Ok(page(
                vec![message(&text_chat, 2, Direction::Incoming)],
                "new-text",
                false,
            )));
        // Realtime polling is due within one second after the initial baseline;
        // allow another second of margin, while the media gate remains closed.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && db.message("a", &text_chat.id, "2").is_err() {
            thread::sleep(Duration::from_millis(20));
        }
        let saved = db.message("a", &text_chat.id, "2").is_ok();
        db.set_control("stopping")?;
        Ok(saved)
    })();
    let finished_before_release = handle.is_finished();
    stop.store(true, Ordering::SeqCst);
    let _ = release_tx.try_send(());
    let outcome = handle.join();
    outcome
        .expect("runtime thread panicked")
        .expect("runtime failed");
    assert_eq!(db.control().unwrap(), "stopped");
    assert!(state.lock().unwrap().sent.is_empty());
    assert!(
        observation.expect("failed to observe the blocked media call"),
        "other conversation's text was not saved while media was blocked; run finished before release: {finished_before_release}"
    );
}

#[test]
fn slow_model_does_not_stop_runtime_from_collecting_following_messages() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    let (accepted_tx, accepted_rx) = std::sync::mpsc::sync_channel(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
    let http = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut buf = [0u8; 65536];
        let _ = socket.read(&mut buf).unwrap();
        accepted_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(6)).unwrap();
        let body = r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}"#;
        let _ = write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
    });
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    let mut cfg = prepare(&mut db, &c);
    cfg.reply = ReplyConfig::Model(ModelConfig {
        endpoint,
        model: "test-model".into(),
        api_key_env: if std::env::var("USERNAME").is_ok() {
            "USERNAME".into()
        } else {
            "PATH".into()
        },
        vision: false,
        system_prompt: "test".into(),
        timeout_seconds: 5,
        context_messages: 0,
        max_reply_chars: 100,
    });
    db.save_config(&cfg).unwrap();
    drop(db);
    let state = Arc::new(Mutex::new(MockState::default()));
    state.lock().unwrap().pages.insert(
        "one".into(),
        VecDeque::from([Ok(page(vec![], "baseline", false))]),
    );
    let root = t.0.clone();
    let s = state.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let handle = thread::spawn(move || {
        let mut db = Store::open(&root).unwrap();
        let a = AdapterClient::spawn(factory(s), root).unwrap();
        runtime::run(&mut db, a, shutdown).unwrap();
    });
    wait_until(Duration::from_secs(3), || state.lock().unwrap().reads >= 1);
    state
        .lock()
        .unwrap()
        .pages
        .get_mut("one")
        .unwrap()
        .push_back(Ok(page(
            vec![message(&c, 1, Direction::Incoming)],
            "1",
            false,
        )));
    accepted_rx.recv_timeout(Duration::from_secs(4)).unwrap();
    state
        .lock()
        .unwrap()
        .pages
        .get_mut("one")
        .unwrap()
        .push_back(Ok(page(
            vec![
                message(&c, 2, Direction::Incoming),
                message(&c, 3, Direction::Incoming),
            ],
            "3",
            false,
        )));
    let db = t.db();
    wait_until(Duration::from_secs(3), || {
        db.message("a", "one", "3").is_ok()
    });
    assert!(state.lock().unwrap().sent.is_empty());
    release_tx.send(()).unwrap();
    http.join().unwrap();
    wait_until(Duration::from_secs(3), || {
        !state.lock().unwrap().sent.is_empty()
    });
    db.set_control("stopping").unwrap();
    handle.join().unwrap();
}

#[test]
fn transient_read_retries_saved_cursor_while_other_conversation_keeps_working() {
    let t = Temp::new();
    let mut db = t.db();
    let c = chat("a", "one");
    prepare(&mut db, &c);
    let other = chat("a", "two");
    prepare(&mut db, &other);
    drop(db);
    let state = Arc::new(Mutex::new(MockState::default()));
    let transient = Diagnostic {
        retryable: true,
        ..Diagnostic::new(
            "E_TRANSIENT",
            "mock",
            "read",
            "temporary",
            "retry saved cursor",
        )
    };
    state.lock().unwrap().pages.insert(
        "one".into(),
        VecDeque::from([
            Ok(page(vec![], "base", false)),
            Err(transient),
            Ok(page(vec![message(&c, 1, Direction::Incoming)], "1", false)),
        ]),
    );
    state.lock().unwrap().pages.insert(
        "two".into(),
        VecDeque::from([
            Ok(page(vec![], "base", false)),
            Ok(page(
                vec![message(&other, 1, Direction::Incoming)],
                "1",
                false,
            )),
        ]),
    );
    let root = t.0.clone();
    let s = state.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let shutdown = stop.clone();
    let handle = thread::spawn(move || {
        let mut db = Store::open(&root).unwrap();
        let a = AdapterClient::spawn(factory(s), root).unwrap();
        runtime::run(&mut db, a, shutdown).unwrap();
    });
    let db = t.db();
    wait_until(Duration::from_secs(6), || {
        let jobs = db.jobs(10).unwrap();
        jobs.len() == 2 && jobs.iter().all(|j| j.state == "confirmed")
    });
    assert!(
        db.diagnostics()
            .unwrap()
            .iter()
            .any(|d| d.code == "E_TRANSIENT")
    );
    db.set_control("stopping").unwrap();
    handle.join().unwrap();
    assert_eq!(state.lock().unwrap().sent.len(), 2);
}
