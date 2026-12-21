use super::{
    actor::{AdapterClient, MediaTask, require},
    config::ConversationConfig,
    error, io_error,
    reply::{Prepared, ReplyWorker},
    store::{MediaRecord, Store, key},
};
use crate::domain::*;
use fs2::FileExt;
use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    path::Path,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

mod range;
pub use range::archive_range;

pub fn register_shutdown(stop: &Arc<AtomicBool>) -> Result<()> {
    type Stops = Arc<Mutex<Vec<Weak<AtomicBool>>>>;
    static SIGNALS: OnceLock<Result<Stops>> = OnceLock::new();
    let registered = SIGNALS
        .get_or_init(|| {
            let stops: Stops = Arc::new(Mutex::new(Vec::new()));
            let handler = stops.clone();
            ctrlc::set_handler(move || {
                if let Ok(mut stops) = handler.lock() {
                    stops.retain(|weak| {
                        if let Some(stop) = weak.upgrade() {
                            stop.store(true, Ordering::SeqCst);
                            true
                        } else {
                            false
                        }
                    });
                }
            })
            .map_err(|_| {
                error(
                    "E_SIGNAL",
                    "run",
                    "无法安装停止处理器",
                    "使用stop命令请求停止",
                )
            })?;
            Ok(stops)
        })
        .as_ref()
        .map_err(Clone::clone)?;
    let mut stops = registered.lock().map_err(|_| {
        error(
            "E_SIGNAL",
            "run",
            "停止处理器状态不可用",
            "使用stop命令请求停止",
        )
    })?;
    stops.retain(|weak| weak.strong_count() > 0);
    stops.push(Arc::downgrade(stop));
    Ok(())
}

