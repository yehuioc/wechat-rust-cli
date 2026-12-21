//! Owner-only drafting. The only output is a reply to the requesting owner.
use super::super::execution::Signal;
use super::*;
use crate::{
    core::{
        config::ReplyConfig,
        conversation_reply::{self, OwnerDraft, media_digests},
        reply::is_literal_loopback,
    },
    domain::{Conversation, Direction, Message, ReadMode},
};

fn usage() -> Diagnostic {
    issue(
        "E_OWNER_DRAFT_REQUEST",
        "请写「帮我给项目名 会话全名 起草回复 | 想说明的内容」。只返回给你核对，不会发给对方。",
    )
}

fn insufficient() -> Diagnostic {
    issue(
        "E_OWNER_DRAFT_HISTORY",
        "授权期内没有可确认的最新消息，或本机记录还没读完。请先同步这个会话，再请求起草。",
    )
}

fn model_required() -> Diagnostic {
    issue(
        "E_OWNER_DRAFT_MODEL",
        "请先为该会话明确配置并授权本机全对话模型。起草不需要开启自动回复。",
    )
}

fn stale_draft() -> Diagnostic {
    issue(
        "E_OWNER_DRAFT_CHANGED",
        "最新消息、项目范围或模型授权已变化。本次草稿已弃用，请重新起草。",
    )
}

fn parse<'a>(project: &str, text: &'a str) -> Option<Result<(&'a str, &'a str)>> {
    let text = text.trim().trim_start_matches('请').trim_start();
    let text = text
        .strip_prefix("帮我")
        .unwrap_or(text)
        .trim_start()
        .strip_prefix('给')?
        .trim_start();
    let (address, instruction) = match text.split_once(['|', '｜']) {
        Some((address, instruction)) => (address.trim_end(), instruction.trim()),
        None => (
            text.trim_end_matches(['。', '！', '!']),
            "根据最新对话，拟一条合适的回复",
        ),
    };
    let who = address.strip_suffix("起草回复")?.trim_end();
    if instruction.is_empty()
        || instruction.chars().count() > 600
        || instruction.chars().any(char::is_control)
        || who.chars().any(char::is_control)
    {
        return Some(Err(usage()));
    }
    for (at, _) in who.match_indices(char::is_whitespace) {
        let (name, chat) = who.split_at(at);
        let chat = chat.trim();
        if !chat.is_empty() && export::identifies(name, project) {
            return Some(Ok((chat, instruction)));
        }
    }
    Some(Err(usage()))
}

pub(super) fn answer(
    db: &Store,
    scope: &Access,
    name: &str,
    text: &str,
) -> Option<Result<Response>> {
    let request = parse(name, text)?;
    Some(request.and_then(|(chat, instruction)| run(db, scope, name, chat, instruction)))
}

fn resolve(db: &Store, scope: &Access, project: &str, name: &str) -> Result<Conversation> {
    let denied = || {
        issue(
            "E_OWNER_DRAFT_CHAT",
            "请使用项目内唯一、完整的会话名称。会话未授权、重名或身份无法确认时不能起草。",
        )
    };
    let binding = scope.projects.get(project).ok_or_else(changed)?;
    let mut candidates = db
        .conversations(None)?
        .into_iter()
        .filter(|c| c.account_id == scope.account && (c.display_name == name || c.id == name));
    let chat = candidates.next().ok_or_else(denied)?;
    if candidates.next().is_some()
        || chat.display_name != name
        || !chat.identity_verified
        || !binding.chats.contains(&chat.id)
        || !matches!(
            chat.kind,
            ConversationKind::Friend | ConversationKind::Group
        )
    {
        return Err(denied());
    }
    Ok(chat)
}

