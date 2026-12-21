//! Return only the submitted evidence of a particular project task. Neither
//! assignment messages nor other messages from the same second are evidence.
use super::*;
use crate::core::{conversation_reply::media_digests, export_summary::fingerprint};
use crate::domain::{Direction, MediaQuality, Message, MessageKind};

mod verify;

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::core::pickup) struct DeliveryProof {
    project: String,
    topic: String,
    task_hash: String,
    stem: String,
    manifest_hash: String,
    package: Package,
}

fn unavailable() -> Diagnostic {
    issue(
        "E_OWNER_DELIVERY_UNVERIFIED",
        "交付记录、归档或附件无法逐项核实，未返回资料包。请在电脑上核对原件。",
    )
}

impl DeliveryProof {
    pub(in crate::core::pickup::agenda) fn recheck(
        &self,
        db: &Store,
        scope: &Access,
        doc: &Snapshot,
    ) -> Result<()> {
        self.read(db, scope, doc).map(|_| ())
    }

    fn read(&self, db: &Store, scope: &Access, doc: &Snapshot) -> Result<(PathBuf, Vec<u8>)> {
        let current = select(db, scope, doc, &self.project, &self.topic)?;
        if current.task_hash != self.task_hash
            || !self
                .stem
                .strip_prefix("owner-delivery-")
                .is_some_and(|v| v.len() == 16 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(unavailable());
        }
        let dir = db.root.join("exports").join(&self.stem);
        let (hash, gaps) = verify::manifest(db, &dir, &current, false)?;
        if hash != self.manifest_hash
            || self.package.has_gaps != (gaps > 0)
            || self.package.messages != current.messages.len()
            || self.package.missing_attachments != 0
            || self.package.incomplete_entries != gaps
        {
            return Err(unavailable());
        }
        checked_zip(&data_dir(db)?.join("exports"), &self.stem, &self.package)
    }
}

fn request(text: &str) -> Option<(&str, &str)> {
    let text = text.trim().trim_end_matches(['。', '！', '!', '？', '?']);
    let text = text.strip_prefix('请').unwrap_or(text).trim_start();
    if let Some(args) = text.strip_prefix("取交付包") {
        return Some(args.split_once('|').unwrap_or(("", "")));
    }
    let rest = text.strip_prefix('把')?;
    let rest = ["发给我", "发我", "给我"]
        .into_iter()
        .find_map(|p| rest.strip_suffix(p))?
        .trim_end();
    let (project, item) = rest.split_once('的')?;
    let topic = item.trim();
    if let Some(term) = topic.strip_suffix("交付包") {
        return Some((project, term.trim_end_matches('的')));
    }
    (topic.ends_with("截图") || topic.ends_with("截图和说明")).then_some((project, topic))
}

pub(in crate::core::pickup::agenda) fn answer(
    db: &Store,
    access: Option<&Access>,
    text: &str,
    apply: bool,
) -> Option<Result<(Response, DeliveryProof)>> {
    let (who, topic) = request(text)?;
    Some((|| {
        let topic = topic.trim();
        if text.chars().any(char::is_control)
            || text.contains(['?', '？', '\u{2028}', '\u{2029}'])
            || who.trim().is_empty()
            || topic.contains(['|', '/', '\\', '*'])
            || !topic.chars().any(char::is_alphanumeric)
        {
            return Err(issue(
                "E_OWNER_DELIVERY_REQUEST",
                "请直接说「取交付包 项目名 | 具体任务标题」，未取件。",
            ));
        }
        let scope = access.filter(|s| s.export && s.chat_query).ok_or_else(|| {
            issue(
                "E_OWNER_DELIVERY_DISABLED",
                "取交付包需要同时获准查询该项目聊天和导出。未检索其他目录。",
            )
        })?;
        let mut names = scope.projects.keys().filter(|p| identifies(who.trim(), p));
        let Some(name) = names.next().filter(|_| names.next().is_none()) else {
            return Err(issue(
                "E_OWNER_DELIVERY_PROJECT",
                "未能唯一确定已授权项目。请写明完整项目名。",
            ));
        };
        prepare(db, scope, name, topic, apply)
    })())
}

