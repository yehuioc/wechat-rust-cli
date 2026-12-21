//! Read-only, separately authorized class group queries.
use super::*;

mod assessment;

#[derive(Clone, Copy)]
enum Intent<'a> {
    Search(&'a str),
    Locate(&'a str),
    Question(&'a str),
}

pub(super) struct Request<'a> {
    name: &'a str,
    date: Option<&'a str>,
    intent: Intent<'a>,
}

fn class_prefix(input: &str) -> Option<&str> {
    let rest = input
        .strip_prefix("班级群")
        .or_else(|| input.strip_prefix("班群"))?;
    let rest = rest.trim_start().strip_prefix('里').unwrap_or(rest.trim_start()).trim_start();
    Some(rest.strip_prefix('的').unwrap_or(rest).trim_start())
}

fn locate(input: &str, explicit: bool) -> Option<&str> {
    let subject = [
        "发在哪个群",
        "在哪个群",
        "在哪个班群",
        "是哪个群发的",
        "在哪个群里",
    ]
    .into_iter()
    .find_map(|tail| input.strip_suffix(tail))?
    .trim_end();
    let suffix = file_subject(subject)?;
    let course = subject.strip_suffix(suffix)?.trim().trim_end_matches('的');
    // Never infer a class from an arbitrary project/contact prefix. A
    // qualified title is allowed only after an explicit class address.
    (course.is_empty() || (explicit && course.chars().count() <= 24
        && course.chars().all(|v|v.is_alphanumeric() || v==' ')))
        .then_some(subject)
}

fn file_subject(subject: &str) -> Option<&'static str> {
    ["分组表","分组名单","分组安排","分组","课表","座位表","值日表"]
        .into_iter().find(|v|subject.ends_with(v))
}

pub(super) fn request(raw: &str) -> Option<Request<'_>> {
    let raw = raw.trim();
    let text = raw
        .strip_prefix('请')
        .unwrap_or(raw)
        .trim()
        .trim_end_matches(['？', '?', '。', '！', '!']);
    if let Some((address, lookup)) = parts(text) {
        let (name, date) = date::split(class_prefix(address)?);
        let intent = match lookup {
            Lookup::Progress => return None,
            Lookup::Literal(term) => Intent::Search(term),
            Lookup::Summary(q) | Lookup::Groups(q) => {
                locate(q, true).map_or(Intent::Question(q), Intent::Locate)
            }
        };
        return Some(Request { name, date, intent });
    }
    let text = ["帮我查一下","帮我查下","帮我找一下","帮我看看","帮我查","查一下","查下","帮我找","看看"]
        .into_iter().find_map(|verb|text.strip_prefix(verb)).unwrap_or(text).trim_start();
    let explicit = class_prefix(text);
    let (name, body) = explicit
        .and_then(|rest| rest.split_once('里'))
        .filter(|(_, body)| !body.is_empty())
        .unwrap_or(("", explicit.unwrap_or(text)));
    let (name, date) = date::split(name.trim_end());
    let body = body.trim_start_matches(['，', ',', '：', ':', ' ']);
    // Only these narrowly phrased standalone questions imply class groups.
    // Never strip a leading project, course, recipient, or other unknown name.
    if let Some(term) = locate(body,explicit.is_some()) {
        return Some(Request {
            name,
            date,
            intent: Intent::Locate(term),
        });
    }
    for subject in ["测验", "考试", "小测", "随堂测验", "课堂测验", "小测验"] {
        if let Some(rest) = body.strip_prefix(subject)
            && matches!(
                rest.trim(),
                "改到哪天"
                    | "改到什么时候"
                    | "改到几号"
                    | "改期了吗"
                    | "改时间了吗"
                    | "延期了吗"
                    | "什么时候"
                    | "是哪天"
                    | "还要改期吗"
            )
        {
            return Some(Request {
                name,
                date,
                intent: Intent::Question(body),
            });
        }
    }
    None
}

fn denied() -> Diagnostic {
    issue(
        "E_OWNER_CLASS_QUERY_DISABLED",
        "班群聊天查询需要单独授权。班级日程和项目查询授权不包含这项权限。",
    )
}

fn wrong_group() -> Diagnostic {
    issue(
        "E_OWNER_CLASS_SCOPE",
        "没有可唯一核实的已授权班群。请核对班群来源和完整群名，未查询其他会话。",
    )
}

#[derive(PartialEq, Eq)]
struct Selected {
    groups: Vec<Conversation>,
    incomplete: bool,
}

