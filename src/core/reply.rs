use super::{
    config::{ConversationConfig, ReplyConfig},
    error, io_error,
    store::{Job, Store, key},
};
use crate::domain::*;
use serde_json::{Value, json};
use std::{
    future::{Future, poll_fn},
    path::PathBuf,
    pin::pin,
    sync::mpsc::{self, Receiver, SyncSender},
    task::Poll,
    thread,
    time::{Duration, Instant},
};
use tokio::sync::watch;

// One active model job per runtime. Persist only its content-bound digest,
// never the trigger text, media locator or an additional copy of the reply.
pub(super) const DELIVERY_PERMIT: &str = "reply_delivery_permit";

pub(super) struct ReplySnapshot {
    revision: u64,
    trigger: Message,
    media: Vec<String>,
    latest: String,
}

pub(super) fn latest_digest(db: &Store, c: &Conversation) -> Result<String> {
    let latest = db.messages(&c.account_id, &c.id, 1, None, None)?.pop();
    Ok(key(&[&super::store::encode(&latest)?]))
}

impl ReplySnapshot {
    fn capture(db: &Store, c: &Conversation, trigger: Message) -> Result<Self> {
        Ok(Self {
            revision: db.control_revision()?,
            media: super::conversation_reply::media_digests(db, &trigger)?,
            // A later queued trigger must keep its own job. A correction that
            // arrived while this job was being reviewed invalidates this draft.
            latest: latest_digest(db, c)?,
            trigger,
        })
    }

    pub(super) fn check(&self, db: &Store, scope: &ConversationConfig) -> Result<()> {
        let _snapshot = db
            .conn
            .unchecked_transaction()
            .map_err(super::store::sql_error)?;
        let c = &scope.conversation;
        if db.control_revision()? != self.revision || db.control()? != "running" {
            return Err(model_error("E_MODEL_CANCELLED"));
        }
        let latest = db.config(&c.account_id, &c.id)?;
        let operation = key(&[&c.account_id, &c.id, &self.trigger.id]);
        if !scope.auto_reply
            || !latest.auto_reply
            || latest.reply != scope.reply
            || latest.conversation != *c
            || db.conversation(&c.account_id, &c.id)? != *c
            || latest.reply_generation != db.job_generation(&operation)?
            || latest.reply_generation != scope.reply_generation
        {
            return Err(model_error("E_REPLY_CONFIG_CHANGED"));
        }
        if db.message(&c.account_id, &c.id, &self.trigger.id)? != self.trigger
            || latest_digest(db, c)? != self.latest
            || super::conversation_reply::media_digests(db, &self.trigger)? != self.media
        {
            return Err(trigger_changed());
        }
        Ok(())
    }

    fn permit(&self, config: &ConversationConfig, reply: &str) -> Result<String> {
        Ok(key(&[
            &self.revision.to_string(),
            &config.reply_generation.to_string(),
            &super::store::encode(&config.conversation)?,
            &super::store::encode(&config.reply)?,
            &super::store::encode(&self.trigger)?,
            &super::store::encode(&self.media)?,
            &self.latest,
            reply,
        ]))
    }
}

fn trigger_changed() -> Diagnostic {
    error(
        "E_REPLY_TRIGGER_CHANGED",
        "model_context",
        "触发消息、会话最新消息或关联材料已变化，已弃用本次回复",
        "核对消息方向、正文与图片后再处理",
    )
}

