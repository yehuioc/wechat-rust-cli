//! One durable sending lane, independent of the collecting adapter actor.
use super::{
    actor::AdapterClient,
    config::SourceConfig,
    error, json_error,
    reply::latest_digest,
    store::{Store, encode, key, sql_error},
};
use crate::{
    adapter::{SendBackendFactory, SendGate},
    domain::*,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const STATUS: &str = "sender_status";
const REVISION: &str = "control_revision";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SenderRecovery {
    pub process: ProcessInstance,
    pub observed_lifetime: crate::windows::process_lifetime::ProcessLifetime,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SenderStatus {
    pub session: String,
    pub kind: String,
    pub active_operation: Option<String>,
    pub binding: Option<SendBinding>,
    pub phase: Option<SendPhase>,
    #[serde(default)]
    pub preflight_only: bool,
    pub admitted_revision: u64,
    pub acknowledged_revision: Option<u64>,
    pub ui_quiescence: Option<UiQuiescence>,
    pub gate_restoration: Option<GateRestoration>,
    pub input_empty: Option<bool>,
    pub needs_attention: bool,
    pub attention_process: Option<ProcessInstance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filehelper_trial_process: Option<ProcessInstance>,
    #[serde(default)]
    pub recovery: Option<SenderRecovery>,
}
impl SenderStatus {
    fn bound_process(&self) -> Option<&ProcessInstance> {
        self.binding.as_ref().map(|b| &b.process).or(self.filehelper_trial_process.as_ref())
    }
    fn drained(&self) -> bool {
        let retired = self.recovery.as_ref().is_some_and(|r| {
            r.observed_lifetime != crate::windows::process_lifetime::ProcessLifetime::Running
                && self.bound_process() == Some(&r.process)
        });
        self.active_operation.is_none()
            && !self.needs_attention
            && (retired || (matches!(
                self.ui_quiescence,
                None | Some(UiQuiescence::Untouched | UiQuiescence::Drained)
            )
            && matches!(
                self.gate_restoration,
                None | Some(GateRestoration::NotOpened | GateRestoration::Restored)
            )))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlStatus {
    pub control: String,
    pub revision: u64,
    pub manual_ready: bool,
    pub sender: SenderStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendReport {
    pub operation_id: String,
    #[serde(default)]
    pub preflight_only: bool,
    /// The valid write-start boundary was reached and refused in check-only mode.
    /// This alone does not establish UI quiescence or gate restoration.
    #[serde(default)]
    pub preflight_passed: bool,
    pub attempted: bool,
    pub outcome: SendAttemptOutcome,
    pub observation: SendObservation,
}

pub(crate) fn preflight_retry_error() -> Diagnostic {
    error(
        "E_SEND_PREFLIGHT_RETRY_UNSAFE", "sender_test",
        "没有可安全重试的前置失败；未调用后端",
        "只接受同一操作已确认未准许写入、未提交且入口已恢复的failed记录；unknown或中断记录不能重试",
    )
}

pub(crate) fn check_preflight_retry(report: &SendReport, operation: &str) -> Result<()> {
    if report.operation_id != operation
        || report.outcome.result.operation_id != operation
        || report.preflight_only
        || report.preflight_passed
        || report.attempted
        || report.outcome.phase != SendPhase::Preflight
        || report.outcome.result.state != SendState::Failed
        || report.outcome.ui_quiescence != UiQuiescence::Untouched
        || !matches!(report.outcome.gate_restoration, GateRestoration::NotOpened | GateRestoration::Restored)
        || report.outcome.result.source_message_id.is_some()
        || report.observation.state != SendObservationState::NotObserved
        || !report.observation.source_message_ids.is_empty()
    {
        return Err(preflight_retry_error());
    }
    Ok(())
}

fn get(conn: &Connection, name: &str) -> Result<Option<String>> {
    conn.query_row("SELECT value FROM state WHERE key=?1", [name], |r| r.get(0))
        .optional()
        .map_err(sql_error)
}
fn put(conn: &Connection, name: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO state VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![name, value],
    )
    .map_err(sql_error)?;
    Ok(())
}
fn status(conn: &Connection) -> Result<SenderStatus> {
    get(conn, STATUS)?
        .map(|v| serde_json::from_str(&v).map_err(json_error))
        .transpose()
        .map(Option::unwrap_or_default)
}
fn revision(conn: &Connection) -> Result<u64> {
    get(conn, REVISION)?
        .map(|v| {
            v.parse().map_err(|_| {
                error(
                    "E_CONTROL",
                    "control",
                    "控制版本无效",
                    "保留数据库后核对控制状态",
                )
            })
        })
        .transpose()
        .map(|v| v.unwrap_or(0))
}
fn immediate(db: &Store) -> Result<Transaction<'_>> {
    Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate).map_err(sql_error)
}
fn model_sending(conn: &Connection, current: &SenderStatus) -> Result<bool> {
    if current.kind != "run" { return Ok(false); }
    conn.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE state='sending')", [], |row| row.get(0))
        .map_err(sql_error)
}

fn discard_permit(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM state WHERE key=?1", [super::reply::DELIVERY_PERMIT])
        .map_err(sql_error)?;
    Ok(())
}
fn paused() -> Diagnostic {
    error(
        "E_SEND_PAUSED",
        "send_gate",
        "控制、配置代次或发送会话已改变；未准许下一动作",
        "等待发送结束，检查status后重新决定；不得盲目重发",
    )
}

// The public test uses the user's visible challenge in a dedicated helper window.
// Keep its process separate from an authenticated database-source binding.
#[cfg(windows)]
pub(crate) fn filehelper_trial_step(db: &Store, operation: &str, process: &ProcessInstance,
    expected_revision: u64, phase: SendPhase) -> Result<()> {
    public_step(db, operation, process, expected_revision, phase, None, false)
}

#[cfg(windows)]
fn public_step(db: &Store, operation: &str, process: &ProcessInstance,
    expected_revision: u64, phase: SendPhase, binding: Option<&SendBinding>, existing: bool) -> Result<()> {
    if existing && matches!(phase,SendPhase::Preflight|SendPhase::DraftWritten) {
        return claim_draft(db,operation,process,expected_revision,phase,binding);
    }
    let tx = immediate(db)?;
    let mut s = status(&tx)?;
    if get(&tx, "control")?.as_deref() != Some("stopped") || revision(&tx)? != expected_revision {
        return Err(paused());
    }
    if matches!(phase, SendPhase::Preflight | SendPhase::DraftWriteStarted) {
        if get(&tx, operation)?.is_some() {
            return Err(error("E_SEND_ALREADY_ATTEMPTED", "filehelper_trial", "该草稿标记已有操作记录", "查阅上次结果，不重复输入或提交"));
        }
        if !s.drained() || model_sending(&tx,&s)? { return Err(paused()); }
        if phase == SendPhase::Preflight { return Ok(()); }
        s = SenderStatus {
            session: operation.into(), kind: if binding.is_some() {"main_chat"}else{"filehelper_trial"}.into(),
            binding:binding.cloned(), active_operation: Some(operation.into()),
            filehelper_trial_process: binding.is_none().then(||process.clone()),
            admitted_revision: expected_revision, gate_restoration: Some(GateRestoration::NotOpened),
            ui_quiescence: Some(UiQuiescence::Unresolved), ..Default::default()
        };
    } else if s.active_operation.as_deref() != Some(operation)
        || s.bound_process() != Some(process) || s.binding.as_ref()!=binding
        || !matches!((s.phase, phase),
            (Some(SendPhase::DraftWriteStarted), SendPhase::DraftWritten)
            | (Some(SendPhase::DraftWritten), SendPhase::InvokeStarted)
            | (Some(SendPhase::InvokeStarted), SendPhase::InvokeReturned)) {
        return Err(paused());
    }
    s.phase = Some(phase);
    put(&tx, operation, &encode(&phase)?)?;
    put(&tx, STATUS, &encode(&s)?)?;
    tx.commit().map_err(sql_error)
}

#[cfg(windows)]
pub(crate) fn claim_existing_filehelper_draft(db: &Store, operation: &str, process: &ProcessInstance,
    expected_revision: u64, phase: SendPhase) -> Result<()> {
    claim_draft(db,operation,process,expected_revision,phase,None)
}
#[cfg(windows)]
fn claim_draft(db:&Store,operation:&str,process:&ProcessInstance,expected_revision:u64,phase:SendPhase,binding:Option<&SendBinding>)->Result<()> {
    let tx = immediate(db)?;
    let mut s = status(&tx)?;
    let raw = get(&tx, operation)?.ok_or_else(paused)?;
    let record: serde_json::Value = serde_json::from_str(&raw).map_err(json_error)?;
    // Older completed joint trials stored only the last durable phase.
    // Both the operation and the shared lane must independently precede InvokeStarted.
    let recorded = record.as_str().or_else(|| record.get("phase").and_then(|v| v.as_str()));
    if recorded != Some("draft_write_started")
        || record.get("error_code").is_some_and(|v| !v.is_null())
        || !matches!(phase, SendPhase::Preflight | SendPhase::DraftWritten)
        || s.phase != Some(SendPhase::DraftWriteStarted)
        || s.kind != (if binding.is_some(){"main_chat"}else{"filehelper_trial"})
        || s.binding.as_ref()!=binding
        || (binding.is_some() && (record["verification"]["phase"]!="draft_write_started"
            || !(record["verification"]["error_code"]=="WX_MAIN_MISMATCH"
                || (record["verification"]["error_code"]=="WX_TRIAL_OTHER_INPUT"
                    && get(&tx,&format!("body:{operation}"))?.is_some()))
            || record["verification"]["operation"]!=operation))
        || s.session != operation || s.active_operation.is_some() || !s.needs_attention
        || s.bound_process() != Some(process) || s.attention_process.as_ref() != Some(process)
        || s.recovery.is_some() || s.admitted_revision != expected_revision
        || revision(&tx)? != expected_revision || get(&tx, "control")?.as_deref() != Some("stopped") {
        return Err(error("WX_TRIAL_NOT_PENDING_DRAFT", "filehelper_trial",
            "没有属于当前进程、从未进入提交阶段的原草稿操作", "只读核对原操作；曾经开始提交的消息禁止重投"));
    }
    if phase == SendPhase::Preflight { return Ok(()); }
    // The native caller has just verified the actual draft; this transition
    // permits no edit and grants no other sender operation access.
    s.active_operation = Some(operation.into());
    s.phase = Some(phase);
    put(&tx, operation, &encode(&phase)?)?;
    put(&tx, STATUS, &encode(&s)?)?;
    tx.commit().map_err(sql_error)
}

#[cfg(windows)]
pub(crate) fn finish_filehelper_trial(db: &Store, operation: &str, verification: Option<serde_json::Value>, error_code: Option<&str>) -> Result<()> {
    let tx = immediate(db)?;
    let mut s = status(&tx)?;
    if s.active_operation.as_deref() != Some(operation) || s.filehelper_trial_process.is_none() {
        return Err(paused());
    }
    s.active_operation = None;
    // A returned window message or visible bubble does not settle the Qt UI lifetime.
    s.needs_attention = true;
    s.attention_process = s.filehelper_trial_process.clone();
    let detail = serde_json::json!({"phase":s.phase,"verification":verification,"error_code":error_code});
    put(&tx, operation, &encode(&detail)?)?;
    put(&tx, STATUS, &encode(&s)?)?;
    tx.commit().map_err(sql_error)
}

#[cfg(all(test, windows))]
mod filehelper_trial_tests {
    use super::*;

    #[test]
    fn existing_filehelper_draft_can_submit_once_without_rewriting() {
        let db = Store { conn: Connection::open_in_memory().unwrap(), root: PathBuf::new() };
        db.conn.execute_batch("CREATE TABLE state(key TEXT PRIMARY KEY,value TEXT NOT NULL);").unwrap();
        db.set_state("control", "stopped").unwrap();
        let op = "filehelper-trial:12345678";
        let p = ProcessInstance { pid: 3, creation_filetime: 7 };
        let other = ProcessInstance { pid: 3, creation_filetime: 8 };
        let claim = |phase| claim_existing_filehelper_draft(&db, op, &p, 0, phase);
        filehelper_trial_step(&db,op,&p,0,SendPhase::DraftWriteStarted).unwrap();
        assert!(claim(SendPhase::DraftWritten).is_err());
        finish_filehelper_trial(&db,op,None,None).unwrap();
        assert!(claim_existing_filehelper_draft(&db,op,&other,0,SendPhase::Preflight).is_err());
        assert!(claim_existing_filehelper_draft(&db,op,&p,1,SendPhase::DraftWritten).is_err());
        assert!(claim(SendPhase::InvokeStarted).is_err());
        claim(SendPhase::Preflight).unwrap();
        claim(SendPhase::DraftWritten).unwrap();
        filehelper_trial_step(&db,op,&p,0,SendPhase::InvokeStarted).unwrap();
        db.recover_sender().unwrap();
        assert!(claim(SendPhase::DraftWritten).is_err());
        assert!(filehelper_trial_step(&db,op,&p,0,SendPhase::DraftWriteStarted).is_err());
    }

    #[test]
    fn interrupted_input_blocks_replay_and_keeps_its_actual_process() {
        let db = Store { conn: Connection::open_in_memory().unwrap(), root: PathBuf::new() };
        db.conn.execute_batch("CREATE TABLE state(key TEXT PRIMARY KEY,value TEXT NOT NULL);").unwrap();
        db.set_state("control", "stopped").unwrap();
        let p = ProcessInstance { pid: 3, creation_filetime: 7 };
        let step = |phase| filehelper_trial_step(&db, "filehelper-trial:12345678", &p, 0, phase);
        step(SendPhase::Preflight).unwrap();
        assert!(step(SendPhase::InvokeStarted).is_err());
        step(SendPhase::DraftWriteStarted).unwrap();
        assert!(step(SendPhase::DraftWriteStarted).is_err());
        assert!(step(SendPhase::InvokeStarted).is_err());
        db.recover_sender().unwrap();
        let status = db.sender_control_status().unwrap().sender;
        assert_eq!(status.attention_process, Some(p.clone()));
        assert_eq!(status.gate_restoration, Some(GateRestoration::NotOpened));
        assert!(status.needs_attention);
        assert!(filehelper_trial_step(&db, "filehelper-trial:87654321", &p, 0, SendPhase::Preflight).is_err());
    }
}

impl Store {
    pub fn control_revision(&self) -> Result<u64> {
        revision(&self.conn)
    }
    pub fn sender_control_status(&self) -> Result<ControlStatus> {
        // A single read transaction avoids mixing a new revision with an old acknowledgement.
        let tx = self.conn.unchecked_transaction().map_err(sql_error)?;
        let control = get(&tx, "control")?.unwrap_or_else(|| "stopped".into());
        let revision = revision(&tx)?;
        let sender = status(&tx)?;
        let manual_ready = matches!(control.as_str(), "paused" | "stopped")
            && sender.drained()
            && !model_sending(&tx, &sender)?
            && sender.acknowledged_revision == Some(revision);
        tx.commit().map_err(sql_error)?;
        Ok(ControlStatus {
            control,
            revision,
            manual_ready,
            sender,
        })
    }
    pub fn request_control(&self, value: &str) -> Result<u64> {
        if !["running", "paused", "stopping"].contains(&value) {
            return Err(paused());
        }
        let tx = immediate(self)?;
        let mut current = status(&tx)?;
        if get(&tx, "control")?.as_deref() == Some("stopping") && value != "stopping" {
            return Err(paused());
        }
        if value == "running" && (!current.drained() || model_sending(&tx, &current)?) {
            return Err(error(
                "E_SEND_NEEDS_ATTENTION",
                "resume",
                "界面仍有在途动作或恢复状态不明，不能恢复发送",
                "查看status；普通resume不会清除未决状态，须核实旧微信进程已结束并重新绑定新进程",
            ));
        }
        let next = revision(&tx)?
            .checked_add(1)
            .filter(|v| *v <= i64::MAX as u64)
            .ok_or_else(paused)?;
        discard_permit(&tx)?;
        if current.kind == "run" {
            // A control revision invalidates in-progress generation, including
            // a late claim made before resume. Never requeue a sending job.
            self.recover_generating_jobs()?;
        }
        put(&tx, "control", value)?;
        put(&tx, REVISION, &next.to_string())?;
        current.acknowledged_revision = None;
        put(&tx, STATUS, &encode(&current)?)?;
        tx.commit().map_err(sql_error)?;
        Ok(next)
    }
    /// Called by the owning loop only after its synchronous legacy lane has returned.
    pub fn acknowledge_control(&self) -> Result<()> {
        if self.control()? == "running" {
            return Ok(());
        }
        let tx = immediate(self)?;
        let mut current = status(&tx)?;
        let revision = revision(&tx)?;
        if current.drained() && !model_sending(&tx, &current)?
            && get(&tx, "control")?.as_deref() != Some("running")
            && current.acknowledged_revision != Some(revision) {
            // The loop may have claimed the next job after the previous send
            // returned, using its pre-pause control read. Reconcile it now.
            if current.kind == "run" {
                self.recover_generating_jobs()?;
            }
            current.acknowledged_revision = Some(revision);
            put(&tx, STATUS, &encode(&current)?)?;
        }
        tx.commit().map_err(sql_error)
    }
    /// Must be called with the shared instance lock. An interrupted checkpoint is
    /// possible UI work, including opening the accessibility gate at Preflight.
    pub fn recover_sender(&self) -> Result<()> {
        let tx = immediate(self)?;
        let mut current = status(&tx)?;
        if let Some(operation) = current.active_operation.take() {
            if current.phase.is_some() {
                current.needs_attention = true;
                current.attention_process = current.bound_process().cloned();
                current.ui_quiescence = Some(UiQuiescence::Unresolved);
                current.gate_restoration = Some(if current.filehelper_trial_process.is_some() || current.kind=="main_chat" {
                    GateRestoration::NotOpened
                } else { GateRestoration::Unconfirmed });
                current.acknowledged_revision = None;
                current.recovery = None;
            }
            if current.kind == "sender_test" && operation.starts_with("sender-test:") {
                // Preserve the checkpoint under the original ID before the
                // next session replaces the shared sender status. A start
                // permission is not proof of a completed native action.
                let phase = current.phase.unwrap_or(SendPhase::Preflight);
                let report = SendReport {
                    operation_id: operation.clone(),
                    preflight_only: current.preflight_only,
                    preflight_passed: false,
                    attempted: phase >= SendPhase::DraftWriteStarted,
                    outcome: interrupted_outcome(&operation, current.phase, "E_RESTART_DURING_SEND"),
                    observation: unobserved(phase >= SendPhase::InvokeStarted),
                };
                tx.execute(
                    "UPDATE jobs SET state='unknown',detail=?2 WHERE operation=?1 AND state='sending' AND detail IS NULL",
                    params![operation, encode(&report)?],
                ).map_err(sql_error)?;
            }
        }
        put(&tx, STATUS, &encode(&current)?)?;
        tx.commit().map_err(sql_error)
    }
    /// CAS against the control version captured before lock acquisition/startup.
    pub fn begin_sender_session(&self, kind: &str, expected_revision: u64) -> Result<String> {
        let tx = immediate(self)?;
        if revision(&tx)? != expected_revision {
            return Err(paused());
        }
        let mut current = status(&tx)?;
        if current.active_operation.is_some() {
            return Err(paused());
        }
        let session = key(&[
            kind,
            &std::process::id().to_string(),
            &format!("{:?}", std::time::SystemTime::now()),
        ]);
        let paused_for_handoff = get(&tx, "control")?.as_deref() == Some("paused");
        if paused_for_handoff && kind == "sender_test" {
            return Err(paused());
        }
        current.session = session.clone();
        discard_permit(&tx)?;
        current.kind = kind.into();
        current.admitted_revision = expected_revision;
        current.acknowledged_revision = None;
        // Collection may restart, but a prior unresolved UI lifetime cannot
        // regain send admission merely by starting a new CLI process.
        put(
            &tx,
            "control",
            if paused_for_handoff || !current.drained() {
                "paused"
            } else {
                "running"
            },
        )?;
        put(&tx, STATUS, &encode(&current)?)?;
        tx.commit().map_err(sql_error)?;
        Ok(session)
    }
    pub fn end_sender_session(&self, session: &str) -> Result<()> {
        let tx = immediate(self)?;
        let mut current = status(&tx)?;
        if current.session != session || current.active_operation.is_some() || model_sending(&tx, &current)? {
            return Err(paused());
        }
        discard_permit(&tx)?;
        put(&tx, "control", "stopped")?;
        if current.drained() {
            current.acknowledged_revision = Some(revision(&tx)?);
        }
        put(&tx, STATUS, &encode(&current)?)?;
        tx.commit().map_err(sql_error)
    }
    pub fn sender_report(&self, operation: &str) -> Result<Option<SendReport>> {
        let row: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT detail FROM jobs WHERE operation=?1",
                [operation],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql_error)?;
        row.flatten()
            .filter(|v| v.starts_with('{'))
            .map(|v| serde_json::from_str(&v).map_err(json_error))
            .transpose()
    }
}

