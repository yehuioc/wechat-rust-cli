//! Own synthetic processes/files only. Never queries WeChat, windows or accounts.
#![cfg(all(windows, debug_assertions))]
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
use wechat_cli::{
    adapter::SendGate,
    domain::*,
    windows::sender::{
        self,
        testing::{self, Behavior},
    },
};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .join(format!(
                "windows-sender-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("gate.byte"), b"0").unwrap();
        Self(path)
    }
    fn actions(&self) -> String {
        fs::read_to_string(self.0.join("gate.actions")).unwrap_or_default()
    }
    fn restored(&self) {
        assert_eq!(fs::read(self.0.join("gate.byte")).unwrap(), b"0");
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let base =
            fs::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp")).unwrap();
        assert!(fs::canonicalize(&self.0).unwrap().starts_with(base));
        fs::remove_dir_all(&self.0).unwrap();
    }
}
#[derive(Default)]
struct Gate {
    phases: Vec<SendPhase>,
    reject: Option<SendPhase>,
    cancel_after: Option<SendPhase>,
}
impl SendGate for Gate {
    fn checkpoint(&mut self, phase: SendPhase) -> Result<()> {
        self.phases.push(phase);
        if self.reject == Some(phase) {
            Err(Diagnostic::new(
                "SYNTHETIC_REJECTED",
                "synthetic",
                "checkpoint",
                "synthetic",
                "synthetic",
            ))
        } else {
            Ok(())
        }
    }
    fn cancelled(&mut self) -> bool {
        self.cancel_after
            .is_some_and(|phase| self.phases.contains(&phase))
    }
}
fn program() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wechat-cli"))
}

#[test]
fn caller_verified_flag_does_not_authorize_a_mismatched_binding() {
    let temp = Temp::new();
    let (request, mut binding) = testing::fixtures(&temp.0);
    binding.source.account_id = "wrong-synthetic-account".into();
    let mut sender = sender::create().unwrap();
    let mut gate = Gate::default();
    let out = sender.send(&request, &binding, &mut gate);
    assert_eq!(out.phase, SendPhase::Preflight);
    assert_eq!(out.ui_quiescence, UiQuiescence::Untouched);
    assert_eq!(out.gate_restoration, GateRestoration::NotOpened);
    assert!(gate.phases.is_empty());
    assert!(temp.actions().is_empty());
    temp.restored();
}

#[test]
fn constructor_is_inert_and_synthetic_ui_success_never_manufactures_delivery() {
    assert_eq!(
        sender::create().unwrap().capability().support,
        Support::Unverified
    );
    let temp = Temp::new();
    let mut gate = Gate::default();
    let outcome = testing::run(&program(), &temp.0, Behavior::Success, &mut gate);
    assert_eq!(outcome.phase, SendPhase::InvokeReturned, "{outcome:?}");
    assert_eq!(outcome.result.state, SendState::Unknown);
    assert_eq!(outcome.ui_quiescence, UiQuiescence::Drained);
    assert_eq!(outcome.input_empty, Some(true));
    assert_eq!(outcome.gate_restoration, GateRestoration::Restored);
    assert_eq!(
        gate.phases,
        vec![
            SendPhase::Preflight,
            SendPhase::DraftWriteStarted,
            SendPhase::DraftWritten,
            SendPhase::InvokeStarted,
            SendPhase::InvokeReturned
        ]
    );
    assert_eq!(temp.actions(), "prepare\nwrite\ninvoke\n");
    temp.restored();
    let json = serde_json::to_string(&outcome).unwrap();
    assert!(!json.contains("synthetic-body-sentinel"));
    assert!(!json.contains(&temp.0.to_string_lossy().to_string()));
}

