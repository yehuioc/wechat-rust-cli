//! Explicit owner queries only. Project tasks and file pickup remain separate.
use super::*;
use crate::{
    core::{cli::Target, summary},
    domain::Conversation,
};
mod classes;
mod date;

pub(super) fn class_request(text: &str) -> bool {
    classes::request(text).is_some()
}

pub(super) fn class_answer(db: &Store, scope: &Access, text: &str) -> Result<Response> {
    classes::answer(db, scope, text)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lookup<'a> {
    Literal(&'a str),
    Summary(&'a str),
    Groups(&'a str),
    Progress,
}

fn parts(raw: &str) -> Option<(&str, Lookup<'_>)> {
    let raw = raw.trim();
    let raw = raw.strip_prefix("请").unwrap_or(raw).trim_start();
    for (verb, marker) in [
        ("查", "聊天"),
        ("总结", "聊天"),
        ("", "查原话"),
        ("", "查聊天"),
        ("", "总结聊天"),
        ("", "群里最后怎么说"),
    ] {
        let Some(body) = raw.strip_prefix(verb) else {
            continue;
        };
        let Some((mut name, mut rest)) = body.split_once(marker) else {
            continue;
        };
        // A chat's display name can itself contain “聊天”. Do not drop the
        // remainder of that name and its date, widening a single-chat request.
        if marker == "聊天"
            && let Some((inside, _)) = rest.split_once(marker)
            && (!inside.starts_with([' ', '\t', '，', ',', '：', ':'])
                || date::split(inside.trim().trim_end_matches('的').trim())
                    .1
                    .is_some())
        {
            (name, rest) = body.rsplit_once(marker)?;
        }
        let address = name
            .trim()
            .strip_suffix('的')
            .unwrap_or(name.trim())
            .trim_end();
        let rest = if marker.ends_with("聊天") {
            rest.strip_prefix("记录").unwrap_or(rest)
        } else {
            rest
        };
        let subject = rest
            .trim_start_matches([' ', '\t', '，', ',', '：', ':'])
            .trim_end_matches([' ', '\t', '？', '?', '。', '！', '!']);
        return Some((
            address,
            if marker == "群里最后怎么说" {
                Lookup::Groups(subject)
            } else if verb == "总结" || marker == "总结聊天" {
                Lookup::Summary(subject)
            } else {
                Lookup::Literal(subject.trim_matches(['“', '”', '「', '」', '"']).trim())
            },
        ));
    }
    None
}

// The caller can reserve explicit chat requests even with a missing or
// ambiguous grant, so they never fall through to a directory lookup.
pub(super) fn recognizes(text: &str) -> bool {
    parts(text).is_some()
}

fn wrong_chat() -> Diagnostic {
    issue(
        "E_OWNER_CHAT_SCOPE",
        "请指定一个已授权项目。如需单个会话，请写项目内唯一的会话全名。群聊提问不能指定私聊。",
    )
}

pub(super) fn answer(
    db: &Store,
    scope: &Access,
    project: &str,
    text: &str,
) -> Option<Result<Response>> {
    let (address, lookup) = parts(text).or_else(||project_question(text,project))?;
    Some(run(db, scope, project, address, lookup))
}

// A dated request is a question about that historical window, not a request
// for the delta of the most recent scheduler run. Only a complete project
// alias may take this shortcut; project names embedded in titles are not one.
fn project_question<'a>(raw: &'a str, project: &str) -> Option<(&'a str, Lookup<'a>)> {
    let raw = raw.trim().trim_end_matches(['？','?','。','！','!']);
    let raw = raw.strip_prefix("请").unwrap_or(raw).trim();
    let raw = ["帮我看一下", "帮我看看","帮我查一下","帮我查查","帮我看下","帮我","看看","查一下","总结一下"]
        .into_iter().find_map(|v|raw.strip_prefix(v)).unwrap_or(raw).trim();
    for tail in ["有什么变化", "有哪些变化", "有何更新", "有哪些更新", "改了什么", "发生了什么", "有什么进展","有哪些进展","的变化","的进展","的新进展"] {
        let Some(head) = raw.strip_suffix(tail) else {continue};
        let address = head.trim_end();
        let (name, period) = date::split(address);
        if period.is_some() && export::identifies(name, project) {
            return Some((address, Lookup::Progress));
        }
    }
    for tail in ["甲方最后要求周报写什么","最后要求周报写什么","周报到底要写什么","周报要写什么","目前有什么要求","有哪些要求","有什么要求","当前要求是什么","最新要求是什么"] {
        let Some(head) = raw.strip_suffix(tail) else {continue};
        let address = head.trim().trim_end_matches(['的','，',',',' ']);
        let (name, _) = date::split(address);
        if export::identifies(name,project) {
            return Some((address, Lookup::Summary(if tail.contains("周报") {
                "最后要求周报写什么？只根据明确说出周报需要包含哪些内容的原话，列出各项要求和明确排除的内容，附提出人。不把收材料或提交时间当成周报内容。"
            } else {
                "当前可核实的要求有哪些？区分明确通知、分工、时间、建议和他人猜测。不能仅因没有个人待办而省略针对整个项目的要求，不能把他人或团队任务指派给本人。"
            })));
        }
    }
    None
}

fn run(
    db: &Store,
    scope: &Access,
    project: &str,
    address: &str,
    lookup: Lookup<'_>,
) -> Result<Response> {
    if !scope.chat_query {
        return Err(issue(
            "E_OWNER_CHAT_DENIED",
            "此项目未授权助手查询聊天。待办和底稿授权不包含聊天查询。",
        ));
    }
    if let Lookup::Literal(term) = lookup
        && (term.is_empty() || term.chars().count() > 60 || term.chars().any(char::is_control))
    {
        return Err(issue(
            "E_OWNER_CHAT_TERM",
            "请提供 1 至 60 个字的原话片段，例如「项目名查原话 周报」。",
        ));
    }
    if address.is_empty() || address.chars().any(char::is_control) {
        return Err(wrong_chat());
    }
    let binding = scope.projects.get(project).ok_or_else(changed)?;
    let grant = db.state(GRANT)?;
    if grant.is_some() {
        let saved = load_protected::<Option<Access>>(db, GRANT, ENTROPY)?
            .flatten()
            .ok_or_else(changed)?;
        if !saved.chat_query
            || saved.owner != scope.owner
            || saved.revision != scope.revision
            || saved.account != scope.account
            || saved.projects.get(project) != Some(binding)
        {
            return Err(changed());
        }
    }
    let (who, when) = if export::identifies(address, project) {
        (address, None)
    } else {
        date::split(address)
    };
    let (since, before, day) = date::range(db, when, start_ms(db, &binding.since)?, now_ms())?;
    let groups = matches!(lookup, Lookup::Groups(_));
    let mut label = short(project, 30);
    let single = !export::identifies(who, project);
    let current = || -> Result<Vec<Conversation>> {
        if db.state(GRANT)? != grant {
            return Err(changed());
        }
        if single {
            let chat =
                export::chat(db, scope, project, who).map_err(|err| match err.code.as_str() {
                    "E_OWNER_EXPORT_REQUEST" | "E_OWNER_EXPORT_CHAT" => wrong_chat(),
                    _ => err,
                })?;
            if !who
                .strip_suffix(&chat.display_name)
                .is_some_and(|prefix| export::identifies(prefix.trim_end(), project))
                || (groups && chat.kind != ConversationKind::Group)
            {
                return Err(wrong_chat());
            }
            return Ok(vec![chat]);
        }
        scope.project(db, &Snapshot::load(db)?, project)?;
        let mut selected = Vec::new();
        for id in &binding.chats {
            let chat = db.conversation(&scope.account, id)?;
            if !groups || chat.kind == ConversationKind::Group {
                selected.push(chat);
            }
        }
        if selected.is_empty() {
            return Err(wrong_chat());
        }
        Ok(selected)
    };
    let selected = current()?;
    let check = || {
        if current()? != selected {
            return Err(changed());
        }
        Ok(())
    };
    if single {
        label.push_str(&format!(" · {}", short(&selected[0].display_name, 24)));
    } else if groups {
        label.push_str(" · 仅群聊");
    }
    if let Some(day) = day {
        label.push_str(&format!(" · {day}"));
    }
    let targets: Vec<_> = selected
        .iter()
        .map(|chat| Target {
            account: scope.account.clone(),
            chat: chat.id.clone(),
        })
        .collect();

    let output = match lookup {
        Lookup::Literal(term) => {
            let report = summary::literal(db, &targets, since, before, term)?;
            format_literal(db, &label, term, &report)?
        }
        Lookup::Summary(_) | Lookup::Groups(_) | Lookup::Progress => {
            let question = match lookup {
                Lookup::Summary(q) => q.to_owned(),
                Lookup::Progress => "仅总结本时段项目成果、新要求、改期、撤回或需跟进的决定。提炼三项最重要的事项，按先后变化说明，优先采用最终的实物交付证据。忽略问候、行程、赶路、个人情绪或同一句话的转述。不确定是否完成就写待确认。区分本人交付和他人计划。".to_owned(),
                Lookup::Groups("") => "群里最后怎么说？".into(),
                Lookup::Groups(topic) => format!("{topic}，群里最后怎么说？"),
                _ => unreachable!(),
            };
            let weekly = question.contains("周报") && ["要求","写什么","写哪些","改动","内容"]
                .iter().any(|v|question.contains(v));
            let report = if weekly {
                summary::answer_topic(db,&targets,(since,before),&question,&["周报"],check)
            } else {
                summary::answer_checked(db,&targets,Some(since),Some(before),&question,None,check)
            }.map_err(summary_error)?;
            let summary = format_summary(db, &label, &report)?;
            if lookup == Lookup::Progress {
                with_deliveries(db, scope, project, since, before, summary)?
            } else { summary }
        }
    };
    // A query can span many model calls. Recheck the live project and
    // snapshot before returning any excerpt to the transport.
    check()?;
    Ok(text_response(output))
}

// Model summaries may omit a submission, especially when its source was
// near the start of a long week. A delivery comes from the recorded event
// and an exact message, never the current task state or a date in its title.
fn with_deliveries(
    db:&Store, scope:&Access, project:&str, since:i64, before:i64, summary:String
)->Result<String> {
    use crate::domain::Direction;
    let doc=Snapshot::visible(db,scope)?;
    scope.project(db,&doc,project)?;
    let mut facts=BTreeSet::new();
    for task in doc.tasks(project) {
        if s(task,"source_kind")=="selected" { continue; }
        for evt in array(task,"delivery_events") {
            let kind=s(evt,"status");
            let state=match kind {
                "submitted"=>"已提交",
                "accepted"=>"明确验收",
                "resubmit"=>"要求重交",
                _=>continue
            };
            let mut origins = array(task,"origins").iter().filter(|o|
                s(o,"account")==scope.account && s(o,"conversation_id")==s(evt,"conversation_id")
                && s(o,"message_id")==s(evt,"message_id") && s(o,"nested_path").is_empty());
            let Some(row)=origins.next() else { continue; };
            let Some(ms)=row["outer_timestamp_ms"].as_i64().filter(|n|(since..before).contains(n)) else{continue};
            if origins.next().is_some(){continue}
            let Ok(msg)=db.message(&scope.account,s(row,"conversation_id"),s(row,"message_id")) else{continue};
            if msg.timestamp_ms!=Some(ms) || msg.id!=s(row,"message_id") || msg.account_id!=scope.account
                || msg.conversation_id!=s(row,"conversation_id")
                || msg.direction!=if kind=="submitted" { Direction::Outgoing } else { Direction::Incoming } {continue}
            let title=s(task,"title").strip_prefix(project).unwrap_or(s(task,"title")).trim_start_matches([' ','·']);
            let stamp=time(db,&json!(ms))?;
            let conversation = db.conversation(&scope.account,&msg.conversation_id)?;
            facts.insert((ms,format!("{} · {} · {} · {}",stamp,short(title,32),state,short(&conversation.display_name,32))));
        }
    }
    if facts.is_empty(){return Ok(summary)}
    let mut out=String::from("时段内的交付记录（北京时间，提交与验收分开）");
    for (_,item) in facts.iter().rev().take(6) {out.push('\n');out.push_str(item);}
    if facts.len()>6 {out.push_str("\n仅列最近六次，可按日期再查。")}
    out.push_str("\n\n");
    out.push_str(&summary);
    Ok(out)
}

fn summary_error(err: Diagnostic) -> Diagnostic {
    let message = match err.code.as_str() {
        "E_SUMMARY_LOCAL_MODEL" | "E_SUMMARY_MODEL_MISMATCH" | "E_MODEL_CONFIG" => {
            "总结需要每个所查会话分别授权同一本机模型，当前配置缺失或不一致。可保留所选会话和日期，用「查…聊天 关键词」查原话。"
        }
        "E_MODEL_KEY" => "本机模型凭证不可用，未生成总结。可按原范围查原话。",
        "E_MODEL_CONTEXT_LIMIT" => "本次文字或图片超出模型容量，未完成总结。可指定日期缩小范围，或直接查原话。",
        code if code.starts_with("E_MODEL_") => "本机模型未能完成总结。可按原范围查原话。",
        _ => return err,
    };
    issue(&err.code, message)
}

// Project sources use DateTimeOffset's round-trip format. Require an explicit
// offset and round sub-millisecond starts up so no pre-grant row is admitted.
pub(super) fn start_ms(db: &Store, value: &str) -> Result<i64> {
    let stamp = value.get(..19).ok_or_else(changed)?;
    let tail = value.get(19..).ok_or_else(changed)?;
    let zone_start = tail.find(['+', '-', 'Z']).ok_or_else(changed)?;
    let (fraction, zone) = tail.split_at(zone_start);
    if zone != "Z" && (zone.len() != 6 || zone.as_bytes()[3] != b':') {
        return Err(changed());
    }
    let sub_ms = if fraction.is_empty() {
        0
    } else {
        let part = fraction.strip_prefix('.').ok_or_else(changed)?;
        if part.is_empty() || part.len() > 7 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(changed());
        }
        let ticks = part.parse::<u32>().map_err(|_| changed())? * 10u32.pow(7 - part.len() as u32);
        i64::from(ticks.div_ceil(10_000))
    };
    let seconds: i64 = db
        .conn
        .query_row(
            "SELECT unixepoch(?1) WHERE strftime('%Y-%m-%dT%H:%M:%S', ?2, '+0 seconds')=?2",
            [format!("{stamp}{zone}"), stamp.to_owned()],
            |row| row.get(0),
        )
        .map_err(|_| changed())?;
    Ok(seconds * 1000 + sub_ms)
}

fn time(db: &Store, timestamp: &Value) -> Result<String> {
    let Some(ms) = timestamp.as_i64() else {
        return Ok("时间不详".to_owned());
    };
    db.conn
        .query_row(
            "SELECT coalesce(strftime('%Y-%m-%d %H:%M:%S', ?1, 'unixepoch', '+8 hours'),'时间不详')",
            [ms.div_euclid(1000)],
            |row| row.get(0),
        )
        .map_err(|_| invalid())
}

// Keep the actual hit visible even when it is far beyond the first line.
fn excerpt(body: &str, term: &str) -> String {
    let (before, after) = if term.is_empty() {
        ("", body)
    } else {
        let Some(parts) = body.split_once(term) else {
            return String::new();
        };
        parts
    };
    let start = before
        .char_indices()
        .rev()
        .nth(23)
        .map(|(n, _)| n)
        .unwrap_or(0);
    let end = after
        .char_indices()
        .nth(if term.is_empty() { 64 } else { 36 })
        .map(|(n, _)| n)
        .unwrap_or(after.len());
    format!(
        "{}{}{}{}{}",
        if start > 0 { "…" } else { "" },
        &before[start..],
        term,
        &after[..end],
        if end < after.len() { "…" } else { "" }
    )
    .replace(char::is_control, " ")
}

fn source(db: &Store, row: &Value, term: &str) -> Result<String> {
    let label = |name: &str, default: &str| {
        if name.trim().is_empty() {
            default.to_owned()
        } else {
            short(name, 16)
        }
    };
    let chat = label(s(row, "conversation_name"), "会话名不详");
    let who = label(s(row, "source_sender_name"), "作者不详");
    let when = time(db, &row["source_timestamp_ms"])?;
    let mut origin = format!("{chat} · {when} · {who}");
    if !s(row, "nested_path").is_empty() {
        let outer = label(s(row, "outer_sender_name"), "转发人不详");
        let at = time(db, &row["outer_timestamp_ms"])?;
        let kind = if s(row, "source_type") == "quote" {
            "引用"
        } else {
            "转发"
        };
        origin = format!("{chat} · {at} · {outer}{kind}\n{when} · {who}");
    }
    let quote = match s(row, "source_type") {
        "image" => match row["media_quality"][0].as_str() {
            Some("original") => "［图片］".to_owned(),
            Some("thumbnail") => "［缩略图］".to_owned(),
            _ => "［图片，原件质量未确认］".to_owned(),
        },
        "file_title" => format!("文件名「{}」", excerpt(s(row, "quote"), term)),
        _ => format!("「{}」", excerpt(s(row, "quote"), term)),
    };
    Ok(format!("{origin}\n{quote}"))
}

fn format_literal(db: &Store, project: &str, term: &str, report: &Value) -> Result<String> {
    let mut text = format!("{project} · 本机归档字面匹配，仅供核对（北京时间）");
    let hits = array(report, "hits");
    if hits.is_empty() {
        text.push_str("\n在所选范围的可读文字中未找到这段原话。");
    }
    let mut shown = 0;
    for item in hits {
        let block = source(db, item, term)?;
        if text.len() + block.len() >= 3750 || text.chars().count() + block.chars().count() >= 1100
        {
            break;
        }
        text.push('\n');
        text.push_str(&block);
        shown += 1;
    }
    if report["total"].as_u64().unwrap_or_default() > shown {
        text.push_str("\n仅列出最近的匹配。可提供更具体的原话。");
    }
    if report["unreadable_entries"].as_u64().unwrap_or_default() > 0 {
        text.push_str("\n图片、文件正文或缺失条目未参与文字检索。");
    }
    Ok(text)
}

// A long group notice often begins with a list of @mentions. Surface the
// actual clause behind the answer, always copied from the cited archive row.
fn supporting_phrase<'a>(row:&Value, claim:&'a str)-> &'a str {
    let quote=s(row,"quote");
    if quote.chars().take(65).count()<=64 {
        return "";
    }
    let ends=claim.char_indices().map(|(n,_)|n).take(121).chain(std::iter::once(claim.len())).collect::<Vec<_>>();
    for width in [18,12,8,5,4,3] {
        for slice in ends.windows(width+1) {
            let phrase=&claim[slice[0]..slice[width]];
            if phrase.len() <= 90 && phrase.chars().filter(|c| c.is_alphanumeric()).count()>=3
                && quote.contains(phrase) {
                return phrase;
            }
        }
    }
    ""
}