/// Explicit recovery of an ended UI lifetime. The instance lock excludes an
/// active worker. Original send reports and their unknown delivery are retained.
pub fn recover_after_exit(
    db: &Store,
    inspect: impl FnOnce(&ProcessInstance) -> Result<crate::windows::process_lifetime::ProcessLifetime>,
) -> Result<ControlStatus> {
    use crate::windows::process_lifetime::ProcessLifetime;
    let _lock = super::runtime::InstanceLock::acquire(&db.root)?;
    db.recover_sender()?;
    db.recover_jobs()?;
    let before = db.sender_control_status()?;
    if !before.sender.needs_attention { return Ok(before); }
    let instance = before.sender.attention_process.as_ref().filter(|p| {
        p.pid != 0 && p.creation_filetime != 0
            && before.sender.bound_process() == Some(*p)
    }).ok_or_else(|| error(
        "E_SEND_RECOVERY_BINDING", "sender_recovery", "未决记录缺少一致的原进程身份，未解除",
        "保留记录并核对；不能手填新PID覆盖旧实例",
    ))?;
    let observed = inspect(instance)?;
    if observed == ProcessLifetime::Running {
        return Err(error(
            "E_SEND_PROCESS_STILL_RUNNING", "sender_recovery", "原微信进程仍在运行，未解除未决状态",
            "由用户完整退出原微信后执行sender recover；程序不会关闭微信或重发旧消息",
        ));
    }
    let tx = immediate(db)?;
    let mut current = status(&tx)?;
    if revision(&tx)? != before.revision || encode(&current)? != encode(&before.sender)? {
        return Err(paused());
    }
    let next = before.revision.checked_add(1).filter(|v| *v <= i64::MAX as u64).ok_or_else(paused)?;
    current.recovery = Some(SenderRecovery { process: instance.clone(), observed_lifetime: observed });
    current.needs_attention = false;
    current.attention_process = None;
    current.acknowledged_revision = Some(next);
    put(&tx, "control", "stopped")?;
    put(&tx, REVISION, &next.to_string())?;
    put(&tx, STATUS, &encode(&current)?)?;
    tx.commit().map_err(sql_error)?;
    db.sender_control_status()
}

