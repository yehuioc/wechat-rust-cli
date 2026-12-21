use super::super::super::tests::Local;
use super::*;

const DAY: i64 = 86_400_000;

fn setup() -> (Local, Store, Access) {
    let (guard, mut db, mut scope) = fixture();
    scope = scope.with_class_query(true).unwrap();
    let mut roster = db.conversations(None).unwrap();
    let class = roster.iter_mut().find(|c| c.id == "c").unwrap();
    class.display_name = "合成课程作业群".into();
    let mut next = class.clone();
    next.id = "c2".into();
    next.display_name = "合成通知群".into();
    roster.push(next);
    db.replace_conversation_list(&scope.account, &roster)
        .unwrap();
    scope.classes.insert("c2".into());
    let dir = directory(&db).unwrap();
    let mut doc = load_json(&dir, "agenda.json").unwrap();
    let subscriptions: Vec<_> = scope
        .classes
        .iter()
        .map(|id| json!({"account":scope.account,"chat":id,"kind":"group"}))
        .collect();
    fs::write(
        dir.join("subscriptions.json"),
        json!(subscriptions).to_string(),
    )
    .unwrap();
    doc["sources"] = json!([
        {"account":scope.account,"conversation_id":"c","name":"旧班群名","read_completed":true},
        {"account":scope.account,"conversation_id":"c2","read_completed":false},
        {"account":scope.account,"conversation_id":"p","scope":"interview","read_completed":true},
        {"account":scope.account,"conversation_id":"g1","scope":"project","read_completed":true}
    ]);
    fs::write(dir.join("agenda.json"), doc.to_string()).unwrap();
    save_access(&db, Some(&scope)).unwrap();
    (guard, db, scope)
}

fn query(db: &Store, scope: &Access, text: &str) -> Result<String> {
    assert!(class_request(text), "{text}");
    assert!(matches!(
        Cursor::default().data_use(text, Some(scope)),
        DataUse::Classes
    ));
    match crate::core::pickup::Session::default().dispatch(db, &[], text, Some(scope), true)? {
        Response::Text(text) => Ok(text),
        _ => panic!("class query returned a file"),
    }
}

fn file(title: &str) -> String {
    format!("<appmsg><type>6</type><title>{title}</title><url>SECRET_XML</url></appmsg>")
}

#[test]
fn separate_class_grant_and_no_project_or_file_route_collision() {
    let (_tmp, db, scope) = setup();
    assert!(!scope.chat_query);
    for raw in [
        "分组表在哪个群？",
        "班群里分组表在哪个群",
        "测验改到哪天？",
        "总结班群的聊天 数字信号处理测验还要改期吗",
        "查班群聊天 分组",
    ] {
        assert!(class_request(raw), "{raw}");
    }
    for raw in [
        "星辰桥项目分组表在哪个群？",
        "星辰桥分组表在哪个群？",
        "总结星辰桥聊天 分组表在哪个群？",
        "帮我找分组表.xlsx",
        "把分组表发给我",
        "别查班群聊天 分组",
        "查某群聊天 分组",
        "星辰桥测验改到哪天",
        "今天的日程",
        "面试改到哪天？",
    ] {
        assert!(!class_request(raw), "{raw}");
    }
    let denied = scope
        .clone()
        .with_chat(true, false)
        .unwrap()
        .with_class_query(false)
        .unwrap();
    assert_eq!(
        query(&db, &denied, "分组表在哪个群？").unwrap_err().code,
        "E_OWNER_CLASS_QUERY_DISABLED"
    );
    for name in ["合成课程", "未知群", "g1", "p"] {
        assert_eq!(
            query(&db, &scope, &format!("查班群 {name} 聊天 分组"))
                .unwrap_err()
                .code,
            "E_OWNER_CLASS_SCOPE"
        );
    }
    assert_eq!(
        query(&db, &scope, "查班群2099-11-11的聊天 分组")
            .unwrap_err()
            .code,
        "E_OWNER_CHAT_RANGE"
    );
    assert_eq!(
        query(&db, &scope, "查班群2026-11-31的聊天 分组")
            .unwrap_err()
            .code,
        "E_OWNER_CHAT_DATE"
    );
    save_access(&db, None).unwrap();
    assert_eq!(
        query(&db, &scope, "测验改到哪天？").unwrap_err().code,
        "E_OWNER_AGENDA_SCOPE"
    );
}

#[test]
fn unavailable_class_grant_cannot_fall_through_to_a_real_file_match() {
    let (_tmp, db, _scope) = setup();
    let files = db.root.join("synthetic-files");
    fs::create_dir_all(&files).unwrap();
    fs::write(files.join("分组表.md"), "NO_FILE_FALLBACK").unwrap();
    let roots = crate::core::file_pickup::approved_roots(&[files]).unwrap();
    let mut session = crate::core::pickup::Session::default();
    for text in ["分组表在哪个群？", "测验改到哪天？", "查班群聊天 分组"] {
        let err = session
            .dispatch(&db, &roots, text, None, true)
            .err()
            .unwrap();
        assert_eq!(err.code, "E_OWNER_CLASS_QUERY_DISABLED");
        assert!(session.options.is_empty());
    }
}

