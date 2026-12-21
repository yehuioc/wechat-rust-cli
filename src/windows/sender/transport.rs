//! A short-lived rollback owner supervises a separate, killable COM child.
//! Only anonymous bounded pipes carry requests. No body or binding enters argv.
use super::*;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    thread,
    time::{Duration, Instant},
};

const MARKER: &str = "--internal-native-sender";
const FRAME_LIMIT: usize = 128 * 1024;
// At most 256 fixed-schema nodes across input/composer plus outcome metadata.
// Match the existing bounded request size; actual event encoding is checked.
pub(super) const EVENT_LIMIT: usize = 128 * 1024;
const LEASE: Duration = Duration::from_secs(10);

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Mode {
    Native(SubmissionMethod),
    #[cfg(debug_assertions)]
    Synthetic(super::testing::Scenario),
}
#[derive(Clone, Serialize, Deserialize)]
struct Boot {
    request: SendRequest,
    binding: SendBinding,
    mode: Mode,
}
#[derive(Serialize, Deserialize)]
enum Directive {
    Start(Boot),
    Allow(SendPhase),
    Cancel,
}
#[derive(Serialize, Deserialize)]
enum Event {
    Checkpoint(SendPhase),
    Complete(SendAttemptOutcome),
}

fn read_frame<T: DeserializeOwned>(input: &mut impl Read, limit: usize) -> std::io::Result<T> {
    let mut length = [0u8; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > limit {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(|_| std::io::ErrorKind::InvalidData.into())
}
fn write_frame<T: Serialize>(
    output: &mut impl Write,
    value: &T,
    limit: usize,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(|_| std::io::ErrorKind::InvalidData)?;
    if bytes.is_empty() || bytes.len() > limit {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    output.write_all(&(bytes.len() as u32).to_le_bytes())?;
    output.write_all(&bytes)?;
    output.flush()
}
fn reader<T: DeserializeOwned + Send + 'static>(
    mut pipe: impl Read + Send + 'static,
    limit: usize,
) -> (Receiver<std::io::Result<T>>, thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::sync_channel(8);
    let join = thread::spawn(move || {
        loop {
            let value = read_frame(&mut pipe, limit);
            let end = value.is_err();
            if tx.try_send(value).is_err() || end {
                break;
            }
        }
    });
    (rx, join)
}
fn writer<T: Serialize + Send + 'static>(
    mut pipe: impl Write + Send + 'static,
    limit: usize,
) -> (SyncSender<T>, thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::sync_channel(8);
    let join = thread::spawn(move || {
        while let Ok(value) = rx.recv() {
            if write_frame(&mut pipe, &value, limit).is_err() {
                break;
            }
        }
    });
    (tx, join)
}
fn launch(program: &Path, role: &str) -> std::io::Result<Child> {
    Command::new(program)
        .arg(MARKER)
        .arg(role)
        // All helpers remain in the caller's Job. A separately exiting parent
        // is handled through pipe EOF; termination of the whole Job is outside
        // the rollback guarantee. Do not retry with breakaway or another route.
        .creation_flags(0x08000000)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}
fn uncertain(
    request: &SendRequest,
    phase: SendPhase,
    restoration: GateRestoration,
    code: &str,
) -> SendAttemptOutcome {
    let mut out = failed(request, code);
    out.phase = phase;
    out.gate_restoration = restoration;
    if phase >= SendPhase::DraftWriteStarted {
        out.ui_quiescence = UiQuiescence::Unresolved;
        out.input_empty = None;
    }
    if phase >= SendPhase::InvokeStarted {
        out.result.state = SendState::Unknown;
    }
    out.result.evidence = "仅保留已准许的最高阶段；没有可核对的界面终态或送达证据".into();
    out
}
fn sanitize(mut out: SendAttemptOutcome) -> SendAttemptOutcome {
    if let Some(d) = out.result.diagnostic.take() {
        let code = if d.code.len() <= 64
            && d.code
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            d.code.as_str()
        } else {
            "WX_SEND_FAILURE"
        };
        let mut cleaned = diagnostic(code);
        if code == "WX_SEND_POST_GEOMETRY_INVALID" {
            if let Some(message) = geometry_diagnostic::normalize(&d.message) {
                cleaned.message = message;
            }
        }
        if d.stage.len() <= 64
            && d.stage
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            cleaned.stage = d.stage;
        }
        out.result.diagnostic = Some(cleaned);
    }
    out.input_inspection = out.input_inspection.map(inspection::normalize);
    fit_inspection(&mut out, EVENT_LIMIT);
    out
}
fn fit_inspection(out: &mut SendAttemptOutcome, limit: usize) {
    // Count actual JSON escaping and the Event wrapper, not an estimate. Keep
    // the hard pipe limit even for long/escaped operation IDs.
    loop {
        if serde_json::to_vec(&Event::Complete(out.clone())).is_ok_and(|bytes| bytes.len() <= limit)
        {
            break;
        }
        if !out
            .input_inspection
            .as_mut()
            .is_some_and(inspection::trim_one)
        {
            out.input_inspection = None;
            break;
        }
    }
}