/// Final, single-use check after capability discovery, immediately before adapter.send.
/// Only a live worker can authorize a full-model reply. A standalone draft cannot.
pub fn verify_delivery(db: &Store, request: &SendRequest) -> Result<()> {
    use rusqlite::{Transaction, TransactionBehavior, params};
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)
        .map_err(super::store::sql_error)?;
    let c = &request.conversation;
    let cfg = db.config(&c.account_id, &c.id)?;
    if !cfg.auto_reply
        || cfg.conversation != *c
        || !c.identity_verified
        || db.control()? != "running"
        || db.conversation(&c.account_id, &c.id)? != *c
        || request.operation_id != key(&[&c.account_id, &c.id, &request.in_reply_to])
        || db.job_generation(&request.operation_id)? != cfg.reply_generation
    {
        return Err(model_error("E_REPLY_CONFIG_CHANGED"));
    }
    if !matches!(cfg.reply, ReplyConfig::FullModel(_)) {
        // Legacy modes have no worker permit. CLI startup migrates a model
        // to FullModel and disables templates before running this lane.
        return Ok(());
    }
    let generation =
        i64::try_from(cfg.reply_generation).map_err(|_| model_error("E_REPLY_CONFIG_CHANGED"))?;
    let valid: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE operation=?1 AND account=?2 AND conversation=?3
         AND message=?4 AND state='sending' AND generation=?5 AND reply=?6)",
            params![
                request.operation_id,
                c.account_id,
                c.id,
                request.in_reply_to,
                generation,
                request.text
            ],
            |r| r.get(0),
        )
        .map_err(super::store::sql_error)?;
    if !valid {
        return Err(model_error("E_REPLY_CONFIG_CHANGED"));
    }
    let trigger = db.message(&c.account_id, &c.id, &request.in_reply_to)?;
    let permit = ReplySnapshot::capture(db, c, trigger)?.permit(&cfg, &request.text)?;
    if tx
        .execute(
            "DELETE FROM state WHERE key=?1 AND value=?2",
            params![DELIVERY_PERMIT, permit],
        )
        .map_err(super::store::sql_error)?
        != 1
    {
        if db.state(DELIVERY_PERMIT)?.is_none() {
            return Err(error(
                "E_REPLY_NO_PERMIT",
                "reply_delivery",
                "本次草稿没有有效投递许可，可能已被使用或取消",
                "核对原任务的投递状态，不要重复提交",
            ));
        }
        return Err(trigger_changed());
    }
    tx.commit().map_err(super::store::sql_error)
}

pub struct Prepared {
    pub job: Job,
    pub config: ConversationConfig,
    pub result: Result<String>,
    pub elapsed_ms: u128,
}
pub struct ReplyWorker {
    pub input: SyncSender<(Job, ConversationConfig)>,
    pub output: Receiver<Prepared>,
    cancel: watch::Sender<bool>,
    join: Option<thread::JoinHandle<()>>,
}
impl Drop for ReplyWorker {
    fn drop(&mut self) {
        self.cancel();
        let (dummy_tx, dummy_rx) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.input, dummy_tx));
        drop(dummy_rx);
        let (dummy_tx, dummy_rx) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.output, dummy_rx));
        drop(dummy_tx);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}
impl ReplyWorker {
    /// Terminal cancellation: interrupt HTTP and reject any later queued work.
    pub fn cancel(&self) {
        self.cancel.send_replace(true);
    }

