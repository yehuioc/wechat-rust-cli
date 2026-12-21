//! The one mutation state machine, shared by native and synthetic drivers.
use super::*;

pub(in crate::windows) trait UiDriver {
    fn prepare(&mut self, binding: &SendBinding) -> Result<()>;
    fn recheck(&mut self, binding: &SendBinding) -> Result<()>;
    fn empty(&mut self) -> Result<bool>;
    fn write(&mut self, text: &str) -> Result<()>;
    fn exact(&mut self, text: &str) -> Result<bool>;
    fn invoke(&mut self) -> Result<()>;
    fn wait_consumed(&mut self, _text: &str) -> Result<bool> {
        self.empty()
    }
    /// Input consumption alone may not account for all queued UI effects.
    fn confirm_quiescence(&self) -> Result<()> {
        Ok(())
    }
    fn inspection(&self) -> Option<InputInspection> {
        None
    }
}

pub(super) fn run_ui(
    request: &SendRequest,
    binding: &SendBinding,
    gate: &mut dyn SendGate,
    ui: &mut dyn UiDriver,
) -> SendAttemptOutcome {
    let mut outcome = failed(request, "WX_SEND_PREFLIGHT");
    let result = (|| -> Result<()> {
        check_request(request, binding)?;
        if gate.cancelled() {
            return Err(diagnostic("WX_SEND_CANCELLED"));
        }
        ui.prepare(binding)?;
        ui.recheck(binding)?;
        if !ui.empty()? {
            return Err(diagnostic("WX_SEND_DRAFT_NONEMPTY"));
        }
        outcome.input_empty = Some(true);
        for phase in [
            SendPhase::DraftWriteStarted,
            SendPhase::DraftWritten,
            SendPhase::InvokeStarted,
        ] {
            if gate.cancelled() {
                return Err(diagnostic("WX_SEND_CANCELLED"));
            }
            gate.checkpoint(phase)?;
            outcome.phase = phase;
            if phase == SendPhase::DraftWriteStarted {
                // The preflight snapshot is no longer the current draft state.
                outcome.input_empty = None;
            }
            ui.recheck(binding)?;
            if gate.cancelled() {
                return Err(diagnostic("WX_SEND_CANCELLED"));
            }
            match phase {
                SendPhase::DraftWriteStarted => {
                    if !ui.empty()? {
                        return Err(diagnostic("WX_SEND_DRAFT_NONEMPTY"));
                    }
                    // Admission survives worker loss. A worker that reaches
                    // this call must also treat any failure as a possible write.
                    outcome.ui_quiescence = UiQuiescence::Unresolved;
                    ui.write(&request.text)?;
                    if !ui.exact(&request.text)? {
                        return Err(diagnostic("WX_SEND_DRAFT_MISMATCH"));
                    }
                    outcome.input_empty = Some(false);
                }
                SendPhase::DraftWritten => {}
                SendPhase::InvokeStarted => {
                    if !ui.exact(&request.text)? {
                        return Err(diagnostic("WX_SEND_DRAFT_MISMATCH"));
                    }
                    outcome.result.state = SendState::Unknown;
                    // The pre-click draft observation is no longer current
                    // once an action can have run. Only a fresh read can
                    // establish empty/nonempty, including on modal interruption.
                    outcome.input_empty = None;
                    ui.invoke()?;
                    outcome.phase = SendPhase::InvokeReturned;
                    // Recording a completed call must not prevent read-only cleanup.
                    let recorded = gate.checkpoint(SendPhase::InvokeReturned);
                    ui.recheck(binding)?;
                    let empty = ui.wait_consumed(&request.text)?;
                    outcome.input_empty = Some(empty);
                    if empty {
                        ui.confirm_quiescence()?;
                        outcome.ui_quiescence = UiQuiescence::Drained;
                    }
                    recorded?;
                    if !empty {
                        return Err(diagnostic("WX_SEND_INPUT_NOT_CONSUMED"));
                    }
                }
                _ => unreachable!(),
            }
        }
        Ok(())
    })();
    outcome.result.state = if outcome.phase >= SendPhase::InvokeStarted {
        SendState::Unknown
    } else {
        SendState::Failed
    };
    outcome.result.evidence = match outcome.ui_quiescence {
        UiQuiescence::Untouched => "未调用输入写入或发送提交",
        UiQuiescence::Drained => "调用正常返回且同绑定输入区已消费内容；尚无因果送达证据",
        UiQuiescence::Unresolved => "可能已写入草稿或调用发送提交；界面终态未确认，禁止自动重发",
    }
    .into();
    outcome.result.diagnostic = result.err();
    outcome.input_inspection = ui.inspection();
    outcome
}

/// Read-only postcondition polling. Never retries the submitted action. The
/// native probe also enforces the original operation deadline on every read.
pub(in crate::windows) fn poll_consumed(
    timeout: std::time::Duration,
    mut probe: impl FnMut() -> Result<bool>,
) -> Result<bool> {
    let started = std::time::Instant::now();
    loop {
        if probe()? {
            return Ok(true);
        }
        let Some(remaining) = timeout.checked_sub(started.elapsed()) else {
            return Ok(false);
        };
        if remaining.is_zero() {
            return Ok(false);
        }
        std::thread::sleep(remaining.min(std::time::Duration::from_millis(25)));
    }
}

#[cfg(test)]
mod consumption_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn delayed_consumption_is_observed_without_a_second_action() {
        let mut reads = 0;
        assert!(
            poll_consumed(Duration::from_millis(200), || {
                reads += 1;
                Ok(reads == 3)
            })
            .unwrap()
        );
        assert_eq!(reads, 3);
    }

    #[test]
    fn unchanged_input_times_out_and_errors_are_not_retried() {
        assert!(!poll_consumed(Duration::ZERO, || Ok(false)).unwrap());
        let mut reads = 0;
        let d = poll_consumed(Duration::from_secs(1), || {
            reads += 1;
            Err(diagnostic("WX_SEND_DRAFT_CHANGED"))
        })
        .unwrap_err();
        assert_eq!(d.code, "WX_SEND_DRAFT_CHANGED");
        assert_eq!(reads, 1);
    }
}

pub(super) fn check_request(request: &SendRequest, binding: &SendBinding) -> Result<()> {
    if request.operation_id.is_empty()
        || request.operation_id.len() > 512
        || request.text.is_empty()
        || request.text.len() > 64 * 1024
        || request.text.contains('\0')
        || binding.process.pid == 0
        || binding.process.creation_filetime == 0
        || binding.source.source_binding.is_empty()
        || binding.source.account_id != request.conversation.account_id
        || binding.native_talker != request.conversation.id
        || !binding.source.db_storage_root.is_absolute()
    {
        return Err(diagnostic("WX_SEND_BINDING_INVALID"));
    }
    super::super::DoctorTarget {
        process_id: binding.process.pid,
        creation_filetime: binding.process.creation_filetime,
        expected_talker: binding.native_talker.clone(),
    }
    .validate()
}
