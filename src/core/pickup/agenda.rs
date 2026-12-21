//! Owner-only commands. The desktop agenda remains the source of truth, including
//! its action overlay. A mobile grant pins the actual account, chats and start
//! date. Changing a project must never silently grant access to another chat.
use super::{Account, Response, load_protected, save_protected};
use crate::{
    core::{
        agenda_state::{Actions, Period, Status, priority},
        config::SourceConfig,
        error, file_pickup,
        store::{Store, key},
    },
    domain::{ConversationKind, Diagnostic, Result, now_ms},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
mod change;
mod conversation;
mod create;
mod draft;
mod export;
mod query;
mod today;
use query::{Intent, Operation};

pub(super) fn attachment_bytes(
    db: &Store, path: &Path, name: &str, wanted: &str,
) -> Result<Vec<u8>> {
    export::attachment_bytes(db, path, name, wanted)
}

const GRANT: &str = "pickup_agenda_grant";
const ENTROPY: &[u8] = b"wechat-owner-agenda-v1";
const MAX_AGE: i64 = 5 * 60 * 1000;
const MAX_DATA: u64 = 32 * 1024 * 1024;

fn issue(code: &str, message: &str) -> Diagnostic {
    error(
        code,
        "owner_agenda",
        message,
        "核对日程、已授权项目和最近一次同步后重试",
    )
}

fn invalid() -> Diagnostic {
    issue(
        "E_OWNER_AGENDA_DATA",
        "无法安全读取日程文件。原数据已保留，请在本机检查最近一次更新。",
    )
}

fn changed() -> Diagnostic {
    issue(
        "E_OWNER_AGENDA_SCOPE",
        "项目、来源或账号已变化，未使用旧授权。请先在本机核对日程范围。",
    )
}

fn stale() -> Diagnostic {
    issue(
        "E_OWNER_TASK_STALE",
        "事项或选择已经变化，未继续操作。请重新查询待办。",
    )
}

fn array<'a>(obj: &'a Value, name: &str) -> &'a [Value] {
    obj[name].as_array().map(Vec::as_slice).unwrap_or_default()
}
fn s<'a>(obj: &'a Value, field: &str) -> &'a str {
    obj[field].as_str().unwrap_or_default()
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn directory(db: &Store) -> Result<PathBuf> {
    let dir = db.root.join("agenda");
    file_pickup::validate_path(&dir, true).map_err(|_| invalid())?;
    let path = fs::canonicalize(&dir).map_err(|_| invalid())?;
    if !path.starts_with(fs::canonicalize(&db.root).map_err(|_| invalid())?) {
        return Err(invalid());
    }
    Ok(path)
}

// Called only with fixed local filenames or an exact validated task ID.
fn read_file(base: &Path, name: &str, max: u64) -> Result<Vec<u8>> {
    let path = base.join(name);
    file_pickup::validate_path(&path, false).map_err(|_| invalid())?;
    let mut result = vec![];
    file_pickup::scoped_file(&path, base)
        .map_err(|_| invalid())?
        .take(max + 1)
        .read_to_end(&mut result)
        .map_err(|_| invalid())?;
    if result.is_empty() || result.len() as u64 > max {
        return Err(invalid());
    }
    Ok(result)
}

fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
        .map_err(|_| invalid())
}
fn load_json(base: &Path, name: &str) -> Result<Value> {
    parse(&read_file(base, name, MAX_DATA)?)
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Binding {
    since: String,
    chats: BTreeSet<String>,
}

fn targets(targets: &[Value], account: &str) -> Result<BTreeSet<String>> {
    let mut chats = BTreeSet::new();
    for src in targets {
        let chat = s(src, "chat");
        if s(src, "account") != account || chat.trim().is_empty() || !chats.insert(chat.to_owned())
        {
            return Err(changed());
        }
    }
    if chats.is_empty() {
        return Err(changed());
    }
    Ok(chats)
}

fn binding(row: &Value, account: &str) -> Result<Binding> {
    if row["enabled"] != true
        || s(row, "since").is_empty()
        || row["account"].as_str().is_some_and(|a| a != account)
    {
        return Err(changed());
    }
    Ok(Binding {
        since: s(row, "since").to_owned(),
        chats: targets(array(row, "targets"), account)?,
    })
}

fn unique<'a>(rows: &'a [Value], field: &str, value: &str) -> Result<&'a Value> {
    let mut matching = rows.iter().filter(|t| s(t, field) == value);
    let row = matching.next().ok_or_else(changed)?;
    if matching.next().is_some() {
        return Err(changed());
    }
    Ok(row)
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Access {
    pub(super) revision: String,
    owner: String,
    account: String,
    projects: BTreeMap<String, Binding>,
    classes: BTreeSet<String>,
    prepare: bool,
    edit: bool,
    #[serde(default)]
    export: bool,
    #[serde(default)]
    chat_query: bool,
    // Older grants allow class dates only. A project query grant cannot add
    // its private chats to class searches or enable raw class excerpts.
    #[serde(default)]
    pub(super) class_query: bool,
    // An existing archive/agenda grant must never become a desktop launch grant.
    #[serde(default)]
    pub(super) sidebar: bool,
}

fn owner(a: &Account) -> String {
    key(&["owner-agenda", &a.ilink_bot_id, &a.ilink_user_id])
}

