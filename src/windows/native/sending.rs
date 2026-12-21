//! Only the explicitly dispatched COM child enters this module.
mod inspection;
use super::*;
use crate::source::discovery::{DiscoveryLimits, inspect_process_storage_roots};
use crate::{
    domain::{SendBinding, SubmissionMethod},
    windows::sender::{diagnostic, draft, state::UiDriver},
};

pub(in crate::windows) struct Session {
    root: IUIAutomationElement,
    input: IUIAutomationElement,
    send: IUIAutomationElement,
    process: VerifiedProcess,
    target: DoctorTarget,
    candidate: Candidate,
    started: Instant,
    client: UiaClient,
}
impl Session {
    pub(super) fn new(
        client: UiaClient,
        process: VerifiedProcess,
        target: DoctorTarget,
        candidate: Candidate,
        root: IUIAutomationElement,
        mut controls: CollectedControls,
        started: Instant,
    ) -> Self {
        Self {
            root,
            input: controls.inputs.remove(0),
            send: controls.sends.remove(0),
            process,
            target,
            candidate,
            started,
            client,
        }
    }
    fn recheck(&self) -> Result<()> {
        verify_requested_instance(&self.target, self.target.process_id, &self.process)?;
        if !valid_window(&self.candidate) {
            return Err(stale_window());
        }
        if !unsafe { IsWindowVisible(self.candidate.hwnd) }.as_bool() {
            return Err(detached_not_open());
        }
        let controls = std::cell::RefCell::new(CollectedControls::default());
        let tree = NativeInspectionTree {
            automation: &self.client.automation,
            selectors: &self.client.selectors,
            walker: unsafe { self.client.automation.ControlViewWalker() }
                .map_err(|e| os_error("send_walker", e))?,
            controls: Some(&controls),
        };
        let mut out = window_metadata(&self.candidate);
        let (root, kind, depth) = resolve_uia_root(&tree, &self.candidate, self.started, &mut out)?;
        if kind != WindowKind::DetachedChat
            || !tree.same_element(&root, &self.root)?
            || !tree.matches_expected_detached(&root)?
        {
            return Err(stale_window());
        }
        let out =
            inspect_resolved_tree(&tree, &self.candidate, self.started, out, root, kind, depth);
        let controls = controls.borrow();
        if !out.traversal_finished
            || controls.inputs.len() != 1
            || controls.sends.len() != 1
            || !tree.same_element(&controls.inputs[0], &self.input)?
            || !tree.same_element(&controls.sends[0], &self.send)?
        {
            return Err(diagnostic("WX_SEND_CONTROLS_CHANGED"));
        }
        if !unsafe { IsWindowVisible(self.candidate.hwnd) }.as_bool() {
            return Err(detached_not_open());
        }
        Ok(())
    }
    fn value_pattern(&self) -> Result<IUIAutomationValuePattern> {
        unsafe { self.input.GetCurrentPatternAs(UIA_ValuePatternId) }
            .map_err(|e| os_error("send_value_pattern", e))
    }
    fn value(&self) -> Result<String> {
        let value = unsafe { self.value_pattern()?.CurrentValue() }
            .map_err(|e| os_error("send_value_read", e))?;
        if value.len() > 64 * 1024 {
            return Err(diagnostic("WX_SEND_DRAFT_LIMIT"));
        }
        String::from_utf16(&value).map_err(|_| diagnostic("WX_SEND_DRAFT_ENCODING"))
    }
    fn submission(&self, method: SubmissionMethod, posted: Option<&posted_click::Context>) -> Result<Submission> {
        match method {
            SubmissionMethod::Invoke => unsafe { self.send.GetCurrentPatternAs(UIA_InvokePatternId) }
                .map(Submission::Invoke)
                .map_err(|e| os_error("send_invoke_pattern", e)),
            SubmissionMethod::LegacyDefault => {
                let legacy: IUIAutomationLegacyIAccessiblePattern = unsafe {
                    self.send.GetCurrentPatternAs(UIA_LegacyIAccessiblePatternId)
                }
                .map_err(|e| os_error("send_legacy_pattern", e))?;
                Ok(Submission::Legacy(legacy))
            }
            SubmissionMethod::PostedClick
            | SubmissionMethod::PostedClickMinimized
            | SubmissionMethod::AcknowledgedClickMinimized => {
                let click = posted_click::Click::prepare(
                    posted.ok_or_else(|| diagnostic("WX_SEND_POST_CONTEXT_MISSING"))?,
                    &self.root,
                    &self.send,
                )?;
                Ok(Submission::WindowClick {
                    click,
                    acknowledged: method == SubmissionMethod::AcknowledgedClickMinimized,
                })
            }
        }
    }
}