fn latest(db: &Store, chat: &Conversation, since: i64, before: i64) -> Result<Message> {
    let history = db.checkpoint(chat, &ReadMode::History)?;
    let incremental = db.checkpoint(chat, &ReadMode::Incremental)?;
    // A finished local traversal is not proof of all client history. The
    // source reports those two limitations even for an intact local read.
    let mut covered = false;
    for cp in [&history, &incremental] {
        if cp.cursor.is_none() && !cp.traversed_end {
            continue;
        }
        if !cp.traversed_end
            || !cp.coverage.reached_end
            || cp.coverage.gaps.iter().any(|gap| {
                !matches!(
                    gap.split(':').next(),
                    Some("SOURCE_CLIENT_LOAD_UNVERIFIED" | "SOURCE_CAPTURE_NONATOMIC")
                )
            })
        {
            return Err(insufficient());
        }
        covered |= cp.coverage.reached_start
            || cp.coverage.oldest_timestamp_ms.is_some_and(|t| t <= since);
    }
    if !covered {
        return Err(insufficient());
    }
    let message = db
        .messages(&chat.account_id, &chat.id, 1, None, None)?
        .pop()
        .ok_or_else(insufficient)?;
    if message.account_id != chat.account_id
        || message.conversation_id != chat.id
        || message.id.trim().is_empty()
        || !message
            .timestamp_ms
            .is_some_and(|t| (since..before).contains(&t))
        || match message.direction {
            Direction::Unknown => true,
            Direction::Incoming => message
                .sender_id
                .as_deref()
                .is_none_or(|s| s.trim().is_empty() || s == chat.account_id),
            Direction::Outgoing => message
                .sender_id
                .as_deref()
                .is_some_and(|s| s != chat.account_id),
        }
    {
        return Err(insufficient());
    }
    Ok(message)
}

fn draft_error(err: Diagnostic) -> Diagnostic {
    match err.code.as_str() {
        "E_MODEL_KEY" | "E_MODEL_CONFIG" => model_required(),
        "E_MODEL_CONTEXT_HOLD"
        | "E_MODEL_REVIEW"
        | "E_MODEL_VISION"
        | "E_REPLY_MATERIAL_MISSING"
        | "E_REPLY_TEXT_MISSING"
        | "E_MEDIA_PATH"
        | "E_IO" => issue(
            &err.code,
            "缺少起草所需的原话、图片或其他材料，或材料超出授权期。暂未生成候选，请先核对资料和模型读图能力。",
        ),
        code if code.starts_with("E_IMAGE_") => {
            issue(code, "起草需要的图片缺失或未能核实，请先补齐图片。")
        }
        code if code.starts_with("E_MODEL_") => {
            issue(code, "本机模型未能生成完整候选。请检查模型配置或稍后重试。")
        }
        _ => err,
    }
}

