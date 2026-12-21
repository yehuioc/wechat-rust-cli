//! Debug-only synthetic drivers for the production controller and state machine.
//! They cannot open a real process, UI window or account.
use super::*;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Child,
    thread,
    time::Duration,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Behavior {
    Success,
    DraftNonempty,
    EmbeddedDraft,
    EmptyTextChild,
    NestedTextChild,
    DraftMetadataError,
    DraftMetadataUnsupported,
    DraftMetadataTruncated,
    InspectionEmptyViewport,
    InspectionQuoteOnly,
    InspectionImageOnly,
    InspectionFileOnly,
    QuoteAfterWrite,
    BindingLostBeforeWrite,
    InspectionManyNodes,
    InspectionOwnerChanged,
    InspectionQueryFailure,
    InspectionValueFailure,
    WriteError,
    InvokeError,
    NoopInvoke,
    DelayedConsume,
    ConsumedQueueUnconfirmed,
    PopupAfterInvoke,
    GeometryRejected,
    HangWrite,
    HangInvoke,
    ExitInvoke,
    MalformedOutput,
    RestoreFailure,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Scenario {
    pub state_file: PathBuf,
    pub behavior: Behavior,
    pub lease_ms: u64,
}
fn safe_path(path: &Path) -> Result<()> {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    let parent = path
        .parent()
        .and_then(|p| fs::canonicalize(p).ok())
        .ok_or_else(|| diagnostic("WX_SEND_FAKE_PATH"))?;
    let base = fs::canonicalize(base).map_err(|_| diagnostic("WX_SEND_FAKE_PATH"))?;
    if !parent.starts_with(base) {
        return Err(diagnostic("WX_SEND_FAKE_PATH"));
    }
    if path.file_name().and_then(|n| n.to_str()) != Some("gate.byte") {
        return Err(diagnostic("WX_SEND_FAKE_PATH"));
    }
    for target in [
        path.to_owned(),
        path.with_extension("owners.json"),
        path.with_extension("actions"),
    ] {
        if fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(diagnostic("WX_SEND_FAKE_PATH"));
        }
    }
    Ok(())
}
pub fn fixtures(root: &Path) -> (SendRequest, SendBinding) {
    let conversation = Conversation {
        account_id: "synthetic-account".into(),
        id: "synthetic-talker".into(),
        display_name: "synthetic".into(),
        kind: ConversationKind::Friend,
        identity_verified: true,
    };
    (
        SendRequest {
            operation_id: "synthetic-operation".into(),
            conversation,
            in_reply_to: "synthetic-message".into(),
            text: "synthetic-body-sentinel".into(),
        },
        SendBinding {
            source: AuthenticatedSource {
                account_id: "synthetic-account".into(),
                db_storage_root: root.to_owned(),
                source_binding: "synthetic-source".into(),
            },
            process: ProcessInstance {
                pid: 123,
                creation_filetime: 456,
            },
            native_talker: "synthetic-talker".into(),
        },
    )
}
// The lease starts before launching the UI helper. Allow its observed cold
// startup cost without changing the production lease or the I/O deadlines.
const TEST_LEASE_MS: u64 = 3_000;

pub fn run(
    program: &Path,
    root: &Path,
    behavior: Behavior,
    gate: &mut dyn SendGate,
) -> SendAttemptOutcome {
    let (request, binding) = fixtures(root);
    transport::execute(
        &request,
        &binding,
        gate,
        Some(program),
        transport::Mode::Synthetic(Scenario {
            state_file: root.join("gate.byte"),
            behavior,
            lease_ms: TEST_LEASE_MS,
        }),
    )
}
pub fn spawn_controller(program: &Path, root: &Path, behavior: Behavior) -> std::io::Result<Child> {
    let (request, binding) = fixtures(root);
    transport::start_test_controller(
        program,
        request,
        binding,
        Scenario {
            state_file: root.join("gate.byte"),
            behavior,
            lease_ms: TEST_LEASE_MS,
        },
    )
}
struct OpenGate;
impl SendGate for OpenGate {
    fn checkpoint(&mut self, _: SendPhase) -> Result<()> {
        Ok(())
    }
    fn cancelled(&mut self) -> bool {
        false
    }
}
pub(super) fn controller(request: SendRequest, binding: SendBinding, mode: transport::Mode) -> i32 {
    if !matches!(mode, transport::Mode::Synthetic(_)) {
        return 90;
    }
    let _ = transport::execute(&request, &binding, &mut OpenGate, None, mode);
    0
}