enum Submission {
    Invoke(IUIAutomationInvokePattern),
    Legacy(IUIAutomationLegacyIAccessiblePattern),
    WindowClick { click: posted_click::Click, acknowledged: bool },
}
impl Submission {
    fn perform(self) -> Result<()> {
        match self {
            Self::Invoke(pattern) => unsafe { pattern.Invoke() }
                .map_err(|e| os_error("send_invoke", e)),
            Self::Legacy(pattern) => {
                let role = unsafe { pattern.CurrentRole() }
                    .map_err(|e| os_error("send_legacy_role", e))?;
                let action = unsafe { pattern.CurrentDefaultAction() }
                    .map_err(|e| os_error("send_legacy_default", e))?;
                if role != ROLE_SYSTEM_PUSHBUTTON
                    || action.len() > 4096
                    || action.to_string().trim().is_empty()
                {
                    return Err(diagnostic("WX_SEND_LEGACY_ACTION_UNAVAILABLE"));
                }
                unsafe { pattern.DoDefaultAction() }
                    .map_err(|e| os_error("send_legacy_default_action", e))
            }
            Self::WindowClick { click, acknowledged } => click.perform(acknowledged),
        }
    }
}

#[derive(Clone, Copy)]
enum Flag {
    Known(bool),
    Unsupported,
    Error,
    Skipped,
}

struct RawInputTree<'a> {
    session: &'a Session,
    walker: IUIAutomationTreeWalker,
}
impl RawInputTree<'_> {
    fn budget(&self) -> Result<()> {
        if self.session.started.elapsed() >= INSPECTION_BUDGET {
            Err(diagnostic("WX_SEND_DRAFT_STRUCTURE_LIMIT"))
        } else {
            Ok(())
        }
    }
    fn flag(&self, node: &IUIAutomationElement, property: UIA_PROPERTY_ID) -> Flag {
        if self.budget().is_err() {
            return Flag::Skipped;
        }
        match pattern(node, property) {
            Ok(PatternAvailability::Present) => Flag::Known(true),
            Ok(PatternAvailability::Absent) => Flag::Known(false),
            Ok(PatternAvailability::Unknown) => Flag::Unsupported,
            Err(_) => Flag::Error,
        }
    }
}
impl RawInputTree<'_> {
    fn next(&mut self, node: &IUIAutomationElement) -> Result<Option<IUIAutomationElement>> {
        self.budget()?;
        neighbor(&self.walker, node, true)
    }
    fn verify(&mut self, node: &IUIAutomationElement) -> Result<()> {
        self.budget()?;
        require_element_owner(
            unsafe { node.CurrentProcessId() }.map_err(|e| os_error("send_draft_owner", e))? as u32,
            self.session.target.process_id,
        )
    }
    fn control_type(&mut self, node: &IUIAutomationElement) -> Result<i32> {
        self.budget()?;
        unsafe { node.CurrentControlType() }
            .map(|t| t.0)
            .map_err(|e| os_error("send_draft_type", e))
    }
}