#[test]
fn file_locator_recovers_the_actual_group_and_does_not_replace_a_file_with_a_mention() {
    let (_tmp, mut db, scope) = setup();
    let now = now_ms();
    let mut rows = vec![
        (now - 50 * DAY, file("OLD分组表.xlsx")),
        (now - 10000, file("实验分组.xlsx")),
    ];
    for n in 1..=6 {
        rows.push((now - 10000 + n, format!("分组表问询{n}，发在哪个群？")));
    }
    rows.extend([
        (now - 20, file("推广分组表.xlsx")),
        (now - 10, file("分组表.exe")),
        (now + DAY, file("FUTURE分组表.xlsx")),
    ]);
    save(&mut db, &scope, "c", rows);
    save(
        &mut db,
        &scope,
        "c2",
        vec![(now - 1, "只提及分组表".into())],
    );
    for id in ["g1", "p"] {
        save(
            &mut db,
            &scope,
            id,
            vec![(now - 1, file("SECRET分组表.xlsx"))],
        );
    }
    for question in ["分组表在哪个群？", "班群里分组表在哪个群"] {
        let out = query(&db, &scope, question).unwrap();
        for yes in [
            "实验分组.xlsx",
            "合成课程作业群",
            "北京时间",
            "近42天",
            "未读取文件正文",
            "未读完",
        ] {
            assert!(out.contains(yes), "{yes}");
        }
        for no in [
            "SECRET",
            "推广",
            "FUTURE",
            "OLD",
            "问询",
            "只提及",
            ".exe",
            "旧班群名",
        ] {
            assert!(!out.contains(no), "{no}");
        }
    }
    for question in ["帮我查一下班群的实验分组表在哪个群？", "帮我查一下班群里的实验分组表在哪个群？", "请帮我查班级群 里的 实验分组表在哪个群里？"] {
        let requested = query(&db, &scope, question).unwrap();
        assert!(requested.contains("实验分组.xlsx"), "{question}: {requested}");
    }
    let other = query(&db, &scope, "帮我查班群里英语分组表在哪个群？").unwrap();
    assert!(!other.contains("实验分组.xlsx"));
    assert!(other.contains("未找到可核实"));
    let exact = query(&db, &scope, "查班群 合成通知群 聊天 分组").unwrap();
    assert!(exact.contains("只提及分组表") && !exact.contains("实验分组.xlsx"));
    let mention = query(&db, &scope, "班群 合成通知群里分组表在哪个群？").unwrap();
    assert!(
        mention.contains("仅文字提及")
            && mention.contains("未找到可核实的匹配文件")
            && !mention.contains("实验分组.xlsx")
    );
    let mut doc = load_json(&directory(&db).unwrap(), "agenda.json").unwrap();
    doc["sources"][0]["scope"] = json!("interview");
    fs::write(db.root.join("agenda/agenda.json"), doc.to_string()).unwrap();
    assert_eq!(
        query(&db, &scope, "查班群 合成课程作业群 聊天 分组")
            .unwrap_err()
            .code,
        "E_OWNER_CLASS_SCOPE"
    );
    assert!(
        !query(&db, &scope, "分组表在哪个群？")
            .unwrap()
            .contains("实验分组.xlsx")
    );
}

#[test]
fn class_date_can_select_a_single_archived_day_before_the_default_window() {
    let (_tmp, mut db, scope) = setup();
    let start = start_ms(&db, "2025-01-02T00:00:00+08:00").unwrap();
    save(
        &mut db,
        &scope,
        "c",
        vec![
            (start - 1, "前一天分组".into()),
            (start, "当天分组".into()),
            (start + DAY, "次日分组".into()),
        ],
    );
    let old = query(&db, &scope, "查班群 合成课程作业群 2025年1月2日的聊天 分组").unwrap();
    assert!(old.contains("当天分组") && !old.contains("前一天分组") && !old.contains("次日分组"));
    assert!(
        !query(&db, &scope, "查班群聊天 分组")
            .unwrap()
            .contains("当天分组")
    );
}

#[test]
fn only_in_scope_notices_can_support_rescheduling() {
    let (_tmp, mut db, scope) = setup();
    let now = now_ms();
    save(
        &mut db,
        &scope,
        "c",
        vec![
            (now - 49 * DAY, "OLD测验改到过期日".into()),
            (now - 10000, "数字信号处理测验改到下周三下午".into()),
            (now - 9000, "推广，测验改到周四，扫码领券".into()),
            (now - 8000, "请问测验改到周五吗？".into()),
            (now - 7000, "讲座改到周日".into()),
            (now + DAY, "FUTURE测验改到周六".into()),
        ],
    );
    for id in ["g1", "p"] {
        save(
            &mut db,
            &scope,
            id,
            vec![(now - 100, "SECRET测验改到周二".into())],
        );
    }
    for (raw, refs, valid) in [
        ("测验改到哪天？", vec![1, 2, 3, 4], true),
        (
            "总结班群的聊天 数字信号处理测验还要改期吗",
            vec![2, 3, 4],
            false,
        ),
    ] {
        let server = scoped::model_for(&db, &scope, &scope.classes, move |input| {
            assert_eq!(input["chats"].as_array().unwrap().len(), 2);
            assert_eq!(input["records"].as_array().unwrap().len(), 4);
            let body = input.to_string();
            for token in ["SECRET", "OLD", "FUTURE"] {
                assert!(!body.contains(token));
            }
            assert!(body.contains("测验") && body.contains("北京时间"));
            json!({"conclusions":[{"sources":refs,"text":"错误日期明天上午"}],"changes":[],"pending":[],"responsibilities":[]})
        });
        let result = query(&db, &scope, raw);
        server.join().unwrap();
        let out = result.unwrap();
        assert_eq!(out.contains("下周三下午"), valid);
        assert_eq!(out.contains("暂不能确定"), !valid);
        for token in ["秘密", "错误日期", "推广", "周五", "周四", "SECRET", "讲座"] {
            assert!(!out.contains(token));
        }
    }
    assert!(db.jobs(1).unwrap().is_empty());
}

