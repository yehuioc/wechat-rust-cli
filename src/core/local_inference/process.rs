//! A non-inherited, anonymous Windows Job owns the server from process creation.
use super::{
    ALIAS,
    assets::{MODEL, PROJECTOR, Verified},
    failure,
};
use crate::domain::{Diagnostic, Result};
use std::{
    net::Ipv4Addr,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
};
use windows::{
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE, WAIT_TIMEOUT},
        NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
        },
        Networking::WinSock::AF_INET,
        System::{JobObjects::*, SystemInformation::GetWindowsDirectoryW, Threading::*},
    },
    core::{BOOL, PCWSTR, PWSTR},
};

fn spawn_error() -> Diagnostic {
    failure("E_MODEL_LOCAL_START")
}
fn identity() -> Diagnostic {
    failure("E_MODEL_LOCAL_IDENTITY")
}
fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

pub(super) struct Child {
    job: Option<OwnedHandle>,
    process: OwnedHandle,
    pid: u32,
}

impl Drop for Child {
    fn drop(&mut self) {
        drop(self.job.take());
        // Closing the last job handle requests termination. Keep the file locks
        // during normal teardown until Windows has finished with the process.
        unsafe {
            let _ = WaitForSingleObject(raw(&self.process), 3000);
        }
    }
}

impl Child {
    #[cfg(test)]
    pub(super) fn id(&self) -> u32 {
        self.pid
    }

    #[cfg(test)]
    pub(super) fn observer(&self) -> OwnedHandle {
        self.process.try_clone().unwrap()
    }

    pub(super) fn listening(&self, port: u16) -> Result<bool> {
        if unsafe { WaitForSingleObject(raw(&self.process), 0) } != WAIT_TIMEOUT {
            return Err(failure("E_MODEL_LOCAL_EXIT"));
        }
        let bound = listener(self.pid, port)?;
        if unsafe { WaitForSingleObject(raw(&self.process), 0) } != WAIT_TIMEOUT {
            return Err(failure("E_MODEL_LOCAL_EXIT"));
        }
        Ok(bound)
    }
}

fn owner(rows: &[MIB_TCPROW_OWNER_PID], pid: u32, port: u16) -> Result<bool> {
    let mut found = false;
    for row in rows {
        let address = row.dwLocalAddr.to_ne_bytes();
        let target = u16::from_be(row.dwLocalPort as u16) == port;
        let local = address == Ipv4Addr::LOCALHOST.octets();
        if row.dwOwningPid == pid {
            if !local || !target || found {
                return Err(identity());
            }
            found = true;
        } else if target && (local || address == [0; 4]) {
            return Err(identity());
        }
    }
    Ok(found)
}

// Ask IP Helper about listeners only. Never open an unrelated process, probe its
// endpoint, or persist any rows. Re-check ownership before sending even the key.
fn listener(pid: u32, port: u16) -> Result<bool> {
    let mut words = vec![0u32; 1024];
    for _ in 0..4 {
        let mut size = std::mem::size_of_val(words.as_slice()) as u32;
        let status = unsafe {
            GetExtendedTcpTable(
                Some(words.as_mut_ptr().cast()),
                &mut size,
                false,
                u32::from(AF_INET.0),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER.0 {
            words.resize((size as usize).div_ceil(4) + 64, 0);
            continue;
        }
        if status != 0 {
            return Err(identity());
        }
        let count = words[0] as usize;
        if count > std::mem::size_of_val(&words[1..]) / size_of::<MIB_TCPROW_OWNER_PID>() {
            return Err(identity());
        }
        // MIB_TCPTABLE_OWNER_PID is a DWORD count and DWORD-aligned flexible array.
        let rows = unsafe { std::slice::from_raw_parts(words[1..].as_ptr().cast(), count) };
        return owner(rows, pid, port);
    }
    Err(identity())
}

fn command(port: u16) -> String {
    format!(
        "llama-server.exe --offline --no-ui --no-ui-mcp-proxy --no-slots \
        --host 127.0.0.1 --port {port} --alias {ALIAS} -m ..\\{MODEL} --mmproj ..\\{PROJECTOR} \
        -np 1 --ctx-size 32768 -ngl 99 --no-warmup --threads 4 --no-cache-idle-slots \
        --temp 0 --seed 17 --log-disable --no-log-jsonl"
    )
}

fn environment(temp: &Path, key: &str) -> Result<Vec<u16>> {
    let mut path = [0u16; 32768];
    let len = unsafe { GetWindowsDirectoryW(Some(&mut path)) } as usize;
    if len == 0 || len >= path.len() {
        return Err(spawn_error());
    }
    let windows = String::from_utf16(&path[..len]).map_err(|_| spawn_error())?;
    let temp = temp.to_str().ok_or_else(spawn_error)?;
    // Build a fresh environment. In particular, never inherit proxy settings,
    // host model options, debug logging flags, secrets, DLL or backend overrides.
    // On the target RTX 4070 SUPER with b13171, COOPMAT2 added tens of seconds
    // before the first token of each new process. Keep the normal Vulkan path,
    // the full context, and GPU vision. Recheck this choice on backend upgrades.
    Ok(format!(
        "APPDATA={temp}\0GGML_VK_DISABLE_COOPMAT2=1\0HF_HUB_OFFLINE=1\0\
        LLAMA_API_KEY={key}\0LOCALAPPDATA={temp}\0\
        NO_PROXY=*\0PATH={windows}\\System32\0SystemRoot={windows}\0TEMP={temp}\0TMP={temp}\0\
        USERPROFILE={temp}\0WINDIR={windows}\0\0"
    )
    .encode_utf16()
    .collect())
}

struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.0) }
    }
}

