//! The UIA adapter is created and used on one worker thread.
//! It intentionally has no Send/Sync bound: COM/UI objects must not cross threads.
use crate::domain::*;
use std::sync::atomic::AtomicBool;

/// Owned, independently usable media state. It must not retain UIA/COM objects
/// or borrow the collection adapter's database/cache ownership.
pub trait MediaFetcher: Send {
    /// Cancellation is cooperative: return `media_cancelled()` at safe
    /// boundaries and reap any child process before returning. The caller keeps
    /// an interrupted item pending; cancellation is not missing-media evidence.
    fn fetch(
        &mut self,
        conversation: &Conversation,
        media: &MediaRef,
        cancelled: &AtomicBool,
    ) -> Result<MediaData>;
}

pub fn media_cancelled() -> Diagnostic {
    Diagnostic::new(
        "E_MEDIA_CANCELLED",
        "media",
        "fetch",
        "图片处理已按停止请求取消，未标记为图片缺失",
        "重新运行后继续处理待完成图片",
    )
}

/// File transfer assistant is also allowed for scoped, non-sending reads.
pub(crate) fn archive_range_target(c: &Conversation) -> bool {
    c.identity_verified
        && !c.account_id.trim().is_empty()
        && !c.id.trim().is_empty()
        && match c.kind {
            ConversationKind::Friend | ConversationKind::Group => c.id != "filehelper",
            ConversationKind::Other => c.id == "filehelper",
        }
}

pub trait WeChatAdapter {
    fn report(&mut self) -> Result<AdapterReport>;
    fn list_conversations(
        &mut self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<ConversationPage>;
    fn read_messages(&mut self, request: &ReadRequest) -> Result<MessagePage>;
    /// One locally verified snapshot, with no history checkpoint or incremental
    /// observations. A normal history read may advance source-side watermarks.
    fn read_archive_range(
        &mut self,
        _conversation: &Conversation,
        _bounds: std::ops::Range<i64>,
        _cancelled: &AtomicBool,
    ) -> Result<MessagePage> {
        Err(Diagnostic::new(
            "E_RANGE_UNAVAILABLE", "adapter", "archive_range",
            "当前来源不支持独立的单次范围读取", "使用已配置并认证的本机数据库来源",
        ))
    }
    fn fetch_media(&mut self, conversation: &Conversation, media: &MediaRef) -> Result<MediaData>;
    /// An optional independent lane for background collection. Returning None
    /// does not authorize moving this adapter or its COM objects to a new thread.
    fn background_media_fetcher(&self) -> Option<Box<dyn MediaFetcher>> {
        None
    }
    /// Authenticate the configured source without granting a UI sending capability.
    fn authenticated_source(&mut self) -> Result<AuthenticatedSource> {
        Err(send_observation_unavailable())
    }
    /// Observe this source through its existing owning actor/cache. These methods
    /// must not advance collection cursors or create reply jobs.
    fn prepare_send_observation(
        &mut self,
        _conversation: &Conversation,
    ) -> Result<SendObservationToken> {
        Err(send_observation_unavailable())
    }
    fn observe_send(
        &mut self,
        _token: &SendObservationToken,
        _exact_text: &str,
    ) -> Result<SendObservation> {
        Err(send_observation_unavailable())
    }
    /// An error return guarantees no send was attempted. Once sending may have occurred,
    /// return SendResult::Unknown when delivery cannot be confirmed; never auto-retry it.
    fn send(&mut self, request: &SendRequest) -> Result<SendResult>;
}

fn send_observation_unavailable() -> Diagnostic {
    Diagnostic::new(
        "E_SEND_SOURCE_UNAVAILABLE",
        "source",
        "send_observation",
        "当前来源未提供认证身份与发送后记录观察能力",
        "使用已认证数据库来源；不能以界面方法返回替代发送证据",
    )
}

/// The factory can cross threads; the adapter it creates remains on its owning thread.
pub type AdapterFactory = Box<dyn FnOnce() -> Result<Box<dyn WeChatAdapter>> + Send>;

/// Owned by the sending worker. A checkpoint must be durably recorded and
/// admitted before the corresponding UI mutation is allowed to start.
pub trait SendGate {
    fn checkpoint(&mut self, phase: SendPhase) -> Result<()>;
    fn cancelled(&mut self) -> bool;
}

/// Created on its own worker; native COM objects never cross threads. This is
/// independent of the source adapter so a UI call cannot monopolize collection.
pub trait SendBackend {
    /// Static implementation boundary; no window access or gate activation.
    fn capability(&self) -> Capability;
    /// Always return the known side-effect and restoration boundary, including
    /// failures. A UI success alone must not manufacture a delivery receipt.
    fn send(
        &mut self,
        request: &SendRequest,
        binding: &SendBinding,
        gate: &mut dyn SendGate,
    ) -> SendAttemptOutcome;
}

pub type SendBackendFactory = Box<dyn FnOnce() -> Result<Box<dyn SendBackend>> + Send>;
