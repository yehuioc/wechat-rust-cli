//! Local archive evidence for a human search route. Call `load` on a worker.
use super::{Archive, Origin, china_time, outer_content, render_source_with_guide, same_sender};
use crate::sidebar::archive::{Neighbor, PhraseCount};
use crate::{
    core::{archive_text::structured_text, config::SourceConfig, store::Store},
    domain::{Conversation, ConversationKind, Message, MessageKind},
    source::selection::resolve_servers,
};
use rusqlite::{Connection, OpenFlags, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime},
};

#[derive(Clone, PartialEq)]
pub(in crate::sidebar) struct DocumentRequest {
    pub title: String,
    pub timing: String,
    /// Display order, newest source first, matching the existing original view.
    pub origins: Vec<Origin>,
}

impl DocumentRequest {
    pub fn new(title: &str, timing: &str, origins: &[Origin]) -> Self {
        let mut origins: Vec<_> = origins.iter().rev().cloned().collect();
        // Multiple groups are merged after extraction. Array order need not
        // be chronological, and forwarding an old notice does not update it.
        origins.sort_by_key(|origin| std::cmp::Reverse(origin.saved_time()));
        // Numbering alone doesn't distinguish a repeated notice in two chats.
        let mut labels = HashMap::new();
        for (index, origin) in origins.iter().enumerate() {
            labels
                .entry(origin.menu_label())
                .or_insert_with(Vec::new)
                .push(index);
        }
        for indices in labels.values().filter(|indices| indices.len() > 1) {
            for &index in indices {
                let origin = &mut origins[index];
                if let Some((account, chat, id)) = origin.key() {
                    origin.choice_hint = format!(" · {account}/{chat} · {id}");
                }
            }
        }
        Self {
            title: title.into(),
            timing: timing.into(),
            origins,
        }
    }
}

#[derive(Clone, Serialize)]
pub(in crate::sidebar) struct ContextLine {
    pub message_id: String,
    pub timestamp_ms: Option<i64>,
    pub sender_id: Option<String>,
    pub sender_name: String,
    pub message_kind: String,
    pub text: String,
    pub archive_offset: i32,
}

#[derive(Clone, Serialize)]
pub(in crate::sidebar) struct SearchAnchor {
    pub message_id: String,
    pub timestamp_ms: Option<i64>,
    pub sender_id: Option<String>,
    pub sender_name: String,
    pub message_kind: String,
    pub text: String,
    #[serde(rename = "search_text")]
    pub query: String,
    pub unique_match_count: usize,
    pub exact_match_count: usize,
    pub folded_match_count: usize,
    pub record_offset_to_source: i32,
}

#[derive(Clone)]
pub(in crate::sidebar) struct SourceGuide {
    pub source_number: usize,
    pub text: String,
    pub anchor: Option<SearchAnchor>,
    pub problem: Option<String>,
    // Only a database ID. Not a Qt msg_id, MessageUniqueId or UIA runtime ID.
    pub(super) database_server_id: Option<String>,
    verified_time: Option<(i64, i64)>,
    pending: bool,
    pub snapshot: bool,
    pub submission: bool,
    pub(super) image_bound: bool,
    payload: Option<Value>,
}

impl SourceGuide {
    pub fn navigation_payload(&self) -> Option<&Value> {
        self.payload.as_ref()
    }

    pub fn file_metadata(&self) -> Option<&Value> {
        self.navigation_payload()?.get("attachment")
    }
}

#[derive(Clone)]
pub(in crate::sidebar) struct Document {
    pub text: String,
    pub sources: Vec<SourceGuide>,
}