pub(super) fn save_access(db: &Store, scope: Option<&Access>) -> Result<()> {
    save_protected(db, GRANT, ENTROPY, &scope)
}
pub(super) fn load_access(db: &Store, a: &Account) -> Result<Option<Access>> {
    let scope = load_protected::<Option<Access>>(db, GRANT, ENTROPY)?.flatten();
    Ok(scope.filter(|grant| grant.owner == owner(a)))
}

fn account_id(db: &Store) -> Result<String> {
    match db.source_config()? {
        SourceConfig::Database(settings) if !settings.expected_account_id.is_empty() => {
            Ok(settings.expected_account_id)
        }
        _ => Err(changed()),
    }
}

impl Access {
    pub(super) fn account(&self) -> &str {
        &self.account
    }

    pub(super) fn recheck(&self, db: &Store, target: &DataUse) -> Result<()> {
        if matches!(target, DataUse::None) {
            return Ok(());
        }
        let current = Snapshot::load_for(db, !matches!(target, DataUse::Classes))?;
        match target {
            DataUse::None => {}
            DataUse::Delivery(proof) => proof.recheck(db, self, &current)?,
            DataUse::Project(name) => {
                self.project(db, &current, name)?;
            }
            DataUse::Overview => {
                if self.projects.is_empty() {
                    return Err(changed());
                }
                for project in self.projects.keys() {
                    self.project(db, &current, project)?;
                }
            }
            DataUse::Classes => self.class_scope(db, &current)?,
            DataUse::Daily { projects, classes } => {
                if projects.is_empty() {
                    return Err(changed());
                }
                for name in projects {
                    self.project(db, &current, name)?;
                }
                if *classes {
                    self.class_scope(db, &current)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn grant(
        db: &Store,
        who: &Account,
        projects: Vec<String>,
        classes: bool,
        prepare: bool,
        edit: bool,
    ) -> Result<Self> {
        if who.ilink_bot_id.is_empty()
            || who.ilink_user_id.is_empty()
            || (projects.is_empty() && (!classes || prepare || edit))
        {
            return Err(changed());
        }
        let account = account_id(db)?;
        let base = directory(db)?;
        let mut scopes = BTreeMap::new();
        if !projects.is_empty() {
            let config = load_json(&base, "project-sources.json")?;
            for name in projects {
                if name.trim().is_empty() || scopes.contains_key(&name) {
                    return Err(changed());
                }
                let row = unique(array(&config, "projects"), "name", &name)?;
                scopes.insert(name, binding(row, &account)?);
            }
        }
        let groups = if classes {
            let file = load_json(&base, "subscriptions.json")?;
            targets(file.as_array().ok_or_else(changed)?, &account)?
        } else {
            BTreeSet::new()
        };
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| invalid())?;
        let scope = Self {
            revision: sha(&nonce),
            owner: owner(who),
            account,
            projects: scopes,
            classes: groups,
            prepare,
            edit,
            export: false,
            chat_query: false,
            class_query: false,
            sidebar: false,
        };
        let snapshot = Snapshot::load_for(db, !scope.projects.is_empty())?;
        for name in scope.projects.keys() {
            scope.project(db, &snapshot, name)?;
        }
        if classes {
            scope.class_scope(db, &snapshot)?;
        }
        Ok(scope)
    }

    pub(super) fn with_chat(mut self, query: bool, export: bool) -> Result<Self> {
        if (query || export) && self.projects.is_empty() {
            return Err(changed());
        }
        self.export = export;
        self.chat_query = query;
        Ok(self)
    }

    pub(super) fn with_class_query(mut self, enabled: bool) -> Result<Self> {
        if enabled && self.classes.is_empty() {
            return Err(changed());
        }
        self.class_query = enabled;
        Ok(self)
    }

    pub(super) fn with_sidebar(mut self, allowed: bool) -> Self {
        self.sidebar = allowed;
        self
    }

    pub(super) fn permits_sidebar(&self, db: &Store) -> bool {
        self.sidebar && account_id(db).is_ok_and(|id| id == self.account)
    }

    pub(super) fn description(&self) -> Value {
        json!({"projects":self.projects.keys().collect::<Vec<_>>(),"class_chats":self.classes.len(),"class_query":self.class_query,
          "prepare":self.prepare,"edit":self.edit,"chat_query":self.chat_query,"export":self.export,"sidebar":self.sidebar})
    }

    fn check_roster(&self, db: &Store, ids: &BTreeSet<String>, groups_only: bool) -> Result<()> {
        if account_id(db)? != self.account {
            return Err(changed());
        }
        let roster = db.conversations(None)?;
        for id in ids {
            let chat = roster
                .iter()
                .find(|c| c.account_id == self.account && &c.id == id)
                .ok_or_else(changed)?;
            if !chat.identity_verified
                || !(chat.kind == ConversationKind::Group
                    || (!groups_only && chat.kind == ConversationKind::Friend))
            {
                return Err(changed());
            }
        }
        Ok(())
    }

    fn project<'a>(&self, db: &Store, doc: &'a Snapshot, name: &str) -> Result<&'a Value> {
        let allowed = self.projects.get(name).ok_or_else(changed)?;
        let config = load_json(&doc.dir, "project-sources.json")?;
        let binding_now = binding(
            unique(array(&config, "projects"), "name", name)?,
            &self.account,
        )?;
        let snap = unique(array(&doc.all, "project_snapshots"), "project", name)?;
        if &binding_now != allowed || &binding(snap, &self.account)? != allowed
            || s(snap, "refresh_state") == "paused" {
            return Err(changed());
        }
        self.check_roster(db, &allowed.chats, false)?;
        for task in doc.tasks(name) {
            if s(task,"source_kind") == "selected" { continue; }
            if s(task, "account") != self.account
                || !valid_id(s(task, "id"))
                || array(task, "origins").is_empty()
                || !self.in_scope(task, &allowed.chats)
            {
                return Err(changed());
            }
        }
        Ok(snap)
    }

    fn in_scope(&self, task: &Value, ids: &BTreeSet<String>) -> bool {
        array(task, "origins")
            .iter()
            .chain(array(task, "work_notes"))
            .all(|x| {
                s(x, "account") == self.account
                    && ids.contains(s(x, "conversation_id"))
                    && !s(x, "message_id").trim().is_empty()
            })
    }

    // A desktop selection is not automatically shared with the phone. Only a
    // task just created by this grant can be read back through that channel.
    fn selected_key(&self, task: &Value) -> Result<String> {
        let project = s(task, "project");
        let binding = self.projects.get(project).ok_or_else(changed)?;
        let origins = array(task, "origins");
        if !self.edit || !self.chat_query || s(task,"account") != self.account
            || s(task,"source_kind") != "selected"
            || !valid_id(s(task,"id")) || !valid_id(s(task,"material_id"))
            || s(task,"selection_mode") != "message_ids"
            || origins.len() != 1 || !self.in_scope(task,&binding.chats)
            || !array(task,"work_notes").is_empty()
            || s(&origins[0],"conversation_id") != s(task,"conversation_id")
            || s(&origins[0],"message_id") != s(task,"message_id")
        {
            return Err(changed());
        }
        let evidence = serde_json::to_string(origins).map_err(|_| invalid())?;
        Ok(format!("pickup_created_{}",key(&[&self.owner,&self.revision,&self.account,project,
            s(task,"id"),s(task,"material_id"),s(task,"title"),&evidence])))
    }

    fn allow_created(&self, db: &Store, task: &Value) -> Result<()> {
        let id = self.selected_key(task)?;
        let current = Snapshot::load(db)?;
        self.project(db,&current,s(task,"project"))?;
        let row = unique(array(&current.all,"project_tasks"),"id",s(task,"id"))?;
        if self.selected_key(row)? != id { return Err(changed()); }
        db.set_state(&id,"1")
    }

    fn visible_task(&self, db: &Store, task: &Value) -> bool {
        s(task, "source_kind") != "selected"
            || self.selected_key(task).ok().is_some_and(|k| {
                db.state(&k).ok().flatten().as_deref() == Some("1")
            })
    }

    fn class_scope(&self, db: &Store, doc: &Snapshot) -> Result<()> {
        if self.classes.is_empty() {
            return Err(changed());
        }
        let file = load_json(&doc.dir, "subscriptions.json")?;
        if targets(file.as_array().ok_or_else(changed)?, &self.account)? != self.classes {
            return Err(changed());
        }
        self.check_roster(db, &self.classes, true)
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

struct Snapshot {
    dir: PathBuf,
    all: Value,
    actions: Actions,
    agenda_hash: String,
    actions_hash: String,
    today: String,
    tomorrow: String,
    soon: String,
    now: String,
}

impl Snapshot {
    fn load(db: &Store) -> Result<Self> {
        Self::load_for(db, true)
    }
    fn load_for(db: &Store, projects: bool) -> Result<Self> {
        let dir = directory(db)?;
        let bytes = read_file(&dir, "agenda.json", MAX_DATA)?;
        let all: Value = parse(&bytes)?;
        if !all.is_object() || projects && !all["project_tasks"].is_null() && !all["project_tasks"].is_array() {
            return Err(invalid());
        }
        let file = "project-task-actions.json";
        let (actions, actions_hash) = if projects && dir.join(file).try_exists().map_err(|_| invalid())? {
            let raw = read_file(&dir, file, MAX_DATA)?;
            (parse(&raw)?, sha(&raw))
        } else {
            (Actions::new(), "none".to_owned())
        };
        let (today, tomorrow, soon, now) = db
            .conn
            .query_row(
                "SELECT date('now','+8 hours'),date('now','+8 hours','+1 day'),
                    date('now','+8 hours','+3 days'),strftime('%H:%M','now','+8 hours')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(|_| invalid())?;
        Ok(Self {
            dir,
            all,
            actions,
            agenda_hash: sha(&bytes),
            actions_hash,
            today,
            tomorrow,
            soon,
            now,
        })
    }
    fn visible(db:&Store, scope:&Access) -> Result<Self> {
        let mut doc = Self::load(db)?;
        let mut shown = BTreeSet::new();
        if let Some(tasks) = doc.all["project_tasks"].as_array_mut() {
            tasks.retain(|t| {
                let allowed = scope.visible_task(db, t);
                if allowed { shown.insert((s(t,"project").to_owned(),s(t,"id").to_owned())); }
                allowed
            });
        }
        if let Some(snaps) = doc.all["project_snapshots"].as_array_mut() {
            for snap in snaps {
                let project = s(snap,"project").to_owned();
                if let Some(changes) = snap.get_mut("changes").and_then(Value::as_array_mut) {
                    changes.retain(|ch| shown.contains(&(project.clone(),s(ch,"task_id").to_owned())));
                }
            }
        }
        Ok(doc)
    }

    fn tasks<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Value> {
        array(&self.all, "project_tasks")
            .iter()
            .filter(move |t| s(t, "project") == name)
    }
    fn status(&self, t: &Value) -> Status {
        Status::resolve(
            s(t, "ownership"),
            s(t, "evidence_status"),
            self.actions.get(s(t, "id")),
            &t["personal"],
        )
    }
    fn planned<'a>(&'a self, t: &Value) -> Option<&'a str> {
        self.actions
            .get(s(t, "id"))
            .and_then(|state| state.planned_date.as_deref())
    }
    fn stamp(&self) -> String {
        key(&[&self.agenda_hash, &self.actions_hash])
    }
    fn actionable<'a>(&'a self, name: &'a str) -> Vec<&'a Value> {
        let mut tasks: Vec<_> = self.tasks(name).filter(|t| self.status(t).open()).collect();
        tasks.sort_by_key(|t| {
            priority(
                self.status(t),
                self.planned(t),
                t["personal"]["date"].as_str().or(t["date"].as_str()),
                &self.today,
            )
        });
        tasks
    }
}

#[derive(Serialize, Deserialize, Default)]
pub(super) struct Cursor {
    project: String,
    options: Vec<String>,
    stamp: String,
    at: i64,
    #[serde(default)]
    awaiting_project: bool,
    // Only the current dispatch can refine the authorization scope. The
    // execution record persists the scope alongside the prepared response.
    #[serde(skip)]
    view_use: Option<DataUse>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) enum DataUse {
    #[default]
    None,
    Project(String),
    Overview,
    Classes,
    Daily { projects: BTreeSet<String>, classes: bool },
    Delivery(export::DeliveryProof),
}

impl Cursor {
    pub(super) fn take_view_use(&mut self) -> Option<DataUse> {
        self.view_use.take()
    }

    pub(super) fn data_use(&self, text: &str, access: Option<&Access>) -> DataUse {
        let Some(scope) = access else {
            return DataUse::None;
        };
        if let Some(view) = query::view(text) {
            return view.requested(scope);
        }
        if conversation::class_request(text) {
            return DataUse::Classes;
        }
        let mut names = scope
            .projects
            .keys()
            .filter(|name| query::project_match(text, name));
        if let Some(name) = names.next() {
            return if names.next().is_some() {
                DataUse::Overview
            } else {
                DataUse::Project(name.clone())
            };
        }
        let Some(intent) = Intent::parse(text, access, &self.project) else {
            return DataUse::None;
        };
        if !intent.project.is_empty() {
            DataUse::Project(intent.project)
        } else {
            DataUse::Overview
        }
    }

    fn set(&mut self, doc: &Snapshot, name: &str, tasks: &[&Value]) {
        self.awaiting_project = false;
        self.project = name.to_owned();
        self.options = tasks.iter().map(|t| s(t, "id").to_owned()).collect();
        self.stamp = doc.stamp();
        self.at = now_ms();
    }

    pub(super) fn answer(
        &mut self,
        db: &Store,
        text: &str,
        access: Option<&Access>,
        apply: bool,
    ) -> Option<Result<Response>> {
        self.view_use = None;
        if let Some(result) = export::delivery(db, access, text, apply) {
            *self = Self::default();
            return Some(result.map(|(reply, proof)| {
                self.view_use = Some(DataUse::Delivery(proof));
                reply
            }));
        }
        if let Some(view) = query::view(text) {
            *self = Self::default();
            return Some(today::answer(db, access, view).map(|(response, used)| {
                self.awaiting_project = matches!(used, DataUse::Daily { .. });
                self.view_use = Some(used);
                response
            }));
        }
        if self.awaiting_project && query::ordinal(text).is_some() {
            return Some(Ok(text_response(
                "这里没有跨项目序号。请先回复项目名，再按该项目的编号选择。".into(),
            )));
        }
        if conversation::class_request(text) {
            *self = Self::default();
            let Some(scope) = access.filter(|s| s.class_query && !s.classes.is_empty()) else {
                return Some(Err(issue(
                    "E_OWNER_CLASS_QUERY_DISABLED",
                    "助手只会在单独授权后查询班群原话。未检索个人聊天或其他文件。",
                )));
            };
            return Some(conversation::class_answer(db, scope, text));
        }
        if export::attachment_request(text) {
            *self = Self::default();
            let Some(scope) = access.filter(|s| s.export) else {
                return Some(Err(issue(
                    "E_OWNER_EXPORT_DISABLED",
                    "当前助手未获准取回微信附件，未查找其他目录。",
                )));
            };
            let mut projects = scope.projects.keys().filter(|p| query::project_match(text, p));
            if let Some(name) = projects.next() && projects.next().is_none()
                && let Some(answer) = export::answer(db, scope, name, text, apply) {
                return Some(answer);
            }
            return Some(Ok(text_response(
                "请写明一个已授权项目、唯一会话全名、日期和文件名，例如「取附件 星辰桥 Example 2026-12-11 | 问题清单」。".into(),
            )));
        }
        if let Some(scope) = access {
            let mut matching = scope
                .projects
                .keys()
                .filter(|p| query::project_match(text, p));
            if let Some(name) = matching.next()
                && matching.next().is_none()
                && let Some(result) = create::answer(db, scope, name, text, apply)
                    .or_else(|| draft::answer(db, scope, name, text))
                    .or_else(|| conversation::answer(db, scope, name, text))
                    .or_else(|| export::answer(db, scope, name, text, apply))
            {
                *self = Self::default();
                return Some(result);
            }
        }
        if conversation::recognizes(text) {
            *self=Self::default();
            return Some(Err(issue(
                "E_OWNER_CHAT_SCOPE",
                "请写明一个已获准查询聊天的项目。未检索其他会话或本机目录。",
            )));
        }
        if text
            .trim_start()
            .trim_start_matches("请")
            .starts_with("导出")
        {
            *self = Self::default();
            return Some(Ok(text_response("请写明已授权的项目、唯一会话全名和日期，例如「导出星辰桥项目 Example 昨天的聊天记录」。".into())));
        }
        let intent = Intent::parse(text, access, &self.project)?;
        let Some(scope) = access.filter(|s| !s.projects.is_empty()) else {
            *self = Self::default();
            return Some(Err(issue(
                "E_OWNER_AGENDA_DISABLED",
                "此助手尚未获准读取项目待办。可在电脑上单独配置项目和班群。",
            )));
        };
        let result = self.execute(db, intent, scope, apply);
        if result.is_err() {
            *self = Self::default();
        }
        Some(result)
    }
}

fn short(value: &str, limit: usize) -> String {
    let mut line: String = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((pos, _)) = line.char_indices().nth(limit) {
        line.truncate(pos);
        line.push('…')
    }
    line
}
fn task_name(t:&Value)->&str {
    let title=s(t,"title");
    title.strip_prefix(s(t,"project"))
        .and_then(|tail|tail.trim_start().strip_prefix('·'))
        .map(str::trim_start)
        .filter(|name|!name.is_empty())
        .unwrap_or(title)
}

// Keep multiple photos distinct in storage. In the phone view, a burst from
// the same sender should not consume every line and hide the actual request.
fn evidence_lines(origins:&[Value]) -> Vec<String> {
    let mut out=Vec::new();
    let mut items=origins.iter().rev().peekable();
    while let Some(row)=items.next() {
        if out.len()==6 {
            out.push(format!("另有 {} 条依据，请在电脑上查看。",items.len()+1));
            break;
        }
        let body=if s(row,"message_kind")=="image" && s(row,"nested_path").is_empty() {
            let mut count=1;
            let same_burst=|other:&&Value|s(other,"message_kind")=="image" && s(other,"nested_path").is_empty()
                && row["outer_timestamp_ms"].as_i64().is_some()
                && other["outer_timestamp_ms"]==row["outer_timestamp_ms"]
                && ["account","conversation_id","outer_sender_id","outer_direction"].iter().all(|&key|!s(row,key).is_empty()&&s(row,key)==s(other,key));
            while items.next_if(same_burst).is_some(){count+=1;}
            format!("图片 × {count}")
        }else{
            let raw=["excerpt","source","attachment_name"].into_iter().map(|key|s(row,key))
                .find(|v|!v.trim().is_empty()).unwrap_or("正文未取得");
            short(raw,100)
        };
        out.push(format!("{} {} {}\n{}",
            s(row,"sent_at").trim_end_matches(" +08:00"), short(s(row,"group"),28),
            short(s(row,"sender"),24),body));
    }
    out
}

fn text_response(text: String) -> Response {
    let mut out = text;
    if let Some((pos, _)) = out.char_indices().nth(1200) {
        out.truncate(pos);
        out.push_str("\n… 内容较长，请查看单项或取底稿。");
    }
    Response::Text(out)
}

impl Cursor {
    fn execute(
        &mut self,
        db: &Store,
        mut req: Intent,
        scope: &Access,
        apply: bool,
    ) -> Result<Response> {
        if req.use_cursor && req.project.is_empty() {
            return Err(stale());
        }
        let doc = Snapshot::visible(db, scope)?;
        match req.operation {
            Operation::Choose | Operation::Ambiguous => {
                *self = Self::default();
                let mut projects = BTreeSet::new();
                let mut lines = vec![
                    if req.operation == Operation::Choose {
                        "已授权项目"
                    } else {
                        "请指定一个项目和一项操作"
                    }
                    .to_owned(),
                ];
                for name in scope.projects.keys() {
                    let Ok(_) = scope.project(db, &doc, name) else {
                        continue;
                    };
                    projects.insert(name.clone());
                    let tasks = doc.actionable(name);
                    let mine = tasks
                        .iter()
                        .filter(|t| doc.status(t) == Status::Mine)
                        .count();
                    lines.push(format!(
                        "{name} · 我的待办 {mine} · 归属待核对 {}",
                        tasks.len() - mine
                    ));
                }
                if projects.is_empty() {
                    return Err(changed());
                }
                if projects.len() < scope.projects.len() {
                    lines.push("部分项目已暂停或来源变化，未列出。".to_owned());
                }
                self.awaiting_project = true;
                self.view_use = Some(DataUse::Daily { projects, classes: false });
                lines.push("回复项目名查看待办，或问「今天的日程」。".to_owned());
                return Ok(text_response(lines.join("\n")));
            }
            _ => {}
        }
        if req.use_cursor
            && (req.project.is_empty()
                || req.project != self.project
                || self.stamp != doc.stamp()
                || !(0..MAX_AGE).contains(&(now_ms() - self.at)))
        {
            return Err(stale());
        }
        let name = &req.project;
        let snap = scope.project(db, &doc, name)?;
        let mut listing = doc.actionable(name);
        let mut lines = vec![doc.head(snap)];
        if req.operation == Operation::Changes {
            *self = Self::default();
            if snap["changes_current"] == true {
                for item in array(snap, "changes") {
                    lines.push(format!(
                        "{} · {}\n{}",
                        s(item, "label"),
                        short(s(item, "title"), 68),
                        short(s(item, "detail"), 100)
                    ));
                }
                if lines.len() == 1 {
                    lines.push("本次取样没有新的变更。".into());
                }
            } else {
                lines.push("本轮没有可核对的变更对照，旧结果不作为新变化。".into());
            }
            return Ok(text_response(lines.join("\n")));
        }
        if let Operation::Filtered(filter) = req.operation {
            listing = doc.tasks(name)
                .filter(|t| doc.status(t) == filter && s(t, "title").contains(&req.subject))
                .collect();
            listing.sort_by_key(|t| std::cmp::Reverse(s(t, "submitted_at")));
            lines.push(format!("{} · {} 项", filter.label(), listing.len()));
            for (i, t) in listing.iter().take(12).enumerate() {
                lines.push(format!("{}. {}", i + 1, doc.brief(t)));
            }
            if listing.len() > 12 {
                lines.push(format!("另有 {} 项，请补充事项名。", listing.len() - 12));
            }
            if !listing.is_empty() {
                lines.push("回复序号看原话和提交依据。".to_owned());
            }
            self.set(&doc, name, &listing[..listing.len().min(12)]);
            return Ok(text_response(lines.join("\n")));
        }
        if req.use_cursor {
            let index = req.index.and_then(|n| n.checked_sub(1)).ok_or_else(stale)?;
            let id = self.options.get(index).ok_or_else(stale)?;
            let t = unique(array(&doc.all, "project_tasks"), "id", id)?;
            if s(t, "project") != name {
                return Err(stale());
            }
            listing = vec![t];
        } else if !req.subject.is_empty() {
            listing = doc
                .tasks(name)
                .filter(|t| s(t, "title").contains(&req.subject))
                .collect();
        }
        let first_needs_owner = req.want_list
            && req.operation == Operation::Prepare
            && listing
                .first()
                .is_none_or(|t| doc.status(t) != Status::Mine);
        if req.operation == Operation::List
            || listing.is_empty()
            || first_needs_owner
            || (listing.len() != 1 && req.index.is_none())
        {
            if listing.is_empty() {
                lines.push(
                    if req.subject.is_empty() {
                        "没有找到尚未完成的事项。"
                    } else {
                        "没有找到对应事项。请用项目名查待办。"
                    }
                    .to_owned(),
                );
            }
            let count = listing
                .iter()
                .filter(|t| doc.status(t) == Status::Mine)
                .count();
            if count == 0 && !listing.is_empty() && req.subject.is_empty() {
                lines.push("暂时没有已确认由你负责的未交任务。以下事项需核对分工。".to_owned());
            }
            for (i, t) in listing.iter().take(12).enumerate() {
                lines.push(format!("{}. {}", i + 1, doc.brief(t)));
            }
            if listing.len() > 12 {
                lines.push(format!(
                    "另有 {} 项，请按具体事项查询。",
                    listing.len() - 12
                ));
            }
            if snap["changes_current"] == true {
                for change in array(snap, "changes").iter().take(3) {
                    lines.push(format!(
                        "变更 · {} {} {}",
                        s(change, "label"),
                        short(s(change, "title"), 38),
                        short(s(change, "detail"), 60)
                    ));
                }
            }
            if !listing.is_empty() {
                lines.push(
                    if first_needs_owner {
                        "未制作底稿。回复序号看原话，确认自己负责后可说「认领第1项」。"
                    } else {
                        "回复序号看原话，或说「准备第1项」。"
                    }
                    .to_owned(),
                );
            }
            self.set(&doc, name, &listing[..listing.len().min(12)]);
            return Ok(text_response(lines.join("\n")));
        }
        let index = if req.use_cursor {
            0
        } else {
            req.index.unwrap_or(1).checked_sub(1).ok_or_else(stale)?
        };
        let task = listing.get(index).ok_or_else(stale)?;
        let id = s(task, "id");
        unique(array(&doc.all, "project_tasks"), "id", id)?;
        let status = doc.status(task);
        if matches!(req.operation, Operation::Prepare | Operation::Edit(_)) {
            if s(snap, "refresh_state") != "updated" || task["tracking_missing"] == true {
                return Err(issue(
                    "E_OWNER_AGENDA_STALE",
                    "来源尚未更新，保留当前资料，待更新后再操作。",
                ));
            }
            let action = match req.operation {
                Operation::Prepare => {
                    if !scope.prepare {
                        return Err(issue("E_OWNER_ACTION_DENIED", "未允许助手制作和返回底稿。"));
                    }
                    if !(status == Status::Mine
                        || (status == Status::Submitted
                            && (s(task, "ownership") == "mine"
                                || doc.actions.get(id).is_some_and(|v| v.claimed))))
                    {
                        if !req.use_cursor {
                            self.set(&doc, name, &listing[..listing.len().min(12)]);
                        }
                        lines.push(doc.brief(task));
                        lines.push(if status == Status::Review {
                            format!(
                                "不能确认这项由你负责。确认后可回复「认领第{}项」。",
                                req.index.unwrap_or(index + 1)
                            )
                        } else {
                            "已收起的任务需先明确重开。".to_owned()
                        });
                        return Ok(text_response(lines.join("\n")));
                    }
                    "work"
                }
                Operation::Edit(op) => {
                    if !scope.edit {
                        return Err(issue(
                            "E_OWNER_ACTION_DENIED",
                            "该项目仅允许查询，未授权修改任务。",
                        ));
                    }
                    let valid = match op {
                        "claim" => status == Status::Review,
                        "reopen" => !status.open(),
                        _ => {
                            status == Status::Mine
                                || (op == "complete" && status == Status::Submitted)
                        }
                    };
                    if !valid {
                        return Err(issue(
                            "E_OWNER_ACTION_STATE",
                            "当前任务状态不适用这项操作，请先核对分工和进度。",
                        ));
                    }
                    op
                }
                _ => unreachable!(),
            };
            if !apply {
                return Err(issue(
                    "E_OWNER_PREVIEW",
                    "本次仅查询，未生成或修改文件。需要写入时在本机指定 --apply。",
                ));
            }
            req.fields
                .bind(db, action, task, &doc.today, doc.planned(task))?;
            doc.act(id, action, &req.fields)?;
            let new = Snapshot::visible(db, scope)?;
            scope.project(db, &new, name)?;
            if action == "work" && new.agenda_hash != doc.agenda_hash {
                return Err(stale());
            }
            let saved = unique(array(&new.all, "project_tasks"), "id", id)?;
            let ok = match action {
                "work" => new.actions_hash == doc.actions_hash,
                "today" => new.planned(saved) == Some(&new.today),
                "tomorrow" => new.planned(saved) == Some(&new.tomorrow),
                "submit" => new.status(saved) == Status::Submitted,
                "complete" => new.status(saved) == Status::Completed,
                "cancel" => new.status(saved) == Status::Cancelled,
                "claim" => new.status(saved) == Status::Mine,
                "reopen" => new.status(saved).open(),
                _ => req.fields.saved(action, task, saved, &new.today),
            };
            if !ok {
                return Err(issue(
                    "E_OWNER_WRITE_UNVERIFIED",
                    "无法确认操作结果。请在本机核对该任务，未尝试重做。",
                ));
            }
            if req.use_cursor || req.want_list {
                if !req.use_cursor {
                    self.set(&new, name, &listing[..listing.len().min(12)]);
                }
                self.stamp = new.stamp();
                self.at = now_ms();
            } else {
                self.set(&new, name, &[saved]);
            }
            if action == "work" {
                return new.work_file(saved);
            }
            return Ok(text_response(format!(
                "本地已更新 · {} · {}{}\n未向项目成员发送消息或文件。",
                short(name, 32),new.brief(saved),
                req.fields.confirmation(action)
            )));
        }
        if !req.use_cursor {
            self.set(&doc, name, &[task]);
        }
        lines.push(doc.detail(task));
        Ok(text_response(lines.join("\n")))
    }
}

impl Snapshot {
    fn calendar(&self, scope: &Access, days: query::Days) -> Result<String> {
        if !self.all["events"].is_array() {
            return Err(invalid());
        }
        let mut events = Vec::new();
        for event in array(&self.all, "events") {
            // Interviews are objects in the current agenda, booleans in old files.
            if !event["interview"].is_null() && event["interview"] != false
                || s(event, "scope") == "interview"
                || event["account"].as_str().is_some_and(|a| a != scope.account)
                || event["conversation_id"].as_str().is_some_and(|id| !scope.classes.contains(id))
                || !matches!(s(event, "status"), "" | "active")
                || array(event, "origins").is_empty()
                || !scope.in_scope(event, &scope.classes)
            {
                continue;
            }
            let (rank, category) = match s(event, "category") {
                "安排" => (0, "安排"),
                "待确认" => (1, "待确认"),
                "自愿" => (2, "自愿参加"),
                _ => continue,
            };
            let period = Period::from_fields(
                s(event, "date"), event["time"].as_str(),
                event["end_date"].as_str(), event["end_time"].as_str(),
            );
            let at = match period {
                Some(span) if days.includes_span(self, span) => {
                    let (from, until) = span.labels(false);
                    match until {
                        Some(until) => format!("{from} 至 {until}"),
                        None => from,
                    }
                }
                None if days == query::Days::Todos && category == "待确认"
                    && s(event, "date").is_empty() => "日期待定".to_owned(),
                _ => continue,
            };
            let place=short(s(event,"location"),36);
            let mut line = format!(
                "{} · {} · {}{} · {}",
                at,
                category,
                short(s(event, "title"), 60),
                if place.is_empty() {String::new()} else {format!(" · {place}")},
                short(s(event, "group"), 24)
            );
            if category == "待确认" {
                let why = short(s(event, "review_reason"), 60);
                if !why.is_empty() {
                    line.push_str(&format!(" · 待核对 {why}"));
                }
            }
            for note in array(event,"conditions").iter().filter_map(Value::as_str)
                .map(|v|short(v,48)).filter(|v|!v.is_empty()).take(2) {
                line.push_str(&format!(" · 参加说明 {note}"));
            }
            events.push((rank, s(event, "date"), s(event, "time"), line));
        }
        events.sort();
        let mut lines = vec![format!(
            "班级日程 · {} · 取样 {}",
            days.label(self),
            short(s(&self.all, "updated"), 22)
        )];
        if array(&self.all, "sources")
            .iter()
            .filter(|v| s(v, "scope") != "interview" && s(v, "account") == scope.account
                && scope.classes.contains(s(v, "conversation_id")))
            .any(|v| v["read_completed"] != true && s(v, "state") != "已读取")
        {
            lines.push("部分来源未读完，请核对最近的群通知。".into());
        }
        if events.is_empty() {
            lines.push("所选群的当前日程里没有这段时间的安排。".into());
        }
        lines.extend(events.into_iter().map(|(_, _, _, line)| line));
        Ok(lines.join("\n"))
    }

    fn head(&self, snap: &Value) -> String {
        let updated = s(snap, "updated");
        let at = updated.get(..16).unwrap_or(updated).replace('T', " ");
        let status = if s(snap, "refresh_state") != "updated" {
            "更新失败，以下为上次取样"
        } else {
            "仅限本机可读记录"
        };
        format!("{} · {at}\n{status}", s(snap, "project"))
    }
    fn brief(&self, t: &Value) -> String {
        let status = self.status(t);
        let mut line = format!("{} · {}", short(task_name(t), 52), status.label());
        if matches!(status, Status::Submitted | Status::Accepted) {
            if let Some(at) = t["submitted_at"].as_str().filter(|v| !v.is_empty()) {
                line.push_str(&format!(" · {}", at.trim_end_matches(" +08:00")));
            }
            if s(t, "submission_kind") == "relayed" {
                line.push_str(" · 本人转交");
                if !s(t,"tested_by").is_empty() {
                    line.push_str(&format!("，{}测试", short(s(t, "tested_by"), 24)));
                }
            } else if t["deployment_reported"] == true {
                line.push_str(" · 对方反馈已部署");
            }
        }
        if let Some(date) = self.planned(t) {
            line.push_str(&format!(" · 动手 {date}"));
        }
        if t["personal"]["deadline_source"] == "manual" {
            line.push_str(&format!(
                " · 本人补充截止 {} {}",
                s(&t["personal"], "date"),
                s(&t["personal"], "time")
            ));
        } else if let Some(date) = t["date"].as_str() {
            line.push_str(&format!(" · 截止 {date} {}", s(t, "time")));
        } else if status.open() {
            line.push_str(" · 交付期限待核对");
        }
        line
    }
    fn detail(&self, t: &Value) -> String {
        let mut lines = vec![self.brief(t)];
        let mut seen = BTreeSet::new();
        for d in array(t, "collection_deadlines") {
            if let Some(date) = d["date"].as_str()
                && seen.insert(date)
            {
                lines.push(format!("{date} 收集组员材料，与个人提交期限分开。"));
            }
        }
        let next_step = t["personal"]["next_step"]
            .as_str()
            .unwrap_or(s(t, "next_step"));
        if !next_step.is_empty() {
            lines.push(format!("下一步 · {}", short(next_step, 120)))
        }
        for (i, wait) in array(&t["personal"], "waiting_for")
            .iter()
            .take(5)
            .enumerate()
        {
            lines.push(format!(
                "待收 {} · {} {} {}",
                i + 1,
                short(s(wait, "person"), 24),
                short(s(wait, "material"), 60),
                s(wait, "date")
            ));
        }
        for item in array(t, "requirements")
            .iter()
            .filter_map(Value::as_str)
            .take(5)
        {
            lines.push(format!("要求 · {}", short(item, 100)));
        }
        lines.push(format!(
            "原话依据 · {} 条，最近在前",
            array(t, "origins").len()
        ));
        lines.extend(evidence_lines(array(t,"origins")));
        lines.join("\n")
    }

    fn act(&self, id: &str, op: &str, fields: &change::Parameters) -> Result<()> {
        if !valid_id(id) {
            return Err(stale());
        }
        let notes = self.dir.join("工作底稿");
        if notes.try_exists().map_err(|_| invalid())? {
            file_pickup::validate_path(&notes, true).map_err(|_| invalid())?;
            let path = notes.join(format!("{id}.txt"));
            if path.try_exists().map_err(|_| invalid())? {
                file_pickup::validate_path(&path, false).map_err(|_| invalid())?;
            }
        }
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/project-task-action.ps1");
        let mut command = Command::new("pwsh.exe");
        command
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-File"])
            .arg(script)
            .args([
                "-TaskId",
                id,
                "-Action",
                op,
                "-PrepareOnly",
                "-AgendaDirectory",
            ])
            .arg(&self.dir)
            .args([
                "-ExpectedTaskHash",
                &self.agenda_hash,
                "-ExpectedActionsHash",
                &self.actions_hash,
            ]);
        fields.args(&mut command);
        let status = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .status()
            .map_err(|_| issue("E_OWNER_WORK_START", "电脑上的日程操作未能启动。"))?;
        if !status.success() {
            return Err(issue(
                "E_OWNER_WORK_FAILED",
                "没有确认保存。日程可能已更新或正在保存，请重新查询再操作。",
            ));
        }
        Ok(())
    }

    fn work_file(&self, t: &Value) -> Result<Response> {
        let dir = self.dir.join("工作底稿");
        file_pickup::validate_path(&dir, true).map_err(|_| invalid())?;
        let data = read_file(&dir, &format!("{}.txt", s(t, "id")), 25 * 1024 * 1024)?;
        let title: String = s(t, "title")
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .take(56)
            .collect();
        Ok(Response::Prepared {
            name: format!("{}-工作底稿.txt", title),
            bytes: data,
            path: dir.join(format!("{}.txt", s(t, "id"))),
        })
    }
}

#[cfg(test)]
mod tests;
