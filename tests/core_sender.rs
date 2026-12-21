use clap::Parser;
use std::{
    fs,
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
    adapter::{AdapterFactory, SendBackend, SendBackendFactory, SendGate, WeChatAdapter},
    core::{
        actor::AdapterClient,
        cli::{self, Cli, Command, SenderCommand, SenderTestOptions, Target},
        config::{ConversationConfig, DatabaseSettings, ReplyConfig, SourceConfig},
        runtime,
        sender::{self, SendReport, SendWorker, SenderStatus},
        store::{Store, encode},
    },
    domain::*,
};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .join(format!(
                "core-sender-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
        fs::create_dir_all(root.join("source/db_storage")).unwrap();
        Self(fs::canonicalize(root).unwrap())
    }
    fn db(&self) -> Store {
        Store::open(&self.0).unwrap()
    }
    fn setup(&self) -> SendBinding {
        let mut db = self.db();
        db.save_source_config(&SourceConfig::Database(DatabaseSettings {
            expected_account_id: "synthetic-account".into(),
            db_storage_root: self.0.join("source/db_storage"),
            key_env: "CORE_SENDER_SYNTHETIC_ONLY".into(),
            key_file: None,
            image_decoder: None,
            cache_root: self.0.join("cache"),
            max_file_bytes: u64::MAX,
        }))
        .unwrap();
        db.save_conversations(&[chat()]).unwrap();
        db.save_config(&ConversationConfig::new(chat())).unwrap();
        SendBinding {
            source: AuthenticatedSource {
                account_id: "synthetic-account".into(),
                db_storage_root: self.0.join("source/db_storage"),
                source_binding: "synthetic-authenticated-root".into(),
            },
            process: ProcessInstance {
                pid: 1234,
                creation_filetime: 5678,
            },
            native_talker: chat().id,
        }
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        assert!(self.0.starts_with(
            fs::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp")).unwrap()
        ));
        for _ in 0..30 {
            if !self.0.exists() || fs::remove_dir_all(&self.0).is_ok() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        if thread::panicking() {
            eprintln!("synthetic sender cleanup failed during unwind: {}", self.0.display());
        } else {
            panic!("synthetic sender files remain open: {}", self.0.display());
        }
    }
}
fn chat() -> Conversation {
    Conversation {
        account_id: "synthetic-account".into(),
        id: "synthetic-native-talker".into(),
        display_name: "same display name is not identity".into(),
        kind: ConversationKind::Friend,
        identity_verified: true,
    }
}
fn request(binding: &SendBinding) -> SendRequest {
    let text = "精确合成正文\r\nsecond line\n".to_string();
    SendRequest {
        operation_id: sender::test_operation(&chat(), &binding.process, &text),
        conversation: chat(),
        in_reply_to: String::new(),
        text,
    }
}
fn cap() -> Capability {
    Capability {
        support: Support::Supported,
        detail: "synthetic-only".into(),
    }
}

#[derive(Default)]
struct SourceFacts {
    owner: Option<thread::ThreadId>,
    prepare: usize,
    observe: usize,
    reads: usize,
    legacy_sends: usize,
    pages: std::collections::VecDeque<MessagePage>,
    model_deliveries: Option<Vec<SendRequest>>,
    hold_next_send: Option<Arc<Hold>>,
    correction_on_send: Option<(PathBuf, Message)>,
    observation_outcomes: std::collections::VecDeque<Result<SendObservation>>,
}
struct FakeSource {
    binding: AuthenticatedSource,
    facts: Arc<Mutex<SourceFacts>>,
    owner: thread::ThreadId,
    _not_send: Rc<()>,
    observation_wait: Option<Arc<Hold>>,
    wrong_token: bool,
}
impl FakeSource {
    fn check(&self) {
        assert_eq!(thread::current().id(), self.owner);
    }
}
impl WeChatAdapter for FakeSource {
    fn report(&mut self) -> Result<AdapterReport> {
        self.check();
        let pending = self.facts.lock().unwrap().correction_on_send.clone();
        if let Some((root, corrected)) = pending {
            let mut db = Store::open(&root)?;
            if db.jobs(20)?.iter().any(|job| job.message_id == corrected.id && job.state == "sending") {
                // This is the actor's last capability check, after generation
                // and the runtime's own approval. Preserve the same opaque ID.
                db.commit_page(&chat(), &ReadMode::History, None, &MessagePage {
                    messages: vec![corrected], backfill_ids: vec![], next_cursor: Some("revised".into()),
                    has_more: false, coverage: Coverage::default(), diagnostics: vec![],
                }, false)?;
                self.facts.lock().unwrap().correction_on_send = None;
            }
        }
        Ok(AdapterReport {
            adapter: "synthetic-source".into(),
            account_id: Some(self.binding.account_id.clone()),
            client_version: None,
            lists: cap(),
            full_history: cap(),
            incremental: cap(),
            images: cap(),
            send: if self.facts.lock().unwrap().model_deliveries.is_some() {
                cap()
            } else {
                Capability::unverified("no legacy sender")
            },
            minimized: cap(),
            concurrent_use: cap(),
            stable_identity: cap(),
            diagnostics: vec![],
        })
    }
    fn list_conversations(&mut self, _: Option<&str>, _: usize) -> Result<ConversationPage> {
        self.check();
        Ok(ConversationPage {
            conversations: vec![chat()],
            next_cursor: None,
            complete: true,
            diagnostics: vec![],
        })
    }
    fn read_messages(&mut self, _: &ReadRequest) -> Result<MessagePage> {
        self.check();
        let mut facts = self.facts.lock().unwrap();
        facts.reads += 1;
        if let Some(page) = facts.pages.pop_front() {
            return Ok(page);
        }
        Ok(MessagePage {
            messages: vec![],
            backfill_ids: vec![],
            next_cursor: Some("collection-cursor".into()),
            has_more: false,
            coverage: Coverage {
                reached_end: true,
                ..Coverage::default()
            },
            diagnostics: vec![],
        })
    }
    fn fetch_media(&mut self, _: &Conversation, _: &MediaRef) -> Result<MediaData> {
        panic!("sender test must not fetch media")
    }
    fn authenticated_source(&mut self) -> Result<AuthenticatedSource> {
        self.check();
        Ok(self.binding.clone())
    }
    fn prepare_send_observation(&mut self, c: &Conversation) -> Result<SendObservationToken> {
        self.check();
        self.facts.lock().unwrap().prepare += 1;
        let mut c = c.clone();
        if self.wrong_token {
            c.id = "other-native-chat".into();
        }
        Ok(SendObservationToken {
            conversation: c,
            opaque: "source-owned-unchanged-token".into(),
        })
    }
    fn observe_send(
        &mut self,
        token: &SendObservationToken,
        text: &str,
    ) -> Result<SendObservation> {
        self.check();
        assert_eq!(token.opaque, "source-owned-unchanged-token");
        assert_eq!(text, "精确合成正文\r\nsecond line\n");
        let override_result = {
            let mut facts = self.facts.lock().unwrap();
            facts.observe += 1;
            facts.observation_outcomes.pop_front()
        };
        if let Some(hold) = &self.observation_wait {
            hold.wait();
        }
        if let Some(result) = override_result { return result; }
        Ok(SendObservation {
            state: SendObservationState::UniqueObserved,
            source_message_ids: vec!["source-observed-id".into()],
            diagnostics: vec![],
        })
    }
    fn send(&mut self, request: &SendRequest) -> Result<SendResult> {
        self.check();
        let mut facts = self.facts.lock().unwrap();
        facts.legacy_sends += 1;
        facts.model_deliveries.as_mut().expect("must not use legacy source sender")
            .push(request.clone());
        let hold = facts.hold_next_send.take();
        drop(facts);
        if let Some(hold) = hold {
            hold.wait();
        }
        Ok(SendResult {
            operation_id: request.operation_id.clone(), state: SendState::Unknown,
            source_message_id: None, evidence: "synthetic unknown".into(), diagnostic: None,
        })
    }
}
fn source_factory(
    binding: AuthenticatedSource,
    facts: Arc<Mutex<SourceFacts>>,
    observation_wait: Option<Arc<Hold>>,
    wrong_token: bool,
) -> AdapterFactory {
    Box::new(move || {
        let owner = thread::current().id();
        facts.lock().unwrap().owner = Some(owner);
        Ok(Box::new(FakeSource {
            binding,
            facts,
            owner,
            _not_send: Rc::new(()),
            observation_wait,
            wrong_token,
        }))
    })
}

#[derive(Default)]
struct Hold {
    entered: AtomicBool,
    released: AtomicBool,
}
impl Hold {
    fn wait(&self) {
        self.entered.store(true, Ordering::SeqCst);
        let start = Instant::now();
        while !self.released.load(Ordering::SeqCst) {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "test hold was not released"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
    }
}
#[derive(Clone)]
enum Behavior {
    Normal,
    AcknowledgedClickUnresolved,
    PreflightRejected,
    PreflightTerminalUnconfirmed,
    HoldBeforeWrite(Arc<Hold>, UiQuiescence, GateRestoration),
    HoldDraft(Arc<Hold>),
    PanicAfterInvoke,
    GateUnconfirmed,
    SkipCheckpoints,
}
#[derive(Default)]
struct BackendFacts {
    created: Option<thread::ThreadId>,
    calls: usize,
    writes: usize,
    invokes: usize,
    exact_text: Option<String>,
    admitted_before_effect: bool,
    preflight_denied: bool,
}
struct FakeBackend {
    root: PathBuf,
    facts: Arc<Mutex<BackendFacts>>,
    behavior: Behavior,
    _not_send: Rc<()>,
}
impl SendBackend for FakeBackend {
    fn capability(&self) -> Capability {
        Capability::unverified("explicit synthetic test only")
    }
    fn send(
        &mut self,
        r: &SendRequest,
        b: &SendBinding,
        g: &mut dyn SendGate,
    ) -> SendAttemptOutcome {
        {
            let mut facts = self.facts.lock().unwrap();
            assert_eq!(facts.created, Some(thread::current().id()));
            facts.calls += 1;
            facts.exact_text = Some(r.text.clone());
        }
        assert_eq!(b.native_talker, r.conversation.id);
        if matches!(self.behavior, Behavior::SkipCheckpoints) {
            return outcome(
                r,
                SendState::Confirmed,
                SendPhase::InvokeReturned,
                UiQuiescence::Drained,
                GateRestoration::Restored,
                Some(true),
            );
        }
        if g.checkpoint(SendPhase::Preflight).is_err() {
            return outcome(
                r,
                SendState::Failed,
                SendPhase::Preflight,
                UiQuiescence::Untouched,
                GateRestoration::NotOpened,
                None,
            );
        }
        if matches!(self.behavior, Behavior::PreflightRejected) {
            let mut result = outcome(
                r,
                SendState::Failed,
                SendPhase::Preflight,
                UiQuiescence::Untouched,
                GateRestoration::Restored,
                None,
            );
            result.result.diagnostic = Some(Diagnostic::new(
                "WX_SEND_DRAFT_STRUCTURE_UNKNOWN",
                "synthetic_native",
                "preflight",
                "private-backend-message".repeat(500),
                "private-recovery",
            ));
            result.input_inspection = Some(synthetic_inspection());
            return result;
        }
        if let Err(diagnostic) = g.checkpoint(SendPhase::DraftWriteStarted) {
            if diagnostic.code == "E_SEND_PREFLIGHT_ONLY" {
                // Probe every later phase as well: none may be an alternate
                // route to write/invoke permission in preflight-only mode.
                for phase in [
                    SendPhase::DraftWritten,
                    SendPhase::InvokeStarted,
                    SendPhase::InvokeReturned,
                ] {
                    assert_eq!(
                        g.checkpoint(phase).unwrap_err().code,
                        "E_SEND_PREFLIGHT_ONLY"
                    );
                }
                let state = Store::open(&self.root)
                    .unwrap()
                    .sender_control_status()
                    .unwrap();
                assert_eq!(state.sender.phase, Some(SendPhase::Preflight));
                assert!(state.sender.preflight_only);
                assert!(state.sender.active_operation.is_some());
                self.facts.lock().unwrap().preflight_denied = true;
            }
            let mut result = outcome(
                r,
                SendState::Failed,
                SendPhase::Preflight,
                UiQuiescence::Untouched,
                if matches!(self.behavior, Behavior::GateUnconfirmed) {
                    GateRestoration::Unconfirmed
                } else {
                    GateRestoration::Restored
                },
                None,
            );
            result.result.diagnostic = Some(diagnostic);
            if matches!(self.behavior, Behavior::PreflightTerminalUnconfirmed) {
                result.result.state = SendState::Unknown;
                result.ui_quiescence = UiQuiescence::Unresolved;
                result.result.diagnostic = Some(Diagnostic::new(
                    "WX_SEND_UI_TERMINAL_UNCONFIRMED",
                    "synthetic_native",
                    "preflight",
                    "synthetic cancellation without terminal UI evidence",
                    "synthetic-only",
                ));
            }
            return result;
        }
        if let Behavior::HoldBeforeWrite(hold, ui, gate) = &self.behavior {
            hold.wait();
            assert!(g.cancelled());
            return outcome(
                r, SendState::Failed, SendPhase::DraftWriteStarted, *ui, *gate, None,
            );
        }
        self.facts.lock().unwrap().writes += 1;
        let state = Store::open(&self.root)
            .unwrap()
            .sender_control_status()
            .unwrap();
        self.facts.lock().unwrap().admitted_before_effect = state.sender.phase
            == Some(SendPhase::DraftWriteStarted)
            && state.sender.active_operation.as_deref() == Some(&r.operation_id)
            && !state.manual_ready;
        if g.checkpoint(SendPhase::DraftWritten).is_err() {
            return outcome(
                r,
                SendState::Failed,
                SendPhase::DraftWritten,
                UiQuiescence::Drained,
                GateRestoration::Restored,
                Some(true),
            );
        }
        if let Behavior::HoldDraft(hold) = &self.behavior {
            hold.wait();
        }
        if g.checkpoint(SendPhase::InvokeStarted).is_err() {
            return outcome(
                r,
                SendState::Failed,
                SendPhase::DraftWritten,
                UiQuiescence::Drained,
                GateRestoration::Restored,
                Some(true),
            );
        }
        self.facts.lock().unwrap().invokes += 1;
        if matches!(self.behavior, Behavior::PanicAfterInvoke) {
            panic!("synthetic native worker failure");
        }
        let _ = g.checkpoint(SendPhase::InvokeReturned);
        if matches!(self.behavior, Behavior::AcknowledgedClickUnresolved) {
            let mut result = outcome(
                r,
                SendState::Unknown,
                SendPhase::InvokeReturned,
                UiQuiescence::Unresolved,
                GateRestoration::Restored,
                Some(true),
            );
            result.submission_method = Some(SubmissionMethod::AcknowledgedClickMinimized);
            return result;
        }
        outcome(
            r,
            SendState::Confirmed,
            SendPhase::InvokeReturned,
            UiQuiescence::Drained,
            if matches!(self.behavior, Behavior::GateUnconfirmed) {
                GateRestoration::Unconfirmed
            } else {
                GateRestoration::Restored
            },
            Some(true),
        )
    }
}
fn outcome(
    r: &SendRequest,
    state: SendState,
    phase: SendPhase,
    ui_quiescence: UiQuiescence,
    gate_restoration: GateRestoration,
    input_empty: Option<bool>,
) -> SendAttemptOutcome {
    SendAttemptOutcome {
        submission_method: Some(SubmissionMethod::Invoke),
        result: SendResult {
            operation_id: r.operation_id.clone(),
            state,
            source_message_id: None,
            evidence: format!("private-backend-evidence {}", r.text),
            diagnostic: None,
        },
        phase,
        ui_quiescence,
        gate_restoration,
        input_empty,
        input_inspection: None,
    }
}
fn synthetic_inspection() -> InputInspection {
    serde_json::from_value(serde_json::json!({
        "value_empty":"yes", "object_replacement":"no", "input_anchor":"yes",
        "text_range_degenerate":"error", "text_range_reports_objects":"unknown",
        "scope":"truncated", "scope_unverified":true, "quote_banner":"unknown",
        "input_tree":{
            "nodes":[{
                "parent":null, "depth":0, "control_type":50004, "class":"validator_text_edit",
                "qt":"yes", "viewport_id":"no_match", "role":"input",
                "is_control":"yes", "is_content":"yes", "has_children":"truncated",
                "value_pattern":"yes", "text_pattern":"error", "text2_pattern":"unknown",
                "legacy_pattern":"no"
            }],
            "stop":"time_limit", "property_errors":1
        },
        "composer_tree":null, "byte_truncated":false
    })).unwrap()
}
fn backend_factory(
    root: PathBuf,
    facts: Arc<Mutex<BackendFacts>>,
    behavior: Behavior,
) -> SendBackendFactory {
    Box::new(move || {
        facts.lock().unwrap().created = Some(thread::current().id());
        Ok(Box::new(FakeBackend {
            root,
            facts,
            behavior,
            _not_send: Rc::new(()),
        }))
    })
}
fn wait(mut condition: impl FnMut() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }
}
fn result(worker: &mut SendWorker) -> SendReport {
    let start = Instant::now();
    loop {
        if let Some(report) = worker.try_result().unwrap() {
            return report;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }
}
fn start(
    t: &Temp,
    binding: &SendBinding,
    behavior: Behavior,
    observe: Option<Arc<Hold>>,
) -> (
    String,
    SendWorker,
    AdapterClient,
    Arc<Mutex<SourceFacts>>,
    Arc<Mutex<BackendFacts>>,
) {
    let db = t.db();
    let session = db
        .begin_sender_session("sender_test", db.control_revision().unwrap())
        .unwrap();
    let facts = Arc::new(Mutex::new(SourceFacts::default()));
    let backend = Arc::new(Mutex::new(BackendFacts::default()));
    let source = AdapterClient::spawn(
        source_factory(binding.source.clone(), facts.clone(), observe, false),
        t.0.clone(),
    )
    .unwrap();
    let worker = SendWorker::spawn_test(
        t.0.clone(),
        source.clone(),
        backend_factory(t.0.clone(), backend.clone(), behavior),
        session.clone(),
        request(binding),
        binding.clone(),
    )
    .unwrap();
    (session, worker, source, facts, backend)
}

fn test_cli(t: &Temp) -> Cli {
    let body = t.0.join("body.txt");
    fs::write(&body, "精确合成正文\r\nsecond line\n").unwrap();
    Cli {
        data_dir: t.0.clone(),
        command: Command::Sender {
            command: SenderCommand::Test(SenderTestOptions {
                target: Target {
                    account: chat().account_id,
                    chat: chat().id,
                },
                pid: 1234,
                creation_filetime: 5678,
                text_file: body,
                allow_accessibility_gate: true,
                dedicated_window: true,
                preflight_only: false,
                action: Default::default(),
                retry_preflight: false,
            }),
        },
    }
}

fn preflight_cli(t: &Temp) -> Cli {
    let mut cli = test_cli(t);
    let Command::Sender {
        command: SenderCommand::Test(options),
    } = &mut cli.command
    else {
        unreachable!()
    };
    options.preflight_only = true;
    cli
}

#[test]
fn source_write_race_rechecks_only_original_observation_and_has_a_fixed_stop() {
    for (failure_count, code, retryable, expected_reads, observed) in [
        (2, "SOURCE_CHANGED", true, 3, true),
        (4, "SOURCE_CHANGED", true, 3, false),
        (1, "SOURCE_CHANGED", false, 1, false),
        (1, "SOURCE_AUTHENTICATION", true, 1, false),
    ] {
        let t = Temp::new();
        let binding = t.setup();
        let facts = Arc::new(Mutex::new(SourceFacts::default()));
        for n in 0..failure_count {
            let mut d = Diagnostic::new(code, "database_source", "capture",
                "private-observation".repeat(500), "private-recovery").for_conversation("private-id");
            d.retryable = retryable;
            facts.lock().unwrap().observation_outcomes.push_back(if n % 2 == 0 {
                Ok(SendObservation { state: SendObservationState::Unverifiable, source_message_ids: vec![], diagnostics: vec![d] })
            } else { Err(d) });
        }
        let native = Arc::new(Mutex::new(BackendFacts::default()));
        let factory = source_factory(binding.source.clone(), facts.clone(), None, false);
        cli::execute_with_sender(test_cli(&t), Box::new(|| panic!("no UI source")),
            Box::new(move |_| factory()), backend_factory(t.0.clone(), native.clone(), Behavior::Normal)).unwrap();
        let report = t.db().sender_report(&request(&binding).operation_id).unwrap().unwrap();
        assert_eq!(report.observation.state, if observed {SendObservationState::UniqueObserved} else {SendObservationState::Unverifiable});
        assert_eq!(report.outcome.result.state, SendState::Unknown);
        if !observed {
            assert_eq!(report.observation.diagnostics[0].code, code);
        }
        let saved = encode(&report).unwrap();
        assert!(!saved.contains("private-") && !saved.contains("精确合成正文"));
        let facts = facts.lock().unwrap();
        assert_eq!((facts.prepare, facts.observe, facts.reads, facts.legacy_sends), (1, expected_reads, 0, 0));
        assert_eq!(native.lock().unwrap().calls, 1);
    }
}

#[test]
fn delayed_outgoing_row_is_observed_without_a_resend_or_ui_handoff() {
    for (first, diagnostic, repeats, expected_reads, expected_observation) in [
        (SendObservationState::NotObserved, "SOURCE_OBSERVATION_NOT_CAUSAL", 1, 2, SendObservationState::UniqueObserved),
        (SendObservationState::NotObserved, "SOURCE_OBSERVATION_NOT_CAUSAL", 3, 3, SendObservationState::NotObserved),
        (SendObservationState::NotObserved, "SOURCE_AUTHENTICATION", 1, 1, SendObservationState::NotObserved),
        (SendObservationState::Ambiguous, "SOURCE_OBSERVATION_NOT_CAUSAL", 1, 1, SendObservationState::Ambiguous),
    ] {
        let t = Temp::new();
        let binding = t.setup();
        let source = Arc::new(Mutex::new(SourceFacts::default()));
        for _ in 0..repeats {
            source.lock().unwrap().observation_outcomes.push_back(Ok(SendObservation {
                state: first.clone(),
                source_message_ids: if first == SendObservationState::Ambiguous {
                    vec!["first-source-id".into(), "second-source-id".into()]
                } else {
                    vec![]
                },
                diagnostics: vec![Diagnostic::new(diagnostic, "database_source", "observe", "synthetic", "read only")],
            }));
        }
        let native = Arc::new(Mutex::new(BackendFacts::default()));
        let factory = source_factory(binding.source.clone(), source.clone(), None, false);
        cli::execute_with_sender(
            test_cli(&t),
            Box::new(|| panic!("no UI source")),
            Box::new(move |_| factory()),
            backend_factory(t.0.clone(), native.clone(), Behavior::AcknowledgedClickUnresolved),
        ).unwrap();
        let db = t.db();
        let report = db.sender_report(&request(&binding).operation_id).unwrap().unwrap();
        assert_eq!(report.observation.state, expected_observation);
        assert_eq!(report.outcome.result.state, SendState::Unknown);
        assert_eq!(report.outcome.ui_quiescence, UiQuiescence::Unresolved);
        assert!(!db.sender_control_status().unwrap().manual_ready);
        let native = native.lock().unwrap();
        assert_eq!((native.calls, native.writes, native.invokes), (1, 1, 1));
        let source = source.lock().unwrap();
        assert_eq!((source.prepare, source.observe, source.legacy_sends), (1, expected_reads, 0));
    }
}

#[test]
fn cancellation_after_source_race_prevents_another_read_without_resending() {
    let t = Temp::new();
    let binding = t.setup();
    let db = t.db();
    let session = db.begin_sender_session("sender_test", db.control_revision().unwrap()).unwrap();
    let hold = Arc::new(Hold::default());
    let facts = Arc::new(Mutex::new(SourceFacts::default()));
    let mut d = Diagnostic::new("SOURCE_CHANGED", "database_source", "capture", "synthetic", "read only");
    d.retryable = true;
    facts.lock().unwrap().observation_outcomes.push_back(Err(d));
    let source = AdapterClient::spawn(source_factory(binding.source.clone(), facts.clone(), Some(hold.clone()), false), t.0.clone()).unwrap();
    let native = Arc::new(Mutex::new(BackendFacts::default()));
    let mut worker = SendWorker::spawn_test(t.0.clone(), source.clone(),
        backend_factory(t.0.clone(), native.clone(), Behavior::Normal), session.clone(), request(&binding), binding).unwrap();
    wait(|| hold.entered.load(Ordering::SeqCst));
    worker.cancel();
    hold.release();
    assert_eq!(result(&mut worker).observation.state, SendObservationState::Unverifiable);
    assert_eq!(facts.lock().unwrap().observe, 1);
    assert_eq!(native.lock().unwrap().calls, 1);
    db.end_sender_session(&session).unwrap();
    drop(source);
}

#[test]
fn controlled_cli_uses_original_actor_and_durable_worker_without_history_or_replay() {
    let t = Temp::new();
    let binding = t.setup();
    let cfg = t.db().config(&chat().account_id, &chat().id).unwrap();
    let source = Arc::new(Mutex::new(SourceFacts::default()));
    let backend = Arc::new(Mutex::new(BackendFacts::default()));
    let factory = source_factory(binding.source.clone(), source.clone(), None, false);
    cli::execute_with_sender(
        test_cli(&t),
        Box::new(|| panic!("no windows source")),
        Box::new(move |_| factory()),
        backend_factory(t.0.clone(), backend.clone(), Behavior::Normal),
    )
    .unwrap();
    let db = t.db();
    let op = request(&binding).operation_id;
    let report = db.sender_report(&op).unwrap().unwrap();
    assert_eq!(report.outcome.result.state, SendState::Unknown);
    assert_eq!(report.outcome.submission_method, Some(SubmissionMethod::Invoke));
    assert!(report.attempted);
    assert_eq!(
        report.observation.state,
        SendObservationState::UniqueObserved
    );
    assert_eq!(
        report.outcome.result.source_message_id.as_deref(),
        Some("source-observed-id")
    );
    assert_eq!(db.config(&chat().account_id, &chat().id).unwrap(), cfg);
    assert_eq!(
        db.conn
            .query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.conn
            .query_row("SELECT count(*) FROM checkpoints", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let facts = source.lock().unwrap();
    assert_eq!(
        (
            facts.prepare,
            facts.observe,
            facts.reads,
            facts.legacy_sends
        ),
        (1, 1, 0, 0)
    );
    let sent = backend.lock().unwrap();
    assert_eq!(sent.calls, 1);
    assert!(sent.admitted_before_effect);
    assert_ne!(sent.created, facts.owner);
    assert_ne!(sent.created, Some(thread::current().id()));
    assert_eq!(
        sent.exact_text.as_deref(),
        Some("精确合成正文\r\nsecond line\n")
    );
    drop(sent);
    drop(facts);
    assert!(db.sender_control_status().unwrap().manual_ready);
    assert!(!db.retry_job(&op).unwrap());
    assert!(db.ready_job().unwrap().is_none());
    assert!(db.jobs(10).unwrap()[0].reply.is_none());
    // A different transport is not a new logical message. It must replay the
    // original report, not become a route around at-most-once submission.
    for action in [
        cli::SendAction::Invoke,
        cli::SendAction::LegacyDefault,
        cli::SendAction::PostedClick,
        cli::SendAction::PostedClickMinimized,
        cli::SendAction::AcknowledgedClickMinimized,
    ] {
        let mut replay = test_cli(&t);
        let Command::Sender {
            command: SenderCommand::Test(options),
        } = &mut replay.command
        else {
            unreachable!()
        };
        options.action = action;
        cli::execute_with_sender(
            replay,
            Box::new(|| panic!("replay opens no source")),
            Box::new(|_| panic!("replay opens no DB source")),
            Box::new(|| panic!("replay never creates backend")),
        )
        .unwrap();
        assert_eq!(
            db.sender_report(&op).unwrap().unwrap().outcome.submission_method,
            Some(SubmissionMethod::Invoke)
        );
    }
    assert_eq!(db.jobs(10).unwrap().len(), 1);
    assert_eq!(backend.lock().unwrap().calls, 1);
    assert!(!encode(&report).unwrap().contains("精确合成正文"));
}

#[test]
fn untouched_preflight_requires_explicit_retry_and_preserves_one_message_identity() {
    let t = Temp::new();
    let binding = t.setup();
    let source = Arc::new(Mutex::new(SourceFacts::default()));
    let backend = Arc::new(Mutex::new(BackendFacts::default()));
    let run = |cli, behavior| {
        let factory = source_factory(binding.source.clone(), source.clone(), None, false);
        cli::execute_with_sender(
            cli,
            Box::new(|| panic!("no windows source")),
            Box::new(move |_| factory()),
            backend_factory(t.0.clone(), backend.clone(), behavior),
        )
    };
    run(test_cli(&t), Behavior::PreflightRejected).unwrap();
    let db = t.db();
    let op = request(&binding).operation_id;
    let first = db.sender_report(&op).unwrap().unwrap();
    assert!(!first.attempted);
    assert_eq!(first.outcome.phase, SendPhase::Preflight);
    assert!(db.sender_control_status().unwrap().manual_ready);
    // An ordinary repeat remains a read of the stored failure.
    cli::execute_with_sender(
        test_cli(&t),
        Box::new(|| panic!("replay opens no source")),
        Box::new(|_| panic!("replay opens no source")),
        Box::new(|| panic!("replay creates no backend")),
    ).unwrap();
    assert_eq!(backend.lock().unwrap().calls, 1);
    assert_eq!(backend.lock().unwrap().writes, 0);
    let retry = || {
        let mut cli = test_cli(&t);
        let Command::Sender { command: SenderCommand::Test(options) } = &mut cli.command else { unreachable!() };
        options.retry_preflight = true;
        cli
    };
    run(retry(), Behavior::Normal).unwrap();
    let facts = backend.lock().unwrap();
    assert_eq!((facts.calls, facts.writes, facts.invokes), (2, 1, 1));
    drop(facts);
    let last = db.sender_report(&op).unwrap().unwrap();
    assert!(last.attempted);
    assert_eq!(last.outcome.result.state, SendState::Unknown);
    assert_eq!(db.jobs(10).unwrap().len(), 1);
    // The same explicit flag cannot now bypass an admitted submission.
    let rejected = cli::execute_with_sender(
        retry(),
        Box::new(|| panic!("unsafe retry opens no source")),
        Box::new(|_| panic!("unsafe retry opens no source")),
        Box::new(|| panic!("unsafe retry creates no backend")),
    ).unwrap_err();
    assert_eq!(rejected.code, "E_SEND_PREFLIGHT_RETRY_UNSAFE");
    assert_eq!(backend.lock().unwrap().calls, 2);
}

#[test]
fn preflight_retry_rejects_missing_incoherent_or_possibly_effectful_records() {
    for mode in ["write", "attempted", "unknown", "drained", "unresolved", "gate", "observed", "source_id", "operation", "mode", "passed", "job", "missing"] {
        let t = Temp::new();
        let binding = t.setup();
        let source = Arc::new(Mutex::new(SourceFacts::default()));
        let backend = Arc::new(Mutex::new(BackendFacts::default()));
        let factory = source_factory(binding.source.clone(), source.clone(), None, false);
        cli::execute_with_sender(
            test_cli(&t),
            Box::new(|| panic!("no windows source")),
            Box::new(move |_| factory()),
            backend_factory(t.0.clone(), backend.clone(), Behavior::PreflightRejected),
        ).unwrap();
        let db = t.db();
        let op = request(&binding).operation_id;
        let mut prior = db.sender_report(&op).unwrap().unwrap();
        match mode {
            "write" => prior.outcome.phase = SendPhase::DraftWriteStarted,
            "attempted" => prior.attempted = true,
            "unknown" => prior.outcome.result.state = SendState::Unknown,
            "drained" => prior.outcome.ui_quiescence = UiQuiescence::Drained,
            "unresolved" => prior.outcome.ui_quiescence = UiQuiescence::Unresolved,
            "gate" => prior.outcome.gate_restoration = GateRestoration::Unconfirmed,
            "observed" => prior.observation.state = SendObservationState::UniqueObserved,
            "source_id" => prior.outcome.result.source_message_id = Some("unexpected-source-id".into()),
            "operation" => prior.outcome.result.operation_id = "wrong-operation".into(),
            "mode" => prior.preflight_only = true,
            "passed" => prior.preflight_passed = true,
            "job" | "missing" => {},
            _ => unreachable!(),
        }
        let before = (mode != "missing").then(|| encode(&prior).unwrap());
        db.conn.execute("UPDATE jobs SET state=?2,detail=?3 WHERE operation=?1",
            rusqlite::params![op, if mode == "job" { "unknown" } else { "failed" }, before]).unwrap();
        let mut retry = test_cli(&t);
        let Command::Sender { command: SenderCommand::Test(options) } = &mut retry.command else { unreachable!() };
        options.retry_preflight = true;
        let factory = source_factory(binding.source.clone(), source.clone(), None, false);
        let rejected = cli::execute_with_sender(
            retry,
            Box::new(|| panic!("no windows source")),
            Box::new(move |_| factory()),
            Box::new(|| panic!("unsafe retry creates no backend")),
        ).unwrap_err();
        assert_eq!(rejected.code, if mode == "mode" { "E_SEND_TEST_INPUT" } else { "E_SEND_PREFLIGHT_RETRY_UNSAFE" }, "{mode}");
        let after: Option<String> = db.conn.query_row("SELECT detail FROM jobs WHERE operation=?1", [&op], |r| r.get(0)).unwrap();
        assert_eq!(after, before, "{mode}");
        assert_eq!(backend.lock().unwrap().calls, 1, "{mode}");
    }
}

#[test]
fn preflight_only_is_enforced_by_core_and_has_separate_identity_and_replay() {
    let t = Temp::new();
    let binding = t.setup();
    let source = Arc::new(Mutex::new(SourceFacts::default()));
    let backend = Arc::new(Mutex::new(BackendFacts::default()));
    let run = |cli| {
        let factory = source_factory(binding.source.clone(), source.clone(), None, false);
        cli::execute_with_sender(
            cli,
            Box::new(|| panic!("no windows source")),
            Box::new(move |_| factory()),
            backend_factory(t.0.clone(), backend.clone(), Behavior::Normal),
        )
        .unwrap();
    };
    run(preflight_cli(&t));
    let db = t.db();
    let r = request(&binding);
    let preflight_op = sender::preflight_operation(&r.conversation, &binding.process, &r.text);
    let checked = db.sender_report(&preflight_op).unwrap().unwrap();
    assert!(checked.preflight_only);
    assert!(checked.preflight_passed);
    assert!(!checked.attempted);
    assert_eq!(checked.outcome.phase, SendPhase::Preflight);
    assert_eq!(checked.outcome.result.state, SendState::Failed);
    assert_eq!(
        checked.outcome.result.diagnostic.as_ref().unwrap().code,
        "E_SEND_PREFLIGHT_ONLY"
    );
    assert_eq!(checked.outcome.ui_quiescence, UiQuiescence::Untouched);
    assert_eq!(checked.outcome.gate_restoration, GateRestoration::Restored);
    assert_eq!(checked.observation.state, SendObservationState::NotObserved);
    {
        let facts = backend.lock().unwrap();
        assert_eq!((facts.writes, facts.invokes), (0, 0));
    }
    assert!(backend.lock().unwrap().preflight_denied);
    assert!(db.sender_control_status().unwrap().manual_ready);
    {
        let facts = source.lock().unwrap();
        assert_eq!((facts.prepare, facts.observe), (1, 0));
    }
    assert!(db.sender_report(&r.operation_id).unwrap().is_none());
    run(test_cli(&t));
    let sent = db.sender_report(&r.operation_id).unwrap().unwrap();
    assert!(!sent.preflight_only);
    assert!(!sent.preflight_passed);
    assert!(sent.attempted);
    assert_eq!(sent.outcome.result.state, SendState::Unknown);
    assert_ne!(sent.operation_id, checked.operation_id);
    {
        let facts = backend.lock().unwrap();
        assert_eq!((facts.calls, facts.writes, facts.invokes), (2, 1, 1));
    }
    for cli in [preflight_cli(&t), test_cli(&t)] {
        cli::execute_with_sender(
            cli,
            Box::new(|| panic!("replay opens no source")),
            Box::new(|_| panic!("replay opens no database source")),
            Box::new(|| panic!("replay creates no backend")),
        )
        .unwrap();
    }
    assert!(
        db.sender_report(&preflight_op)
            .unwrap()
            .unwrap()
            .preflight_only
    );
    assert!(
        !db.sender_report(&r.operation_id)
            .unwrap()
            .unwrap()
            .preflight_only
    );
    assert_eq!(db.jobs(10).unwrap().len(), 2);
    // Existing normal reports remain readable without the new mode fields.
    let mut old = serde_json::to_value(&sent).unwrap();
    old.as_object_mut().unwrap().remove("preflight_only");
    old.as_object_mut().unwrap().remove("preflight_passed");
    let old: SendReport = serde_json::from_value(old).unwrap();
    assert!(!old.preflight_only);
    assert!(!old.preflight_passed);
}

#[test]
fn preflight_result_distinguishes_native_rejection_from_mode_stop_and_restoration() {
    for (behavior, passed, code) in [
        (
            Behavior::PreflightRejected,
            false,
            "WX_SEND_DRAFT_STRUCTURE_UNKNOWN",
        ),
        (
            Behavior::PreflightTerminalUnconfirmed,
            true,
            "WX_SEND_UI_TERMINAL_UNCONFIRMED",
        ),
        (Behavior::GateUnconfirmed, true, "E_SEND_PREFLIGHT_ONLY"),
    ] {
        let t = Temp::new();
        let binding = t.setup();
        let source = Arc::new(Mutex::new(SourceFacts::default()));
        let backend = Arc::new(Mutex::new(BackendFacts::default()));
        let factory = source_factory(binding.source.clone(), source, None, false);
        cli::execute_with_sender(
            preflight_cli(&t),
            Box::new(|| panic!("no windows source")),
            Box::new(move |_| factory()),
            backend_factory(t.0.clone(), backend.clone(), behavior),
        )
        .unwrap();
        let db = t.db();
        let r = request(&binding);
        let report = db
            .sender_report(&sender::preflight_operation(
                &r.conversation,
                &binding.process,
                &r.text,
            ))
            .unwrap()
            .unwrap();
        assert!(report.preflight_only);
        assert_eq!(report.preflight_passed, passed);
        assert!(!report.attempted);
        assert_ne!(report.outcome.result.state, SendState::Confirmed);
        assert_eq!(
            report.outcome.result.diagnostic.as_ref().unwrap().code,
            code
        );
        if code == "WX_SEND_DRAFT_STRUCTURE_UNKNOWN" {
            assert!(!encode(&report).unwrap().contains("private-"));
            // This Store was opened after the CLI finished: the anonymous
            // observation, including unknowns and limits, must survive restart.
            assert_eq!(report.outcome.input_inspection, Some(synthetic_inspection()));
        }
        let status = db.sender_control_status().unwrap();
        assert_eq!(status.manual_ready, !passed);
        assert_eq!(status.sender.needs_attention, passed);
        if passed {
            assert!(db.request_control("running").is_err());
        }
        let facts = backend.lock().unwrap();
        assert_eq!((facts.calls, facts.writes, facts.invokes), (1, 0, 0));
    }
}

#[test]
fn pause_accepts_a_completed_pre_write_refusal_only_with_restoration() {
    for (ui, gate, ready) in [
        (UiQuiescence::Untouched, GateRestoration::Restored, true),
        (UiQuiescence::Unresolved, GateRestoration::Restored, false),
        (UiQuiescence::Untouched, GateRestoration::Unconfirmed, false),
    ] {
        let t = Temp::new();
        let binding = t.setup();
        let hold = Arc::new(Hold::default());
        let (session, mut worker, _source, _, backend) =
            start(&t, &binding, Behavior::HoldBeforeWrite(hold.clone(), ui, gate), None);
        wait(|| hold.entered.load(Ordering::SeqCst));
        let db = t.db();
        let revision = db.request_control("paused").unwrap();
        let pending = db.sender_control_status().unwrap();
        assert_eq!(pending.sender.phase, Some(SendPhase::DraftWriteStarted));
        assert!(!pending.manual_ready);

        hold.release();
        let report = result(&mut worker);
        assert!(report.attempted, "write permission was persisted");
        assert_eq!(report.outcome.result.state, SendState::Failed);
        let settled = sender::wait_for_control(&db, revision, Duration::from_secs(1)).unwrap();
        assert_eq!(settled.manual_ready, ready);
        assert_eq!(settled.sender.needs_attention, !ready);
        let facts = backend.lock().unwrap();
        assert_eq!((facts.writes, facts.invokes), (0, 0));
        db.end_sender_session(&session).unwrap();
    }
}

#[test]
fn pause_waits_for_inflight_draft_and_source_actor_remains_available() {
    let t = Temp::new();
    let binding = t.setup();
    let hold = Arc::new(Hold::default());
    let _lock = runtime::InstanceLock::acquire(&t.0).unwrap();
    let (session, mut worker, source, facts, backend) =
        start(&t, &binding, Behavior::HoldDraft(hold.clone()), None);
    wait(|| hold.entered.load(Ordering::SeqCst));
    source
        .read(ReadRequest {
            conversation: chat(),
            mode: ReadMode::Incremental,
            cursor: None,
            limit: 1,
        })
        .unwrap();
    assert_eq!(facts.lock().unwrap().reads, 1);
    let db = t.db();
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_wechat-cli"))
        .args(["--data-dir", t.0.to_str().unwrap(), "pause"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait(|| db.control().unwrap() == "paused");
    let rev = db.control_revision().unwrap();
    let pending = sender::wait_for_control(&db, rev, Duration::from_millis(30)).unwrap();
    assert!(!pending.manual_ready);
    assert!(pending.sender.active_operation.is_some());
    assert!(command.try_wait().unwrap().is_none());
    assert!(db.request_control("running").is_err());
    hold.release();
    let report = result(&mut worker);
    assert_eq!(report.outcome.result.state, SendState::Failed);
    assert_eq!(backend.lock().unwrap().invokes, 0);
    let completed = command.wait_with_output().unwrap();
    assert!(
        completed.status.success(),
        "{}",
        String::from_utf8_lossy(&completed.stderr)
    );
    let response: serde_json::Value = serde_json::from_slice(&completed.stdout).unwrap();
    assert_eq!(response["state"]["manual_ready"], true);
    assert!(
        sender::wait_for_control(&db, rev, Duration::from_secs(1))
            .unwrap()
            .manual_ready
    );
    db.end_sender_session(&session).unwrap();
    drop(source);
}

#[test]
fn changed_reply_generation_or_control_revision_prevents_late_invoke() {
    for change in ["generation", "control_aba", "revoked_identity", "new_message", "stop"] {
        let t = Temp::new();
        let binding = t.setup();
        let hold = Arc::new(Hold::default());
        let (session, mut worker, source, _, backend) =
            start(&t, &binding, Behavior::HoldDraft(hold.clone()), None);
        wait(|| hold.entered.load(Ordering::SeqCst));
        let mut db = t.db();
        if change == "stop" {
            db.request_control("stopping").unwrap();
            db.acknowledge_control().unwrap();
            assert!(!db.sender_control_status().unwrap().manual_ready);
            assert!(db.request_control("running").is_err());
            assert!(db.request_control("paused").is_err());
        } else if change == "new_message" {
            let c = chat();
            db.commit_page(&c, &ReadMode::Incremental, None, &MessagePage {
                messages: vec![Message {
                    account_id: c.account_id.clone(), conversation_id: c.id.clone(),
                    id:"new".into(), timestamp_ms:Some(1), sequence:Some(1),
                    direction:Direction::Incoming, sender_id:Some("sender".into()), sender_name:None,
                    kind:MessageKind::Text, text:Some("new data".into()), media:vec![],
                }], backfill_ids:vec![], next_cursor: Some("1".into()), has_more:false,
                coverage:Coverage::default(), diagnostics:vec![],
            }, false).unwrap();
        } else if change == "revoked_identity" {
            let mut refreshed = chat();
            refreshed.identity_verified = false;
            db.save_conversations(&[refreshed]).unwrap();
        } else if change == "generation" {
            let mut cfg = db.config(&chat().account_id, &chat().id).unwrap();
            cfg.reply = ReplyConfig::Template {
                text: "changed".into(),
            };
            db.save_config(&cfg).unwrap();
        } else {
            db.request_control("paused").unwrap();
            db.set_control("running").unwrap();
        }
        hold.release();
        let report = result(&mut worker);
        assert_eq!(report.outcome.result.state, SendState::Failed);
        assert_eq!(backend.lock().unwrap().invokes, 0);
        db.end_sender_session(&session).unwrap();
        drop(source);
    }
}

#[test]
fn unresolved_worker_or_gate_cannot_become_ready_or_resume() {
    for behavior in [
        Behavior::PanicAfterInvoke,
        Behavior::GateUnconfirmed,
        Behavior::SkipCheckpoints,
    ] {
        let t = Temp::new();
        let binding = t.setup();
        let (session, mut worker, source, _, _) = start(&t, &binding, behavior, None);
        let report = result(&mut worker);
        assert_eq!(report.outcome.result.state, SendState::Unknown);
        let db = t.db();
        db.end_sender_session(&session).unwrap();
        let state = db.sender_control_status().unwrap();
        assert!(!state.manual_ready);
        assert!(state.sender.needs_attention);
        assert!(db.request_control("running").is_err());
        drop(worker);
        drop(source);
        drop(db);
        let db = t.db();
        db.recover_sender().unwrap();
        assert!(db.sender_control_status().unwrap().sender.needs_attention);
        assert!(!db.retry_job(&report.operation_id).unwrap());
    }
}

#[test]
fn native_boundary_is_saved_before_slow_observation_finishes() {
    let t = Temp::new();
    let binding = t.setup();
    let hold = Arc::new(Hold::default());
    let (session, mut worker, source, _, _) =
        start(&t, &binding, Behavior::Normal, Some(hold.clone()));
    wait(|| hold.entered.load(Ordering::SeqCst));
    let db = t.db();
    let saved = db
        .sender_report(&request(&binding).operation_id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.outcome.result.state, SendState::Unknown);
    assert_eq!(saved.observation.state, SendObservationState::Unverifiable);
    let rev = db.request_control("paused").unwrap();
    db.acknowledge_control().unwrap();
    assert!(
        sender::wait_for_control(&db, rev, Duration::from_millis(30))
            .unwrap()
            .manual_ready
    );
    hold.release();
    assert_eq!(
        result(&mut worker).observation.state,
        SendObservationState::UniqueObserved
    );
    db.end_sender_session(&session).unwrap();
    drop(source);
}

#[test]
fn interrupted_durable_checkpoint_survives_restart_and_model_recovery_is_separate() {
    let t = Temp::new();
    let binding = t.setup();
    let db = t.db();
    let session = db.begin_sender_session("sender_test", 0).unwrap();
    let op = request(&binding).operation_id;
    db.conn
        .execute(
            "INSERT INTO jobs VALUES(?1,?2,?3,?1,'sending',NULL,NULL,1,1)",
            rusqlite::params![op, chat().account_id, chat().id],
        )
        .unwrap();
    db.conn
        .execute(
            "INSERT INTO jobs VALUES('model-job',?1,?2,'model-message','generating',NULL,NULL,2,1)",
            rusqlite::params![chat().account_id, chat().id],
        )
        .unwrap();
    let state = SenderStatus {
        session,
        kind: "sender_test".into(),
        active_operation: Some(op.clone()),
        binding: Some(binding),
        phase: Some(SendPhase::InvokeStarted),
        admitted_revision: 0,
        ..SenderStatus::default()
    };
    db.set_state("sender_status", &encode(&state).unwrap())
        .unwrap();
    db.recover_generating_jobs().unwrap();
    assert_eq!(
        db.jobs(10)
            .unwrap()
            .into_iter()
            .find(|j| j.operation_id == op)
            .unwrap()
            .state,
        "sending"
    );
    assert_eq!(
        db.jobs(10)
            .unwrap()
            .into_iter()
            .find(|j| j.operation_id == "model-job")
            .unwrap()
            .state,
        "pending"
    );
    drop(db);
    let db = t.db();
    db.recover_sender().unwrap();
    db.recover_jobs().unwrap();
    let state = db.sender_control_status().unwrap();
    assert!(state.sender.needs_attention);
    assert!(state.sender.active_operation.is_none());
    assert!(!state.manual_ready);
    assert!(db.request_control("running").is_err());
    assert!(!db.retry_job(&op).unwrap());
    let report = db.sender_report(&op).unwrap().expect("interrupted attempt remains queryable");
    assert!(report.attempted);
    assert_eq!(report.outcome.phase, SendPhase::InvokeStarted);
    assert_eq!(report.outcome.result.state, SendState::Unknown);
    assert_eq!(report.observation.state, SendObservationState::Unverifiable);
    assert_eq!(
        db.jobs(10)
            .unwrap()
            .into_iter()
            .find(|j| j.operation_id == op)
            .unwrap()
            .state,
        "unknown"
    );
    // Even a new session cannot erase the unresolved process lifetime.
    let next = db
        .begin_sender_session("run", db.control_revision().unwrap())
        .unwrap();
    assert_eq!(db.control().unwrap(), "paused");
    db.acknowledge_control().unwrap();
    db.end_sender_session(&next).unwrap();
    assert!(!db.sender_control_status().unwrap().manual_ready);
}

#[test]
fn restart_during_manual_takeover_keeps_pause_until_explicit_resume() {
    let t = Temp::new();
    t.setup();
    let db = t.db();
    db.begin_sender_session("run", 0).unwrap();
    let revision = db.request_control("paused").unwrap();
    db.acknowledge_control().unwrap();
    assert!(db.sender_control_status().unwrap().manual_ready);
    drop(db);
    let db = t.db();
    db.recover_sender().unwrap();
    let session = db.begin_sender_session("run", revision).unwrap();
    db.acknowledge_control().unwrap();
    assert_eq!(db.control().unwrap(), "paused");
    assert!(db.sender_control_status().unwrap().manual_ready);
    db.request_control("running").unwrap();
    assert_eq!(db.control().unwrap(), "running");
    db.end_sender_session(&session).unwrap();
}

#[test]
fn incomplete_cli_options_offline_status_and_help_never_create_a_sender() {
    let base = [
        "wechat-cli",
        "sender",
        "test",
        "--account",
        "synthetic-account",
        "--chat",
        "synthetic-native-talker",
        "--pid",
        "1234",
        "--creation-filetime",
        "5678",
        "--text-file",
        "synthetic.txt",
    ];
    for preflight in [false, true] {
        let mut args = base.to_vec();
        if preflight {
            args.push("--preflight-only");
        }
        assert!(Cli::try_parse_from(args.clone()).is_err());
        args.push("--allow-accessibility-gate");
        assert!(Cli::try_parse_from(args.clone()).is_err());
        args.pop();
        args.push("--dedicated-window");
        assert!(Cli::try_parse_from(args.clone()).is_err());
        args.push("--allow-accessibility-gate");
        for (action, expected) in [
            ("invoke", SubmissionMethod::Invoke),
            ("legacy-default", SubmissionMethod::LegacyDefault),
            ("posted-click", SubmissionMethod::PostedClick),
            ("posted-click-minimized", SubmissionMethod::PostedClickMinimized),
            ("acknowledged-click-minimized", SubmissionMethod::AcknowledgedClickMinimized),
        ] {
            let mut selected = args.clone();
            selected.extend(["--action", action]);
            let parsed = Cli::try_parse_from(selected).unwrap();
            let Command::Sender { command: SenderCommand::Test(options) } = parsed.command else { unreachable!() };
            assert_eq!(SubmissionMethod::from(options.action), expected);
        }
        args.extend(["--action", "unsupported-route"]);
        assert!(Cli::try_parse_from(args).is_err());
    }
    let t = Temp::new();
    t.setup();
    for missing in ["gate", "dedicated"] {
        let mut cli = preflight_cli(&t);
        let Command::Sender {
            command: SenderCommand::Test(options),
        } = &mut cli.command
        else {
            unreachable!()
        };
        if missing == "gate" {
            options.allow_accessibility_gate = false;
        } else {
            options.dedicated_window = false;
        }
        let diagnostic = cli::execute_with_sender(
            cli,
            Box::new(|| panic!("no consent: no source")),
            Box::new(|_| panic!("no consent: no source")),
            Box::new(|| panic!("no consent: no backend")),
        )
        .unwrap_err();
        assert_eq!(diagnostic.code, "E_SEND_TEST_CONSENT");
    }
    cli::execute_with_sender(
        Cli {
            data_dir: t.0.clone(),
            command: Command::Status,
        },
        Box::new(|| panic!("status must not open windows")),
        Box::new(|_| panic!("status must not open source")),
        Box::new(|| panic!("status must not construct sender")),
    )
    .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_wechat-cli"))
        .args(["sender", "test", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("--dedicated-window"));
    assert!(String::from_utf8_lossy(&out.stdout).contains("--preflight-only"));
    assert!(String::from_utf8_lossy(&out.stdout).contains("legacy-default"));
    assert!(String::from_utf8_lossy(&out.stdout).contains("posted-click"));
    assert!(String::from_utf8_lossy(&out.stdout).contains("posted-click-minimized"));
    let cfg = t.db().config(&chat().account_id, &chat().id).unwrap();
    assert!(!cfg.auto_reply);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_wechat-cli"))
        .args([
            "--data-dir",
            t.0.to_str().unwrap(),
            "sender",
            "test",
            "--account",
            "synthetic-account",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(t.db().jobs(10).unwrap().is_empty());
}

fn seed_recovery(t: &Temp) -> (Store, SendBinding, String) {
    let binding = t.setup();
    let db = t.db();
    let operation = request(&binding).operation_id;
    let state = SenderStatus {
        session: "finished-synthetic-attempt".into(), kind: "sender_test".into(),
        binding: Some(binding.clone()), phase: Some(SendPhase::InvokeReturned),
        ui_quiescence: Some(UiQuiescence::Unresolved),
        gate_restoration: Some(GateRestoration::Unconfirmed), input_empty: Some(false),
        needs_attention: true, attention_process: Some(binding.process.clone()),
        ..Default::default()
    };
    db.set_state("sender_status", &encode(&state).unwrap()).unwrap();
    db.set_state("control", "stopped").unwrap();
    db.conn.execute("INSERT INTO jobs VALUES(?1,?2,?3,?1,'unknown',NULL,'original-result',1,1)",
        rusqlite::params![operation, chat().account_id, chat().id]).unwrap();
    (db, binding, operation)
}

#[test]
fn ended_process_recovery_preserves_delivery_and_historical_ui_facts() {
    use wechat_cli::windows::process_lifetime::ProcessLifetime;
    for observed in [ProcessLifetime::Exited, ProcessLifetime::Absent, ProcessLifetime::Replaced] {
        let t = Temp::new();
        let (db, binding, operation) = seed_recovery(&t);
        let state = sender::recover_after_exit(&db, |old| {
            assert_eq!(old, &binding.process);
            Ok(observed)
        }).unwrap();
        assert!(state.manual_ready);
        assert_eq!(state.control, "stopped");
        assert!(!state.sender.needs_attention);
        assert_eq!(state.sender.ui_quiescence, Some(UiQuiescence::Unresolved));
        assert_eq!(state.sender.gate_restoration, Some(GateRestoration::Unconfirmed));
        assert_eq!(state.sender.input_empty, Some(false));
        assert_eq!(state.sender.recovery.unwrap().observed_lifetime, observed);
        let job = db.jobs(10).unwrap().pop().unwrap();
        assert_eq!(job.state, "unknown");
        assert_eq!(job.detail.as_deref(), Some("original-result"));
        assert!(!db.retry_job(&operation).unwrap());
        drop(db);
        let db = t.db();
        assert!(db.sender_control_status().unwrap().manual_ready);
        // Idempotent recovery neither probes again nor changes the revision.
        let repeated = sender::recover_after_exit(&db, |_| panic!("repeated process probe")).unwrap();
        assert_eq!(repeated.revision, state.revision);
    }
}

#[test]
fn recovery_refuses_running_unknown_mismatched_and_concurrent_state() {
    use wechat_cli::windows::process_lifetime::ProcessLifetime;
    for mode in ["running", "error", "binding", "revision", "lock"] {
        let t = Temp::new();
        let (db, _, _) = seed_recovery(&t);
        if mode == "binding" {
            let mut state = db.sender_control_status().unwrap().sender;
            state.attention_process.as_mut().unwrap().creation_filetime += 1;
            db.set_state("sender_status", &encode(&state).unwrap()).unwrap();
        }
        let _lock = (mode == "lock").then(|| runtime::InstanceLock::acquire(&t.0).unwrap());
        let result = sender::recover_after_exit(&db, |_| {
            assert!(!["binding", "lock"].contains(&mode));
            match mode {
                "running" => Ok(ProcessLifetime::Running),
                "error" => Err(Diagnostic::new("synthetic-denied", "test", "metadata", "denied", "stop")),
                "revision" => { db.request_control("stopping").unwrap(); Ok(ProcessLifetime::Exited) },
                _ => unreachable!(),
            }
        });
        assert!(result.is_err(), "{mode}");
        let state = db.sender_control_status().unwrap();
        assert!(state.sender.needs_attention, "{mode}");
        assert!(!state.manual_ready, "{mode}");
        assert!(state.sender.recovery.is_none(), "{mode}");
        assert_eq!(db.jobs(10).unwrap()[0].state, "unknown");
    }
}

#[test]
fn invalid_source_or_observation_identity_is_rejected_before_backend_creation() {
    for wrong in ["account", "root", "talker", "token", "unselected"] {
        let t = Temp::new();
        let mut binding = t.setup();
        let db = t.db();
        let session = db.begin_sender_session("sender_test", 0).unwrap();
        match wrong {
            "account" => binding.source.account_id = "other-account".into(),
            "root" => binding.source.db_storage_root = t.0.join("wrong-root"),
            "talker" => binding.native_talker = "same nickname is not a talker".into(),
            "unselected" => {
                db.conn.execute("DELETE FROM config", []).unwrap();
            }
            _ => {}
        }
        let facts = Arc::new(Mutex::new(SourceFacts::default()));
        let source = AdapterClient::spawn(
            source_factory(binding.source.clone(), facts, None, wrong == "token"),
            t.0.clone(),
        )
        .unwrap();
        let mut worker = SendWorker::spawn_test(
            t.0.clone(),
            source,
            Box::new(|| panic!("invalid identity must not create native backend")),
            session.clone(),
            request(&binding),
            binding,
        )
        .unwrap();
        let start = Instant::now();
        loop {
            match worker.try_result() {
                Err(error) => {
                    assert_ne!(error.code, "E_SEND_WORKER");
                    break;
                }
                Ok(None) => {
                    assert!(start.elapsed() < Duration::from_secs(5));
                    thread::sleep(Duration::from_millis(10));
                }
                Ok(Some(_)) => panic!("invalid binding accepted"),
            }
        }
        assert!(db.jobs(10).unwrap().is_empty());
        db.end_sender_session(&session).unwrap();
    }
}

#[test]
fn test_cli_shares_runtime_lock_and_startup_does_not_overwrite_new_pause() {
    let t = Temp::new();
    t.setup();
    let db = t.db();
    let captured = db.control_revision().unwrap();
    let lock = runtime::InstanceLock::acquire(&t.0).unwrap();
    let error = cli::execute_with_sender(
        test_cli(&t),
        Box::new(|| panic!("lock denies before source")),
        Box::new(|_| panic!("lock denies before source")),
        Box::new(|| panic!("lock denies before backend")),
    )
    .unwrap_err();
    assert_eq!(error.code, "E_INSTANCE_RUNNING");
    db.request_control("paused").unwrap();
    assert!(db.begin_sender_session("sender_test", captured).is_err());
    assert_eq!(db.control().unwrap(), "paused");
    drop(lock);
}

#[test]
fn unverified_sender_never_enters_ordinary_auto_reply_lane() {
    let t = Temp::new();
    let binding = t.setup();
    let db = t.db();
    let mut cfg = db.config(&chat().account_id, &chat().id).unwrap();
    cfg.auto_reply = true;
    db.save_config(&cfg).unwrap();
    let cfg = db.config(&chat().account_id, &chat().id).unwrap();
    db.conn.execute("INSERT INTO jobs VALUES('automatic-job',?1,?2,'synthetic-incoming','pending',NULL,NULL,1,?3)",rusqlite::params![chat().account_id,chat().id,cfg.reply_generation as i64]).unwrap();
    let facts = Arc::new(Mutex::new(SourceFacts::default()));
    let source = AdapterClient::spawn(
        source_factory(binding.source, facts.clone(), None, false),
        t.0.clone(),
    )
    .unwrap();
    let root = t.0.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    let running =
        thread::spawn(move || runtime::run(&mut Store::open(&root).unwrap(), source, signal));
    wait(|| {
        db.jobs(10)
            .unwrap()
            .iter()
            .any(|job| job.operation_id == "automatic-job" && job.state == "blocked")
    });
    assert!(facts.lock().unwrap().reads > 0);
    assert_eq!(facts.lock().unwrap().legacy_sends, 0);
    assert_eq!(facts.lock().unwrap().prepare, 0);
    stop.store(true, Ordering::SeqCst);
    running.join().unwrap().unwrap();
    assert_eq!(db.control().unwrap(), "stopped");
}

fn accept_model_socket(listener: &std::net::TcpListener) -> std::net::TcpStream {
    let mut connection = None;
    wait(|| match listener.accept() {
        Ok((stream, _)) => {
            connection = Some(stream);
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => false,
        Err(e) => panic!("synthetic model listener: {e}"),
    });
    let stream = connection.unwrap();
    // Winsock inherits nonblocking mode from the listener. An accepted
    // connection can precede the first HTTP byte or a later body fragment.
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
    stream
}

#[test]
fn model_socket_waits_for_request_bytes_after_accept() {
    use std::{io::{Read, Write}, net::{TcpListener, TcpStream}};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let mut server = accept_model_socket(&listener);
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(50));
            client.write_all(b"ok").unwrap();
        });
        let mut bytes = [0; 2];
        server.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"ok");
    });
}

struct ModelRuntime {
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<Result<()>>>,
}

impl ModelRuntime {
    fn start(root: PathBuf, source: AdapterClient) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        let join = thread::spawn(move || runtime::run(&mut Store::open(&root)?, source, signal));
        Self { stop, join: Some(join) }
    }

    fn finish(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.join.take().unwrap().join().unwrap().unwrap();
    }
}

impl Drop for ModelRuntime {
    fn drop(&mut self) {
        // On assertion failure release SQLite and the actor before Temp
        // attempts directory cleanup. Preserve the original test panic.
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[test]
fn early_return_reaps_synthetic_runtime_before_temp_cleanup() {
    let t = Temp::new();
    let binding = t.setup();
    let db = t.db();
    let mut cfg = db.config(&chat().account_id, &chat().id).unwrap();
    cfg.realtime = true;
    db.save_config(&cfg).unwrap();
    let facts = Arc::new(Mutex::new(SourceFacts::default()));
    {
        let source = AdapterClient::spawn(
            source_factory(binding.source, facts.clone(), None, false),
            t.0.clone(),
        ).unwrap();
        let _guard = ModelRuntime::start(t.0.clone(), source);
        wait(|| facts.lock().unwrap().reads > 0);
        assert!(runtime::is_running(&t.0).unwrap());
        // Leave the scope without calling finish, as on an early test exit.
    }
    assert!(!runtime::is_running(&t.0).unwrap());
    assert_eq!(db.control().unwrap(), "stopped");
}

#[test]
fn live_full_model_preserves_two_jobs_and_never_sends_holds_failures_or_replays() {
    use std::{io::{BufRead, BufReader, Read, Write}, net::TcpListener};
    use serde_json::{Value, json};
    use wechat_cli::core::config::ModelConfig;
    assert_eq!(std::env::var("CARGO_PKG_NAME").unwrap(), env!("CARGO_PKG_NAME"));
    let t = Temp::new();
    let binding = t.setup();
    let db = t.db();
    let c = chat();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut cfg = db.config(&c.account_id, &c.id).unwrap();
    cfg.auto_reply = true;
    cfg.reply = ReplyConfig::FullModel(ModelConfig {
        model: "local-stub".into(), endpoint: format!("http://{}/test", listener.local_addr().unwrap()),
        api_key_env: "CARGO_PKG_NAME".into(), system_prompt: String::new(),
        timeout_seconds: 3, vision: false, max_reply_chars: 40, context_messages: 0,
    });
    db.save_config(&cfg).unwrap();
    let page = |ids: std::ops::RangeInclusive<i64>| MessagePage {
        next_cursor: Some(ids.end().to_string()),
        backfill_ids: if ids.contains(&2) { vec!["2".into()] } else { vec![] },
        messages: ids.map(|n| Message {
            id: n.to_string(), account_id: c.account_id.clone(), conversation_id: c.id.clone(),
            timestamp_ms: Some(n * 1000), sequence: Some(n), sender_id: Some(format!("sender-{n}")),
            sender_name: None, kind: MessageKind::Text, media: vec![],
            text: Some(format!("synthetic-{n}")),
            direction: if n == 3 { Direction::Outgoing } else { Direction::Incoming },
        }).collect(),
        has_more: false, coverage: Coverage { reached_end: true, ..Coverage::default() },
        diagnostics: vec![],
    };
    let hold = Arc::new(Hold::default());
    let facts = Arc::new(Mutex::new(SourceFacts {
        pages: [page(1..=1)].into(), model_deliveries: Some(vec![]),
        hold_next_send: Some(hold.clone()), ..Default::default()
    }));
    let run = || {
        let root = t.0.clone();
        let source = AdapterClient::spawn(
            source_factory(binding.source.clone(), facts.clone(), None, false), root.clone()
        ).unwrap();
        ModelRuntime::start(root, source)
    };
    let daemon = run();
    wait(|| db.message(&c.account_id, &c.id, "1").is_ok());
    let revision = db.request_control("paused").unwrap();
    assert!(sender::wait_for_control(&db, revision, Duration::from_secs(2)).unwrap().manual_ready);
    let mut corrected = page(8..=8).messages.pop().unwrap();
    corrected.text = Some("correction-after-model-completion".into());
    facts.lock().unwrap().correction_on_send = Some((t.0.clone(), corrected));
    facts.lock().unwrap().pages.push_back(page(2..=8));
    wait(|| db.jobs(10).unwrap().len() == 5);
    assert!(db.jobs(10).unwrap().iter().all(|job| job.state == "pending"));
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    db.request_control("running").unwrap();
    for n in 4..=8 {
        let mut stream = accept_model_socket(&listener);
        let mut input = BufReader::new(&mut stream);
        let mut len = 0;
        loop {
            let mut line = String::new();
            assert!(input.read_line(&mut line).unwrap() > 0);
            if line.trim().is_empty() { break; }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = value.trim().parse::<usize>().unwrap();
            }
        }
        assert!(len > 0 && len < 64 * 1024);
        let mut body = vec![0; len];
        input.read_exact(&mut body).unwrap();
        let payload: Value = serde_json::from_slice(&body).unwrap();
        let records: Vec<Value> = payload["messages"][1]["content"].as_array().unwrap().iter()
            .filter_map(|part| serde_json::from_str(part["text"].as_str()?).ok()).collect();
        assert_eq!(records.len(), n, "队列状态 {:?}", db.jobs(10).unwrap().iter()
            .map(|j| (&j.message_id, &j.state, &j.detail)).collect::<Vec<_>>());
        assert_eq!(records[0]["sender_id"], "sender-1");
        assert_eq!(records[2]["participant"], "本人");
        assert_eq!(records[n - 1]["trigger"], true);
        assert_eq!(records[n - 1]["id"], n.to_string());
        let decision = match n {
            6 => json!({"action":"hold","text":"private-hold-reason".repeat(500)}),
            7 => json!({"unexpected":true}),
            _ => json!({"action":"reply","text":format!("模型回复{n}")}),
        };
        let response = json!({"choices":[{"finish_reason":"stop","message":{"content":decision.to_string()}}]}).to_string();
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",response.len(),response).unwrap();
        if n == 4 {
            wait(|| hold.entered.load(Ordering::SeqCst));
            let revision = db.request_control("paused").unwrap();
            db.acknowledge_control().unwrap();
            assert!(!db.sender_control_status().unwrap().manual_ready);
            assert_eq!(db.request_control("running").unwrap_err().code, "E_SEND_NEEDS_ATTENTION");
            hold.release();
            assert!(sender::wait_for_control(&db, revision, Duration::from_secs(2)).unwrap().manual_ready);
            let jobs = db.jobs(10).unwrap();
            assert!(jobs.iter().any(|j| j.message_id == "4" && j.state == "unknown"));
            assert!(jobs.iter().any(|j| j.message_id == "5" && j.state == "pending"));
            db.request_control("running").unwrap();
        }
    }
    wait(|| db.jobs(10).unwrap().iter().all(|job| matches!(job.state.as_str(), "unknown" | "failed")));
    daemon.finish();
    assert!(facts.lock().unwrap().correction_on_send.is_none());
    assert_eq!(db.message(&c.account_id, &c.id, "8").unwrap().text.as_deref(),
        Some("correction-after-model-completion"));
    let diagnostics = encode(&db.diagnostics().unwrap()).unwrap();
    assert!(!diagnostics.contains("private-hold-reason"));
    assert!(!diagnostics.contains("synthetic-8"));
    assert!(diagnostics.contains("E_REPLY_TRIGGER_CHANGED"));
    facts.lock().unwrap().pages.push_back(page(4..=9));
    let daemon = run();
    wait(|| db.message(&c.account_id, &c.id, "9").is_ok());
    daemon.finish();
    let jobs = db.jobs(10).unwrap();
    assert_eq!(jobs.len(), 5);
    let stale = jobs.iter().find(|job| job.message_id == "8").unwrap();
    assert_eq!(stale.state, "failed");
    assert_eq!(stale.detail.as_deref(), Some("E_REPLY_TRIGGER_CHANGED"));
    for (message, code) in [("6","E_MODEL_CONTEXT_HOLD"), ("7","E_MODEL_DECISION")] {
        let job = jobs.iter().find(|job| job.message_id == message).unwrap();
        assert_eq!(job.state, "failed");
        assert_eq!(job.detail.as_deref(), Some(code));
        assert!(job.reply.is_none());
        assert!(db.retry_job(&job.operation_id).unwrap());
    }
    let facts = facts.lock().unwrap();
    let sent = facts.model_deliveries.as_ref().unwrap();
    assert_eq!(sent.len(), 2);
    for (r, n) in sent.iter().zip(4..=5) {
        assert_eq!(r.in_reply_to, n.to_string());
        assert_eq!(r.conversation, c);
        assert_eq!(r.text, format!("模型回复{n}"));
        assert!(jobs.iter().any(|job| job.operation_id == r.operation_id && job.state == "unknown"));
        assert!(!db.retry_job(&r.operation_id).unwrap());
    }
    assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}