fn run(
    db: &Store,
    scope: &Access,
    project: &str,
    name: &str,
    instruction: &str,
) -> Result<Response> {
    if !scope.chat_query {
        return Err(issue(
            "E_OWNER_CHAT_DENIED",
            "起草需要项目聊天查询授权。待办或底稿权限不包含聊天内容。",
        ));
    }
    // A session can outlive the grant loaded by the caller. Authenticate it
    // before exposing any material to the model, then pin the sealed revision.
    let grant = db.state(GRANT)?;
    let saved = load_protected::<Option<Access>>(db, GRANT, ENTROPY)?
        .flatten()
        .ok_or_else(stale_draft)?;
    if !saved.chat_query
        || saved.revision != scope.revision
        || saved.owner != scope.owner
        || saved.account != scope.account
        || saved.projects.get(project) != scope.projects.get(project)
    {
        return Err(stale_draft());
    }
    let signal = Signal::read(db)?;
    if signal.mode != "running" {
        return Err(stale_draft());
    }
    let doc = Snapshot::load(db)?;
    scope.project(db, &doc, project)?;
    let chat = resolve(db, scope, project, name)?;
    let binding = scope.projects.get(project).ok_or_else(changed)?;
    let since = conversation::start_ms(db, &binding.since)?;
    let before = now_ms().saturating_add(1);
    let config = db.config(&scope.account, &chat.id)?;
    let ReplyConfig::FullModel(model) = &config.reply else {
        return Err(model_required());
    };
    if config.conversation != chat
        || config.reply_generation == 0
        || !(model.is_bundled() || is_literal_loopback(&model.endpoint))
        || config.validate().is_err()
    {
        return Err(model_required());
    }
    let target = latest(db, &chat, since, before)?;
    let media = media_digests(db, &target).map_err(draft_error)?;
    let check = |live: &Store| {
        let _read = live
            .conn
            .unchecked_transaction()
            .map_err(crate::core::store::sql_error)?;
        if Signal::read(live)? != signal
            || live.state(GRANT)? != grant
            || live.config(&scope.account, &chat.id)? != config
            || resolve(live, scope, project, name)? != chat
            || latest(live, &chat, since, before).map_err(|err| {
                if err.code == "E_OWNER_DRAFT_HISTORY" {
                    stale_draft()
                } else {
                    err
                }
            })? != target
            || media_digests(live, &target)? != media
        {
            return Err(stale_draft());
        }
        scope.project(live, &doc, project).map(|_| ())
    };
    let draft = OwnerDraft {
        since,
        before,
        instruction,
        check: &check,
    };
    let content =
        conversation_reply::generate(db, &target, &config, model, None, None, Some(&draft))
            .map_err(draft_error)?;
    scope.recheck(db, &DataUse::Project(project.to_string()))?;
    check(db).map_err(draft_error)?;
    let body = format!(
        "给「{name}」的候选回复，仅供你核对，未发给对方。\n依据项目授权期内的本机记录。\n\n{content}"
    );
    if body.chars().count() > 1200 {
        return Err(issue(
            "E_OWNER_DRAFT_LIMIT",
            "候选内容过长，未截断交付。请要求模型起草更简短的回复。",
        ));
    }
    Ok(Response::Text(body))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Local, fixture};
    use super::*;
    use crate::{
        core::config::ModelConfig,
        domain::{Coverage, MediaData, MediaQuality, MediaRef, MessageKind, MessagePage},
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
        time::{Duration, Instant},
    };

    const PROJECT: &str = "示例大学星辰桥";
    const REQUEST: &str = "帮我给星辰桥项目 Example 起草回复 | 说明材料已整理";

    fn setup() -> (Local, Store, Access, Conversation, i64) {
        let (guard, mut db, grant) = fixture();
        let scope = grant.with_chat(true, false).unwrap();
        save_access(&db, Some(&scope)).unwrap();
        let mut roster = db.conversations(None).unwrap();
        let chat = roster.iter_mut().find(|c| c.id == "p").unwrap();
        chat.display_name = "Example".into();
        let chat = chat.clone();
        db.replace_conversation_list(&scope.account, &roster)
            .unwrap();
        let since = conversation::start_ms(&db, &scope.projects[PROJECT].since).unwrap();
        (guard, db, scope, chat, since)
    }

    fn configure(db: &Store, c: &Conversation, endpoint: &str) {
        let mut cfg = db.config(&c.account_id, &c.id).unwrap();
        cfg.reply = ReplyConfig::FullModel(ModelConfig {
            endpoint: endpoint.into(),
            api_key_env: "CARGO_PKG_NAME".into(),
            model: "synthetic".into(),
            vision: true,
            system_prompt: String::new(),
            timeout_seconds: 3,
            context_messages: 0,
            max_reply_chars: 300,
        });
        db.save_config(&cfg).unwrap();
    }

    fn message(c: &Conversation, n: i64, time: i64, body: &str) -> Message {
        Message {
            account_id: c.account_id.clone(),
            conversation_id: c.id.clone(),
            id: format!("row-{n}"),
            sender_id: Some(c.id.clone()),
            sender_name: Some(c.display_name.clone()),
            direction: Direction::Incoming,
            timestamp_ms: Some(time),
            sequence: Some(n),
            kind: MessageKind::Text,
            text: Some(body.into()),
            media: vec![],
        }
    }

    fn archive(db: &mut Store, c: &Conversation, messages: Vec<Message>) {
        let cursor = db.checkpoint(c, &ReadMode::History).unwrap().cursor;
        db.commit_page(
            c,
            &ReadMode::History,
            cursor.as_deref(),
            &MessagePage {
                messages,
                backfill_ids: vec![],
                next_cursor: Some(format!("end-{}", cursor.is_some())),
                has_more: false,
                coverage: Coverage {
                    reached_start: true,
                    reached_end: true,
                    ..Default::default()
                },
                diagnostics: vec![],
            },
            false,
        )
        .unwrap();
    }

    fn ask(db: &Store, scope: &Access, text: &str) -> Result<String> {
        match crate::core::pickup::Session::default().dispatch(db, &[], text, Some(scope), true)? {
            Response::Text(s) => Ok(s),
            _ => panic!("a draft cannot be an attachment"),
        }
    }

    fn mock(
        decide: impl FnOnce(String) -> Value + Send + 'static,
    ) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let start = Instant::now();
            let mut stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && start.elapsed() < Duration::from_secs(4) =>
                    {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => panic!("loopback accept failed: {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            assert!((1..65536).contains(&length));
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let decision = decide(String::from_utf8(body).unwrap());
            let response =
                json!({"choices":[{"message":{"role":"assistant","content":decision.to_string()},
                "finish_reason":"stop"}]})
                .to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.len(),
                response
            );
        });
        (endpoint, server)
    }

    #[test]
    fn owner_only_draft_uses_authorized_history_and_pixels_without_delivery() {
        let (_guard, mut db, scope, c, since) = setup();
        let other = db.conversation(&scope.account, "g1").unwrap();
        archive(
            &mut db,
            &other,
            vec![message(&other, 1, since, "OTHER_CHAT")],
        );
        let mut photo = message(&c, 2, since + 1, "TRANSPORT_XML");
        photo.kind = MessageKind::Image;
        photo.media.push(MediaRef {
            id: "test-image".into(),
            locator: "PRIVATE_LOCATOR".into(),
            mime_type: None,
            quality: MediaQuality::Original,
            unavailable_reason: None,
        });
        let mut mine = message(&c, 1, since, "原定周二");
        mine.direction = Direction::Outgoing;
        mine.sender_id = Some(c.account_id.clone());
        mine.sender_name = Some("我".into());
        archive(
            &mut db,
            &c,
            vec![
                message(&c, 0, since - 1, "BEFORE_GRANT"),
                mine,
                photo.clone(),
                message(&c, 3, since + 2, "改到周三，材料整理好了吗？"),
            ],
        );
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 2)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let bytes = bytes.into_inner();
        db.save_media(
            &c,
            &photo.id,
            &photo.media[0],
            &MediaData {
                bytes: bytes.clone(),
                mime_type: "image/png".into(),
                quality: MediaQuality::Original,
                container: None,
            },
        )
        .unwrap();
        let (endpoint, server) = mock(move |body| {
            for term in [
                "本人",
                "Example",
                "原定周二",
                "改到周三",
                "说明材料已整理",
                &STANDARD.encode(bytes),
            ] {
                assert!(body.contains(term));
            }
            for term in [
                "BEFORE_GRANT",
                "OTHER_CHAT",
                "TRANSPORT_XML",
                "PRIVATE_LOCATOR",
            ] {
                assert!(!body.contains(term));
            }
            json!({"action":"reply","text":"材料已整理好，按周三的安排来。"})
        });
        configure(&db, &c, &endpoint);
        let cfg = db.config(&scope.account, &c.id).unwrap();
        assert!(!cfg.auto_reply);
        let result = ask(&db, &scope, REQUEST);
        server.join().unwrap();
        let text = result.unwrap();
        assert!(
            text.contains("候选回复")
                && text.contains("未发给对方")
                && text.contains("材料已整理好")
        );
        assert_eq!(db.config(&scope.account, &c.id).unwrap(), cfg);
        assert!(db.jobs(10).unwrap().is_empty());
        assert!(db.state("reply_delivery_permit").unwrap().is_none());
    }

    #[test]
    fn a_group_draft_keeps_the_speakers_and_leaves_existing_delivery_state_untouched() {
        let (_guard, mut db, scope, _, since) = setup();
        let c = db.conversation(&scope.account, "g1").unwrap();
        let mut first = message(&c, 1, since, "周二交");
        first.sender_id = Some("member-a".into());
        first.sender_name = Some("组员甲".into());
        let mut correction = message(&c, 2, since + 1, "改成周三");
        correction.sender_id = Some("member-b".into());
        correction.sender_name = Some("组员乙".into());
        archive(&mut db, &c, vec![first, correction]);
        let (endpoint, server) = mock(|body| {
            let payload: Value = serde_json::from_str(&body).unwrap();
            let rows: Vec<Value> = payload["messages"][1]["content"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|part| serde_json::from_str::<Value>(part["text"].as_str()?).ok())
                .collect();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0]["sender_id"], "member-a");
            assert_eq!(rows[0]["text"], "周二交");
            assert_eq!(rows[1]["sender_name"], "组员乙");
            assert_eq!(rows[1]["text"], "改成周三");
            assert_eq!(rows[1]["trigger"], true);
            json!({"action":"reply","text":"好的，材料已整理，按周三来。"})
        });
        configure(&db, &c, &endpoint);
        let mut cfg = db.config(&scope.account, &c.id).unwrap();
        cfg.auto_reply = true;
        db.save_config(&cfg).unwrap();
        let cfg = db.config(&scope.account, &c.id).unwrap();
        db.set_state("reply_delivery_permit", "other-worker")
            .unwrap();
        let result = ask(&db, &scope, &REQUEST.replace("Example", "g1"));
        server.join().unwrap();
        assert!(result.unwrap().contains("未发给对方"));
        assert_eq!(db.config(&scope.account, &c.id).unwrap(), cfg);
        assert_eq!(
            db.state("reply_delivery_permit").unwrap().as_deref(),
            Some("other-worker")
        );
        assert!(db.jobs(10).unwrap().is_empty());
    }

    #[test]
    fn draft_requires_its_own_grant_unique_full_name_local_model_and_current_range() {
        let (_guard, mut db, scope, c, since) = setup();
        assert!(answer(&db, &scope, PROJECT, "查星辰桥聊天 周报").is_none());
        assert!(answer(&db, &scope, PROJECT, "给星辰桥项目 Example 直接发消息").is_none());
        let denied = scope.clone().with_chat(false, false).unwrap();
        assert_eq!(
            ask(&db, &denied, REQUEST).unwrap_err().code,
            "E_OWNER_CHAT_DENIED"
        );
        assert_eq!(
            ask(&db, &scope, REQUEST).unwrap_err().code,
            "E_OWNER_DRAFT_MODEL"
        );
        configure(&db, &c, "https://remote-model.example.invalid/v1/chat");
        assert_eq!(
            ask(&db, &scope, REQUEST).unwrap_err().code,
            "E_OWNER_DRAFT_MODEL"
        );
        configure(&db, &c, "http://127.0.0.1:1/chat");
        archive(&mut db, &c, vec![message(&c, 1, since - 1, "不在授权期")]);
        assert_eq!(
            ask(&db, &scope, REQUEST).unwrap_err().code,
            "E_OWNER_DRAFT_HISTORY"
        );
        for name in ["M1ra", "c", "p"] {
            assert_eq!(
                ask(&db, &scope, &REQUEST.replace("Example", name))
                    .unwrap_err()
                    .code,
                "E_OWNER_DRAFT_CHAT"
            );
        }
        let mut roster = db.conversations(None).unwrap();
        roster
            .iter_mut()
            .find(|r| r.id == "g1")
            .unwrap()
            .display_name = c.display_name.clone();
        db.replace_conversation_list(&scope.account, &roster)
            .unwrap();
        assert_eq!(
            ask(&db, &scope, REQUEST).unwrap_err().code,
            "E_OWNER_DRAFT_CHAT"
        );
    }

    #[test]
    fn a_finished_history_does_not_hide_an_unfinished_or_broken_incremental_read() {
        let (_guard, mut db, scope, c, since) = setup();
        archive(&mut db, &c, vec![message(&c, 1, since, "旧安排")]);
        configure(&db, &c, "http://127.0.0.1:1/chat");
        for more in [true, false] {
            let cursor = db.checkpoint(&c, &ReadMode::Incremental).unwrap().cursor;
            db.commit_page(
                &c,
                &ReadMode::Incremental,
                cursor.as_deref(),
                &MessagePage {
                    messages: vec![message(&c, 2, since + 1, "新安排")],
                    backfill_ids: vec![],
                    next_cursor: Some(format!("incremental-{more}")),
                    has_more: more,
                    coverage: Coverage {
                        reached_end: !more,
                        gaps: if more {
                            vec![]
                        } else {
                            vec!["E_DECODE".into()]
                        },
                        ..Default::default()
                    },
                    diagnostics: vec![],
                },
                false,
            )
            .unwrap();
            assert_eq!(
                ask(&db, &scope, REQUEST).unwrap_err().code,
                "E_OWNER_DRAFT_HISTORY"
            );
        }
    }

    #[test]
    fn legacy_reply_modes_never_run_and_a_revoked_owner_cannot_use_a_cached_grant() {
        let (_guard, mut db, scope, c, since) = setup();
        archive(&mut db, &c, vec![message(&c, 1, since, "请看最近一条")]);
        configure(&db, &c, "http://127.0.0.1:1/chat");
        let mut cfg = db.config(&scope.account, &c.id).unwrap();
        let ReplyConfig::FullModel(model) = cfg.reply else {
            unreachable!()
        };
        let template = ReplyConfig::Template {
            text: "NEVER_SEND_THIS".into(),
        };
        for reply in [template, ReplyConfig::Model(model)] {
            cfg.reply = reply;
            cfg.auto_reply = true;
            db.save_config(&cfg).unwrap();
            let saved = db.config(&scope.account, &c.id).unwrap();
            let err = ask(&db, &scope, REQUEST).unwrap_err();
            assert_eq!(err.code, "E_OWNER_DRAFT_MODEL");
            assert!(!err.message.contains("NEVER_SEND_THIS"));
            assert_eq!(db.config(&scope.account, &c.id).unwrap(), saved);
        }
        configure(&db, &c, "http://127.0.0.1:1/chat");
        save_access(&db, None).unwrap();
        assert_eq!(
            ask(&db, &scope, REQUEST).unwrap_err().code,
            "E_OWNER_DRAFT_CHANGED"
        );
        assert!(db.jobs(10).unwrap().is_empty());
        assert!(db.state("reply_delivery_permit").unwrap().is_none());
    }

    #[test]
    fn missing_image_blocks_blind_candidate_even_with_a_model_reply() {
        let (_guard, mut db, scope, c, since) = setup();
        let mut missing = message(&c, 1, since, "PRIVATE_IMAGE_XML");
        missing.kind = MessageKind::Image;
        archive(
            &mut db,
            &c,
            vec![missing, message(&c, 2, since + 1, "按上图的时间可以吗")],
        );
        let (endpoint, server) = mock(|body| {
            assert!(body.contains("incomplete") && !body.contains("PRIVATE_IMAGE_XML"));
            json!({"action":"reply","text":"BLIND_REPLY"})
        });
        configure(&db, &c, &endpoint);
        let result = ask(&db, &scope, REQUEST);
        server.join().unwrap();
        let err = result.unwrap_err();
        assert_eq!(err.code, "E_REPLY_MATERIAL_MISSING");
        assert!(!err.message.contains("BLIND_REPLY"));
        assert!(db.jobs(10).unwrap().is_empty());
    }

    #[test]
    fn a_draft_cannot_cite_a_photo_outside_the_owners_grant() {
        let (_guard, mut db, scope, c, since) = setup();
        let mut old = message(&c, 1, since - 1, "PRIVATE_PHOTO");
        old.kind = MessageKind::Image;
        archive(
            &mut db,
            &c,
            vec![old, message(&c, 2, since, "请核对图上的会场编号")],
        );
        let (endpoint, server) = mock(|body| {
            assert!(!body.contains("row-1") && !body.contains("PRIVATE_PHOTO"));
            json!({"action":"reply","text":"会场是 4381",
                "image_evidence":[{"id":"row-1","value":"4381"}]})
        });
        configure(&db, &c, &endpoint);
        let result = ask(&db, &scope, REQUEST);
        server.join().unwrap();
        let err = result.unwrap_err();
        assert_eq!(err.code, "E_IMAGE_UNCONFIRMED");
        assert!(!err.message.contains("4381"));
        assert!(db.jobs(10).unwrap().is_empty());
        assert!(db.state("reply_delivery_permit").unwrap().is_none());
    }

    #[test]
    fn review_cannot_expand_history_and_changed_inputs_or_a_hold_discard_the_candidate() {
        for (change, code) in [
            ("review", "E_MODEL_REVIEW"),
            ("hold", "E_MODEL_CONTEXT_HOLD"),
            ("message", "E_OWNER_DRAFT_CHANGED"),
            ("model", "E_OWNER_DRAFT_CHANGED"),
            ("pause", "E_OWNER_DRAFT_CHANGED"),
            ("grant", "E_OWNER_DRAFT_CHANGED"),
            ("new_message", "E_OWNER_DRAFT_CHANGED"),
        ] {
            let (_guard, mut db, scope, c, since) = setup();
            archive(
                &mut db,
                &c,
                vec![
                    message(&c, 0, since - 1, "BEFORE_GRANT"),
                    message(&c, 1, since, "更正时间"),
                ],
            );
            let path = db.root.clone();
            let chat = c.clone();
            let (endpoint, server) = mock(move |body| {
                assert!(!body.contains("BEFORE_GRANT"));
                let mut db = Store::open(&path).unwrap();
                match change {
                    "review" => return json!({"action":"review","ids":["row-0"]}),
                    "hold" => return json!({"action":"hold","text":"PRIVATE_REASON".repeat(100)}),
                    "message" => archive(&mut db, &chat, vec![message(&chat, 1, since, "已撤销")]),
                    "new_message" => archive(
                        &mut db,
                        &chat,
                        vec![message(&chat, 2, since + 1, "另有安排")],
                    ),
                    "grant" => save_access(&db, None).unwrap(),
                    "model" => configure(&db, &chat, "http://127.0.0.1:1/changed"),
                    "pause" => Signal::issue(&db, "paused").unwrap(),
                    _ => unreachable!(),
                }
                json!({"action":"reply","text":"STALE_REPLY"})
            });
            configure(&db, &c, &endpoint);
            let result = ask(&db, &scope, REQUEST);
            server.join().unwrap();
            let err = result.unwrap_err();
            assert_eq!(err.code, code, "{change}");
            assert!(
                !err.message.contains("PRIVATE_REASON") && !err.message.contains("STALE_REPLY")
            );
            assert!(db.jobs(10).unwrap().is_empty());
        }
    }
}