fn select(db: &Store, scope: &Access, name: &str) -> Result<Selected> {
    let doc = Snapshot::load(db)?;
    scope.class_scope(db, &doc)?;
    let roster = db.conversations(None)?;
    if !name.is_empty()
        && roster
            .iter()
            .filter(|c| c.account_id == scope.account && (c.display_name == name || c.id == name))
            .count()
            != 1
    {
        return Err(wrong_group());
    }
    let mut excluded: BTreeSet<_> = scope
        .projects
        .values()
        .flat_map(|b| b.chats.iter().cloned())
        .collect();
    let projects = if doc
        .dir
        .join("project-sources.json")
        .try_exists()
        .map_err(|_| invalid())?
    {
        load_json(&doc.dir, "project-sources.json")?
    } else {
        Value::Null
    };
    for project in array(&doc.all, "project_snapshots")
        .iter()
        .chain(array(&projects, "projects"))
    {
        for target in array(project, "targets") {
            if s(target, "account") == scope.account {
                excluded.insert(s(target, "chat").to_owned());
            }
        }
    }
    let mut groups = Vec::new();
    let mut incomplete = false;
    for id in &scope.classes {
        let chat = roster
            .iter()
            .find(|c| c.account_id == scope.account && &c.id == id)
            .ok_or_else(changed)?;
        if !name.is_empty() && chat.display_name != name {
            continue;
        }
        let mut sources = array(&doc.all, "sources")
            .iter()
            .filter(|row| s(row, "account") == scope.account && s(row, "conversation_id") == id);
        let Some(src) = sources.next() else {
            incomplete = true;
            continue;
        };
        if sources.next().is_some()
            || excluded.contains(id)
            || !chat.identity_verified
            || chat.kind != ConversationKind::Group
            || src["interview"] == true
            || !matches!(s(src, "scope"), "" | "class" | "group")
            || !matches!(s(src, "kind"), "" | "group")
        {
            incomplete = true;
            continue;
        }
        incomplete |= src["read_completed"] != true && s(src, "state") != "已读取";
        groups.push(chat.clone());
    }
    if groups.is_empty() {
        return Err(wrong_group());
    }
    Ok(Selected { groups, incomplete })
}

pub(super) fn answer(db: &Store, scope: &Access, text: &str) -> Result<Response> {
    if !scope.class_query || scope.classes.is_empty() {
        return Err(denied());
    }
    let req = request(text).ok_or_else(wrong_group)?;
    if req.name.chars().any(char::is_control)
        || scope
            .projects
            .keys()
            .any(|project| query::project_match(text, project))
    {
        return Err(wrong_group());
    }
    let grant = db.state(GRANT)?;
    if grant.is_some() {
        let saved = load_protected::<Option<Access>>(db, GRANT, ENTROPY)?
            .flatten()
            .ok_or_else(changed)?;
        if !saved.class_query
            || saved.owner != scope.owner
            || saved.revision != scope.revision
            || saved.account != scope.account
            || saved.classes != scope.classes
        {
            return Err(changed());
        }
    }
    let (since, before, period) = date::class_range(db, req.date, now_ms())?;
    let selected = select(db, scope, req.name)?;
    let check = || {
        if db.state(GRANT)? != grant || select(db, scope, req.name)? != selected {
            return Err(changed());
        }
        Ok(())
    };
    let targets: Vec<_> = selected
        .groups
        .iter()
        .map(|chat| Target {
            account: chat.account_id.clone(),
            chat: chat.id.clone(),
        })
        .collect();
    let name = if req.name.is_empty() {
        "班群".to_string()
    } else {
        short(req.name, 28)
    };
    let label = format!("{name} · {period}");
    let mut out = match req.intent {
        Intent::Search(term) => {
            if term.is_empty() || term.chars().count() > 60 || term.chars().any(char::is_control) {
                return Err(issue(
                    "E_OWNER_CHAT_TERM",
                    "请写要查找的原话，例如「查班群聊天 分组」。",
                ));
            }
            let report = summary::literal(db, &targets, since, before, term)?;
            format_literal(db, &label, term, &report)?
        }
        Intent::Locate(term) => files(db, &targets, since, before, term, &label)?,
        Intent::Question(q) => {
            let today = time(db, &json!(now_ms()))?;
            let terms = assessment::topic(q);
            let detail = if terms.is_empty() { "" } else {
                "只考虑课堂测验或小测。务必把原测验通知单独列在 conclusions 并附来源，即便日期已过。仅在同一测验明确调整时用 changes 引用更正原话。附件名、其他活动、其他考试的更改不算。"
            };
            let question = format!(
                "北京时间现在是{today}。只整理本次班群的正式通知。推广、征询、猜测和提问不是安排。相对日期按每条原话的时间解释，区分已过期和当前事项。改期需要明确更正的原话，若无依据请列为待确认。{detail}本人问题为「{q}」。"
            );
            let report = summary::answer_topic(db, &targets, (since,before), &question, terms, check)
            .map_err(|err| match err.code.as_str() {
                "E_SUMMARY_LOCAL_MODEL" | "E_SUMMARY_MODEL_MISMATCH" | "E_MODEL_CONFIG" => issue(
                    &err.code,
                    "班群问答需要为所查群分别授权同一本机模型。也可用「查班群聊天 关键词」查原话。",
                ),
                _ => summary_error(err),
            })?;
            class_summary(db, &label, q, &report)?
        }
    };
    check()?;
    if selected.incomplete {
        out.push_str("\n部分班群来源未核实或未读完，请核对近期通知。");
    }
    Ok(text_response(out))
}