impl Document {
    /// Rank only locally verified statements. Never use a task deadline or
    /// forwarding time to decide which requirement is the newer one.
    pub(in crate::sidebar) fn latest(&self) -> Result<usize, &'static str> {
        let eligible = self.sources.iter().enumerate().filter_map(|(i, source)| {
            let (start, end) = source.verified_time?;
            Some((!source.pending, start, end, i))
        });
        let Some((priority, start, _, index)) = eligible.clone().max() else {
            if self
                .sources
                .iter()
                .any(|s| s.submission && s.payload.is_some())
            {
                return Err("可核对本人提交说明，但不能据此确定交付要求，请逐条查看。");
            }
            if self.sources.iter().any(|s| s.file_metadata().is_some()) {
                return Err("可核对文件消息，文件名不能代替交付要求，请逐条查看。");
            }
            return Err("没有时间和身份均可核对的原话，请逐条查看保存的依据。");
        };
        if eligible
            .filter(|(other, _, end, _)| *other == priority && *end >= start)
            .count()
            > 1
        {
            return Err("多条来源的原始时间相同或精度不足，无法判定先后，请逐条核对。");
        }
        Ok(index)
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Fact {
    length: u64,
    modified: SystemTime,
}
#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    database: Fact,
    wal: Option<Fact>,
}
impl Stamp {
    fn read(root: &Path) -> Result<Self, String> {
        let path = root
            .join("wechat.sqlite3")
            .canonicalize()
            .map_err(|_| "无法核对归档版本".to_owned())?;
        let fact = |path: &Path| -> std::io::Result<Fact> {
            let m = fs::metadata(path)?;
            Ok(Fact {
                length: m.len(),
                modified: m.modified()?,
            })
        };
        let database = fact(&path).map_err(|_| "无法核对归档版本".to_owned())?;
        let wal = match fact(&path.with_file_name("wechat.sqlite3-wal")) {
            Ok(fact) => Some(fact),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Err("无法核对归档增量版本".into()),
        };
        Ok(Self {
            path,
            database,
            wal,
        })
    }
}

struct CountCache {
    counts: HashMap<String, PhraseCount>,
}
struct CacheEntry {
    stamp: Stamp,
    account: String,
    chat: String,
    data: Arc<Mutex<CountCache>>,
}
static CACHE: OnceLock<Mutex<VecDeque<CacheEntry>>> = OnceLock::new();

fn counted(
    archive: &Archive,
    root: &Path,
    stamp: &Stamp,
    account: &str,
    chat: &str,
    phrases: &BTreeSet<String>,
) -> Result<HashMap<String, PhraseCount>, String> {
    let entry = {
        let mut cache = CACHE
            .get_or_init(|| Mutex::new(VecDeque::new()))
            .lock()
            .map_err(|_| "短句缓存暂不可用")?;
        if let Some(index) = cache.iter().position(|entry| {
            entry.stamp == *stamp && entry.account == account && entry.chat == chat
        }) {
            let entry = cache.remove(index).unwrap();
            let data = entry.data.clone();
            cache.push_back(entry);
            data
        } else {
            let data = Arc::new(Mutex::new(CountCache {
                counts: HashMap::new(),
            }));
            cache.push_back(CacheEntry {
                stamp: stamp.clone(),
                account: account.into(),
                chat: chat.into(),
                data: data.clone(),
            });
            while cache.len() > 8 {
                cache.pop_front();
            }
            data
        }
    };
    // Concurrent requests for the same conversation/version share a single scan.
    let mut cache = entry.lock().map_err(|_| "短句缓存暂不可用")?;
    let missing: Vec<_> = phrases
        .iter()
        .filter(|phrase| !cache.counts.contains_key(*phrase))
        .cloned()
        .collect();
    if !missing.is_empty() {
        let counts = archive
            .phrase_counts(account, chat, &missing)
            .map_err(|error| {
                if error.code == "E_ANCHOR_BUDGET" {
                    "本轮未完成整会话短句核对，不能认定唯一".to_owned()
                } else {
                    "整会话短句核对失败，不能认定唯一".to_owned()
                }
            })?;
        if Stamp::read(root)? != *stamp {
            return Err("归档在核对期间更新，请重新读取；本轮不认定唯一".into());
        }
        if cache.counts.len() + missing.len() > 2048 {
            cache.counts.clear();
        }
        cache.counts.extend(missing.into_iter().zip(counts));
    }
    Ok(phrases
        .iter()
        .filter_map(|phrase| {
            cache
                .counts
                .get(phrase)
                .map(|count| (phrase.clone(), *count))
        })
        .collect())
}

fn fragments(text: &str) -> Vec<String> {
    let mut runs = Vec::<String>::new();
    let mut run = String::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_alphanumeric() {
            run.push(c);
        } else if !run.is_empty() {
            runs.push(std::mem::take(&mut run));
        }
    }
    runs.retain(|run| {
        run.chars().count() >= 8
            && (run
                .chars()
                .filter(|c| ('\u{3400}'..='\u{9fff}').contains(c))
                .count()
                >= 4
                || run.chars().filter(char::is_ascii_alphabetic).count() >= 8)
    });
    runs.sort_by_key(|run| std::cmp::Reverse(run.chars().count()));
    let mut result = Vec::new();
    for run in runs.iter().take(3) {
        for length in [12, 20, 32] {
            let phrase: String = run.chars().take(length).collect();
            if !result.contains(&phrase) {
                result.push(phrase);
            }
        }
    }
    result
}

