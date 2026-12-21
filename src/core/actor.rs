//! Bounded requests; COM/UI objects never leave their creating thread.
use super::{error, store::Store};
use crate::{
    adapter::{AdapterFactory, MediaFetcher, media_cancelled},
    domain::*,
};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread,
    time::Instant,
};

enum Request {
    Stop,
    Report(SyncSender<Result<AdapterReport>>),
    List(Option<String>, usize, SyncSender<Result<ConversationPage>>),
    Read(ReadRequest, SyncSender<Result<MessagePage>>),
    ArchiveRange(
        Conversation,
        std::ops::Range<i64>,
        Arc<AtomicBool>,
        SyncSender<Result<MessagePage>>,
    ),
    Media(Conversation, MediaRef, SyncSender<Result<MediaData>>),
    MediaReport(SyncSender<Result<AdapterReport>>),
    Send(SendRequest, SyncSender<Result<SendResult>>),
    AuthenticatedSource(SyncSender<Result<AuthenticatedSource>>),
    PrepareSend(Conversation, SyncSender<Result<SendObservationToken>>),
    ObserveSend(
        SendObservationToken,
        String,
        SyncSender<Result<SendObservation>>,
    ),
}
#[derive(Clone)]
pub struct AdapterClient {
    tx: SyncSender<Request>,
    _owner: Arc<AdapterOwner>,
    media: Arc<MediaLane>,
}
struct AdapterOwner {
    tx: SyncSender<Request>,
    join: Mutex<Option<thread::JoinHandle<()>>>,
    media: Arc<MediaLane>,
}
impl Drop for AdapterOwner {
    fn drop(&mut self) {
        let _ = self.media.shutdown();
        let _ = self.tx.send(Request::Stop);
        if let Ok(mut join) = self.join.lock() {
            if let Some(handle) = join.take() {
                let _ = handle.join();
            }
        }
    }
}
fn media_worker_error() -> Diagnostic {
    error(
        "E_MEDIA_WORKER",
        "media_worker",
        "独立图片worker创建失败或已退出；文字采集继续，图片保持待处理",
        "修复后重新运行，不回退到采集适配线程或无限重建worker",
    )
}
struct MediaLease(Arc<AtomicBool>);
impl Drop for MediaLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}
struct MediaRequest {
    conversation: Conversation,
    media: MediaRef,
    out: SyncSender<Result<MediaData>>,
    _lease: Arc<MediaLease>,
}
/// The lease covers fetching, the queued result, and the caller's persistence step.
pub struct MediaTask {
    result: Receiver<Result<MediaData>>,
    failed: Arc<AtomicBool>,
    _lease: Arc<MediaLease>,
}
impl MediaTask {
    pub fn try_result(&self) -> Result<Option<Result<MediaData>>> {
        match self.result.try_recv() {
            Ok(result) => Ok(Some(result)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.failed.store(true, Ordering::SeqCst);
                Err(media_worker_error())
            }
        }
    }
    fn wait(self) -> Result<MediaData> {
        self.result.recv().map_err(|_| {
            self.failed.store(true, Ordering::SeqCst);
            media_worker_error()
        })?
    }
}
struct MediaLane {
    tx: Mutex<Option<SyncSender<MediaRequest>>>,
    join: Mutex<Option<thread::JoinHandle<()>>>,
    cancelled: Arc<AtomicBool>,
    busy: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    unavailable: Option<Diagnostic>,
    legacy: bool,
}
impl MediaLane {
    fn new(fetcher: std::thread::Result<Option<Box<dyn MediaFetcher>>>) -> Self {
        let mut lane = Self {
            tx: Mutex::new(None),
            join: Mutex::new(None),
            cancelled: Arc::new(AtomicBool::new(false)),
            busy: Arc::new(AtomicBool::new(false)),
            failed: Arc::new(AtomicBool::new(false)),
            unavailable: None,
            legacy: false,
        };
        let mut fetcher = match fetcher {
            Ok(Some(fetcher)) => fetcher,
            Ok(None) => {
                lane.legacy = true;
                lane.unavailable = Some(error(
                    "E_BACKGROUND_MEDIA_UNAVAILABLE",
                    "media_worker",
                    "适配器没有独立后台图片能力；文字采集继续，图片保持待处理",
                    "使用显式history或images --retry；后台不能占用采集适配线程",
                ));
                return lane;
            }
            Err(_) => {
                lane.unavailable = Some(media_worker_error());
                return lane;
            }
        };
        let (tx, rx) = mpsc::sync_channel::<MediaRequest>(1);
        let cancelled = lane.cancelled.clone();
        match thread::Builder::new()
            .name("wechat-media".into())
            .spawn(move || {
                while let Ok(request) = rx.recv() {
                    let result = if cancelled.load(Ordering::SeqCst) {
                        Err(media_cancelled())
                    } else {
                        fetcher.fetch(&request.conversation, &request.media, &cancelled)
                    };
                    let result = if cancelled.load(Ordering::SeqCst) {
                        Err(media_cancelled())
                    } else {
                        result
                    };
                    let _ = request.out.send(result);
                }
            }) {
            Ok(handle) => {
                *lane.tx.get_mut().unwrap() = Some(tx);
                *lane.join.get_mut().unwrap() = Some(handle);
            }
            Err(_) => lane.unavailable = Some(media_worker_error()),
        }
        lane
    }
    fn status(&self) -> Result<()> {
        if let Some(d) = &self.unavailable {
            return Err(d.clone());
        }
        if self.failed.load(Ordering::SeqCst) {
            return Err(media_worker_error());
        }
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(media_cancelled());
        }
        Ok(())
    }
    fn submit(&self, conversation: Conversation, media: MediaRef) -> Result<Option<MediaTask>> {
        self.status()?;
        if self
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(None);
        }
        let lease = Arc::new(MediaLease(self.busy.clone()));
        let (out, result) = mpsc::sync_channel(1);
        let request = MediaRequest {
            conversation,
            media,
            out,
            _lease: lease.clone(),
        };
        let tx = self.tx.lock().unwrap();
        self.status()?;
        match tx
            .as_ref()
            .ok_or_else(media_worker_error)?
            .try_send(request)
        {
            Ok(()) => Ok(Some(MediaTask {
                result,
                failed: self.failed.clone(),
                _lease: lease,
            })),
            Err(TrySendError::Full(_)) => Ok(None),
            Err(TrySendError::Disconnected(_)) => {
                self.failed.store(true, Ordering::SeqCst);
                Err(media_worker_error())
            }
        }
    }
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.tx.lock().unwrap().take();
    }
    fn shutdown(&self) -> Result<()> {
        self.cancel();
        if let Some(handle) = self.join.lock().unwrap().take() {
            if handle.join().is_err() {
                self.failed.store(true, Ordering::SeqCst);
                return Err(media_worker_error());
            }
        }
        Ok(())
    }
}
impl Drop for MediaLane {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}
fn disconnected() -> Diagnostic {
    error(
        "E_ADAPTER_THREAD",
        "adapter_worker",
        "适配线程已退出",
        "查看适配诊断并重启；发送中断须保留unknown",
    )
}
pub fn require(
    report: &AdapterReport,
    c: &Conversation,
    capability: &Capability,
    stage: &str,
) -> Result<()> {
    if report.account_id.as_deref() != Some(c.account_id.as_str())
        || capability.support != Support::Supported
        || report.stable_identity.support != Support::Supported
        || report.minimized.support != Support::Supported
        || report.concurrent_use.support != Support::Supported
    {
        return Err(error(
            "E_CAPABILITY_REQUIRED",
            stage,
            "当前适配器未确认账号、稳定身份、最小化/人工同时使用或该操作能力",
            "查看doctor和适配器限制；不得自动降级为前台独占操作",
        )
        .for_conversation(&c.id));
    }
    Ok(())
}
impl AdapterClient {
    pub fn require_read(
        &self,
        report: &AdapterReport,
        c: &Conversation,
        capability: &Capability,
        stage: &str,
    ) -> Result<()> {
        require(report, c, capability, stage)
    }
    pub fn spawn(factory: AdapterFactory, root: PathBuf) -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel(8);
        let (ready, init) = mpsc::sync_channel(1);
        let handle = thread::Builder::new()
            .name("wechat-adapter".into())
            .spawn(move || {
                let mut adapter = match factory() {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                let db = match Store::open(&root) {
                    Ok(db) => db,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                let lane = MediaLane::new(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || adapter.background_media_fetcher(),
                )));
                if ready.send(Ok(lane)).is_err() {
                    return;
                }
                let mut cached_report: Option<AdapterReport> = None;
                while let Ok(request) = rx.recv() {
                    let start = Instant::now();
                    match request {
                        Request::Stop => break,
                        Request::Report(out) => {
                            let result = adapter.report();
                            if let Ok(report) = &result {
                                cached_report = Some(report.clone());
                            }
                            let _ = out.send(result);
                        }
                        Request::List(c, l, out) => {
                            let _ = out.send(adapter.list_conversations(c.as_deref(), l));
                        }
                        Request::Read(r, out) => {
                            let result = (|| {
                                if cached_report.is_none() {
                                    cached_report = Some(adapter.report()?);
                                }
                                let report = cached_report.as_ref().unwrap();
                                let cap = if r.mode == ReadMode::History {
                                    &report.full_history
                                } else {
                                    &report.incremental
                                };
                                require(report, &r.conversation, cap, "read_gate")?;
                                adapter.read_messages(&r)
                            })();
                            let _ = out.send(result);
                        }
                        Request::ArchiveRange(c, bounds, stop, out) => {
                            let result = (|| {
                                let report = adapter.report()?;
                                require(&report, &c, &report.full_history, "archive_range")?;
                                adapter.read_archive_range(&c, bounds, &stop)
                            })();
                            let _ = out.send(result);
                        }
                        Request::Media(c, m, out) => {
                            let result = (|| {
                                if cached_report.is_none() {
                                    cached_report = Some(adapter.report()?);
                                }
                                let report = cached_report.as_ref().unwrap();
                                require(report, &c, &report.images, "media_gate")?;
                                adapter.fetch_media(&c, &m)
                            })();
                            let _ = out.send(result);
                        }
                        Request::MediaReport(out) => {
                            let result = (|| {
                                if cached_report.is_none() {
                                    cached_report = Some(adapter.report()?);
                                }
                                Ok(cached_report.as_ref().unwrap().clone())
                            })();
                            let _ = out.send(result);
                        }
                        Request::Send(r, out) => {
                            let result = (|| {
                                let cfg =
                                    db.config(&r.conversation.account_id, &r.conversation.id)?;
                                if db.control()? != "running" || !cfg.auto_reply {
                                    return Err(error(
                                        "E_SEND_PAUSED",
                                        "send_gate",
                                        "发送前已暂停、停止或关闭回复，未尝试发送",
                                        "恢复后处理已持久保存任务",
                                    ));
                                }
                                let current = db
                                    .conversation(&r.conversation.account_id, &r.conversation.id)?;
                                if !current.identity_verified
                                    || current != r.conversation
                                    || !cfg.conversation.identity_verified
                                {
                                    return Err(error(
                                        "E_TARGET_UNKNOWN",
                                        "send_gate",
                                        "发送目标未可靠绑定，未尝试发送",
                                        "从真实列表刷新并重新选择目标",
                                    ));
                                }
                                let report = adapter.report()?;
                                require(&report, &current, &report.send, "send_gate")?;
                                let latest = db.config(&current.account_id, &current.id)?;
                                if db.control()? != "running" || !latest.auto_reply {
                                    return Err(error(
                                        "E_SEND_PAUSED",
                                        "send_gate",
                                        "能力核对期间已暂停或关闭回复，未尝试发送",
                                        "恢复后处理持久队列",
                                    ));
                                }
                                if r.operation_id
                                    != super::store::key(&[
                                        &current.account_id,
                                        &current.id,
                                        &r.in_reply_to,
                                    ])
                                    || db.job_generation(&r.operation_id)?
                                        != latest.reply_generation
                                    || latest.reply_generation != cfg.reply_generation
                                    || db.conversation(&current.account_id, &current.id)? != current
                                {
                                    return Err(error(
                                        "E_SEND_CONFIG_CHANGED",
                                        "send_gate",
                                        "回复任务已失效或配置在准备后变化，未尝试发送",
                                        "核对jobs；确定失败任务可显式retry",
                                    ));
                                }
                                super::reply::verify_delivery(&db, &r)?;
                                adapter.send(&r)
                            })();
                            let _ = out.send(result);
                        }
                        Request::AuthenticatedSource(out) => {
                            let _ = out.send(adapter.authenticated_source());
                        }
                        Request::PrepareSend(c, out) => {
                            let _ = out.send(adapter.prepare_send_observation(&c));
                        }
                        Request::ObserveSend(token, text, out) => {
                            let _ = out.send(adapter.observe_send(&token, &text));
                        }
                    }
                    let _ =
                        db.set_state("adapter_last_ms", &start.elapsed().as_millis().to_string());
                }
            })
            .map_err(super::io_error)?;
        let media = match init.recv() {
            Ok(Ok(lane)) => Arc::new(lane),
            Ok(Err(d)) => {
                let _ = handle.join();
                return Err(d);
            }
            Err(_) => {
                let _ = handle.join();
                return Err(disconnected());
            }
        };
        Ok(Self {
            _owner: Arc::new(AdapterOwner {
                tx: tx.clone(),
                join: Mutex::new(Some(handle)),
                media: media.clone(),
            }),
            tx,
            media,
        })
    }
    pub fn report(&self) -> Result<AdapterReport> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Request::Report(tx))
            .map_err(|_| disconnected())?;
        rx.recv().map_err(|_| disconnected())?
    }
    pub fn list(&self, c: Option<String>, l: usize) -> Result<ConversationPage> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Request::List(c, l, tx))
            .map_err(|_| disconnected())?;
        rx.recv().map_err(|_| disconnected())?
    }
    pub fn read(&self, r: ReadRequest) -> Result<MessagePage> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Request::Read(r, tx))
            .map_err(|_| disconnected())?;
        rx.recv().map_err(|_| disconnected())?
    }
    pub(crate) fn read_archive_range(
        &self,
        c: Conversation,
        bounds: std::ops::Range<i64>,
        stop: Arc<AtomicBool>,
    ) -> Result<MessagePage> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Request::ArchiveRange(c, bounds, stop, tx))
            .map_err(|_| disconnected())?;
        rx.recv().map_err(|_| disconnected())?
    }
    pub fn media(&self, c: Conversation, m: MediaRef) -> Result<MediaData> {
        if !self.media.legacy {
            self.media.status()?;
            let (out, result) = mpsc::sync_channel(1);
            self.tx
                .send(Request::MediaReport(out))
                .map_err(|_| disconnected())?;
            let report = result.recv().map_err(|_| disconnected())??;
            return self
                .try_media(&report, c, m)?
                .ok_or_else(|| {
                    error(
                        "E_MEDIA_BUSY",
                        "media_worker",
                        "已有图片请求正在处理或等待落库",
                        "等待该请求完成后重试",
                    )
                })?
                .wait();
        }
        // Explicit synchronous compatibility only. Background submission never uses it.
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Request::Media(c, m, tx))
            .map_err(|_| disconnected())?;
        rx.recv().map_err(|_| disconnected())?
    }
    pub fn background_media_status(&self) -> Result<()> {
        self.media.status()
    }
    pub fn try_media(
        &self,
        report: &AdapterReport,
        c: Conversation,
        m: MediaRef,
    ) -> Result<Option<MediaTask>> {
        require(report, &c, &report.images, "media_gate")?;
        self.media.submit(c, m)
    }
    pub fn cancel_media(&self) {
        self.media.cancel();
    }
    pub fn shutdown_media(&self) -> Result<()> {
        self.media.shutdown()
    }
    pub fn send(&self, r: SendRequest) -> Result<SendResult> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Request::Send(r, tx))
            .map_err(|_| disconnected())?;
        rx.recv().map_err(|_| disconnected())?
    }
    pub fn authenticated_source(&self) -> Result<AuthenticatedSource> {
        let (out, result) = mpsc::sync_channel(1);
        self.tx
            .send(Request::AuthenticatedSource(out))
            .map_err(|_| disconnected())?;
        result.recv().map_err(|_| disconnected())?
    }
    pub fn prepare_send_observation(&self, c: Conversation) -> Result<SendObservationToken> {
        let (out, result) = mpsc::sync_channel(1);
        self.tx
            .send(Request::PrepareSend(c, out))
            .map_err(|_| disconnected())?;
        result.recv().map_err(|_| disconnected())?
    }
    pub fn observe_send(
        &self,
        token: SendObservationToken,
        exact_text: String,
    ) -> Result<SendObservation> {
        let (out, result) = mpsc::sync_channel(1);
        self.tx
            .send(Request::ObserveSend(token, exact_text, out))
            .map_err(|_| disconnected())?;
        result.recv().map_err(|_| disconnected())?
    }
}