#[test]
fn existing_or_unexplained_drafts_are_never_written() {
    for behavior in [Behavior::DraftNonempty, Behavior::EmbeddedDraft] {
        let temp = Temp::new();
        let out = testing::run(&program(), &temp.0, behavior, &mut Gate::default());
        assert_eq!(out.phase, SendPhase::Preflight, "{out:?}");
        assert_eq!(out.ui_quiescence, UiQuiescence::Untouched);
        assert_eq!(
            out.gate_restoration,
            GateRestoration::Restored,
            "synthetic UI preflight must actually run: {out:?}"
        );
        assert_eq!(temp.actions(), "prepare\n");
        assert!(!temp.actions().contains("write"));
        assert!(!temp.actions().contains("invoke"));
        temp.restored();
    }
}

#[test]
fn consumed_input_does_not_confirm_a_posted_queue_has_drained() {
    let temp = Temp::new();
    let out = testing::run(&program(), &temp.0, Behavior::ConsumedQueueUnconfirmed, &mut Gate::default());
    assert_eq!(out.phase, SendPhase::InvokeReturned);
    assert_eq!(out.input_empty, Some(true));
    assert_eq!(out.ui_quiescence, UiQuiescence::Unresolved);
    assert_eq!(out.result.state, SendState::Unknown);
    assert_eq!(out.result.diagnostic.unwrap().code, "WX_SEND_POST_QUEUE_UNCONFIRMED");
    assert_eq!(out.gate_restoration, GateRestoration::Restored);
    assert_eq!(temp.actions(), "prepare\nwrite\ninvoke\n");
    temp.restored();
}

#[test]
fn popup_after_submit_preserves_unknown_draft_and_blocks_handoff() {
    let temp = Temp::new();
    let out = testing::run(&program(), &temp.0, Behavior::PopupAfterInvoke, &mut Gate::default());
    assert_eq!(out.phase, SendPhase::InvokeReturned);
    assert_eq!(out.input_empty, None);
    assert_eq!(out.ui_quiescence, UiQuiescence::Unresolved);
    assert_eq!(out.result.state, SendState::Unknown);
    assert_eq!(out.gate_restoration, GateRestoration::Restored);
    assert_eq!(out.result.diagnostic.unwrap().code, "WX_SEND_POST_DISABLED_WITH_POPUP");
    assert_eq!(temp.actions(), "prepare\nwrite\ninvoke\n");
    temp.restored();
}

#[test]
fn geometry_refusal_reaches_controller_with_safe_details_and_no_write_permission() {
    let temp = Temp::new();
    let mut gate = Gate::default();
    let out = testing::run(&program(), &temp.0, Behavior::GeometryRejected, &mut gate);
    assert_eq!(out.phase, SendPhase::Preflight);
    assert_eq!(out.ui_quiescence, UiQuiescence::Untouched);
    assert_eq!(out.gate_restoration, GateRestoration::Restored);
    assert_eq!(gate.phases, vec![SendPhase::Preflight]);
    assert_eq!(temp.actions(), "prepare\n");
    let d = out.result.diagnostic.as_ref().unwrap();
    assert_eq!(d.code, "WX_SEND_POST_GEOMETRY_INVALID");
    assert_eq!(d.message, "窗口消息坐标检查拒绝：按钮矩形为空或反向；screen=[0, 0, 0, 0]；mapped=[31992, 32000, 31992, 32000]；client=[0, 0, 144, 20]");
    let encoded = serde_json::to_string(&out).unwrap();
    assert!(!encoded.contains("synthetic-body-sentinel"));
    assert!(!encoded.contains(&temp.0.to_string_lossy().to_string()));
    temp.restored();
}

