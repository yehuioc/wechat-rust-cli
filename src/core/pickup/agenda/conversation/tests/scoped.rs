use super::*;
use crate::core::config::{ModelConfig, ReplyConfig};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};

const DAY: i64 = 86_400_000;

fn named(db: &mut Store, access: &mut Access) {
    access.chat_query = true;
    let mut roster = db.conversations(None).unwrap();
    roster
        .iter_mut()
        .find(|r| r.id == "p")
        .unwrap()
        .display_name = "Example".into();
    db.replace_conversation_list(&access.account, &roster)
        .unwrap();
    save_access(db, Some(access)).unwrap();
}

#[test]
fn calendars_use_beijing_midnight_and_one_unambiguous_year() {
    let (_tmp, db, _) = fixture();
    let day = |s: &str| start_ms(&db, &format!("{s}T00:00:00+08:00")).unwrap();
    let grant = day("2026-10-21");
    let now = day("2027-01-01") + 123;
    for (name, ymd) in [
        ("今天", "2027-01-01"),
        ("昨天", "2026-12-31"),
        ("12月11日", "2026-12-11"),
        ("12月11号", "2026-12-11"),
        ("2026-12-11", "2026-12-11"),
        ("2027年1月1日", "2027-01-01"),
    ] {
        let start = day(ymd);
        assert_eq!(
            date::range(&db, Some(name), grant, now).unwrap(),
            (start, (start + DAY).min(now + 1), Some(ymd.to_owned()))
        );
    }
    for bad in [
        "02月30日",
        "2026年2月29日",
        "2026-13-01",
        "2026-00-31",
        "2026-12-1",
        "12月",
        "-12-11",
    ] {
        assert_eq!(
            date::range(&db, Some(bad), grant, now).unwrap_err().code,
            "E_OWNER_CHAT_DATE",
            "{bad}"
        );
    }
    assert_eq!(
        date::range(&db, Some("12月11日"), day("2025-12-10"), now)
            .unwrap_err()
            .code,
        "E_OWNER_CHAT_YEAR"
    );
    assert_eq!(
        date::range(&db, Some("2026-10-21"), grant + 1, now)
            .unwrap_err()
            .code,
        "E_OWNER_CHAT_RANGE"
    );
    assert_eq!(
        date::range(&db, None, grant + 1, now).unwrap(),
        (grant + 1, now + 1, None)
    );
}

#[test]
fn weekly_questions_are_calendar_weeks_not_the_last_sync_delta() {
    let (_tmp, db, _) = fixture();
    let day = |s: &str| start_ms(&db, &format!("{s}T00:00:00+08:00")).unwrap();
    let now = day("2027-01-03") + 321;
    for (raw, from, to) in [
        ("上周", "2026-12-21", day("2026-12-28")),
        ("本周", "2026-12-28", now+1),
        ("最近七天","2026-12-28", now+1),
        ("前天","2027-01-01",day("2027-01-02")),
    ] {
        let (start,end,label) = date::range(&db,Some(raw), day("2026-10-01"),now).unwrap();
        assert_eq!((start,end),(day(from),to));
        assert!(label.unwrap().contains(from));
    }
    assert_eq!(date::range(&db,Some("上周"),day("2026-12-22"),now).unwrap_err().code,"E_OWNER_CHAT_RANGE");
    for raw in ["星辰桥项目上周有什么变化？","帮我看看星辰桥 本周有哪些进展","示例大学星辰桥最近7天的变化"] {
        let (address, lookup) = project_question(raw, PROJECT).unwrap();
        assert!(date::split(address).1.is_some());
        assert_eq!(lookup, Lookup::Progress);
    }
    for raw in ["星辰桥目前有什么要求？","星辰桥甲方最后要求周报写什么？"] {
        assert!(project_question(raw,PROJECT).is_some());
    }
    for raw in ["星辰桥项目变化","总结其他星辰桥上周内容","星辰桥周报提交了吗","星辰桥 Example 有什么要求","把星辰桥上周周报发给我"] {
        assert!(project_question(raw,PROJECT).is_none());
    }
}