struct FakeLease {
    scenario: Scenario,
    attempted: bool,
}
impl super::gate::Lease for FakeLease {
    fn enable(&mut self) -> Result<()> {
        if fs::read(&self.scenario.state_file).ok().as_deref() != Some(b"0") {
            return Err(diagnostic("WX_SEND_GATE_ORIGINAL_NOT_ZERO"));
        }
        self.attempted = true;
        fs::write(&self.scenario.state_file, b"1").map_err(|_| diagnostic("WX_SEND_FAKE_WRITE"))
    }
    fn restore(&mut self) -> GateRestoration {
        if !self.attempted {
            return GateRestoration::NotOpened;
        }
        if matches!(self.scenario.behavior, Behavior::RestoreFailure) {
            return GateRestoration::Unconfirmed;
        }
        if fs::write(&self.scenario.state_file, b"0").is_ok() {
            GateRestoration::Restored
        } else {
            GateRestoration::Unconfirmed
        }
    }
    fn child(&mut self, pid: u32) {
        let value = serde_json::json!({"guard":std::process::id(),"child":pid});
        let _ = fs::write(
            self.scenario.state_file.with_extension("owners.json"),
            value.to_string(),
        );
    }
}
pub(super) fn lease(scenario: &Scenario) -> Result<Box<dyn super::gate::Lease>> {
    safe_path(&scenario.state_file)?;
    if !(20..=TEST_LEASE_MS).contains(&scenario.lease_ms) {
        return Err(diagnostic("WX_SEND_FAKE_LEASE"));
    }
    Ok(Box::new(FakeLease {
        scenario: scenario.clone(),
        attempted: false,
    }))
}
pub(super) struct FakeUi {
    scenario: Scenario,
    text: String,
    inspection: Option<InputInspection>,
    pending_consumption: u8,
}
impl FakeUi {
    pub(super) fn new(scenario: Scenario) -> Self {
        let text = if matches!(
            scenario.behavior,
            Behavior::InspectionImageOnly | Behavior::InspectionFileOnly
        ) {
            "\u{fffc}".into()
        } else {
            String::new()
        };
        Self {
            scenario,
            text,
            inspection: None,
            pending_consumption: 0,
        }
    }
    fn note(&self, action: &str) {
        use std::io::Write;
        if let Ok(mut file) = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.scenario.state_file.with_extension("actions"))
        {
            let _ = writeln!(file, "{action}");
        }
    }
    fn hang(&self) -> ! {
        loop {
            thread::sleep(Duration::from_millis(50));
        }
    }
}
impl state::UiDriver for FakeUi {
    fn prepare(&mut self, _: &SendBinding) -> Result<()> {
        self.inspection = None;
        safe_path(&self.scenario.state_file)?;
        self.note("prepare");
        if matches!(self.scenario.behavior, Behavior::GeometryRejected) {
            let mut d = super::geometry_diagnostic::invalid("按钮矩形为空或反向");
            d.message.push_str("；screen=[0, 0, 0, 0]；mapped=[31992, 32000, 31992, 32000]；client=[0, 0, 144, 20]");
            return Err(d);
        }
        Ok(())
    }
    fn recheck(&mut self, _: &SendBinding) -> Result<()> {
        if matches!(self.scenario.behavior, Behavior::BindingLostBeforeWrite)
            && self.inspection.is_some()
        {
            return Err(diagnostic("WX_SEND_TARGET_MISMATCH"));
        }
        Ok(())
    }
    fn empty(&mut self) -> Result<bool> {
        if matches!(self.scenario.behavior, Behavior::InspectionValueFailure) {
            if self.inspection.is_none() {
                let mut snapshot = self.sample_inspection(false);
                snapshot.value_empty = InspectionBool::Error;
                snapshot.object_replacement = InspectionBool::Error;
                self.inspection = Some(snapshot);
            }
            return Err(diagnostic("WX_SEND_SYNTHETIC_VALUE_ERROR"));
        }
        let empty =
            self.text.is_empty() && !matches!(self.scenario.behavior, Behavior::DraftNonempty);
        let snapshot = self.sample_inspection(empty);
        let checked = draft::check(&snapshot);
        if self.inspection.is_none() {
            self.inspection = Some(snapshot);
        }
        checked
    }