fn data_dir(db: &Store) -> Result<&Path> {
    let raw = db.root.to_str().ok_or_else(invalid)?;
    Ok(Path::new(raw.strip_prefix(r"\\?\").unwrap_or(raw)))
}

fn missing() -> Diagnostic {
    issue(
        "E_OWNER_DELIVERY_MISSING",
        "交付物缺失、未下载、只有缩略图或无法核实可读原件。未返回不完整的资料包。",
    )
}

fn oversized() -> Diagnostic {
    issue("E_PICKUP_SIZE", "交付材料超过 25 MiB，未返回资料包。")
}

struct Selection {
    task_hash: String,
    title: String,
    messages: Vec<Message>,
}

fn title<'a>(task: &'a Value, project: &str) -> &'a str {
    let title = s(task, "title");
    title
        .strip_prefix(project)
        .and_then(|v| v.strip_prefix(" · "))
        .unwrap_or(title)
}

fn select(
    db: &Store,
    scope: &Access,
    doc: &Snapshot,
    project: &str,
    topic: &str,
) -> Result<Selection> {
    if !scope.export || !scope.chat_query || topic.trim().is_empty() {
        return Err(changed());
    }
    let snapshot = scope.project(db, doc, project)?;
    if s(snapshot, "refresh_state") != "updated" {
        return Err(issue(
            "E_OWNER_AGENDA_STALE",
            "该项目尚未更新，未使用旧取样生成交付包。",
        ));
    }
    let mut tasks = doc
        .tasks(project)
        .filter(|t| s(t, "source_kind") != "selected" && title(t, project).contains(topic));
    let task = tasks.next().ok_or_else(|| {
        issue(
            "E_OWNER_DELIVERY_NOT_FOUND",
            "已授权项目里没有找到对应任务。请核对完整项目名和任务标题。",
        )
    })?;
    if tasks.next().is_some() {
        return Err(issue(
            "E_OWNER_DELIVERY_AMBIGUOUS",
            "匹配到多项任务，未猜测版本。请用「取交付包 项目名 | 完整任务标题」指定一项。",
        ));
    }
    if !std::ptr::eq(
        task,
        unique(array(&doc.all, "project_tasks"), "id", s(task, "id"))?,
    ) || doc.status(task) != Status::Submitted
        || task["ownership"] != "mine"
        || task["tracking_missing"] == true
        || task["personal"]["needs_review"] == true
        || task["evidence_status"] != "submitted"
        || task["delivery_status"] != "submitted"
    {
        return Err(issue(
            "E_OWNER_DELIVERY_STATUS",
            "没有核实到本人当前已提交的交付物。仅有承诺、本地标记或待重交的任务不能取包。",
        ));
    }
    // The event anchors a concrete submission, not the first/last mention of a task.
    let [event] = array(task, "delivery_events") else {
        return Err(issue(
            "E_OWNER_DELIVERY_EVENT",
            "提交记录缺失或不唯一，无法确定应取哪一次交付。",
        ));
    };
    let chat = s(event, "conversation_id");
    let event_id = s(event, "message_id");
    // The PowerShell producer preserves a null outer path when serializing the
    // status key. Keep it distinct from an explicitly empty string.
    let origins = submitted_origins(task, chat, event_id, task["submission_kind"] == "demo_screenshots")?;
    let anchor = origins.last().ok_or_else(unavailable)?;
    let path = &anchor["nested_path"];
    if !path.is_null() && path.as_str() != Some("") {
        return Err(unavailable());
    }
    let expected_key = sha(json!([scope.account, chat, event_id, path, "submitted"])
        .to_string()
        .as_bytes());
    let binding = &scope.projects[project];
    if event["status"] != "submitted"
        || event_id.is_empty()
        || !binding.chats.contains(chat)
        || task["status_key"] != expected_key
        || s(event, "at").is_empty()
        || task["submitted_at"] != event["at"]
        || [chat, &scope.account]
            .iter()
            .any(|v| v.starts_with(['-', '–', '—', '―']) || v.chars().any(char::is_control))
    {
        return Err(unavailable());
    }
    let target = db
        .conversation(&scope.account, chat)
        .map_err(|_| changed())?;
    let demo = task["submission_kind"] == "demo_screenshots";
    let since = conversation::start_ms(db, &binding.since)?;
    let now = now_ms();
    let mut seen = BTreeSet::new();
    let mut messages = Vec::new();
    let mut first = None;
    let mut previous = since;
    for row in origins {
        let id = s(row, "message_id");
        let stamp = row["outer_timestamp_ms"].as_i64().ok_or_else(unavailable)?;
        let start = *first.get_or_insert(stamp);
        let group = target.kind == ConversationKind::Group;
        if !seen.insert(id)
            || row["account"] != scope.account
            || row["conversation_id"] != chat
            || row["direction"] != "outgoing"
            || row["outer_direction"] != "outgoing"
            || row["outer_sender_id"] != scope.account
            || row["timestamp_ms"] != stamp
            || stamp < previous
            || stamp > now
            || stamp - start > 180_000
            || row["message_kind"] == "image" && stamp - start > 60_000
            || !s(row, "nested_path").is_empty()
            || !s(row, "forward_id").is_empty()
            || demo && !group
            || s(row, "kind") != if group { "group" } else { "direct" }
        {
            return Err(unavailable());
        }
        previous = stamp;
        let msg = db
            .message(&scope.account, chat, id)
            .map_err(|_| missing())?;
        if msg.account_id != scope.account
            || msg.conversation_id != chat
            || msg.id != id
            || msg.timestamp_ms != Some(stamp)
            || msg.direction != Direction::Outgoing
            || msg.sender_id.as_deref() != Some(&scope.account)
            || s(row, "source") != s(row, "excerpt")
        {
            return Err(unavailable());
        }
        match (s(row, "message_kind"), &msg.kind) {
            ("text", MessageKind::Text)
                if demo
                    && msg.media.is_empty()
                    && !s(row, "source").trim().is_empty()
                    && msg.text.as_deref() == Some(s(row, "source")) =>
            {
                if row["evidence_role"] == "demo_mention"
                    && !s(row, "source").trim_start().starts_with(['@', '＠'])
                {
                    return Err(unavailable());
                }
            }
            ("image", MessageKind::Image) if s(row, "source").is_empty() => {
                let [image] = msg.media.as_slice() else {
                    return Err(missing());
                };
                if !matches!(
                    image.quality,
                    MediaQuality::Original | MediaQuality::Unverified
                ) || image.unavailable_reason.is_some()
                {
                    return Err(missing());
                }
            }
            ("file", MessageKind::Other) if !demo => {
                let card = attachment::card(&msg).ok_or_else(unavailable)?;
                if card.size > LIMIT {
                    return Err(oversized());
                }
                if card.name != s(row, "attachment_name")
                    || card.name != s(row, "source")
                    || card.size == 0
                    || card.md5.len() != 32
                    || !card.md5.bytes().all(|b| b.is_ascii_hexdigit())
                    || attachment::extension(&card.name).is_err()
                {
                    return Err(issue(
                        "E_OWNER_DELIVERY_FILE",
                        "该文件缺少可核对的原件信息，或不属于支持的文档类型。未返回资料包。",
                    ));
                }
            }
            _ => return Err(unavailable()),
        }
        messages.push(msg);
    }
    let at = clock(db, previous)?;
    if s(event, "at") != format!("{} +08:00", at[..16].replace('T', " ")) {
        return Err(unavailable());
    }
    Ok(Selection {
        task_hash: sha(task.to_string().as_bytes()),
        title: title(task, project).to_owned(),
        messages,
    })
}

fn submitted_origins<'a>(
    task: &'a Value,
    chat: &str,
    anchor: &str,
    demo: bool,
) -> Result<Vec<&'a Value>> {
    let origins = array(task, "origins");
    if !demo {
        let mut matching = origins
            .iter()
            .filter(|row| row["conversation_id"] == chat && row["message_id"] == anchor);
        let row = matching.next().ok_or_else(unavailable)?;
        if matching.next().is_some()
            || !s(row, "evidence_role").is_empty()
            || !matches!(s(row, "message_kind"), "file" | "image")
        {
            return Err(unavailable());
        }
        return Ok(vec![row]);
    }
    // Mirror the producer's sequence: one batch of images, one explanation,
    // and an optional separate @. Never export the request or the promise.
    let mut batch = Vec::new();
    let mut images = 0usize;
    let mut explained = false;
    let mut mentioned = false;
    for row in origins {
        match (s(row, "evidence_role"), s(row, "message_kind")) {
            ("demo_request" | "demo_promise", _) if batch.is_empty() => continue,
            ("demo_image", "image") if !explained => images += 1,
            ("demo_explanation", "text") if images > 0 && !explained => explained = true,
            ("demo_mention", "text") if explained && !mentioned => mentioned = true,
            _ => return Err(unavailable()),
        }
        batch.push(row);
    }
    if !explained
        || batch
            .last()
            .is_none_or(|row| s(row, "message_id") != anchor)
    {
        return Err(unavailable());
    }
    for clue in array(task, "material_clues")
        .iter()
        .filter_map(Value::as_str)
    {
        if let Some((_, part)) = clue.rsplit_once("本人发出的 ")
            && let Some(count) = part.strip_suffix(" 张图片及功能说明。")
            && count.parse::<usize>().ok() != Some(images)
        {
            return Err(missing());
        }
    }
    Ok(batch)
}

