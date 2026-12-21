use super::*;
use crate::{
    core::store::Store,
    domain::{Conversation, ConversationKind},
};

#[path = "filehelper.rs"]
mod filehelper;

fn chat(account: &str, id: &str, kind: ConversationKind) -> Conversation {
    Conversation {
        account_id: account.into(),
        id: id.into(),
        display_name: "同名助手".into(),
        kind,
        identity_verified: true,
    }
}

fn select(pane: &mut Pane, row: usize) {
    send(pane.ui.sessions, LB_SETCURSEL, row, 0);
    pane.command(SESSIONS, LBN_SELCHANGE);
}

fn preset(pane: &mut Pane, row: usize) {
    send(pane.ui.preset, CB_SETCURSEL, row, 0);
    pane.command(PRESET, CBN_SELCHANGE);
}

fn search(pane: &mut Pane, query: &str) {
    set_text(pane.ui.search, query);
    pane.command(SEARCH, EN_CHANGE);
}

fn wait(pane: &mut Pane, parent: HWND) {
    use std::time::{Duration, Instant};
    let end = Instant::now() + Duration::from_secs(30);
    while pane.job.is_some() {
        assert!(Instant::now() < end);
        super::super::super::assert_hidden_host(parent);
        std::thread::sleep(Duration::from_millis(10));
        pane.receive();
    }
    super::super::super::assert_hidden_host(parent);
}

