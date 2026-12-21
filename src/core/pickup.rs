mod agenda;
mod control;
mod execution;
mod filehelper;
mod sidebar;
mod weixin;
use execution::Signal;

use super::{
    error,
    file_pickup::{self, Document, Matches},
    runtime::{self, InstanceLock},
    store::{Store, encode},
};
use crate::{
    domain::Result,
    source::keys::{KeyProtector, UserDpapi},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use weixin::{Account, Incoming, Weixin};

const ACCOUNT: &str = "pickup_account";
const ROOTS: &str = "pickup_roots";
const SESSION: &str = "pickup_session";
const CONTROL: &str = "pickup_control";
const ACCOUNT_ENTROPY: &[u8] = b"wechat-file-pickup-account-v1";
const SESSION_ENTROPY: &[u8] = b"wechat-file-pickup-session-v1";

#[derive(Subcommand)]
pub enum PickupCommand {
    /// 本机设置允许取件的目录；重复 --root 可配置多个目录
    Configure {
        #[arg(long, required = true)]
        root: Vec<PathBuf>,
    },
    /// 在微信内扫码，把助手私聊绑定到当前本人账号
    Bind,
    /// 仅允许当前本人助手访问指定项目或已选班群的日程。默认只读
    AllowAgenda {
        #[arg(long)]
        project: Vec<String>,
        #[arg(long)]
        classes: bool,
        /// 允许按本人指令准备工作底稿并返回原文件
        #[arg(long)]
        prepare: bool,
        /// 允许按本人指令修改本地任务状态（不代交文件）
        #[arg(long)]
        edit: bool,
        /// 允许本人按指定项目查询聊天原话和已在本机获准的模型总结
        #[arg(long)]
        chat_query: bool,
        /// 允许本人在已选班群中查询原话和调用获准的本机模型。只开班群日程不会授予此项
        #[arg(long, requires = "classes")]
        class_query: bool,
        /// 允许本人按项目、单个会话和明确时间范围取回对话包
        #[arg(long)]
        export: bool,
        /// 允许本人查询或无焦点启动本项目的微信侧栏。不控制微信或其他程序
        #[arg(long)]
        sidebar: bool,
    },
    /// 撤销手机助手的日程范围，不影响项目和班群本身
    RevokeAgenda,
    /// 本机依次处理本人请求，不联网、不投递，写入操作需另加 --apply
    Ask {
        #[arg(required = true)]
        request: Vec<String>,
        #[arg(long)]
        apply: bool,
    },
    /// 启动本人助手，Ctrl-C 或 pickup stop 停止
    Run,
    /// 停止进程，保留已接收的请求，不改微信登录
    Stop,
    /// 当前绑定、配置、队列和最近投递状态
    Status,
    /// 暂停接受新请求；已提交的附件可能仍在投递
    Pause,
    /// 解除本机暂停。手机端的暂停由「继续助手」单独解除
    Resume,
    /// 人工核对后关闭这一个中断标记。须先停止后台，不会重做或重发
    Acknowledge {
        /// status 中的 review_started_ms，只接受当前待核对项
        #[arg(long)]
        started_ms: i64,
    },
    /// 本地检查文件匹配，不连接微信、不发送
    Find { request: String },
}

#[derive(Default, Serialize, Deserialize)]
struct Session {
    bot: String,
    owner: String,
    cursor: String,
    pending: VecDeque<Incoming>,
    processed: VecDeque<String>,
    options: Vec<Document>,
    previous_query: String,
    in_flight: Option<String>,
    last_outcome: Option<weixin::Outcome>,
    #[serde(default)]
    unknown_count: u64,
    #[serde(default)]
    ignored: u64,
    #[serde(default)]
    approved_roots: Vec<PathBuf>,
    #[serde(default)]
    last_attempt: Option<Attempt>,
    #[serde(default)]
    last_unknown: Option<Attempt>,
    #[serde(default)]
    agenda: agenda::Cursor,
    #[serde(default)]
    permission_id: String,
    #[serde(default)]
    execution: Option<execution::Execution>,
    #[serde(default)]
    review_id: Option<String>,
    #[serde(default)]
    review_at: Option<i64>,
    #[serde(default)]
    mobile_paused: bool,
    #[serde(default)]
    current_is_control: bool,
    #[serde(default)]
    last_delivery: Option<Attempt>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Attempt {
    client_id: String,
    started_ms: i64,
    kind: ItemKind,
    outcome: weixin::Outcome,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ItemKind {
    Text,
    File { bytes: usize, sha256: String },
    FileUnavailable,
    UploadFailed,
}

fn read<T: serde::de::DeserializeOwned>(db: &Store, name: &str) -> Result<Option<T>> {
    db.state(name)?
        .map(|s| serde_json::from_str(&s).map_err(super::json_error))
        .transpose()
}

fn load_protected<T: serde::de::DeserializeOwned>(
    db: &Store,
    name: &str,
    context: &[u8],
) -> Result<Option<T>> {
    db.state(name)?
        .map(|s| {
            let sealed = STANDARD
                .decode(s)
                .map_err(|_| weixin::failure("E_PICKUP_STATE"))?;
            let clear = UserDpapi.unprotect(&sealed, context)?;
            serde_json::from_slice(&clear).map_err(super::json_error)
        })
        .transpose()
}

fn save_protected<T: Serialize>(db: &Store, name: &str, context: &[u8], value: &T) -> Result<()> {
    let clear = serde_json::to_vec(value).map_err(super::json_error)?;
    db.set_state(name, &STANDARD.encode(UserDpapi.protect(&clear, context)?))
}

fn scopes(db: &Store) -> Result<Vec<PathBuf>> {
    let paths = read::<Vec<PathBuf>>(db, ROOTS)?.ok_or_else(|| {
        error(
            "E_PICKUP_SCOPE",
            "pickup",
            "尚未配置取件范围",
            "使用 pickup configure 设置一个或多个目录",
        )
    })?;
    if file_pickup::approved_roots(&paths)? != paths {
        return Err(weixin::failure("E_PICKUP_SCOPE"));
    }
    Ok(paths)
}

fn load_session(db: &Store, account: &Account) -> Result<Session> {
    let state: Session = load_protected(db, SESSION, SESSION_ENTROPY)?.unwrap_or_default();
    Ok(
        if state.bot == account.ilink_bot_id && state.owner == account.ilink_user_id {
            state
        } else {
            Session {
                bot: account.ilink_bot_id.clone(),
                owner: account.ilink_user_id.clone(),
                ..Session::default()
            }
        },
    )
}

fn print(value: serde_json::Value) {
    println!("{value}");
}

pub(super) fn execute(db: &Store, command: PickupCommand) -> Result<()> {
    let control_dir = db.root.join("pickup");
    match command {
        PickupCommand::AllowAgenda {
            project,
            classes,
            prepare,
            edit,
            chat_query,
            class_query,
            export,
            sidebar,
        } => {
            let _lock = InstanceLock::acquire(&control_dir)?;
            let account = bound_account(db)?;
            let scope = agenda::Access::grant(db, &account, project, classes, prepare, edit)?
                .with_chat(chat_query, export)?
                .with_class_query(class_query)?
                .with_sidebar(sidebar);
            agenda::save_access(db, Some(&scope))?;
            print(scope.description());
        }
        PickupCommand::RevokeAgenda => {
            let _lock = InstanceLock::acquire(&control_dir)?;
            agenda::save_access(db, None)?;
            print(json!({"agenda_enabled":false}));
        }
        PickupCommand::Ask { request, apply } => {
            let access = agenda::load_access(db, &bound_account(db)?)?;
            let mut state = Session::default();
            let roots = scopes(db)?;
            for text in request {
                let response = state.dispatch(db, &roots, &text, access.as_ref(), apply)?;
                print(response.preview(&roots)?);
            }
        }
        PickupCommand::Configure { root } => {
            let _lock = InstanceLock::acquire(&control_dir)?;
            let roots = file_pickup::approved_roots(&root)?;
            db.set_state(ROOTS, &encode(&roots)?)?;
            print(json!({"roots":roots}));
        }
        PickupCommand::Bind => {
            let _lock = InstanceLock::acquire(&control_dir)?;
            scopes(db)?;
            let account = Weixin::new()?.bind(&control_dir.join("bind-qr.png"))?;
            save_protected(db, ACCOUNT, ACCOUNT_ENTROPY, &account)?;
            print(json!({"bound":true}));
        }
        PickupCommand::Run => {
            let _lock = InstanceLock::acquire(&control_dir)?;
            let roots = scopes(db)?;
            let account = bound_account(db)?;
            if stopped(db)? {
                Signal::issue(db, "running")?;
            }
            db.set_state(execution::POLL_ERROR, "")?;
            let stop = Arc::new(AtomicBool::new(false));
            runtime::register_shutdown(&stop)?;
            if let Err(d) = work(db, &account, &roots, &stop) {
                db.set_state(execution::POLL_ERROR, &d.code)?;
                return Err(d);
            }
        }
        PickupCommand::Acknowledge { started_ms } => {
            let _lock = InstanceLock::acquire(&control_dir)?;
            let mut state = load_session(db, &bound_account(db)?)?;
            if state.review_id.is_none() || state.review_at != Some(started_ms)
                || state.execution.is_some() || state.in_flight.is_some()
            {
                return Err(error("E_PICKUP_REVIEW","pickup","待核对项已变更或仍在处理","先检查 pickup status 中的待核对时间和处理状态"));
            }
            state.review_id = None;
            state.review_at = None;
            state.save(db)?;
            print(json!({"acknowledged":true,"resent":false,"reexecuted":false}));
        }
        PickupCommand::Status => {
            let bound = load_protected::<Account>(db, ACCOUNT, ACCOUNT_ENTROPY)?;
            let permission = bound
                .as_ref()
                .map(|a| agenda::load_access(db, a))
                .transpose()?
                .flatten();
            let state = bound
                .as_ref()
                .map(|a| load_session(db, a))
                .transpose()?
                .unwrap_or_default();
            let signal = Signal::read(db)?;
            let running = control_dir.is_dir() && runtime::is_running(&control_dir)?;
            print(json!({
                "bound":bound.is_some(),
                "roots":read::<Vec<PathBuf>>(db, ROOTS)?.unwrap_or_default(),
                "paused":paused(db)?,
                "mobile_paused":state.mobile_paused,
                "stop_requested":stopped(db)?,
                "agenda":permission.as_ref().map(agenda::Access::description),
                "running":running,
                "paused_ready":signal.mode=="paused" && (!running || signal.acknowledged(db)?) && state.in_flight.is_none(),
                "last_poll_ms":db.state(execution::LAST_POLL)?.and_then(|v|v.parse::<i64>().ok()),
                "last_error":db.state(execution::POLL_ERROR)?.filter(|s|!s.is_empty()),
                "local_state":state.execution_status(),
                "review_required":state.review_id.is_some(),
                "review_started_ms":state.review_at,
                "pending":state.pending.len(),
                "last_outcome":if state.in_flight.is_some() { Some(weixin::Outcome::Unknown) } else { state.last_outcome },
                "unknown_count":state.unknown_count,
                "last_attempt":state.last_attempt,
                "last_unknown":state.last_unknown,
                "ignored":state.ignored,
                "in_flight":state.in_flight.is_some()
            }));
        }
        PickupCommand::Pause => Signal::issue(db, "paused")?,
        PickupCommand::Stop => Signal::issue(db, "stopping")?,
        PickupCommand::Resume => Signal::issue(db, "running")?,
        PickupCommand::Find { request } => {
            print(match file_pickup::search(&scopes(db)?, &request)? {
                Matches::Found(files) => json!({"kind":"found","matches":labels(&files)}),
                Matches::WrongFormat(files) => {
                    json!({"kind":"wrong_format","matches":labels(&files)})
                }
                Matches::NeedsDetails => json!({"kind":"needs_details"}),
                Matches::None => json!({"kind":"not_found"}),
            })
        }
    }
    Ok(())
}

fn bound_account(db: &Store) -> Result<Account> {
    load_protected(db, ACCOUNT, ACCOUNT_ENTROPY)?.ok_or_else(|| {
        error(
            "E_PICKUP_BIND",
            "pickup",
            "微信助手尚未绑定本人账号",
            "先运行 pickup bind 并在手机确认",
        )
    })
}

fn stopped(db: &Store) -> Result<bool> {
    Ok(db.state(CONTROL)?.as_deref() == Some("stopping"))
}

fn paused(db: &Store) -> Result<bool> {
    Ok(db.state(CONTROL)?.as_deref() == Some("paused"))
}

fn labels(files: &[Document]) -> Vec<String> {
    files.iter().map(Document::label).collect()
}

enum Response {
    Text(String),
    File(Document),
    Prepared {
        name: String,
        bytes: Vec<u8>,
        path: PathBuf,
    },
}

impl Response {
    fn attachment(self, roots: &[PathBuf]) -> Result<(String, Vec<u8>)> {
        match self {
            Self::File(file) => file.open(roots),
            Self::Prepared { name, bytes, .. } => Ok((name, bytes)),
            Self::Text(_) => Err(weixin::failure("E_PICKUP_KIND")),
        }
    }

    fn preview(self, roots: &[PathBuf]) -> Result<serde_json::Value> {
        match self {
            Self::Text(text) => Ok(json!({"kind":"text","text":text,"sent":false})),
            file => {
                let (name, bytes) = file.attachment(roots)?;
                Ok(json!({"kind":"file","name":name,"bytes":bytes.len(),
                    "sha256":format!("{:x}",Sha256::digest(&bytes)),"sent":false}))
            }
        }
    }
}

impl Session {
    fn dispatch(
        &mut self,
        db: &Store,
        roots: &[PathBuf],
        text: &str,
        access: Option<&agenda::Access>,
        apply: bool,
    ) -> Result<Response> {
        if let Some(response) = self.control(text, access) {
            return Ok(response);
        }
        if let Some(action) = sidebar::Action::parse(text) {
            self.clear_options();
            return Ok(Response::Text(action.execute(db, access, apply)));
        }
        if let Some(reply) = self.agenda.answer(db, text.trim(), access, apply) {
            self.options.clear();
            self.previous_query.clear();
            return reply;
        }
        self.agenda = agenda::Cursor::default();
        self.response(roots, text)
    }

    fn bind_permissions(&mut self, scope: Option<&agenda::Access>) -> bool {
        let revision = scope.map(|a| a.revision.as_str()).unwrap_or_default();
        if self.permission_id == revision {
            return false;
        }
        self.execution = None;
        self.ignored = self.ignored.saturating_add(self.pending.len() as u64);
        self.pending.clear();
        self.options.clear();
        self.agenda = agenda::Cursor::default();
        self.previous_query.clear();
        self.permission_id = revision.to_owned();
        true
    }

    fn bind_roots(&mut self, roots: &[PathBuf]) -> bool {
        if self.approved_roots == roots {
            return false;
        }
        // A queued command must never acquire a new scope after reconfiguration.
        // Old sessions have no scope evidence. Keep cursor and dedup history.
        self.execution = None;
        self.ignored = self.ignored.saturating_add(self.pending.len() as u64);
        self.pending.clear();
        self.options.clear();
        self.agenda = agenda::Cursor::default();
        self.previous_query.clear();
        self.approved_roots = roots.to_vec();
        true
    }

    fn recover(&mut self) -> bool {
        let Some(id) = self.in_flight.take() else {
            return false;
        };
        if !self.processed.contains(&id) {
            self.processed.push_back(id);
        }
        self.options.clear();
        self.finish(weixin::Outcome::Unknown);
        true
    }

    fn finish(&mut self, outcome: weixin::Outcome) {
        self.in_flight = None;
        self.last_outcome = Some(outcome);
        if let Some(attempt) = &mut self.last_attempt {
            attempt.outcome = outcome;
            if !self.current_is_control {
                self.last_delivery = Some(attempt.clone());
            }
        }
        if outcome != weixin::Outcome::Submitted {
            self.options.clear();
            self.agenda = agenda::Cursor::default();
        }
        if outcome == weixin::Outcome::Unknown {
            self.unknown_count = self.unknown_count.saturating_add(1);
            self.last_unknown = self.last_attempt.clone();
        }
    }

    fn admit(&mut self, account: &Account, incoming: &Incoming, kind: ItemKind) {
        self.execution = None;
        self.in_flight = Some(incoming.id.clone());
        self.current_is_control = self.mobile_paused || control::Control::parse(&incoming.text).is_some();
        self.processed.extend(incoming.identities().cloned());
        while self.processed.len() > 20_000 {
            self.processed.pop_front();
        }
        self.last_attempt = Some(Attempt {
            client_id: incoming.client_id(account),
            started_ms: crate::domain::now_ms(),
            kind,
            outcome: weixin::Outcome::Unknown,
        });
    }

    fn response(&mut self, roots: &[PathBuf], text: &str) -> Result<Response> {
        let text = text.trim();
        if let Ok(number) = text.parse::<usize>() {
            return Ok(
                match number
                    .checked_sub(1)
                    .and_then(|i| self.options.get(i))
                    .filter(|file| file.pinned())
                    .cloned()
                {
                    Some(file) => {
                        self.options.clear();
                        Response::File(file)
                    }
                    None => Response::Text(
                        "这个序号当前没有对应文件，请按最新列表选择，或重新说出文件名。".into(),
                    ),
                },
            );
        }
        self.options.clear();
        let request = file_pickup::follow_up(text, &self.previous_query);
        let result = file_pickup::search(roots, &request)?;
        if !matches!(&result, Matches::NeedsDetails) {
            self.previous_query = request;
        }
        Ok(match result {
            Matches::Found(mut files) if files.len() == 1 => Response::File(files.remove(0)),
            Matches::Found(files) => {
                self.offer(roots, "找到几份文件。回复序号，我会发出对应原件。", files)
            }
            Matches::WrongFormat(files) => self.offer(
                roots,
                "指定范围内没找到所请求的文件格式。找到以下相关文件，回复序号可取对应原件。",
                files,
            ),
            Matches::NeedsDetails => Response::Text(
                "请告诉我文件名、课程讲次或主题，例如「把小李讲图形原理的文稿发给我」。".into(),
            ),
            Matches::None => Response::Text(
                "在指定目录没找到匹配文件。可以再给我一个文件名、讲次或主题。".into(),
            ),
        })
    }

    fn offer(&mut self, roots: &[PathBuf], heading: &str, mut files: Vec<Document>) -> Response {
        let mut text = String::from(heading);
        for (i, file) in files.iter_mut().enumerate() {
            text.push_str(&format!("\n{}. {}", i + 1, file.label()));
            if !file.pin_choice(roots) {
                text.push_str("（文件不可读、为空或超过 25 MiB，暂不可取）");
            }
        }
        self.options = files;
        Response::Text(text)
    }

    fn save(&self, db: &Store) -> Result<()> {
        save_protected(db, SESSION, SESSION_ENTROPY, self)
    }
}

fn work(db: &Store, account: &Account, roots: &[PathBuf], stop: &AtomicBool) -> Result<()> {
    let started = crate::domain::now_ms();
    let api = Weixin::new()?;
    let mut state = load_session(db, account)?;
    let recovered = state.recover();
    let access = agenda::load_access(db, account)?;
    let changed = state.bind_permissions(access.as_ref());
    if state.bind_roots(roots) || recovered || changed {
        state.save(db)?;
    }
    let mut receive_failures = 0;
    while !stop.load(Ordering::Relaxed) {
        let signal = Signal::read(db)?;
        if signal.mode == "stopping" {
            break;
        }
        if signal.mode == "paused" {
            signal.acknowledge_pause(db)?;
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        let interrupt = || signal.interrupted(db, stop);
        if state.pending.is_empty() {
            match api.receive(account, &mut state, signal.floor(started), interrupt) {
                Ok(changed) => {
                    if interrupt()? {
                        // Concurrent pause+resume: discard the in-memory poll result,
                        // keep the last accepted cursor and use the new time floor.
                        state = load_session(db, account)?;
                        continue;
                    }
                    if receive_failures != 0 {
                        db.set_state(execution::POLL_ERROR, "")?;
                    }
                    receive_failures = 0;
                    db.set_state(execution::LAST_POLL, &crate::domain::now_ms().to_string())?;
                    if changed {
                        state.save(db)?;
                    } else {
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
                Err(d) if matches!(d.code.as_str(), "E_PICKUP_NETWORK" | "E_PICKUP_TIMEOUT") => {
                    // Network backoff is interruptible. This only polls again,
                    // never re-executes work or retries sending.
                    receive_failures = (receive_failures + 1).min(6);
                    db.set_state(execution::POLL_ERROR, &d.code)?;
                    for _ in 0..(5 << receive_failures) {
                        if interrupt()? {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
                Err(d) => return Err(d),
            }
            continue;
        }
        if interrupt()? {
            continue;
        }
        let Some(mut response) = state.execute_once(db, account, roots, access.as_ref())? else {
            continue;
        };
        if interrupt()? {
            continue;
        }
        let used = state.data_use();
        let authorized = state.authorized(db, account, roots, &used)?;
        if !authorized {
            state.options.clear();
            state.previous_query.clear();
            state.agenda = agenda::Cursor::default();
            response = Response::Text(
                "授权或来源发生变化，已保留本地处理结果，未回传内容。请重新核对范围。".into(),
            );
        }
        let incoming = state.pending.pop_front().expect("checked above");
        // Preserve the sealed queue for a clean pause before submission.
        let pending = db
            .state(SESSION)?
            .ok_or_else(|| weixin::failure("E_PICKUP_STATE"))?;
        let mut item = match response {
            Response::Text(text) => {
                state.admit(account, &incoming, ItemKind::Text);
                Weixin::text(&text)
            }
            file => match file.attachment(roots) {
                Ok((name, bytes)) => {
                    state.admit(
                        account,
                        &incoming,
                        ItemKind::File {
                            bytes: bytes.len(),
                            sha256: format!("{:x}", Sha256::digest(&bytes)),
                        },
                    );
                    if interrupt()? {
                        state = load_session(db, account)?;
                        continue;
                    }
                    // Persist the request identity before the first upload.
                    state.save(db)?;
                    match api.upload(account, &name, bytes) {
                        Ok(file) => file,
                        Err(_) => {
                            state.last_attempt.as_mut().expect("admitted").kind =
                                ItemKind::UploadFailed;
                            Weixin::text("附件上传失败，原文件保留在本机。请稍后重新请求。")
                        }
                    }
                }
                Err(d) => {
                    state.admit(account, &incoming, ItemKind::FileUnavailable);
                    Weixin::text(&d.message)
                }
            },
        };
        if authorized && !state.authorized(db, account, roots, &used)? {
            state.options.clear();
            state.previous_query.clear();
            state.agenda = agenda::Cursor::default();
            if let Some(attempt) = state.last_attempt.as_mut() {
                attempt.kind = ItemKind::FileUnavailable;
            }
            item = Weixin::text("授权或来源已变化，已停止投递原结果。");
        }
        state.save(db)?;
        if interrupt()? {
            // No sendmessage call was made. Restore the original request,
            // choices and dedup state, including any previous unknown result.
            db.set_state(SESSION, &pending)?;
            state = load_session(db, account)?;
            continue;
        }
        state.finish(api.send(account, &incoming, item));
        state.save(db)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn owner_can_retrieve_original_and_choose_format_fallback_after_restart() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .join(format!("pickup-test-{}", crate::domain::now_ms()));
        fs::create_dir_all(&fixture).unwrap();
        let bytes = b"# original bytes\n";
        let name = "DAY11讲座直播-图形的原理.md";
        fs::write(fixture.join(name), bytes).unwrap();
        fs::write(fixture.join("DAY10大学核心思维.md"), b"# unrelated\n").unwrap();
        let roots = file_pickup::approved_roots(&[fixture.clone()]).unwrap();
        let mut state = Session::default();
        let Response::File(file) = state
            .response(&roots, "把小李讲图形原理的那份文稿发给我")
            .unwrap()
        else {
            panic!("expected unique document");
        };
        assert_eq!(file.open(&roots).unwrap(), (name.into(), bytes.to_vec()));
        assert!(file.open(&[]).is_err());
        let Response::Text(offer) = state.response(&roots, "我要这节课的 PPT").unwrap()
        else {
            panic!("a different format requires the owner's choice");
        };
        assert!(offer.contains("没找到所请求的文件格式"));
        assert!(offer.contains(name));
        let mut resumed: Session = serde_json::from_str(&encode(&state).unwrap()).unwrap();
        let Response::File(selected) = resumed.response(&roots, "1").unwrap() else {
            panic!("choice should survive restart");
        };
        assert_eq!(selected.open(&roots).unwrap().1, bytes);
        assert!(matches!(
            resumed.response(&roots, "1").unwrap(),
            Response::Text(_)
        ));
        resumed.in_flight = Some("42".into());
        assert!(resumed.recover());
        assert_eq!(resumed.last_outcome, Some(weixin::Outcome::Unknown));
        assert!(resumed.pending.is_empty());
        fs::create_dir_all(fixture.join("another-course")).unwrap();
        fs::write(fixture.join("another-course").join(name), b"other course").unwrap();
        let Response::Text(ambiguous) = resumed.response(&roots, name).unwrap() else {
            panic!("identical filenames in two directories require a choice");
        };
        assert!(ambiguous.contains("1."));
        assert!(ambiguous.contains("2."));
        let mut resumed: Session = serde_json::from_str(&encode(&resumed).unwrap()).unwrap();
        fs::write(fixture.join(name), b"replaced content").unwrap();
        fs::write(fixture.join("another-course").join(name), b"also replaced").unwrap();
        let Response::File(stale) = resumed.response(&roots, "1").unwrap() else {
            panic!("expected persisted candidate");
        };
        assert!(
            stale.open(&roots).is_err(),
            "cannot substitute a new file at the same path"
        );
        fs::remove_dir_all(fixture).unwrap();
    }
}