#[test]
fn matching_text_is_limited_to_the_requested_day_and_chat() {
    let (_tmp, mut db, mut scope) = fixture();
    named(&mut db, &mut scope);
    let today = (now_ms() + DAY / 3).div_euclid(DAY) * DAY - DAY / 3;
    save(
        &mut db,
        &scope,
        "p",
        vec![
            (today - DAY - 1, "周报 TOO_EARLY".into()),
            (today - DAY, "周报第一条".into()),
            (today - 1, "周报最后一条".into()),
            (today, "周报今日".into()),
        ],
    );
    save(&mut db, &scope, "g1", vec![(today - 3, "周报群内".into())]);
    save(
        &mut db,
        &scope,
        "c",
        vec![(today - 4, "周报 OTHER_CHANNEL".into())],
    );
    let all = ask(&db, &scope, "查星辰桥昨天的聊天 周报").unwrap();
    assert!(all.contains("周报群内") && all.contains("最后一条") && all.contains("第一条"));
    assert!(!all.contains("今日") && !all.contains("TOO_EARLY") && !all.contains("OTHER_CHANNEL"));
    for raw in [
        "查示例大学星辰桥项目 Example 昨天的聊天记录 周报",
        "星辰桥项目Example昨天查原话 周报",
    ] {
        let one = ask(&db, &scope, raw).unwrap();
        assert!(one.contains("第一条") && one.contains("最后一条") && one.contains("Example"));
        assert!(!one.contains("今日") && !one.contains("群内") && !one.contains("TOO_EARLY"));
    }
    let result = ask(&db, &scope, "查星辰桥今天的聊天 周报").unwrap();
    assert!(result.contains("今日") && !result.contains("第一条"));
}

#[test]
fn invalid_constraints_are_consumed_as_errors_without_agenda_or_file_fallback() {
    let (_tmp, mut db, mut scope) = fixture();
    named(&mut db, &mut scope);
    save(
        &mut db,
        &scope,
        "p",
        vec![(now_ms() - 1, "周报 NEVER_EXPAND".into())],
    );
    for (input, code) in [
        ("查星辰桥2026-09-30的聊天 周报", "E_OWNER_CHAT_RANGE"),
        ("查星辰桥2099-12-11的聊天 周报", "E_OWNER_CHAT_RANGE"),
        ("总结星辰桥2026年2月29日的聊天 周报", "E_OWNER_CHAT_DATE"),
        (
            "总结星辰桥 Example 2026-11-31 的聊天 周报",
            "E_OWNER_CHAT_DATE",
        ),
        ("查星辰桥 M1ra 昨天的聊天 周报", "E_OWNER_CHAT_SCOPE"),
        ("查星辰桥 p 昨天的聊天 周报", "E_OWNER_CHAT_SCOPE"),
        ("查星辰桥 c 昨天的聊天 周报", "E_OWNER_CHAT_SCOPE"),
        ("查星辰桥 聊天伙伴 昨天的聊天 周报", "E_OWNER_CHAT_SCOPE"),
        ("查其他星辰桥聊天 周报", "E_OWNER_CHAT_SCOPE"),
        ("星辰桥 Example 群里最后怎么说 周报", "E_OWNER_CHAT_SCOPE"),
        ("查星辰桥 昨天到今天 的聊天 周报", "E_OWNER_CHAT_SCOPE"),
    ] {
        assert!(recognizes(input));
        let err = ask(&db, &scope, input).unwrap_err();
        assert_eq!(err.code, code, "{input}");
        assert!(!err.message.contains("NEVER_EXPAND"));
    }
    let mut roster = db.conversations(None).unwrap();
    roster
        .iter_mut()
        .find(|r| r.id == "c")
        .unwrap()
        .display_name = "Example".into();
    db.replace_conversation_list(&scope.account, &roster)
        .unwrap();
    assert_eq!(
        ask(&db, &scope, "查星辰桥 Example 的聊天 周报")
            .unwrap_err()
            .code,
        "E_OWNER_CHAT_SCOPE"
    );
    save_access(&db, None).unwrap();
    assert_eq!(
        ask(&db, &scope, "查星辰桥聊天 周报").unwrap_err().code,
        "E_OWNER_AGENDA_SCOPE"
    );
    assert!(db.jobs(1).unwrap().is_empty());
}

// Exercise the production answer_checked and HTTP client with only synthetic
// data. Inspect the actual projected model inputs, not just the parser result.
fn model(
    db: &Store,
    scope: &Access,
    on_request: impl FnOnce(Value) + Send + 'static,
) -> thread::JoinHandle<()> {
    model_for(db, scope, &scope.projects[PROJECT].chats, move |input| {
        on_request(input);
        json!({"conclusions":[{"sources":[1],"text":"小张"}],"changes":[],"pending":[],"responsibilities":[]})
    })
}