    pub fn spawn(root: PathBuf) -> Result<Self> {
        let (input, rx) = mpsc::sync_channel::<(Job, ConversationConfig)>(1);
        let (tx, output) = mpsc::sync_channel(1);
        let (cancel, cancelled) = watch::channel(false);
        let join = thread::Builder::new()
            .name("wechat-model".into())
            .spawn(move || {
                loop {
                    let (job, config) = match rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(work) => work,
                        Err(mpsc::RecvTimeoutError::Timeout) if !*cancelled.borrow() => continue,
                        Err(_) => break,
                    };
                    let start = Instant::now();
                    let result = if *cancelled.borrow() {
                        Err(model_error("E_MODEL_CANCELLED"))
                    } else {
                        Store::open(&root).and_then(|db| {
                            generate_with_cancel(&db, &job, &config, Some(cancelled.clone()))
                        })
                    };
                    if tx
                        .send(Prepared {
                            job,
                            config,
                            result,
                            elapsed_ms: start.elapsed().as_millis(),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(io_error)?;
        Ok(Self {
            input,
            output,
            cancel,
            join: Some(join),
        })
    }
}
pub fn generate(db: &Store, job: &Job, config: &ConversationConfig) -> Result<String> {
    generate_with_cancel(db, job, config, None)
}

fn generate_with_cancel(
    db: &Store,
    job: &Job,
    config: &ConversationConfig,
    cancelled: Option<watch::Receiver<bool>>,
) -> Result<String> {
    if cancelled.as_ref().is_some_and(|signal| *signal.borrow()) {
        return Err(model_error("E_MODEL_CANCELLED"));
    }
    config.validate()?;
    if job.account_id != config.conversation.account_id
        || job.conversation_id != config.conversation.id
        || job.operation_id != key(&[&job.account_id, &job.conversation_id, &job.message_id])
    {
        return Err(error(
            "E_SCOPE_MISMATCH",
            "reply",
            "回复任务与配置范围不同",
            "停止任务并核对账号和会话",
        ));
    }
    if !config.conversation.identity_verified
        || db.conversation(&job.account_id, &job.conversation_id)? != config.conversation
    {
        return Err(error(
            "E_TARGET_UNKNOWN",
            "reply",
            "目标身份未确认或已发生变化，未调用模型",
            "核对账号与会话，重新选择后再处理",
        ));
    }
    let message = db.message(&job.account_id, &job.conversation_id, &job.message_id)?;
    if message.account_id != job.account_id
        || message.conversation_id != job.conversation_id
        || message.id != job.message_id
    {
        return Err(model_error("E_SCOPE_MISMATCH"));
    }
    if message.direction != Direction::Incoming
        || message
            .sender_id
            .as_deref()
            .is_none_or(|sender| sender.trim().is_empty() || sender == job.account_id)
    {
        return Err(error(
            "E_REPLY_DIRECTION",
            "reply",
            "只有明确的对方新消息可触发回复",
            "检查采集方向标记",
        ));
    }
    let snapshot = if cancelled.is_some() && matches!(config.reply, ReplyConfig::FullModel(_)) {
        let snapshot = ReplySnapshot::capture(db, &config.conversation, message.clone())?;
        snapshot.check(db, config)?;
        Some(snapshot)
    } else {
        None
    };
    match &config.reply {
        ReplyConfig::Template { text } => Ok(text.clone()),
        ReplyConfig::FullModel(c) => {
            let reply = super::conversation_reply::generate(
                db,
                &message,
                config,
                c,
                cancelled.clone(),
                snapshot.as_ref(),
                None,
            )?;
            if let Some(snapshot) = snapshot {
                snapshot.check(db, config)?;
                if cancelled.is_some_and(|signal| *signal.borrow()) {
                    return Err(model_error("E_MODEL_CANCELLED"));
                }
                db.set_state(DELIVERY_PERMIT, &snapshot.permit(config, &reply)?)?;
            }
            Ok(reply)
        }
        ReplyConfig::Model(c) => {
            if message.kind == MessageKind::Other {
                return Err(error(
                    "E_REPLY_KIND",
                    "reply",
                    "当前消息类型尚未解析，不支持模型回复",
                    "待支持该消息类型后再处理此任务",
                ));
            }
            let key = std::env::var(&c.api_key_env).map_err(|_| {
                error(
                    "E_MODEL_KEY",
                    "model_auth",
                    "配置的密钥环境变量不存在",
                    "在启动CLI的进程设置密钥环境变量；不将密钥写入配置或数据库",
                )
            })?;
            if key.is_empty() {
                return Err(error(
                    "E_MODEL_KEY",
                    "model_auth",
                    "密钥为空",
                    "设置有效密钥环境变量",
                ));
            }
            let mut messages = vec![json!({"role":"system","content":c.system_prompt})];
            // Explicit account/conversation scope. Only context up to this job is sent.
            if c.context_messages > 0 {
                for m in db
                    .context_before(
                        &job.account_id,
                        &job.conversation_id,
                        &message.id,
                        c.context_messages,
                    )?
                    .iter()
                {
                    // Image/Other text may be transport XML, not user-authored text.
                    // Preserve each message's place/role without claiming parsed content.
                    let text = match m.kind {
                        MessageKind::Image => Some("[此前的图片消息，图片未随本次请求附带。]"),
                        MessageKind::Other => Some("[此前的其他类型消息尚未解析。]"),
                        MessageKind::Text => m.text.as_deref(),
                    };
                    if let Some(text) = text {
                        if m.direction != Direction::Unknown {
                            messages.push(json!({"role":if m.direction==Direction::Outgoing{"assistant"}else{"user"},"content":truncate(text,16000)}));
                        }
                    }
                }
            }
            // Current image content is supplied only through the saved image bytes.
            // Never serialize its source XML, locator, or media credentials.
            let text = if message.kind == MessageKind::Image {
                "请理解这条图片消息并回复。"
            } else {
                message
                    .text
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
                    .ok_or_else(|| model_error("E_REPLY_TEXT_MISSING"))?
            };
            let mut content = vec![json!({"type":"text","text":truncate(text,32000)})];
            content.extend(super::conversation_reply::direct_images(
                db, &message, c.vision,
            )?);
            messages.push(json!({"role":"user","content":content}));
            let bytes = request_model(
                &c.endpoint,
                &key,
                &json!({"model":c.model,"messages":messages,"max_tokens":2048,"stream":false}),
                Duration::from_secs(c.timeout_seconds),
                cancelled,
            )?;
            let text = completed_answer(&bytes)?;
            if text.contains('\0') || text.chars().count() > c.max_reply_chars {
                return Err(model_error("E_MODEL_REPLY_LIMIT"));
            }
            Ok(text)
        }
    }
}

pub(super) fn request_model(
    endpoint: &str,
    key: &str,
    payload: &Value,
    timeout: Duration,
    cancelled: Option<watch::Receiver<bool>>,
) -> Result<Vec<u8>> {
    request_model_checked(endpoint, key, payload, timeout, cancelled, || Ok(()))
}

pub(super) fn request_key(model: &super::config::ModelConfig) -> Result<String> {
    if model.is_bundled() {
        model.validate()?;
        // The short-lived server creates its own secret after all scope checks.
        return Ok(String::new());
    }
    std::env::var(&model.api_key_env)
        .ok()
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| model_error("E_MODEL_KEY"))
}

pub(super) fn request_model_checked(
    endpoint: &str,
    key: &str,
    payload: &Value,
    timeout: Duration,
    cancelled: Option<watch::Receiver<bool>>,
    mut check: impl FnMut() -> Result<()>,
) -> Result<Vec<u8>> {
    #[cfg(windows)]
    if endpoint == super::config::ModelConfig::BUNDLED {
        if !key.is_empty() || payload["model"].as_str() != Some("wx-local-vl") {
            return Err(model_error("E_MODEL_CONFIG"));
        }
        check()?;
        let service = super::local_inference::acquire(cancelled.as_ref())?;
        service.check()?;
        check()?;
        let answer = exchange_model(
            service.endpoint(), service.key(), payload, timeout, cancelled,
            || { service.check()?; check() },
        )?;
        service.check()?;
        check()?;
        return Ok(answer);
    }
    exchange_model(endpoint, key, payload, timeout, cancelled, check)
}

// Classify a local 400 without keeping the response body or exposing any
// local prompt text. No retry: this layer also serves auto-replies.
fn context_failure(body: &[u8]) -> bool {
    let Ok(doc) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let err = &doc["error"];
    matches!(err["type"].as_str(), Some("exceed_context_size_error" | "context_length_exceeded"))
        || err["code"].as_str() == Some("context_length_exceeded")
        || err["n_prompt_tokens"].as_u64().zip(err["n_ctx"].as_u64())
            .is_some_and(|(requested, permitted)| permitted > 0 && requested > permitted)
}

fn exchange_model(
    endpoint: &str,
    key: &str,
    payload: &Value,
    timeout: Duration,
    cancelled: Option<watch::Receiver<bool>>,
    mut check: impl FnMut() -> Result<()>,
) -> Result<Vec<u8>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| model_error("E_MODEL_CLIENT"))?;
    runtime.block_on(async {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never());
        // A local archive request must not be routed through a configured proxy.
        let client = if is_literal_loopback(endpoint) {
            client.no_proxy()
        } else {
            client
        };
        let client = client.build().map_err(|_| model_error("E_MODEL_CLIENT"))?;
        let request = client.post(endpoint).bearer_auth(key).json(payload);
        let exchange = async {
            let mut response = request
                .send()
                .await
                .map_err(|_| model_error("E_MODEL_REQUEST"))?;
            if !response.status().is_success() {
                if is_literal_loopback(endpoint) && response.status().as_u16() == 400
                    && response.content_length().is_some_and(|n| n <= 8192)
                    && let Ok(body) = response.bytes().await
                    && context_failure(&body)
                {
                    return Err(model_error("E_MODEL_CONTEXT_LIMIT"));
                }
                return Err(model_error("E_MODEL_HTTP"));
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| model_error("E_MODEL_RESPONSE"))?
            {
                if chunk.len() > 256 * 1024 - bytes.len() {
                    return Err(model_error("E_MODEL_RESPONSE_LIMIT"));
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(bytes)
        };
        let mut exchange = pin!(exchange);
        let mut cancellation = pin!(wait_for_cancel(cancelled));
        let mut validity = tokio::time::interval(Duration::from_millis(250));
        validity.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // One deadline spans headers and the entire body. Dropping this future
        // also drops the in-flight request; no helper thread is detached.
        tokio::time::timeout(
            timeout,
            poll_fn(|cx| {
                if cancellation.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Err(model_error("E_MODEL_CANCELLED")));
                }
                if validity.poll_tick(cx).is_ready() {
                    check()?;
                }
                exchange.as_mut().poll(cx)
            }),
        )
        .await
        .map_err(|_| model_error("E_MODEL_TIMEOUT"))?
    })
}

