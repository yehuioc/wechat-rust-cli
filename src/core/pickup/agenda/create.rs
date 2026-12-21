//! 只把本人明确点名的原话存为一次性材料。原话不会进入指令解析器。
use super::*;
use crate::domain::{Message, MessageKind};
use std::{io::Write, os::windows::fs::OpenOptionsExt};

fn usage() -> Diagnostic {
    issue(
        "E_OWNER_CREATE_REQUEST",
        "请写明项目、会话全名、北京时间日期、一条原话里的连续文字和待办标题。例如「给星辰桥建待办 Example 2026-11-26 | 按人汇总 | 组员进度汇总」。",
    )
}

fn unverified() -> Diagnostic {
    issue(
        "E_OWNER_WRITE_UNVERIFIED",
        "无法核实所选原话或待办保存结果，请在电脑上核对本次材料和我的待办。未自动重做。",
    )
}

struct Request<'a> {
    chat: &'a str,
    date: &'a str,
    phrase: &'a str,
    title: &'a str,
}

fn request<'a>(project: &str, text: &'a str) -> Result<Request<'a>> {
    if text.chars().any(char::is_control) || text.contains(['?', '？', '\u{2028}', '\u{2029}']) {
        return Err(usage());
    }
    let text = text.trim();
    let (prefix, body) = text
        .strip_prefix('请')
        .unwrap_or(text)
        .trim_start()
        .strip_prefix('给')
        .and_then(|v| v.split_once("建待办"))
        .ok_or_else(usage)?;
    let mut fields = body.split('|').map(str::trim);
    let (chat, date) = fields
        .next()
        .and_then(|v| v.rsplit_once(char::is_whitespace))
        .ok_or_else(usage)?;
    let chat = chat.trim();
    let phrase = fields.next().ok_or_else(usage)?;
    let title = fields.next().ok_or_else(usage)?;
    if !export::identifies(prefix.trim(), project)
        || fields.next().is_some()
        || date.len() != 10
        || !phrase.chars().any(char::is_alphanumeric)
        || !title.chars().any(char::is_alphanumeric)
        || title.encode_utf16().count() > 160
        || title
            .trim_end_matches(['。', '！', '!'])
            .ends_with(['吗', '么', '呢'])
        || [project, chat, title]
            .iter()
            .any(|s| s.is_empty() || s.starts_with(['-', '–', '—', '―']))
    {
        return Err(usage());
    }
    Ok(Request {
        chat,
        date,
        phrase,
        title,
    })
}

impl Request<'_> {
    fn source(&self, db: &Store, scope: &Access, project: &str) -> Result<Message> {
        let chat = export::chat(db, scope, project, &format!("{project} {}", self.chat))?;
        if chat.display_name != self.chat {
            return Err(usage());
        }
        let day = conversation::start_ms(db, &format!("{}T00:00:00+08:00", self.date))
            .map_err(|_| usage())?;
        let begin = day.max(conversation::start_ms(db, &scope.projects[project].since)?);
        let end = (day + 86_400_000).min(now_ms());
        if begin >= end {
            return Err(issue(
                "E_OWNER_CREATE_RANGE",
                "所选日期不在项目已授权的时间内。",
            ));
        }
        // instr 在数据库中按字面量筛选。第二个命中足以判定不唯一。
        let page = db.message_page_in_range(
            &scope.account,
            &chat.id,
            1,
            (Some(begin), Some(end)),
            Some(self.phrase),
            None,
        )?;
        if page.next_cursor.is_some() {
            return Err(issue(
                "E_OWNER_CREATE_AMBIGUOUS",
                "该会话当天有多条消息包含这段文字。请补充原话以便唯一确认。",
            ));
        }
        let msg = page.messages.into_iter().next().ok_or_else(|| {
            issue(
                "E_OWNER_CREATE_MISSING",
                "指定会话当天的本机授权记录中没有这段原话，未创建待办。",
            )
        })?;
        if msg.account_id != scope.account
            || msg.conversation_id != chat.id
            || msg.id.trim().is_empty()
            || msg.kind != MessageKind::Text
            || !msg.media.is_empty()
            || !msg.timestamp_ms.is_some_and(|t| (begin..end).contains(&t))
            || !msg
                .text
                .as_deref()
                .is_some_and(|text| text.contains(self.phrase))
        {
            return Err(issue(
                "E_OWNER_CREATE_SOURCE",
                "请指定一条可核实的普通文字消息，不能用转发、引用或附件代替。",
            ));
        }
        Ok(msg)
    }
}

