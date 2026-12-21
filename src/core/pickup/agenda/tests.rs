use super::*;
use crate::{core::config::DatabaseSettings, domain::Conversation};
use std::{fs, io::Write};

const PROJECT: &str = "示例大学星辰桥";
const USER: &str = "test-owner";
pub(super) struct Local(PathBuf);
impl Drop for Local {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn account(id: &str) -> Account {
    serde_json::from_value(json!({"ilink_bot_id":"b1","ilink_user_id":id,"base":"https://example.invalid","token":"fixture"})).unwrap()
}

pub(super) fn fixture() -> (Local, Store, Access) {
    let tmp = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(".tmp/tests")
        .join(format!(
            "owner-agenda-{}-{:016x}",
            std::process::id(),
            getrandom::u64().unwrap()
        ));
    let guard = Local(tmp.clone());
    let dir = tmp.join("agenda");
    fs::create_dir_all(&dir).unwrap();
    let mut db = Store::open(&tmp).unwrap();
    db.save_source_config(&SourceConfig::Database(DatabaseSettings {
        expected_account_id: USER.into(),
        db_storage_root: tmp.join("empty"),
        cache_root: tmp.join("cache"),
        key_env: "NOT_USED".into(),
        key_file: None,
        image_decoder: None,
        max_file_bytes: 10000,
    }))
    .unwrap();
    let roster = vec![
        ("g1", ConversationKind::Group),
        ("g2", ConversationKind::Group),
        ("c", ConversationKind::Group),
        ("p", ConversationKind::Friend),
    ]
    .into_iter()
    .map(|(id, kind)| Conversation {
        account_id: USER.into(),
        id: id.into(),
        display_name: id.into(),
        kind,
        identity_verified: true,
    })
    .collect::<Vec<_>>();
    db.replace_conversation_list(USER, &roster).unwrap();
    let targets = json!([{"account":USER,"chat":"g1","kind":"group"},{"account":USER,"chat":"g2","kind":"group"},{"account":USER,"chat":"p","kind":"direct"}]);
    let binding = json!({"name":PROJECT,"account":USER,"since":"2026-10-21T00:00:00+08:00","enabled":true,"targets":targets});
    fs::write(
        dir.join("project-sources.json"),
        json!({"projects":[binding]}).to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("subscriptions.json"),
        json!([{"chat":"c","account":USER}]).to_string(),
    )
    .unwrap();
    let mut snap = binding.clone();
    snap["project"] = json!(PROJECT);
    snap["refresh_state"] = json!("updated");
    snap["updated"] = json!("2026-12-13T09:00:00+08:00");
    snap["changes_current"] = json!(true);
    snap["changes"] = json!([]);
    let mine = json!({"id":"a".repeat(64),"account":USER,"project":PROJECT,"title":"本周周报","date":null,"ownership":"mine","evidence_status":"open",
        "origins":[{"account":USER,"conversation_id":"g1","message_id":"msg1","source":"请汇总本周进度","excerpt":"请汇总本周进度","group":"组内","sent_at":"11-26"}],
        "requirements":["按组员拆分"],"next_step":"收集材料","collection_deadlines":[{"date":"2026-11-26","role":"收材料"}],
        "work_notes":[{"account":USER,"conversation_id":"p","message_id":"msg2","sender":"同伴甲","text":"已完成校对。下周整理设计图。"}]});
    let mut other = mine.clone();
    other["id"] = json!("b".repeat(64));
    other["title"] = json!("会议纪要");
    other["ownership"] = json!("review");
    let today: String = db
        .conn
        .query_row("select date('now','+8 hours')", [], |r| r.get(0))
        .unwrap();
    let event = json!({"id":"v1","title":"课设检查","category":"安排","date":today,"time":"10:00","group":"作业群",
        "origins":[{"account":USER,"conversation_id":"c","message_id":"event1"}]});
    let mut unauthorized = event.clone();
    unauthorized["title"] = json!("不属于已选来源");
    unauthorized["origins"][0]["conversation_id"] = json!("other");
    fs::write(dir.join("agenda.json"),json!({"updated":"2026-12-13 09:00","project_tasks":[other,mine],"project_snapshots":[snap],
        "events":[event,unauthorized],"sources":[{"read_completed":true}]}).to_string()).unwrap();
    let grant = Access::grant(
        &db,
        &account("owner"),
        vec![PROJECT.into()],
        true,
        true,
        true,
    )
    .unwrap();
    (guard, db, grant)
}

fn text(value: Result<Response>) -> String {
    match value.unwrap() {
        Response::Text(t) => t,
        _ => panic!("unexpected file"),
    }
}
fn reply(cursor: &mut Cursor, db: &Store, access: &Access, msg: &str) -> Result<Response> {
    cursor
        .answer(db, msg, Some(access), true)
        .expect("not recognized")
}

#[test]
fn phone_calendar_uses_the_same_span_as_the_sidebar() {
    let (_tmp,db,access)=fixture();
    let mut snap=Snapshot::load(&db).unwrap();
    snap.today="2027-01-01".into();
    snap.tomorrow="2027-01-02".into();
    let event=&mut snap.all["events"][0];
    event["date"]=json!("2026-12-30");
    event["end_date"]=json!("2027-01-02");
    event["time"]=json!("09:30");
    event["location"]=json!("教学楼");
    event["conditions"]=json!(["请提前签到"]);
    let mut blocked=event.clone();
    blocked["origins"][0]["conversation_id"]=json!("other");
    blocked["title"]=json!("隐藏活动");
    let mut expired=event.clone();
    expired["title"]=json!("过去的任务");
    expired["end_date"]=json!("2026-12-31");
    let mut invalid=event.clone();
    invalid["title"]=json!("时间错误");
    invalid["end_date"]=json!("2027-02-30");
    snap.all["events"].as_array_mut().unwrap().extend([blocked,expired,invalid]);
    for days in [query::Days::Today,query::Days::Tomorrow] {
        let response=snap.calendar(&access,days).unwrap();
        assert!(response.contains("2026/12/30 09:30 至 2027/01/02 · 安排 · 课设检查 · 教学楼"));
        assert!(response.contains("请提前签到"));
        assert!(!response.contains("00:00")&&!response.contains("过去")&&!response.contains("错误")&&!response.contains("隐藏"));
    }
    snap.all["events"][0]["end_time"]=json!("11:30");
    assert!(snap.calendar(&access,query::Days::Tomorrow).unwrap().contains("2027/01/02 11:30"));
    snap.all["events"][0]["date"]=json!("2027-01-02");
    assert!(snap.calendar(&access,query::Days::Tomorrow).unwrap().contains("09:30–11:30"));
    assert!(!snap.calendar(&access,query::Days::Today).unwrap().contains("课设检查"));
}

#[test]
fn image_bursts_do_not_hide_the_request_or_merge_other_senders() {
    let image=json!({"account":"a","conversation_id":"c","message_kind":"image",
        "outer_direction":"outgoing","outer_sender_id":"u","outer_timestamp_ms":1000});
    let mut other=image.clone();other["outer_sender_id"]=json!("guest");
    let mut rows=vec![json!({"source":"请发演示图片"}),json!({"excerpt":"好的晚点发"}),other];
    rows.extend((1..=5).map(|i| {let mut row=image.clone();row["message_id"]=json!(i.to_string());row}));
    rows.push(json!({"excerpt":"如下图"}));
    let lines=evidence_lines(&rows);
    assert_eq!(lines.len(),5);
    assert!(lines[0].ends_with("如下图"));
    assert!(lines[1].ends_with("图片 × 5") && lines[2].ends_with("图片 × 1"));
    assert!(lines[3].ends_with("好的晚点发") && lines[4].ends_with("请发演示图片"));
    for (input,expected) in [("竞赛 · 代码","代码"),("竞赛服务号","竞赛服务号"),("竞赛 · ","竞赛 · ")]{
        assert_eq!(task_name(&json!({"project":"竞赛","title":input})),expected)
    }
}

#[test]
fn sidebar_is_a_separate_owner_grant_and_never_runs_from_a_fixture() {
    use super::super::Session;
    let (_tmp, db, scope) = fixture();
    let mut legacy = serde_json::to_value(&scope).unwrap();
    legacy.as_object_mut().unwrap().remove("sidebar");
    let old: Access = serde_json::from_value(legacy).unwrap();
    let mut session = Session::default();
    let mut ask = |grant: Option<&Access>, cmd: &str, apply: bool| {
        text(session.dispatch(&db, &[], cmd, grant, apply))
    };
    for denied in [None, Some(&old), Some(&scope)] {
        assert!(ask(denied, "启动微信侧栏", true).contains("没有电脑侧栏权限"));
    }
    let mut allowed = scope.with_sidebar(true);
    assert!(ask(Some(&allowed), "启动微信侧栏", false).contains("仅预览"));
    assert!(ask(Some(&allowed), "启动微信侧栏", true).contains("未能核实"));
    assert!(ask(Some(&allowed), "暂停助手", true).contains("已暂停"));
    assert!(ask(Some(&allowed), "启动微信侧栏", true).contains("已暂停"));
    assert!(ask(Some(&allowed), "继续助手", true).contains("恢复"));
    allowed.account = "not-current".into();
    assert!(ask(Some(&allowed), "微信侧栏状态", true).contains("没有电脑侧栏权限"));
}

#[test]
fn consecutive_days_are_not_file_requests_and_class_grants_stay_distinct() {
    let (_tmp, db, access) = fixture();
    let mut cursor = Cursor::default();
    let snap = Snapshot::load(&db).unwrap();
    for command in ["今天和明天的日程", "帮我看下今明两天有什么安排？", "查一下今天、明天的安排"] {
        let text = text(reply(&mut cursor, &db, &access, command));
        assert!(text.contains(&snap.today) && text.contains(&snap.tomorrow));
        assert!(text.contains("课设检查") && !text.contains("不属于已选来源"));
        assert!(matches!(cursor.data_use(command, Some(&access)), DataUse::Daily { classes: true, .. }));
    }
    assert!(cursor.answer(&db, "课程里今天和明天的安排文稿", Some(&access), true).is_none());
    assert!(text(reply(&mut cursor, &db, &access, "请帮我查一下明天的日程")).contains(&snap.tomorrow));
    let mut legacy = serde_json::to_value(access.clone().with_chat(true, false).unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("class_query");
    let old: Access = serde_json::from_value(legacy).unwrap();
    assert!(old.chat_query && !old.class_query);
    for request in ["分组表在哪个群？", "查班群聊天 分组", "测验改到哪天？"] {
        for grant in [Some(&old), None] {
            assert_eq!(cursor.answer(&db,request,grant,false).unwrap().err().unwrap().code,
                       "E_OWNER_CLASS_QUERY_DISABLED");
        }
        assert!(matches!(cursor.data_use(request, Some(&old)), DataUse::Classes));
    }
    let class = access.clone().with_class_query(true).unwrap();
    assert!(class.class_query && !class.chat_query && !class.export);
    let mut no_classes = access;
    no_classes.classes.clear();
    assert!(no_classes.with_class_query(true).is_err());
}


#[test]
fn missing_or_ambiguous_chat_target_never_falls_through_to_a_file_search() {
    let (_tmp,db,mut scope)=fixture();
    scope.chat_query=true;
    scope.projects.insert("另一个星辰桥".into(),scope.projects[PROJECT].clone());
    let mut cursor = Cursor::default();
    for access in [None,Some(&scope)] {
        let result = cursor.answer(&db,"总结星辰桥昨天的聊天 周报",access,false).expect("owned by chat");
        assert_eq!(result.err().unwrap().code,"E_OWNER_CHAT_SCOPE");
    }
    assert!(cursor.answer(&db,"把小李讲图形原理的文稿发给我", Some(&scope),false).is_none());
}

#[test]
fn submitted_is_not_an_open_action_or_an_acceptance() {
    let (_temp, db, access) = fixture();
    let path = db.root.join("agenda/agenda.json");
    let mut agenda: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let report = &mut agenda["project_tasks"][1];
    report["evidence_status"] = json!("submitted");
    report["submitted_at"] = json!("2026-11-30 13:27 +08:00");
    let mut relayed = report.clone();
    relayed["id"] = json!("c".repeat(64));
    relayed["title"] = json!("整理问题清单");
    relayed["submission_kind"] = json!("relayed");
    relayed["tested_by"] = json!("小林");
    relayed["submitted_at"] = json!("2026-12-11 20:34 +08:00");
    agenda["project_tasks"].as_array_mut().unwrap().push(relayed);
    fs::write(&path, agenda.to_string()).unwrap();
    let mut cursor = Cursor::default();
    let list = text(reply(&mut cursor, &db, &access, "星辰桥已提交"));
    assert!(list.contains("1. 整理问题清单") && list.contains("2026-12-11 20:34"));
    assert!(list.contains("本人转交，小林测试") && list.contains("2. 本周周报"));
    assert!(!list.contains("会议纪要") && !list.contains("已验收"));
    let detail = text(reply(&mut cursor, &db, &access, "1"));
    assert!(detail.contains("整理问题清单") && !detail.contains("本周周报"));
    assert!(text(reply(&mut cursor, &db, &access, "星辰桥已验收")).contains("已验收 · 0 项"));
    let pending = text(reply(&mut cursor, &db, &access, "星辰桥还有哪些事没做，先准备第一项"));
    assert!(pending.contains("会议纪要") && !pending.contains("问题清单"));
    for (q, expected) in [
        ("请准备星辰桥问题清单底稿", Operation::Prepare),
        ("准备星辰桥演示截图和说明底稿", Operation::Prepare),
        ("请准备星辰桥的现场演练工作底稿", Operation::Prepare),
        ("星辰桥演示截图原话", Operation::Detail),
        ("准备星辰桥的现场演练底稿？", Operation::Detail),
        ("星辰桥问题清单底稿？", Operation::Detail),
        ("星辰桥周报已交了吗", Operation::Filtered(Status::Submitted)),
    ] {
        let req=Intent::parse(q,Some(&access),"").unwrap();
        assert_eq!(req.operation,expected);
        if q.contains("现场演练") {assert_eq!(req.subject,"现场演练");}
    }
    for text in ["准备星辰桥项目的现场演练底稿吗","请勿准备星辰桥演示截图工作底稿","准备星辰桥上周的述职底稿\n前面是问题"] {
        assert!(!Intent::parse(text,Some(&access),"").is_some_and(|r|r.operation==Operation::Prepare));
    }
    assert!(!db.root.join("agenda/工作底稿").exists());
    assert!(!db.root.join("agenda/project-task-actions.json").exists());
}

#[test]
fn grant_is_bound_to_bot_and_source_and_changing_roster_does_not_break_files() {
    let (_tmp, db, scope) = fixture();
    save_access(&db, Some(&scope)).unwrap();
    assert!(load_access(&db, &account("owner")).unwrap().is_some());
    assert!(load_access(&db, &account("stranger")).unwrap().is_none());
    let mut c = Cursor::default();
    let today = text(reply(&mut c, &db, &scope, "今天的日程"));
    assert!(today.contains("课设检查") && !today.contains("不属于已选来源"));
    let list = text(reply(&mut c, &db, &scope, "星辰桥还有哪些事没做"));
    assert!(
        list.contains("1. 本周周报") && list.contains("2. 会议纪要") && list.contains("归属待核对")
    );
    let detail = text(reply(&mut c, &db, &scope, "1"));
    assert!(
        detail.contains("请汇总本周进度")
            && detail.contains("2026-11-26 收集")
            && detail.contains("交付期限待核对")
    );
    let dir = directory(&db).unwrap();
    let mut p = load_json(&dir, "project-sources.json").unwrap();
    p["projects"][0]["targets"][0]["chat"] = json!("another");
    fs::write(dir.join("project-sources.json"), p.to_string()).unwrap();
    assert_eq!(
        reply(&mut c, &db, &scope, "准备第一项").err().unwrap().code,
        "E_OWNER_AGENDA_SCOPE"
    );
    assert!(
        c.answer(&db, "把图形原理的文稿发给我", Some(&scope), true)
            .is_none()
    );
    save_access(&db, None).unwrap();
    assert!(load_access(&db, &account("owner")).unwrap().is_none());
}

#[test]
fn old_menu_must_not_turn_into_a_different_action() {
    let (_tmp, db, scope) = fixture();
    let mut c = Cursor::default();
    let warning = text(reply(&mut c, &db, &scope, "星辰桥会议纪要准备底稿"));
    assert!(warning.contains("不能确认"));
    let _ = text(reply(&mut c, &db, &scope, "星辰桥"));
    c.at -= MAX_AGE;
    assert_eq!(
        reply(&mut c, &db, &scope, "今天处理1").err().unwrap().code,
        "E_OWNER_TASK_STALE"
    );
    let _ = text(reply(&mut c, &db, &scope, "星辰桥"));
    let f = db.root.join("agenda/agenda.json");
    let mut file = fs::OpenOptions::new().append(true).open(f).unwrap();
    file.write_all(b"\n").unwrap();
    drop(file);
    assert_eq!(
        reply(&mut c, &db, &scope, "认领2").err().unwrap().code,
        "E_OWNER_TASK_STALE"
    );
    assert!(!db.root.join("agenda/project-task-actions.json").exists());
    assert!(!db.root.join("agenda/工作底稿").exists());
    assert!(c.answer(&db, "他说取消任务1", Some(&scope), true).is_none());
    let mut limited = scope.clone();
    limited.edit = false;
    limited.prepare = false;
    let _ = text(reply(&mut c, &db, &limited, "星辰桥"));
    assert_eq!(
        reply(&mut c, &db, &limited, "认领第2项")
            .err()
            .unwrap()
            .code,
        "E_OWNER_ACTION_DENIED"
    );
    assert_eq!(
        reply(&mut c, &db, &limited, "星辰桥周报底稿")
            .err()
            .unwrap()
            .code,
        "E_OWNER_ACTION_DENIED"
    );
}

#[test]
fn owner_command_uses_real_work_script_preserves_edits_and_checks_status() {
    let (_tmp, db, scope) = fixture();
    let mut c = Cursor::default();
    let ask = "星辰桥还有哪些事没做，先准备第一项";
    assert_eq!(
        c.answer(&db, ask, Some(&scope), false)
            .unwrap()
            .err()
            .unwrap()
            .code,
        "E_OWNER_PREVIEW"
    );
    let Response::Prepared { name, bytes, .. } = reply(&mut c, &db, &scope, ask).unwrap() else {
        panic!("missing work")
    };
    assert!(name.contains("周报"));
    let path = db
        .root
        .join("agenda/工作底稿")
        .join(format!("{}.txt", "a".repeat(64)));
    assert_eq!(bytes, fs::read(&path).unwrap());
    let body = String::from_utf8(bytes).unwrap();
    assert!(body.contains("同伴甲") && body.contains("校对") && body.contains("msg2"));
    let mut out = fs::OpenOptions::new().append(true).open(&path).unwrap();
    out.write_all("人工补充，不可覆盖\n".as_bytes()).unwrap();
    drop(out);
    let edited = fs::read(&path).unwrap();
    let Response::Prepared { bytes, .. } = reply(&mut c, &db, &scope, "准备第一项").unwrap()
    else {
        panic!("missing work")
    };
    assert_eq!(bytes, edited);
    for (action, expected) in [
        ("明天处理1", "动手"),
        ("标为已提交1", "已提交"),
        ("重开1", "我负责"),
        ("标为已完成1", "已完成"),
    ] {
        assert!(
            text(reply(&mut c, &db, &scope, action)).contains(expected),
            "{action}"
        );
    }
    let after = text(reply(&mut c, &db, &scope, "星辰桥"));
    assert!(!after.contains("本周周报") && after.contains("会议纪要"));
    assert!(text(reply(&mut c, &db, &scope, "认领第1项")).contains("我负责"));
}

#[test]
fn timeline_edits_preserve_collection_and_recheck_waiting_item() {
    let (_tmp, db, scope) = fixture();
    let mut c = Cursor::default();
    let _ = text(reply(&mut c,&db,&scope,"星辰桥"));
    for (msg, expected) in [
        ("安排第1项到2099-01-02","2099-01-02"),
        ("延后1 2099-02-03","2099-02-03"),
        ("截止第1项 2099-02-10 17:00","2099-02-10 17:00"),
        ("等材料1 同伴 到场名单 2099-02-02","同伴 到场名单 2099-02-02"),
        ("查看1","收集组员材料"),
        ("查看1","待收 1 · 同伴 到场名单"),
        ("已收到1 1","已从待收材料"),
        ("清除截止1","交付期限待核对"),
    ] {
        let result=reply(&mut c, &db, &scope, msg);
        if let Err(e) = result.as_ref(){ panic!("{msg}: {}", e.code); }
        let response=text(result);
        assert!(response.contains(expected),"{msg} -> {response}");
    }
    assert!(!text(reply(&mut c,&db,&scope,"查看1")).contains("待收 1"));
    let prior = fs::read(db.root.join("agenda/project-task-actions.json")).unwrap();
    for invalid in ["延后1 2099-02-01", "截止1 2099-02-29"] {
        let _ = text(reply(&mut c, &db, &scope, "星辰桥周报"));
        assert_eq!(reply(&mut c, &db, &scope, invalid).err().unwrap().code,"E_OWNER_ACTION_DATE");
    }
    let _ = text(reply(&mut c, &db, &scope, "星辰桥"));
    for input in ["认领2？","准备1？","星辰桥谁在准备周报","星辰桥周报底稿？"] {
        let answer=reply(&mut c,&db,&scope,input);
        assert!(matches!(answer,Ok(Response::Text(_))));
    }
    for raw in ["安排1 2026-12-13？","等材料1 -Action 计划","已收到1 0", "截止1 2099-12-31 24:30", "认领+1"] {
        assert!(change::parse(raw).is_none());
    }
    assert_eq!(prior,fs::read(db.root.join("agenda/project-task-actions.json")).unwrap());
    assert!(!db.root.join("agenda/工作底稿").exists());
}

#[test]
fn local_only_selection_does_not_leak_into_project_or_change_list() {
    let (_tmp,db,scope)=fixture();
    let scope=scope.with_chat(true,false).unwrap();
    let path=db.root.join("agenda/agenda.json");
    let mut doc: Value=serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let id="d".repeat(64);
    let task=json!({"account":USER,"id":id,"project":PROJECT,"source_kind":"selected","material_id":"c".repeat(64),
        "selection_mode":"message_ids","conversation_id":"p","message_id":"m3","title":"额外资料","ownership":"mine",
        "evidence_status":"open","origins":[{"account":USER,"conversation_id":"p","message_id":"m3","source":"私密摘要"}]});
    doc["project_tasks"].as_array_mut().unwrap().push(task.clone());
    doc["project_snapshots"][0]["changes"]=json!([{"title":"额外资料","task_id":id,"detail":"私密摘要"}]);
    fs::write(&path,doc.to_string()).unwrap();
    let mut c=Cursor::default();
    for msg in ["星辰桥", "星辰桥变化", "我的待办", "今天的日程"] {
        let r=text(reply(&mut c,&db,&scope,msg));
        assert!(!r.contains("额外资料") && !r.contains("私密摘要"));
    }
    scope.allow_created(&db,&task).unwrap();
    assert!(text(reply(&mut c,&db,&scope,"星辰桥")).contains("额外资料"));
    assert!(text(reply(&mut c,&db,&scope,"我的待办")).contains("额外资料"));
    let mut new_grant=scope.clone();
    new_grant.revision="another".into();
    assert!(!text(reply(&mut c,&db,&new_grant,"星辰桥")).contains("额外资料"));
    assert!(!text(reply(&mut c,&db,&new_grant,"我的待办")).contains("额外资料"));
    doc["project_tasks"][2]["origins"][0]["source"]=json!("替换");
    fs::write(&path,doc.to_string()).unwrap();
    assert!(!text(reply(&mut c,&db,&scope,"星辰桥变化")).contains("额外资料"));
}

#[test]
fn daily_prioritizes_my_actual_deadline_and_keeps_class_choices_separate() {
    let (_tmp, db, scope) = fixture();
    let mut snap = Snapshot::load(&db).unwrap();
    let report = &mut snap.all["project_tasks"][1];
    report["personal"] = json!({"ownership":"mine","status":"open","date":null,
        "planned_date":snap.today,"waiting_for":[{"person":"小林","material":"清单","date":snap.today}],
        "next_step":"按人核对进展"});
    let mut tasks = vec![];
    for (id, title, status, due) in [
        ("c", "到期修订", "open", "2001-01-01"),
        ("d", "上周周报", "submitted", "2001-01-02"),
        ("e", "已交关闭", "accepted", "2001-01-02"),
        ("f", "明日动手", "open", "2099-02-01"),
        ("1", "汇总说明", "open", &snap.soon),
        ("2", "已取消活动", "cancelled", "2000-02-01"),
        ("3", "已完结活动", "completed", "2000-02-01"),
    ] {
        let mut task = report.clone();
        task["id"] = json!(id.repeat(64));
        task["title"] = json!(title);
        task["personal"] = json!({"ownership":"mine","status":status,"date":due,
            "time":"18:25","deadline_source":"manual","next_step":"检查格式"});
        if id == "f" {
            task["personal"]["planned_date"] = json!(snap.tomorrow);
        }
        task["collection_deadlines"] = json!([]);
        tasks.push(task);
    }
    snap.all["project_tasks"].as_array_mut().unwrap().extend(tasks);
    let mut optional = snap.all["events"][0].clone();
    optional["title"] = json!("摄影讲座");
    optional["category"] = json!("自愿");
    let mut review = optional.clone();
    review["title"] = json!("测验时间");
    review["category"] = json!("待确认");
    review["review_reason"] = json!("时间未定");
    let mut tomorrow = optional.clone();
    tomorrow["title"] = json!("明天集合");
    tomorrow["date"] = json!(snap.tomorrow);
    tomorrow["category"] = json!("安排");
    let mut interview = tomorrow.clone();
    interview["title"] = json!("隐藏面试");
    interview["interview"] = json!({"round":2});
    let mut direct = tomorrow.clone();
    direct["title"] = json!("隐藏私聊");
    direct["origins"][0]["conversation_id"] = json!("p");
    let events = snap.all["events"].as_array_mut().unwrap();
    events.insert(0, optional);
    events.extend([review, tomorrow, interview, direct]);
    fs::write(snap.dir.join("agenda.json"), snap.all.to_string()).unwrap();
    let mut c = Cursor::default();
    for msg in ["我的待办", "我最近有什么事没做？", "还有哪些事没做"] {
        let out = text(reply(&mut c, &db, &scope, msg));
        assert!(out.contains("逾期未交 · 示例大学星辰桥 · 到期修订"), "{out}");
        assert!(out.contains("本人补充截止 2001-01-01 18:25"));
        assert!(out.contains("等 小林 清单") && out.contains("下一步 按人核对进展"));
        assert!(out.contains("已提交，待验收 · 示例大学星辰桥 · 上周周报"));
        assert!(out.contains("交付期限待核对 · 收组员材料 2026-11-26"));
        assert_eq!(out.matches("逾期未交").count(), 1);
        assert!(out.contains("归属待核对") && out.contains("会议纪要"));
        assert!(!out.contains("已交关闭") && !out.contains("活动") && !out.contains("隐藏"));
        assert!(out.find("到期修订") < out.find("本周周报"));
        assert!(out.find("课设检查") < out.find("待确认 · 测验时间"));
        assert!(out.find("待确认 · 测验时间") < out.find("自愿参加 · 摄影讲座"));
        assert!(out.contains("时间未定") && out.contains("明天集合"));
        assert!(out.contains("回复项目名") && !out.contains("1. "));
    }
    let today = text(reply(&mut c, &db, &scope, "今天的日程"));
    assert!(today.contains("课设检查") && today.contains("本周周报"));
    assert!(today.contains("需要准备") && today.contains("汇总说明"));
    assert!(!today.contains("明天集合") && !today.contains("明日动手"));
    let tomorrow = text(reply(&mut c, &db, &scope, "明天的日程"));
    assert!(tomorrow.contains("明天集合") && tomorrow.contains("明日动手"));
    assert!(!tomorrow.contains("课设检查") && !tomorrow.contains("本周周报"));
    let both = text(reply(&mut c, &db, &scope, "今明两天的日程"));
    assert!(both.contains("本周周报") && both.contains("明日动手"));
    assert!(both.contains("课设检查") && both.contains("明天集合"));
    let list = text(reply(&mut c, &db, &scope, "项目列表"));
    assert!(list.contains(PROJECT) && !list.contains("本周周报") && !list.contains("课设检查"));
    for file in ["把我的待办.md发给我", "把明天的日程表发给我", "总结星辰桥聊天 我最近有什么事没做？"] {
        assert!(query::view(file).is_none());
    }
}

#[test]
fn daily_only_reads_requested_grants_and_degrades_without_crossing_scope() {
    let (_tmp, db, scope) = fixture();
    let projects = Access::grant(&db, &account("owner"), vec![PROJECT.into()], false, false, false).unwrap();
    let classes = Access::grant(&db, &account("owner"), vec![], true, false, false).unwrap();
    let mut c = Cursor::default();
    for msg in ["只看班群", "班群今天的日程", "只看班群，今天的日程", "今天的班级安排", "今明两天的日程，只看班群", "今天只看班群", "只看今天的班群日程"] {
        let out = text(reply(&mut c, &db, &scope, msg));
        assert!(out.contains("课设检查") && !out.contains(PROJECT));
        assert!(matches!(c.take_view_use(), Some(DataUse::Classes)));
        assert_eq!(reply(&mut c, &db, &projects, msg).err().unwrap().code, "E_OWNER_AGENDA_DISABLED");
    }
    for msg in ["只看项目", "项目待办", "只看项目今天的日程", "今天的项目安排"] {
        let out = text(reply(&mut c, &db, &scope, msg));
        assert!(out.contains("本周周报") && !out.contains("课设检查"));
        assert!(matches!(c.take_view_use(), Some(DataUse::Daily { classes: false, .. })));
        assert_eq!(reply(&mut c, &db, &classes, msg).err().unwrap().code, "E_OWNER_AGENDA_DISABLED");
    }
    let dir = directory(&db).unwrap();
    let cfg = dir.join("subscriptions.json");
    let old = fs::read(&cfg).unwrap();
    fs::write(&cfg, json!([{"account":USER, "chat":"g1"}]).to_string()).unwrap();
    for access in [&scope, &projects] {
        let out = text(reply(&mut c, &db, access, "今天的日程"));
        assert!(out.contains("本周周报") && !out.contains("课设检查"));
        let used = c.take_view_use().unwrap();
        access.recheck(&db, &used).unwrap();
        assert!(matches!(used, DataUse::Daily { classes:false, .. }));
    }
    assert!(reply(&mut c, &db, &scope, "只看班群").is_err());
    fs::write(&cfg, old).unwrap();
    fs::write(dir.join("project-task-actions.json"), "bad").unwrap();
    for access in [&classes, &scope] {
        let out = text(reply(&mut c, &db, access, "我的待办"));
        assert!(out.contains("课设检查") && !out.contains("本周周报"));
        let used = c.take_view_use().unwrap();
        access.recheck(&db, &used).unwrap();
        assert!(matches!(used, DataUse::Classes));
    }
    assert!(reply(&mut c, &db, &scope, "只看项目").is_err());
    for msg in ["我的待办", "我最近有什么事没做？", "明天的日程", "只看项目", "只看班群"] {
        assert_eq!(c.answer(&db, msg, None, false).unwrap().err().unwrap().code, "E_OWNER_AGENDA_DISABLED");
        assert!(c.take_view_use().is_none());
    }
}

#[test]
fn daily_rechecks_only_rendered_projects_and_classes_after_restart() {
    use super::super::{ROOTS, encode, load_session};
    let (_tmp, db, _) = fixture();
    let dir = directory(&db).unwrap();
    let mut config = load_json(&dir, "project-sources.json").unwrap();
    let mut doc = load_json(&dir, "agenda.json").unwrap();
    let mut extra = config["projects"][0].clone();
    extra["name"] = json!("校赛");
    config["projects"].as_array_mut().unwrap().push(extra.clone());
    extra["project"] = json!("校赛");
    extra["refresh_state"] = json!("updated");
    extra["updated"] = json!("2026-12-13");
    doc["project_snapshots"].as_array_mut().unwrap().push(extra);
    let mut task = doc["project_tasks"][1].clone();
    task["title"] = json!("另一个项目的图纸");
    task["id"] = json!("3".repeat(64));
    task["project"] = json!("校赛");
    doc["project_tasks"].as_array_mut().unwrap().push(task);
    fs::write(dir.join("agenda.json"), doc.to_string()).unwrap();
    let project_path = dir.join("project-sources.json");
    fs::write(&project_path, config.to_string()).unwrap();
    let who = account("owner");
    let scope = Access::grant(&db, &who, vec![PROJECT.into(), "校赛".into()], true, false, false).unwrap();
    save_access(&db, Some(&scope)).unwrap();
    let docs = db.root.join("docs");
    fs::create_dir(&docs).unwrap();
    let roots = file_pickup::approved_roots(&[docs]).unwrap();
    db.set_state(ROOTS, &encode(&roots).unwrap()).unwrap();
    let mut s = load_session(&db, &who).unwrap();
    s.bind_roots(&roots);
    s.bind_permissions(Some(&scope));
    for id in ["before", "after"] {
        s.pending.push_back(serde_json::from_value(json!({
            "id":id,"text":"我的待办","context":"fixture","sequence":id
        })).unwrap());
        let Some(Response::Text(out)) = s.execute_once(&db, &who, &roots, Some(&scope)).unwrap()
            else { panic!("expected agenda") };
        assert!(out.contains("本周周报") && out.contains("课设检查"));
        assert_eq!(out.contains("另一个项目的图纸"), id == "before");
        assert!(!out.contains("校赛") || id == "before");
        s = load_session(&db, &who).unwrap();
        assert!(s.agenda.take_view_use().is_none());
        assert!(s.authorized(&db, &who, &roots, &s.data_use()).unwrap());
        if id == "before" {
            config["projects"][1]["enabled"] = json!(false);
            fs::write(&project_path, config.to_string()).unwrap();
            assert!(!s.authorized(&db, &who, &roots, &s.data_use()).unwrap());
            // Drop the blocked test request without sending anything.
            s.pending.clear();
            s.execution = None;
        }
    }
    fs::write(dir.join("subscriptions.json"), "[]").unwrap();
    assert!(!s.authorized(&db, &who, &roots, &s.data_use()).unwrap());
    let project_only = text(s.dispatch(&db, &roots, "我的待办", Some(&scope), false));
    assert!(project_only.contains("本周周报") && !project_only.contains("课设检查"));
    let actual = s.agenda.take_view_use().unwrap();
    assert!(s.authorized(&db, &who, &roots, &actual).unwrap());
    config["projects"][0]["since"] = json!("2000-01-01T00:00:00+08:00");
    fs::write(&project_path, config.to_string()).unwrap();
    assert!(!s.authorized(&db, &who, &roots, &actual).unwrap());
    assert!(s.dispatch(&db, &roots, "我的待办", Some(&scope), false).is_err());
}

#[test]
fn daily_clears_old_file_and_task_numbers_before_follow_up() {
    let (_tmp, db, scope) = fixture();
    let mut session = super::super::Session::default();
    let docs = db.root.join("docs");
    for d in ["one", "two"] {
        fs::create_dir_all(docs.join(d)).unwrap();
        fs::write(docs.join(d).join("DAY11图形原理.md"), "测试文稿").unwrap();
    }
    let roots = file_pickup::approved_roots(&[docs]).unwrap();
    let out = text(session.dispatch(&db, &roots, "把DAY11图形原理的文稿发给我", Some(&scope), false));
    assert_eq!(session.options.len(), 2, "{out}");
    assert!(!session.previous_query.is_empty());
    let out = text(session.dispatch(&db, &roots, "我最近有什么事没做？", Some(&scope), true));
    assert!(out.contains("本周周报"));
    assert!(session.options.is_empty() && session.previous_query.is_empty());
    assert!(text(session.dispatch(&db, &roots, "1", Some(&scope), true)).contains("先回复项目名"));
    let list = text(session.dispatch(&db, &roots, "星辰桥", Some(&scope), true));
    assert!(list.contains("1. 本周周报"));
    let _ = text(session.dispatch(&db, &roots, "今明两天的日程", Some(&scope), true));
    assert!(session.agenda.options.is_empty() && session.agenda.project.is_empty());
    assert!(!serde_json::to_value(&session.agenda).unwrap().as_object().unwrap().contains_key("view_use"));
    assert!(session.dispatch(&db, &roots, "明天处理1", Some(&scope), true).is_err());
    assert!(session.agenda.take_view_use().is_none());
    assert!(!db.root.join("agenda/project-task-actions.json").exists());
    let _ = text(session.dispatch(&db, &roots, "星辰桥", Some(&scope), true));
    assert!(text(session.dispatch(&db, &roots, "1", Some(&scope), true)).contains("请汇总本周进度"));
}

#[test]
fn daily_uses_beijing_clock_and_reserves_room_for_the_other_authorized_source() {
    let (_tmp, db, scope) = fixture();
    let mut snap = Snapshot::load(&db).unwrap();
    snap.now = "10:00".to_owned();
    let mut task = snap.all["project_tasks"][1].clone();
    task["date"] = json!(snap.today);
    for (time, overdue) in [("9:59", true), ("10:00", false), ("", false)] {
        task["time"] = json!(time);
        let row = today::task(&snap, query::Days::Today, &task).unwrap().2;
        assert_eq!(row.contains("逾期"), overdue, "{row}");
    }
    let mut planned = task.clone();
    planned["personal"] = json!({"status":"open","ownership":"mine","planned_date":snap.today,"date":"2099-07-12"});
    task["date"] = json!(snap.tomorrow);
    assert!(today::task(&snap, query::Days::Both, &planned) < today::task(&snap, query::Days::Both, &task));
    task["evidence_status"] = json!("submitted");
    task["submitted_at"] = json!("2026-11-30 13:27 +08:00");
    task["date"] = Value::Null;
    let row = today::task(&snap, query::Days::Todos, &task).unwrap().2;
    assert!(row.contains("已提交，待验收") && row.contains("2026-11-30 13:27"));
    assert!(row.contains("收组员材料 2026-11-26") && row.contains("交付期限待核对") && !row.contains("逾期"));

    task["evidence_status"] = json!("open");
    task["date"] = json!("2000-01-01");
    for n in 10..40 {
        task["id"] = json!(format!("{n:064x}"));
        task["title"] = json!(format!("待核实的交付物{n}"));
        snap.all["project_tasks"].as_array_mut().unwrap().push(task.clone());
    }
    let event = &mut snap.all["events"][0];
    event["end_date"] = json!(snap.tomorrow);
    event["conditions"] = json!(["甲".repeat(200), "乙".repeat(200)]);
    event["location"] = json!("教学楼".repeat(60));
    snap.all["project_snapshots"][0]["refresh_state"] = json!("retained");
    fs::write(snap.dir.join("agenda.json"), snap.all.to_string()).unwrap();
    let mut c = Cursor::default();
    let out = text(reply(&mut c, &db, &scope, "今明两天的日程"));
    assert!(out.contains("上次取样 示例大学星辰桥 2026-12-13 09:00"));
    assert!(out.contains("逾期未交") && out.contains("其他事项请按项目名查看"));
    assert_eq!(out.matches("课设检查").count(), 1, "{out}");
    assert!(out.contains("参加说明") && out.chars().count() <= 1200);
}