pub struct InstanceLock {
    _file: File,
}
impl InstanceLock {
    pub fn acquire(root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root).map_err(io_error)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("runtime.lock"))
            .map_err(io_error)?;
        file.try_lock_exclusive().map_err(|_| {
            error(
                "E_INSTANCE_RUNNING",
                "lock",
                "该数据目录已有运行实例",
                "使用status、pause、resume或stop控制已有实例",
            )
        })?;
        Ok(Self { _file: file })
    }
}
pub fn is_running(root: &Path) -> Result<bool> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("runtime.lock"))
        .map_err(io_error)?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(false),
        Err(e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.raw_os_error() == fs2::lock_contended_error().raw_os_error() =>
        {
            Ok(true)
        }
        Err(e) => Err(io_error(e)),
    }
}
fn list_account(report: &AdapterReport) -> Result<&str> {
    if report.lists.support != Support::Supported {
        return Err(error(
            "E_LIST_UNAVAILABLE",
            "list",
            "适配器尚不支持真实列表读取",
            "查看doctor诊断；不能用虚构名单替代",
        ));
    }
    report
        .account_id
        .as_deref()
        .filter(|a| !a.trim().is_empty())
        .ok_or_else(|| {
            error(
                "E_IDENTITY",
                "list",
                "列表来源未提供当前账号身份",
                "修复适配器账号绑定；空名单也必须绑定账号",
            )
        })
}
pub fn refresh_list(db: &mut Store, adapter: &AdapterClient) -> Result<Vec<Conversation>> {
    let report = adapter.report()?;
    db.set_state("adapter_report", &super::store::encode(&report)?)?;
    let account = list_account(&report)?;
    let mut cursor = None;
    let mut seen = HashSet::new();
    let mut conversations = HashMap::<String, Conversation>::new();
    let mut count = 0;
    let mut pages = 0;
    loop {
        let page = adapter.list(cursor.clone(), 200)?;
        count += page.conversations.len();
        pages += 1;
        // Bound staging, including a broken adapter returning infinitely many empty pages.
        if count > 1_000_000 || pages > 10_000 {
            return Err(error(
                "E_PAGE_NO_PROGRESS",
                "list",
                "列表分页超出合理范围，未替换上次名单",
                "修复分页根因，不截断名单冒充完整",
            ));
        }
        for d in &page.diagnostics {
            db.diagnostic(d)?;
        }
        if page.conversations.iter().any(|c| c.account_id != account) {
            return Err(error(
                "E_SCOPE_MISMATCH",
                "list",
                "列表与当前账号不一致",
                "修复适配器账号绑定",
            ));
        }
        for c in page.conversations {
            if c.id.trim().is_empty() {
                return Err(error(
                    "E_IDENTITY",
                    "list",
                    "列表包含空会话身份",
                    "修复适配器身份来源，保留上次完整名单",
                ));
            }
            if conversations
                .get(&c.id)
                .is_some_and(|previous| previous != &c)
            {
                return Err(error(
                    "E_IDENTITY",
                    "list",
                    "同次列表刷新中相同稳定ID对应的信息冲突",
                    "修复来源快照一致性后重新读取完整名单",
                ));
            }
            conversations.insert(c.id.clone(), c);
        }
        if page.complete {
            if page.next_cursor.is_some() {
                return Err(error(
                    "E_PAGE_NO_PROGRESS",
                    "list",
                    "列表已声明完整但仍提供继续游标",
                    "修复列表结束标记，保留上次完整名单",
                ));
            }
            break;
        }
        let next = page.next_cursor.ok_or_else(|| {
            error(
                "E_PAGE_NO_PROGRESS",
                "list",
                "列表尚未完整且缺少继续游标",
                "修复列表分页",
            )
        })?;
        if next.is_empty() || !seen.insert(next.clone()) {
            return Err(error(
                "E_PAGE_NO_PROGRESS",
                "list",
                "列表分页循环或超出合理范围",
                "修复分页根因，不重试相同页",
            ));
        }
        cursor = Some(next);
    }
    // A switched account (including an empty terminal page) cannot replace this roster.
    let final_report = adapter.report()?;
    if list_account(&final_report)? != account {
        return Err(error(
            "E_SCOPE_MISMATCH",
            "list",
            "列表读取期间当前账号发生变化",
            "重新确认账号后读取完整名单，保留上次结果",
        ));
    }
    let items: Vec<_> = conversations.into_values().collect();
    db.replace_conversation_list(account, &items)?;
    db.conversations(None)
}
pub fn collect_page(
    db: &mut Store,
    adapter: &AdapterClient,
    config: &ConversationConfig,
    mode: ReadMode,
    live: bool,
) -> Result<MessagePage> {
    let cp = db.checkpoint(&config.conversation, &mode)?;
    let start = Instant::now();
    let page = adapter.read(ReadRequest {
        conversation: config.conversation.clone(),
        mode: mode.clone(),
        cursor: cp.cursor.clone(),
        limit: 200,
    })?;
    let fetched = now_ms();
    db.commit_page(
        &config.conversation,
        &mode,
        cp.cursor.as_deref(),
        &page,
        live,
    )?;
    db.set_state("collect_last_ms", &start.elapsed().as_millis().to_string())?;
    db.set_state("save_last_ms", &(now_ms() - fetched).to_string())?;
    if let Some(ts) = page.messages.iter().filter_map(|m| m.timestamp_ms).max() {
        db.set_state(
            "observed_message_age_ms",
            &(now_ms() - ts).max(0).to_string(),
        )?;
    }
    for d in &page.diagnostics {
        db.diagnostic(d)?;
    }
    Ok(page)
}
pub fn collect_media(
    db: &Store,
    adapter: &AdapterClient,
    c: &Conversation,
    quota: usize,
) -> Result<()> {
    for m in db.pending_media(&c.account_id, &c.id, quota)? {
        let result = adapter.media(c.clone(), m.source.clone());
        persist_media(db, c, &m, result)?;
    }
    Ok(())
}
fn is_media_control_error(d: &Diagnostic) -> bool {
    matches!(
        d.code.as_str(),
        "E_MEDIA_CANCELLED" | "E_MEDIA_WORKER" | "E_BACKGROUND_MEDIA_UNAVAILABLE" | "E_MEDIA_BUSY"
    )
}
fn persist_media(
    db: &Store,
    c: &Conversation,
    m: &MediaRecord,
    result: Result<MediaData>,
) -> Result<()> {
    if let Err(d) = result.and_then(|data| db.save_media(c, &m.message_id, &m.source, &data)) {
        if is_media_control_error(&d) {
            return Err(d);
        }
        db.media_error(c, &m.message_id, &m.media.id, &d)?;
    }
    Ok(())
}