pub(super) fn execute(
    request: &SendRequest,
    binding: &SendBinding,
    gate: &mut dyn SendGate,
    program: Option<&Path>,
    mode: Mode,
) -> SendAttemptOutcome {
    if let Err(d) = state::check_request(request, binding) {
        let mut out = failed(request, "WX_SEND_BINDING_INVALID");
        out.result.diagnostic = Some(d);
        return sanitize(out);
    }
    if gate.cancelled() {
        return failed(request, "WX_SEND_CANCELLED");
    }
    if let Err(d) = gate.checkpoint(SendPhase::Preflight) {
        let mut out = failed(request, "WX_SEND_CHECKPOINT");
        out.result.diagnostic = Some(d);
        return sanitize(out);
    }
    let program = match program
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(std::env::current_exe)
    {
        Ok(path) => path,
        Err(_) => return failed(request, "WX_SEND_EXECUTABLE"),
    };
    let mut child = match launch(&program, "guard") {
        Ok(child) => child,
        Err(e) => {
            let mut out = failed(request, "WX_SEND_GUARD_START");
            if let Some(d) = out.result.diagnostic.as_mut() {
                d.stage = format!("guard_start_win32_{}", e.raw_os_error().unwrap_or(0));
            }
            return out;
        }
    };
    let (commands, writing) = writer(child.stdin.take().expect("owned stdin"), FRAME_LIMIT);
    let (events, reading) =
        reader::<Event>(child.stdout.take().expect("owned stdout"), EVENT_LIMIT);
    let boot = Boot {
        request: request.clone(),
        binding: binding.clone(),
        mode,
    };
    let mut phase = SendPhase::Preflight;
    let mut result = None;
    let mut stopped = false;
    if commands.try_send(Directive::Start(boot)).is_err() {
        stopped = true;
    }
    loop {
        if !stopped && gate.cancelled() {
            stopped = true;
            // An admitted write/Invoke is already in flight. Let it report its
            // completion and read-only postcondition within the existing lease;
            // pause must not manufacture an unresolved action by killing it.
            if matches!(phase, SendPhase::Preflight | SendPhase::DraftWritten) {
                let _ = commands.try_send(Directive::Cancel);
            }
        }
        match events.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok(Event::Checkpoint(next))) => {
                let completion =
                    matches!(next, SendPhase::DraftWritten | SendPhase::InvokeReturned);
                if (stopped && !completion) || next as u8 != phase as u8 + 1 {
                    let _ = commands.try_send(Directive::Cancel);
                    stopped = true;
                    continue;
                }
                let result = gate.checkpoint(next);
                if result.is_ok() || completion {
                    phase = next;
                    if commands.try_send(Directive::Allow(next)).is_err() {
                        stopped = true;
                    }
                    // Completion acknowledgement never grants another
                    // mutation. Even a failed persistence notification may
                    // be followed by read-only cleanup, not another Invoke.
                    if result.is_err() {
                        stopped = true;
                        if next == SendPhase::DraftWritten {
                            let _ = commands.try_send(Directive::Cancel);
                        }
                    }
                } else {
                    let _ = commands.try_send(Directive::Cancel);
                    stopped = true;
                }
            }
            Ok(Ok(Event::Complete(out))) => {
                result = Some(out);
                break;
            }
            Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(_) => break,
        }
    }
    // Never kill the sole real rollback owner. It has its own monotonic lease,
    // restores independently of COM and observes this pipe closing as cancellation.
    drop(commands);
    let exited = child.wait().is_ok();
    let _ = writing.join();
    let _ = reading.join();
    if result.is_none() {
        while let Ok(Ok(Event::Complete(out))) = events.try_recv() {
            result = Some(out);
        }
    }
    let out = result.unwrap_or_else(|| {
        uncertain(
            request,
            phase,
            GateRestoration::Unconfirmed,
            "WX_SEND_GUARD_RESULT_MISSING",
        )
    });
    if !exited {
        return uncertain(
            request,
            phase.max(out.phase),
            GateRestoration::Unconfirmed,
            "WX_SEND_GUARD_EXIT_UNCONFIRMED",
        );
    }
    sanitize(out)
}