#[test]
fn cached_picker_keeps_archives_and_only_offers_verified_current_sources() {
    use ConversationKind::*;
    let data = Scratch::new();
    let mut db = Store::open(&data.0).unwrap();
    db.save_conversations(&[chat("a", "retired", Group), chat("a", "old", Friend)])
        .unwrap();
    db.conn
        .execute(
            "INSERT INTO messages(account,conversation,id,ts,seq,json,observed)
        VALUES('a','retired','id',1,1,'{}',1)",
            [],
        )
        .unwrap();
    db.replace_conversation_list(
        "a",
        &[
            chat("a", "id-friend", Friend),
            chat("a", "id-group", Group),
            chat("a", "filehelper", Other),
            chat("a", "other", Other),
            Conversation {
                identity_verified: false,
                ..chat("a", "unverified", Group)
            },
        ],
    )
    .unwrap();
    db.replace_conversation_list(
        "b",
        &[
            chat("b", "id-friend", Friend),
            Conversation {
                identity_verified: false,
                ..chat("b", "filehelper", Other)
            },
        ],
    )
    .unwrap();
    db.replace_conversation_list("c", &[chat("c", "filehelper", Friend)])
        .unwrap();
    let (host, mut pane) = fixture();
    pane.data = data.0.clone();
    pane.load_sessions();
    wait(&mut pane, host.0);
    assert_eq!(pane.sessions.len(), 5, "{}", text(pane.ui.status));
    assert!(pane.sessions[0].archived && pane.sessions[0].load_kind.is_none());
    select(&mut pane, 0);
    assert!(unsafe { IsWindowEnabled(pane.ui.preview) }.as_bool());
    assert!(!control_visible(pane.ui.load_open));
    pane.command(LOAD_OPEN, BN_CLICKED);
    assert!(pane.pending_load.is_none() && pane.job.is_none());
    search(&mut pane, "同名助手");
    assert_eq!(pane.filtered.len(), 5);
    search(&mut pane, "ID-");
    assert_eq!(pane.filtered.len(), 3);
    assert!(pane.selected_session.is_none());
    select(&mut pane, 2);
    assert!(text(pane.ui.session_info).contains("私聊 · 未归档 · b"));
    search(&mut pane, "id-group");
    assert_eq!(pane.filtered.len(), 1);
    select(&mut pane, 0);
    assert!(text(pane.ui.session_info).contains("群聊 · 未归档 · a"));
    assert!(control_visible(pane.ui.load_open));
    assert!(!unsafe { IsWindowEnabled(pane.ui.preview) }.as_bool());
    pane.command(PREVIEW, BN_CLICKED);
    assert!(pane.job.is_none() && pane.request.is_none());
    search(&mut pane, "filehelper");
    assert_eq!(pane.filtered.len(), 1);
    assert!(pane.selected_session.is_none());
    pane.command(LOAD_OPEN, BN_CLICKED);
    assert!(pane.pending_load.is_none() && pane.job.is_none());
    select(&mut pane, 0);
    assert_eq!(
        pane.sessions[pane.filtered[0]].load_kind,
        Some("filehelper")
    );
    pane.command(MODEL, BN_CLICKED);
    assert!(!unsafe { IsWindowEnabled(pane.ui.model) }.as_bool());
    assert!(pane.job.is_none() && pane.page == Page::Setup);
    preset(&mut pane, 5);
    assert!(!unsafe { IsWindowEnabled(pane.ui.load_open) }.as_bool());
    pane.command(LOAD_OPEN, BN_CLICKED);
    assert!(text(pane.ui.status).contains("全部已归档") && pane.job.is_none());
    preset(&mut pane, 6);
    set_text(pane.ui.since, "2026-12-12 23:24:00");
    set_text(pane.ui.before, "2026-12-12 23:38:00");
    pane.command(LOAD_OPEN, BN_CLICKED);
    let scope = text(pane.ui.answer);
    for required in [
        "会话  filehelper",
        "账号  a",
        "同名助手",
        "刷新该会话索引",
        "不订阅、不代发",
        "2026-12-12 23:24:00（含）",
        "23:38:00（不含）",
        TIME_ZONE,
    ] {
        assert!(scope.contains(required), "{scope}");
    }
    assert!(pane.job.is_none() && control_visible(pane.ui.load_confirm));
    // A silent edit cannot broaden the scope that was displayed.
    set_text(pane.ui.before, "2026-12-13 23:38:00");
    pane.command(LOAD_CONFIRM, BN_CLICKED);
    assert!(pane.job.is_none() && pane.pending_load.is_none() && pane.selected_session.is_none());
    select(&mut pane, 0);
    pane.command(LOAD_OPEN, BN_CLICKED);
    db.replace_conversation_list(
        "a",
        &[Conversation {
            display_name: "助手新名称".into(),
            ..chat("a", "filehelper", Other)
        }],
    )
    .unwrap();
    pane.command(LOAD_CONFIRM, BN_CLICKED);
    wait(&mut pane, host.0);
    assert!(pane.answer_error && text(pane.ui.answer).contains("名称已变"));
    pane.command(BACK, BN_CLICKED);
    pane.command(REFRESH, BN_CLICKED);
    wait(&mut pane, host.0);
    assert!(pane.selected_session.is_none());
    select(&mut pane, 0);
    pane.command(LOAD_OPEN, BN_CLICKED);
    assert!(text(pane.ui.answer).contains("助手新名称"));
    db.replace_conversation_list("a", &[]).unwrap();
    pane.command(LOAD_CONFIRM, BN_CLICKED);
    assert!(pane.job.is_some() && !control_visible(pane.ui.load_confirm));
    wait(&mut pane, host.0);
    assert!(pane.answer_error && text(pane.ui.answer).contains("已不在"));
    assert!(pane.preview.is_none() && pane.output.is_none());
    assert!(db.jobs(10).unwrap().is_empty());
}