#[derive(Default)]
pub(in crate::windows) struct NativeUi(
    Option<Session>,
    Option<InputInspection>,
    SubmissionMethod,
    Option<posted_click::Context>,
);
impl NativeUi {
    pub(in crate::windows) fn with_method(method: SubmissionMethod) -> Self {
        Self(None, None, method, None)
    }
}
impl UiDriver for NativeUi {
    fn prepare(&mut self, binding: &SendBinding) -> Result<()> {
        self.0 = None;
        self.1 = None;
        self.3 = None;
        let target = DoctorTarget {
            process_id: binding.process.pid,
            creation_filetime: binding.process.creation_filetime,
            expected_talker: binding.native_talker.clone(),
        };
        target.validate()?;
        let (_, session) = inspect_with_capture(Some(&target), true)?;
        self.0 = Some(session.ok_or_else(|| diagnostic("WX_SEND_TARGET_NOT_UNIQUE"))?);
        if matches!(
            self.2,
            SubmissionMethod::PostedClick
                | SubmissionMethod::PostedClickMinimized
                | SubmissionMethod::AcknowledgedClickMinimized
        ) {
            let session = self.0.as_ref().unwrap();
            self.3 = Some(posted_click::Context::new(
                session.candidate.hwnd, session.target.process_id,
                self.2 != SubmissionMethod::PostedClick,
            )?);
        }
        self.recheck(binding)?;
        // Check the interface before a draft write, not enabled/default-action
        // state: a valid send button may be disabled while the input is empty.
        // Acquire again immediately before the action; never switch routes.
        self.0
            .as_ref()
            .ok_or_else(|| diagnostic("WX_SEND_TARGET_MISSING"))?
            .submission(self.2, self.3.as_ref())?;
        Ok(())
    }
    fn recheck(&mut self, binding: &SendBinding) -> Result<()> {
        let mapped =
            inspect_process_storage_roots(binding.process.clone(), DiscoveryLimits::default())?;
        mapped.require_unique_source(&binding.source)?;
        if let Some(context) = &self.3 {
            context.check()?;
        }
        self.0
            .as_ref()
            .ok_or_else(|| diagnostic("WX_SEND_TARGET_MISSING"))?
            .recheck()
    }
    fn empty(&mut self) -> Result<bool> {
        let session = self
            .0
            .as_ref()
            .ok_or_else(|| diagnostic("WX_SEND_TARGET_MISSING"))?;
        let value = session.value();
        let snapshot = session.inspect_input(value.as_deref().ok(), value.is_err());
        let result = value.and_then(|before| {
            let empty = draft::check(&snapshot)?;
            if session.value()? != before {
                return Err(diagnostic("WX_SEND_DRAFT_CHANGED"));
            }
            Ok(empty)
        });
        // Preserve the first diagnostic; later checks use fresh facts, not cache.
        if self.1.is_none() {
            self.1 = Some(snapshot);
        }
        result
    }