fn run(cmd: &mut Command, message: &str) -> Result<Value> {
    let output = cmd
        .output()
        .map_err(|_| issue("E_OWNER_WORK_START", "电脑上的待办操作未能启动。"))?;
    if !output.status.success() {
        return Err(issue("E_OWNER_WORK_FAILED", message));
    }
    serde_json::from_slice(&output.stdout).map_err(|_| unverified())
}

fn matches_message(row: &Value, msg: &Message) -> bool {
    row["selection_mode"] == "message_ids"
        && row["selected_message_ids"] == json!([msg.id])
        && row["conversation_id"] == msg.conversation_id
        && row["count"] == 1
        && matches!(array(row, "messages"), [item]
            if item["id"] == msg.id && item["timestamp_ms"] == json!(msg.timestamp_ms)
                && item["kind"] == "text" && item["text"] == json!(msg.text)
                && item["sender_id"] == json!(msg.sender_id)
                && item["sender_name"] == json!(msg.sender_name)
                && item["direction"] == json!(msg.direction)
                && item["media"] == json!([]) && item["forwarded"].is_null() && item["quote"].is_null())
}

// 脚本按路径读文件。保留只共享读取的句柄，防止在检查与使用之间被改写或替换。
fn pin(path: &Path) -> Result<fs::File> {
    file_pickup::validate_path(path, false).map_err(|_| invalid())?;
    fs::File::options()
        .read(true)
        .share_mode(1)
        .open(path)
        .map_err(|_| invalid())
}

fn export_one(
    db: &Store,
    data: &Path,
    req: &Request,
    msg: &Message,
) -> Result<(PathBuf, String, fs::File)> {
    let root = data.join("exports");
    if root.try_exists().map_err(|_| invalid())? {
        file_pickup::validate_path(&root, true)?;
    }
    let stem = format!(
        "owner-task-{:016x}",
        getrandom::u64().map_err(|_| invalid())?
    );
    let dir = root.join(&stem);
    let selection = data.join("agenda").join(format!(".{stem}.json"));
    let timestamp = msg.timestamp_ms.ok_or_else(unverified)?;
    const CLOCK: &str =
        "SELECT strftime('%Y-%m-%dT%H:%M:%f0000+08:00',?1/1000.0,'unixepoch','+8 hours')";
    let clock = |ms: i64| -> Result<String> {
        db.conn
            .query_row(CLOCK, [ms], |r| r.get(0))
            .map_err(|_| invalid())
    };
    let (since, before) = (clock(timestamp)?, clock(timestamp + 1)?);
    let bytes = json!({"account_id":msg.account_id,"conversation_id":msg.conversation_id,"message_ids":[msg.id]}).to_string();
    let mut file = fs::File::create_new(&selection).map_err(|_| invalid())?;
    let written = file.write_all(bytes.as_bytes());
    drop(file);
    let result = written.map_err(|_| invalid()).and_then(|_| {
        let selected = pin(&selection)?;
        let mut content = Vec::new();
        (&selected)
            .take(bytes.len() as u64 + 1)
            .read_to_end(&mut content)
            .map_err(|_| invalid())?;
        if content != bytes.as_bytes() {
            return Err(unverified());
        }
        run(
            export::script("export-chat.ps1")
                .arg("-DataDirectory")
                .arg(data)
                .args([
                    "-Account",
                    &msg.account_id,
                    "-Chat",
                    req.chat,
                    "-Since",
                    &since,
                    "-Before",
                    &before,
                    "-OutputName",
                    &stem,
                ])
                .arg("-MessageIdsFile")
                .arg(&selection),
            "无法从本机归档读取指定消息，请重新核对会话、日期和原话。",
        )
    });
    fs::remove_file(&selection).map_err(|_| invalid())?;
    let receipt = result?;
    if Path::new(s(&receipt, "output")) != dir || receipt["messages"] != 1 {
        return Err(unverified());
    }
    file_pickup::validate_path(&root, true)?;
    file_pickup::validate_path(&dir, true)?;
    let base = fs::canonicalize(&dir).map_err(|_| invalid())?;
    let locked = pin(&base.join("messages.json"))?;
    let raw = read_file(&base, "messages.json", MAX_DATA)?;
    let manifest: Value = parse(&raw)?;
    if !matches_message(&manifest, msg)
        || manifest["account_id"] != msg.account_id
        || manifest["display_name"] != req.chat
        || manifest["since"] != since
        || manifest["before"] != before
        || manifest["attachments"] != json!([])
        || manifest["incomplete_entries"] != 0
    {
        return Err(unverified());
    }
    Ok((dir, sha(&raw), locked))
}