pub fn wait_for_control(
    db: &Store,
    requested_revision: u64,
    timeout: Duration,
) -> Result<ControlStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        let state = db.sender_control_status()?;
        if state.revision != requested_revision
            || state.manual_ready
            || state.sender.needs_attention
            || Instant::now() >= deadline
        {
            return Ok(state);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Body-dependent identity makes a repeated CLI invocation read its previous
/// attempt instead of dispatching again. No body is saved in the operation ID.
pub fn test_operation(c: &Conversation, process: &ProcessInstance, text: &str) -> String {
    format!(
        "sender-test:{}",
        key(&[
            &c.account_id,
            &c.id,
            &process.pid.to_string(),
            &process.creation_filetime.to_string(),
            text
        ])
    )
}

pub fn preflight_operation(c: &Conversation, process: &ProcessInstance, text: &str) -> String {
    format!("{}:preflight", test_operation(c, process, text))
}

pub struct SendWorker {
    output: mpsc::Receiver<Result<SendReport>>,
    cancel: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}
impl SendWorker {
    pub fn spawn_test(
        root: PathBuf,
        source: AdapterClient,
        factory: SendBackendFactory,
        session: String,
        request: SendRequest,
        binding: SendBinding,
    ) -> Result<Self> {
        Self::spawn_test_with_options(root, source, factory, session, request, binding, false, false)
    }
    pub fn spawn_test_with_options(
        root: PathBuf,
        source: AdapterClient,
        factory: SendBackendFactory,
        session: String,
        request: SendRequest,
        binding: SendBinding,
        preflight_only: bool,
        retry_preflight: bool,
    ) -> Result<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let stopped = cancel.clone();
        let (tx, output) = mpsc::sync_channel(1);
        let join = thread::Builder::new()
            .name("wechat-sender".into())
            .spawn(move || {
                let result = (|| {
                    let db = Store::open(&root)?;
                    let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        send_test(
                            &db,
                            source,
                            factory,
                            &session,
                            &request,
                            &binding,
                            stopped,
                            preflight_only,
                            retry_preflight,
                        )
                    }));
                    match attempt {
                        Ok(result) => result,
                        Err(_) => interrupt(&db, &session, &request, "E_SEND_WORKER"),
                    }
                })();
                let _ = tx.send(result);
            })
            .map_err(super::io_error)?;
        Ok(Self {
            output,
            cancel,
            join: Some(join),
        })
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
    pub fn try_result(&mut self) -> Result<Option<SendReport>> {
        match self.output.try_recv() {
            Ok(result) => {
                if let Some(join) = self.join.take() {
                    let _ = join.join();
                }
                result.map(Some)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(_) => Err(error(
                "E_SEND_WORKER",
                "sender_worker",
                "发送worker退出；持久阶段仍是恢复依据",
                "保留unknown，不得重新发送；重启检查status",
            )),
        }
    }
}
impl Drop for SendWorker {
    fn drop(&mut self) {
        self.cancel();
        // The backend owns its bounded helper/reap protocol. Joining cannot by
        // itself certify cancellation of a call already queued in WeChat.
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

struct PersistentGate<'a> {
    db: &'a Store,
    session: &'a str,
    request: &'a SendRequest,
    binding: &'a SendBinding,
    source_config: SourceConfig,
    generation: u64,
    latest_message: String,
    revision: u64,
    cancel: Arc<AtomicBool>,
    preflight_only: bool,
    preflight_passed: bool,
}
impl PersistentGate<'_> {
    fn valid(&self, conn: &Connection, state: &SenderStatus) -> Result<bool> {
        let cfg: Option<String> = conn
            .query_row(
                "SELECT json FROM config WHERE account=?1 AND conversation=?2",
                params![
                    self.request.conversation.account_id,
                    self.request.conversation.id
                ],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql_error)?;
        let cfg: Option<super::config::ConversationConfig> = cfg
            .map(|v| serde_json::from_str(&v).map_err(json_error))
            .transpose()?;
        let source: SourceConfig = get(conn, "source_config")?
            .map(|v| serde_json::from_str(&v).map_err(json_error))
            .transpose()?
            .unwrap_or_default();
        Ok(!self.cancel.load(Ordering::SeqCst)
            && get(conn, "control")?.as_deref() == Some("running")
            && revision(conn)? == self.revision
            && state.session == self.session
            && state.active_operation.as_deref() == Some(&self.request.operation_id)
            && state.binding.as_ref() == Some(self.binding)
            && state.preflight_only == self.preflight_only
            && !state.needs_attention
            && self.db.conversation(&self.request.conversation.account_id, &self.request.conversation.id)?
                == self.request.conversation
            && source == self.source_config
            && cfg.is_some_and(|c| {
                c.reply_generation == self.generation
                    && c.conversation == self.request.conversation
                    && c.conversation.identity_verified
            }))
    }
}
impl SendGate for PersistentGate<'_> {
    fn checkpoint(&mut self, phase: SendPhase) -> Result<()> {
        let tx = immediate(self.db)?;
        let mut current = status(&tx)?;
        if current.session != self.session
            || current.active_operation.as_deref() != Some(&self.request.operation_id)
        {
            return Err(paused());
        }
        // This limit belongs to core admission, not to a cooperative native
        // backend. The mode was persisted with the operation before Preflight.
        if self.preflight_only && phase >= SendPhase::DraftWriteStarted {
            if phase == SendPhase::DraftWriteStarted
                && current.phase == Some(SendPhase::Preflight)
                && self.valid(&tx, &current)?
                && latest_digest(self.db, &self.request.conversation)? == self.latest_message
            {
                self.preflight_passed = true;
            }
            return Err(error(
                "E_SEND_PREFLIGHT_ONLY",
                "send_gate",
                "仅做界面前置检查；未准许输入写入或发送提交",
                "检查前置诊断与入口恢复结果；实际试发须另获授权",
            ));
        }
        let ordered = matches!(
            (current.phase, phase),
            (None, SendPhase::Preflight)
                | (Some(SendPhase::Preflight), SendPhase::DraftWriteStarted)
                | (Some(SendPhase::DraftWriteStarted), SendPhase::DraftWritten)
                | (Some(SendPhase::DraftWritten), SendPhase::InvokeStarted)
                | (Some(SendPhase::InvokeStarted), SendPhase::InvokeReturned)
        );
        if !ordered {
            return Err(error(
                "E_SEND_PHASE",
                "send_gate",
                "发送阶段顺序无效，未准许下一动作",
                "修复后端阶段协议，保留本次未决证据",
            ));
        }
        let completion = matches!(phase, SendPhase::DraftWritten | SendPhase::InvokeReturned);
        let allowed = self.valid(&tx, &current)?
            && (completion || latest_digest(self.db, &self.request.conversation)? == self.latest_message);
        // A completion notification records what already returned even if pause
        // won the race. Only start checkpoints grant permission for new effects.
        if !allowed && !completion {
            return Err(paused());
        }
        current.phase = Some(phase);
        current.ui_quiescence = Some(UiQuiescence::Unresolved);
        current.gate_restoration = Some(GateRestoration::Unconfirmed);
        current.acknowledged_revision = None;
        put(&tx, STATUS, &encode(&current)?)?;
        tx.commit().map_err(sql_error)?;
        if allowed { Ok(()) } else { Err(paused()) }
    }
    fn cancelled(&mut self) -> bool {
        status(&self.db.conn)
            .and_then(|state| self.valid(&self.db.conn, &state))
            .map(|v| !v)
            .unwrap_or(true)
    }
}

