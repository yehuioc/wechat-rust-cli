#![cfg(windows)]
//! Real CLI + Win32 metadata against an owned synthetic process, never WeChat.
use std::{fs, io::Read, path::PathBuf, process::{Child, Command, Stdio}, time::Duration};
use wechat_cli::{
    core::{sender::SenderStatus, store::{Store, encode}},
    domain::*,
    windows::process_lifetime::{self, ProcessLifetime},
};
use windows::Win32::{Foundation::{CloseHandle, FILETIME}, System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION}};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let base = fs::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp")).unwrap();
        assert!(self.0.starts_with(base));
        fs::remove_dir_all(&self.0).unwrap();
    }
}
struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) { drop(self.0.stdin.take()); let _ = self.0.kill(); let _ = self.0.wait(); }
}
fn instance(pid: u32) -> ProcessInstance {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).unwrap();
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let result = GetProcessTimes(handle, &mut c, &mut e, &mut k, &mut u);
        let _ = CloseHandle(handle);
        result.unwrap();
        ProcessInstance { pid, creation_filetime: (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime) }
    }
}
fn cli(t: &Temp, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_wechat-cli")).arg("--data-dir").arg(&t.0).args(args).output().unwrap()
}

#[test]
fn recovery_owned_child() {
    if std::env::var_os("WECHAT_RECOVERY_OWNED_TEST_CHILD").is_some() {
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes).unwrap();
    }
}

#[test]
fn real_cli_recovery_requires_owned_process_exit_and_retains_unknown() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp").join(format!("sender-recovery-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let t = Temp(fs::canonicalize(root).unwrap());
    let mut child = OwnedChild(Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "recovery_owned_child", "--nocapture"])
        .env("WECHAT_RECOVERY_OWNED_TEST_CHILD", "1")
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let original = instance(child.0.id());
    assert_eq!(process_lifetime::inspect(&original).unwrap(), ProcessLifetime::Running);
    let reused = ProcessInstance { creation_filetime: original.creation_filetime + 1, ..original.clone() };
    assert_eq!(process_lifetime::inspect(&reused).unwrap(), ProcessLifetime::Replaced);
    assert!(process_lifetime::inspect(&ProcessInstance { pid: 0, creation_filetime: 1 }).is_err());
    let db = Store::open(&t.0).unwrap();
    let state = SenderStatus {
        session: "synthetic-native-recovery".into(), kind: "sender_test".into(),
        binding: Some(SendBinding { source: AuthenticatedSource {
            account_id: "synthetic".into(), source_binding: "synthetic".into(), db_storage_root: t.0.join("synthetic-source"),
        }, process: original.clone(), native_talker: "synthetic".into() }),
        phase: Some(SendPhase::InvokeReturned), ui_quiescence: Some(UiQuiescence::Unresolved),
        gate_restoration: Some(GateRestoration::Unconfirmed), input_empty: Some(false),
        needs_attention: true, attention_process: Some(original.clone()), ..Default::default()
    };
    db.set_state("control", "stopped").unwrap();
    db.set_state("sender_status", &encode(&state).unwrap()).unwrap();
    db.conn.execute("INSERT INTO jobs VALUES('sender-test:old','synthetic','synthetic','old','unknown',NULL,'untouched-result',1,1)", []).unwrap();
    drop(db);
    let running = cli(&t, &["sender", "recover"]);
    assert!(!running.status.success());
    assert!(String::from_utf8_lossy(&running.stderr).contains("E_SEND_PROCESS_STILL_RUNNING"));
    assert!(Store::open(&t.0).unwrap().sender_control_status().unwrap().sender.needs_attention);
    drop(child.0.stdin.take());
    let started = std::time::Instant::now();
    while child.0.try_wait().unwrap().is_none() {
        assert!(started.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    let ended = process_lifetime::inspect(&original).unwrap();
    assert!(matches!(ended, ProcessLifetime::Exited | ProcessLifetime::Absent | ProcessLifetime::Replaced));
    let recovered = cli(&t, &["sender", "recover"]);
    assert!(recovered.status.success(), "{}", String::from_utf8_lossy(&recovered.stderr));
    let result: serde_json::Value = serde_json::from_slice(&recovered.stdout).unwrap();
    assert_eq!(result["state"]["manual_ready"], true);
    assert_eq!(result["state"]["control"], "stopped");
    assert_eq!(result["state"]["sender"]["gate_restoration"], "unconfirmed");
    let status: serde_json::Value = serde_json::from_slice(&cli(&t, &["status"]).stdout).unwrap();
    assert_eq!(status["sender"]["manual_ready"], true);
    let db = Store::open(&t.0).unwrap();
    assert_eq!(db.jobs(10).unwrap()[0].state, "unknown");
    assert_eq!(db.jobs(10).unwrap()[0].detail.as_deref(), Some("untouched-result"));
    assert!(!db.retry_job("sender-test:old").unwrap());
}