fn create(db: &Store, scope: &Access, project: &str, text: &str, apply: bool) -> Result<Response> {
    let req = request(project, text)?;
    if !scope.edit || !scope.chat_query {
        return Err(issue(
            "E_OWNER_ACTION_DENIED",
            "从原话创建待办需要同时授权项目聊天查询和待办修改。",
        ));
    }
    let doc = Snapshot::load(db)?;
    if s(scope.project(db, &doc, project)?, "refresh_state") != "updated" {
        return Err(issue(
            "E_OWNER_AGENDA_STALE",
            "项目尚未更新，请先在电脑上检查来源。",
        ));
    }
    let msg = req.source(db, scope, project)?;
    if !apply {
        return Err(issue(
            "E_OWNER_PREVIEW",
            "已找到唯一原话。本次仅预览，未保存材料或待办。需要写入时在本机指定 --apply。",
        ));
    }
    // 归档覆盖范围可随同步改变，不能单靠导出清单的摘要判断重复。
    if doc.tasks(project).any(|t| {
        t["source_kind"] == "selected"
            && t["account"] == scope.account
            && t["conversation_id"] == msg.conversation_id
            && t["message_id"] == msg.id
            && t["selection_mode"] != "snapshot"
            && array(t, "origins").len() == 1
    }) {
        return Ok(text_response(
            "这条原话已有本地待办，未重复创建或修改。".into(),
        ));
    }
    let data = doc
        .dir
        .parent()
        .and_then(Path::to_str)
        .ok_or_else(invalid)?;
    let data = Path::new(data.strip_prefix(r"\\?\").unwrap_or(data));
    let (dir, digest, _manifest) = export_one(db, data, &req, &msg)?;
    // 桌面允许绑定一次性材料到暂停项目。手机需要更窄的授权，在两次写入间
    // 保持项目配置只读，并让正式任务脚本在写锁内核对两份快照摘要。
    let _binding = pin(&doc.dir.join("project-sources.json")).map_err(|_| changed())?;
    if req.source(db, scope, project)? != msg {
        return Err(stale());
    }
    let added = run(
        export::script("selected-material.ps1")
            .args(["-Action", "add", "-Project", project, "-DataDirectory"])
            .arg(data)
            .arg("-Directory")
            .arg(&dir),
        "所选原话未能核实为项目材料，未创建待办。请检查电脑上的本次导出。",
    )?;
    let material = &added["material"];
    let [origin] = array(material, "origins") else {
        return Err(unverified());
    };
    if added["project"] != project
        || added["account"] != scope.account
        || material["state"] != "ready"
        || material["id"] != digest
        || material["account"] != scope.account
        || !matches_message(material, &msg)
        || origin["account"] != scope.account
        || origin["conversation_id"] != msg.conversation_id
        || origin["message_id"] != msg.id
        || origin["source"] != json!(msg.text)
        || origin["timestamp_ms"] != json!(msg.timestamp_ms)
        || origin["group"] != req.chat
    {
        return Err(unverified());
    }
    if req.source(db, scope, project)? != msg {
        return Err(stale());
    }
    let saved = run(
        export::script("project-task-action.ps1")
            .args([
                "-Action",
                "create",
                "-Project",
                project,
                "-Title",
                req.title,
                "-MaterialKey",
                &digest,
                "-ExpectedTaskHash",
                &doc.agenda_hash,
                "-ExpectedActionsHash",
                &doc.actions_hash,
                "-AgendaDirectory",
            ])
            .arg(data.join("agenda")),
        "本次原话已在电脑保存。待办保存未确认，项目可能已更新，请先查询待办。",
    )?;
    let id = s(&saved, "task_id");
    let new = Snapshot::load(db)?;
    scope.project(db, &new, project)?;
    let task = unique(array(&new.all, "project_tasks"), "id", id)?;
    let actions = load_json(&new.dir, "project-task-actions.json")?;
    let definition = &actions[id]["created_task"];
    if saved["created"] != true
        || saved["action"] != "create"
        || saved["material_id"] != digest
        || !valid_id(id)
        || doc.actions.contains_key(id)
        || new.status(task) != Status::Mine
        || !new
            .actions
            .get(id)
            .is_some_and(|a| a.claimed && !a.submitted)
        || [task, definition].iter().any(|t| {
            t["id"] != id
                || t["title"] != req.title
                || t["project"] != project
                || t["account"] != scope.account
                || t["source_kind"] != "selected"
                || t["material_id"] != digest
                || t["message_id"] != msg.id
                || t["conversation_id"] != msg.conversation_id
                || t["source"] != json!(msg.text)
                || t["origins"] != material["origins"]
        })
        || req.source(db, scope, project)? != msg
    {
        return Err(unverified());
    }
    scope.allow_created(db, task)?;
    Ok(text_response(format!(
        "本地已创建待办「{}」\n{} · {} · {}\n原话「{}」\n未向项目成员发送消息。",
        req.title,
        project,
        req.chat,
        s(origin, "sent_at"),
        short(s(origin, "source"), 100)
    )))
}

pub(super) fn answer(
    db: &Store,
    scope: &Access,
    project: &str,
    text: &str,
    apply: bool,
) -> Option<Result<Response>> {
    let body = text.trim_start();
    let body = body.strip_prefix('请').unwrap_or(body).trim_start();
    (body.contains("建待办") && (body.starts_with('给') || body.contains('|')))
        .then(|| create(db, scope, project, text, apply))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Local, fixture};
    use super::*;
    use crate::domain::{Direction, MessagePage, ReadMode};

    const PROJECT: &str = "示例大学星辰桥";
    const ASK: &str = "给星辰桥建待办 Example 2026-11-26 | 按人汇总 | 组员进度汇总";
    const ORIGINAL: &str = "进度请按人汇总，取消任务1只是例子。";

    fn sample() -> (Local, Store, Access) {
        let (guard, mut db, mut scope) = fixture();
        scope.chat_query = true;
        let day = conversation::start_ms(&db, "2026-11-26T00:00:00+08:00").unwrap();
        let mut roster = db.conversations(None).unwrap();
        roster
            .iter_mut()
            .find(|t| t.id == "p")
            .unwrap()
            .display_name = "Example".into();
        db.replace_conversation_list(&scope.account, &roster)
            .unwrap();
        for id in ["p", "g2"] {
            let chat = db.conversation(&scope.account, id).unwrap();
            let messages = [
                (-1, "前一天按人汇总"),
                (0, ORIGINAL),
                (0, "进度二，不在所选范围"),
                (1, "<msg><appmsg><title>仅在引用中</title></appmsg></msg>"),
                (86_400_000, "次日按人汇总"),
            ]
            .into_iter()
            .enumerate()
            .map(|(i, (offset, body))| Message {
                account_id: scope.account.clone(),
                conversation_id: id.into(),
                id: format!("{id}-{i}"),
                sender_id: Some("test-sender".into()),
                sender_name: Some("甲".into()),
                timestamp_ms: Some(day + offset),
                sequence: Some(i as i64),
                direction: Direction::Incoming,
                kind: if i == 3 {
                    MessageKind::Other
                } else {
                    MessageKind::Text
                },
                text: Some(body.into()),
                media: vec![],
            })
            .collect();
            db.commit_page(
                &chat,
                &ReadMode::History,
                None,
                &MessagePage {
                    messages,
                    backfill_ids: vec![],
                    next_cursor: Some("end".into()),
                    has_more: false,
                    coverage: Default::default(),
                    diagnostics: vec![],
                },
                false,
            )
            .unwrap();
        }
        (guard, db, scope)
    }

    fn ask(db: &Store, scope: &Access, text: &str, apply: bool) -> Result<Response> {
        Cursor::default()
            .answer(db, text, Some(scope), apply)
            .expect("未识别本人待办指令")
    }

    #[test]
    fn no_material_for_questions_ambiguous_sources_or_lapsed_grants() {
        let (_guard, mut db, mut scope) = sample();
        let doc = Snapshot::load(&db).unwrap();
        assert!(answer(&db, &scope, PROJECT, "星辰桥查原话 建待办", true).is_none());
        assert_eq!(
            ask(&db, &scope, ASK, false).err().unwrap().code,
            "E_OWNER_PREVIEW"
        );
        for (query, edit) in [(true, false), (false, true)] {
            scope.edit = edit;
            scope.chat_query = query;
            assert_eq!(
                ask(&db, &scope, ASK, true).err().unwrap().code,
                "E_OWNER_ACTION_DENIED"
            );
        }
        scope.chat_query = true;
        for text in [
            format!("{ASK}？"),
            format!("{ASK}可以吗"),
            format!("「{ASK}」"),
            format!("转发 {ASK}"),
            format!("同学说\n{ASK}"),
            format!("不要{ASK}"),
            ASK.replace("按人汇总", " "),
            ASK.replace("组员进度汇总", ""),
            ASK.replace("组员进度汇总", "-Date"),
            ASK.replace("2026-11-26", "2026-02-29"),
            ASK.replace("2026-11-26", "最近七天"),
            ASK.replace("Example", "M1rac"),
            ASK.replace("Example", "p"),
            ASK.replace("Example", "c"),
            format!("{ASK} | 其他"),
            ASK.replace("按人汇总", "不存在的正文"),
            ASK.replace("按人汇总", "仅在引用中"),
            ASK.replace("2026-11-26", "2026-10-19"),
            ASK.replace("2026-11-26", "2999-11-26"),
        ] {
            assert!(ask(&db, &scope, &text, true).is_err(), "{text}");
        }
        let ambiguous = ASK.replace("按人汇总", "进度");
        assert_eq!(
            ask(&db, &scope, &ambiguous, true).err().unwrap().code,
            "E_OWNER_CREATE_AMBIGUOUS"
        );
        let file = doc.dir.join("project-sources.json");
        let mut config = load_json(&doc.dir, "project-sources.json").unwrap();
        config["projects"][0]["enabled"] = json!(false);
        fs::write(&file, config.to_string()).unwrap();
        assert_eq!(
            ask(&db, &scope, ASK, true).err().unwrap().code,
            "E_OWNER_AGENDA_SCOPE"
        );
        config["projects"][0]["enabled"] = json!(true);
        let since = "2026-11-26T00:00:00.0000001+08:00";
        config["projects"][0]["since"] = json!(since);
        fs::write(&file, config.to_string()).unwrap();
        let mut snap = doc.all.clone();
        snap["project_snapshots"][0]["since"] = json!(since);
        fs::write(doc.dir.join("agenda.json"), snap.to_string()).unwrap();
        assert_eq!(
            ask(&db, &scope, ASK, true).err().unwrap().code,
            "E_OWNER_AGENDA_SCOPE"
        );
        scope.projects.get_mut(PROJECT).unwrap().since = since.into();
        assert_eq!(
            ask(&db, &scope, ASK, true).err().unwrap().code,
            "E_OWNER_CREATE_MISSING"
        );
        let mut roster = db.conversations(None).unwrap();
        roster
            .iter_mut()
            .find(|c| c.id == "c")
            .unwrap()
            .display_name = "Example".into();
        db.replace_conversation_list(&scope.account, &roster)
            .unwrap();
        assert_eq!(
            ask(&db, &scope, ASK, true).err().unwrap().code,
            "E_OWNER_EXPORT_CHAT"
        );
        assert!(!db.root.join("exports").exists());
        assert!(!doc.dir.join("selected-materials.json").exists());
        assert!(!doc.dir.join("project-task-actions.json").exists());
    }

    #[test]
    fn one_message_survives_restart_and_can_be_planned_without_export_permission() {
        let (_guard, db, scope) = sample();
        assert!(!scope.export);
        let dir = directory(&db).unwrap();
        let bindings = fs::read(dir.join("project-sources.json")).unwrap();
        let Response::Text(created) = ask(&db, &scope, ASK, true).unwrap() else {
            panic!("不应向手机返回导出文件")
        };
        assert!(created.contains("已创建待办") && created.contains(ORIGINAL));
        let index = load_json(&dir, "selected-materials.json").unwrap();
        let [row] = array(&index, "materials") else {
            panic!("材料未唯一保存")
        };
        let base = db.root.join("exports").join(s(row, "export_name"));
        let doc = load_json(&base, "messages.json").unwrap();
        assert_eq!(doc["selected_message_ids"], json!(["p-1"]));
        assert_eq!(doc["messages"].as_array().unwrap().len(), 1);
        assert_eq!(doc["messages"][0]["text"], ORIGINAL);
        let markdown = fs::read_to_string(base.join("对话.md")).unwrap();
        assert!(markdown.contains(ORIGINAL) && !markdown.contains("不在所选范围"));
        let root = db.root.clone();
        drop(db);
        let db = Store::open(&root).unwrap();
        let prior = Snapshot::load(&db).unwrap();
        let selected = unique(
            array(&prior.all, "project_tasks"),
            "source_kind",
            "selected",
        )
        .unwrap();
        assert_eq!(selected["origins"][0]["message_id"], "p-1");
        assert_eq!(selected["material_id"], row["id"]);
        assert_eq!(prior.actions.len(), 1);
        assert!(prior.planned(selected).is_none());
        let Response::Text(retry) = ask(&db, &scope, ASK, true).unwrap() else {
            panic!()
        };
        assert!(retry.contains("未重复创建"));
        assert_eq!(Snapshot::load(&db).unwrap().stamp(), prior.stamp());
        assert_eq!(fs::read_dir(root.join("exports")).unwrap().count(), 1);
        let mut cursor = Cursor::default();
        let Response::Text(list) = cursor
            .answer(&db, "星辰桥", Some(&scope), true)
            .unwrap()
            .unwrap()
        else {
            panic!()
        };
        assert!(list.contains("组员进度汇总"), "{list}");
        let pos = cursor
            .options
            .iter()
            .position(|id| id == s(selected, "id"))
            .unwrap()
            + 1;
        let Response::Text(detail) = cursor
            .answer(&db, &pos.to_string(), Some(&scope), true)
            .unwrap()
            .unwrap()
        else {
            panic!()
        };
        assert!(detail.contains(ORIGINAL), "{detail}");
        cursor
            .answer(&db, &format!("明天处理第{pos}项"), Some(&scope), true)
            .unwrap()
            .unwrap();
        let updated = Snapshot::load(&db).unwrap();
        assert_eq!(updated.planned(selected), Some(updated.tomorrow.as_str()));
        let mut new_grant = scope.clone();
        new_grant.revision = "other".into();
        let Response::Text(hidden) = ask(&db, &new_grant, ASK, true).unwrap() else {
            panic!()
        };
        assert!(!hidden.contains(ORIGINAL) && !hidden.contains("组员进度汇总"));
        let Response::Text(list) = ask(&db, &new_grant, "星辰桥", true).unwrap() else {
            panic!()
        };
        assert!(!list.contains("组员进度汇总"));
        assert_eq!(
            fs::read(dir.join("project-sources.json")).unwrap(),
            bindings
        );
        assert!(!fs::read_dir(&dir).unwrap().any(|f| {
            f.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".owner-task-")
        }));
    }
}