fn source_matches(
    db: &Store,
    request: &SendRequest,
    binding: &SendBinding,
) -> Result<SourceConfig> {
    let config = db.source_config()?;
    let SourceConfig::Database(settings) = &config else {
        return Err(error(
            "E_SEND_SOURCE_REQUIRED",
            "sender_test",
            "单次试发必须绑定已认证数据库来源",
            "先配置、认证来源并从真实列表选择会话",
        ));
    };
    let same_root = std::fs::canonicalize(&settings.db_storage_root)
        .ok()
        .zip(std::fs::canonicalize(&binding.source.db_storage_root).ok())
        .is_some_and(|(a, b)| a == b);
    if binding.process.pid == 0
        || binding.process.creation_filetime == 0
        || binding.source.source_binding.trim().is_empty()
        || !same_root
        || settings.expected_account_id != binding.source.account_id
        || binding.source.account_id != request.conversation.account_id
        || binding.native_talker != request.conversation.id
        || !request.conversation.identity_verified
    {
        return Err(error(
            "E_SEND_BINDING",
            "sender_test",
            "来源、账号、原生会话或进程绑定不完整或不一致",
            "核对已认证来源和精确的PID/创建时间，不使用昵称绑定",
        ));
    }
    Ok(config)
}

fn send_test(
    db: &Store,
    source: AdapterClient,
    factory: SendBackendFactory,
    session: &str,
    request: &SendRequest,
    binding: &SendBinding,
    cancel: Arc<AtomicBool>,
    preflight_only: bool,
    retry_preflight: bool,
) -> Result<SendReport> {
    let expected_operation = if preflight_only {
        preflight_operation(&request.conversation, &binding.process, &request.text)
    } else {
        test_operation(&request.conversation, &binding.process, &request.text)
    };
    if !request.operation_id.starts_with("sender-test:")
        || request.operation_id != expected_operation
        || request.text.trim().is_empty()
        || request.text.len() > 32768
        || request.text.contains('\0')
    {
        return Err(error(
            "E_SEND_TEST_INPUT",
            "sender_test",
            "单次发送身份或正文格式无效",
            "使用明确的所选会话及项目内UTF-8正文文件",
        ));
    }
    if let Some(report) = db.sender_report(&request.operation_id)? {
        if report.preflight_only != preflight_only {
            return Err(error(
                "E_SEND_TEST_INPUT",
                "sender_test",
                "持久结果与请求检查模式不一致，未重放结果",
                "核对操作身份与原始结果",
            ));
        }
        if retry_preflight {
            check_preflight_retry(&report, &request.operation_id)?;
        } else {
            return Ok(report);
        }
    } else if retry_preflight {
        return Err(preflight_retry_error());
    }
    let source_config = source_matches(db, request, binding)?;
    let initial = db
        .configs()?
        .into_iter()
        .find(|c| c.conversation == request.conversation)
        .ok_or_else(|| error(
            "E_SEND_NOT_SELECTED",
            "sender_test",
            "会话尚未明确选择",
            "从真实名单select；试发不会自动选择或启用回复",
        ))?;
    let baseline = latest_digest(db, &request.conversation)?;
    if cancel.load(Ordering::SeqCst) || db.control()? != "running" { return Err(paused()); }
    if source.authenticated_source()? != binding.source {
        return Err(error(
            "E_SEND_BINDING",
            "sender_prepare",
            "来源身份在准备前不一致",
            "重新核对来源，不尝试发送",
        ));
    }
    let token = source.prepare_send_observation(request.conversation.clone())?;
    if token.conversation != request.conversation
        || token.opaque.trim().is_empty()
        || source.authenticated_source()? != binding.source
    {
        return Err(error(
            "E_SEND_BINDING",
            "sender_prepare",
            "发送前观察不属于同一认证来源和会话",
            "重新核对来源，不尝试发送",
        ));
    }
    let tx = immediate(db)?;
    let mut state = status(&tx)?;
    if state.session != session
        || state.kind != "sender_test"
        || !state.drained()
        || revision(&tx)? != state.admitted_revision
        || get(&tx, "control")?.as_deref() != Some("running")
    {
        return Err(paused());
    }
    let selected: Option<String> = tx
        .query_row(
            "SELECT json FROM config WHERE account=?1 AND conversation=?2",
            params![request.conversation.account_id, request.conversation.id],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    let cfg: super::config::ConversationConfig = selected
        .map(|v| serde_json::from_str(&v).map_err(json_error))
        .transpose()?
        .ok_or_else(|| {
            error(
                "E_SEND_NOT_SELECTED",
                "sender_test",
                "会话尚未明确选择",
                "从真实名单select；试发不会自动选择或启用回复",
            )
        })?;
    if cancel.load(Ordering::SeqCst)
        || cfg.reply_generation != initial.reply_generation
        || cfg.conversation != request.conversation
        || db.source_config()? != source_config
        || latest_digest(db, &request.conversation)? != baseline
        || db.conversation(&request.conversation.account_id, &request.conversation.id)? != request.conversation
    {
        return Err(paused());
    }
    let generation = i64::try_from(cfg.reply_generation).map_err(|_| paused())?;
    let inserted = if retry_preflight {
        // Recheck the actual row in the admission transaction, after source
        // preparation. Keep the old failure until the new attempt is admitted.
        let prior: Option<(String, Option<String>)> = tx.query_row(
            "SELECT state,detail FROM jobs WHERE operation=?1 AND account=?2 AND conversation=?3",
            params![request.operation_id, request.conversation.account_id, request.conversation.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional().map_err(sql_error)?;
        let (job_state, detail) = prior.ok_or_else(preflight_retry_error)?;
        if job_state != "failed" { return Err(preflight_retry_error()); }
        let prior: SendReport = serde_json::from_str(&detail.ok_or_else(preflight_retry_error)?)
            .map_err(|_| preflight_retry_error())?;
        check_preflight_retry(&prior, &request.operation_id)?;
        tx.execute(
            "UPDATE jobs SET state='sending',reply=NULL,detail=NULL,generation=?2 WHERE operation=?1 AND state='failed'",
            params![request.operation_id, generation],
        ).map_err(sql_error)?
    } else {
        tx.execute("INSERT OR IGNORE INTO jobs(operation,account,conversation,message,state,reply,detail,created,generation) VALUES(?1,?2,?3,?1,'sending',NULL,NULL,?4,?5)",params![request.operation_id,request.conversation.account_id,request.conversation.id,now_ms(),generation]).map_err(sql_error)?
    };
    if inserted != 1 {
        return Err(error(
            "E_SEND_ALREADY_ATTEMPTED",
            "sender_test",
            "相同单次任务已有持久结果或中断记录，未重新调用后端",
            "查看jobs及status；unknown禁止盲目重发",
        ));
    }
    let admitted_revision = revision(&tx)?;
    state.active_operation = Some(request.operation_id.clone());
    state.binding = Some(binding.clone());
    state.filehelper_trial_process = None;
    state.recovery = None;
    state.phase = None;
    state.preflight_only = preflight_only;
    state.admitted_revision = admitted_revision;
    state.acknowledged_revision = None;
    state.ui_quiescence = Some(UiQuiescence::Untouched);
    state.gate_restoration = Some(GateRestoration::NotOpened);
    state.input_empty = None;
    put(&tx, STATUS, &encode(&state)?)?;
    tx.commit().map_err(sql_error)?;
    let mut backend = match factory() {
        Ok(backend) => backend,
        Err(d) => return no_backend(db, session, request, d),
    }; // Constructed only on this worker; must be inert.
    if backend.capability().support == Support::Unavailable {
        return no_backend(
            db,
            session,
            request,
            error(
                "E_SEND_UNAVAILABLE",
                "sender_test",
                "当前后端不提供单次发送",
                "查看原生实现边界；配置不能提升能力",
            ),
        );
    }
    let mut gate = PersistentGate {
        db,
        session,
        request,
        binding,
        source_config,
        generation: cfg.reply_generation,
        latest_message: baseline,
        revision: admitted_revision,
        cancel,
        preflight_only,
        preflight_passed: false,
    };
    let outcome = backend.send(request, binding, &mut gate);
    // Persist the UI terminal boundary before querying the source again. A slow
    // database observation must not hold a safely drained pause hostage.
    let mut report = complete_native(db, session, request, outcome, gate.preflight_passed)?;
    if report.outcome.phase >= SendPhase::InvokeStarted {
        report.observation = observe_after_send(
            &source,
            &binding.source,
            &token,
            &request.text,
            &gate.cancel,
            report.outcome.phase == SendPhase::InvokeReturned,
        );
        for diagnostic in &mut report.observation.diagnostics {
            redact_report_error(diagnostic, "sender_observe");
        }
        if report.observation.state == SendObservationState::UniqueObserved
            && report.observation.source_message_ids.len() == 1
        {
            report.outcome.result.source_message_id =
                report.observation.source_message_ids.first().cloned();
        }
        // A matched row is an observation, never causal confirmation of Invoke.
        save_report(db, &report)?;
    }
    Ok(report)
}

#[cfg(windows)]
pub(super) mod main_chat;
fn observe_after_send(
    source: &AdapterClient,
    expected: &AuthenticatedSource,
    token: &SendObservationToken,
    text: &str,
    cancel: &AtomicBool,
    submission_returned: bool,
) -> SendObservation {
    // The outgoing row can become visible after the first clean snapshot.
    // A concurrent source write can also invalidate a snapshot. Reuse the
    // original baseline and text in both cases, and never resubmit.
    const MAX_READS: usize = 3;
    for attempt in 0..MAX_READS {
        let observation = (|| {
            let binding_error = || error(
                "E_SEND_OBSERVATION_BINDING", "sender_observe",
                "提交后的认证来源或消息标识不一致，无法核实该次观察",
                "保留原操作，核对同一账号和会话；不要重投",
            );
            if &source.authenticated_source()? != expected {
                return Err(binding_error());
            }
            let observed = source.observe_send(token.clone(), text.to_owned())?;
            if &source.authenticated_source()? != expected
                || (observed.state == SendObservationState::UniqueObserved
                    && !matches!(observed.source_message_ids.as_slice(), [id] if !id.trim().is_empty()))
            {
                return Err(binding_error());
            }
            Ok(observed)
        })()
            .unwrap_or_else(|d| SendObservation {
                state: SendObservationState::Unverifiable,
                source_message_ids: vec![],
                diagnostics: vec![d],
            });
        let changed = observation.state == SendObservationState::Unverifiable
            && observation.source_message_ids.is_empty()
            && !observation.diagnostics.is_empty()
            && observation.diagnostics.iter().all(|d| d.code == "SOURCE_CHANGED"
                && d.module == "database_source" && d.stage == "capture" && d.retryable);
        let not_visible_yet = submission_returned
            && observation.state == SendObservationState::NotObserved
            && observation.source_message_ids.is_empty()
            && observation.diagnostics.iter().all(|d| d.code == "SOURCE_OBSERVATION_NOT_CAUSAL");
        if (!changed && !not_visible_yet)
            || attempt + 1 == MAX_READS
            || cancel.load(Ordering::SeqCst)
        {
            return observation;
        }
        for _ in 0..5 {
            thread::sleep(Duration::from_millis(50));
            if cancel.load(Ordering::SeqCst) { return observation; }
        }
    }
    unreachable!("bounded observation returns on its last attempt")
}

// A backend failure may echo an entire draft, token or response. Keep its
// machine code, never a truncated prefix of those free-form fields.
fn redact_report_error(d: &mut Diagnostic, stage: &str) {
    let code: &str = if !d.code.is_empty() && d.code.len() <= 64
        && d.code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        &d.code
    } else {
        "E_SEND_BACKEND"
    };
    let message = match (stage, code) {
        ("sender_observe", _) => "来源观察结果有限，不能用作送达回执",
        (_, "E_SEND_PREFLIGHT_ONLY") => "仅做前置检查，未准许写入或提交",
        (_, "E_SEND_PAUSED") => "发送控制或当前会话已变化，未准许下一动作",
        _ => "发送后端未完成本次操作或结果仍待核实",
    };
    let retryable = d.retryable;
    *d = error(code, stage, message, "查看发送阶段和错误码，核对原操作，结果未知时不要重投");
    d.retryable = retryable;
}

fn save_report(db: &Store, report: &SendReport) -> Result<()> {
    let state = match report.outcome.result.state {
        SendState::Confirmed => "confirmed",
        SendState::Failed => "failed",
        SendState::Unknown => "unknown",
    };
    db.conn.execute("UPDATE jobs SET state=?2,detail=?3 WHERE operation=?1 AND state IN ('sending','unknown','failed')",params![report.operation_id,state,encode(report)?]).map_err(sql_error)?;
    Ok(())
}
fn complete_native(
    db: &Store,
    session: &str,
    request: &SendRequest,
    mut outcome: SendAttemptOutcome,
    preflight_passed: bool,
) -> Result<SendReport> {
    let tx = immediate(db)?;
    let mut state = status(&tx)?;
    if state.session != session || state.active_operation.as_deref() != Some(&request.operation_id)
    {
        return Err(paused());
    }
    let admitted = state.phase;
    // Admission is durable evidence of what could have run after worker loss.
    // Only a matching terminal result can establish that the first write
    // admission was unused. Keep the admitted phase for replay prevention.
    let refused_before_write = admitted == Some(SendPhase::DraftWriteStarted)
        && outcome.phase == SendPhase::DraftWriteStarted
        && outcome.ui_quiescence == UiQuiescence::Untouched
        && outcome.result.state == SendState::Failed
        && outcome.gate_restoration == GateRestoration::Restored;
    let incoherent = outcome.result.operation_id != request.operation_id
        || outcome.phase != admitted.unwrap_or(SendPhase::Preflight);
    if let Some(phase) = admitted {
        outcome.phase = outcome.phase.max(phase);
    }
    let attempted = outcome.phase >= SendPhase::DraftWriteStarted;
    let invoked = outcome.phase >= SendPhase::InvokeStarted;
    if invoked || incoherent || outcome.result.state == SendState::Confirmed {
        outcome.result.state = SendState::Unknown;
    }
    outcome.result.operation_id = request.operation_id.clone();
    outcome.result.source_message_id = None;
    outcome.result.evidence = match outcome.phase {
        SendPhase::Preflight => "只到达前置检查，未准许写入或提交",
        SendPhase::DraftWriteStarted | SendPhase::DraftWritten => "已准许草稿写入，未准许提交",
        SendPhase::InvokeStarted => "已准许提交，尚未核实返回或送达",
        SendPhase::InvokeReturned => "提交调用已返回，尚未核实送达",
    }.into();
    if let Some(d) = &mut outcome.result.diagnostic {
        // The native transport already reconstructs its diagnostic from
        // fixed codes and validated geometry. Preserve that structured detail.
        if d.module != "windows_sender" {
            redact_report_error(d, "sender_result");
        }
        d.conversation_id = None;
    }
    if incoherent {
        outcome.result.evidence = "后端阶段与准入记录不一致，未核实送达".into();
        outcome.result.diagnostic = Some(error(
            "E_SEND_EVIDENCE",
            "sender_result",
            "后端阶段或操作身份不一致，保留未决结果",
            "不得重发；核对原生阶段协议及界面状态",
        ));
    }
    let safe_ui = match outcome.ui_quiescence {
        UiQuiescence::Untouched => !attempted || refused_before_write,
        UiQuiescence::Drained => !attempted || outcome.input_empty == Some(true),
        UiQuiescence::Unresolved => false,
    };
    let safe_gate = matches!(
        outcome.gate_restoration,
        GateRestoration::NotOpened | GateRestoration::Restored
    );
    let safe = !incoherent && safe_ui && safe_gate;
    state.active_operation = None;
    state.phase = if admitted.is_none() && !attempted {
        None
    } else {
        Some(outcome.phase)
    };
    state.ui_quiescence = Some(outcome.ui_quiescence);
    state.gate_restoration = Some(outcome.gate_restoration);
    state.input_empty = outcome.input_empty;
    state.needs_attention |= !safe;
    if !safe {
        state.attention_process = state.binding.as_ref().map(|b| b.process.clone());
    }
    if safe && !state.needs_attention {
        state.acknowledged_revision = Some(revision(&tx)?);
    }
    let report = SendReport {
        operation_id: request.operation_id.clone(),
        preflight_only: state.preflight_only,
        preflight_passed,
        attempted,
        outcome,
        observation: unobserved(invoked),
    };
    let job_state = if report.outcome.result.state == SendState::Failed {
        "failed"
    } else {
        "unknown"
    };
    tx.execute(
        "UPDATE jobs SET state=?2,detail=?3 WHERE operation=?1",
        params![request.operation_id, job_state, encode(&report)?],
    )
    .map_err(sql_error)?;
    put(&tx, STATUS, &encode(&state)?)?;
    tx.commit().map_err(sql_error)?;
    Ok(report)
}
fn unobserved(invoked: bool) -> SendObservation {
    SendObservation {
        state: if invoked {
            SendObservationState::Unverifiable
        } else {
            SendObservationState::NotObserved
        },
        source_message_ids: vec![],
        diagnostics: vec![],
    }
}

fn interrupt(db: &Store, session: &str, request: &SendRequest, code: &str) -> Result<SendReport> {
    let state = status(&db.conn)?;
    if state.active_operation.as_deref() != Some(&request.operation_id) {
        return Err(error(
            code,
            "sender_worker",
            "发送worker在准入前退出",
            "检查诊断；未进入后端阶段",
        ));
    }
    complete_native(
        db,
        session,
        request,
        interrupted_outcome(&request.operation_id, state.phase, code),
        false,
    )
}

fn interrupted_outcome(operation: &str, phase: Option<SendPhase>, code: &str) -> SendAttemptOutcome {
    let touched = phase.is_some();
    SendAttemptOutcome {
        submission_method: None,
        result: SendResult {
            operation_id: operation.to_owned(),
            state: if touched || code == "E_RESTART_DURING_SEND" {
                SendState::Unknown
            } else {
                SendState::Failed
            },
            source_message_id: None,
            evidence: code.into(),
            diagnostic: Some(error(
                code,
                "sender_worker",
                "发送worker异常退出；未决副作用不能由线程结束证明已取消",
                "查看status，保留unknown且不重发",
            )),
        },
        phase: phase.unwrap_or(SendPhase::Preflight),
        ui_quiescence: if touched {
            UiQuiescence::Unresolved
        } else {
            UiQuiescence::Untouched
        },
        gate_restoration: if touched {
            GateRestoration::Unconfirmed
        } else {
            GateRestoration::NotOpened
        },
        input_empty: None,
        input_inspection: None,
    }
}

fn no_backend(
    db: &Store,
    session: &str,
    request: &SendRequest,
    diagnostic: Diagnostic,
) -> Result<SendReport> {
    complete_native(
        db,
        session,
        request,
        SendAttemptOutcome {
            submission_method: None,
            result: SendResult {
                operation_id: request.operation_id.clone(),
                state: SendState::Failed,
                source_message_id: None,
                evidence: "后端不可用；未准许界面动作".into(),
                diagnostic: Some(diagnostic),
            },
            phase: SendPhase::Preflight,
            ui_quiescence: UiQuiescence::Untouched,
            gate_restoration: GateRestoration::NotOpened,
            input_empty: None,
            input_inspection: None,
        },
        false,
    )
}