struct BackgroundMedia {
    pending: Option<(Conversation, MediaRecord, MediaTask)>,
    last: Option<(String, String)>,
    available: bool,
}
impl BackgroundMedia {
    fn new(db: &Store, adapter: &AdapterClient) -> Result<Self> {
        let available = match adapter.background_media_status() {
            Ok(()) => true,
            Err(d) => {
                db.diagnostic(&d)?;
                false
            }
        };
        Ok(Self {
            pending: None,
            last: None,
            available,
        })
    }
    fn tick(
        &mut self,
        db: &Store,
        adapter: &AdapterClient,
        report: &AdapterReport,
        configs: &[ConversationConfig],
    ) -> Result<()> {
        if let Some((_, _, task)) = &self.pending {
            match task.try_result() {
                Ok(None) => return Ok(()),
                Err(d) => {
                    self.pending.take();
                    self.available = false;
                    db.diagnostic(&d)?;
                }
                Ok(Some(result)) => {
                    let (c, m, _task) = self.pending.take().unwrap();
                    if let Some(d) = result.as_ref().err().filter(|d| is_media_control_error(d)) {
                        self.available = false;
                        if d.code != "E_MEDIA_CANCELLED" {
                            db.diagnostic(d)?;
                        }
                    } else if configs.iter().any(|cfg| {
                        cfg.conversation.account_id == c.account_id
                            && cfg.conversation.id == c.id
                            && has_background_tasks(cfg)
                    }) {
                        // Text collection may have revised the source during fetch. The
                        // main loop owns both writes: stale successes AND errors are ignored.
                        let current = db
                            .media(&c.account_id, &c.id, Some(&m.message_id))?
                            .into_iter()
                            .find(|current| current.media.id == m.media.id);
                        if current.is_some_and(|current| current.source == m.source) {
                            persist_media(db, &c, &m, result)?;
                        }
                    }
                }
            }
        }
        if !self.available {
            return Ok(());
        }
        let active: Vec<_> = configs
            .iter()
            .filter(|cfg| has_background_tasks(cfg))
            .collect();
        if active.is_empty() {
            return Ok(());
        }
        let start = self
            .last
            .as_ref()
            .and_then(|(account, id)| {
                active.iter().position(|cfg| {
                    &cfg.conversation.account_id == account && &cfg.conversation.id == id
                })
            })
            .map(|i| (i + 1) % active.len())
            .unwrap_or(0);
        for offset in 0..active.len() {
            let c = &active[(start + offset) % active.len()].conversation;
            let Some(m) = db
                .pending_media(&c.account_id, &c.id, 1)?
                .into_iter()
                .next()
            else {
                continue;
            };
            match adapter.try_media(report, c.clone(), m.source.clone()) {
                Ok(Some(task)) => {
                    self.last = Some((c.account_id.clone(), c.id.clone()));
                    self.pending = Some((c.clone(), m, task));
                }
                Ok(None) => {} // The single lease is still held; never queue another request.
                Err(d) if is_media_control_error(&d) => {
                    self.available = false;
                    db.diagnostic(&d)?;
                }
                Err(d) => {
                    self.last = Some((c.account_id.clone(), c.id.clone()));
                    persist_media(db, c, &m, Err(d))?;
                }
            }
            break;
        }
        Ok(())
    }
}
pub fn history(db: &mut Store, adapter: &AdapterClient, config: &ConversationConfig) -> Result<()> {
    let report = adapter.report()?;
    adapter.require_read(
        &report,
        &config.conversation,
        &report.full_history,
        "history",
    )?;
    // A completed backwards traversal does not cover messages added since it ended.
    if db
        .checkpoint(&config.conversation, &ReadMode::History)?
        .traversed_end
    {
        if report.incremental.support == Support::Supported {
            let mut seen = HashSet::new();
            loop {
                let p = collect_page(db, adapter, config, ReadMode::Incremental, false)?;
                if !p.has_more {
                    break;
                }
                if !seen.insert(p.next_cursor) {
                    return Err(error(
                        "E_PAGE_NO_PROGRESS",
                        "history_refresh",
                        "增量刷新游标循环",
                        "修复适配器分页",
                    ));
                }
            }
        } else {
            db.restart_history(&config.conversation)?;
        }
    }
    let mut seen = HashSet::new();
    loop {
        if db
            .checkpoint(&config.conversation, &ReadMode::History)?
            .complete
        {
            break;
        }
        let page = collect_page(db, adapter, config, ReadMode::History, false)?;
        collect_media(db, adapter, &config.conversation, 2)?;
        if !page.has_more {
            break;
        }
        if !seen.insert(page.next_cursor) {
            return Err(error(
                "E_PAGE_NO_PROGRESS",
                "history",
                "历史分页发生循环",
                "修复适配器分页后继续",
            ));
        }
    }
    while !db
        .pending_media(&config.conversation.account_id, &config.conversation.id, 1)?
        .is_empty()
    {
        collect_media(db, adapter, &config.conversation, 16)?;
    }
    if !db
        .checkpoint(&config.conversation, &ReadMode::History)?
        .complete
    {
        return Err(error(
            "E_HISTORY_INCOMPLETE",
            "history",
            "本次已发现记录及可处理媒体已保存，但来源未证明完整边界或仍有缺口",
            "查看coverage与images；磁盘可读范围不能证明客户端可加载范围已完整",
        ));
    }
    Ok(())
}
#[derive(Default)]
struct Progress {
    armed: bool,
    reply_enabled: bool,
    generation: u64,
    next_poll: i64,
    next_history: i64,
    history_failures: u32,
    incremental_failures: u32,
    history_failed: bool,
    incremental_failed: bool,
    history_seen: HashSet<Option<String>>,
    incremental_seen: HashSet<Option<String>>,
}
fn retry_at(d: &Diagnostic, failures: &mut u32, disabled: &mut bool) -> i64 {
    *failures += 1;
    if d.retryable && *failures <= 3 {
        now_ms() + (1_i64 << *failures) * 1000
    } else {
        *disabled = true;
        i64::MAX
    }
}

