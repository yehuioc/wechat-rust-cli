//! Synthetic SQLite + loopback HTTP only; no real model, account or adapter.
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use wechat_cli::{
    core::{
        config::{ConversationConfig, ModelConfig, ReplyConfig},
        reply,
        store::{Job, Store},
    },
    domain::*,
};

static COUNTER: AtomicUsize = AtomicUsize::new(0);
const TEST_KEY_ENV: &str = "CARGO_PKG_NAME";
const TEST_BEARER: &str = concat!("Bearer ", env!("CARGO_PKG_NAME"));
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .join(format!(
                "reply-deadline-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::SeqCst)
            ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    fn fixture(&self, endpoint: String, timeout_seconds: u64) -> (Store, Job, ConversationConfig) {
        // Cargo supplies fixed package metadata to the test process. Check the
        // actual entry point rather than borrowing host or credential values.
        assert!(
            std::env::var(TEST_KEY_ENV).is_ok_and(|value| value == env!("CARGO_PKG_NAME")),
            "run this integration test through cargo test with its package metadata"
        );
        let mut db = Store::open(&self.0).unwrap();
        let c = Conversation {
            account_id: "synthetic".into(),
            id: "test".into(),
            display_name: "synthetic".into(),
            kind: ConversationKind::Group,
            identity_verified: true,
        };
        db.save_conversations(&[c.clone()]).unwrap();
        let mut config = ConversationConfig::new(c.clone());
        config.auto_reply = true;
        config.realtime = true;
        config.reply = ReplyConfig::Model(ModelConfig {
            endpoint,
            model: "synthetic".into(),
            api_key_env: TEST_KEY_ENV.into(),
            vision: false,
            system_prompt: "synthetic".into(),
            timeout_seconds,
            context_messages: 0,
            max_reply_chars: 100,
        });
        db.save_config(&config).unwrap();
        db.commit_page(
            &c,
            &ReadMode::Incremental,
            None,
            &MessagePage {
                messages: vec![Message {
                    account_id: c.account_id.clone(),
                    conversation_id: c.id.clone(),
                    id: "1".into(),
                    sender_id: Some("peer".into()),
                    sender_name: None,
                    timestamp_ms: Some(1000),
                    sequence: Some(1),
                    direction: Direction::Incoming,
                    kind: MessageKind::Text,
                    text: Some("private-input-sentinel".into()),
                    media: vec![],
                }],
                backfill_ids: vec![],
                next_cursor: Some("1".into()),
                has_more: false,
                coverage: Coverage {
                    reached_start: true,
                    reached_end: true,
                    ..Coverage::default()
                },
                diagnostics: vec![],
            },
            true,
        )
        .unwrap();
        let job = db.jobs(1).unwrap().remove(0);
        (db, job, config)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let root =
            fs::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp")).unwrap();
        assert!(fs::canonicalize(&self.0).unwrap().starts_with(root));
        fs::remove_dir_all(&self.0).unwrap();
    }
}

enum Response {
    Normal,
    DelayedReply(mpsc::Receiver<()>),
    Body(Vec<u8>),
    Redirect,
    Trickle,
    Hold,
}
struct Server {
    endpoint: String,
    payload: mpsc::Receiver<Vec<u8>>,
    accepted: mpsc::Receiver<()>,
    disconnected: mpsc::Receiver<()>,
    stop: mpsc::Sender<()>,
    join: Option<thread::JoinHandle<()>>,
    connections: Arc<AtomicUsize>,
}
impl Server {
    fn start(response: Response) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let (stop, stopped) = mpsc::channel();
        let (notify, accepted) = mpsc::channel();
        let (record, payload) = mpsc::channel();
        let (closed, disconnected) = mpsc::channel();
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = connections.clone();
        let join = thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(5);
            let mut socket = loop {
                if stopped.try_recv().is_ok() || Instant::now() >= until {
                    return;
                }
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10))
                    }
                    Err(e) => panic!("loopback accept: {e}"),
                }
            };
            counted.fetch_add(1, Ordering::SeqCst);
            // Winsock can inherit the listener's nonblocking flag. A request
            // may arrive after accept or be split across several TCP reads.
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_millis(500)))
                .unwrap();
            let Some(request) = read_request(&mut socket) else {
                return;
            };
            let _ = record.send(request);
            let _ = notify.send(());
            let body = br#"{"choices":[{"message":{"content":"synthetic reply"},"finish_reason":"stop"}]}"#;
            match response {
                Response::DelayedReply(release) => {
                    release.recv_timeout(Duration::from_secs(3)).unwrap();
                    let body = br#"{"choices":[{"message":{"content":"{\"action\":\"reply\",\"text\":\"stale\"}"},"finish_reason":"stop"}]}"#;
                    let _ = write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(body);
                }
                Response::Body(body) => {
                    let _ = write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(&body);
                }
                Response::Redirect => {
                    let _ = socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: /redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
                Response::Normal => {
                    let _ = write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(body);
                }
                Response::Trickle => {
                    if write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len() + 12
                    )
                    .is_err()
                        || socket.write_all(body).is_err()
                    {
                        return;
                    }
                    for _ in 0..12 {
                        if !matches!(
                            stopped.recv_timeout(Duration::from_millis(200)),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        ) {
                            return;
                        }
                        if socket.write_all(b" ").is_err() {
                            return;
                        }
                    }
                }
                Response::Hold => {
                    let _ = socket.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{",
                    );
                    socket
                        .set_read_timeout(Some(Duration::from_millis(100)))
                        .unwrap();
                    let until = Instant::now() + Duration::from_secs(5);
                    let mut byte = [0];
                    while stopped.try_recv().is_err() && Instant::now() < until {
                        match socket.read(&mut byte) {
                            Ok(0) => {
                                let _ = closed.send(());
                                break;
                            }
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                                ) => {}
                            Err(_) => {
                                let _ = closed.send(());
                                break;
                            }
                            Ok(_) => {}
                        }
                    }
                }
            }
            while let Ok((_, _)) = listener.accept() {
                counted.fetch_add(1, Ordering::SeqCst);
            }
        });
        Self {
            endpoint,
            payload,
            accepted,
            disconnected,
            stop,
            join: Some(join),
            connections,
        }
    }
    fn finish(&mut self) {
        let _ = self.stop.send(());
        if let Some(join) = self.join.take() {
            join.join().unwrap();
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.finish();
    }
}
fn read_request(socket: &mut TcpStream) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        if Instant::now() >= until {
            return None;
        }
        let Ok(n) = socket.read(&mut buf) else {
            return None;
        };
        if n == 0 {
            return None;
        }
        bytes.extend_from_slice(&buf[..n]);
        if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..end]);
            let authorization = headers.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("authorization")
                    .then(|| value.trim())
            });
            assert!(
                authorization == Some(TEST_BEARER),
                "loopback request must use the fixed synthetic bearer value"
            );
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap();
            if bytes.len() >= end + 4 + length {
                return Some(bytes[end + 4..end + 4 + length].to_vec());
            }
        }
        assert!(bytes.len() < 64 * 1024);
    }
}

