//! Resolve explicit database server_id values using the existing local index.
//! No live database, process, UI, or key provider is consulted here.
use super::{error, hex, sql_error};
use crate::domain::{Diagnostic, Result};
use rusqlite::{Connection, OpenFlags, params};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::Path};

pub(super) fn index_binding(account: &str, root: &Path) -> String {
    hex(&Sha256::digest(
        format!("{account}\0{}", root.display()).as_bytes(),
    ))
}

fn invalid_index() -> Diagnostic {
    error(
        "SOURCE_SELECTION_INDEX",
        "selection",
        "本地消息索引与所选账号或来源目录不一致，无法确认选择",
        "核对原账号的归档及来源索引，不会自动同步或切换账号",
    )
}

fn unresolved() -> Diagnostic {
    error(
        "SOURCE_SELECTION_UNKNOWN",
        "selection",
        "部分消息没有唯一有效的来源记录，已停止整次导出",
        "核对会话和归档覆盖范围后重新选择",
    )
}

fn stale_index() -> Diagnostic {
    error(
        "SOURCE_SELECTION_STALE",
        "selection",
        "旧索引不能核实当前消息编号，请先同步该会话再导出",
        "仍可按归档消息 ID 导出",
    )
}

fn binding_matches(binding: &str, account: &str, root: &Path) -> bool {
    if binding == index_binding(account, root) {
        return true;
    }
    // The reader stored std::fs::canonicalize's verbatim Windows drive path.
    // Accept the equivalent configured drive path without opening the live source.
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = root.components().next()
        && matches!(prefix.kind(), std::path::Prefix::Disk(_))
    {
        let verbatim = format!(r"\\?\{}", root.display().to_string().replace('/', "\\"));
        return binding == index_binding(account, Path::new(&verbatim));
    }
    false
}

pub(crate) fn resolve_servers(
    cache: &Path,
    storage: &Path,
    account: &str,
    chat: &str,
    servers: &[String],
) -> Result<BTreeSet<String>> {
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .map_err(|_| invalid_index())?;
    let cache = cache.canonicalize().map_err(|_| invalid_index())?;
    if cache == project || !cache.starts_with(&project) {
        return Err(invalid_index());
    }
    let file = cache
        .join("source-index.sqlite")
        .canonicalize()
        .map_err(|_| invalid_index())?;
    if file.parent() != Some(cache.as_path()) {
        return Err(invalid_index());
    }
    let mut db =
        Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sql_error)?;
    let tx = db.transaction().map_err(sql_error)?;
    let (count, binding): (i64, Option<String>) = tx
        .query_row("SELECT count(*),min(id) FROM binding", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(sql_error)?;
    if count != 1 || !binding.is_some_and(|id| binding_matches(&id, account, storage)) {
        return Err(invalid_index());
    }
    let has_current: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('records') WHERE name='current_server')",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if !has_current {
        return Err(stale_index());
    }
    // servers retains historical aliases. A still-present record in this chat must
    // independently confirm the ID. Repeated shard copies of the same row are OK.
    let mut lookup = tx
        .prepare(
            "SELECT s.mid, a.server, b.mid, r.current_server FROM servers s
         JOIN records r ON r.talker=s.talker AND r.mid=s.mid
         LEFT JOIN alias_servers a ON a.alias=r.alias
         LEFT JOIN aliases b ON b.alias=r.alias
         WHERE s.talker=?1 AND s.server=?2",
        )
        .map_err(sql_error)?;
    let mut ids = BTreeSet::new();
    for server in servers {
        // Match the signed decimal i64 representation used by reader::message_id.
        // In particular, do not round through a JSON number or guess unsigned IDs.
        if !server
            .parse::<i64>()
            .is_ok_and(|n| n != 0 && n.to_string() == *server)
        {
            return Err(unresolved());
        }
        let mut rows = lookup.query(params![chat, server]).map_err(sql_error)?;
        let mut matched = None;
        while let Some(row) = rows.next().map_err(sql_error)? {
            let mid: String = row.get(0).map_err(sql_error)?;
            let historical: Option<String> = row.get(1).map_err(sql_error)?;
            let alias_mid: Option<String> = row.get(2).map_err(sql_error)?;
            let observed: Option<String> = row.get(3).map_err(sql_error)?;
            if alias_mid.as_ref() != Some(&mid)
                || !mid.starts_with("db:")
                || matched.as_ref().is_some_and(|old| old != &mid)
            {
                return Err(unresolved());
            }
            match observed.as_deref() {
                Some(value) if value == server && historical.as_deref() == Some(value) => {
                    matched = Some(mid)
                }
                Some("0") if historical.as_deref().is_some_and(|v| v == "0" || v == server) => {}
                None => return Err(stale_index()),
                _ => return Err(unresolved()),
            }
        }
        if !ids.insert(matched.ok_or_else(unresolved)?) {
            return Err(unresolved());
        }
    }
    Ok(ids)
}
