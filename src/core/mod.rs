pub mod actor;
#[cfg(windows)]
pub(crate) mod agenda_state;
pub mod cli;
pub mod config;
mod conversation_reply;
#[cfg(windows)]
mod export_summary;
#[cfg(windows)]
pub(crate) use export_summary::MAX_MANIFEST;
mod file_pickup;
#[cfg(windows)]
mod local_inference;
#[cfg(windows)]
mod pickup;
pub mod reply;
pub mod runtime;
pub mod sender;
pub mod store;
mod summary;
mod watch;

use crate::domain::Diagnostic;
pub(crate) fn error(code: &str, stage: &str, message: &str, recovery: &str) -> Diagnostic {
    Diagnostic::new(code, "core", stage, message, recovery)
}
pub(crate) fn io_error(e: std::io::Error) -> Diagnostic {
    let mut d = error(
        "E_IO",
        "local_io",
        &format!(
            "本地文件操作失败：kind={:?}, os={:?}",
            e.kind(),
            e.raw_os_error()
        ),
        "检查数据目录权限、空间与文件占用",
    );
    d.retryable = matches!(
        e.kind(),
        std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
    );
    d
}
pub(crate) fn json_error(_: serde_json::Error) -> Diagnostic {
    error(
        "E_JSON",
        "serialization",
        "本地配置或数据格式无效",
        "核对字段与版本；保留原数据后修复",
    )
}
pub(crate) mod archive_text;