#[test]
fn model_deadline_includes_a_continuously_trickling_body() {
    let server = Server::start(Response::Trickle);
    let temp = Temp::new();
    let (db, job, config) = temp.fixture(server.endpoint.clone(), 1);
    let start = Instant::now();
    let result = reply::generate(&db, &job, &config);
    let elapsed = start.elapsed();
    eprintln!("slow trickle total elapsed: {elapsed:?}");
    assert!(
        result.is_err(),
        "total deadline was bypassed: elapsed={elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(1700),
        "total deadline returned late: {elapsed:?}"
    );
    let error = result.unwrap_err();
    assert_eq!(error.code, "E_MODEL_TIMEOUT");
    assert!(!error.to_string().contains("private-input-sentinel"));
}

#[test]
fn normal_model_reply_still_parses() {
    let server = Server::start(Response::Normal);
    let temp = Temp::new();
    let (db, job, mut config) = temp.fixture(server.endpoint.clone(), 1);
    assert_eq!(
        reply::generate(&db, &job, &config).unwrap(),
        "synthetic reply"
    );
    config.reply = ReplyConfig::Template {
        text: "synthetic template".into(),
    };
    assert_eq!(
        reply::generate(&db, &job, &config).unwrap(),
        "synthetic template"
    );
}

#[test]
fn contradictory_sender_identity_never_reaches_the_model() {
    let mut server = Server::start(Response::Normal);
    let temp = Temp::new();
    let (mut db, job, cfg) = temp.fixture(server.endpoint.clone(), 2);
    let c = &cfg.conversation;
    let mut updated = db.message(&c.account_id, &c.id, "1").unwrap();
    updated.sender_id = Some(c.account_id.clone());
    db.commit_page(
        c,
        &ReadMode::Incremental,
        Some("1"),
        &MessagePage {
            messages: vec![updated],
            backfill_ids: vec!["1".into()],
            next_cursor: Some("2".into()),
            has_more: false,
            coverage: Coverage::default(),
            diagnostics: vec![],
        },
        false,
    )
    .unwrap();
    assert_eq!(
        reply::generate(&db, &job, &cfg).unwrap_err().code,
        "E_REPLY_DIRECTION"
    );
    server.finish();
    assert_eq!(server.connections.load(Ordering::SeqCst), 0);
}