    fn write(&mut self, text: &str) -> Result<()> {
        self.note("write");
        if matches!(self.scenario.behavior, Behavior::HangWrite) {
            self.hang();
        }
        if matches!(self.scenario.behavior, Behavior::WriteError) {
            return Err(diagnostic("WX_SEND_SYNTHETIC_WRITE_ERROR"));
        }
        self.text = text.into();
        Ok(())
    }
    fn exact(&mut self, text: &str) -> Result<bool> {
        draft::check(&self.sample_inspection(self.text.is_empty()))?;
        Ok(self.text == text)
    }
    fn invoke(&mut self) -> Result<()> {
        self.note("invoke");
        match self.scenario.behavior {
            Behavior::HangInvoke => self.hang(),
            Behavior::ExitInvoke => std::process::exit(71),
            Behavior::MalformedOutput => {
                use std::io::Write;
                let _ = std::io::stdout()
                    .write_all(&((transport::EVENT_LIMIT + 1) as u32).to_le_bytes());
                let _ = std::io::stdout().flush();
                self.hang();
            }
            Behavior::InvokeError => return Err(diagnostic("WX_SEND_SYNTHETIC_INVOKE_ERROR")),
            Behavior::NoopInvoke => {}
            Behavior::DelayedConsume => self.pending_consumption = 3,
            _ => self.text.clear(),
        }
        Ok(())
    }
    fn wait_consumed(&mut self, _text: &str) -> Result<bool> {
        if matches!(self.scenario.behavior, Behavior::PopupAfterInvoke) {
            return Err(diagnostic("WX_SEND_POST_DISABLED_WITH_POPUP"));
        }
        state::poll_consumed(Duration::from_millis(100), || {
            if self.pending_consumption > 0 {
                self.pending_consumption -= 1;
                if self.pending_consumption == 0 {
                    self.text.clear();
                }
            }
            self.empty()
        })
    }
    fn inspection(&self) -> Option<InputInspection> {
        self.inspection.clone()
    }
    fn confirm_quiescence(&self) -> Result<()> {
        if matches!(self.scenario.behavior, Behavior::ConsumedQueueUnconfirmed) {
            return Err(diagnostic("WX_SEND_POST_QUEUE_UNCONFIRMED"));
        }
        Ok(())
    }
}