fn visible(message: &Message) -> (String, String) {
    if let Some(card) = structured_text(message) {
        let kind = if card.kind == "合并转发" {
            "forward"
        } else {
            "quote"
        };
        // Neighbors and native search describe the outer card. The selected
        // record's own inner text is resolved separately by its archive path.
        return (kind.into(), card.title.unwrap_or_else(|| card.kind.into()));
    }
    if message.kind == MessageKind::Other
        && let Some(title) = message.text.as_deref().and_then(super::record::file_title)
    {
        return ("file".into(), title);
    }
    if message.kind == MessageKind::Image {
        return ("image".into(), "[图片]".into());
    }
    let text = message
        .text
        .as_deref()
        .filter(|text| !text.trim_start().starts_with('<'))
        .unwrap_or("[该消息没有可读正文]");
    (
        if message.kind == MessageKind::Text {
            "text"
        } else {
            "other"
        }
        .into(),
        text.into(),
    )
}

fn context(neighbor: &Neighbor) -> ContextLine {
    let (message_kind, text) = visible(&neighbor.message);
    ContextLine {
        message_id: neighbor.message.id.clone(),
        timestamp_ms: neighbor.message.timestamp_ms,
        sender_id: neighbor.message.sender_id.clone(),
        sender_name: neighbor
            .message
            .sender_name
            .clone()
            .unwrap_or_else(|| "发送人未知".into()),
        message_kind,
        text: text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(100)
            .collect(),
        archive_offset: neighbor.offset,
    }
}

struct Candidate {
    message: Message,
    offset: i32,
    phrases: Vec<String>,
}
struct Work {
    origin: Origin,
    message: Result<Message, &'static str>,
    body: Result<super::Body, &'static str>,
    conversation: Option<(Conversation, usize)>,
    neighbors: Vec<Neighbor>,
    candidates: Vec<Candidate>,
    problem: Option<String>,
}

/// Resolve the selected outer archive row, never its inner record or a search
/// anchor. Check the inverse with the exporter's account-bound resolver. Only
/// the local cache is opened, never db_storage or a key provider.
pub(super) fn indexed_server_id(
    config: &SourceConfig,
    message: &Message,
) -> Result<Option<String>, &'static str> {
    let SourceConfig::Database(settings) = config else {
        if message.id.starts_with("db:") {
            return Err("当前来源已切换，无法核对原数据库消息编号。");
        }
        return Ok(None);
    };
    const UNAVAILABLE: &str = "本地来源索引不可读或版本不兼容，无法确认当前外层消息编号。";
    const CONFLICT: &str = "来源索引与所选外层消息不一致，已停止定位。";
    const MISSING: &str = "来源索引中没有当前有效的外层消息编号，未沿用历史编号。";
    if settings.expected_account_id != message.account_id || config.validate().is_err() {
        return Err("当前来源账号或配置与日程来源不符，未切换账号。");
    }
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .map_err(|_| UNAVAILABLE)?;
    let cache = settings
        .cache_root
        .canonicalize()
        .map_err(|_| UNAVAILABLE)?;
    if cache == project || !cache.starts_with(&project) {
        return Err(UNAVAILABLE);
    }
    let file = cache
        .join("source-index.sqlite")
        .canonicalize()
        .map_err(|_| UNAVAILABLE)?;
    if file.parent() != Some(&cache) {
        return Err(UNAVAILABLE);
    }
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| UNAVAILABLE)?;
    db.busy_timeout(Duration::from_millis(350))
        .map_err(|_| UNAVAILABLE)?;
    let version = || {
        db.pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0))
            .map_err(|_| UNAVAILABLE)
    };
    let before = version()?;
    // A nonzero current ID is only a candidate. The shared resolver checks
    // account/root binding, canonical decimal form and every shard's aliases.
    let (first, last): (Option<String>, Option<String>) = db
        .query_row(
            "SELECT min(current_server),max(current_server) FROM records
         WHERE talker=?1 AND mid=?2 AND current_server<>'0'",
            params![message.conversation_id, message.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| UNAVAILABLE)?;
    if first != last {
        return Err(CONFLICT);
    }
    let server = first.ok_or(MISSING)?;
    let ids = resolve_servers(
        &cache,
        &settings.db_storage_root,
        &message.account_id,
        &message.conversation_id,
        std::slice::from_ref(&server),
    )
    .map_err(|_| CONFLICT)?;
    if ids.len() != 1 || !ids.contains(&message.id) {
        return Err(CONFLICT);
    }
    // Only inspect the bound source rows. A removed or changed copy must not
    // authorize an action using an older archive body or historical alias.
    let mut query = db
        .prepare("SELECT json FROM records WHERE talker=?1 AND mid=?2")
        .map_err(|_| UNAVAILABLE)?;
    let mut rows = query
        .query(params![message.conversation_id, message.id])
        .map_err(|_| UNAVAILABLE)?;
    let mut present = false;
    while let Some(row) = rows.next().map_err(|_| UNAVAILABLE)? {
        let raw: String = row.get(0).map_err(|_| CONFLICT)?;
        let current: Message = serde_json::from_str(&raw).map_err(|_| CONFLICT)?;
        if !super::same_record(&current, message) {
            return Err(CONFLICT);
        }
        present = true;
    }
    if !present || before != version()? {
        return Err(CONFLICT);
    }
    Ok(Some(server))
}

