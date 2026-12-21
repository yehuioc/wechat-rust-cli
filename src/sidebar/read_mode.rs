use super::{CREATE_NO_WINDOW, project};
use serde_json::Value;
use std::{os::windows::process::CommandExt, process::Command, sync::mpsc, thread};
use windows::Win32::{
    Foundation::{CloseHandle, FILETIME, HWND},
    System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    UI::WindowsAndMessaging::GetWindowThreadProcessId,
};

pub(super) enum Mode {
    Check,
    Enable,
}
pub(super) enum State {
    AvailableOn,
    AvailableOff,
    Unavailable,
}

fn instance(hwnd: usize, pid: u32) -> Result<u64, String> {
    let mut owner = 0;
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut owner));
        if owner == 0 || owner != pid {
            return Err("微信窗口已变化，请重新打开来源。".into());
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .map_err(|_| "无法核实微信进程身份。")?;
        let (mut created, mut exit, mut kernel, mut user) = Default::default();
        let result = GetProcessTimes(handle, &mut created, &mut exit, &mut kernel, &mut user);
        let _ = CloseHandle(handle);
        result.map_err(|_| "无法读取微信启动时间。")?;
        let FILETIME {
            dwHighDateTime,
            dwLowDateTime,
        } = created;
        Ok((u64::from(dwHighDateTime) << 32) | u64::from(dwLowDateTime))
    }
}

fn inspect(hwnd: usize, pid: u32, action: Mode) -> Result<(State, String), String> {
    let birth = instance(hwnd, pid)?;
    let system = std::env::var_os("SystemRoot").ok_or("找不到系统 PowerShell。")?;
    let mut cmd = Command::new(
        std::path::Path::new(&system).join("System32/WindowsPowerShell/v1.0/powershell.exe"),
    );
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
    ])
    .arg(project().join("scripts/inspect-origin-read-mode.ps1"))
    .arg("-TargetProcessId")
    .arg(pid.to_string())
    .arg("-ExpectedCreationFileTimeUtc")
    .arg(birth.to_string());
    match action {
        Mode::Check => cmd.args(["-Action", "Inspect"]),
        Mode::Enable => cmd.args(["-Action", "SetOn", "-ExpectedState", "Off"]),
    };
    let output = cmd
        .current_dir(project())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|_| "无法检查微信设置。")?;
    if instance(hwnd, pid)? != birth {
        return Err("检查期间微信已重新启动，请重新打开来源。".into());
    }
    if !output.status.success() {
        return Err("未能核实当前微信设置的状态。".into());
    }
    let report: Value =
        serde_json::from_slice(&output.stdout).map_err(|_| "无法读取设置检查结果。")?;
    let mode = report
        .pointer("/after/read_mode")
        .ok_or("微信未返回读屏设置的状态。")?;
    if mode["available"] == true {
        match mode["state"].as_str() {
            Some("On") => {
                return Ok((
                    State::AvailableOn,
                    "已确认读屏优化模式开启，可重新双击来源验证定位。".into(),
                ));
            }
            Some("Off") => return Ok((State::AvailableOff, "微信显示读屏优化模式已关闭。".into())),
            _ => {}
        }
    }
    let message = match mode["reason"].as_str() {
        Some("READ_MODE_NOT_EXPOSED") => {
            "当前微信未公开读屏优化模式。可用下方原文和搜索短句找回消息。"
        }
        Some("READ_MODE_AMBIGUOUS") => {
            "有多个候选设置项，无法确定读屏优化模式。可继续查看来源原文。"
        }
        _ => "未能完整核实微信读屏设置。可继续查看来源原文。",
    };
    Ok((State::Unavailable, message.into()))
}

pub(super) fn start(
    hwnd: usize,
    pid: u32,
    action: Mode,
) -> Result<mpsc::Receiver<Result<(State, String), String>>, String> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("wechat-read-mode".into())
        .spawn(move || {
            let _ = tx.send(inspect(hwnd, pid, action));
        })
        .map_err(|_| "无法启动设置检查。")?;
    Ok(rx)
}