#[test]
fn worker_rejects_a_reply_if_the_trigger_becomes_an_outgoing_receipt_during_generation() {
    let (release, wait) = mpsc::channel();
    let server = Server::start(Response::DelayedReply(wait));
    let temp = Temp::new();
    let (mut db, job, mut cfg) = temp.fixture(server.endpoint.clone(), 5);
    let ReplyConfig::Model(model) = cfg.reply else {
        unreachable!()
    };
    cfg.reply = ReplyConfig::FullModel(model);
    db.save_config(&cfg).unwrap();
    let c = &cfg.conversation;
    let latest = db.config(&c.account_id, &c.id).unwrap();
    assert!(
        db.job_state(&job.operation_id, "pending", "blocked", None, None)
            .unwrap()
    );
    assert!(db.retry_job(&job.operation_id).unwrap());
    assert!(
        db.job_state(&job.operation_id, "pending", "generating", None, None)
            .unwrap()
    );
    db.begin_sender_session("run", db.control_revision().unwrap())
        .unwrap();
    let worker = reply::ReplyWorker::spawn(temp.0.clone()).unwrap();
    worker.input.send((job, latest)).unwrap();
    server
        .accepted
        .recv_timeout(Duration::from_secs(3))
        .unwrap();
    let mut updated = db.message(&c.account_id, &c.id, "1").unwrap();
    updated.direction = Direction::Outgoing;
    db.commit_page(
        c,
        &ReadMode::Incremental,
        Some("1"),
        &MessagePage {
            messages: vec![updated],
            backfill_ids: vec!["1".into()],
            next_cursor: Some("2".into()),
            has_more: false,
            coverage: Coverage::default(),
            diagnostics: vec![],
        },
        false,
    )
    .unwrap();
    release.send(()).unwrap();
    let prepared = worker.output.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(prepared.result.unwrap_err().code, "E_REPLY_TRIGGER_CHANGED");
}