fn promotion(text: &str) -> bool {
    [
        "广告",
        "推广",
        "优惠券",
        "扫码领",
        "拼团",
        "报名返现",
        "限时优惠",
        "加微信",
        "特价",
        "满减",
    ]
    .iter()
    .any(|s| text.contains(s))
}

fn files(
    db: &Store,
    targets: &[Target],
    since: i64,
    before: i64,
    term: &str,
    label: &str,
) -> Result<String> {
    let suffix = file_subject(term).ok_or_else(wrong_group)?;
    let course = term.strip_suffix(suffix).ok_or_else(wrong_group)?
        .trim().trim_end_matches('的').replace(' ', "").to_lowercase();
    let needle = if suffix == "分组表" { "分组" } else { suffix };
    let mut found = Vec::new();
    for target in targets {
        // The four newest literal hits may all be questions *about* a file.
        // Narrow by candidate timestamp, then use the same checked projection
        // as other searches instead of trusting raw XML or paths.
        let mut cursor = None;
        loop {
            let page = db.message_page_in_range(
                &target.account,
                &target.chat,
                100,
                (Some(since), Some(before)),
                Some(needle),
                cursor.as_deref(),
            )?;
            for m in page
                .messages
                .iter()
                .rev()
                .filter(|m| m.kind == crate::domain::MessageKind::Other)
            {
                let Some(t) = m.timestamp_ms.filter(|t| (since..before).contains(t)) else {
                    continue;
                };
                let report = summary::literal(db, std::slice::from_ref(target), t, t + 1, needle)?;
                if let Some(file) = array(&report, "hits").iter().find(|row| {
                    let title = s(row, "quote");
                    s(row, "message_id") == m.id
                        && s(row, "source_type") == "file_title"
                        && title.replace(' ', "").to_lowercase().contains(&course)
                        && !promotion(title)
                        && title.rsplit_once('.').is_some_and(|(_, ext)| {
                            matches!(
                                ext.to_ascii_lowercase().as_str(),
                                "xlsx" | "xls" | "csv" | "et" | "pdf" | "docx" | "doc" | "wps"
                            )
                        })
                }) {
                    found.push(file.clone());
                    break;
                }
            }
            if found
                .last()
                .is_some_and(|r| s(r, "conversation_id") == target.chat)
                || page.next_cursor.is_none()
            {
                break;
            }
            cursor = page.next_cursor;
        }
    }
    found.sort_by_key(|r| std::cmp::Reverse(r["outer_timestamp_ms"].as_i64()));
    let mut out = format!("{label} · 本机可读记录（北京时间）");
    if found.is_empty() {
        out.push_str("\n未找到可核实的匹配文件。");
        let mentions = summary::literal(db, targets, since, before, term)?;
        for row in array(&mentions, "hits")
            .iter()
            .filter(|row| {
                let quote = s(row, "quote");
                matches!(s(row, "source_type"), "text" | "quote" | "forward")
                    && !promotion(quote)
                    && !quote.contains(['?', '？'])
                    && !quote.contains("在哪个群")
            })
            .take(2)
        {
            out.push_str(&format!("\n仅文字提及 · {}", source(db, row, term)?));
        }
    }
    for row in found.iter().take(3) {
        out.push_str(&format!("\n{}", source(db, row, needle)?));
    }
    if found.len() > 3 {
        out.push_str("\n仅列最近命中的三个群。");
    }
    out.push_str("\n未读取文件正文或未取得的附件。");
    Ok(out)
}

