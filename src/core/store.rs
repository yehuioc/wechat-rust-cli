use super::{
    config::{ConversationConfig, SourceConfig},
    error, io_error, json_error,
};
use crate::domain::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, FileControl, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
mod range;
mod selection;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
fn file_hash(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn write_media_blob(dir: &Path, bytes: &[u8], suffix: &str) -> Result<PathBuf> {
    let digest = format!("{:x}", Sha256::digest(bytes));
    let path = dir.join(format!("{digest}{suffix}"));
    if path.exists() && !fs::canonicalize(&path).map_err(io_error)?.starts_with(dir) {
        return Err(error(
            "E_MEDIA_PATH",
            "media",
            "媒体文件链接超出数据目录",
            "核对媒体目录文件关联",
        ));
    }
    if path.exists() && file_hash(&path).is_ok_and(|actual| actual == digest) {
        return Ok(path);
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|v| v.as_nanos())
        .unwrap_or(0);
    let temp = dir.join(format!("{digest}.{}.{nonce}.partial", std::process::id()));
    let write = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(io_error)?;
        use std::io::Write;
        file.write_all(bytes).map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
        drop(file);
        fs::rename(&temp, &path).map_err(io_error)
    })();
    if temp.exists() {
        let _ = fs::remove_file(&temp);
    }
    write?;
    Ok(path)
}