pub(super) fn load(
    root: &Path,
    request: DocumentRequest,
    mut review: Option<&mut super::files::Review>,
) -> Document {
    // A one-time snapshot has no archive binding. It must also work
    // without a local store, without consulting unrelated material.
    let snapshots_only = request.origins.iter().all(Origin::snapshot);
    let archive = (!snapshots_only)
        .then(|| Archive::open(root).ok())
        .flatten();
    let stamp = archive
        .as_ref()
        .ok_or_else(String::new)
        .and_then(|_| Stamp::read(root));
    let config = archive.as_ref().and_then(|_| {
        Store::open_read_only(root, Duration::from_millis(350))
            .and_then(|store| store.source_config())
            .ok()
    });
    let mut groups = HashMap::<(String, String), BTreeSet<String>>::new();
    let mut works = Vec::new();
    for origin in &request.origins {
        let message = origin.archived(archive.as_ref());
        let mut work = Work {
            origin: origin.clone(),
            body: message
                .as_ref()
                .map_err(|reason| *reason)
                .and_then(|row| origin.body(row)),
            message,
            conversation: None,
            neighbors: vec![],
            candidates: vec![],
            problem: None,
        };
        if let (Some(archive), Ok(message)) = (archive.as_ref(), work.message.as_ref()) {
            if let Err(reason) = work.body {
                work.problem = Some(reason.into());
                works.push(work);
                continue;
            }
            work.conversation = archive
                .conversation(&message.account_id, &message.conversation_id)
                .ok();
            // A selected export does not grant access to neighboring
            // statements. Only check the requested archive identity.
            if origin.selection_mode.is_some() || origin.image() {
                works.push(work);
                continue;
            }
            match archive.neighbors(&message.account_id, &message.conversation_id, &message.id) {
                Ok(neighbors) => work.neighbors = neighbors,
                Err(_) => work.problem = Some("附近归档读取失败，未使用其他消息代替".into()),
            }
            let mut nearby: Vec<_> = work
                .neighbors
                .iter()
                .map(|neighbor| (neighbor.offset, &neighbor.message))
                .collect();
            nearby.push((0, message));
            nearby.sort_by_key(|(offset, _)| (offset.abs(), *offset > 0));
            let mut before = 0;
            let mut after = 0;
            for (offset, candidate) in nearby {
                if candidate.kind != MessageKind::Text {
                    continue;
                }
                let phrases = candidate.text.as_deref().map(fragments).unwrap_or_default();
                if phrases.is_empty() || offset < 0 && before >= 3 || offset > 0 && after >= 3 {
                    continue;
                }
                if offset < 0 {
                    before += 1;
                } else if offset > 0 {
                    after += 1;
                }
                groups
                    .entry((message.account_id.clone(), message.conversation_id.clone()))
                    .or_default()
                    .extend(phrases.iter().cloned());
                work.candidates.push(Candidate {
                    message: candidate.clone(),
                    offset,
                    phrases,
                });
            }
        } else {
            work.problem = work.message.as_ref().err().map(|reason| (*reason).into());
        }
        works.push(work);
    }
    let mut all_counts = HashMap::new();
    for ((account, chat), phrases) in groups {
        let result = match (&archive, &stamp) {
            (Some(archive), Ok(stamp)) => counted(archive, root, stamp, &account, &chat, &phrases),
            _ => Err("无法核对归档版本，未认定短句唯一性".into()),
        };
        all_counts.insert((account, chat), result);
    }
    let stable = stamp
        .as_ref()
        .ok()
        .is_some_and(|stamp| Stamp::read(root).as_ref().ok() == Some(stamp));
    let heading = format!("{}\n{}\n", request.title, request.timing);
    let mut text = heading.clone();
    let mut sources = Vec::new();
    for (index, work) in works.into_iter().enumerate() {
        let mut guide = build_guide(
            index + 1,
            &work,
            archive.as_ref(),
            &all_counts,
            stable,
            config.as_ref(),
        );
        let mut section = format!(
            "\n来源 {}/{} · {} · {}\n",
            guide.source_number,
            request.origins.len(),
            work.origin.label(),
            work.origin.group.as_deref().unwrap_or("来源会话未知")
        );
        let attachment = if let Some(review) = review.as_deref_mut()
            && review.only.is_none_or(|selected| selected == index)
            && guide.file_metadata().is_some()
        {
            let checked = review.check(root, &work.origin, &guide);
            if let Some(payload) = guide.payload.as_mut() {
                payload["attachment_bytes_verified"] = Value::Bool(checked.is_ok());
            }
            Some(checked)
        } else {
            None
        };
        let help = guide_text(&guide, &work, attachment);
        render_source_with_guide(
            &mut section,
            &work.origin,
            work.message.as_ref().ok(),
            work.body.as_ref().map_err(|reason| *reason),
            archive.as_ref(),
            Some(&help),
        );
        text.push_str(&section);
        let boundary = if guide.snapshot { "" } else { BOUNDARY };
        guide.text = format!("{heading}{section}{boundary}");
        sources.push(guide);
    }
    if !snapshots_only {
        text.push_str(BOUNDARY);
    }
    let mut doc = Document { text, sources };
    if doc.sources.len() > 1 && !snapshots_only {
        let note = match doc.latest() {
            Ok(index) => format!(
                "可先核对来源 {}。按原始发言时间比较，待确认提议单列，提交表述和文件名不代表最新要求。\n",
                index + 1
            ),
            Err(reason) => format!("{reason}\n"),
        };
        doc.text.insert_str(heading.len(), &note);
    }
    doc
}

