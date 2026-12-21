//! Explicit, single-attempt sending. Construction and capability are inert.
use crate::{
    adapter::{SendBackend, SendGate},
    domain::*,
};
#[cfg(windows)]
pub(super) mod draft;
#[cfg(windows)]
mod gate;
#[cfg(windows)]
pub(super) mod geometry_diagnostic;
#[cfg(windows)]
pub(super) mod inspection;
pub(super) mod state;
#[cfg(all(windows, debug_assertions))]
#[doc(hidden)]
pub mod testing;
#[cfg(windows)]
mod transport;

pub fn create() -> Result<Box<dyn SendBackend>> {
    create_for_test(SubmissionMethod::Invoke)
}
/// Experimental route selection is exposed only by the explicit single-test CLI.
/// Construction remains inert, and every route remains Unverified.
pub fn create_for_test(method: SubmissionMethod) -> Result<Box<dyn SendBackend>> {
    Ok(Box::new(NativeSender { method }))
}
struct NativeSender {
    method: SubmissionMethod,
}
impl SendBackend for NativeSender {
    fn capability(&self) -> Capability {
        Capability::unverified("原生单次发送尚未完成真实联合验证；不得据此开启常态自动发送")
    }
    fn send(
        &mut self,
        request: &SendRequest,
        binding: &SendBinding,
        gate: &mut dyn SendGate,
    ) -> SendAttemptOutcome {
        if let Err(d) = state::check_request(request, binding) {
            let mut out = failed(request, "WX_SEND_BINDING_INVALID");
            out.result.diagnostic = Some(d);
            out.submission_method = Some(self.method);
            return out;
        }
        #[cfg(windows)]
        {
            let mut out = transport::execute(
                request,
                binding,
                gate,
                None,
                transport::Mode::Native(self.method),
            );
            out.submission_method = Some(self.method);
            out
        }
        #[cfg(not(windows))]
        {
            let _ = gate;
            let mut out = failed(request, "WX_SEND_PLATFORM");
            out.submission_method = Some(self.method);
            out
        }
    }
}
/// Called before the normal CLI parser. Unrelated invocations do no I/O.
pub fn worker_entry() -> Option<i32> {
    #[cfg(windows)]
    {
        transport::worker_entry()
    }
    #[cfg(not(windows))]
    {
        None
    }
}
pub(super) fn diagnostic(code: &str) -> Diagnostic {
    let message = match code {
        "WX_SEND_DETACHED_ABSENT" => "未发现已打开的独立会话窗；没有写入或提交",
        "WX_SEND_TARGET_MISMATCH" => "已打开的独立窗不匹配所选会话；没有写入或提交",
        "WX_SEND_TARGET_AMBIGUOUS" => "独立会话目标存在歧义；没有写入或提交",
        "WX_SEND_TARGET_INSPECTION_INCOMPLETE" => "目标检查不完整或窗口发生变化；没有写入或提交",
        "WX_SEND_POST_FOREGROUND_CHANGED" => "前台窗口变更或暂时不可识别；停止窗口消息操作",
        "WX_SEND_POST_TARGET_FOREGROUND" => "目标聊天窗或其所属弹窗处于前台；停止窗口消息操作",
        "WX_SEND_POST_FOREGROUND_UNVERIFIED" => "无法确认前台窗口与目标聊天窗的归属关系；停止窗口消息操作",
        "WX_SEND_POST_WINDOW_DISABLED" => "目标聊天窗当前不接受输入；保留现场，查看是否有弹窗",
        "WX_SEND_POST_DISABLED_WITH_POPUP" => "目标聊天窗当前不接受输入，且发现同进程的可见所属弹窗；请查看微信界面",
        _ => "原生发送未完成或状态尚未确认（不记录正文、草稿或路径）",
    };
    Diagnostic::new(
        code,
        "windows_sender",
        "native_send",
        message,
        "查看发送阶段与门控恢复状态；未决任务不得自动重发",
    )
}
pub(super) fn failed(request: &SendRequest, code: &str) -> SendAttemptOutcome {
    SendAttemptOutcome {
        submission_method: None,
        result: SendResult {
            operation_id: request.operation_id.clone(),
            state: SendState::Failed,
            source_message_id: None,
            evidence: "未准许输入写入或发送提交".into(),
            diagnostic: Some(diagnostic(code)),
        },
        phase: SendPhase::Preflight,
        ui_quiescence: UiQuiescence::Untouched,
        gate_restoration: GateRestoration::NotOpened,
        input_empty: None,
        input_inspection: None,
    }
}