pub(super) fn model_for(
    db: &Store,
    scope: &Access,
    chats: &BTreeSet<String>,
    on_request: impl FnOnce(Value) -> Value + Send + 'static,
) -> thread::JoinHandle<()> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
    for chat in chats {
        let mut cfg = db.config(&scope.account, chat).unwrap();
        cfg.reply = ReplyConfig::FullModel(ModelConfig {
            endpoint: endpoint.clone(),
            api_key_env: "CARGO_PKG_NAME".into(),
            model: "fixture".into(),
            vision: false,
            system_prompt: String::new(),
            timeout_seconds: 4,
            context_messages: 0,
            max_reply_chars: 300,
        });
        db.save_config(&cfg).unwrap();
    }
    thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < until => {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(e) => panic!("loopback accept failed: {e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut len = 0;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line.trim().is_empty() {
                break;
            }
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = n.trim().parse::<usize>().unwrap();
            }
        }
        assert!((1..100000).contains(&len));
        let mut body = vec![0; len];
        reader.read_exact(&mut body).unwrap();
        let payload: Value = serde_json::from_slice(&body).unwrap();
        let content = &payload["messages"][1]["content"];
        let input: Value = serde_json::from_str(
            content
                .as_str()
                .or_else(|| content[0]["text"].as_str())
                .unwrap(),
        )
        .unwrap();
        let answer = on_request(input);
        let out = json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":answer.to_string()}}]}).to_string();
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
            out.len(),
            out
        );
    })
}

#[test]
fn projected_model_inputs_preserve_question_day_and_only_selected_chats() {
    let (_tmp, mut db, mut scope) = fixture();
    named(&mut db, &mut scope);
    let start = start_ms(&db, "2026-12-11T00:00:00+08:00").unwrap();
    save(
        &mut db,
        &scope,
        "p",
        vec![
            (start - 1, "PREVIOUS".into()),
            (start, "小张转交材料".into()),
            (start + DAY, "NEXT".into()),
        ],
    );
    save(
        &mut db,
        &scope,
        "g1",
        vec![(start + DAY - 1, "小张做测试".into())],
    );
    save(
        &mut db,
        &scope,
        "g2",
        vec![(start + 12, "小张写周报".into())],
    );
    save(
        &mut db,
        &scope,
        "c",
        vec![(start + 13, "UNAUTHORIZED".into())],
    );
    for (command, question, count) in [
        ("总结星辰桥12月11日的聊天 测试是谁做的", "测试是谁做的", 3),
        (
            "总结星辰桥 Example 2026-12-11 的聊天 谁转交了材料",
            "谁转交了材料",
            1,
        ),
        ("星辰桥项目群里最后怎么说 周报", "周报，群里最后怎么说？", 2),
    ] {
        let server = model(&db, &scope, move |input| {
            assert_eq!(input["question"], question);
            assert_eq!(input["chats"].as_array().unwrap().len(), count);
            assert_eq!(input["records"].as_array().unwrap().len(), count);
            if count != 2 {
                assert_eq!(input["since_ms"], start);
                assert_eq!(input["before_ms"], start + DAY);
            }
            let raw = input.to_string();
            assert_eq!(raw.contains("小张转交材料"), count != 2);
            assert_eq!(raw.contains("小张做测试"), count != 1);
            assert_eq!(raw.contains("小张写周报"), count != 1);
            for secret in ["PREVIOUS", "NEXT", "SECRET", "UNAUTHORIZED"] {
                assert!(!raw.contains(secret));
            }
        });
        let result = ask(&db, &scope, command);
        server.join().unwrap();
        let output = result.unwrap();
        assert!(output.contains("结论") && output.contains("小张") && !output.contains("SECRET"));
        if count != 2 {
            assert!(output.contains("2026-12-11"));
        }
        if count == 2 {
            assert!(!output.contains("Example") && output.contains("仅群聊"));
        }
    }
}

#[test]
fn changing_the_project_before_the_next_batch_discards_the_result() {
    let (_tmp, mut db, mut scope) = fixture();
    named(&mut db, &mut scope);
    let start = start_ms(&db, "2026-12-11T00:00:00+08:00").unwrap();
    save(
        &mut db,
        &scope,
        "p",
        vec![(start, "甲".repeat(5000)), (start + 1, "乙".repeat(5000))],
    );
    let path = db.root.join("agenda/project-sources.json");
    let server = model(&db, &scope, move |input| {
        assert_eq!(input["records"].as_array().unwrap().len(), 1);
        let mut source: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        source["projects"][0]["enabled"] = json!(false);
        fs::write(&path, source.to_string()).unwrap();
    });
    let outcome = ask(
        &db,
        &scope,
        "总结星辰桥 Example 2026-12-11 的聊天 谁转交了材料",
    );
    server.join().unwrap();
    assert_eq!(outcome.unwrap_err().code, "E_OWNER_AGENDA_SCOPE");
}