fn has_background_tasks(config: &ConversationConfig) -> bool {
    config.history_enabled
        || config.realtime
        || config.auto_reply
        || config.schedule_seconds.is_some()
}

pub fn run(db: &mut Store, adapter: AdapterClient, shutdown: Arc<AtomicBool>) -> Result<()> {
    let revision = db.control_revision()?;
    let lock = InstanceLock::acquire(&db.root)?;
    run_locked_at_revision(db, adapter, shutdown, lock, revision)
}
pub fn run_locked(
    db: &mut Store,
    adapter: AdapterClient,
    shutdown: Arc<AtomicBool>,
    _lock: InstanceLock,
) -> Result<()> {
    let revision = db.control_revision()?;
    run_locked_at_revision(db, adapter, shutdown, _lock, revision)
}
pub fn run_locked_at_revision(
    db: &mut Store,
    adapter: AdapterClient,
    shutdown: Arc<AtomicBool>,
    _lock: InstanceLock,
    revision: u64,
) -> Result<()> {
    if !db.configs()?.iter().any(has_background_tasks) {
        return Err(error(
            "E_NO_TASKS",
            "run",
            "没有已选择并启用的任务",
            "先执行list、select，然后用config启用历史、定时、实时或回复",
        ));
    }
    db.recover_sender()?;
    db.recover_jobs()?;
    let session = db.begin_sender_session("run", revision)?;
    db.set_state("pid", &std::process::id().to_string())?;
    let worker = match ReplyWorker::spawn(db.root.clone()) {
        Ok(worker) => worker,
        Err(d) => {
            db.end_sender_session(&session)?;
            return Err(d);
        }
    };
    let mut busy = false;
    let mut prepared: Option<Prepared> = None;
    let mut worker_available = true;
    let mut progress: HashMap<String, Progress> = HashMap::new();
    let report = match adapter.report() {
        Ok(report) => report,
        Err(d) => {
            db.end_sender_session(&session)?;
            return Err(d);
        }
    };
    db.set_state("adapter_report", &super::store::encode(&report)?)?;
    for d in &report.diagnostics {
        db.diagnostic(d)?;
    }
    let mut media = BackgroundMedia::new(db, &adapter)?;
    let mut heartbeat = 0;
    let outcome = (|| {
        while !shutdown.load(Ordering::SeqCst) {
            db.acknowledge_control()?;
            let control = db.control()?;
            if control == "stopping" || control == "stopped" {
                break;
            }
            if now_ms() - heartbeat >= 5000 {
                heartbeat = now_ms();
                db.set_state("heartbeat_ms", &heartbeat.to_string())?;
            }
            let configs = db.configs()?;
            for config in &configs {
                let c = &config.conversation;
                let p = progress.entry(key(&[&c.account_id, &c.id])).or_default();
                if config.auto_reply
                    && (!p.reply_enabled || p.generation != config.reply_generation)
                {
                    p.armed = false;
                    p.next_poll = 0;
                }
                p.generation = config.reply_generation;
                p.reply_enabled = config.auto_reply;
                if config.history_enabled
                    && !p.history_failed
                    && now_ms() >= p.next_history
                    && !db.checkpoint(c, &ReadMode::History)?.complete
                {
                    let result = adapter
                        .require_read(&report, c, &report.full_history, "history")
                        .and_then(|_| collect_page(db, &adapter, config, ReadMode::History, false));
                    match result {
                        Ok(page) => {
                            p.history_failures = 0;
                            if page.has_more && !p.history_seen.insert(page.next_cursor) {
                                p.history_failed = true;
                                db.diagnostic(
                                    &error(
                                        "E_PAGE_NO_PROGRESS",
                                        "history",
                                        "历史游标循环，已停止该会话历史任务",
                                        "修复适配器后重启",
                                    )
                                    .for_conversation(&c.id),
                                )?;
                            } else if !page.has_more
                                && !db.checkpoint(c, &ReadMode::History)?.complete
                            {
                                p.history_failed = true;
                                db.diagnostic(
                                    &error(
                                        "E_HISTORY_INCOMPLETE",
                                        "history",
                                        "分页已结束但历史边界或缺口未解决",
                                        "查看coverage并修复适配器后继续",
                                    )
                                    .for_conversation(&c.id),
                                )?;
                            }
                        }
                        Err(d) => {
                            p.next_history =
                                retry_at(&d, &mut p.history_failures, &mut p.history_failed);
                            db.diagnostic(&d.for_conversation(&c.id))?;
                        }
                    }
                }
                if !(config.realtime || config.auto_reply || config.schedule_seconds.is_some())
                    || p.incremental_failed
                    || now_ms() < p.next_poll
                {
                    continue;
                }
                let result = adapter
                    .require_read(&report, c, &report.incremental, "incremental")
                    .and_then(|_| {
                        collect_page(
                            db,
                            &adapter,
                            config,
                            ReadMode::Incremental,
                            p.armed && config.auto_reply,
                        )
                    });
                match result {
                    Ok(page) => {
                        p.incremental_failures = 0;
                        if page.has_more {
                            if !p.incremental_seen.insert(page.next_cursor) {
                                p.incremental_failed = true;
                                db.diagnostic(
                                    &error(
                                        "E_PAGE_NO_PROGRESS",
                                        "incremental",
                                        "增量游标循环，已停止该会话增量任务",
                                        "修复适配器后重启",
                                    )
                                    .for_conversation(&c.id),
                                )?;
                            }
                            p.next_poll = 0;
                        } else {
                            p.incremental_seen.clear();
                            p.armed = page.coverage.reached_end;
                            p.next_poll = now_ms()
                                + if config.realtime || config.auto_reply {
                                    1000
                                } else {
                                    config
                                        .schedule_seconds
                                        .unwrap_or(60)
                                        .min(i64::MAX as u64 / 1000)
                                        as i64
                                        * 1000
                                };
                        }
                        db.set_state(
                            &format!("boundary:{}", key(&[&c.account_id, &c.id])),
                            if p.armed { "live" } else { "catchup" },
                        )?;
                    }
                    Err(d) => {
                        p.next_poll =
                            retry_at(&d, &mut p.incremental_failures, &mut p.incremental_failed);
                        db.diagnostic(&d.for_conversation(&c.id))?;
                    }
                }
            }
            if shutdown.load(Ordering::SeqCst)
                || matches!(db.control()?.as_str(), "stopping" | "stopped")
            {
                break;
            }
            media.tick(db, &adapter, &report, &configs)?;
            if worker_available && prepared.is_none() {
                match worker.output.try_recv() {
                    Ok(p) => {
                        db.set_state("model_last_ms", &p.elapsed_ms.to_string())?;
                        prepared = Some(p);
                        busy = false;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    Err(_) => {
                        worker_available = false;
                        busy = false;
                        db.recover_generating_jobs()?;
                        db.diagnostic(&error(
                            "E_MODEL_WORKER",
                            "reply_worker",
                            "回复worker意外退出，已停回复但采集继续",
                            "重启回复worker以处理pending任务",
                        ))?;
                    }
                }
            }
            if db.control()? == "running" {
                if let Some(p) = prepared.take() {
                    finish(db, &adapter, p)?;
                }
                if worker_available && !busy {
                    if let Some(job) = db.ready_job()? {
                        let cfg = db.config(&job.account_id, &job.conversation_id)?;
                        if !cfg.auto_reply
                            || db.job_generation(&job.operation_id)? != cfg.reply_generation
                        {
                            db.job_state(
                                &job.operation_id,
                                "pending",
                                "cancelled",
                                None,
                                Some("E_REPLY_CONFIG_CHANGED"),
                            )?;
                        } else if let Err(d) = if !cfg.conversation.identity_verified {
                            Err(error(
                                "E_TARGET_UNKNOWN",
                                "reply_prepare",
                                "目标身份未确认，未调用模型或尝试发送",
                                "从真实来源刷新身份后显式retry",
                            ))
                        } else if matches!(&cfg.reply, super::config::ReplyConfig::FullModel(_)) {
                            // A verified target may produce a draft even while its delivery backend is unavailable.
                            Ok(())
                        } else {
                            require(&report, &cfg.conversation, &report.send, "reply_prepare")
                        } {
                            db.job_state(
                                &job.operation_id,
                                "pending",
                                "blocked",
                                None,
                                Some(&d.code),
                            )?;
                            db.diagnostic(&d.for_conversation(&cfg.conversation.id))?;
                        } else if db.job_state(
                            &job.operation_id,
                            "pending",
                            "generating",
                            None,
                            None,
                        )? {
                            match worker.input.try_send((job, cfg)) {
                                Ok(()) => busy = true,
                                Err(_) => {
                                    worker_available = false;
                                    db.recover_generating_jobs()?;
                                    db.diagnostic(&error(
                                        "E_MODEL_WORKER",
                                        "reply_queue",
                                        "回复worker不可用，采集继续",
                                        "重启后恢复未发送任务",
                                    ))?;
                                }
                            }
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    })();
    // Generating work is repeatable; sending work is not. A stopped worker cannot send.
    db.set_control("stopping")?;
    adapter.cancel_media();
    drop(media); // No cancelled/unfinished result is turned into a missing-media error.
    // Media is already cancelling while the reply worker cancels and joins its work.
    drop(worker);
    if let Err(d) = adapter.shutdown_media() {
        db.diagnostic(&d)?;
    }
    drop(adapter);
    db.recover_jobs()?;
    db.end_sender_session(&session)?;
    outcome
}
fn finish(db: &Store, adapter: &AdapterClient, p: Prepared) -> Result<()> {
    let id = &p.job.operation_id;
    let current = db.config(&p.job.account_id, &p.job.conversation_id)?;
    if !current.auto_reply || current.reply_generation != p.config.reply_generation {
        db.job_state(
            id,
            "generating",
            "cancelled",
            None,
            Some("E_CONFIG_CHANGED"),
        )?;
        return Ok(());
    }
    let text = match p.result {
        Ok(t) => t,
        Err(d) => {
            db.diagnostic(&d.clone().for_conversation(&p.job.conversation_id))?;
            db.job_state(id, "generating", "failed", None, Some(&d.code))?;
            return Ok(());
        }
    };
    if db.control()? != "running" {
        db.job_state(id, "generating", "pending", None, None)?;
        return Ok(());
    }
    if matches!(&current.reply, super::config::ReplyConfig::FullModel(_)) {
        let delivery = adapter.report().and_then(|report| {
            require(&report, &current.conversation, &report.send, "reply_delivery")
        });
        if let Err(d) = delivery {
            db.job_state(id, "generating", "blocked", Some(&text), Some(&d.code))?;
            db.diagnostic(&d.for_conversation(&p.job.conversation_id))?;
            return Ok(());
        }
    }
    if !db.job_state(id, "generating", "sending", Some(&text), None)? {
        return Ok(());
    }
    let r = SendRequest {
        operation_id: id.clone(),
        conversation: current.conversation,
        in_reply_to: p.job.message_id,
        text,
    };
    match adapter.send(r) {
        Ok(result) => {
            if result.operation_id != *id
                || (result.state == SendState::Confirmed && result.evidence.trim().is_empty())
            {
                db.job_state(id, "sending", "unknown", None, Some("E_SEND_EVIDENCE"))?;
            } else {
                let state = match result.state {
                    SendState::Confirmed => "confirmed",
                    SendState::Failed => "failed",
                    SendState::Unknown => "unknown",
                };
                db.job_state(id, "sending", state, None, Some(&result.evidence))?;
                if let Some(d) = result.diagnostic {
                    db.diagnostic(&d)?;
                }
            }
        }
        Err(d) => {
            let state = if d.code == "E_SEND_PAUSED" {
                "pending"
            } else if d.code == "E_ADAPTER_THREAD" {
                "unknown"
            } else {
                "failed"
            };
            db.job_state(id, "sending", state, None, Some(&d.code))?;
            db.diagnostic(&d)?;
        }
    }
    Ok(())
}
