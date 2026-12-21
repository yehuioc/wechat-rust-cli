//! Process-local lifetime for the explicitly configured offline vision model.
//! No credentials, endpoints or model state are written to the user's configuration.
mod assets;
mod process;
mod readiness;
#[cfg(test)]
mod tests;

use super::{error, reply::model_error};
use crate::domain::{Diagnostic, Result};
use std::{
    net::{Ipv4Addr, TcpListener},
    sync::{Arc, Condvar, Mutex, TryLockError, Weak},
    thread,
    time::{Duration, Instant},
};
use tokio::sync::watch;

const ALIAS: &str = "wx-local-vl";
const IDLE: Duration = Duration::from_secs(45);
const START_LIMIT: Duration = Duration::from_secs(120);

fn failure(code: &str) -> Diagnostic {
    let message = match code {
        "E_MODEL_LOCAL_ASSETS" => "本机模型、投影文件或运行库缺失或校验失败",
        "E_MODEL_LOCAL_IDENTITY" => "无法确认本机模型服务的身份或监听地址",
        "E_MODEL_LOCAL_AUTH" => "本机模型服务未通过访问口令校验",
        "E_MODEL_LOCAL_TIMEOUT" => "本机模型未在启动时限内就绪",
        "E_MODEL_LOCAL_EXIT" => "本机模型服务已退出",
        _ => "本机模型服务启动失败",
    };
    error(
        code,
        "local_inference",
        message,
        "核对项目内的固定版本、可用内存和显存后重试",
    )
}

struct Budget<'a> {
    cancelled: Option<&'a watch::Receiver<bool>>,
    deadline: Instant,
}

impl Budget<'_> {
    fn check(&self) -> Result<()> {
        if self
            .cancelled
            .is_some_and(|c| *c.borrow() || c.has_changed().is_err())
        {
            return Err(model_error("E_MODEL_CANCELLED"));
        }
        if Instant::now() >= self.deadline {
            return Err(failure("E_MODEL_LOCAL_TIMEOUT"));
        }
        Ok(())
    }
}

struct Server {
    process: process::Child,
    assets: assets::Verified,
    port: u16,
    endpoint: String,
    key: String,
}

impl Server {
    fn start(budget: &Budget<'_>) -> Result<Self> {
        let assets = assets::verify(budget)?;
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|_| failure("E_MODEL_LOCAL_START"))?;
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let key = URL_SAFE_NO_PAD.encode(bytes);
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .map_err(|_| failure("E_MODEL_LOCAL_START"))?
            .port();
        budget.check()?;
        let process = process::launch(&assets, port, &key)?;
        let server = Self {
            process,
            assets,
            port,
            key,
            endpoint: format!("http://127.0.0.1:{port}/v1/chat/completions"),
        };
        readiness::wait(&server, budget)?;
        server.check()?;
        budget.check()?;
        Ok(server)
    }

    fn check(&self) -> Result<()> {
        if !self.process.listening(self.port)? {
            return Err(failure("E_MODEL_LOCAL_IDENTITY"));
        }
        // The executable, its dependencies and both model files remain locked
        // against writes and replacement for the lifetime of this process.
        self.assets.check()
    }
}

struct Active {
    server: Arc<Server>,
    users: usize,
    idle_since: Option<Instant>,
}

static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
static CHANGED: Condvar = Condvar::new();

pub(super) struct Lease(Arc<Server>);

impl Lease {
    pub(super) fn endpoint(&self) -> &str {
        &self.0.endpoint
    }
    pub(super) fn key(&self) -> &str {
        &self.0.key
    }
    pub(super) fn check(&self) -> Result<()> {
        self.0.check()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = active.as_mut()
            && Arc::ptr_eq(&slot.server, &self.0)
        {
            slot.users -= 1;
            if slot.users == 0 {
                slot.idle_since = Some(Instant::now());
                CHANGED.notify_one();
            }
        }
    }
}

// Exactly one waiter for the lifetime of each server. It never holds a job
// handle of its own, and a subsequent lease restarts the full idle interval.
fn retire(owner: Weak<Server>) {
    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let Some(slot) = active.as_ref() else { return };
        if !std::ptr::eq(owner.as_ptr(), Arc::as_ptr(&slot.server)) {
            return;
        }
        if let Some(last) = slot.idle_since {
            let remaining = IDLE.saturating_sub(last.elapsed());
            if remaining.is_zero() {
                *active = None;
                return;
            }
            active = CHANGED
                .wait_timeout(active, remaining)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        } else {
            active = CHANGED.wait(active).unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub(super) fn acquire(cancelled: Option<&watch::Receiver<bool>>) -> Result<Lease> {
    let budget = Budget {
        cancelled,
        deadline: Instant::now() + START_LIMIT,
    };
    // Serialize cold starts. Waiting callers can still observe their own pause or exit.
    let mut active = loop {
        budget.check()?;
        match ACTIVE.try_lock() {
            Ok(guard) => break guard,
            Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(40)),
            Err(TryLockError::Poisoned(_)) => return Err(failure("E_MODEL_LOCAL_START")),
        }
    };
    if let Some(slot) = active.as_mut() {
        match slot.server.check() {
            Ok(()) => {
                budget.check()?;
                slot.users += 1;
                slot.idle_since = None;
                return Ok(Lease(slot.server.clone()));
            }
            Err(e) if slot.users != 0 => return Err(e),
            Err(_) => {
                *active = None;
                CHANGED.notify_all();
            }
        }
    }
    let server = Arc::new(Server::start(&budget)?);
    let owner = Arc::downgrade(&server);
    thread::Builder::new()
        .name("wechat-model-idle".into())
        .spawn(move || retire(owner))
        .map_err(|_| failure("E_MODEL_LOCAL_START"))?;
    *active = Some(Active {
        server: server.clone(),
        users: 1,
        idle_since: None,
    });
    Ok(Lease(server))
}