const BOUNDARY: &str = "\n核对说明：短句和命中数仅代表本机已归档的可读消息，不能证明微信客户端中唯一。归档步数不是按键次数或可见气泡数。消息标识和明细路径只用于本机核对，不是微信可输入的 ID；客户端若不显示这些信息，仍需核对其他可见差异，不能自动认定匹配。\n";

fn build_guide(
    number: usize,
    work: &Work,
    archive: Option<&Archive>,
    counts: &HashMap<(String, String), Result<HashMap<String, PhraseCount>, String>>,
    stable: bool,
    config: Option<&SourceConfig>,
) -> SourceGuide {
    let mut guide = SourceGuide {
        source_number: number,
        text: String::new(),
        anchor: None,
        problem: work.problem.clone(),
        database_server_id: None,
        verified_time: None,
        pending: matches!(work.origin.action.as_deref(), Some("review" | "propose")),
        snapshot: work.origin.snapshot(),
        image_bound: false,
        submission: work.origin.statement() == Some(super::Statement::Submission),
        payload: None,
    };
    let Ok(message) = &work.message else {
        return guide;
    };
    if work.origin.selection_mode.is_some() {
        guide.problem = Some("仅核对选取的消息，未读取其他聊天作为搜索线索。".into());
    }
    if guide.problem.is_none() {
        if !stable {
            guide.problem = Some("归档在核对期间更新或版本不可读，本轮不认定唯一".into());
        } else if let Some(Ok(counts)) =
            counts.get(&(message.account_id.clone(), message.conversation_id.clone()))
        {
            'candidate: for candidate in &work.candidates {
                for phrase in &candidate.phrases {
                    if let Some(count) = counts
                        .get(phrase)
                        .filter(|count| count.exact == 1 && count.folded == 1)
                    {
                        let (kind, text) = visible(&candidate.message);
                        guide.anchor = Some(SearchAnchor {
                            message_id: candidate.message.id.clone(),
                            timestamp_ms: candidate.message.timestamp_ms,
                            sender_id: candidate.message.sender_id.clone(),
                            sender_name: candidate
                                .message
                                .sender_name
                                .clone()
                                .unwrap_or_else(|| "发送人未知".into()),
                            message_kind: kind,
                            text,
                            query: phrase.clone(),
                            unique_match_count: 1,
                            exact_match_count: count.exact,
                            folded_match_count: count.folded,
                            record_offset_to_source: -candidate.offset,
                        });
                        break 'candidate;
                    }
                }
            }
            if guide.anchor.is_none() {
                guide.problem =
                    Some("当前来源及前后20条归档中，未找到经整会话核对唯一的普通文本短句".into());
            }
        } else {
            guide.problem = Some(
                counts
                    .get(&(message.account_id.clone(), message.conversation_id.clone()))
                    .and_then(|result| result.as_ref().err())
                    .cloned()
                    .unwrap_or_else(|| "附近没有可用于搜索的普通文本短句".into()),
            );
        }
    }
    let body = match work.body.as_ref().map_err(|reason| *reason) {
        Ok(body) => body,
        Err(reason) => {
            guide.problem = Some(reason.into());
            return guide;
        }
    };
    let (Some((conversation, name_count)), Some(archive), Some(config)) =
        (&work.conversation, archive, config)
    else {
        guide.problem = Some("无法读取本地来源配置或会话身份。".into());
        return guide;
    };
    if !matches!(
        (work.origin.kind.as_deref(), &conversation.kind),
        (None | Some(""), _)
            | (Some("group"), ConversationKind::Group)
            | (Some("direct" | "friend"), ConversationKind::Friend)
    ) {
        guide.problem = Some("保存的会话类型与归档不一致，未按名称跳转。".into());
        return guide;
    }
    if !stable {
        guide.problem = Some("归档在核对期间更新或版本不可读，请重新打开原文核对。".into());
        return guide;
    }
    if !conversation.identity_verified || *name_count == 0 {
        guide.problem = Some("来源会话身份无法核实。".into());
        return guide;
    }
    match indexed_server_id(config, message) {
        Ok(id) => guide.database_server_id = id,
        Err(reason) => {
            guide.problem = Some(reason.into());
            return guide;
        }
    }
    if body.kind == "image" {
        guide.image_bound = work.origin.outer_timestamp_ms.is_some()
            && work
                .origin
                .outer_sender_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            && matches!(
                (
                    work.origin.outer_direction.as_deref(),
                    message.sender_id.as_deref() == Some(message.account_id.as_str())
                ),
                (Some("outgoing"), true) | (Some("incoming"), false)
            );
        guide.problem = Some(
            if guide.image_bound {
                "可按消息编号核对本机图片，微信气泡和高亮未核实。"
            } else {
                "缺少可核对的图片发送人、收发方向或发送时间，未显示图片。"
            }
            .into(),
        );
        // No native image-row proof, even for a unique timestamp.
        return guide;
    }
    // A file title is not an identity. Require both the selected reference
    // and the exact, current indexed XML, including its own attachment fields.
    let file = if body.kind == "file" {
        let saved_name = if work.origin.source_type.as_deref() == Some("file_title") {
            work.origin.source.as_deref()
        } else {
            work.origin.attachment_name.as_deref()
        };
        let sent_by_account = message.sender_id.as_deref() == Some(&message.account_id);
        if guide.database_server_id.is_none()
            || saved_name != Some(body.text.as_str())
            || work.origin.path().is_some()
            || work
                .origin
                .outer_sender_id
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            || !matches!(
                (work.origin.outer_direction.as_deref(), sent_by_account),
                (Some("outgoing"), true) | (Some("incoming"), false)
            )
        {
            guide.problem =
                Some("文件消息缺少可核实的原始编号、附件名或收发身份，不能按同名文件定位。".into());
            return guide;
        }
        let Some(identity) = message
            .text
            .as_deref()
            .and_then(super::record::file_identity)
        else {
            guide.problem =
                Some("原始文件消息的附件名、字节数或摘要缺失或冲突，不能按同名文件定位。".into());
            return guide;
        };
        Some(identity)
    } else {
        None
    };
    let Some(signature) = outer_content(message) else {
        return guide;
    };
    let (match_count, second_count, complete) = match message.timestamp_ms.and_then(|time| {
        archive
            .minute_messages(&message.account_id, &message.conversation_id, time)
            .ok()
    }) {
        Some(minute) => {
            let candidates = minute.messages.iter().filter(|candidate| {
                same_sender(message, candidate) && signature.matches(candidate)
            });
            let second = message.timestamp_ms.map(|t| t.div_euclid(1000));
            let in_second = candidates
                .clone()
                .filter(|m| m.timestamp_ms.map(|t| t.div_euclid(1000)) == second)
                .count();
            let selected = minute
                .messages
                .iter()
                .any(|m| super::same_record(m, message));
            (candidates.count(), in_second, !minute.truncated && selected)
        }
        None => (0, 0, false),
    };
    let saved_words = work
        .origin
        .source
        .as_deref()
        .or(work.origin.excerpt.as_deref())
        .is_some_and(|s| !s.trim().is_empty());
    if complete
        && match_count > 0
        && work.origin.outer_timestamp_ms.is_some()
        && saved_words
        && !guide.submission
        && matches!(body.kind, "text" | "quote" | "quoted" | "forwarded")
    {
        let time = if work.origin.path().is_some() {
            body.time_ms
        } else {
            message.timestamp_ms
        };
        guide.verified_time = time.map(|t| {
            (
                t,
                if body.minute_only {
                    t.saturating_add(59_999)
                } else {
                    t
                },
            )
        });
    }
    if *name_count != 1 {
        guide.problem = Some("当前账号有同名会话，无法按显示名确认微信目标。".into());
        return guide;
    }
    if !complete || match_count == 0 || second_count != 1 {
        guide.problem = Some(
            if complete && second_count > 1 {
                "外层消息存在同秒同文或同标题候选，未用相邻消息代替定位。"
            } else {
                "归档未完整核对当前外层消息及发送人，未操作微信。"
            }
            .into(),
        );
        return guide;
    }
    if work.origin.outer_timestamp_ms.is_none() {
        guide.problem = Some("未保存精确的外层发送时间，仅显示归档供复查。".into());
        return guide;
    }
    let (kind, outer_text) = visible(message);
    let source_query: String = outer_text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim()
        .chars()
        .take(64)
        .collect();
    let search_text = guide
        .anchor
        .as_ref()
        .map(|anchor| anchor.query.clone())
        .unwrap_or(source_query);
    let search_target = if guide
        .anchor
        .as_ref()
        .is_some_and(|anchor| anchor.record_offset_to_source != 0)
    {
        "anchor"
    } else {
        "source"
    };
    let before: Vec<_> = work
        .neighbors
        .iter()
        .filter(|neighbor| (-2..0).contains(&neighbor.offset))
        .map(context)
        .collect();
    let after: Vec<_> = work
        .neighbors
        .iter()
        .filter(|neighbor| (1..=2).contains(&neighbor.offset))
        .map(context)
        .collect();
    let mut payload = json!({"schema_version":1,"archive_verified":true,"client_verified":false,"source_number":number,
        "account_id":message.account_id,"conversation_id":message.conversation_id,"conversation_name":conversation.display_name,
        "conversation_kind":match conversation.kind {ConversationKind::Group=>"group",ConversationKind::Friend=>"direct",_=>"other"},
        "conversation_name_match_count":name_count,"message_id":message.id,"timestamp_ms":message.timestamp_ms,
        "sender_id":message.sender_id,"sender_name":message.sender_name,"message_kind":kind,"text":outer_text,
        "search_text":search_text,"search_target":search_target,
        "query":{"target":search_target,"text":search_text,"archive_unique":guide.anchor.is_some(),"match_count":guide.anchor.as_ref().map(|anchor|anchor.unique_match_count)},
        "archive_match_count":match_count,"archive_second_count":second_count,"archive_match_count_complete":complete,"nested_path":work.origin.path(),
        "outer_direction":message.direction, "source_action":work.origin.action,
        "inner_text":work.origin.path().map(|_| &body.text),
        "inner_sender_name":body.sender, "inner_timestamp_ms":body.time_ms,
        "anchor":guide.anchor,"context_before":before,"context_after":after});
    if let Some(file) = file {
        payload["attachment"] = json!(file);
        payload["attachment_bytes_verified"] = Value::Bool(false);
    }
    guide.payload = Some(payload);
    guide
}