fn node(
    parent: Option<u8>,
    control_type: i32,
    class: InputFixedClass,
    role: InputNodeRole,
) -> InputInspectionNode {
    InputInspectionNode {
        parent,
        depth: 0,
        control_type: Some(control_type),
        class,
        qt: InspectionBool::Yes,
        viewport_id: InputViewportId::NoMatch,
        role,
        is_control: InspectionBool::Yes,
        is_content: InspectionBool::No,
        has_children: InspectionBool::Unknown,
        value_pattern: InspectionBool::Yes,
        text_pattern: if role == InputNodeRole::Input {
            InspectionBool::Yes
        } else {
            InspectionBool::No
        },
        text2_pattern: InspectionBool::No,
        legacy_pattern: InspectionBool::No,
    }
}
struct SyntheticInputTree {
    nodes: Vec<InputInspectionNode>,
    behavior: Behavior,
}
impl SyntheticInputTree {
    fn new(behavior: &Behavior) -> Self {
        let mut nodes = observed("empty").input_tree.nodes;
        match behavior {
            Behavior::EmbeddedDraft => nodes.push(node(
                Some(0),
                50006,
                InputFixedClass::Other,
                InputNodeRole::Other,
            )),
            Behavior::EmptyTextChild
            | Behavior::NestedTextChild
            | Behavior::DraftMetadataError
            | Behavior::DraftMetadataUnsupported
            | Behavior::DraftMetadataTruncated => {
                nodes.push(node(
                    Some(0),
                    50020,
                    InputFixedClass::Other,
                    InputNodeRole::Other,
                ));
                if matches!(behavior, Behavior::NestedTextChild) {
                    nodes.push(node(
                        Some(1),
                        50020,
                        InputFixedClass::Other,
                        InputNodeRole::Other,
                    ));
                }
            }
            Behavior::InspectionEmptyViewport
            | Behavior::InspectionQuoteOnly
            | Behavior::InspectionImageOnly
            | Behavior::InspectionFileOnly
            | Behavior::InspectionOwnerChanged
            | Behavior::InspectionQueryFailure => {
                // The baseline already contains the observed viewport.
            }

            Behavior::InspectionManyNodes => {
                for _ in 0..inspection::MAX_NODES + 8 {
                    nodes.push(node(
                        Some(0),
                        50026,
                        InputFixedClass::Other,
                        InputNodeRole::Other,
                    ));
                }
            }
            _ => {}
        }
        Self {
            nodes,
            behavior: behavior.clone(),
        }
    }
    fn child(&self, index: usize) -> Option<usize> {
        self.nodes
            .iter()
            .position(|n| n.parent == Some(index as u8))
    }
    fn sibling(&self, index: usize) -> Option<usize> {
        ((index + 1)..self.nodes.len()).find(|&i| self.nodes[i].parent == self.nodes[index].parent)
    }
}
impl inspection::Tree for SyntheticInputTree {
    type Node = usize;
    fn verify(&mut self, index: &usize) -> std::result::Result<(), InputTreeStop> {
        if *index > 0 && matches!(self.behavior, Behavior::InspectionOwnerChanged) {
            Err(InputTreeStop::OwnerChanged)
        } else if *index > 0 && matches!(self.behavior, Behavior::DraftMetadataTruncated) {
            Err(InputTreeStop::TimeLimit)
        } else {
            Ok(())
        }
    }
    fn properties(&mut self, index: &usize) -> (InputInspectionNode, u8) {
        let mut value = self.nodes[*index].clone();
        if *index > 0 && matches!(self.behavior, Behavior::InspectionQueryFailure) {
            value.control_type = None;
            value.class = InputFixedClass::Unknown;
            return (value, 1);
        }
        (value, 0)
    }
    fn first(&mut self, index: &usize) -> std::result::Result<Option<usize>, InputTreeStop> {
        Ok(self.child(*index))
    }
    fn next(&mut self, index: &usize) -> std::result::Result<Option<usize>, InputTreeStop> {
        Ok(self.sibling(*index))
    }
}
fn observed(name: &str) -> InputInspection {
    let mut cases: std::collections::BTreeMap<String, InputInspection> = serde_json::from_str(
        include_str!("../../../tests/fixtures/composer-4.1.9.57.json"),
    )
    .unwrap();
    cases.remove(name).unwrap()
}
impl FakeUi {
    fn sample_inspection(&self, empty: bool) -> InputInspection {
        let name = match self.scenario.behavior {
            Behavior::InspectionQuoteOnly => "quote",
            Behavior::InspectionImageOnly => "image",
            Behavior::InspectionFileOnly => "file",
            Behavior::QuoteAfterWrite if !self.text.is_empty() => "quote",
            _ => "empty",
        };
        let mut out = observed(name);
        out.value_empty = inspection::bool_fact(empty);
        out.object_replacement = inspection::bool_fact(self.text.contains('\u{fffc}'));
        out.text_range_degenerate = inspection::bool_fact(empty);
        if matches!(
            self.scenario.behavior,
            Behavior::EmbeddedDraft
                | Behavior::EmptyTextChild
                | Behavior::NestedTextChild
                | Behavior::DraftMetadataError
                | Behavior::DraftMetadataUnsupported
                | Behavior::DraftMetadataTruncated
                | Behavior::InspectionManyNodes
                | Behavior::InspectionOwnerChanged
                | Behavior::InspectionQueryFailure
        ) {
            out.input_tree = inspection::collect(
                &mut SyntheticInputTree::new(&self.scenario.behavior),
                0,
                &mut inspection::MAX_NODES.clone(),
            );
        }
        match self.scenario.behavior {
            Behavior::DraftMetadataError => {
                out.input_tree.nodes[1].is_control = InspectionBool::Error;
                out.input_tree.property_errors += 1;
            }
            Behavior::DraftMetadataUnsupported => {
                out.input_tree.nodes[1].is_control = InspectionBool::Unknown
            }
            _ => {}
        }
        inspection::normalize(out)
    }
}