pub(super) fn is_literal_loopback(endpoint: &str) -> bool {
    reqwest::Url::parse(endpoint).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.host_str().is_some_and(|host| {
                host.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
            })
    })
}

pub(super) fn completed_answer(raw: &[u8]) -> Result<String> {
    let response: Value =
        serde_json::from_slice(raw).map_err(|_| model_error("E_MODEL_RESPONSE"))?;
    let answer = &response["choices"][0];
    let message = &answer["message"];
    let complete_reply = answer["finish_reason"].as_str() == Some("stop")
        && response["choices"]
            .as_array()
            .is_some_and(|choices| choices.len() == 1)
        && message
            .get("role")
            .is_none_or(|v| v.as_str() == Some("assistant"))
        && message["tool_calls"].is_null()
        && message["function_call"].is_null()
        && message["refusal"].is_null()
        && response["error"].is_null();
    if !complete_reply {
        return Err(model_error("E_MODEL_INCOMPLETE"));
    }
    answer["message"]["content"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| model_error("E_MODEL_EMPTY"))
}

async fn wait_for_cancel(cancelled: Option<watch::Receiver<bool>>) {
    if let Some(mut signal) = cancelled {
        loop {
            if *signal.borrow_and_update() {
                return;
            }
            if signal.changed().await.is_err() {
                return;
            }
        }
    } else {
        std::future::pending::<()>().await;
    }
}

