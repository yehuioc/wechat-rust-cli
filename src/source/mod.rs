//! Read-only metadata and selection support for existing archives.
pub mod discovery;
pub(crate) mod keys;
pub(crate) mod selection;
pub mod wxgf;
use crate::domain::Diagnostic;
pub(crate) fn error(code: &str, stage: &str, message: &str, recovery: &str) -> Diagnostic {
    Diagnostic::new(code, "database_source", stage, message, recovery)
}
pub(crate) fn sql_error(cause: rusqlite::Error) -> Diagnostic {
    let code = match cause {
        rusqlite::Error::SqliteFailure(e, _) => {
            format!("code={:?}, extended={}", e.code, e.extended_code)
        }
        rusqlite::Error::InvalidColumnType(..) => "column_type".into(),
        rusqlite::Error::QueryReturnedNoRows => "no_row".into(),
        _ => "schema_or_conversion".into(),
    };
    error(
        "SOURCE_SQLITE",
        "query",
        &format!("来源SQLite结构或内容读取失败：{code}"),
        "核对版本、来源完整性与字段支持；不将失败当作空历史",
    )
}
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