pub(super) fn launch(assets: &Verified, port: u16, key: &str) -> Result<Child> {
    let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(|_| spawn_error())?;
    let job = unsafe { OwnedHandle::from_raw_handle(job.0) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        SetInformationJobObject(
            raw(&job),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    }
    .map_err(|_| spawn_error())?;

    // A post-spawn AssignProcessToJobObject would leave an orphan if the CLI
    // died in that gap. Fail closed when the OS cannot apply JOB_LIST at birth.
    let mut size = 0usize;
    let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut size) };
    if size == 0 {
        return Err(spawn_error());
    }
    let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
    let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
    unsafe { InitializeProcThreadAttributeList(Some(list), 1, None, &mut size) }
        .map_err(|_| spawn_error())?;
    let jobs = [raw(&job)];
    let attributes = Attributes(list);
    unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            Some(jobs.as_ptr().cast()),
            size_of_val(&jobs),
            None,
            None,
        )
    }
    .map_err(|_| spawn_error())?;
    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: size_of::<STARTUPINFOEXW>() as u32,
            dwFlags: STARTF_USESHOWWINDOW,
            wShowWindow: 0,
            ..Default::default()
        },
        lpAttributeList: attributes.0,
    };
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let exe = wide(&assets.bin.join("llama-server.exe"));
    let cwd = wide(&assets.bin);
    let mut line: Vec<_> = command(port).encode_utf16().chain([0]).collect();
    let mut env = environment(&assets.temp, key)?;
    let mut info = PROCESS_INFORMATION::default();
    let created = unsafe {
        CreateProcessW(
            PCWSTR(exe.as_ptr()),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            Some(env.as_ptr().cast()),
            PCWSTR(cwd.as_ptr()),
            &startup.StartupInfo,
            &mut info,
        )
    };
    env.fill(0);
    created.map_err(|_| spawn_error())?;
    let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess.0) };
    drop(unsafe { OwnedHandle::from_raw_handle(info.hThread.0) });
    let mut contained = BOOL::default();
    unsafe { IsProcessInJob(raw(&process), Some(raw(&job)), &mut contained) }
        .map_err(|_| spawn_error())?;
    if !contained.as_bool() {
        return Err(spawn_error());
    }
    Ok(Child {
        job: Some(job),
        process,
        pid: info.dwProcessId,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_unique_loopback_listener_of_the_expected_process_qualifies() {
        let row = MIB_TCPROW_OWNER_PID {
            dwOwningPid: 89,
            dwLocalAddr: u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets()),
            dwLocalPort: 23456u16.to_be() as u32,
            ..Default::default()
        };
        assert!(owner(&[row], 89, 23456).unwrap());
        assert!(owner(&[row], 90, 23456).is_err());
        assert!(owner(&[row, row], 89, 23456).is_err());
        assert!(
            owner(
                &[MIB_TCPROW_OWNER_PID {
                    dwLocalAddr: 0,
                    ..row
                }],
                89,
                23456
            )
            .is_err()
        );
        assert!(!owner(&[], 89, 23456).unwrap());
        let line = command(23456);
        assert!(line.contains("--host 127.0.0.1") && !line.contains("--api-key"));
        let env = environment(Path::new("synthetic"), "synthetic-key").unwrap();
        let env = String::from_utf16(&env).unwrap();
        assert!(env.contains("\0GGML_VK_DISABLE_COOPMAT2=1\0"));
        assert!(env.contains("LLAMA_API_KEY=synthetic-key\0") && env.ends_with("\0\0"));
        assert!(
            !env.contains("HTTP_PROXY=")
                && !env.contains("HTTPS_PROXY=")
                && !env.contains("GGML_BACKEND_PATH=")
        );
    }
}