fn change_marker(row: &Value) -> Option<&'static str> {
    let quote = s(row, "quote");
    if !matches!(s(row, "source_type"), "text" | "quote" | "forward")
        || promotion(quote)
        || quote.contains(['?', '？'])
        || [
            "请问",
            "是否",
            "会不会",
            "可能",
            "听说",
            "建议",
            "要不要",
            "改期吗",
            "改不改",
        ]
        .iter()
        .any(|w| quote.contains(w))
    {
        return None;
    }
    [
        "改到",
        "改至",
        "改在",
        "改成",
        "改为",
        "调整为",
        "调整到",
        "调整至",
        "更正",
        "延期",
        "推迟",
        "提前",
        "取消",
        "不变",
        "不改",
        "改期",
    ]
    .into_iter()
    .find(|v| quote.contains(v))
}

fn class_summary(db: &Store, label: &str, q: &str, report: &Value) -> Result<String> {
    if !assessment::topic(q).is_empty() {
        return assessment::render(db, label, q, report);
    }
    if !["改", "推迟", "延期", "提前", "取消"]
        .iter()
        .any(|v| q.contains(v))
    {
        // The model supplies a selection of archive references. An old
        // “today” or a promotion cannot justify a current class arrangement.
        let today = (now_ms() + 28_800_000).div_euclid(86_400_000);
        let mut safe = Value::Object(Default::default());
        safe["unreadable_entries"] = report["unreadable_entries"].clone();
        safe["conversations"] = report["conversations"].clone();
        for key in ["conclusions", "changes", "pending", "responsibilities"] {
            let rows = array(report, key)
                .iter()
                .filter(|item| {
                    let text = s(item, "text");
                    let evidence = array(item, "sources");
                    if promotion(text) || evidence.iter().any(|r| promotion(s(r, "quote"))) {
                        return false;
                    }
                    if [
                        "今天", "今日", "今晚", "明天", "明日", "明晚", "后天", "本周", "这周",
                        "下周",
                    ]
                    .iter()
                    .any(|v| text.contains(v))
                        && evidence.iter().any(|r| {
                            r["source_timestamp_ms"].as_i64().is_none_or(|ms| {
                                (ms.saturating_add(28_800_000)).div_euclid(86_400_000) != today
                            })
                        })
                    {
                        return false;
                    }
                    if key == "changes"
                        || ["改到", "改为", "改期", "延期", "推迟", "提前", "取消"]
                            .iter()
                            .any(|v| text.contains(v))
                    {
                        return evidence
                            .iter()
                            .any(|r| change_marker(r).is_some() && s(r, "quote").contains(text));
                    }
                    true
                })
                .cloned()
                .collect();
            safe[key] = Value::Array(rows);
        }
        return format_summary(db, label, &safe);
    }
    let mut seen = BTreeSet::new();
    let mut sources = Vec::new();
    for item in ["conclusions", "changes", "pending"]
        .into_iter()
        .flat_map(|key| array(report, key))
    {
        for row in array(item, "sources") {
            let quote = s(row, "quote");
            let tests = ["测验", "小测", "考试", "测试"];
            if tests.iter().any(|v| q.contains(v)) && !tests.iter().any(|v| quote.contains(v)) {
                continue;
            }
            let Some(marker) = change_marker(row) else {
                continue;
            };
            if seen.insert((
                s(row, "conversation_id"),
                s(row, "message_id"),
                s(row, "nested_path"),
            )) {
                sources.push((row, marker));
            }
        }
    }
    sources.sort_by_key(|(row, _)| std::cmp::Reverse(row["outer_timestamp_ms"].as_i64()));
    let mut out = format!("{label} · 本机可读通知（北京时间）");
    if sources.is_empty() {
        out.push_str("\n未找到能确认改期的明确原话，暂不能确定新日期。");
    } else {
        out.push_str("\n以下为相关原话，按发布时间倒序。相对日期以原话当天为准。");
        for (row, marker) in sources.iter().take(3) {
            out.push_str(&format!("\n{}", source(db, row, marker)?));
        }
    }
    if report["unreadable_entries"].as_u64().unwrap_or_default() > 0 {
        out.push_str("\n部分图片、文件或消息未读到，请核对原件。");
    }
    Ok(out)
}