#[test]
fn anonymous_draft_refusal_survives_native_protocol_sanitizers_without_new_actions() {
    for (behavior, expected) in [
        (Behavior::EmptyTextChild, "ds2_input_shape"),
        (Behavior::EmbeddedDraft, "ds2_input_shape"),
        (Behavior::NestedTextChild, "ds2_input_shape"),
        (Behavior::DraftMetadataError, "ds2_input_incomplete"),
        (Behavior::DraftMetadataUnsupported, "ds2_input_incomplete"),
        (Behavior::DraftMetadataTruncated, "ds2_input_incomplete"),
    ] {
        let temp = Temp::new();
        let mut gate = Gate::default();
        let out = testing::run(&program(), &temp.0, behavior, &mut gate);
        let diagnostic = out.result.diagnostic.as_ref().unwrap();
        assert_eq!(diagnostic.code, "WX_SEND_DRAFT_STRUCTURE_UNKNOWN");
        assert_eq!(diagnostic.stage, expected);
        assert!(diagnostic.stage.len() <= 64 && diagnostic.stage.is_ascii());
        assert_eq!(out.phase, SendPhase::Preflight);
        assert_eq!(out.result.state, SendState::Failed);
        assert_eq!(
            out.input_empty, None,
            "Value emptiness must not become verified whole-input emptiness"
        );
        assert_eq!(out.ui_quiescence, UiQuiescence::Untouched);
        assert_eq!(out.gate_restoration, GateRestoration::Restored);
        assert_eq!(gate.phases, vec![SendPhase::Preflight]);
        assert_eq!(temp.actions(), "prepare\n");
        temp.restored();
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains("synthetic-body-sentinel"));
        assert!(!json.contains(&temp.0.to_string_lossy().to_string()));
    }
}

#[test]
fn four_preflight_observations_roundtrip_without_granting_write_or_invoke() {
    for (behavior, empty, marker, quote) in [
        (
            Behavior::InspectionEmptyViewport,
            InspectionBool::Yes,
            InspectionBool::No,
            InspectionBool::Unknown,
        ),
        (
            Behavior::InspectionQuoteOnly,
            InspectionBool::Yes,
            InspectionBool::No,
            InspectionBool::Yes,
        ),
        (
            Behavior::InspectionImageOnly,
            InspectionBool::No,
            InspectionBool::Yes,
            InspectionBool::Unknown,
        ),
        (
            Behavior::InspectionFileOnly,
            InspectionBool::No,
            InspectionBool::Yes,
            InspectionBool::Unknown,
        ),
    ] {
        let temp = Temp::new();
        let mut gate = Gate {
            reject: Some(SendPhase::DraftWriteStarted),
            ..Gate::default()
        };
        let case_name = format!("{behavior:?}");
        let expected_input_nodes = if matches!(behavior, Behavior::InspectionImageOnly) {
            4
        } else {
            2
        };
        let out = testing::run(&program(), &temp.0, behavior, &mut gate);
        let snapshot = out.input_inspection.as_ref().unwrap_or_else(|| {
            panic!("whole helper IPC must retain observations for {case_name}: {out:?}")
        });
        assert_eq!(snapshot.value_empty, empty);
        assert_eq!(snapshot.object_replacement, marker);
        assert_eq!(snapshot.quote_banner, quote);
        assert_eq!(snapshot.input_tree.nodes.len(), expected_input_nodes);
        assert_eq!(snapshot.input_tree.stop, InputTreeStop::Complete);
        assert_eq!(snapshot.input_tree.nodes[1].control_type, Some(50026));
        assert_eq!(snapshot.input_tree.nodes[1].class, InputFixedClass::QWidget);
        assert_eq!(
            snapshot.input_tree.nodes[1].viewport_id,
            InputViewportId::Qualified
        );
        assert_eq!(snapshot.text_range_reports_objects, InspectionBool::No);
        assert!(
            snapshot.scope_unverified,
            "zero reported objects and viewport anchors cannot prove absence"
        );
        if quote == InspectionBool::Yes {
            assert_eq!(snapshot.scope, ComposerScope::BoundedCommonAncestor);
        }
        assert_eq!(
            out.result.diagnostic.as_ref().unwrap().code,
            if empty == InspectionBool::Yes && quote != InspectionBool::Yes {
                "WX_SEND_CANCELLED"
            } else {
                "WX_SEND_DRAFT_STRUCTURE_UNKNOWN"
            }
        );
        assert_eq!(out.phase, SendPhase::Preflight);
        assert_eq!(out.result.state, SendState::Failed);
        assert_eq!(
            out.input_empty,
            if empty == InspectionBool::Yes && quote != InspectionBool::Yes {
                Some(true)
            } else {
                None
            }
        );
        assert_eq!(out.ui_quiescence, UiQuiescence::Untouched);
        assert_eq!(out.gate_restoration, GateRestoration::Restored);
        assert_eq!(
            gate.phases,
            if empty == InspectionBool::Yes && quote != InspectionBool::Yes {
                vec![SendPhase::Preflight, SendPhase::DraftWriteStarted]
            } else {
                vec![SendPhase::Preflight]
            }
        );
        assert_eq!(temp.actions(), "prepare\n");
        temp.restored();
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains("synthetic-body-sentinel"));
        assert!(!json.contains(&temp.0.to_string_lossy().to_string()));
        let decoded: SendAttemptOutcome = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.input_inspection.as_ref(), Some(snapshot));
    }
}

