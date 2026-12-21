//! Raw EnumWindows evidence. Tests never call NativeApi or execution_context.
use crate::domain::Diagnostic;
use std::ffi::c_void;
use windows::{
    Win32::{
        Foundation::{GetLastError, LPARAM, SetLastError, WIN32_ERROR},
        System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::WNDENUMPROC,
    },
    core::BOOL,
};

// Same EnumWindows API/ABI as windows 0.62.2, without its BOOL.ok() conversion.
// The own-context APIs need no new dependency or change to the shared Cargo file.
#[link(name = "user32")]
unsafe extern "system" {
    fn EnumWindows(callback: WNDENUMPROC, context: LPARAM) -> BOOL;
    fn GetProcessWindowStation() -> *mut c_void;
    fn GetThreadDesktop(thread: u32) -> *mut c_void;
    fn GetUserObjectInformationW(
        handle: *mut c_void,
        index: i32,
        info: *mut c_void,
        size: u32,
        needed: *mut u32,
    ) -> BOOL;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StopReason {
    TimeBudget,
    CallbackLimit,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RawResult {
    pub returned: BOOL,
    pub last_error: u32,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Progress {
    pub callbacks: usize,
    pub matched: usize,
    pub retained: usize,
    pub stop: Option<StopReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Complete,
    Stopped(StopReason),
    Failed(u32),
    NoCallbacksNoErrorDetail,
    FailedWithoutErrorDetail,
    Inconsistent,
}

pub(super) fn classify(raw: RawResult, progress: Progress) -> Outcome {
    if let Some(reason) = progress.stop {
        return if raw.returned.as_bool() || progress.callbacks == 0 {
            Outcome::Inconsistent
        } else {
            Outcome::Stopped(reason)
        };
    }
    if raw.returned.as_bool() {
        return Outcome::Complete;
    }
    if raw.last_error != 0 {
        return Outcome::Failed(raw.last_error);
    }
    if progress.callbacks == 0 {
        Outcome::NoCallbacksNoErrorDetail
    } else {
        Outcome::FailedWithoutErrorDetail
    }
}

impl Outcome {
    pub(super) fn complete(self) -> bool {
        self == Self::Complete
    }
    pub(super) fn needs_context(self, progress: Progress) -> bool {
        !matches!(self, Self::Stopped(_)) && (!self.complete() || progress.callbacks == 0)
    }
    pub(super) fn diagnostic(self, raw: RawResult, progress: Progress) -> Diagnostic {
        let (code, meaning) = match self {
            Self::Complete => (
                "WX_UIA_ENUMERATION_COMPLETE",
                "枚举 API 正常返回；只证明本次可观察范围内的枚举完成",
            ),
            Self::Stopped(_) => (
                "WX_UIA_ENUMERATION_STOPPED",
                "回调按本地预算主动停止，结果不完整",
            ),
            Self::Failed(5) => (
                "WX_UIA_ACCESS_DENIED",
                "EnumWindows 返回失败并报告 ERROR_ACCESS_DENIED；不据此推断具体权限边界",
            ),
            Self::Failed(_) => (
                "WX_UIA_ENUMERATION_FAILED",
                "EnumWindows 返回失败，保留原始 Win32 错误码",
            ),
            Self::NoCallbacksNoErrorDetail => (
                "WX_UIA_ENUMERATION_NO_CALLBACKS",
                "EnumWindows 返回零，未进入回调且无扩展错误信息；不是空列表成功，也不能据此认定权限拒绝",
            ),
            Self::FailedWithoutErrorDetail => (
                "WX_UIA_ENUMERATION_NO_ERROR_DETAIL",
                "EnumWindows 返回零，进入过回调但未主动停止，且无扩展错误信息；已有记录只代表局部观察",
            ),
            Self::Inconsistent => (
                "WX_UIA_ENUMERATION_INCONSISTENT",
                "API 返回与本地回调停止记录矛盾；不认定枚举完成",
            ),
        };
        Diagnostic::new(
            code,
            "windows",
            "enumerate_windows",
            format!(
                "{meaning}；raw_bool={}；last_error=0x{:08X}；callbacks={}；matched_process_windows={}；retained_windows={}；stop={:?}",
                raw.returned.0,
                raw.last_error,
                progress.callbacks,
                progress.matched,
                progress.retained,
                progress.stop
            ),
            "结合本次执行上下文判断可观察范围；LastError 只在失败时解释。不切换桌面、不换枚举 API、不自动提权或重试",
        )
    }
}

trait EnumApi {
    fn set_error(&mut self, error: u32);
    unsafe fn enumerate(&mut self, callback: WNDENUMPROC, context: LPARAM) -> BOOL;
    fn error(&mut self) -> u32;
}
struct NativeApi;
impl EnumApi for NativeApi {
    fn set_error(&mut self, error: u32) {
        unsafe { SetLastError(WIN32_ERROR(error)) };
    }
    unsafe fn enumerate(&mut self, callback: WNDENUMPROC, context: LPARAM) -> BOOL {
        unsafe { EnumWindows(callback, context) }
    }
    fn error(&mut self) -> u32 {
        unsafe { GetLastError().0 }
    }
}
unsafe fn capture<A: EnumApi>(api: &mut A, callback: WNDENUMPROC, context: LPARAM) -> RawResult {
    api.set_error(0); // do not inherit an unrelated previous Win32 error
    let returned = unsafe { api.enumerate(callback, context) };
    let last_error = api.error(); // immediately, before logging/context/other Win32 calls
    RawResult {
        returned,
        last_error,
    }
}
pub(super) unsafe fn run(callback: WNDENUMPROC, context: LPARAM) -> RawResult {
    unsafe { capture(&mut NativeApi, callback, context) }
}

pub(super) fn callback_error(keep_going: bool) -> u32 {
    // A successful callback must not leak GetClassNameW/etc. failures into the
    // enclosing EnumWindows diagnostic. Its own errors are already recorded.
    if keep_going { 0 } else { 1223 } // ERROR_CANCELLED; exact reason stays in Progress
}

fn context_error(stage: &str, last_error: u32) -> Diagnostic {
    Diagnostic::new(
        "WX_UIA_EXECUTION_CONTEXT_UNAVAILABLE",
        "windows",
        stage,
        format!(
            "自身桌面环境查询未成功；last_error=0x{last_error:08X}；零码表示没有扩展信息，不表示查询成功"
        ),
        "环境字段保留未知；不改为 false，不切换桌面或打开其他进程的桌面",
    )
}

fn name_matches(buffer: &[u16], needed: u32, expected: &str) -> Option<bool> {
    let units = needed as usize / 2;
    if needed % 2 != 0 || units < 2 || units > buffer.len() || buffer[units - 1] != 0 {
        return None;
    }
    let value = &buffer[..units - 1];
    if value.contains(&0) {
        return None;
    }
    Some(
        String::from_utf16(value)
            .ok()?
            .eq_ignore_ascii_case(expected),
    )
}

// Only handles already assigned to this process/thread are queried. They are
// borrowed: GetProcessWindowStation/GetThreadDesktop handles must not be closed.
fn own_object_matches(
    handle: *mut c_void,
    expected: &str,
    stage: &str,
) -> Result<bool, Diagnostic> {
    let mut buffer = [0u16; 256];
    let mut needed = 0;
    let (success, last_error) = unsafe {
        SetLastError(WIN32_ERROR(0));
        let success = GetUserObjectInformationW(
            handle,
            2,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut needed,
        ); // UOI_NAME
        (success, GetLastError().0)
    };
    if !success.as_bool() {
        return Err(context_error(stage, last_error));
    }
    name_matches(&buffer, needed, expected).ok_or_else(|| {
        Diagnostic::new(
            "WX_UIA_EXECUTION_CONTEXT_INVALID",
            "windows",
            stage,
            "自身桌面对象名称返回长度或编码不完整；分类保留未知",
            "不输出原始对象名称，不按损坏结果猜测桌面归属",
        )
    })
}

pub(super) fn execution_context() -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let (station, station_error) = unsafe {
        SetLastError(WIN32_ERROR(0));
        let handle = GetProcessWindowStation();
        (handle, GetLastError().0)
    };
    let station = if station.is_null() {
        Err(context_error("own_window_station", station_error))
    } else {
        own_object_matches(station, "WinSta0", "own_window_station_name")
    };
    let (desktop, desktop_error) = unsafe {
        let thread = GetCurrentThreadId();
        SetLastError(WIN32_ERROR(0));
        let handle = GetThreadDesktop(thread);
        (handle, GetLastError().0)
    };
    let desktop = if desktop.is_null() {
        Err(context_error("own_thread_desktop", desktop_error))
    } else {
        own_object_matches(desktop, "Default", "own_thread_desktop_name")
    };
    let mut value = |result: Result<bool, Diagnostic>| match result {
        Ok(value) => Some(value),
        Err(error) => {
            diagnostics.push(error);
            None
        }
    };
    let station = value(station);
    let desktop = value(desktop);
    diagnostics.push(context_diagnostic(station, desktop));
    diagnostics
}

fn context_diagnostic(station: Option<bool>, desktop: Option<bool>) -> Diagnostic {
    Diagnostic::new(
        "WX_UIA_EXECUTION_CONTEXT",
        "windows",
        "own_desktop_context",
        format!(
            "window_station_is_winsta0={station:?}；desktop_is_default={desktop:?}；只分类当前进程/调用线程自身对象，未读取应用内容或其他桌面"
        ),
        "非 Default 或非 WinSta0 只是环境差异，不单独证明拒绝访问或失败原因；由主线程在获准的正常交互桌面上下文对照",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn raw(value: i32, last_error: u32) -> RawResult {
        RawResult {
            returned: BOOL(value),
            last_error,
        }
    }

    #[test]
    fn failure_zero_code_and_successful_empty_enumeration_are_not_conflated() {
        let empty = Progress::default();
        assert_eq!(
            classify(raw(0, 0), empty),
            Outcome::NoCallbacksNoErrorDetail
        );
        assert_eq!(classify(raw(1, 0), empty), Outcome::Complete);
        assert_eq!(classify(raw(-1, 5), empty), Outcome::Complete); // any nonzero BOOL succeeds
        assert_eq!(classify(raw(0, 5), empty), Outcome::Failed(5));
        let seen = Progress {
            callbacks: 8,
            matched: 2,
            retained: 1,
            ..empty
        };
        assert_eq!(classify(raw(0, 0), seen), Outcome::FailedWithoutErrorDetail);
        assert_eq!(classify(raw(0, 1400), seen), Outcome::Failed(1400));
        for (result, progress) in [(raw(0, 0), empty), (raw(0, 5), empty), (raw(0, 0), seen)] {
            let outcome = classify(result, progress);
            assert!(!outcome.complete());
            let diagnostic = outcome.diagnostic(result, progress);
            assert!(!diagnostic.message.contains("HRESULT"));
            assert!(diagnostic.message.contains("raw_bool=0"));
            assert!(
                diagnostic
                    .message
                    .contains(&format!("callbacks={}", progress.callbacks))
            );
        }
        assert_eq!(
            Outcome::NoCallbacksNoErrorDetail
                .diagnostic(raw(0, 0), empty)
                .code,
            "WX_UIA_ENUMERATION_NO_CALLBACKS"
        );
        assert_eq!(
            Outcome::Failed(5).diagnostic(raw(0, 5), empty).code,
            "WX_UIA_ACCESS_DENIED"
        );
    }

    #[test]
    fn callback_stop_is_explicit_and_never_inferred_from_last_error_alone() {
        for reason in [StopReason::TimeBudget, StopReason::CallbackLimit] {
            let progress = Progress {
                callbacks: 1,
                stop: Some(reason),
                ..Default::default()
            };
            for last_error in [0, 5, 1223] {
                let outcome = classify(raw(0, last_error), progress);
                assert_eq!(outcome, Outcome::Stopped(reason));
                assert!(!outcome.complete());
                assert!(!outcome.needs_context(progress));
            }
            assert_eq!(classify(raw(1, 0), progress), Outcome::Inconsistent);
            assert_eq!(
                classify(
                    raw(0, 0),
                    Progress {
                        callbacks: 0,
                        ..progress
                    }
                ),
                Outcome::Inconsistent
            );
        }
        assert_eq!(
            classify(raw(0, 1223), Progress::default()),
            Outcome::Failed(1223)
        );
        assert_eq!(callback_error(true), 0);
        assert_eq!(callback_error(false), 1223);
    }

    #[test]
    fn raw_boundary_clears_stale_error_and_captures_before_any_other_call() {
        struct PureApi {
            calls: Vec<&'static str>,
            error: u32,
            produced_error: u32,
        }
        impl EnumApi for PureApi {
            fn set_error(&mut self, error: u32) {
                self.calls.push("clear");
                self.error = error;
            }
            unsafe fn enumerate(&mut self, _: WNDENUMPROC, _: LPARAM) -> BOOL {
                assert_eq!(self.error, 0);
                self.calls.push("enum");
                self.error = self.produced_error;
                BOOL(0)
            }
            fn error(&mut self) -> u32 {
                self.calls.push("error");
                self.error
            }
        }
        let mut api = PureApi {
            calls: Vec::new(),
            error: 5,
            produced_error: 0,
        };
        let result = unsafe { capture(&mut api, None, LPARAM(0)) };
        assert_eq!(api.calls, ["clear", "enum", "error"]);
        assert_eq!(result.last_error, 0);
        assert_eq!(
            classify(result, Progress::default()),
            Outcome::NoCallbacksNoErrorDetail
        );
        api.calls.clear();
        api.produced_error = 5;
        let result = unsafe { capture(&mut api, None, LPARAM(0)) };
        assert_eq!(api.calls, ["clear", "enum", "error"]);
        assert_eq!(classify(result, Progress::default()), Outcome::Failed(5));
    }

    #[test]
    fn own_context_names_are_classified_without_exposing_them_or_guessing_unknown() {
        for (name, expected, result) in [
            ("winsta0", "WinSta0", true),
            ("Default", "Default", true),
            ("private-desktop-sentinel", "Default", false),
        ] {
            let encoded: Vec<u16> = name.encode_utf16().chain([0]).collect();
            assert_eq!(
                name_matches(&encoded, (encoded.len() * 2) as u32, expected),
                Some(result)
            );
        }
        assert_eq!(name_matches(&[0], 0, "Default"), None);
        assert_eq!(name_matches(&[65], 2, "Default"), None);
        assert_eq!(name_matches(&[65, 0], 10, "Default"), None);
        assert_eq!(name_matches(&[0xd800, 0], 4, "Default"), None);
        let diagnostic = context_diagnostic(Some(true), Some(false));
        assert!(
            diagnostic
                .message
                .contains("desktop_is_default=Some(false)")
        );
        assert!(!diagnostic.message.contains("private-desktop-sentinel"));
        assert!(
            context_diagnostic(None, None)
                .message
                .contains("desktop_is_default=None")
        );
        assert_eq!(
            context_error("own_thread_desktop", 0).code,
            "WX_UIA_EXECUTION_CONTEXT_UNAVAILABLE"
        );
    }
}