#[test]
fn a_general_summary_cannot_turn_an_old_today_or_promotion_into_a_current_notice() {
    let (_tmp, mut db, scope) = setup();
    let now = now_ms();
    save(
        &mut db,
        &scope,
        "c",
        vec![
            (now - 3 * DAY, "今天下午数字信号处理测验".into()),
            (now - 2 * DAY, "推广优惠券报名".into()),
            (now - 1000, "实验安排已公布".into()),
        ],
    );
    let server = scoped::model_for(&db, &scope, &scope.classes, |_| {
        json!({"conclusions":[
        {"sources":[1],"text":"今天下午数字信号处理测验"},
        {"sources":[2],"text":"下课后报名"},
        {"sources":[3],"text":"实验安排已公布"},
        {"sources":[3],"text":"测验改到明天"}
    ],"changes":[],"pending":[],"responsibilities":[]})
    });
    let result = query(&db, &scope, "总结班群的聊天 最新通知");
    server.join().unwrap();
    let out = result.unwrap();
    assert!(out.contains("实验安排已公布"));
    for token in ["今天下午", "下课后", "改到明天", "推广"] {
        assert!(!out.contains(token));
    }
}

#[test]
fn disappearing_class_source_interrupts_an_answer_before_release() {
    let (_tmp, mut db, scope) = setup();
    save(
        &mut db,
        &scope,
        "c",
        vec![(now_ms() - 1, "测验调整到周五".into())],
    );
    let path = db.root.join("agenda/agenda.json");
    let server = scoped::model_for(&db, &scope, &scope.classes, move |_| {
        let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        doc["sources"][0]["scope"] = json!("interview");
        fs::write(path, doc.to_string()).unwrap();
        json!({"conclusions":[{"sources":[1],"text":"测验调整到周五"}],"changes":[],"pending":[],"responsibilities":[]})
    });
    let result = query(&db, &scope, "测验改到哪天？");
    server.join().unwrap();
    assert_eq!(result.unwrap_err().code, "E_OWNER_AGENDA_SCOPE");
}

#[test]
fn source_time_drives_quiz_day_and_no_revision_is_invented() {
    let (_tmp, db, _) = setup();
    let stamp = start_ms(&db, "2026-11-26T09:57:22+08:00").unwrap();
    let date = |body:&str| date::relative_day(&db, stamp,body);
    assert!(date("数字信号处理下周四测验").unwrap().starts_with("2026-12-03（周四"));
    assert!(date("本周五").unwrap().starts_with("2026-11-27"));
    assert!(date("下星期一见").unwrap().starts_with("2026-11-30"));
    for ambiguous in ["下周四或周五", "下周四改为明天", "改到周四", "推迟到下下周四", "12月11号和下周二", "大后天"] {
        assert_eq!(date(ambiguous),None,"{ambiguous}");
    }
}

#[test]
fn retrieval_keeps_the_original_when_a_later_batch_has_no_conclusion() {
    let (_tmp, mut db, scope) = setup();
    let now=now_ms();
    save(&mut db, &scope, "c", vec![
        (now - 12*DAY,"数字信号处理下周四测验，一定来上课".into()),
        (now - 11*DAY,"报名成功后不可随意取消".into()),
        (now - 10*DAY,"讲座参会登记".into()),
        (now - 8*DAY,"请问测验改到周五吗？".into()),
        (now - DAY,"开会时间调整至10点".into()),
    ]);
    let server = scoped::model_for(&db, &scope, &scope.classes, |input| {
        let data = input["records"].to_string();
        assert!(!data.contains("报名成功后不可随意取消") && !data.contains("讲座参会登记"));
        assert!(data.contains("下周四测验") && data.contains("调整至10点") && data.contains("beijing_time"));
        json!({"conclusions":[],"changes":[],"pending":[],"responsibilities":[]})
    });
    let result = query(&db,&scope,"测验改到哪天？");
    server.join().unwrap();
    let text = result.unwrap();
    assert!(text.contains("未找到能确认改期") && text.contains("下周四测验") && text.contains("周四"));
    assert!(!text.contains("周五") && !text.contains("10点"));
}