pub(super) fn worker_entry() -> Option<i32> {
    let args: Vec<_> = std::env::args_os().collect();
    if args.get(1).is_none_or(|s| s != MARKER) {
        return None;
    }
    if args.len() != 3 {
        return Some(90);
    }
    let role = args[2].to_str().unwrap_or("");
    if !matches!(role, "guard" | "ui" | "synthetic-controller") {
        return Some(90);
    }
    let (commands, _) = reader::<Directive>(std::io::stdin(), FRAME_LIMIT);
    let boot = match commands.recv_timeout(Duration::from_secs(3)) {
        Ok(Ok(Directive::Start(boot))) => boot,
        _ => return Some(91),
    };
    if state::check_request(&boot.request, &boot.binding).is_err() {
        return Some(92);
    }
    let result = match role {
        "guard" => guard_main(boot, commands),
        "ui" => ui_main(boot, commands),
        #[cfg(debug_assertions)]
        "synthetic-controller" => super::testing::controller(boot.request, boot.binding, boot.mode),
        _ => 90,
    };
    Some(result)
}

fn guard_main(boot: Boot, commands: Receiver<std::io::Result<Directive>>) -> i32 {
    let (output, output_thread) = writer::<Event>(std::io::stdout(), EVENT_LIMIT);
    let mut phase = SendPhase::Preflight;
    let lease: Result<Box<dyn super::gate::Lease>> = match &boot.mode {
        Mode::Native(_) => Err(crate::domain::Diagnostic::new(
            "E_NATIVE_UNAVAILABLE", "sender", "preflight",
            "公开版不支持进程内发送", "请使用微信手动确认发送",
        )),
        #[cfg(debug_assertions)]
        Mode::Synthetic(scenario) => super::testing::lease(scenario),
    };
    let mut lease = match lease {
        Ok(lease) => lease,
        Err(d) => {
            let mut out = failed(&boot.request, "WX_SEND_GATE_PREFLIGHT");
            out.result.diagnostic = Some(d);
            let _ = write_frame(
                &mut std::io::stdout(),
                &Event::Complete(sanitize(out)),
                EVENT_LIMIT,
            );
            return 1;
        }
    };
    let before_open = match commands.try_recv() {
        Err(TryRecvError::Empty) => true,
        _ => false,
    };
    let active = Instant::now();
    let enabled = if before_open {
        lease.enable()
    } else {
        Err(diagnostic("WX_SEND_CANCELLED"))
    };
    let mut result = None;
    let mut ui = None;
    let mut pipes = None;
    let lease_duration = match &boot.mode {
        Mode::Native(_) => LEASE,
        #[cfg(debug_assertions)]
        Mode::Synthetic(s) => Duration::from_millis(s.lease_ms),
    };
    if let Err(d) = enabled {
        let mut out = failed(&boot.request, "WX_SEND_GATE_ENABLE");
        out.result.diagnostic = Some(d);
        result = Some(out);
    } else if let Ok(program) = std::env::current_exe() {
        match launch(&program, "ui") {
            Ok(mut child) => {
                lease.child(child.id());
                let (to_ui, writing) =
                    writer(child.stdin.take().expect("owned stdin"), FRAME_LIMIT);
                let (from_ui, reading) =
                    reader::<Event>(child.stdout.take().expect("owned stdout"), EVENT_LIMIT);
                let _ = to_ui.try_send(Directive::Start(boot.clone()));
                ui = Some(child);
                pipes = Some((to_ui, from_ui, writing, reading));
            }
            Err(_) => result = Some(failed(&boot.request, "WX_SEND_UI_START")),
        }
    }
    let mut pending = None;
    while result.is_none() {
        if active.elapsed() >= lease_duration {
            break;
        }
        match commands.try_recv() {
            Ok(Ok(Directive::Allow(next)))
                if pending == Some(next) && next as u8 == phase as u8 + 1 =>
            {
                phase = next;
                pending = None;
                if pipes
                    .as_ref()
                    .is_none_or(|p| p.0.try_send(Directive::Allow(next)).is_err())
                {
                    break;
                }
            }
            Ok(_) | Err(TryRecvError::Disconnected) => break,
            Err(TryRecvError::Empty) => {}
        }
        if let Some((_, events, _, _)) = &pipes {
            match events.try_recv() {
                Ok(Ok(Event::Checkpoint(next)))
                    if pending.is_none() && next as u8 == phase as u8 + 1 =>
                {
                    pending = Some(next);
                    if output.try_send(Event::Checkpoint(next)).is_err() {
                        break;
                    }
                }
                Ok(Ok(Event::Complete(out))) => {
                    result = Some(out);
                }
                Ok(_) | Err(TryRecvError::Disconnected) => break,
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(child) = ui.as_mut() {
            if child.try_wait().ok().flatten().is_some() && result.is_none() {
                break;
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    // Recovery precedes child termination and any potentially blocking pipe join.
    let restoration = lease.restore();
    // A denied checkpoint has no action admission. Let that waiting child return
    // its read-only result after cancellation, with the lease already restored.
    // Otherwise preflight-only loses the snapshot precisely when preflight passes.
    if result.is_none() && pending.is_some() {
        if let Some((commands, events, _, _)) = &pipes {
            let _ = commands.try_send(Directive::Cancel);
            if let Ok(Ok(Event::Complete(out))) = events.recv_timeout(Duration::from_millis(200)) {
                result = Some(out);
            }
        }
    }
    let mut natural_exit = false;
    if let Some(child) = ui.as_mut() {
        if result.is_some() {
            let wait = Instant::now();
            while wait.elapsed() < Duration::from_millis(500)
                && child.try_wait().ok().flatten().is_none()
            {
                thread::sleep(Duration::from_millis(5));
            }
        }
        natural_exit = child.try_wait().ok().flatten().is_some();
        if !natural_exit {
            let _ = child.kill();
        }
        if !child.wait().is_ok_and(|status| status.success()) {
            natural_exit = false;
        }
    }
    if let Some((to_ui, events, writing, reading)) = pipes {
        drop(to_ui);
        let _ = writing.join();
        let _ = reading.join();
        // Child exit and the reader thread delivering its final frame race.
        // A successful exit alone is still not a terminal-state observation.
        if result.is_none() && natural_exit {
            if let Ok(Ok(Event::Complete(out))) = events.try_recv() {
                result = Some(out);
            }
        }
    }
    let mut out = match result {
        Some(out) if natural_exit || out.phase == SendPhase::Preflight => out,
        _ => uncertain(
            &boot.request,
            phase,
            restoration,
            "WX_SEND_UI_TERMINAL_UNCONFIRMED",
        ),
    };
    out.gate_restoration = restoration;
    if restoration == GateRestoration::Unconfirmed {
        out.ui_quiescence = UiQuiescence::Unresolved;
        out.result.diagnostic = Some(diagnostic("WX_SEND_GATE_RESTORE_UNCONFIRMED"));
    }
    // An exit status is not a postcondition: only run_ui can report Drained.
    let _ = output.try_send(Event::Complete(sanitize(out)));
    drop(output);
    let _ = output_thread.join();
    // Worker process exit closes its host-reader thread; it owns no remaining UI child.
    0
}

struct PipeGate {
    commands: Receiver<std::io::Result<Directive>>,
}
impl SendGate for PipeGate {
    fn checkpoint(&mut self, phase: SendPhase) -> Result<()> {
        write_frame(
            &mut std::io::stdout(),
            &Event::Checkpoint(phase),
            EVENT_LIMIT,
        )
        .map_err(|_| diagnostic("WX_SEND_PIPE"))?;
        match self.commands.recv_timeout(LEASE) {
            Ok(Ok(Directive::Allow(allowed))) if allowed == phase => Ok(()),
            _ => Err(diagnostic("WX_SEND_CANCELLED")),
        }
    }
    fn cancelled(&mut self) -> bool {
        !matches!(self.commands.try_recv(), Err(TryRecvError::Empty))
    }
}
fn ui_main(boot: Boot, commands: Receiver<std::io::Result<Directive>>) -> i32 {
    let mut gate = PipeGate { commands };
    let mut ui: Box<dyn state::UiDriver> = match &boot.mode {
        Mode::Native(method) => Box::new(super::super::native::NativeUi::with_method(*method)),
        #[cfg(debug_assertions)]
        Mode::Synthetic(scenario) => Box::new(super::testing::FakeUi::new(scenario.clone())),
    };
    let out = state::run_ui(&boot.request, &boot.binding, &mut gate, ui.as_mut());
    let _ = write_frame(
        &mut std::io::stdout(),
        &Event::Complete(sanitize(out)),
        EVENT_LIMIT,
    );
    0
}

#[cfg(debug_assertions)]
pub(super) fn start_test_controller(
    program: &Path,
    request: SendRequest,
    binding: SendBinding,
    scenario: super::testing::Scenario,
) -> std::io::Result<Child> {
    let mut child = launch(program, "synthetic-controller")?;
    write_frame(
        &mut child.stdin.take().expect("owned stdin"),
        &Directive::Start(Boot {
            request,
            binding,
            mode: Mode::Synthetic(scenario),
        }),
        FRAME_LIMIT,
    )?;
    Ok(child)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn populated() -> SendAttemptOutcome {
        // Wire-format tests also run in release, where the debug UI driver is absent.
        let request = SendRequest {
            operation_id: "\u{1}".repeat(512),
            conversation: Conversation {
                account_id: "test-account".into(),
                id: "test-chat".into(),
                display_name: "test".into(),
                kind: ConversationKind::Friend,
                identity_verified: true,
            },
            in_reply_to: "test-message".into(),
            text: "synthetic-body-sentinel".into(),
        };
        let mut out = failed(&request, "WX_SEND_DRAFT_STRUCTURE_UNKNOWN");
        let mut value = inspection::blank();
        value.input_tree.stop = InputTreeStop::Complete;
        value.input_tree.nodes = (0..inspection::MAX_NODES)
            .map(|i| InputInspectionNode {
                parent: if i == 0 { None } else { Some(0) },
                depth: if i == 0 { 0 } else { 1 },
                control_type: Some(50026),
                class: InputFixedClass::ValidatorTextEdit,
                qt: InspectionBool::Truncated,
                viewport_id: InputViewportId::Qualified,
                role: InputNodeRole::Unknown,
                is_control: InspectionBool::Truncated,
                is_content: InspectionBool::Truncated,
                has_children: InspectionBool::Truncated,
                value_pattern: InspectionBool::Truncated,
                text_pattern: InspectionBool::Truncated,
                text2_pattern: InspectionBool::Truncated,
                legacy_pattern: InspectionBool::Truncated,
            })
            .collect();
        out.input_inspection = Some(value);
        out
    }
    #[test]
    fn complete_fixed_schema_fits_real_frame_and_byte_clipping_uses_same_wire_encoding() {
        let full = sanitize(populated());
        let event = Event::Complete(full.clone());
        let bytes = serde_json::to_vec(&event).unwrap();
        assert!(
            bytes.len() > 4096 && bytes.len() <= EVENT_LIMIT,
            "{}",
            bytes.len()
        );
        assert_eq!(
            full.input_inspection
                .as_ref()
                .unwrap()
                .input_tree
                .nodes
                .len(),
            inspection::MAX_NODES
        );
        let mut wire = vec![];
        write_frame(&mut wire, &event, EVENT_LIMIT).unwrap();
        let Event::Complete(roundtrip) =
            read_frame::<Event>(&mut wire.as_slice(), EVENT_LIMIT).unwrap()
        else {
            panic!()
        };
        assert_eq!(full.input_inspection, roundtrip.input_inspection);

        let limit = bytes.len() - 1000;
        let mut clipped = full.clone();
        fit_inspection(&mut clipped, limit);
        let observation = clipped.input_inspection.as_ref().unwrap();
        assert!(observation.byte_truncated && observation.scope_unverified);
        assert_eq!(observation.input_tree.stop, InputTreeStop::ByteLimit);
        assert!(observation.input_tree.nodes.len() < inspection::MAX_NODES);
        wire.clear();
        write_frame(&mut wire, &Event::Complete(clipped.clone()), limit).unwrap();
        let Event::Complete(roundtrip) = read_frame::<Event>(&mut wire.as_slice(), limit).unwrap()
        else {
            panic!()
        };
        assert_eq!(clipped.input_inspection, roundtrip.input_inspection);
        for length in [0, (EVENT_LIMIT + 1) as u32] {
            assert!(
                read_frame::<Event>(&mut length.to_le_bytes().as_slice(), EVENT_LIMIT).is_err()
            );
        }
    }
    #[test]
    fn old_outcomes_remain_readable_and_diagnostic_strings_are_rebuilt() {
        let mut out = populated();
        out.submission_method = Some(SubmissionMethod::LegacyDefault);
        let d = out.result.diagnostic.as_mut().unwrap();
        d.message = "private draft sentinel".into();
        d.recovery = "private path sentinel".into();
        d.stage = "private name sentinel".into();
        let out = sanitize(out);
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains("sentinel"));
        assert_eq!(serde_json::from_str::<SendAttemptOutcome>(&json).unwrap().submission_method, Some(SubmissionMethod::LegacyDefault));
        let mut old = serde_json::to_value(out).unwrap();
        old.as_object_mut().unwrap().remove("input_inspection");
        old.as_object_mut().unwrap().remove("submission_method");
        let old = serde_json::from_value::<SendAttemptOutcome>(old).unwrap();
        assert!(old.input_inspection.is_none());
        assert!(old.submission_method.is_none());
    }

    #[test]
    fn geometry_diagnostic_survives_every_sanitize_and_wire_boundary_without_raw_text() {
        let mut out = populated();
        let expected = "窗口消息坐标检查拒绝：按钮矩形为空或反向；screen=[0, 0, 0, 0]；mapped=[31992, 32000, 31992, 32000]；client=[0, 0, 144, 20]；layout=[120, 120, 820, 920]";
        let mut d = diagnostic("WX_SEND_POST_GEOMETRY_INVALID");
        d.message = expected.into();
        d.recovery = "private sentinel".into();
        out.result.diagnostic = Some(d);
        for _ in 0..3 {
            let event = Event::Complete(sanitize(out));
            let mut wire = vec![];
            write_frame(&mut wire, &event, EVENT_LIMIT).unwrap();
            let Event::Complete(next) = read_frame(&mut wire.as_slice(), EVENT_LIMIT).unwrap() else { panic!() };
            out = next;
        }
        assert_eq!(out.result.diagnostic.as_ref().unwrap().message, expected);
        assert!(!serde_json::to_string(&out).unwrap().contains("sentinel"));
        out.result.diagnostic.as_mut().unwrap().message.push_str(" private sentinel");
        let rejected = sanitize(out);
        assert!(!serde_json::to_string(&rejected).unwrap().contains("sentinel"));
        assert_eq!(rejected.result.diagnostic.unwrap().message, diagnostic("WX_SEND_POST_GEOMETRY_INVALID").message);
    }
}