fn guide_text(
    guide: &SourceGuide,
    work: &Work,
    attachment: Option<Result<String, &'static str>>,
) -> String {
    // The source renderer already includes the failure and saved excerpt.
    let Ok(body) = work.body.as_ref() else {
        return String::new();
    };
    if body.kind == "image" {
        return format!(
            "{}\n",
            guide.problem.as_deref().unwrap_or("图片身份未核实。")
        );
    }
    let mut text = String::from("\n微信人工查找与前后核对\n");
    if work.origin.source.is_none() && work.origin.excerpt.as_deref() != Some(&body.text) {
        if work
            .origin
            .excerpt
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            text.push_str("此事项只保存了摘录，已核对相应内容。其余文字以当前本机归档为准。\n");
        } else {
            text.push_str("此事项未保存原话，无法比较生成时的内容与当前归档。\n");
        }
    }
    if let Some(id) = &guide.database_server_id {
        let _ = writeln!(
            text,
            "本地来源索引已双向核对外层 server_id：{id}。微信气泡标识及高亮尚未核实。"
        );
    }
    if let Some(file) = guide.file_metadata() {
        if let Some((chat, _)) = &work.conversation
            && work.origin.group.as_deref() != Some(chat.display_name.as_str())
        {
            let _ = writeln!(text, "按会话标识核对的当前归档名称：{}", chat.display_name);
        }
        let _ = writeln!(
            text,
            "文件消息记录的大小：{} 字节，MD5：{}。已核对原会话中的归档消息。",
            file["size_bytes"],
            file["md5"].as_str().unwrap_or_default()
        );
        match attachment {
            Some(Ok(report)) => text.push_str(&report),
            Some(Err(reason)) => {
                let _ = writeln!(text, "本机原件未核实。{reason}");
            }
            None => text.push_str("未核对附件原件字节。\n"),
        }
        if matches!(work.origin.outer_direction.as_deref(), Some("outgoing")) {
            text.push_str("归档显示本人已发出文件，送达和验收需另行核对。\n");
        }
    }
    if let Some(anchor) = &guide.anchor {
        let _ = writeln!(
            text,
            "可搜索短句：{}\n同会话整份归档：精确命中{}条，去空白和大小写后命中{}条。",
            anchor.query, anchor.exact_match_count, anchor.folded_match_count
        );
        let _ = writeln!(
            text,
            "搜索锚：{} · {}",
            anchor.sender_name,
            anchor
                .timestamp_ms
                .and_then(china_time)
                .unwrap_or_else(|| "时间未知".into())
        );
        if anchor.record_offset_to_source == 0 {
            text.push_str("短句来自当前外层消息，找到后核对发送人、时间及全文。\n");
        } else {
            let _ = writeln!(
                text,
                "先定位这条普通原话，再向{}核对{}条归档记录到达当前来源。",
                if anchor.record_offset_to_source > 0 {
                    "后"
                } else {
                    "前"
                },
                anchor.record_offset_to_source.abs()
            );
        }
        if work.origin.path() == Some("quote") {
            text.push_str("请在外层消息中核对引用，此处未定位被引用人当时发送的气泡。\n");
        } else if work.origin.path().is_some() {
            text.push_str("目标是外层转发卡片；到达卡片后，再核对本来源的内层作者、时间和原文。\n");
        }
        text.push_str("上述唯一性与条数尚未在微信界面验证，不能据此自动认定落点。\n");
    } else {
        let _ = writeln!(
            text,
            "{}。可继续核对下方来源标识与已有原文。",
            guide
                .problem
                .as_deref()
                .unwrap_or("尚无经过核对的搜索锚")
                .trim_end_matches('。')
        );
    }
    if guide.anchor.is_none() && body.kind != "file" {
        if let Some(query) = guide
            .payload
            .as_ref()
            .and_then(|payload| payload["search_text"].as_str())
            .filter(|query| !query.is_empty())
        {
            let _ = writeln!(
                text,
                "当前来源可搜索原话或卡片标题：{query}\n该查询尚无整会话唯一性证据；仍可在已打开的群内历史中核对当前来源，不能选首项即认定匹配。"
            );
        }
    }
    for neighbor in work
        .neighbors
        .iter()
        .filter(|neighbor| neighbor.offset.abs() <= 2)
    {
        let line = context(neighbor);
        let _ = writeln!(
            text,
            "当前来源{}{}条：{} · {} · {}",
            if neighbor.offset < 0 { "前" } else { "后" },
            neighbor.offset.abs(),
            line.sender_name,
            line.timestamp_ms
                .and_then(china_time)
                .unwrap_or_else(|| "时间未知".into()),
            line.text
        );
    }
    if guide.payload.is_none() && work.message.is_ok() && guide.anchor.is_some() {
        let _ = writeln!(
            text,
            "{}",
            guide
                .problem
                .as_deref()
                .unwrap_or("会话身份或导航必需字段尚未读全。")
        );
    }
    text
}