#[test]
fn range_receipt_uses_confirmed_scope_and_cannot_repopulate_after_an_edit() {
    let (host, mut pane) = fixture();
    let a = session("a", "chat", "同名");
    let b = session("b", "chat", "同名");
    deliver(&mut pane, Job::Sessions(vec![a, b]));
    select(&mut pane, 0);
    for dpi in [96, 144, 192] {
        for width in [155, 272, 420] {
            place(pane.window, 0, 0, width * dpi / 96, 420 * dpi / 96);
            pane.layout_at_dpi(dpi);
            let preview = child_rect(pane.window, pane.ui.preview);
            let load = child_rect(pane.window, pane.ui.load_open);
            assert!(load.bottom < preview.top || load.right < preview.left);
            assert!(child_rect(pane.window, pane.ui.range_info).bottom < load.top);
        }
    }
    preset(&mut pane, 2);
    pane.command(LOAD_OPEN, BN_CLICKED);
    let old = pane.pending_load.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    pane.job = Some(receiver);
    let result = || {
        Ok(export_io::LoadedRange {
            count: 1,
            gaps: 2,
            archived: true,
            preview: Ok(export_io::ExportPreview {
                total: 3,
                messages: messages(),
                truncated: false,
            }),
        })
    };
    select(&mut pane, 1);
    assert!(sender.send(Ok(Job::Loaded(old, result()))).is_ok());
    pane.receive();
    assert!(pane.page == Page::Setup && pane.preview.is_none() && pane.loaded.is_none());
    assert!(text(pane.ui.context).is_empty() && text(pane.ui.answer).is_empty());
    pane.command(LOAD_OPEN, BN_CLICKED);
    let confirmed = text(pane.ui.answer);
    assert!(confirmed.contains("账号  b"));
    let current = pane.pending_load.take().unwrap();
    deliver(&mut pane, Job::Loaded(current, result()));
    let context = text(pane.ui.context);
    assert!(context.contains("本次微信读取 1 条") && context.contains("该段归档 3 条"));
    assert!(context.contains("2 项缺口") && context.contains("不代表完整历史"));
    let req = pane.export_request(false).unwrap();
    assert!(confirmed.contains(&req.range.caption()) && req.account_id == "b");
    assert_eq!(req.selected_ids.unwrap().len(), 3);
    pane.command(BACK, BN_CLICKED);
    assert!(pane.preview.is_none() && pane.loaded.is_none() && text(pane.ui.context).is_empty());
    super::super::super::assert_hidden_host(host.0);
}

