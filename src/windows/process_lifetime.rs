//! Process metadata only. No UIA, process memory, termination or new binding.
use crate::domain::{Diagnostic, ProcessInstance, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessLifetime {
    Running,
    Exited,
    Absent,
    Replaced,
}

fn invalid() -> Diagnostic {
    Diagnostic::new(
        "E_SEND_RECOVERY_PROCESS", "windows", "sender_recovery",
        "无法核实原发送进程生命周期，未解除未决状态",
        "保留原记录；完整退出原微信后重试sender recover，不按PID或窗口消失猜测",
    )
}

pub fn inspect(instance: &ProcessInstance) -> Result<ProcessLifetime> {
    if instance.pid == 0 || instance.creation_filetime == 0 {
        return Err(invalid());
    }
    #[cfg(windows)]
    { native::inspect(instance) }
    #[cfg(not(windows))]
    { Err(invalid()) }
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::{
        Win32::{
            Foundation::{CloseHandle, ERROR_NO_MORE_FILES, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::{
                Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS},
                Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject},
            },
        },
        core::Error,
    };

    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) { let _ = unsafe { CloseHandle(self.0) }; }
    }
    fn os(error: Error) -> Diagnostic {
        let mut d = invalid();
        d.message = format!("进程元数据检查失败（HRESULT=0x{:08X}），未解除未决状态", error.code().0 as u32);
        d
    }

    // An OpenProcess error is never interpreted as termination. Only a complete
    // successful process snapshot can establish absence; access errors stop here.
    fn present(pid: u32) -> Result<bool> {
        let started = Instant::now();
        let snapshot = Handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.map_err(os)?);
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut step = unsafe { Process32FirstW(snapshot.0, &mut entry) };
        let mut count = 0;
        loop {
            match step {
                Ok(()) => {
                    count += 1;
                    if count > 8192 || started.elapsed() >= Duration::from_secs(2) { return Err(invalid()); }
                    if entry.th32ProcessID == pid { return Ok(true); }
                    step = unsafe { Process32NextW(snapshot.0, &mut entry) };
                }
                Err(error) if error.code() == ERROR_NO_MORE_FILES.to_hresult() => return Ok(false),
                Err(error) => return Err(os(error)),
            }
        }
    }

    pub(super) fn inspect(instance: &ProcessInstance) -> Result<ProcessLifetime> {
        if !present(instance.pid)? { return Ok(ProcessLifetime::Absent); }
        let process = Handle(unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, instance.pid)
        }.map_err(os)?);
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        unsafe { GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user) }.map_err(os)?;
        let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        if created == 0 { return Err(invalid()); }
        if created != instance.creation_filetime { return Ok(ProcessLifetime::Replaced); }
        match unsafe { WaitForSingleObject(process.0, 0) } {
            WAIT_OBJECT_0 => Ok(ProcessLifetime::Exited),
            WAIT_TIMEOUT => Ok(ProcessLifetime::Running),
            _ => Err(invalid()),
        }
    }
}