fn prepare(
    db: &Store,
    scope: &Access,
    project: &str,
    topic: &str,
    apply: bool,
) -> Result<(Response, DeliveryProof)> {
    let selected = select(db, scope, &Snapshot::load(db)?, project, topic)?;
    if !apply {
        return Err(issue(
            "E_OWNER_PREVIEW",
            "已定位提交记录，尚未核实全部附件。未生成或发送资料包，需要写入时在本机指定 --apply。",
        ));
    }
    let stem = format!(
        "owner-delivery-{:016x}",
        getrandom::u64().map_err(|_| invalid())?
    );
    let export = attachment::selected_export(db, &selected.messages, &stem)?;
    if export.missing_attachments > 0 {
        return Err(missing());
    }
    let dir = db.root.join("exports").join(&stem);
    file_pickup::validate_path(&db.root.join("exports"), true)?;
    file_pickup::validate_path(&dir, true)?;
    let manifest = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(dir.join("messages.json"))
        .map_err(|_| unavailable())?;
    let (manifest_hash, gaps) = verify::manifest(db, &dir, &selected, true)?;
    if export.incomplete_entries != gaps {
        return Err(unavailable());
    }
    let package: Package = run(
        script("package-chat.ps1")
            .arg("-DataDirectory")
            .arg(data_dir(db)?)
            .arg("-Directory")
            .arg(&export.output),
        "交付包校验失败，请在电脑上重新核对材料。",
    )?;
    drop(manifest);
    if package.bytes > LIMIT {
        return Err(oversized());
    }
    let proof = DeliveryProof {
        project: project.to_owned(),
        topic: topic.to_owned(),
        task_hash: selected.task_hash,
        stem,
        manifest_hash,
        package,
    };
    let (path, bytes) = proof.read(db, scope, &Snapshot::load(db)?)?;
    let label = |v: &str| {
        v.chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
            .take(36)
            .collect::<String>()
    };
    let quality = if gaps > 0 {
        "-本机图片-原图质量未确认"
    } else {
        ""
    };
    let name = format!(
        "{}-{}-交付包{quality}.zip",
        label(project),
        label(&selected.title)
    );
    Ok((Response::Prepared { path, bytes, name }, proof))
}

#[cfg(test)]
mod tests;
