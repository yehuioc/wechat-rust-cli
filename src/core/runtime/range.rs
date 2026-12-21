//! Read one local time window. The caller holds InstanceLock and owns the only
//! archive writer; an adapter still finishing cancelled I/O can never publish.
use super::*;
use serde_json::{Value, json};
use std::sync::mpsc::{self, RecvTimeoutError};

const TIMEOUT: Duration = Duration::from_secs(120);

pub fn archive_range(
    db: &mut Store,
    adapter: &AdapterClient,
    c: &Conversation,
    since_ms: i64,
    before_ms: i64,
) -> Result<Value> {
    let bounds = since_ms..before_ms;
    let load = || -> Result<Value> {
        if since_ms < 0 || bounds.is_empty() {
            return Err(error(
                "E_QUERY_RANGE",
                "archive_range",
                "需要明确、非负且开始早于结束的毫秒区间",
                "使用含开始、不含结束的 Unix 毫秒范围",
            ));
        }
        db.check_range_target(c)?;
        let stop = Arc::new(AtomicBool::new(false));
        register_shutdown(&stop)?;
        let deadline = Instant::now() + TIMEOUT;
        let check = || {
            if Instant::now() >= deadline {
                stop.store(true, Ordering::Release);
                return Err(error(
                    "E_RANGE_TIMEOUT",
                    "archive_range",
                    "单次载入超过 120 秒，未发布部分结果",
                    "等待来源读取后重试。首次建索引还要处理会话历史，缩短时段未必能提速。",
                ));
            }
            if stop.load(Ordering::Acquire) {
                return Err(error(
                    "E_RANGE_CANCELLED",
                    "archive_range",
                    "本次读取已中断，未发布部分结果",
                    "需要时重新载入所选范围",
                ));
            }
            Ok(())
        };

        // Keep the actor owner alive through a blocking OS read even if the CLI
        // times out. Only the caller, never this worker, can commit messages.
        let (tx, rx) = mpsc::sync_channel(1);
        let reader = adapter.clone();
        let target = c.clone();
        let cancel = stop.clone();
        let window = bounds.clone();
        thread::Builder::new()
            .name("archive-range".into())
            .spawn(move || {
                let result = reader.read_archive_range(target, window, cancel);
                drop(reader);
                let _ = tx.send(result);
            })
            .map_err(io_error)?;
        let page = loop {
            check()?;
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(result) => break result?,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(error(
                        "E_RANGE_INTERRUPTED",
                        "archive_range",
                        "来源读取未正常结束",
                        "核对来源后重新读取所选范围",
                    ));
                }
            }
        };
        check()?;
        let coverage = &page.coverage;
        // The local snapshot may finish while the client's full history and
        // cross-database atomicity remain unverified. Keep both facts visible.
        if page.has_more
            || page.next_cursor.is_some()
            || !coverage.reached_start
            || !coverage.reached_end
            || coverage.oldest_timestamp_ms
                != page.messages.iter().filter_map(|m| m.timestamp_ms).min()
            || coverage.newest_timestamp_ms
                != page.messages.iter().filter_map(|m| m.timestamp_ms).max()
            || coverage.gaps.iter().any(|gap| {
                !matches!(
                    gap.split(':').next(),
                    Some("SOURCE_CLIENT_LOAD_UNVERIFIED" | "SOURCE_CAPTURE_NONATOMIC")
                )
            })
            || page.diagnostics.iter().any(|d| d.stage == "decode")
        {
            return Err(error(
                "E_RANGE_INCOMPLETE",
                "archive_range",
                "未核实本机所选范围的完整记录，未发布部分结果",
                "核对来源覆盖和解析错误后重新读取",
            ));
        }
        let inserted = db.publish_range(c, bounds, &page.messages, check)?;
        Ok(json!({
            "account_id": c.account_id, "conversation_id": c.id,
            "since": since_ms, "before": before_ms, "count": page.messages.len(),
            "inserted": inserted, "coverage": coverage,
            "indexed_scope": "full_conversation",
            "source_scope": "local_readable_shards",
            "archive_scope": "selected_range",
            "media_copied": false,
            "diagnostic_codes": page.diagnostics.iter().map(|d| &d.code).collect::<Vec<_>>(),
        }))
    };
    load().map_err(|mut d| {
        d.message = format!("单次载入 [{since_ms}, {before_ms}) 毫秒。{}", d.message);
        d.for_conversation(&c.id)
    })
}