#[test]
fn truncated_and_failed_observations_survive_helper_ipc_as_unknowns() {
    for behavior in [
        Behavior::InspectionManyNodes,
        Behavior::InspectionOwnerChanged,
        Behavior::InspectionQueryFailure,
        Behavior::InspectionValueFailure,
        Behavior::DraftMetadataTruncated,
    ] {
        let temp = Temp::new();
        let out = testing::run(&program(), &temp.0, behavior.clone(), &mut Gate::default());
        let snapshot = out
            .input_inspection
            .as_ref()
            .expect("missing failed observation");
        assert!(snapshot.scope_unverified);
        assert_eq!(snapshot.quote_banner, InspectionBool::Unknown);
        match behavior {
            Behavior::InspectionManyNodes => {
                assert_eq!(snapshot.input_tree.stop, InputTreeStop::NodeLimit);
                assert_eq!(snapshot.input_tree.nodes.len(), 256);
            }
            Behavior::InspectionOwnerChanged => {
                assert_eq!(snapshot.input_tree.stop, InputTreeStop::OwnerChanged);
                assert_eq!(snapshot.input_tree.nodes.len(), 1);
            }
            Behavior::InspectionQueryFailure => {
                assert_eq!(snapshot.input_tree.property_errors, 1);
                assert_eq!(snapshot.input_tree.nodes[1].control_type, None);
                assert_eq!(snapshot.input_tree.nodes[1].class, InputFixedClass::Unknown);
            }
            Behavior::InspectionValueFailure => {
                assert_eq!(snapshot.value_empty, InspectionBool::Error);
                assert_eq!(snapshot.object_replacement, InspectionBool::Error);
            }
            Behavior::DraftMetadataTruncated => {
                assert_eq!(snapshot.input_tree.stop, InputTreeStop::TimeLimit)
            }
            _ => unreachable!(),
        }
        assert_eq!(out.phase, SendPhase::Preflight);
        assert_eq!(out.ui_quiescence, UiQuiescence::Untouched);
        assert_eq!(out.gate_restoration, GateRestoration::Restored);
        assert_eq!(temp.actions(), "prepare\n");
        temp.restored();
    }
}

#[test]
fn first_preflight_snapshot_is_retained_when_later_input_is_nonempty() {
    let temp = Temp::new();
    let out = testing::run(
        &program(),
        &temp.0,
        Behavior::NoopInvoke,
        &mut Gate::default(),
    );
    assert_eq!(
        out.input_inspection.as_ref().unwrap().value_empty,
        InspectionBool::Yes
    );
    assert_eq!(
        out.input_inspection.as_ref().unwrap().text_range_degenerate,
        InspectionBool::Yes
    );
    assert_eq!(out.input_empty, Some(false));
    assert_eq!(out.ui_quiescence, UiQuiescence::Unresolved);
    assert_eq!(temp.actions(), "prepare\nwrite\ninvoke\n");
    temp.restored();
}