pub(super) fn model_error(code: &str) -> Diagnostic {
    match code {
        "E_MODEL_CONTEXT_LIMIT" => {
            return error(
                code,
                "model_context",
                "所需文字或图片超出单次模型容量，未完成本次处理",
                "请缩小本次查询范围。代回复需核对材料后重试，不自动删减上下文",
            );
        }
        "E_REPLY_MATERIAL_MISSING" | "E_REPLY_TEXT_MISSING" | "E_IMAGE_MISSING" => {
            return error(
                code,
                "model_context",
                "所需原文、图片或附件缺失，未生成可发送回复",
                "核对并补齐当前会话的材料后显式重试",
            );
        }
        "E_IMAGE_BINDING" | "E_IMAGE_INTEGRITY" | "E_MEDIA_PATH" => {
            return error(
                code,
                "model_media",
                "图片来源或内容校验失败，已停止本次回复",
                "核对关联并重新取得图片后显式重试",
            );
        }
        "E_REPLY_CONFIG_CHANGED" | "E_MODEL_CANCELLED" => {
            return error(
                code,
                "model_control",
                "任务已取消或授权已变化，未准许投递",
                "核对会话授权、控制状态及待处理任务",
            );
        }
        _ => {}
    }
    error(
        code,
        "model",
        "外部模型请求失败或响应不满足限制（不记录密钥、正文或响应体）",
        "检查端点、模型能力、凭证和网络；采集继续，失败任务须显式重试",
    )
}
fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}
