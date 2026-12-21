use std::{
    collections::VecDeque,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
use wechat_cli::{
    adapter::{AdapterFactory, WeChatAdapter},
    core::{
        actor::AdapterClient,
        cli::{self, Cli, Command},
        config::ConversationConfig,
        runtime,
        store::Store,
    },
    domain::*,
};

static COUNTER: AtomicUsize = AtomicUsize::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        let path = root.join(format!(
            "core-roster-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn db(&self) -> Store {
        Store::open(&self.0).unwrap()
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
fn chat(account: &str, id: &str) -> Conversation {
    Conversation {
        account_id: account.into(),
        id: id.into(),
        display_name: id.into(),
        kind: ConversationKind::Group,
        identity_verified: true,
    }
}
fn page(items: Vec<Conversation>, next: Option<&str>, complete: bool) -> Result<ConversationPage> {
    Ok(ConversationPage {
        conversations: items,
        next_cursor: next.map(str::to_owned),
        complete,
        diagnostics: vec![],
    })
}
fn report(account: Option<&str>) -> AdapterReport {
    let supported = Capability {
        support: Support::Supported,
        detail: "synthetic roster only".into(),
    };
    AdapterReport {
        adapter: "synthetic-roster".into(),
        account_id: account.map(str::to_owned),
        client_version: None,
        lists: supported.clone(),
        full_history: supported.clone(),
        incremental: supported.clone(),
        images: supported.clone(),
        send: Capability::unavailable("this fixture never sends"),
        minimized: supported.clone(),
        concurrent_use: supported.clone(),
        stable_identity: supported,
        diagnostics: vec![],
    }
}
struct ListAdapter {
    report: AdapterReport,
    final_report: Option<AdapterReport>,
    pages: VecDeque<Result<ConversationPage>>,
    expected_cursor: Option<String>,
    // Inspect through another connection during paging: readers must see the old snapshot.
    observe: Option<(PathBuf, Vec<Conversation>)>,
}
impl WeChatAdapter for ListAdapter {
    fn report(&mut self) -> Result<AdapterReport> {
        if self.pages.is_empty() {
            if let Some(report) = &self.final_report {
                return Ok(report.clone());
            }
        }
        Ok(self.report.clone())
    }
    fn list_conversations(
        &mut self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<ConversationPage> {
        assert_eq!(cursor, self.expected_cursor.as_deref());
        assert_eq!(limit, 200);
        if let Some((root, old)) = &self.observe {
            assert_eq!(
                &Store::open(root).unwrap().conversations(None).unwrap(),
                old
            );
        }
        let result = self
            .pages
            .pop_front()
            .expect("unexpected extra list request");
        if let Ok(page) = &result {
            self.expected_cursor = page.next_cursor.clone();
        }
        result
    }
    fn read_messages(&mut self, _: &ReadRequest) -> Result<MessagePage> {
        panic!("list fixture must not read messages")
    }
    fn fetch_media(&mut self, _: &Conversation, _: &MediaRef) -> Result<MediaData> {
        panic!("list fixture must not fetch media")
    }
    fn send(&mut self, _: &SendRequest) -> Result<SendResult> {
        panic!("list fixture must not send")
    }
}
fn factory(
    account: Option<&str>,
    pages: Vec<Result<ConversationPage>>,
    final_report: Option<AdapterReport>,
    observe: Option<(PathBuf, Vec<Conversation>)>,
) -> AdapterFactory {
    let adapter = ListAdapter {
        report: report(account),
        final_report,
        pages: pages.into(),
        expected_cursor: None,
        observe,
    };
    Box::new(move || Ok(Box::new(adapter)))
}
fn refresh(db: &mut Store, account: &str, items: Vec<Conversation>) -> Vec<Conversation> {
    let adapter = AdapterClient::spawn(
        factory(Some(account), vec![page(items, None, true)], None, None),
        db.root.clone(),
    )
    .unwrap();
    runtime::refresh_list(db, &adapter).unwrap()
}

#[test]
fn complete_refresh_retires_candidates_but_keeps_selected_archive_and_other_accounts() {
    let temp = Temp::new();
    let mut db = temp.db();
    let removed = chat("a", "removed");
    let kept = chat("a", "kept");
    let other = chat("b", "removed");
    refresh(&mut db, "a", vec![removed.clone(), kept.clone()]);
    refresh(&mut db, "b", vec![other.clone()]);
    let mut config = ConversationConfig::new(removed.clone());
    config.history_enabled = true;
    config.realtime = true;
    config.auto_reply = true;
    db.save_config(&config).unwrap();
    let config = db.config("a", "removed").unwrap();
    let media = MediaRef {
        id: "picture".into(),
        locator: "synthetic-only".into(),
        quality: MediaQuality::Original,
        mime_type: Some("image/png".into()),
        unavailable_reason: None,
    };
    let message = Message {
        account_id: "a".into(),
        conversation_id: "removed".into(),
        id: "m1".into(),
        sender_id: Some("peer".into()),
        sender_name: None,
        timestamp_ms: Some(100),
        sequence: Some(1),
        direction: Direction::Incoming,
        kind: MessageKind::Image,
        text: None,
        media: vec![media.clone()],
    };
    let message_page = MessagePage {
        messages: vec![message.clone()],
        backfill_ids: vec![],
        next_cursor: Some("saved-progress".into()),
        has_more: false,
        coverage: Coverage {
            reached_start: true,
            reached_end: true,
            ..Coverage::default()
        },
        diagnostics: vec![],
    };
    for mode in [ReadMode::History, ReadMode::Incremental] {
        db.commit_page(
            &removed,
            &mode,
            None,
            &message_page,
            mode == ReadMode::Incremental,
        )
        .unwrap();
    }
    let bytes = b"local archived media";
    db.save_media(
        &removed,
        "m1",
        &media,
        &MediaData {
            container: None,
            bytes: bytes.to_vec(),
            mime_type: "image/png".into(),
            quality: MediaQuality::Original,
        },
    )
    .unwrap();
    let job_before = serde_json::to_value(db.jobs(10).unwrap()).unwrap();
    let old = db.conversations(None).unwrap();
    let mut updated = kept.clone();
    updated.display_name = "renamed".into();
    let added = chat("a", "added");
    let adapter = AdapterClient::spawn(
        factory(
            Some("a"),
            vec![
                page(vec![updated.clone()], Some("second"), false),
                page(vec![added.clone()], None, true),
            ],
            None,
            Some((db.root.clone(), old)),
        ),
        db.root.clone(),
    )
    .unwrap();
    assert_eq!(
        runtime::refresh_list(&mut db, &adapter).unwrap(),
        vec![added.clone(), updated.clone(), other.clone()]
    );
    drop(adapter);
    assert_eq!(
        db.conversations(Some("removed")).unwrap(),
        vec![other.clone()]
    );
    assert_eq!(
        db.conversations(Some("RENAMED")).unwrap(),
        vec![updated.clone()]
    );
    assert_eq!(db.conversation("a", "removed").unwrap(), removed);
    assert_eq!(db.config("a", "removed").unwrap(), config);
    assert_eq!(db.configs().unwrap(), vec![config.clone()]);
    assert_eq!(
        db.messages("a", "removed", 10, None, None).unwrap(),
        vec![message.clone()]
    );
    assert_eq!(
        serde_json::to_value(db.jobs(10).unwrap()).unwrap(),
        job_before
    );
    // A legitimately empty completed list clears only its account's membership.
    assert_eq!(refresh(&mut db, "a", vec![]), vec![other.clone()]);
    drop(db);
    let db = temp.db();
    assert_eq!(db.conversations(None).unwrap(), vec![other]);
    assert_eq!(db.conversation("a", "kept").unwrap(), updated);
    assert_eq!(db.config("a", "removed").unwrap(), config);
    assert_eq!(
        db.messages("a", "removed", 10, None, None).unwrap(),
        vec![message]
    );
    assert_eq!(
        serde_json::to_value(db.jobs(10).unwrap()).unwrap(),
        job_before
    );
    for mode in [ReadMode::History, ReadMode::Incremental] {
        assert_eq!(
            db.checkpoint(&removed, &mode).unwrap().cursor.as_deref(),
            Some("saved-progress")
        );
    }
    let path = db
        .media("a", "removed", None)
        .unwrap()
        .remove(0)
        .path
        .unwrap();
    assert_eq!(fs::read(path).unwrap(), bytes);
    db.save_config(&config).unwrap();
}

#[test]
fn failed_or_invalid_pagination_preserves_the_previous_snapshot_and_identity_metadata() {
    let temp = Temp::new();
    let mut db = temp.db();
    let old = chat("a", "old");
    let other = chat("b", "old");
    refresh(&mut db, "a", vec![old.clone()]);
    refresh(&mut db, "b", vec![other.clone()]);
    db.set_state("list_complete_at", "previous-success")
        .unwrap();
    let baseline = db.conversations(None).unwrap();
    let mut changed = old.clone();
    changed.display_name = "must-not-leak".into();
    changed.kind = ConversationKind::Friend;
    let added = chat("a", "new");
    let first = || page(vec![changed.clone(), added.clone()], Some("second"), false);
    let source_error = Diagnostic::new(
        "SOURCE_FAILURE",
        "synthetic",
        "list",
        "injected page failure",
        "retry explicitly",
    );
    let cases = vec![
        (vec![first(), Err(source_error)], None, "SOURCE_FAILURE"),
        (
            vec![first(), page(vec![chat("b", "mixed")], None, true)],
            None,
            "E_SCOPE_MISMATCH",
        ),
        (
            vec![first(), page(vec![chat("a", "")], None, true)],
            None,
            "E_IDENTITY",
        ),
        (
            vec![first(), page(vec![], Some("second"), false)],
            None,
            "E_PAGE_NO_PROGRESS",
        ),
        // Longer cursor cycles must also be rejected, rather than only equal adjacent cursors.
        (
            vec![
                first(),
                page(vec![], Some("third"), false),
                page(vec![], Some("second"), false),
            ],
            None,
            "E_PAGE_NO_PROGRESS",
        ),
        (
            vec![first(), page(vec![], None, false)],
            None,
            "E_PAGE_NO_PROGRESS",
        ),
        (
            vec![first(), page(vec![], Some(""), false)],
            None,
            "E_PAGE_NO_PROGRESS",
        ),
        (
            vec![first(), page(vec![], Some("unexpected"), true)],
            None,
            "E_PAGE_NO_PROGRESS",
        ),
        (
            vec![first(), page(vec![old.clone()], None, true)],
            None,
            "E_IDENTITY",
        ),
        (
            vec![first(), page(vec![], None, true)],
            Some(report(Some("b"))),
            "E_SCOPE_MISMATCH",
        ),
        (
            vec![first(), page(vec![], None, true)],
            Some(report(None)),
            "E_IDENTITY",
        ),
    ];
    for (pages, final_report, code) in cases {
        let adapter = AdapterClient::spawn(
            factory(
                Some("a"),
                pages,
                final_report,
                Some((db.root.clone(), baseline.clone())),
            ),
            db.root.clone(),
        )
        .unwrap();
        assert_eq!(
            runtime::refresh_list(&mut db, &adapter).unwrap_err().code,
            code
        );
        assert_eq!(db.conversations(None).unwrap(), baseline);
        assert_eq!(db.conversation("a", "old").unwrap(), old);
        assert_eq!(
            db.conversation("a", "new").unwrap_err().code,
            "E_TARGET_UNKNOWN"
        );
        assert_eq!(
            db.state("list_complete_at").unwrap().as_deref(),
            Some("previous-success")
        );
    }
    for account in [None, Some(""), Some(" ")] {
        let adapter =
            AdapterClient::spawn(factory(account, vec![], None, None), db.root.clone()).unwrap();
        assert_eq!(
            runtime::refresh_list(&mut db, &adapter).unwrap_err().code,
            "E_IDENTITY"
        );
    }
    drop(db);
    let db = temp.db();
    assert_eq!(db.conversations(None).unwrap(), baseline);
    assert_eq!(
        db.state("list_complete_at").unwrap().as_deref(),
        Some("previous-success")
    );
}

#[test]
fn overlapping_identical_rows_are_deduplicated_without_promoting_unverified_identity() {
    let temp = Temp::new();
    let mut db = temp.db();
    let mut c = chat("a", "same");
    // identity_verified is a sending gate, not a requirement for displaying a source ID.
    c.identity_verified = false;
    let adapter = AdapterClient::spawn(
        factory(
            Some("a"),
            vec![
                page(vec![c.clone()], Some("next"), false),
                page(vec![c.clone()], None, true),
            ],
            None,
            None,
        ),
        db.root.clone(),
    )
    .unwrap();
    assert_eq!(
        runtime::refresh_list(&mut db, &adapter).unwrap(),
        vec![c.clone()]
    );
    assert!(!db.conversation("a", "same").unwrap().identity_verified);
}

#[test]
fn database_failure_rolls_back_membership_identity_updates_and_completion_together() {
    let temp = Temp::new();
    let mut db = temp.db();
    let old = chat("a", "old");
    let other = chat("b", "old");
    refresh(&mut db, "a", vec![old.clone()]);
    refresh(&mut db, "b", vec![other.clone()]);
    db.set_state("list_complete_at", "previous-success")
        .unwrap();
    db.conn.execute_batch("CREATE TRIGGER fail_roster BEFORE INSERT ON conversation_roster WHEN NEW.id='bad' BEGIN SELECT RAISE(ABORT,'synthetic storage failure'); END;").unwrap();
    let mut changed = old.clone();
    changed.display_name = "changed".into();
    let adapter = AdapterClient::spawn(
        factory(
            Some("a"),
            vec![page(vec![changed, chat("a", "bad")], None, true)],
            None,
            None,
        ),
        db.root.clone(),
    )
    .unwrap();
    assert_eq!(
        runtime::refresh_list(&mut db, &adapter).unwrap_err().code,
        "E_DATABASE"
    );
    assert_eq!(db.conversations(None).unwrap(), vec![old.clone(), other]);
    assert_eq!(db.conversation("a", "old").unwrap(), old);
    assert_eq!(
        db.conversation("a", "bad").unwrap_err().code,
        "E_TARGET_UNKNOWN"
    );
    assert_eq!(
        db.state("list_complete_at").unwrap().as_deref(),
        Some("previous-success")
    );
}

#[test]
fn version_one_cache_migrates_once_and_restart_does_not_resurrect_retired_candidates() {
    let temp = Temp::new();
    let mut db = temp.db();
    let old = chat("a", "legacy");
    let other = chat("b", "legacy");
    db.save_conversations(&[old.clone(), other.clone()])
        .unwrap();
    db.save_config(&ConversationConfig::new(old.clone()))
        .unwrap();
    let config = db.config("a", "legacy").unwrap();
    // Construct the previous version's on-disk schema, without using a real data directory.
    db.conn
        .execute_batch("DROP TABLE conversation_roster; PRAGMA user_version=1;")
        .unwrap();
    drop(db);
    let mut db = temp.db();
    assert_eq!(
        db.conversations(None).unwrap(),
        vec![old.clone(), other.clone()]
    );
    assert_eq!(db.config("a", "legacy").unwrap(), config);
    assert_eq!(
        db.conn
            .pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        3
    );
    assert!(db.state("list_complete_at").unwrap().is_none());
    // Merely persisting an identity after migration cannot invent current list membership.
    db.save_conversations(&[chat("a", "identity-only")])
        .unwrap();
    assert!(db.conversations(Some("identity-only")).unwrap().is_empty());
    refresh(&mut db, "a", vec![]);
    drop(db);
    for _ in 0..2 {
        let db = temp.db();
        assert_eq!(db.conversations(None).unwrap(), vec![other.clone()]);
        assert_eq!(db.conversation("a", "legacy").unwrap(), old);
        assert_eq!(db.config("a", "legacy").unwrap(), config);
    }
    // A retired identity can legitimately re-enter through a later complete snapshot.
    let mut db = temp.db();
    assert_eq!(refresh(&mut db, "a", vec![old.clone()]), vec![old, other]);
}

#[test]
fn injected_cli_list_cached_and_select_share_the_current_roster() {
    let temp = Temp::new();
    {
        let mut db = temp.db();
        refresh(&mut db, "a", vec![chat("a", "retired")]);
    }
    // Execute the real command dispatch with a synthetic adapter. No real source or CLI
    // subprocess is invoked, and offline commands must never initialize an adapter.
    cli::execute_with_sources(
        Cli {
            data_dir: temp.0.clone(),
            command: Command::List {
                cached: false,
                search: None,
            },
        },
        factory(
            Some("a"),
            vec![page(vec![chat("a", "current")], None, true)],
            None,
            None,
        ),
        Box::new(|_| panic!("unexpected database source initialization")),
    )
    .unwrap();
    for command in [
        Command::List {
            cached: true,
            search: None,
        },
        Command::List {
            cached: true,
            search: Some("retired".into()),
        },
        Command::Select {
            search: Some("current".into()),
            index: Some(1),
        },
    ] {
        cli::execute_with_sources(
            Cli {
                data_dir: temp.0.clone(),
                command,
            },
            Box::new(|| panic!("offline command initialized Windows")),
            Box::new(|_| panic!("offline command initialized a database source")),
        )
        .unwrap();
    }
    let error = cli::execute_with_sources(
        Cli {
            data_dir: temp.0.clone(),
            command: Command::Select {
                search: Some("retired".into()),
                index: Some(1),
            },
        },
        Box::new(|| panic!("select initialized Windows")),
        Box::new(|_| panic!("select initialized a database source")),
    )
    .unwrap_err();
    assert_eq!(error.code, "E_LIST_EMPTY");
    let db = temp.db();
    assert_eq!(db.conversations(None).unwrap(), vec![chat("a", "current")]);
    let configs = db.configs().unwrap();
    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0].conversation, chat("a", "current"));
    assert!(!configs[0].auto_reply);
    assert_eq!(
        db.conversation("a", "retired").unwrap(),
        chat("a", "retired")
    );
}