#[test]
fn rejected_invoke_admission_retains_the_written_draft_without_sending_or_clearing() {
    let temp = Temp::new();
    let mut gate = Gate {
        reject: Some(SendPhase::InvokeStarted),
        ..Gate::default()
    };
    let out = testing::run(&program(), &temp.0, Behavior::Success, &mut gate);
    assert_eq!(out.phase, SendPhase::DraftWritten, "{out:?}");
    assert_eq!(out.ui_quiescence, UiQuiescence::Unresolved);
    assert_eq!(temp.actions(), "prepare\nwrite\n");
    temp.restored();
}

#[test]
fn binding_loss_after_write_admission_never_enters_the_write_call() {
    let temp = Temp::new();
    let mut gate = Gate::default();
    let out = testing::run(&program(), &temp.0, Behavior::BindingLostBeforeWrite, &mut gate);
    assert_eq!(out.phase, SendPhase::DraftWriteStarted);
    assert_eq!(gate.phases, [SendPhase::Preflight, SendPhase::DraftWriteStarted]);
    assert_eq!(out.result.state, SendState::Failed);
    assert_eq!(out.result.diagnostic.unwrap().code, "WX_SEND_TARGET_MISMATCH");
    assert_eq!(out.gate_restoration, GateRestoration::Restored);
    assert_eq!(temp.actions(), "prepare\n");
    temp.restored();
    assert_eq!(out.ui_quiescence, UiQuiescence::Untouched);
    assert_eq!(out.input_empty, None);
}

#[test]
fn preflight_only_transport_rejects_first_write_even_when_ui_preflight_passes() {
    let temp = Temp::new();
    let mut gate = Gate {
        reject: Some(SendPhase::DraftWriteStarted),
        ..Gate::default()
    };
    let out = testing::run(&program(), &temp.0, Behavior::Success, &mut gate);
    assert_eq!(out.phase, SendPhase::Preflight, "{out:?}");
    assert_eq!(out.result.state, SendState::Failed);
    assert_eq!(out.ui_quiescence, UiQuiescence::Untouched);
    assert_eq!(out.gate_restoration, GateRestoration::Restored);
    assert_eq!(
        gate.phases,
        vec![SendPhase::Preflight, SendPhase::DraftWriteStarted]
    );
    assert_eq!(temp.actions(), "prepare\n");
    temp.restored();
}

#[test]
fn noop_invoke_error_and_natural_exit_have_no_false_terminal_state_or_retry() {
    for behavior in [
        Behavior::NoopInvoke,
        Behavior::InvokeError,
        Behavior::ExitInvoke,
        Behavior::MalformedOutput,
    ] {
        let temp = Temp::new();
        let out = testing::run(&program(), &temp.0, behavior, &mut Gate::default());
        assert_eq!(out.result.state, SendState::Unknown, "{out:?}");
        assert_eq!(out.ui_quiescence, UiQuiescence::Unresolved);
        assert_eq!(temp.actions().matches("invoke").count(), 1);
        temp.restored();
    }
}

#[test]
fn hung_com_is_reaped_and_gate_restores_before_the_result_returns() {
    for behavior in [Behavior::HangWrite, Behavior::HangInvoke] {
        let temp = Temp::new();
        let start = Instant::now();
        let out = testing::run(&program(), &temp.0, behavior, &mut Gate::default());
        // Include both cold process starts as well as the synthetic lease.
        assert!(start.elapsed() < Duration::from_secs(6));
        assert_eq!(out.ui_quiescence, UiQuiescence::Unresolved, "{out:?}");
        assert_eq!(out.gate_restoration, GateRestoration::Restored);
        temp.restored();
        let owner: serde_json::Value =
            serde_json::from_slice(&fs::read(temp.0.join("gate.owners.json")).unwrap()).unwrap();
        if let Ok(handle) = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE,
                false,
                owner["child"].as_u64().unwrap() as u32,
            )
        } {
            let handle = Held(handle);
            assert_eq!(
                unsafe { WaitForSingleObject(handle.0, 0) },
                WAIT_OBJECT_0,
                "COM child survived controller return"
            );
        }
    }
}