#[test]
fn hidden_range_summary_and_question_stay_on_the_exported_rows() {
    use crate::sidebar::export_actions::tests::{Fixture, serve_once};
    use serde_json::{Value, json};
    let data = Fixture::new();
    export_io::install_export_fixture(&data.0);
    let db = Store::open(&data.0).unwrap();
    db.conn.execute(
        "UPDATE messages SET json=json_set(json,'$.direction','outgoing','$.sender_name','本人昵称',
            '$.text','改到周四。') WHERE id='skip'", []
    ).unwrap();
    let (host, mut pane) = fixture();
    pane.data = data.0.clone();
    pane.load_sessions();
    wait(&mut pane, host.0);
    select(&mut pane, 0);
    preset(&mut pane, 6);
    set_text(pane.ui.since, "2025-10-09 16:53:30");
    set_text(pane.ui.before, "2025-10-09 16:53:32");
    pane.command(PREVIEW, BN_CLICKED);
    wait(&mut pane, host.0);
    assert_eq!(pane.shown, [0, 1], "{}", text(pane.ui.status));
    assert_eq!(pane.message_at(0).unwrap().id, "first");
    assert_eq!(pane.message_at(1).unwrap().id, "skip");
    assert!(pane.selected_ids().unwrap().is_empty());
    pane.command(EXPORT_RANGE, BN_CLICKED);
    wait(&mut pane, host.0);
    assert!(!pane.status_error, "{}", text(pane.ui.status));
    let export = pane.output.clone().unwrap();
    assert!(!export.checked && export.count == 2 && pane.page == Page::Preview);
    assert!(db.configs().unwrap().is_empty() && pane.job.is_none());
    assert!(!control_visible(pane.ui.add) && control_visible(pane.ui.package));
    for (width, height, dpi) in [(155, 280, 96), (272, 420, 144), (272, 660, 192)] {
        place(pane.window, 0, 0, width * dpi / 96, height * dpi / 96);
        pane.layout_at_dpi(dpi);
        pane.ensure_visible(pane.ui.model);
        let rect = |control| child_rect(pane.window, control);
        assert!(control_visible(pane.ui.summarize) && control_visible(pane.ui.ask_export));
        assert!(rect(pane.ui.search_export).right < rect(pane.ui.summarize).left);
        assert!(rect(pane.ui.summarize).right < rect(pane.ui.ask_export).left);
        assert!(rect(pane.ui.ask_export).bottom < rect(pane.ui.model).top);
        assert!(rect(pane.ui.model).bottom <= height * dpi / 96);
    }
    // Same conversation and inside the original time span, but archived later.
    db.conn.execute("INSERT INTO messages(account,conversation,id,ts,seq,json,observed)
        SELECT account,conversation,'late',ts+500,seq,
               json_set(json,'$.id','late','$.timestamp_ms',ts+500,'$.text','不属于本次选择'),observed+500
        FROM messages WHERE id='first'", []).unwrap();
    pane.command(MODEL, BN_CLICKED);
    wait(&mut pane, host.0);
    assert!(
        text(pane.ui.answer).contains("仅授权此会话"),
        "{}",
        text(pane.ui.answer)
    );
    pane.command(BACK, BN_CLICKED);
    assert!(db.configs().unwrap().is_empty() && pane.output.as_ref() == Some(&export));
    let q = "最后改到哪一天？";
    for asking in [false, true] {
        let worker = serve_once(&db, move |body| {
            let input: Value =
                serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
            assert_eq!(input["selected_only"], true);
            assert_eq!(input["records"].as_array().unwrap().len(), 2);
            assert_eq!(input["records"][0]["body"], "请查分组表 -Directory");
            assert_eq!(input["records"][1]["body"], "改到周四。");
            assert_eq!(input["records"][1]["outer_direction"], "outgoing");
            if asking {
                assert_eq!(input["question"], q);
            } else {
                assert!(input["question"].as_str().unwrap().contains("本次导出"));
            }
            json!({"conclusions":[{"text":"改到周四","sources":[2]}],"pending":[]})
        });
        if asking {
            pane.command(ASK_EXPORT, BN_CLICKED);
            assert!(pane.job.is_none() && text(pane.ui.answer).contains("本次导出的 2 条消息"));
            set_text(pane.ui.question, q);
            pane.command(QUESTION, EN_CHANGE);
            assert!(pane.job.is_none());
            pane.command(ASK, BN_CLICKED);
        } else {
            pane.command(SUMMARIZE, BN_CLICKED);
        }
        assert!(pane.job.is_some());
        wait(&mut pane, host.0);
        let answer = text(pane.ui.answer);
        assert!(
            !pane.answer_error && answer.contains("本人昵称") && answer.contains("「改到周四。」"),
            "{answer}"
        );
        assert_eq!(pane.citations.len(), 1);
        let listener = worker.join().unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        pane.command(BACK, BN_CLICKED);
        assert!(pane.output.as_ref() == Some(&export) && pane.selected_ids().unwrap().is_empty());
    }
    db.conn
        .execute(
            "UPDATE messages SET json=json_set(json,'$.direction','incoming') WHERE id='skip'",
            [],
        )
        .unwrap();
    pane.command(SUMMARIZE, BN_CLICKED);
    wait(&mut pane, host.0);
    let error = text(pane.ui.answer);
    assert!(
        pane.answer_error && error.contains("E_SUMMARY_EXPORT_CHANGED"),
        "{error}"
    );
    assert!(!error.contains("周四") && pane.citations.is_empty());
    assert!(db.jobs(10).unwrap().is_empty() && !db.config("a", "chat").unwrap().auto_reply);
}

#[test]
#[ignore = "requires matching debug wechat-cli.exe, uses an unconfigured synthetic store"]
fn filehelper_confirmation_calls_hidden_cli_and_reports_missing_synthetic_source() {
    let data = Scratch::new();
    let mut db = Store::open(&data.0).unwrap();
    db.replace_conversation_list(
        "synthetic",
        &[chat("synthetic", "filehelper", ConversationKind::Other)],
    )
    .unwrap();
    let (host, mut pane) = fixture();
    pane.data = data.0.clone();
    pane.load_sessions();
    wait(&mut pane, host.0);
    select(&mut pane, 0);
    pane.command(LOAD_OPEN, BN_CLICKED);
    assert!(pane.job.is_none());
    pane.command(LOAD_CONFIRM, BN_CLICKED);
    pane.command(LOAD_CONFIRM, BN_CLICKED);
    assert!(pane.job.is_some() && pane.pending_load.is_none());
    wait(&mut pane, host.0);
    let error = text(pane.ui.answer);
    assert!(
        pane.answer_error && error.contains("E_RANGE_TARGET") && error.contains("来源"),
        "{error}"
    );
    assert!(pane.preview.is_none() && pane.output.is_none());
    assert!(db.jobs(10).unwrap().is_empty());
}