#[test]
fn full_model_holds_if_an_available_earlier_image_cannot_be_reviewed() {
    use serde_json::json;
    for vision in [false, true] {
        let body = json!({"choices":[{"message":{"content":r#"{"action":"reply","text":"unsafe"}"#},"finish_reason":"stop"}]});
        let mut server = Server::start(Response::Body(body.to_string().into_bytes()));
        let temp = Temp::new();
        let (mut db, job, mut cfg) = temp.fixture(server.endpoint.clone(), 2);
        let ReplyConfig::Model(mut model) = cfg.reply else {
            unreachable!()
        };
        model.vision = vision;
        cfg.reply = ReplyConfig::FullModel(model);
        let c = &cfg.conversation;
        let mut old = db.message(&c.account_id, &c.id, "1").unwrap();
        old.id = "older".into();
        old.sequence = Some(0);
        old.kind = MessageKind::Image;
        old.text = Some("private transport fields".into());
        old.media.push(MediaRef {
            id: "photo".into(),
            locator: "local-only".into(),
            mime_type: None,
            quality: MediaQuality::Original,
            unavailable_reason: None,
        });
        db.commit_page(
            c,
            &ReadMode::History,
            None,
            &MessagePage {
                messages: vec![old.clone()],
                backfill_ids: vec![],
                next_cursor: Some("old".into()),
                has_more: false,
                coverage: Coverage::default(),
                diagnostics: vec![],
            },
            false,
        )
        .unwrap();
        let path = db
            .save_media(
                c,
                &old.id,
                &old.media[0],
                &MediaData {
                    bytes: b"original".to_vec(),
                    mime_type: "image/png".into(),
                    quality: MediaQuality::Original,
                    container: None,
                },
            )
            .unwrap();
        if vision {
            fs::write(path, b"substitution").unwrap();
        }
        let error = reply::generate(&db, &job, &cfg).unwrap_err();
        assert_eq!(
            error.code,
            if vision {
                "E_IMAGE_INTEGRITY"
            } else {
                "E_MODEL_VISION"
            }
        );
        server.finish();
        assert_eq!(server.connections.load(Ordering::SeqCst), 0);
    }
}

fn full_model_server(decision: serde_json::Value) -> Server {
    let body = serde_json::json!({"choices":[{
        "message":{"role":"assistant","content":decision.to_string()},"finish_reason":"stop"
    }]});
    Server::start(Response::Body(body.to_string().into_bytes()))
}

fn full_fixture(temp: &Temp, endpoint: String) -> (Store, Job, ConversationConfig) {
    let (db, job, mut cfg) = temp.fixture(endpoint, 5);
    let ReplyConfig::Model(mut model) = cfg.reply else {
        unreachable!()
    };
    model.vision = true;
    cfg.reply = ReplyConfig::FullModel(model);
    (db, job, cfg)
}

#[test]
fn live_delivery_permit_binds_the_exact_draft_and_cannot_be_reused() {
    let server = full_model_server(serde_json::json!({"action":"reply","text":"synthetic-reply"}));
    let temp = Temp::new();
    let (db, job, cfg) = full_fixture(&temp, server.endpoint.clone());
    db.save_config(&cfg).unwrap();
    let c = cfg.conversation;
    let cfg = db.config(&c.account_id, &c.id).unwrap();
    assert!(
        db.job_state(&job.operation_id, "pending", "blocked", None, None)
            .unwrap()
    );
    assert!(db.retry_job(&job.operation_id).unwrap());
    db.begin_sender_session("run", db.control_revision().unwrap())
        .unwrap();
    assert!(
        db.job_state(&job.operation_id, "pending", "generating", None, None)
            .unwrap()
    );
    let worker = reply::ReplyWorker::spawn(temp.0.clone()).unwrap();
    worker.input.send((job, cfg)).unwrap();
    let prepared = worker.output.recv_timeout(Duration::from_secs(3)).unwrap();
    let draft = prepared.result.unwrap();
    let mut request = SendRequest {
        operation_id: prepared.job.operation_id,
        in_reply_to: prepared.job.message_id,
        conversation: c,
        text: "different-body".into(),
    };
    assert!(
        db.job_state(
            &request.operation_id,
            "generating",
            "sending",
            Some(&draft),
            None
        )
        .unwrap()
    );
    assert!(reply::verify_delivery(&db, &request).is_err());
    request.text = draft;
    let permit = db.state("reply_delivery_permit").unwrap().unwrap();
    assert_eq!(permit.len(), 64);
    assert!(permit.bytes().all(|b| b.is_ascii_hexdigit()));
    reply::verify_delivery(&db, &request).unwrap();
    assert!(db.state("reply_delivery_permit").unwrap().is_none());
    assert_eq!(
        reply::verify_delivery(&db, &request).unwrap_err().code,
        "E_REPLY_NO_PERMIT"
    );
}

#[test]
fn stop_pause_authorization_or_new_message_interrupt_slow_full_model_http() {
    for change in ["stopping", "paused", "revoke_then_enable", "new_message"] {
        let server = Server::start(Response::Hold);
        let temp = Temp::new();
        let (mut db, job, mut cfg) = full_fixture(&temp, server.endpoint.clone());
        db.save_config(&cfg).unwrap();
        let c = cfg.conversation.clone();
        let latest = db.config(&c.account_id, &c.id).unwrap();
        assert!(
            db.job_state(&job.operation_id, "pending", "blocked", None, None)
                .unwrap()
        );
        assert!(db.retry_job(&job.operation_id).unwrap());
        let session = db
            .begin_sender_session("run", db.control_revision().unwrap())
            .unwrap();
        assert!(
            db.job_state(&job.operation_id, "pending", "generating", None, None)
                .unwrap()
        );
        let worker = reply::ReplyWorker::spawn(temp.0.clone()).unwrap();
        worker.input.send((job, latest)).unwrap();
        server
            .accepted
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        let expected = if change == "new_message" {
            let mut correction = db.message(&c.account_id, &c.id, "1").unwrap();
            correction.id = "2".into();
            correction.sequence = Some(2);
            correction.timestamp_ms = Some(2000);
            correction.text = Some("更正，原来的时间作废".into());
            db.commit_page(
                &c,
                &ReadMode::Incremental,
                Some("1"),
                &MessagePage {
                    messages: vec![correction],
                    backfill_ids: vec![],
                    next_cursor: Some("2".into()),
                    has_more: false,
                    coverage: Coverage::default(),
                    diagnostics: vec![],
                },
                true,
            )
            .unwrap();
            let jobs = db.jobs(2).unwrap();
            assert!(
                jobs.iter()
                    .any(|j| j.message_id == "2" && j.state == "pending")
            );
            "E_REPLY_TRIGGER_CHANGED"
        } else if change == "revoke_then_enable" {
            cfg.auto_reply = false;
            db.save_config(&cfg).unwrap();
            cfg.auto_reply = true;
            db.save_config(&cfg).unwrap();
            "E_REPLY_CONFIG_CHANGED"
        } else {
            db.request_control(change).unwrap();
            if change == "paused" {
                db.request_control("running").unwrap();
            }
            assert_eq!(db.jobs(1).unwrap()[0].state, "pending");
            "E_MODEL_CANCELLED"
        };
        let prepared = worker.output.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(prepared.result.unwrap_err().code, expected);
        server
            .disconnected
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        assert!(db.state("reply_delivery_permit").unwrap().is_none());
        drop(worker);
        db.end_sender_session(&session).unwrap();
    }
}

fn history(db: &mut Store, c: &Conversation, messages: Vec<Message>) {
    db.commit_page(
        c,
        &ReadMode::History,
        None,
        &MessagePage {
            messages,
            backfill_ids: vec![],
            next_cursor: Some("history".into()),
            has_more: false,
            coverage: Coverage {
                gaps: vec!["private-coverage-detail".into()],
                ..Coverage::default()
            },
            diagnostics: vec![],
        },
        false,
    )
    .unwrap();
}

fn png() -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(3, 2, image::Rgb([21, 99, 56]))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

#[test]
fn readable_nested_forward_and_quote_use_bound_pixels_without_transport_metadata() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use wechat_cli::core::config::{DatabaseSettings, SourceConfig};

    let server = full_model_server(json!({"action":"reply","text":"周三"}));
    let temp = Temp::new();
    let cache = temp.0.join("cache");
    fs::create_dir_all(&cache).unwrap();
    let storage = temp.0.join("storage");
    let db = Store::open(&temp.0).unwrap();
    db.save_source_config(&SourceConfig::Database(DatabaseSettings {
        db_storage_root: storage.clone(),
        cache_root: cache.clone(),
        expected_account_id: "synthetic".into(),
        max_file_bytes: 1024 * 1024,
        key_env: "SYNTHETIC_ONLY".into(),
        key_file: None,
        image_decoder: None,
    }))
    .unwrap();
    drop(db);
    let index = rusqlite::Connection::open(cache.join("source-index.sqlite")).unwrap();
    index
        .execute_batch(
            "
        CREATE TABLE binding(id TEXT);
        CREATE TABLE servers(talker TEXT,server TEXT,mid TEXT);
        CREATE TABLE records(talker TEXT,mid TEXT,alias TEXT,current_server TEXT);
        CREATE TABLE aliases(alias TEXT,mid TEXT);
        CREATE TABLE alias_servers(alias TEXT,server TEXT);
        INSERT INTO servers VALUES('test','126','db:old');
        INSERT INTO records VALUES('test','db:old','old','126');
        INSERT INTO aliases VALUES('old','db:old');
        INSERT INTO alias_servers VALUES('old','126');
    ",
        )
        .unwrap();
    let id = format!(
        "{:x}",
        Sha256::digest(format!("synthetic\0{}", storage.display()))
    );
    index
        .execute("INSERT INTO binding VALUES(?1)", [id])
        .unwrap();
    drop(index);

    let (mut db, job, cfg) = full_fixture(&temp, server.endpoint.clone());
    let c = &cfg.conversation;
    let mut old = db.message(&c.account_id, &c.id, "1").unwrap();
    old.kind = MessageKind::Image;
    old.id = "db:old".into();
    old.sequence = Some(-3);
    old.text = Some("private-image-xml".into());
    old.media = vec![MediaRef {
        id: "archived-image".into(),
        locator: "private-locator".into(),
        mime_type: None,
        quality: MediaQuality::Original,
        unavailable_reason: None,
    }];
    let mut quote = old.clone();
    quote.kind = MessageKind::Other;
    quote.id = "quoted".into();
    quote.sequence = Some(-2);
    quote.media.clear();
    quote.text = Some(concat!(
        "<msg><appmsg><type>57</type><title>改到周三</title><refermsg>",
        "<type>3</type><displayname>群友</displayname><svrid>126</svrid><createtime>1</createtime>",
        "<referdesc>已标注的截图</referdesc><content>private-quoted-xml</content>",
        "</refermsg></appmsg></msg>"
    ).into());
    let mut forwarded = old.clone();
    forwarded.id = "forwarded".into();
    forwarded.sequence = Some(-1);
    forwarded.kind = MessageKind::Other;
    forwarded.media[0].id = "forward-image".into();
    let bytes = png();
    let md5 = format!("{:x}", md5::Md5::digest(&bytes));
    forwarded.text = Some(format!(
        concat!(
            "<appmsg><type>19</type><recorditem><![CDATA[<recordinfo><datalist count='1'>",
            "<dataitem datatype='17'><recordinfo><datalist count='2'>",
            "<dataitem datatype='1'><sourcename>内层作者</sourcename><datadesc>最初周二</datadesc>",
            "<refermsgitem><type>1</type><displayname>另一位</displayname><content>原话</content></refermsgitem></dataitem>",
            "<dataitem datatype='2' dataid='forward-image'><fullmd5>{}</fullmd5><datasize>{}</datasize>",
            "<cdnurl>private-forward-url</cdnurl></dataitem></datalist></recordinfo></dataitem>",
            "</datalist></recordinfo>]]></recorditem></appmsg>"
        ),
        md5,
        bytes.len()
    ));
    history(&mut db, c, vec![old.clone(), quote, forwarded.clone()]);
    for msg in [&old, &forwarded] {
        db.save_media(
            c,
            &msg.id,
            &msg.media[0],
            &MediaData {
                bytes: bytes.clone(),
                mime_type: "image/png".into(),
                quality: MediaQuality::Original,
                container: None,
            },
        )
        .unwrap();
    }
    assert_eq!(reply::generate(&db, &job, &cfg).unwrap(), "周三");
    let payload = String::from_utf8(server.payload.recv().unwrap()).unwrap();
    let url = format!("data:image/png;base64,{}", STANDARD.encode(bytes));
    assert_eq!(
        payload.matches(&url).count(),
        3,
        "original, quote and inner forward"
    );
    for text in [
        "内层作者",
        "最初周二",
        "原话",
        "另一位",
        "已标注的截图",
        "改到周三",
        "/0/1",
        "quoted_image_id",
    ] {
        assert!(payload.contains(text), "missing {text}");
    }
    for hidden in [
        "private-locator",
        "private-image-xml",
        "private-quoted-xml",
        "private-forward-url",
        "private-coverage-detail",
        &md5,
    ] {
        assert!(!payload.contains(hidden));
    }
}

#[test]
fn blind_reply_cannot_ignore_missing_material_and_review_cannot_waive_it() {
    use serde_json::json;
    for (kind, body, decision) in [
        (
            MessageKind::Image,
            "",
            json!({"action":"reply","text":"unsafe"}),
        ),
        (
            MessageKind::Other,
            "<appmsg><type>57</type><refermsg><type>1</type><content>原话</content></refermsg></appmsg>",
            json!({"action":"reply","text":"unsafe"}),
        ),
        (
            MessageKind::Other,
            "<appmsg><type>57</type><title>按这个</title><refermsg><type>3</type><svrid>126</svrid></refermsg></appmsg>",
            json!({"action":"reply","text":"unsafe"}),
        ),
        (
            MessageKind::Other,
            "<appmsg><type>19</type><recordinfo><datalist count='2'><dataitem datatype='1'><datadesc>only one</datadesc></dataitem></datalist></recordinfo></appmsg>",
            json!({"action":"reply","text":"unsafe"}),
        ),
        (
            MessageKind::Other,
            "<appmsg><type>19</type><title>摘要</title></appmsg>",
            json!({"action":"review","ids":["old"]}),
        ),
        (
            MessageKind::Other,
            "<appmsg><type>6</type><title>附件.docx</title></appmsg>",
            json!({"action":"reply","text":"unsafe"}),
        ),
    ] {
        let server = full_model_server(decision);
        let temp = Temp::new();
        let (mut db, job, cfg) = full_fixture(&temp, server.endpoint.clone());
        let c = &cfg.conversation;
        let mut old = db.message(&c.account_id, &c.id, "1").unwrap();
        old.id = "old".into();
        old.kind = kind;
        old.sequence = Some(0);
        old.text = Some(body.into());
        history(&mut db, c, vec![old]);
        let error = reply::generate(&db, &job, &cfg).unwrap_err();
        assert_eq!(error.code, "E_REPLY_MATERIAL_MISSING");
        assert!(!error.to_string().contains("unsafe"));
        assert_eq!(server.connections.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn a_missing_photo_cannot_be_waived_to_introduce_a_new_number() {
    use serde_json::json;
    for text in ["会场在 A7", "场地编号 0438"] {
        let server = full_model_server(json!({
            "action":"reply","text":text,"gaps_irrelevant":true
        }));
        let temp = Temp::new();
        let (mut db, job, cfg) = full_fixture(&temp, server.endpoint.clone());
        let c = &cfg.conversation;
        let mut missing = db.message(&c.account_id, &c.id, "1").unwrap();
        missing.id = "old".into();
        missing.kind = MessageKind::Image;
        missing.sequence = Some(0);
        history(&mut db, c, vec![missing]);
        let error = reply::generate(&db, &job, &cfg).unwrap_err();
        assert_eq!(error.code, "E_IMAGE_UNCONFIRMED");
        assert!(!error.to_string().contains(text));
        assert_eq!(server.connections.load(Ordering::SeqCst), 1);
        assert!(db.state("reply_delivery_permit").unwrap().is_none());
    }
}

#[test]
fn old_blob_cannot_be_attached_after_a_locator_change_with_the_same_media_id() {
    use serde_json::json;
    let mut server = full_model_server(json!({"action":"reply","text":"unsafe"}));
    let temp = Temp::new();
    let (mut db, job, cfg) = full_fixture(&temp, server.endpoint.clone());
    let c = &cfg.conversation;
    let mut old = db.message(&c.account_id, &c.id, "1").unwrap();
    old.id = "old".into();
    old.kind = MessageKind::Image;
    old.sequence = Some(0);
    old.media.push(MediaRef {
        id: "same".into(),
        locator: "before".into(),
        quality: MediaQuality::Original,
        mime_type: None,
        unavailable_reason: None,
    });
    history(&mut db, c, vec![old.clone()]);
    db.save_media(
        c,
        &old.id,
        &old.media[0],
        &MediaData {
            bytes: png(),
            mime_type: "image/png".into(),
            quality: MediaQuality::Original,
            container: None,
        },
    )
    .unwrap();
    old.media[0].locator = "after".into();
    db.commit_page(
        c,
        &ReadMode::History,
        Some("history"),
        &MessagePage {
            messages: vec![old],
            backfill_ids: vec![],
            next_cursor: Some("new".into()),
            has_more: false,
            coverage: Coverage::default(),
            diagnostics: vec![],
        },
        false,
    )
    .unwrap();
    assert_eq!(
        reply::generate(&db, &job, &cfg).unwrap_err().code,
        "E_IMAGE_BINDING"
    );
    server.finish();
    assert_eq!(server.connections.load(Ordering::SeqCst), 0);
}

#[test]
fn incomplete_model_decision_is_never_a_sendable_reply() {
    use serde_json::json;
    let text = r#"{"action":"reply","text":"unsafe"}"#;
    for choice in [
        json!({"message":{"content":text}}),
        json!({"message":{"content":text,"refusal":"declined"},"finish_reason":"stop"}),
        json!({"message":{"content":text,"function_call":{"name":"tool"}},"finish_reason":"stop"}),
        json!({"message":{"content":text},"finish_reason":"length"}),
    ] {
        let body = json!({"choices":[choice]}).to_string().into_bytes();
        let server = Server::start(Response::Body(body));
        let temp = Temp::new();
        let (db, job, mut cfg) = temp.fixture(server.endpoint.clone(), 2);
        let ReplyConfig::Model(model) = cfg.reply else {
            unreachable!()
        };
        cfg.reply = ReplyConfig::FullModel(model);
        assert_eq!(
            reply::generate(&db, &job, &cfg).unwrap_err().code,
            "E_MODEL_INCOMPLETE"
        );
    }
}

#[test]
fn response_size_boundary_and_redirect_policy_are_preserved() {
    let mut body =
        br#"{"choices":[{"message":{"content":"synthetic reply"},"finish_reason":"stop"}]}"#
            .to_vec();
    body.resize(256 * 1024, b' ');
    for (response, expected) in [
        (Response::Body(body.clone()), Ok("synthetic reply")),
        (
            {
                body.push(b' ');
                Response::Body(body)
            },
            Err("E_MODEL_RESPONSE_LIMIT"),
        ),
        (Response::Redirect, Err("E_MODEL_HTTP")),
    ] {
        let server = Server::start(response);
        let temp = Temp::new();
        let (db, job, config) = temp.fixture(server.endpoint.clone(), 1);
        let result = reply::generate(&db, &job, &config).map_err(|e| e.code);
        assert_eq!(result.as_deref().map_err(String::as_str), expected);
    }
}

#[test]
fn worker_drop_cancels_inflight_http_and_never_starts_the_queued_job() {
    let mut server = Server::start(Response::Hold);
    let temp = Temp::new();
    let (_db, job, config) = temp.fixture(server.endpoint.clone(), 120);
    let worker = reply::ReplyWorker::spawn(temp.0.clone()).unwrap();
    worker.input.send((job.clone(), config.clone())).unwrap();
    server
        .accepted
        .recv_timeout(Duration::from_secs(3))
        .unwrap();
    worker.input.send((job, config)).unwrap();
    let start = Instant::now();
    drop(worker);
    eprintln!("in-flight worker drop elapsed: {:?}", start.elapsed());
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "worker waited for HTTP after drop"
    );
    server
        .disconnected
        .recv_timeout(Duration::from_secs(1))
        .expect("HTTP connection survived worker drop");
    server.finish();
    assert_eq!(server.connections.load(Ordering::SeqCst), 1);
}

#[test]
fn explicit_worker_cancel_prevents_new_http_work() {
    let mut server = Server::start(Response::Normal);
    let temp = Temp::new();
    let (_db, job, config) = temp.fixture(server.endpoint.clone(), 120);
    let worker = reply::ReplyWorker::spawn(temp.0.clone()).unwrap();
    worker.cancel();
    if worker.input.send((job, config)).is_ok() {
        match worker.output.recv_timeout(Duration::from_secs(1)) {
            Ok(prepared) => assert_eq!(prepared.result.unwrap_err().code, "E_MODEL_CANCELLED"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
            Err(e) => panic!("cancelled worker did not finish: {e}"),
        }
    }
    drop(worker);
    server.finish();
    assert_eq!(server.connections.load(Ordering::SeqCst), 0);
}

#[test]
fn dropping_idle_worker_does_not_wait_for_a_cloned_input_sender() {
    let temp = Temp::new();
    let worker = reply::ReplyWorker::spawn(temp.0.clone()).unwrap();
    let sender = worker.input.clone();
    let (release, released) = mpsc::channel();
    let holder = thread::spawn(move || {
        let _ = released.recv_timeout(Duration::from_secs(2));
        drop(sender);
    });
    let start = Instant::now();
    drop(worker);
    let elapsed = start.elapsed();
    let _ = release.send(());
    holder.join().unwrap();
    assert!(elapsed < Duration::from_secs(1));
}