#[test]
fn failed_gate_restoration_is_not_hidden_by_normal_ui_completion() {
    let temp = Temp::new();
    let out = testing::run(
        &program(),
        &temp.0,
        Behavior::RestoreFailure,
        &mut Gate::default(),
    );
    assert_eq!(
        out.gate_restoration,
        GateRestoration::Unconfirmed,
        "{out:?}"
    );
    assert_eq!(out.ui_quiescence, UiQuiescence::Unresolved);
    assert_eq!(out.result.state, SendState::Unknown);
    assert_eq!(fs::read(temp.0.join("gate.byte")).unwrap(), b"1");
}

#[test]
fn pause_after_invoke_admission_allows_completion_and_readonly_terminal_check() {
    let temp = Temp::new();
    let mut gate = Gate {
        cancel_after: Some(SendPhase::InvokeStarted),
        reject: Some(SendPhase::InvokeReturned),
        ..Gate::default()
    };
    let out = testing::run(&program(), &temp.0, Behavior::Success, &mut gate);
    assert_eq!(out.phase, SendPhase::InvokeReturned, "{out:?}");
    assert_eq!(out.ui_quiescence, UiQuiescence::Drained);
    assert_eq!(out.input_empty, Some(true));
    assert_eq!(out.result.state, SendState::Unknown);
    assert_eq!(out.gate_restoration, GateRestoration::Restored);
    assert_eq!(temp.actions(), "prepare\nwrite\ninvoke\n");
    temp.restored();
}

struct Held(HANDLE);
impl Drop for Held {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}
#[test]
fn rollback_owner_survives_actual_controller_termination_and_reaps_its_child() {
    let temp = Temp::new();
    let mut controller =
        testing::spawn_controller(&program(), &temp.0, Behavior::HangInvoke).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    let owner = loop {
        if let Ok(bytes) = fs::read(temp.0.join("gate.owners.json")) {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if temp.actions().contains("invoke") {
                    break value;
                }
            }
        }
        if Instant::now() >= until {
            let _ = controller.kill();
            let _ = controller.wait();
            panic!("synthetic invocation did not start");
        }
        thread::sleep(Duration::from_millis(10));
    };
    let guard = Held(
        unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE,
                false,
                owner["guard"].as_u64().unwrap() as u32,
            )
        }
        .unwrap(),
    );
    let child = Held(
        unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE,
                false,
                owner["child"].as_u64().unwrap() as u32,
            )
        }
        .unwrap(),
    );
    controller.kill().unwrap();
    controller.wait().unwrap();
    assert_eq!(unsafe { WaitForSingleObject(guard.0, 2500) }, WAIT_OBJECT_0);
    assert_eq!(unsafe { WaitForSingleObject(child.0, 1000) }, WAIT_OBJECT_0);
    temp.restored();
}

#[test]
fn a_quote_appearing_after_write_is_rechecked_before_invoke() {
    let temp = Temp::new();
    let out = testing::run(
        &program(),
        &temp.0,
        Behavior::QuoteAfterWrite,
        &mut Gate::default(),
    );
    assert_eq!(out.phase, SendPhase::DraftWriteStarted);
    assert_eq!(out.result.diagnostic.unwrap().stage, "ds2_quote");
    assert_eq!(out.ui_quiescence, UiQuiescence::Unresolved);
    assert_eq!(out.gate_restoration, GateRestoration::Restored);
    assert_eq!(temp.actions(), "prepare\nwrite\n");
    temp.restored();
}

#[test]
fn delayed_consumption_waits_readonly_and_never_repeats_invoke() {
    let temp = Temp::new();
    let out = testing::run(
        &program(),
        &temp.0,
        Behavior::DelayedConsume,
        &mut Gate::default(),
    );
    assert_eq!(out.phase, SendPhase::InvokeReturned, "{out:?}");
    assert_eq!(out.input_empty, Some(true));
    assert_eq!(out.ui_quiescence, UiQuiescence::Drained);
    assert_eq!(out.gate_restoration, GateRestoration::Restored);
    assert_eq!(out.result.state, SendState::Unknown);
    assert_eq!(temp.actions(), "prepare\nwrite\ninvoke\n");
    temp.restored();
}