pub(crate) fn sql_error(e: rusqlite::Error) -> Diagnostic {
    let (detail, retryable) = match e {
        rusqlite::Error::SqliteFailure(code, _) => (
            format!("code={:?},extended={}", code.code, code.extended_code),
            matches!(
                code.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ),
        ),
        _ => (
            format!(
                "kind={}",
                match e {
                    rusqlite::Error::QueryReturnedNoRows => "not_found",
                    rusqlite::Error::InvalidColumnType(..) => "column_type",
                    _ => "sqlite_api",
                }
            ),
            false,
        ),
    };
    let mut d = error(
        "E_DATABASE",
        "sqlite",
        &format!("数据库操作失败：{detail}（不记录正文）"),
        "检查磁盘空间、数据库锁和数据目录权限；保留数据库后诊断",
    );
    d.retryable = retryable;
    d
}
pub fn encode<T: Serialize>(v: &T) -> Result<String> {
    serde_json::to_string(v).map_err(json_error)
}
fn decode<T: serde::de::DeserializeOwned>(v: &str) -> Result<T> {
    serde_json::from_str(v).map_err(json_error)
}
pub fn key(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
    }
    format!("{:x}", h.finalize())
}
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Checkpoint {
    pub cursor: Option<String>,
    pub complete: bool,
    #[serde(default)]
    pub traversed_end: bool,
    pub coverage: Coverage,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub operation_id: String,
    pub account_id: String,
    pub conversation_id: String,
    pub message_id: String,
    pub state: String,
    pub reply: Option<String>,
    pub detail: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct QueryCursor {
    account: String,
    conversation: String,
    message: String,
    order: i64,
    row: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    since: Option<i64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryPage {
    pub messages: Vec<Message>,
    pub next_cursor: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaRecord {
    pub account_id: String,
    pub conversation_id: String,
    pub message_id: String,
    /// Local acquisition result. Without a saved path its quality is always Missing.
    pub media: MediaRef,
    /// Source locator/expected quality, retained independently for fetching and upgrades.
    pub source: MediaRef,
    pub path: Option<PathBuf>,
    pub error: Option<String>,
    pub attempts: u32,
    pub next_attempt: i64,
    pub container: Option<ContainerRecord>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerRecord {
    pub path: PathBuf,
    pub sha256: String,
    pub format: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frames: Option<u32>,
    pub decoder_sha256: Option<String>,
    pub decode_error: Option<Diagnostic>,
    pub readable_is_derivative: bool,
}
pub struct Store {
    pub conn: Connection,
    pub root: PathBuf,
}
fn insert_message(tx: &rusqlite::Transaction<'_>, m: &Message) -> Result<usize> {
    tx.execute(
        "INSERT INTO messages VALUES(?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(account,conversation,id) DO NOTHING",
        params![m.account_id, m.conversation_id, m.id, m.timestamp_ms, m.sequence, encode(m)?, now_ms()],
    )
    .map_err(sql_error)
}

fn local_media(mut reference: MediaRef, path: Option<&str>, failure: Option<&str>) -> MediaRef {
    if path.is_none() {
        reference.quality = MediaQuality::Missing;
        reference.mime_type = None;
        reference.unavailable_reason = Some(
            failure
                .map(str::to_owned)
                .or(reference.unavailable_reason)
                .unwrap_or_else(|| "E_MEDIA_NOT_SAVED".into()),
        );
    }
    reference
}
fn upsert_conversations(tx: &rusqlite::Transaction<'_>, items: &[Conversation]) -> Result<()> {
    for c in items {
        if c.id.trim().is_empty() || c.account_id.trim().is_empty() {
            return Err(error(
                "E_IDENTITY",
                "list",
                "列表包含空身份",
                "修复适配器身份来源",
            ));
        }
        tx.execute("INSERT INTO conversations(account,id,name,json) VALUES(?1,?2,?3,?4) ON CONFLICT(account,id) DO UPDATE SET name=excluded.name,json=excluded.json",params![c.account_id,c.id,c.display_name,encode(c)?]).map_err(sql_error)?;
    }
    Ok(())
}
impl Store {
    pub(crate) fn open_read_only(root: &Path, timeout: Duration) -> Result<Self> {
        let root = root.canonicalize().map_err(io_error)?;
        let database = root.join("wechat.sqlite3").canonicalize().map_err(io_error)?;
        if !database.starts_with(&root) {
            return Err(error("E_DATA_BOUNDARY", "sqlite", "本地存档指向数据目录以外", "使用项目内的实际存档"));
        }
        let conn = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(sql_error)?;
        conn.busy_timeout(timeout).map_err(sql_error)?;
        let version: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(sql_error)?;
        if version < 3 {
            return Err(error("E_ARCHIVE_MIGRATION_REQUIRED", "sqlite", "本地存档需要升级", "使用当前版本微信 CLI 初始化存档"));
        }
        if version > 3 {
            return Err(error("E_SCHEMA_VERSION", "sqlite", "数据目录由更高版本创建", "使用兼容版本打开，不降级数据库"));
        }
        Ok(Self { conn, root })
    }

    pub(crate) fn open_for_query(root: &Path) -> Result<Self> {
        if root.join("wechat.sqlite3").try_exists().map_err(io_error)? {
            match Self::open_read_only(root, Duration::from_secs(3)) {
                Err(d) if d.code == "E_ARCHIVE_MIGRATION_REQUIRED" => {}
                result => return result,
            }
        }
        // First use and legacy migration retain the CLI's existing initialization behavior.
        drop(Self::open(root)?);
        Self::open_read_only(root, Duration::from_secs(3))
    }

    pub fn source_config(&self) -> Result<SourceConfig> {
        self.state("source_config")?
            .map(|v| decode(&v))
            .unwrap_or_else(|| Ok(SourceConfig::default()))
    }
    /// Acquires the instance lock; source settings and invalidation form one atomic change.
    pub fn save_source_config(&self, config: &SourceConfig) -> Result<()> {
        let _lock = super::runtime::InstanceLock::acquire(&self.root)?;
        self.save_source_config_locked(config)
    }
    /// Used by explicit key capture while its caller already holds this store's lock.
    pub(crate) fn save_source_config_locked(&self, config: &SourceConfig) -> Result<()> {
        config.validate()?;
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let old: Option<String> = tx
            .query_row(
                "SELECT value FROM state WHERE key='source_config'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql_error)?;
        let previous: SourceConfig = old
            .map(|v| decode(&v))
            .unwrap_or_else(|| Ok(SourceConfig::default()))?;
        let mut previous_read_source = previous.clone();
        let mut next_read_source = config.clone();
        if let SourceConfig::Database(c) = &mut previous_read_source {
            c.image_decoder = None;
        }
        if let SourceConfig::Database(c) = &mut next_read_source {
            c.image_decoder = None;
        }
        if previous_read_source != next_read_source {
            // Source cursors cannot be reused across a different DB root, key mapping or account.
            tx.execute("DELETE FROM checkpoints", [])
                .map_err(sql_error)?;
            tx.execute(
                "DELETE FROM state WHERE key LIKE 'boundary:%' OR key='adapter_report'",
                [],
            )
            .map_err(sql_error)?;
            tx.execute("UPDATE jobs SET state='unknown',detail='E_SOURCE_CHANGED_AFTER_SEND' WHERE state='sending'",[]).map_err(sql_error)?;
            tx.execute("UPDATE jobs SET state='cancelled',detail='E_SOURCE_CHANGED' WHERE state IN ('pending','generating','blocked')",[]).map_err(sql_error)?;
            tx.execute("UPDATE config SET json=json_set(json,'$.reply_generation',COALESCE(json_extract(json,'$.reply_generation'),0)+1)",[]).map_err(sql_error)?;
        }
        if previous != *config {
            tx.execute("INSERT INTO state VALUES('source_config',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[encode(config)?]).map_err(sql_error)?;
        }
        tx.commit().map_err(sql_error)
    }
    pub fn open(root: &Path) -> Result<Self> {
        fs::create_dir_all(root).map_err(io_error)?;
        let root = fs::canonicalize(root).map_err(io_error)?;
        let mut conn = Connection::open(root.join("wechat.sqlite3")).map_err(sql_error)?;
        conn.busy_timeout(Duration::from_secs(3))
            .map_err(sql_error)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA journal_size_limit=0;",
        )
        .map_err(sql_error)?;
        // Keep WAL sidecars available for readers without directory write access.
        // SQLite may truncate checkpointed frames on close; uncheckpointed commits stay visible.
        let mut keep_wal = 1;
        conn.file_control(rusqlite::DEFAULT_NAME, FileControl::PersistWal(&mut keep_wal))
            .map_err(sql_error)?;
        // Schema and legacy roster seeding share a transaction. Another opener must see
        // either the old schema or the completed migration, never a half-seeded roster.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let version: u32 = tx
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(sql_error)?;
        if version > 3 {
            return Err(error(
                "E_SCHEMA_VERSION",
                "sqlite",
                "数据目录由更高版本创建",
                "使用兼容版本打开，不降级数据库",
            ));
        }
        tx.execute_batch("
        CREATE TABLE IF NOT EXISTS conversations(account TEXT NOT NULL,id TEXT NOT NULL,name TEXT NOT NULL,json TEXT NOT NULL,PRIMARY KEY(account,id));
        CREATE TABLE IF NOT EXISTS conversation_roster(account TEXT NOT NULL,id TEXT NOT NULL,PRIMARY KEY(account,id),FOREIGN KEY(account,id) REFERENCES conversations(account,id));
        CREATE TABLE IF NOT EXISTS config(account TEXT NOT NULL,conversation TEXT NOT NULL,json TEXT NOT NULL,PRIMARY KEY(account,conversation));
        CREATE TABLE IF NOT EXISTS messages(account TEXT NOT NULL,conversation TEXT NOT NULL,id TEXT NOT NULL,ts INTEGER,seq INTEGER,json TEXT NOT NULL,observed INTEGER NOT NULL,PRIMARY KEY(account,conversation,id));
        CREATE INDEX IF NOT EXISTS message_order ON messages(account,conversation,seq,ts,observed);
        CREATE INDEX IF NOT EXISTS message_read_order ON messages(account,conversation,COALESCE(seq,ts,observed));
        CREATE TABLE IF NOT EXISTS incremental_seen(account TEXT NOT NULL,conversation TEXT NOT NULL,message TEXT NOT NULL,PRIMARY KEY(account,conversation,message));
        CREATE TABLE IF NOT EXISTS checkpoints(account TEXT NOT NULL,conversation TEXT NOT NULL,mode TEXT NOT NULL,json TEXT NOT NULL,PRIMARY KEY(account,conversation,mode));
        CREATE TABLE IF NOT EXISTS media(account TEXT NOT NULL,conversation TEXT NOT NULL,message TEXT NOT NULL,id TEXT NOT NULL,json TEXT NOT NULL,path TEXT,error TEXT,source_json TEXT NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,next_attempt INTEGER NOT NULL DEFAULT 0,created INTEGER NOT NULL,PRIMARY KEY(account,conversation,message,id));
        CREATE TABLE IF NOT EXISTS media_containers(account TEXT NOT NULL,conversation TEXT NOT NULL,message TEXT NOT NULL,id TEXT NOT NULL,json TEXT NOT NULL,PRIMARY KEY(account,conversation,message,id),FOREIGN KEY(account,conversation,message,id) REFERENCES media(account,conversation,message,id));
        CREATE INDEX IF NOT EXISTS media_queue ON media(account,conversation,next_attempt,attempts);
        CREATE INDEX IF NOT EXISTS media_pending_queue ON media(account,conversation,created) WHERE next_attempt>=0 AND attempts<3;
        CREATE TABLE IF NOT EXISTS jobs(operation TEXT PRIMARY KEY,account TEXT NOT NULL,conversation TEXT NOT NULL,message TEXT NOT NULL,state TEXT NOT NULL,reply TEXT,detail TEXT,created INTEGER NOT NULL,generation INTEGER NOT NULL,UNIQUE(account,conversation,message));
        CREATE INDEX IF NOT EXISTS job_pending ON jobs(state,created);
        CREATE TABLE IF NOT EXISTS state(key TEXT PRIMARY KEY,value TEXT NOT NULL);
        INSERT OR IGNORE INTO state VALUES('control','stopped');
        CREATE TABLE IF NOT EXISTS diagnostics(id INTEGER PRIMARY KEY,at INTEGER NOT NULL,json TEXT NOT NULL);").map_err(sql_error)?;
        if version < 2 {
            // Preserve the legacy cache once, without inventing evidence of a successful
            // full refresh. Subsequent opens must not resurrect retired identities.
            tx.execute(
                "INSERT INTO conversation_roster(account,id) SELECT account,id FROM conversations",
                [],
            )
            .map_err(sql_error)?;
        }
        if version < 3 {
            tx.pragma_update(None, "user_version", 3)
                .map_err(sql_error)?;
        }
        tx.commit().map_err(sql_error)?;
        Ok(Self { conn, root })
    }
    /// Saves known identities only. List membership is published by a complete refresh.
    pub fn save_conversations(&mut self, items: &[Conversation]) -> Result<()> {
        let tx = self.conn.transaction().map_err(sql_error)?;
        upsert_conversations(&tx, items)?;
        tx.commit().map_err(sql_error)
    }
    /// Publish one fully validated account snapshot, retaining all historical identities.
    pub(crate) fn replace_conversation_list(
        &mut self,
        account: &str,
        items: &[Conversation],
    ) -> Result<()> {
        if account.trim().is_empty() || items.iter().any(|c| c.account_id != account) {
            return Err(error(
                "E_SCOPE_MISMATCH",
                "list",
                "名单快照缺少账号或混入其他账号",
                "修复适配器账号绑定，保留上次完整名单",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        upsert_conversations(&tx, items)?;
        tx.execute(
            "DELETE FROM conversation_roster WHERE account=?1",
            [account],
        )
        .map_err(sql_error)?;
        for c in items {
            tx.execute(
                "INSERT INTO conversation_roster(account,id) VALUES(?1,?2)",
                params![account, c.id],
            )
            .map_err(sql_error)?;
        }
        tx.execute("INSERT INTO state VALUES('list_complete_at',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [now_ms().to_string()]).map_err(sql_error)?;
        tx.commit().map_err(sql_error)
    }
    /// Current selectable roster; stable-ID lookup deliberately uses the identity table.
    pub fn conversations(&self, search: Option<&str>) -> Result<Vec<Conversation>> {
        let mut stmt = self
            .conn
            .prepare("SELECT c.json FROM conversations c JOIN conversation_roster r ON r.account=c.account AND r.id=c.id ORDER BY c.account,c.name,c.id")
            .map_err(sql_error)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(sql_error)?;
        let mut out = Vec::new();
        for row in rows {
            let c: Conversation = decode(&row.map_err(sql_error)?)?;
            if search.is_none_or(|s| {
                c.display_name.to_lowercase().contains(&s.to_lowercase()) || c.id.contains(s)
            }) {
                out.push(c);
            }
        }
        Ok(out)
    }
    pub fn conversation(&self, account: &str, id: &str) -> Result<Conversation> {
        let s: Option<String> = self
            .conn
            .query_row(
                "SELECT json FROM conversations WHERE account=?1 AND id=?2",
                params![account, id],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql_error)?;
        decode(&s.ok_or_else(|| {
            error(
                "E_TARGET_UNKNOWN",
                "select",
                "未从真实列表取得该会话",
                "先执行list刷新，再按账号和稳定ID选择",
            )
        })?)
    }
    pub fn save_config(&self, c: &ConversationConfig) -> Result<()> {
        self.save_config_checked(c, None)
    }
    pub(super) fn save_config_checked(
        &self,
        c: &ConversationConfig,
        expected: Option<&ConversationConfig>,
    ) -> Result<()> {
        c.validate()?;
        // Only identities already obtained through list refresh may be configured.
        self.conversation(&c.conversation.account_id, &c.conversation.id)?;
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let old: Option<String> = tx
            .query_row(
                "SELECT json FROM config WHERE account=?1 AND conversation=?2",
                params![c.conversation.account_id, c.conversation.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql_error)?;
        let old: Option<ConversationConfig> = old.map(|s| decode(&s)).transpose()?;
        if let Some(expected) = expected {
            let identity = self.conversation(&c.conversation.account_id, &c.conversation.id)?;
            if !identity.identity_verified || identity != c.conversation
                || old.as_ref().map_or_else(
                    || &ConversationConfig::new(identity) != expected,
                    |prior| prior != expected,
                )
            {
                return Err(error(
                    "E_CONFIG_CHANGED",
                    "config",
                    "会话身份或配置已经改变，未覆盖",
                    "刷新已核实的会话和模型状态后重试",
                ));
            }
        }
        let mut saved = c.clone();
        saved.reply_generation = match old {
            Some(ref old)
                if old.auto_reply == c.auto_reply
                    && old.reply == c.reply
                    && old.conversation == c.conversation =>
            {
                old.reply_generation
            }
            Some(old) => old.reply_generation.saturating_add(1),
            None => 1,
        };
        tx.execute("INSERT INTO config VALUES(?1,?2,?3) ON CONFLICT(account,conversation) DO UPDATE SET json=excluded.json",params![c.conversation.account_id,c.conversation.id,encode(&saved)?]).map_err(sql_error)?;
        tx.commit().map_err(sql_error)
    }
    pub fn configs(&self) -> Result<Vec<ConversationConfig>> {
        let mut stmt = self
            .conn
            .prepare("SELECT json FROM config ORDER BY account,conversation")
            .map_err(sql_error)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(sql_error)?;
        rows.map(|r| decode(&r.map_err(sql_error)?)).collect()
    }
    pub(crate) fn upgrade_reply_modes(&self) -> Result<()> {
        // Perform one atomic migration while the archive runtime lock is held.
        self.conn.execute(
            "UPDATE config SET json=json_set(json,'$.auto_reply',json(CASE WHEN json_extract(json,'$.reply.mode')='model' AND json_extract(json,'$.auto_reply')=1 THEN 'true' ELSE 'false' END),'$.reply.mode',CASE WHEN json_extract(json,'$.reply.mode')='model' THEN 'full_model' ELSE 'template' END,'$.reply_generation',COALESCE(json_extract(json,'$.reply_generation'),0)+1)
             WHERE json_extract(json,'$.reply.mode')='model' OR (json_extract(json,'$.reply.mode')='template' AND json_extract(json,'$.auto_reply')=1)",
            [],
        ).map_err(sql_error)?;
        Ok(())
    }
    pub fn config(&self, a: &str, c: &str) -> Result<ConversationConfig> {
        let s: Option<String> = self
            .conn
            .query_row(
                "SELECT json FROM config WHERE account=?1 AND conversation=?2",
                params![a, c],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql_error)?;
        match s {
            Some(s) => decode(&s),
            None => Ok(ConversationConfig::new(self.conversation(a, c)?)),
        }
    }
    pub fn checkpoint(&self, c: &Conversation, mode: &ReadMode) -> Result<Checkpoint> {
        let s: Option<String> = self
            .conn
            .query_row(
                "SELECT json FROM checkpoints WHERE account=?1 AND conversation=?2 AND mode=?3",
                params![c.account_id, c.id, encode(mode)?],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql_error)?;
        s.map(|s| decode(&s))
            .unwrap_or_else(|| Ok(Checkpoint::default()))
    }
    pub fn restart_history(&self, c: &Conversation) -> Result<()> {
        self.conn
            .execute(
                "DELETE FROM checkpoints WHERE account=?1 AND conversation=?2 AND mode=?3",
                params![c.account_id, c.id, encode(&ReadMode::History)?],
            )
            .map_err(sql_error)?;
        Ok(())
    }
    /// A page, its cursor and each eligible incoming reply job share one short transaction.
    pub fn commit_page(
        &mut self,
        c: &Conversation,
        mode: &ReadMode,
        expected: Option<&str>,
        page: &MessagePage,
        live: bool,
    ) -> Result<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let old_json: Option<String> = tx
            .query_row(
                "SELECT json FROM checkpoints WHERE account=?1 AND conversation=?2 AND mode=?3",
                params![c.account_id, c.id, encode(mode)?],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql_error)?;
        let old: Checkpoint = old_json
            .map(|j| decode(&j))
            .unwrap_or_else(|| Ok(Checkpoint::default()))?;
        if old.cursor.as_deref() != expected {
            return Err(error(
                "E_CURSOR_CONFLICT",
                "commit",
                "读取进度已被其他操作推进",
                "重新读取当前游标",
            ));
        }
        let page_ids = page
            .messages
            .iter()
            .map(|m| m.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        let backfill = page
            .backfill_ids
            .iter()
            .map(String::as_str)
            .collect::<std::collections::HashSet<_>>();
        if backfill.iter().any(|id| !page_ids.contains(id)) {
            return Err(error(
                "E_BACKFILL_SCOPE",
                "commit",
                "历史补齐标记引用了本页以外的消息，整页回滚",
                "修复来源backfill_ids与当前页消息的一致性",
            ));
        }
        if page.has_more && (page.next_cursor.is_none() || page.next_cursor.as_deref() == expected)
        {
            return Err(error(
                "E_PAGE_NO_PROGRESS",
                "pagination",
                "分页仍有后续但游标未推进",
                "修复适配器分页根因后重新启动；不循环重试",
            ));
        }
        let mut coverage = old.coverage;
        coverage.oldest_timestamp_ms = match (
            coverage.oldest_timestamp_ms,
            page.coverage.oldest_timestamp_ms,
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        coverage.newest_timestamp_ms = match (
            coverage.newest_timestamp_ms,
            page.coverage.newest_timestamp_ms,
        ) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        coverage.reached_start |= page.coverage.reached_start;
        coverage.reached_end |= page.coverage.reached_end;
        for gap in &page.coverage.gaps {
            if !coverage.gaps.contains(gap) {
                coverage.gaps.push(gap.clone());
            }
        }
        let complete = !page.has_more
            && coverage.gaps.is_empty()
            && coverage.reached_end
            && (*mode == ReadMode::Incremental || coverage.reached_start);
        let cp = Checkpoint {
            cursor: page.next_cursor.clone().or(old.cursor),
            complete,
            traversed_end: !page.has_more,
            coverage,
        };
        let mut inserted = 0;
        for m in &page.messages {
            if m.id.is_empty() || m.account_id != c.account_id || m.conversation_id != c.id {
                return Err(error(
                    "E_SCOPE_MISMATCH",
                    "commit",
                    "适配器返回了其他会话、账号或空消息身份",
                    "修复适配器，当前页与游标均未提交",
                )
                .for_conversation(&c.id));
            }
            inserted += insert_message(&tx, m)?;
            // Enrichment from overlapping reads is useful; identity and reply dedup remain stable.
            tx.execute("UPDATE messages SET json=?4,ts=COALESCE(?5,ts),seq=COALESCE(?6,seq) WHERE account=?1 AND conversation=?2 AND id=?3",params![m.account_id,m.conversation_id,m.id,encode(m)?,m.timestamp_ms,m.sequence]).map_err(sql_error)?;
            for media in &m.media {
                let missing = local_media(media.clone(), None, None);
                // -2 is an unqueued preview reference. Only regular collection
                // or an explicit media retry should activate it.
                tx.execute("INSERT INTO media(account,conversation,message,id,json,path,error,source_json,created) VALUES(?1,?2,?3,?4,?5,NULL,NULL,?6,?7) ON CONFLICT(account,conversation,message,id) DO UPDATE SET json=CASE WHEN path IS NOT NULL THEN json WHEN source_json!=excluded.source_json THEN excluded.json ELSE json_set(excluded.json,'$.unavailable_reason',COALESCE(error,json_extract(excluded.json,'$.unavailable_reason'))) END,error=CASE WHEN source_json!=excluded.source_json THEN NULL ELSE error END,source_json=excluded.source_json,next_attempt=CASE WHEN next_attempt=-2 OR source_json!=excluded.source_json THEN 0 ELSE next_attempt END,attempts=CASE WHEN source_json!=excluded.source_json THEN 0 ELSE attempts END",params![m.account_id,m.conversation_id,m.id,media.id,encode(&missing)?,encode(media)?,now_ms()]).map_err(sql_error)?;
            }
            let first_incremental = if *mode == ReadMode::Incremental {
                tx.execute(
                    "INSERT OR IGNORE INTO incremental_seen VALUES(?1,?2,?3)",
                    params![c.account_id, c.id, m.id],
                )
                .map_err(sql_error)?
                    > 0
            } else {
                false
            };
            if live
                && !backfill.contains(m.id.as_str())
                && first_incremental
                && m.direction == Direction::Incoming
                && matches!(m.kind, MessageKind::Text | MessageKind::Image)
            {
                tx.execute("INSERT OR IGNORE INTO jobs VALUES(?1,?2,?3,?4,'pending',NULL,NULL,?5,COALESCE((SELECT json_extract(json,'$.reply_generation') FROM config WHERE account=?2 AND conversation=?3),0))",params![key(&[&c.account_id,&c.id,&m.id]),c.account_id,c.id,m.id,now_ms()]).map_err(sql_error)?;
            }
        }
        if inserted > 0 && page.next_cursor.as_deref() == expected {
            return Err(error(
                "E_PAGE_NO_PROGRESS",
                "commit",
                "新增消息没有对应可恢复游标，整页回滚",
                "修复适配器游标契约后继续",
            ));
        }
        tx.execute("INSERT INTO checkpoints VALUES(?1,?2,?3,?4) ON CONFLICT(account,conversation,mode) DO UPDATE SET json=excluded.json",params![c.account_id,c.id,encode(mode)?,encode(&cp)?]).map_err(sql_error)?;
        tx.commit().map_err(sql_error)?;
        Ok(inserted)
    }
    pub fn messages(
        &self,
        a: &str,
        c: &str,
        limit: usize,
        before: Option<i64>,
        search: Option<&str>,
    ) -> Result<Vec<Message>> {
        Ok(self
            .message_page(a, c, limit.clamp(1, 1000), before, search, None)?
            .messages)
    }
    pub fn message_page(
        &self,
        a: &str,
        c: &str,
        limit: usize,
        before: Option<i64>,
        search: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<QueryPage> {
        self.message_page_in_range(a, c, limit, (None, before), search, cursor)
    }

    pub fn message_page_in_range(
        &self,
        a: &str,
        c: &str,
        limit: usize,
        (since, before): (Option<i64>, Option<i64>),
        search: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<QueryPage> {
        if since.zip(before).is_some_and(|(start, end)| start >= end) {
            return Err(error(
                "E_QUERY_RANGE",
                "query",
                "开始时间必须早于结束时间",
                "使用 Unix 毫秒指定查询范围",
            ));
        }
        if !(1..=1000).contains(&limit) {
            return Err(error(
                "E_QUERY_LIMIT",
                "query",
                "每页数量必须为1至1000",
                "使用next_cursor继续读取全部历史",
            ));
        }
        let anchor:Option<QueryCursor>=cursor.map(|s|{
            if s.len()>4096{return Err(error("E_QUERY_CURSOR","query","查询游标过长","使用上一页返回的游标"));}
            let bytes=URL_SAFE_NO_PAD.decode(s).map_err(|_|error("E_QUERY_CURSOR","query","查询游标无效","使用上一页返回的游标"))?;
            let anchor:QueryCursor=serde_json::from_slice(&bytes).map_err(|_|error("E_QUERY_CURSOR","query","查询游标格式无效","使用上一页返回的游标"))?;
            if anchor.account!=a || anchor.conversation!=c{return Err(error("E_QUERY_CURSOR_SCOPE","query","查询游标不属于当前账号和会话","使用该会话自己的上一页游标"));}
            if anchor.since!=since{return Err(error("E_QUERY_CURSOR_SCOPE","query","查询游标的起始时间与当前范围不同","从该范围的第一页重新查询"));}
            let valid:bool=self.conn.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE account=?1 AND conversation=?2 AND id=?3 AND COALESCE(seq,ts,observed)=?4 AND rowid=?5)",params![a,c,anchor.message,anchor.order,anchor.row],|r|r.get(0)).map_err(sql_error)?;
            if !valid{return Err(error("E_QUERY_CURSOR_STALE","query","查询锚点无效或排序信息已更新","从第一页重新查询"));}Ok(anchor)
        }).transpose()?;
        // This same (source order/time fallback, persistent rowid) tuple is used by context_before.
        let mut stmt=self.conn.prepare("SELECT json,id,COALESCE(seq,ts,observed),rowid FROM messages WHERE account=?1 AND conversation=?2 AND (?3 IS NULL OR ts<?3) AND (?4 IS NULL OR instr(json_extract(json,'$.text'),?4)>0) AND (?5 IS NULL OR (COALESCE(seq,ts,observed),rowid)<(?5,?6)) AND (?8 IS NULL OR ts>=?8) ORDER BY COALESCE(seq,ts,observed) DESC,rowid DESC LIMIT ?7").map_err(sql_error)?;
        let rows = stmt
            .query_map(
                params![
                    a,
                    c,
                    before,
                    search,
                    anchor.as_ref().map(|v| v.order),
                    anchor.as_ref().map(|v| v.row),
                    limit as i64 + 1,
                    since,
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .map_err(sql_error)?;
        let mut values = rows
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let more = values.len() > limit;
        if more {
            values.pop();
        }
        let next_cursor = if more {
            let (_, id, order, row) = values.last().unwrap();
            Some(URL_SAFE_NO_PAD.encode(encode(&QueryCursor {
                account: a.into(),
                conversation: c.into(),
                message: id.clone(),
                order: *order,
                row: *row,
                since,
            })?))
        } else {
            None
        };
        let mut messages = values
            .into_iter()
            .map(|(j, _, _, _)| self.with_local_media(decode(&j)?))
            .collect::<Result<Vec<Message>>>()?;
        messages.reverse();
        Ok(QueryPage {
            messages,
            next_cursor,
        })
    }
    pub fn message(&self, a: &str, c: &str, id: &str) -> Result<Message> {
        let s = self
            .conn
            .query_row(
                "SELECT json FROM messages WHERE account=?1 AND conversation=?2 AND id=?3",
                params![a, c, id],
                |r| r.get::<_, String>(0),
            )
            .map_err(sql_error)?;
        self.with_local_media(decode(&s)?)
    }
    pub fn context_before(&self, a: &str, c: &str, id: &str, limit: usize) -> Result<Vec<Message>> {
        // Locate the exact persisted target, regardless of how large the reply backlog is.
        let mut stmt=self.conn.prepare("SELECT json FROM messages WHERE account=?1 AND conversation=?2 AND (COALESCE(seq,ts,observed),rowid)<(SELECT COALESCE(seq,ts,observed),rowid FROM messages WHERE account=?1 AND conversation=?2 AND id=?3) ORDER BY COALESCE(seq,ts,observed) DESC,rowid DESC LIMIT ?4").map_err(sql_error)?;
        let rows = stmt
            .query_map(params![a, c, id, limit.min(50) as i64], |r| {
                r.get::<_, String>(0)
            })
            .map_err(sql_error)?;
        let mut out: Vec<Message> = rows
            .map(|r| self.with_local_media(decode(&r.map_err(sql_error)?)?))
            .collect::<Result<_>>()?;
        out.reverse();
        Ok(out)
    }
    pub(crate) fn visit_context(
        &self, target: &Message, only_id: Option<&str>, mut visit: impl FnMut(Message) -> Result<()>,
    ) -> Result<()> {
        let mut stmt = self.conn.prepare(
            "SELECT json FROM messages WHERE account=?1 AND conversation=?2 AND (?4 IS NULL OR id=?4)
             AND (COALESCE(seq,ts,observed),rowid)<(SELECT COALESCE(seq,ts,observed),rowid FROM messages WHERE account=?1 AND conversation=?2 AND id=?3)
             ORDER BY COALESCE(seq,ts,observed),rowid"
        ).map_err(sql_error)?;
        let rows = stmt.query_map(params![target.account_id, target.conversation_id, target.id, only_id], |row| row.get::<_, String>(0)).map_err(sql_error)?;
        for row in rows {
            visit(decode(&row.map_err(sql_error)?)?)?;
        }
        Ok(())
    }
    fn with_local_media(&self, mut message: Message) -> Result<Message> {
        if !message.media.is_empty() {
            let local = self.media(
                &message.account_id,
                &message.conversation_id,
                Some(&message.id),
            )?;
            for reference in &mut message.media {
                // The message keeps its source identity and locator for evidence checks;
                // quality/MIME/absence describe the acquired local content at read time.
                let acquired = local
                    .iter()
                    .find(|m| m.media.id == reference.id)
                    .map(|m| m.media.clone())
                    .unwrap_or_else(|| local_media(reference.clone(), None, None));
                reference.quality = acquired.quality;
                reference.mime_type = acquired.mime_type;
                reference.unavailable_reason = acquired.unavailable_reason;
            }
        }
        Ok(message)
    }
    pub fn media(&self, a: &str, c: &str, message: Option<&str>) -> Result<Vec<MediaRecord>> {
        let mut stmt=self.conn.prepare("SELECT message,json,path,error,source_json,attempts,next_attempt FROM media WHERE account=?1 AND conversation=?2 AND (?3 IS NULL OR message=?3) ORDER BY attempts,message,id").map_err(sql_error)?;
        let rows = stmt
            .query_map(params![a, c, message], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, u32>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            })
            .map_err(sql_error)?;
        rows.map(|r| {
            let (m, j, p, e, s, attempts, next_attempt) = r.map_err(sql_error)?;
            Ok(MediaRecord {
                container: self.container(a, c, &m, &decode::<MediaRef>(&s)?.id)?,
                account_id: a.into(),
                conversation_id: c.into(),
                message_id: m,
                // Normalize legacy path=NULL rows too; no rebuild or source rewrite.
                media: local_media(decode(&j)?, p.as_deref(), e.as_deref()),
                source: decode(&s)?,
                path: p.map(PathBuf::from),
                error: e,
                attempts,
                next_attempt,
            })
        })
        .collect()
    }
    /// Only this explicit key-evidence selection is capped; archival media is untouched.
    /// A bounded SQL result avoids materializing a large group's entire media inventory.
    pub fn image_key_references(
        &self,
        a: &str,
        c: &str,
        message: Option<&str>,
    ) -> Result<(Vec<(String, MediaRef)>, bool)> {
        let mut statement=self.conn.prepare("SELECT m.message,m.source_json FROM media m JOIN messages msg ON msg.account=m.account AND msg.conversation=m.conversation AND msg.id=m.message WHERE m.account=?1 AND m.conversation=?2 AND (?3 IS NULL OR m.message=?3) ORDER BY COALESCE(msg.ts,msg.observed) DESC,msg.rowid DESC,m.id LIMIT 33").map_err(sql_error)?;
        let rows = statement
            .query_map(params![a, c, message], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(sql_error)?;
        let mut values = rows
            .map(|row| {
                let (id, json) = row.map_err(sql_error)?;
                Ok((id, decode::<MediaRef>(&json)?))
            })
            .collect::<Result<Vec<_>>>()?;
        let more = values.len() > 32;
        values.truncate(32);
        Ok((values, more))
    }
    pub fn save_media(
        &self,
        c: &Conversation,
        m: &str,
        reference: &MediaRef,
        data: &MediaData,
    ) -> Result<PathBuf> {
        if data.bytes.is_empty()
            || data.quality == MediaQuality::Missing
            || !data.mime_type.starts_with("image/")
        {
            if let Some(raw) = &data.container { self.save_container(c, m, &reference.id, raw)?; }
            if let Some(d) = data.container.as_ref().and_then(|c| c.decode_error.clone()) {
                return Err(d);
            }
            return Err(error(
                "E_MEDIA_DATA",
                "media",
                "图片为空、缺失或类型不属于图片",
                "检查实际媒体读取结果，保留缺失状态",
            ));
        }
        let dir = self.root.join("media");
        fs::create_dir_all(&dir).map_err(io_error)?;
        let dir = fs::canonicalize(&dir).map_err(io_error)?;
        if !dir.starts_with(&self.root) {
            return Err(error(
                "E_MEDIA_PATH",
                "media",
                "媒体目录链接超出数据目录",
                "将媒体目录置于该数据目录内",
            ));
        }
        if data.quality != MediaQuality::Original {
            let existing:Option<(String,Option<String>)>=self.conn.query_row("SELECT json,path FROM media WHERE account=?1 AND conversation=?2 AND message=?3 AND id=?4",params![c.account_id,c.id,m,reference.id],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(sql_error)?;
            if let Some((json, Some(path))) = existing {
                let previous: MediaRef = decode(&json)?;
                let path = PathBuf::from(path);
                if previous.quality.preference() >= data.quality.preference() && path.exists() {
                    let resolved = fs::canonicalize(&path).map_err(io_error)?;
                    if !resolved.starts_with(&dir) {
                        return Err(error(
                            "E_MEDIA_PATH",
                            "media",
                            "已存图片链接超出媒体目录",
                            "核对本地图片文件关联",
                        ));
                    }
                    let previous_pixels = image::ImageReader::open(&resolved).ok()
                        .and_then(|reader| reader.with_guessed_format().ok())
                        .and_then(|reader| reader.into_dimensions().ok())
                        .map(|(w,h)| u64::from(w) * u64::from(h)).unwrap_or(0);
                    let prefer_existing = (previous.quality.preference(), previous_pixels)
                        > (data.quality.preference(), data.pixels());
                    if prefer_existing && file_hash(&resolved).map_err(io_error)?
                        == path.file_name().unwrap_or_default().to_string_lossy()
                    {
                        if let Some(raw) = &data.container {
                            let old = self.container(&c.account_id, &c.id, m, &reference.id)?;
                            if old.is_none_or(|old| !old.readable_is_derivative || old.sha256 == format!("{:x}", Sha256::digest(&raw.bytes))) {
                                self.save_container(c, m, &reference.id, raw)?;
                            }
                        }
                        let complete = previous.quality == MediaQuality::Original
                            || reference.quality != MediaQuality::Original;
                        self.conn.execute("UPDATE media SET attempts=attempts+1,next_attempt=CASE WHEN ?5 THEN -1 ELSE ?6 END WHERE account=?1 AND conversation=?2 AND message=?3 AND id=?4",params![c.account_id,c.id,m,reference.id,complete,now_ms()+30_000]).map_err(sql_error)?;
                        return Ok(path);
                    }
                }
            }
        }
        let mut container = data.container.as_ref().map(|raw| self.save_container(c, m, &reference.id, raw)).transpose()?;
        let path = write_media_blob(&dir, &data.bytes, "")?;
        let complete =
            data.quality == MediaQuality::Original || reference.quality != MediaQuality::Original;
        let mut reference = reference.clone();
        reference.quality = data.quality.clone();
        reference.mime_type = Some(data.mime_type.clone());
        reference.unavailable_reason = None;
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        tx.execute("UPDATE media SET json=?5,path=?6,error=NULL,attempts=attempts+1,next_attempt=CASE WHEN ?7 THEN -1 ELSE ?8 END WHERE account=?1 AND conversation=?2 AND message=?3 AND id=?4",params![c.account_id,c.id,m,reference.id,encode(&reference)?,path.to_string_lossy(),complete,now_ms()+30_000]).map_err(sql_error)?;
        if let Some(record) = &mut container {
            record.readable_is_derivative = data
                .container
                .as_ref()
                .is_some_and(|r| r.readable_is_derivative);
            record.decoder_sha256 = data.container.as_ref().and_then(|r| r.decoder_sha256.clone());
            tx.execute("UPDATE media_containers SET json=?5 WHERE account=?1 AND conversation=?2 AND message=?3 AND id=?4", params![c.account_id,c.id,m,reference.id,encode(record)?]).map_err(sql_error)?;
        } else {
            tx.execute("UPDATE media_containers SET json=json_set(json,'$.readable_is_derivative',json('false')) WHERE account=?1 AND conversation=?2 AND message=?3 AND id=?4", params![c.account_id,c.id,m,reference.id]).map_err(sql_error)?;
        }
        tx.commit().map_err(sql_error)?;
        Ok(path)
    }
    fn container(&self, a: &str, c: &str, m: &str, id: &str) -> Result<Option<ContainerRecord>> {
        let json: Option<String> = self.conn.query_row("SELECT json FROM media_containers WHERE account=?1 AND conversation=?2 AND message=?3 AND id=?4", params![a,c,m,id], |r| r.get(0)).optional().map_err(sql_error)?;
        json.map(|j| decode(&j)).transpose()
    }
    fn save_container(
        &self,
        c: &Conversation,
        m: &str,
        id: &str,
        raw: &MediaContainer,
    ) -> Result<ContainerRecord> {
        let extension = match raw.format.as_str() {
            "wxgf" if raw.bytes.starts_with(b"wxgf") => ".wxgf",
            "jpeg_with_unparsed_suffix" if raw.bytes.starts_with(b"\xff\xd8\xff") => ".jpeg-container",
            _ => {
            return Err(error(
                "E_MEDIA_CONTAINER",
                "media",
                "源容器类型或内容无效",
                "核对适配器返回的原始容器",
            ));
            }
        };
        let media = self.root.join("media");
        fs::create_dir_all(&media).map_err(io_error)?;
        let media = fs::canonicalize(media).map_err(io_error)?;
        if !media.starts_with(&self.root) {
            return Err(error(
                "E_MEDIA_PATH",
                "media",
                "媒体目录超出数据目录",
                "核对媒体目录链接",
            ));
        }
        let dir = media.join("containers");
        fs::create_dir_all(&dir).map_err(io_error)?;
        let dir = fs::canonicalize(dir).map_err(io_error)?;
        if !dir.starts_with(&self.root) {
            return Err(error(
                "E_MEDIA_PATH",
                "media",
                "容器目录超出数据目录",
                "核对媒体目录链接",
            ));
        }
        let digest = format!("{:x}", Sha256::digest(&raw.bytes));
        let retained = self.container(&c.account_id, &c.id, m, id)?
            .filter(|old| old.sha256 == digest && old.readable_is_derivative);
        let record = ContainerRecord {
            path: write_media_blob(&dir, &raw.bytes, extension)?,
            sha256: digest,
            format: raw.format.clone(),
            width: raw.width,
            height: raw.height,
            frames: raw.frames,
            decoder_sha256: retained.as_ref().map(|old| old.decoder_sha256.clone()).unwrap_or_else(|| raw.decoder_sha256.clone()),
            decode_error: raw.decode_error.clone(),
            // Published only after the readable file's database association succeeds.
            readable_is_derivative: retained.is_some(),
        };
        self.conn.execute("INSERT INTO media_containers(account,conversation,message,id,json) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(account,conversation,message,id) DO UPDATE SET json=excluded.json", params![c.account_id,c.id,m,id,encode(&record)?]).map_err(sql_error)?;
        Ok(record)
    }
    pub fn media_error(&self, c: &Conversation, m: &str, id: &str, d: &Diagnostic) -> Result<()> {
        self.conn.execute("UPDATE media SET json=CASE WHEN path IS NULL THEN json_set(json,'$.quality','missing','$.mime_type',NULL,'$.unavailable_reason',?5) ELSE json END,error=?5,attempts=attempts+1,next_attempt=CASE WHEN ?6 AND attempts<2 THEN ?7 ELSE -1 END WHERE account=?1 AND conversation=?2 AND message=?3 AND id=?4",params![c.account_id,c.id,m,id,d.code,d.retryable,now_ms()+5000]).map_err(sql_error)?;
        self.diagnostic(d)
    }
    pub fn retry_media(&self, a: &str, c: &str, m: Option<&str>) -> Result<()> {
        self.conn.execute("UPDATE media SET attempts=0,next_attempt=0 WHERE account=?1 AND conversation=?2 AND (?3 IS NULL OR message=?3)",params![a,c,m]).map_err(sql_error)?;
        Ok(())
    }
    pub fn pending_media(&self, a: &str, c: &str, limit: usize) -> Result<Vec<MediaRecord>> {
        let mut stmt=self.conn.prepare("SELECT message,json,path,error,source_json,attempts,next_attempt FROM media WHERE account=?1 AND conversation=?2 AND next_attempt>=0 AND next_attempt<=?3 AND attempts<3 AND (path IS NULL OR (json_extract(source_json,'$.quality')='original' AND json_extract(json,'$.quality')!='original')) ORDER BY created,rowid LIMIT ?4").map_err(sql_error)?;
        let rows = stmt
            .query_map(params![a, c, now_ms(), limit.min(100) as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, u32>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            })
            .map_err(sql_error)?;
        rows.map(|r| {
            let (m, j, p, e, s, attempts, next_attempt) = r.map_err(sql_error)?;
            Ok(MediaRecord {
                container: self.container(a, c, &m, &decode::<MediaRef>(&s)?.id)?,
                account_id: a.into(),
                conversation_id: c.into(),
                message_id: m,
                media: local_media(decode(&j)?, p.as_deref(), e.as_deref()),
                source: decode(&s)?,
                path: p.map(PathBuf::from),
                error: e,
                attempts,
                next_attempt,
            })
        })
        .collect()
    }
    pub fn jobs(&self, limit: usize) -> Result<Vec<Job>> {
        let mut stmt=self.conn.prepare("SELECT operation,account,conversation,message,state,reply,detail FROM jobs ORDER BY created DESC,rowid DESC LIMIT ?1").map_err(sql_error)?;
        let rows = stmt
            .query_map([limit.min(1000) as i64], |r| {
                Ok(Job {
                    operation_id: r.get(0)?,
                    account_id: r.get(1)?,
                    conversation_id: r.get(2)?,
                    message_id: r.get(3)?,
                    state: r.get(4)?,
                    reply: r.get(5)?,
                    detail: r.get(6)?,
                })
            })
            .map_err(sql_error)?;
        rows.map(|r| r.map_err(sql_error)).collect()
    }
    pub fn next_job(&self) -> Result<Option<Job>> {
        let mut stmt=self.conn.prepare("SELECT operation,account,conversation,message,state,reply,detail FROM jobs WHERE state='pending' ORDER BY created,rowid LIMIT 1").map_err(sql_error)?;
        stmt.query_row([], |r| {
            Ok(Job {
                operation_id: r.get(0)?,
                account_id: r.get(1)?,
                conversation_id: r.get(2)?,
                message_id: r.get(3)?,
                state: r.get(4)?,
                reply: r.get(5)?,
                detail: r.get(6)?,
            })
        })
        .optional()
        .map_err(sql_error)
    }
    pub fn ready_job(&self) -> Result<Option<Job>> {
        // Earliest pending per conversation; waiting media in one chat must not block another.
        let mut stmt=self.conn.prepare("SELECT operation,account,conversation,message,state,reply,detail FROM jobs j WHERE state='pending' AND NOT EXISTS(SELECT 1 FROM jobs earlier WHERE earlier.account=j.account AND earlier.conversation=j.conversation AND earlier.state IN ('pending','generating','sending') AND earlier.rowid<j.rowid) AND NOT EXISTS(SELECT 1 FROM media m JOIN config c ON c.account=m.account AND c.conversation=m.conversation WHERE m.account=j.account AND m.conversation=j.conversation AND m.message=j.message AND json_extract(c.json,'$.reply.mode') IN ('model','full_model') AND m.path IS NULL AND m.next_attempt>=0 AND m.attempts<3) ORDER BY created,rowid LIMIT 1").map_err(sql_error)?;
        stmt.query_row([], |r| {
            Ok(Job {
                operation_id: r.get(0)?,
                account_id: r.get(1)?,
                conversation_id: r.get(2)?,
                message_id: r.get(3)?,
                state: r.get(4)?,
                reply: r.get(5)?,
                detail: r.get(6)?,
            })
        })
        .optional()
        .map_err(sql_error)
    }
    pub fn job_state(
        &self,
        id: &str,
        from: &str,
        to: &str,
        reply: Option<&str>,
        detail: Option<&str>,
    ) -> Result<bool> {
        Ok(self.conn.execute("UPDATE jobs SET state=?3,reply=COALESCE(?4,reply),detail=?5 WHERE operation=?1 AND state=?2",params![id,from,to,reply,detail]).map_err(sql_error)?==1)
    }
    pub fn recover_jobs(&self) -> Result<()> {
        self.conn.execute_batch("UPDATE jobs SET state='unknown',detail='E_RESTART_DURING_SEND' WHERE state='sending'; UPDATE jobs SET state='pending',detail=NULL WHERE state='generating';").map_err(sql_error)
    }
    pub fn recover_generating_jobs(&self) -> Result<()> {
        self.conn
            .execute(
                "UPDATE jobs SET state='pending',detail=NULL WHERE state='generating'",
                [],
            )
            .map_err(sql_error)?;
        Ok(())
    }
    pub fn job_generation(&self, id: &str) -> Result<u64> {
        self.conn
            .query_row(
                "SELECT generation FROM jobs WHERE operation=?1",
                [id],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| v.max(0) as u64)
            .map_err(sql_error)
    }
    pub fn retry_job(&self, id: &str) -> Result<bool> {
        if id.starts_with("sender-test:") {
            return Ok(false);
        }
        Ok(self.conn.execute("UPDATE jobs SET state='pending',detail=NULL,generation=COALESCE((SELECT json_extract(json,'$.reply_generation') FROM config WHERE account=jobs.account AND conversation=jobs.conversation),0) WHERE operation=?1 AND state IN ('failed','blocked')",[id]).map_err(sql_error)?==1)
    }
    pub fn adapter_report(&self) -> Result<Option<AdapterReport>> {
        self.state("adapter_report")?
            .map(|v| decode(&v))
            .transpose()
    }
    pub fn control(&self) -> Result<String> {
        self.state("control")
            .map(|s| s.unwrap_or_else(|| "stopped".into()))
    }
    pub fn set_control(&self, v: &str) -> Result<()> {
        if !["running", "paused", "stopping", "stopped"].contains(&v) {
            return Err(error(
                "E_CONTROL",
                "control",
                "控制状态无效",
                "使用pause、resume或stop",
            ));
        }
        self.set_state("control", v)
    }
    pub fn state(&self, k: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM state WHERE key=?1", [k], |r| r.get(0))
            .optional()
            .map_err(sql_error)
    }
    pub fn set_state(&self, k: &str, v: &str) -> Result<()> {
        self.conn.execute("INSERT INTO state VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![k,v]).map_err(sql_error)?;
        Ok(())
    }
    pub fn diagnostic(&self, d: &Diagnostic) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO diagnostics(at,json) VALUES(?1,?2)",
                params![now_ms(), encode(d)?],
            )
            .map_err(sql_error)?;
        self.conn.execute("DELETE FROM diagnostics WHERE id<(SELECT COALESCE(MAX(id),0)-1000 FROM diagnostics)",[]).map_err(sql_error)?;
        Ok(())
    }
    pub fn diagnostics(&self) -> Result<Vec<Diagnostic>> {
        let mut stmt = self
            .conn
            .prepare("SELECT json FROM diagnostics ORDER BY id DESC LIMIT 50")
            .map_err(sql_error)?;
        stmt.query_map([], |r| r.get::<_, String>(0))
            .map_err(sql_error)?
            .map(|r| decode(&r.map_err(sql_error)?))
            .collect()
    }
}