    fn write(&mut self, text: &str) -> Result<()> {
        let session = self
            .0
            .as_ref()
            .ok_or_else(|| diagnostic("WX_SEND_TARGET_MISSING"))?;
        let value = session.value_pattern()?;
        if !unsafe { session.input.CurrentIsEnabled() }
            .map_err(|e| os_error("send_input_enabled", e))?
            .as_bool()
            || unsafe { value.CurrentIsReadOnly() }
                .map_err(|e| os_error("send_input_readonly", e))?
                .as_bool()
        {
            return Err(diagnostic("WX_SEND_INPUT_NOT_WRITABLE"));
        }
        unsafe { value.SetValue(&windows::core::BSTR::from(text)) }
            .map_err(|e| os_error("send_set_value", e))
    }
    fn exact(&mut self, text: &str) -> Result<bool> {
        let session = self
            .0
            .as_ref()
            .ok_or_else(|| diagnostic("WX_SEND_TARGET_MISSING"))?;
        let value = session.value()?;
        let snapshot = session.inspect_input(Some(&value), false);
        draft::check(&snapshot)?;
        Ok(value == text && session.value()? == text)
    }
    fn invoke(&mut self) -> Result<()> {
        let session = self
            .0
            .as_ref()
            .ok_or_else(|| diagnostic("WX_SEND_TARGET_MISSING"))?;
        if !unsafe { session.send.CurrentIsEnabled() }
            .map_err(|e| os_error("send_button_enabled", e))?
            .as_bool()
        {
            return Err(diagnostic("WX_SEND_BUTTON_DISABLED"));
        }
        session.submission(self.2, self.3.as_ref())?.perform()
    }
    fn wait_consumed(&mut self, text: &str) -> Result<bool> {
        let consumed = crate::windows::sender::state::poll_consumed(Duration::from_secs(1), || {
            let session = self
                .0
                .as_ref()
                .ok_or_else(|| diagnostic("WX_SEND_TARGET_MISSING"))?;
            // Reattachment/replacement never causes a switch to the main window.
            if let Some(context) = &self.3 {
                context.check()?;
            }
            session.recheck()?;
            if session.started.elapsed() >= INSPECTION_BUDGET {
                return Err(diagnostic("WX_SEND_DRAFT_STRUCTURE_LIMIT"));
            }
            let current = session.value()?;
            if current == text {
                return Ok(false);
            }
            if !current.is_empty() {
                return Err(diagnostic("WX_SEND_DRAFT_CHANGED"));
            }
            // Value becoming empty is only a candidate terminal state; verify
            // the complete composer before reporting it safe to hand back.
            self.empty()
        })?;
        if consumed {
            if let Some(context) = &self.3 {
                // A queued mouse-up may not have been processed at the first
                // empty-input read. Observe release, never post another action.
                let released = crate::windows::sender::state::poll_consumed(
                    Duration::from_millis(250), || {
                        if self.0.as_ref().is_none_or(|session| session.started.elapsed() >= INSPECTION_BUDGET) {
                            return Err(diagnostic("WX_SEND_DRAFT_STRUCTURE_LIMIT"));
                        }
                        context.released()
                    },
                )?;
                if !released {
                    return Err(diagnostic("WX_SEND_POST_CAPTURE_UNRESOLVED"));
                }
            }
        }
        Ok(consumed)
    }
    fn confirm_quiescence(&self) -> Result<()> {
        if self.2 == SubmissionMethod::AcknowledgedClickMinimized {
            // Windows acknowledged dispatch of each input message.
            // Qt can hand it to a separate queue before the widget handles it.
            // Never equate the Win32 acknowledgment with widget completion.
            return Err(diagnostic("WX_SEND_QT_CLICK_UNCONFIRMED"));
        }
        if matches!(self.2, SubmissionMethod::PostedClick | SubmissionMethod::PostedClickMinimized) {
            // Neither an empty composer nor a momentary null mouse capture
            // proves all posted events were dispatched. This experiment must
            // not hand the chat back based on those observations alone.
            return Err(diagnostic("WX_SEND_POST_QUEUE_UNCONFIRMED"));
        }
        Ok(())
    }
    fn inspection(&self) -> Option<InputInspection> {
        self.1.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posted_routes_never_inherit_uia_quiescence_without_a_queue_acknowledgment() {
        for method in [SubmissionMethod::PostedClick, SubmissionMethod::PostedClickMinimized] {
            let ui = NativeUi::with_method(method);
            assert_eq!(ui.confirm_quiescence().unwrap_err().code, "WX_SEND_POST_QUEUE_UNCONFIRMED");
        }
        for method in [SubmissionMethod::Invoke, SubmissionMethod::LegacyDefault] {
            assert!(NativeUi::with_method(method).confirm_quiescence().is_ok());
        }
        assert_eq!(
            NativeUi::with_method(SubmissionMethod::AcknowledgedClickMinimized)
                .confirm_quiescence()
                .unwrap_err()
                .code,
            "WX_SEND_QT_CLICK_UNCONFIRMED"
        );
    }
}