fn format_summary(db: &Store, project: &str, report: &Value) -> Result<String> {
    let mut text = format!("{project} · 本机归档总结（北京时间）");
    let mut using = 0;
    let mut more = false;
    for (field, heading) in [
        ("conclusions", "结论"),
        ("changes", "变化"),
        ("responsibilities", "本人责任"),
        ("pending", "待确认"),
    ] {
        for item in array(report, field) {
            let evidence = array(item, "sources");
            if evidence.is_empty() {
                return Err(invalid());
            }
            // Keep a claim and all of its evidence together. Leave room for
            // gap notices under both the owner's character and transport limits.
            if using + evidence.len() > 6 {
                more = true;
                continue;
            }
            let mut block = format!("\n{heading} · {}", short(s(item, "text"), 120));
            for row in evidence {
                block.push('\n');
                block.push_str(&source(db, row, supporting_phrase(row,s(item,"text")))?);
            }
            if text.len() + block.len() > 3750
                || text.chars().count() + block.chars().count() > 1100
            {
                more = true;
                continue;
            }
            using += evidence.len();
            text.push_str(&block);
        }
    }
    if more {
        text.push_str("\n部分内容及依据较长，未列出。可按具体问题再问。");
    } else if using == 0 {
        text.push_str("\n已获准的可读材料不足以给出有原话支持的结论。");
    }
    if report["topic_excluded_entries"].as_u64().unwrap_or_default() > 0 {
        text.push_str("\n已按主题检索相关消息、可能的更正及可用图片。");
    }
    if report["unreadable_entries"].as_u64().unwrap_or_default() > 0 {
        text.push_str("\n部分图片、文件或消息内容未读到，请核对原件。");
    }
    if array(report, "conversations")
        .iter()
        .any(|chat| chat["history"]["complete"] == false)
    {
        text.push_str("\n本机归档尚未确认覆盖完整历史。");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    mod classes;
    mod scoped;
    use super::super::tests::fixture;
    use super::*;
    use crate::domain::{Direction, Message, MessageKind, MessagePage, ReadMode};

    const PROJECT: &str = "示例大学星辰桥";

    fn save(db: &mut Store, access: &Access, chat: &str, rows: Vec<(i64, String)>) {
        let c = db.conversation(&access.account, chat).unwrap();
        let messages = rows
            .into_iter()
            .enumerate()
            .map(|(index, (ms, text))| Message {
                account_id: access.account.clone(),
                conversation_id: chat.to_owned(),
                id: format!("SECRET_ID_{index}"),
                sender_id: Some("SECRET_SENDER".to_owned()),
                sender_name: Some("小张".to_owned()),
                timestamp_ms: Some(ms),
                sequence: Some(index as i64),
                direction: Direction::Incoming,
                kind: if text.starts_with("<appmsg>") {
                    MessageKind::Other
                } else {
                    MessageKind::Text
                },
                text: Some(text),
                media: vec![],
            })
            .collect();
        db.commit_page(
            &c,
            &ReadMode::History,
            None,
            &MessagePage {
                messages,
                backfill_ids: vec![],
                next_cursor: Some("end".to_owned()),
                has_more: false,
                coverage: Default::default(),
                diagnostics: vec![],
            },
            false,
        )
        .unwrap();
    }

    fn ask(db: &Store, access: &Access, input: &str) -> Result<String> {
        let mut cursor = Cursor::default();
        match cursor
            .answer(db, input, Some(access), false)
            .expect("unrecognized chat request")?
        {
            Response::Text(output) => Ok(output),
            _ => panic!("a read-only chat query must not prepare or return a file"),
        }
    }

    #[test]
    fn explicit_chat_requests_do_not_steal_agenda_or_pickup_input() {
        for (raw, expected) in [
            ("查星辰桥聊天 周报", Lookup::Literal("周报")),
            (
                "请星辰桥查原话 “第一版 图纸”",
                Lookup::Literal("第一版 图纸"),
            ),
            ("总结示例大学星辰桥聊天", Lookup::Summary("")),
            (
                "总结星辰桥聊天，周报改到哪天？",
                Lookup::Summary("周报改到哪天"),
            ),
            ("星辰桥群里最后怎么说 周报", Lookup::Groups("周报")),
        ] {
            let (address, lookup) = parts(raw).unwrap();
            assert!(export::identifies(address, PROJECT));
            assert_eq!(lookup, expected);
        }
        for raw in [
            "星辰桥周报的要求和原话",
            "准备第一项",
            "别查星辰桥聊天 周报",
            "查其他星辰桥聊天 周报",
            "他说总结星辰桥聊天",
            "把星辰桥周报.pdf发给我",
        ] {
            assert!(!parts(raw).is_some_and(|(address, _)| export::identifies(address, PROJECT)));
        }
    }

    #[test]
    fn owner_lookup_has_an_independent_grant_and_an_explicit_lower_bound() {
        let (_tmp, mut db, mut access) = fixture();
        let start = start_ms(&db, &access.projects[PROJECT].since).unwrap();
        assert_eq!(
            start_ms(&db, "1970-01-01T08:00:00.0000001+08:00").unwrap(),
            1
        );
        assert_eq!(start_ms(&db, "1970-01-01T00:00:00.3450000Z").unwrap(), 345);
        for invalid in [
            "now",
            "",
            "2026-12-01",
            "2026-02-30T00:00:00+08:00",
            "2026-01-01T00:00:00",
        ] {
            assert!(start_ms(&db, invalid).is_err());
        }
        save(
            &mut db,
            &access,
            "g1",
            vec![
                (start - 1, "周报 SECRET_BEFORE".into()),
                (start, "周报从今天开始".into()),
                (now_ms() + 100_000, "周报 SECRET_FUTURE".into()),
            ],
        );
        save(&mut db,&access,"g2",vec![(start+1,
            "<appmsg><type>57</type><title>请看</title><refermsg><type>1</type><createtime>1</createtime><displayname>小王</displayname><content>周报补充要求</content><url>SECRET_XML</url></refermsg></appmsg>".into())]);
        save(
            &mut db,
            &access,
            "p",
            vec![(start + 2, format!("{}周报.pdf 已提交", "字".repeat(150)))],
        );
        save(
            &mut db,
            &access,
            "c",
            vec![(start + 3, "周报 SECRET_CLASS".into())],
        );
        assert_eq!(
            ask(&db, &access, "星辰桥查原话 周报").unwrap_err().code,
            "E_OWNER_CHAT_DENIED"
        );
        access.chat_query = true;
        for raw in ["星辰桥查原话", "查星辰桥聊天 ？", "星辰桥查原话 「」"] {
            assert_eq!(
                ask(&db, &access, raw).unwrap_err().code,
                "E_OWNER_CHAT_TERM"
            );
        }
        let text = ask(&db, &access, "查星辰桥聊天 周报").unwrap();
        for wanted in [
            "字面匹配",
            "g1",
            "2026-10-21 00:00",
            "周报从今天开始",
            "g2",
            "引用",
            "小王",
            "周报补充要求",
            "p · ",
            "周报.pdf 已提交",
        ] {
            assert!(text.contains(wanted), "{wanted}");
        }
        assert!(
            !text.contains("SECRET") && !text.contains("结论") && !text.contains(&access.account)
        );
        let pdf = ask(&db, &access, "星辰桥查原话 周报.pdf").unwrap();
        assert!(pdf.contains("周报.pdf 已提交") && !pdf.contains("周报补充要求"));
        let original = ask(&db, &access, "星辰桥周报的要求和原话").unwrap();
        assert!(original.contains("请汇总本周进度") && !original.contains("字面匹配"));
        for raw in ["总结星辰桥聊天 周报", "星辰桥群里最后怎么说 周报"] {
            let error = ask(&db, &access, raw).unwrap_err();
            assert_eq!(error.code, "E_SUMMARY_LOCAL_MODEL");
            assert!(error.message.contains("本机模型") && !error.message.contains("SECRET"));
        }
        assert!(!db.root.join("agenda/工作底稿").exists());
        assert!(!db.root.join("agenda/project-task-actions.json").exists());
        assert!(db.jobs(1).unwrap().is_empty());
    }

    #[test]
    fn changed_project_and_broad_result_flood_do_not_leak() {
        let (_tmp, mut db, mut access) = fixture();
        access.chat_query = true;
        let start = start_ms(&db, &access.projects[PROJECT].since).unwrap();
        save(
            &mut db,
            &access,
            "g1",
            (1..=20)
                .map(|n| (start + n, format!("报告-{n}。{}", "内".repeat(500))))
                .collect(),
        );
        let result = ask(&db, &access, "星辰桥查原话 报告").unwrap();
        assert!(
            result.contains("报告-20。") && !result.contains("报告-1。") && result.contains("最近")
        );
        assert!(result.chars().count() <= 1200);
        let dir = directory(&db).unwrap();
        let mut source = load_json(&dir, "project-sources.json").unwrap();
        source["projects"][0]["since"] = json!("2026-10-20T00:00:00+08:00");
        fs::write(dir.join("project-sources.json"), source.to_string()).unwrap();
        let err = ask(&db, &access, "星辰桥查原话 报告").unwrap_err();
        assert_eq!(err.code, "E_OWNER_AGENDA_SCOPE");
        assert!(!err.message.contains("报告-20"));
    }

    #[test]
    fn group_question_excludes_private_messages_and_their_model_settings() {
        use crate::core::config::{ModelConfig, ReplyConfig};
        let (_tmp, mut db, mut access) = fixture();
        access.chat_query = true;
        for chat in ["g1", "g2"] {
            let mut cfg = db.config(&access.account, chat).unwrap();
            cfg.reply = ReplyConfig::FullModel(ModelConfig {
                endpoint: "http://127.0.0.1:1/chat/completions".into(),
                api_key_env: "SYNTHETIC_UNSET_TEST".into(),
                model: "fixture".into(),
                vision: false,
                system_prompt: String::new(),
                timeout_seconds: 1,
                context_messages: 1,
                max_reply_chars: 100,
            });
            db.save_config(&cfg).unwrap();
        }
        save(
            &mut db,
            &access,
            "p",
            vec![(now_ms(), "周报 PRIVATE".into())],
        );
        let readonly = Store::open_read_only(&db.root, std::time::Duration::from_secs(1)).unwrap();
        let result = ask(&readonly, &access, "星辰桥群里最后怎么说 周报").unwrap();
        assert!(result.contains("材料不足") && !result.contains("PRIVATE"));
        assert_eq!(
            ask(&readonly, &access, "总结星辰桥聊天 周报")
                .unwrap_err()
                .code,
            "E_SUMMARY_LOCAL_MODEL"
        );
        let mut cursor = Cursor::default();
        cursor
            .answer(&readonly, "星辰桥", Some(&access), false)
            .unwrap()
            .unwrap();
        assert!(!cursor.options.is_empty());
        let Response::Text(result) = cursor
            .answer(&readonly, "星辰桥查原话 周报", Some(&access), false)
            .unwrap()
            .unwrap()
        else {
            panic!("expected a quote")
        };
        assert!(result.contains("周报 PRIVATE"));
        assert!(cursor.options.is_empty() && cursor.project.is_empty());
    }

    #[test]
    fn phone_displays_long_group_requirements_instead_of_only_mentions() {
        let (_tmp, db, _) = fixture();
        let body = format!("{}每人写一份工作简报，需要列出当前进度和后续安排。","@组员 ".repeat(30));
        let report=json!({"conclusions":[{"text":"简报需要列出当前进度和后续安排","sources":[{
            "conversation_name":"整理群","source_type":"text","quote":body,"source_sender_name":"工单同事"
        }]}]});
        let out=format_summary(&db,"项目",&report).unwrap();
        assert!(out.contains("「…") && out.contains("每人写一份工作简报，需要列出当前进度和后续安排。"));
    }

    #[test]
    fn phone_summary_shows_the_claim_and_real_evidence_without_sending_raw_ids() {
        let (_tmp, db, _access) = fixture();
        let source = json!({"conversation_name":"项目组","account_id":"SECRET","message_id":"SECRET",
            "source_sender_name":"组员甲","source_timestamp_ms":1000,"quote":"周报周五提交"});
        let item = json!({"text":"周五提交","sources":[source]});
        let report = json!({"conclusions":[item,item],"pending":[],"changes":[],"responsibilities":[item],
            "unreadable_entries":1});
        let result = format_summary(&db, PROJECT, &report).unwrap();
        assert!(
            result.contains("结论")
                && result.contains("本人责任")
                && result.contains("项目组")
                && result.contains("组员甲")
                && result.contains("周报周五提交")
                && result.contains("未读到")
        );
        assert!(!result.contains("SECRET"));
    }

    #[test]
    fn phone_preserves_multiple_claims_and_all_their_sources_within_the_limit() {
        let (_tmp, db, _access) = fixture();
        let source = |sender: &str, time: i64, quote: &str| {
            json!({
                "conversation_name":"合成群","source_sender_name":sender,"source_timestamp_ms":time,
                "quote":quote, "source_type":"text", "message_id":"HIDDEN"
            })
        };
        let change = source("林乔", 59000, "改到3月19日");
        let early = source("陈琳", 1000, "带折叠伞");
        let photo = json!({"conversation_name":"合成群", "source_sender_name":"李晨", "source_timestamp_ms":2000,
            "source_type":"image","media_quality":["original"],"media_sha256":["HIDDEN"]});
        let report = json!({"conclusions":[
            {"text":"改期后3月19日，物品不变","sources":[change,early]},
            {"text":"会场编号已核对","sources":[photo]},
            {"text":"超出范围","sources":[photo,early,change,source("不应泄漏",3000,"HIDDEN")]}
        ],"unreadable_entries":1});
        let result = format_summary(&db, PROJECT, &report).unwrap();
        for text in [
            "林乔",
            "3月19日",
            "陈琳",
            "带折叠伞",
            "李晨",
            "08:00:02",
            "［图片］",
            "会场编号已核对",
            "未列出",
            "未读到",
        ] {
            assert!(result.contains(text), "{text}");
        }
        for text in ["HIDDEN", "超出范围", "不应泄漏"] {
            assert!(!result.contains(text));
        }
        assert!(result.len() <= 4096 && result.chars().count() <= 1200);
    }
}
