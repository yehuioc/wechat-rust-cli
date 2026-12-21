//! Shared data contracts. Source identity, persistence and delivery evidence are distinct.
use serde::{Deserialize, Serialize};
use std::{fmt, time::{SystemTime, UNIX_EPOCH}};

pub type Result<T> = std::result::Result<T, Diagnostic>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: String,
    pub module: String,
    pub stage: String,
    pub message: String,
    pub recovery: String,
    pub conversation_id: Option<String>,
    pub retryable: bool,
}
impl Diagnostic {
    pub fn new(code: &str, module: &str, stage: &str, message: impl Into<String>, recovery: impl Into<String>) -> Self {
        Self { code: code.into(), module: module.into(), stage: stage.into(), message: message.into(), recovery: recovery.into(), conversation_id: None, retryable: false }
    }
    pub fn for_conversation(mut self, id: &str) -> Self { self.conversation_id = Some(id.into()); self }
}
impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} [{}:{}] {}；{}", self.code, self.module, self.stage, self.message, self.recovery)
    }
}
impl std::error::Error for Diagnostic {}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis().min(i64::MAX as u128) as i64).unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Support { Supported, Unverified, Unavailable }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capability {
    pub support: Support,
    pub detail: String,
}
impl Capability {
    pub fn unavailable(reason: &str) -> Self { Self { support: Support::Unavailable, detail: reason.into() } }
    pub fn unverified(reason: &str) -> Self { Self { support: Support::Unverified, detail: reason.into() } }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterReport {
    pub adapter: String,
    pub account_id: Option<String>,
    pub client_version: Option<String>,
    pub lists: Capability,
    /// Ability to traverse the source's history. Actual completeness is proved by
    /// MessagePage::coverage, never by this capability flag alone.
    pub full_history: Capability,
    pub incremental: Capability,
    pub images: Capability,
    pub send: Capability,
    /// These operating conditions describe the capabilities this adapter provides;
    /// they do not promote an unavailable send/history-loading operation.
    pub minimized: Capability,
    pub concurrent_use: Capability,
    pub stable_identity: Capability,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConversationKind { Friend, Group, Other }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Conversation {
    pub account_id: String,
    /// A stable, source-derived ID, never a display-name-only identity.
    pub id: String,
    pub display_name: String,
    pub kind: ConversationKind,
    /// False prevents unattended sending until the source provides a reliable binding.
    pub identity_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationPage {
    pub conversations: Vec<Conversation>,
    pub next_cursor: Option<String>,
    /// True only when the complete accessible list has been traversed.
    pub complete: bool,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction { Incoming, Outgoing, Unknown }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind { Text, Image, Other }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MediaQuality { Original, Thumbnail, Unverified, Missing }

impl MediaQuality {
    pub(crate) fn preference(&self) -> u8 {
        match self { Self::Original => 3, Self::Unverified => 2, Self::Thumbnail => 1, Self::Missing => 0 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaRef {
    pub id: String,
    /// Source locator, not permission for arbitrary local file access.
    pub locator: String,
    pub quality: MediaQuality,
    pub mime_type: Option<String>,
    pub unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Message {
    pub account_id: String,
    pub conversation_id: String,
    /// Stable across restart; UIA runtime IDs are not valid persistent IDs.
    pub id: String,
    pub sender_id: Option<String>,
    pub sender_name: Option<String>,
    pub timestamp_ms: Option<i64>,
    /// Source ordering coordinate within the conversation, if available.
    pub sequence: Option<i64>,
    pub direction: Direction,
    pub kind: MessageKind,
    pub text: Option<String>,
    pub media: Vec<MediaRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReadMode { History, Incremental }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadRequest {
    pub conversation: Conversation,
    pub mode: ReadMode,
    /// History and incremental cursors are independent; commit with the returned messages.
    pub cursor: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Coverage {
    pub oldest_timestamp_ms: Option<i64>,
    pub newest_timestamp_ms: Option<i64>,
    /// Requires source evidence of the accessible boundary, not just an empty screen.
    pub reached_start: bool,
    pub reached_end: bool,
    pub gaps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessagePage {
    /// Ordered oldest to newest, including overlap if the source needs it.
    pub messages: Vec<Message>,
    /// Messages discovered during historical reconciliation, even in an incremental
    /// page. Persist them, but never let this page create automatic replies for them.
    #[serde(default)]
    pub backfill_ids: Vec<String>,
    /// Durable continuation/checkpoint; must advance on nonempty traversed pages.
    pub next_cursor: Option<String>,
    pub has_more: bool,
    pub coverage: Coverage,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone)]
pub struct MediaData {
    pub bytes: Vec<u8>,
    pub mime_type: String,
    pub quality: MediaQuality,
    /// Exact decrypted container when `bytes` is a readable derivative.
    pub container: Option<MediaContainer>,
}

impl MediaData {
    pub(crate) fn pixels(&self) -> u64 {
        image::ImageReader::new(std::io::Cursor::new(&self.bytes)).with_guessed_format().ok()
            .and_then(|reader| reader.into_dimensions().ok())
            .map(|(w, h)| u64::from(w) * u64::from(h)).unwrap_or(0)
    }
    pub(crate) fn preferred_over(&self, other: &Self) -> bool {
        (self.quality.preference(), self.pixels()) > (other.quality.preference(), other.pixels())
    }
}

#[derive(Debug, Clone)]
pub struct MediaContainer {
    pub bytes: Vec<u8>,
    pub format: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frames: Option<u32>,
    pub decoder_sha256: Option<String>,
    pub decode_error: Option<Diagnostic>,
    pub readable_is_derivative: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendRequest {
    pub operation_id: String,
    pub conversation: Conversation,
    pub in_reply_to: String,
    pub text: String,
}

/// A process lifetime, not a PID-only identity or a claim about its logged-in account.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProcessInstance {
    pub pid: u32,
    pub creation_filetime: u64,
}

/// Produced by an authenticated source. This binds the account to the source
/// directory, not by itself to the account currently displayed in a UI window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthenticatedSource {
    pub account_id: String,
    pub db_storage_root: std::path::PathBuf,
    pub source_binding: String,
}

/// Source-owned observation checkpoint. Consumers pass it back unchanged and
/// never interpret it as a collection cursor or proof that a send occurred.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendObservationToken {
    pub conversation: Conversation,
    pub opaque: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SendObservationState {
    NotObserved,
    UniqueObserved,
    Ambiguous,
    Unverifiable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendObservation {
    pub state: SendObservationState,
    /// Distinct matching source IDs; a unique observation is not causal proof.
    pub source_message_ids: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Source authentication and process association remain separate evidence.
/// Every native operation must recheck the process lifetime and exact talker.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SendBinding {
    pub source: AuthenticatedSource,
    pub process: ProcessInstance,
    pub native_talker: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum SendPhase {
    Preflight,
    DraftWriteStarted,
    DraftWritten,
    InvokeStarted,
    InvokeReturned,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UiQuiescence {
    /// No input write or submission was called. After write admission this
    /// requires a clean terminal report from before the write call.
    Untouched,
    /// Normal calls and a checked UI postcondition settled the local operation;
    /// this does not assert delivery to another device or person.
    Drained,
    /// A possible write/invoke has no observed terminal UI state.
    Unresolved,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GateRestoration {
    NotOpened,
    Restored,
    Unconfirmed,
}

/// One explicitly chosen UI submission route; never a fallback chain.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SubmissionMethod {
    #[default]
    Invoke,
    LegacyDefault,
    /// Experimental addressed mouse messages; only an expanded dedicated window.
    PostedClick,
    /// Same addressed mouse sequence, explicitly bound to a minimized window.
    PostedClickMinimized,
    /// Experimental minimized click with bounded Win32 handler acknowledgments.
    AcknowledgedClickMinimized,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendAttemptOutcome {
    pub result: SendResult,
    /// Selected route, not proof that the call started or completed. Historical
    /// or interrupted results without a backend response keep this unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_method: Option<SubmissionMethod>,
    pub phase: SendPhase,
    pub ui_quiescence: UiQuiescence,
    pub gate_restoration: GateRestoration,
    /// Exact postcondition of the uniquely bound input, not a delivery receipt.
    pub input_empty: Option<bool>,
    /// First preflight snapshot, retained unchanged through subsequent actions.
    /// Anonymous observations only; not a final postcondition, permission or receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_inspection: Option<InputInspection>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InspectionBool {
    Yes,
    No,
    #[default]
    Unknown,
    Error,
    Truncated,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputFixedClass {
    QWidget,
    QTextEdit,
    QPlainTextEdit,
    ValidatorTextEdit,
    ComposeReferView,
    ReferView,
    Other,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputViewportId {
    Qualified,
    Bare,
    NoMatch,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputNodeRole {
    Input,
    Send,
    Other,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputTreeStop {
    Complete,
    NodeLimit,
    DepthLimit,
    TimeLimit,
    QueryFailed,
    OwnerChanged,
    ScopeBoundary,
    ByteLimit,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComposerScope {
    InputOnly,
    BoundedCommonAncestor,
    ChatRootRejected,
    NotFound,
    QueryFailed,
    /// Kept for existing observations that did not separate truncation causes.
    Truncated,
    AncestorLimit,
    TimeLimit,
    OwnerChanged,
    CycleDetected,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InputInspectionNode {
    pub parent: Option<u8>,
    pub depth: u8,
    pub control_type: Option<i32>,
    pub class: InputFixedClass,
    pub qt: InspectionBool,
    pub viewport_id: InputViewportId,
    pub role: InputNodeRole,
    pub is_control: InspectionBool,
    pub is_content: InspectionBool,
    pub has_children: InspectionBool,
    pub value_pattern: InspectionBool,
    pub text_pattern: InspectionBool,
    pub text2_pattern: InspectionBool,
    pub legacy_pattern: InspectionBool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InputInspectionTree {
    pub nodes: Vec<InputInspectionNode>,
    pub stop: InputTreeStop,
    pub property_errors: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InputInspection {
    pub value_empty: InspectionBool,
    /// Positive U+FFFC observation, not a claim that all attachments use it.
    pub object_replacement: InspectionBool,
    pub input_anchor: InspectionBool,
    pub text_range_degenerate: InspectionBool,
    /// Yes means reported objects; No means reported zero, never proof of absence.
    pub text_range_reports_objects: InspectionBool,
    pub scope: ComposerScope,
    /// A common ancestor alone does not authenticate the complete composer.
    pub scope_unverified: bool,
    pub quote_banner: InspectionBool,
    pub input_tree: InputInspectionTree,
    pub composer_tree: Option<InputInspectionTree>,
    pub byte_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SendState { Confirmed, Failed, Unknown }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendResult {
    pub operation_id: String,
    pub state: SendState,
    pub source_message_id: Option<String>,
    /// Actual observable evidence; method return/keypress success is insufficient.
    pub evidence: String,
    pub diagnostic: Option<Diagnostic>,
}
