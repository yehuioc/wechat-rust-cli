//! Explicit account discovery from configured roots and verified process mapping paths.
//! Never reads database bytes or process memory; no discovery runs on module import.
use super::error;
use crate::domain::{AuthenticatedSource, Diagnostic, ProcessInstance, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DiscoveryRequest {
    pub roots: Vec<PathBuf>,
    pub pid: Option<u32>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscoveredAccount {
    pub db_storage_root: PathBuf,
    pub account_id_hint: Option<String>,
    pub mapped_pids: Vec<u32>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscoveryReport {
    pub accounts: Vec<DiscoveredAccount>,
    pub complete: bool,
    pub diagnostics: Vec<Diagnostic>,
}

/// Exhaustive traversal evidence for one process lifetime, not UI login authentication.
#[derive(Clone, Debug, Serialize)]
pub struct MappedStorageReport {
    pub instance: ProcessInstance,
    /// Normalized physical paths, including unknown/renamed account directories.
    pub roots: BTreeSet<String>,
    pub complete: bool,
    pub diagnostics: Vec<Diagnostic>,
    #[serde(skip)]
    devices: Vec<(String, String)>,
}
impl MappedStorageReport {
    pub fn require_unique_source(&self, source: &AuthenticatedSource) -> Result<()> {
        if !self.complete {
            return Err(failure(
                "SOURCE_MAPPING_PARTIAL",
                "进程映射遍历不完整，不能绑定发送来源",
            ));
        }
        if self.roots.len() != 1 {
            return Err(failure(
                "SOURCE_MAPPING_AMBIGUOUS",
                "进程没有唯一的数据库映射根",
            ));
        }
        let expected = normalized_path(&source.db_storage_root.to_string_lossy(), &self.devices)?;
        if !self.roots.contains(&expected) {
            return Err(failure(
                "SOURCE_MAPPING_MISMATCH",
                "进程映射根与已认证来源不符",
            ));
        }
        Ok(())
    }
}

pub fn inspect_process_storage_roots(
    expected: ProcessInstance,
    limits: DiscoveryLimits,
) -> Result<MappedStorageReport> {
    #[cfg(windows)]
    {
        inspect_process_storage_roots_with(expected, &mut native::Environment::new(), limits)
    }
    #[cfg(not(windows))]
    {
        let _ = (expected, limits);
        Err(failure(
            "SOURCE_DISCOVERY_PLATFORM",
            "进程映射检查仅支持Windows",
        ))
    }
}

#[doc(hidden)]
pub fn inspect_process_storage_roots_with(
    expected: ProcessInstance,
    env: &mut dyn DiscoveryEnvironment,
    limits: DiscoveryLimits,
) -> Result<MappedStorageReport> {
    if expected.pid == 0
        || expected.creation_filetime == 0
        || limits.max_regions == 0
        || limits.max_entries == 0
        || limits.max_duration_ms == 0
    {
        return Err(failure(
            "SOURCE_DISCOVERY_REQUEST",
            "进程实例或查询预算无效",
        ));
    }
    let mut report = MappedStorageReport {
        instance: expected.clone(),
        roots: BTreeSet::new(),
        complete: true,
        diagnostics: Vec::new(),
        devices: Vec::new(),
    };
    let result = (|| -> Result<()> {
        checked(env, &limits)?;
        report.devices = env.device_paths()?;
        let mut process = env.open_process(expected.pid)?;
        if process.creation_filetime()? != expected.creation_filetime {
            return Err(failure(
                "SOURCE_PROCESS_INSTANCE_CHANGED",
                "PID不再属于预期创建时间的进程",
            ));
        }
        if !wechat_image(&process.image_path()?) {
            return Err(failure(
                "SOURCE_DISCOVERY_PROCESS_IMAGE",
                "进程实际映像不匹配微信",
            ));
        }
        let mut count = 0;
        let scan =
            scan_database_mappings(process.as_mut(), env, &limits, &report.devices, &mut count);
        report.complete = scan.diagnostics.is_empty();
        report.diagnostics.extend(scan.diagnostics);
        for path in scan.paths {
            if let Some(at) = path.rfind("\\db_storage\\") {
                report
                    .roots
                    .insert(path[..at + "\\db_storage".len()].into());
                if report.roots.len() > limits.max_entries {
                    return Err(failure("SOURCE_DISCOVERY_BUDGET", "映射根数量超过查询预算"));
                }
            }
        }
        // Same held handle: no reopen-by-PID race between the two observations.
        if process.creation_filetime()? != expected.creation_filetime {
            return Err(failure(
                "SOURCE_PROCESS_INSTANCE_CHANGED",
                "扫描期间进程实例已失效",
            ));
        }
        checked(env, &limits)?;
        Ok(())
    })();
    if let Err(d) = result {
        report.complete = false;
        report.diagnostics.push(d);
    }
    Ok(report)
}
pub fn current_account(report: &DiscoveryReport) -> Result<DiscoveredAccount> {
    if !report.complete {
        return Err(failure(
            "SOURCE_DISCOVERY_PARTIAL",
            "发现范围未能完整检查，不能自动确定当前账号",
        ));
    }
    let mut mapped = report.accounts.iter().filter(|a| !a.mapped_pids.is_empty());
    let selected = mapped.next().ok_or_else(|| {
        failure(
            "SOURCE_DISCOVERY_CURRENT_UNCONFIRMED",
            "没有经映像核验的数据库映射账号",
        )
    })?;
    if mapped.next().is_some() {
        return Err(failure(
            "SOURCE_DISCOVERY_AMBIGUOUS",
            "多个账号同时有进程映射证据，须明确选择",
        ));
    }
    Ok(selected.clone())
}
pub fn discover(request: DiscoveryRequest) -> Result<DiscoveryReport> {
    #[cfg(windows)]
    {
        discover_with(
            request,
            &mut native::Environment::new(),
            DiscoveryLimits::default(),
        )
    }
    #[cfg(not(windows))]
    {
        let _ = request;
        Err(failure(
            "SOURCE_DISCOVERY_PLATFORM",
            "账号映射发现仅支持Windows",
        ))
    }
}
fn failure(code: &str, message: &str) -> Diagnostic {
    error(
        code,
        "discovery",
        message,
        "核对明确的数据根、目标PID及只读查询权限；不按目录新旧选择，不自动扫描密钥或提权",
    )
}
#[cfg(all(test, not(windows)))]
mod platform_test {
    #[test]
    fn discovery_is_explicitly_unsupported() {
        assert_eq!(
            super::discover(super::DiscoveryRequest::default())
                .unwrap_err()
                .code,
            "SOURCE_DISCOVERY_PLATFORM"
        );
    }
}
fn io_failure() -> Diagnostic {
    failure("SOURCE_DISCOVERY_IO", "账号提示或目录元数据无法完整读取")
}

/// Synthetic verification seam. Production uses only the native path-query backend.
#[doc(hidden)]
pub trait DiscoveryEnvironment {
    fn config_directory(&mut self) -> Result<Option<PathBuf>>;
    /// Only process-enumeration name hints; open_process must verify the actual image.
    fn candidate_pids(&mut self) -> Result<Vec<u32>>;
    fn open_process(&mut self, pid: u32) -> Result<Box<dyn MappedProcess>>;
    /// Current DOS mappings only, not QueryDosDevice's undeleted prior mappings.
    fn device_paths(&mut self) -> Result<Vec<(String, String)>>;
    fn elapsed_ms(&self) -> u64;
}
#[doc(hidden)]
pub trait MappedProcess {
    /// Must query the held handle and reject an exited process.
    fn creation_filetime(&mut self) -> Result<u64> {
        Err(failure(
            "SOURCE_PROCESS_INSTANCE_UNAVAILABLE",
            "后端未提供进程创建时间核验",
        ))
    }
    fn image_path(&mut self) -> Result<String>;
    fn next_region(&mut self, address: u64) -> Result<Option<MappedRegion>>;
}
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct MappedRegion {
    pub base: u64,
    pub size: u64,
    pub file_path: Option<String>,
}
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct DiscoveryLimits {
    pub max_duration_ms: u64,
    pub max_regions: usize,
    pub max_entries: usize,
}
impl Default for DiscoveryLimits {
    fn default() -> Self {
        Self {
            max_duration_ms: 5000,
            max_regions: 100_000,
            max_entries: 10_000,
        }
    }
}
fn checked(env: &dyn DiscoveryEnvironment, limits: &DiscoveryLimits) -> Result<()> {
    if env.elapsed_ms() >= limits.max_duration_ms {
        Err(failure(
            "SOURCE_DISCOVERY_BUDGET",
            "发现达到时间边界，结果不完整",
        ))
    } else {
        Ok(())
    }
}
fn partial(report: &mut DiscoveryReport, diagnostic: Diagnostic) {
    report.complete = false;
    report.diagnostics.push(diagnostic);
}

struct MappingScan {
    paths: BTreeSet<String>,
    diagnostics: Vec<Diagnostic>,
}
fn scan_database_mappings(
    process: &mut dyn MappedProcess,
    env: &dyn DiscoveryEnvironment,
    limits: &DiscoveryLimits,
    devices: &[(String, String)],
    regions: &mut usize,
) -> MappingScan {
    let mut scan = MappingScan {
        paths: BTreeSet::new(),
        diagnostics: Vec::new(),
    };
    let result = (|| -> Result<()> {
        let mut address = 0;
        loop {
            checked(env, limits)?;
            if *regions >= limits.max_regions {
                return Err(failure(
                    "SOURCE_DISCOVERY_BUDGET",
                    "映射区域遍历达到查询预算",
                ));
            }
            *regions += 1;
            let Some(region) = process.next_region(address)? else {
                break;
            };
            address = region
                .base
                .checked_add(region.size)
                .filter(|end| region.size > 0 && *end > address && region.base <= address)
                .ok_or_else(|| failure("SOURCE_DISCOVERY_REGION", "区域查询未按有效范围前进"))?;
            if let Some(path) = region.file_path {
                match normalized_path(&path, devices) {
                    Ok(path) if database_mapping(&path) => {
                        scan.paths.insert(path);
                    }
                    Ok(_) => {}
                    Err(d) => scan.diagnostics.push(d),
                }
            }
        }
        Ok(())
    })();
    if let Err(d) = result {
        scan.diagnostics.push(d);
    }
    scan
}

#[doc(hidden)]
pub fn discover_with(
    request: DiscoveryRequest,
    env: &mut dyn DiscoveryEnvironment,
    limits: DiscoveryLimits,
) -> Result<DiscoveryReport> {
    if request.pid == Some(0)
        || limits.max_entries == 0
        || limits.max_regions == 0
        || limits.max_duration_ms == 0
    {
        return Err(failure("SOURCE_DISCOVERY_REQUEST", "PID或发现预算无效"));
    }
    let mut report = DiscoveryReport {
        accounts: Vec::new(),
        complete: true,
        diagnostics: Vec::new(),
    };
    let mut entries = 0;
    let roots = if request.roots.is_empty() {
        match hint_roots(env, &limits, &mut entries, &mut report) {
            Ok(roots) => roots,
            Err(d) => {
                partial(&mut report, d);
                Vec::new()
            }
        }
    } else {
        request.roots
    };
    if roots.is_empty() {
        report.diagnostics.push(failure(
            "SOURCE_DISCOVERY_NO_HINTS",
            "没有可用的数据根提示；未搜索磁盘其他位置",
        ));
        return Ok(report);
    }
    let devices = match env.device_paths() {
        Ok(v) => v,
        Err(d) => {
            partial(&mut report, d);
            Vec::new()
        }
    };
    let mut candidates: BTreeMap<String, DiscoveredAccount> = BTreeMap::new();
    for root in roots {
        if let Err(d) = checked(env, &limits) {
            partial(&mut report, d);
            break;
        }
        if !root.is_absolute() {
            partial(
                &mut report,
                failure("SOURCE_DISCOVERY_PATH", "数据根必须是绝对路径"),
            );
            continue;
        }
        let is_storage = root
            .file_name()
            .is_some_and(|v| v.eq_ignore_ascii_case("db_storage"));
        let root = match fs::canonicalize(root) {
            Ok(p) => p,
            Err(_) => {
                partial(&mut report, io_failure());
                continue;
            }
        };
        if is_storage {
            add_storage(&root, &root, &devices, &mut candidates, &mut report);
            continue;
        }
        match fs::metadata(root.join("db_storage")) {
            Ok(m) if m.is_dir() => {
                add_storage(
                    &root.join("db_storage"),
                    &root,
                    &devices,
                    &mut candidates,
                    &mut report,
                );
                continue;
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                partial(&mut report, io_failure());
                continue;
            }
            _ => {}
        }
        let children = match fs::read_dir(&root) {
            Ok(v) => v,
            Err(_) => {
                partial(&mut report, io_failure());
                continue;
            }
        };
        for child in children {
            if let Err(d) = entry_budget(env, &limits, &mut entries) {
                partial(&mut report, d);
                break;
            }
            let child = match child {
                Ok(v) => v,
                Err(_) => {
                    partial(&mut report, io_failure());
                    continue;
                }
            };
            let kind = match child.file_type() {
                Ok(v) => v,
                Err(_) => {
                    partial(&mut report, io_failure());
                    continue;
                }
            };
            if !kind.is_dir() && !kind.is_symlink() {
                continue;
            }
            add_storage(
                &child.path().join("db_storage"),
                &root,
                &devices,
                &mut candidates,
                &mut report,
            );
        }
    }
    if !candidates.is_empty() {
        let pids = if let Some(pid) = request.pid {
            vec![pid]
        } else {
            match env.candidate_pids() {
                Ok(v) => v,
                Err(d) => {
                    partial(&mut report, d);
                    Vec::new()
                }
            }
        };
        let mut regions = 0;
        for pid in pids.into_iter().collect::<BTreeSet<_>>() {
            if let Err(d) = checked(env, &limits) {
                partial(&mut report, d);
                break;
            }
            let mut process = match env.open_process(pid) {
                Ok(v) => v,
                Err(d) => {
                    partial(&mut report, d);
                    continue;
                }
            };
            let image = match process.image_path() {
                Ok(v) => v,
                Err(d) => {
                    partial(&mut report, d);
                    continue;
                }
            };
            if !wechat_image(&image) {
                partial(
                    &mut report,
                    failure(
                        "SOURCE_DISCOVERY_PROCESS_IMAGE",
                        "候选PID实际映像不匹配微信",
                    ),
                );
                continue;
            }
            let scan =
                scan_database_mappings(process.as_mut(), env, &limits, &devices, &mut regions);
            for d in scan.diagnostics {
                partial(&mut report, d);
            }
            for key in scan.paths {
                for (root, account) in &mut candidates {
                    if key
                        .strip_prefix(root.as_str())
                        .is_some_and(|rest| rest.starts_with('\\') && rest.len() > 1)
                        && !account.mapped_pids.contains(&pid)
                    {
                        account.mapped_pids.push(pid);
                    }
                }
            }
        }
    }
    report.accounts = candidates.into_values().collect();
    if report.accounts.is_empty() {
        report.diagnostics.push(failure(
            "SOURCE_DISCOVERY_NO_ACCOUNTS",
            "明确数据根中没有账号db_storage目录",
        ));
    }
    Ok(report)
}
fn add_storage(
    storage: &Path,
    root: &Path,
    devices: &[(String, String)],
    candidates: &mut BTreeMap<String, DiscoveredAccount>,
    report: &mut DiscoveryReport,
) {
    match fs::metadata(storage) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(_) => {
            partial(report, io_failure());
            return;
        }
    }
    let storage = match fs::canonicalize(storage) {
        Ok(v) => v,
        Err(_) => {
            partial(report, io_failure());
            return;
        }
    };
    if !storage.starts_with(root) {
        partial(
            report,
            failure("SOURCE_DISCOVERY_PATH_ESCAPE", "账号目录链接越出明确数据根"),
        );
        return;
    }
    let key = match normalized_path(&storage.to_string_lossy(), devices) {
        Ok(v) => v,
        Err(d) => {
            partial(report, d);
            format!("!unresolved!{}", storage.to_string_lossy().to_lowercase())
        }
    };
    candidates.entry(key).or_insert_with(|| DiscoveredAccount {
        account_id_hint: account_hint(&storage),
        db_storage_root: storage,
        mapped_pids: Vec::new(),
    });
}
fn wechat_image(path: &str) -> bool {
    matches!(
        path.rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "weixin.exe" | "wechat.exe"
    )
}
fn database_mapping(path: &str) -> bool {
    [".db", ".db-wal", ".db-shm"]
        .iter()
        .any(|suffix| path.ends_with(suffix))
}
fn account_hint(storage: &Path) -> Option<String> {
    let name = storage.parent()?.file_name()?.to_str()?;
    let (base, suffix) = name.rsplit_once('_')?;
    let internal = base.strip_prefix("wxid_")?;
    if suffix.len() == 4
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
        && !internal.is_empty()
        && internal.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        Some(base.into())
    } else {
        None
    }
}
fn entry_budget(
    env: &dyn DiscoveryEnvironment,
    limits: &DiscoveryLimits,
    entries: &mut usize,
) -> Result<()> {
    checked(env, limits)?;
    if *entries >= limits.max_entries {
        return Err(failure(
            "SOURCE_DISCOVERY_BUDGET",
            "发现达到目录条目边界，结果不完整",
        ));
    }
    *entries += 1;
    Ok(())
}
fn hint_roots(
    env: &mut dyn DiscoveryEnvironment,
    limits: &DiscoveryLimits,
    entries: &mut usize,
    report: &mut DiscoveryReport,
) -> Result<Vec<PathBuf>> {
    let Some(dir) = env.config_directory()? else {
        return Ok(Vec::new());
    };
    let files = match fs::read_dir(dir) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(io_failure()),
    };
    let mut roots = BTreeSet::new();
    for file in files {
        if let Err(d) = entry_budget(env, limits, entries) {
            partial(report, d);
            break;
        }
        let file = match file {
            Ok(v) => v,
            Err(_) => {
                partial(report, io_failure());
                continue;
            }
        };
        if !file
            .path()
            .extension()
            .is_some_and(|v| v.eq_ignore_ascii_case("ini"))
        {
            continue;
        }
        let mut bytes = Vec::new();
        if fs::File::open(file.path())
            .and_then(|f| f.take(4097).read_to_end(&mut bytes))
            .is_err()
        {
            partial(report, io_failure());
            continue;
        }
        if bytes.len() > 4096 {
            partial(
                report,
                failure("SOURCE_DISCOVERY_HINT_FORMAT", "配置提示超过支持长度"),
            );
            continue;
        }
        let text = match decode_hint(&bytes) {
            Ok(v) => v,
            Err(d) => {
                partial(report, d);
                continue;
            }
        };
        let text = text.trim().trim_matches('"');
        if text.is_empty() || text.contains(['\r', '\n', '\0']) {
            continue;
        }
        let mut root = PathBuf::from(text);
        if !root.is_absolute() {
            continue;
        }
        if !root
            .file_name()
            .is_some_and(|v| v.eq_ignore_ascii_case("xwechat_files"))
        {
            root.push("xwechat_files");
        }
        roots.insert(root);
    }
    Ok(roots.into_iter().collect())
}
fn decode_hint(bytes: &[u8]) -> Result<String> {
    let bad = || failure("SOURCE_DISCOVERY_HINT_FORMAT", "配置提示编码无法确认");
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let le = bytes[0] == 0xff;
        if bytes.len() % 2 != 0 {
            return Err(bad());
        }
        let units: Vec<_> = bytes[2..]
            .chunks_exact(2)
            .map(|p| {
                if le {
                    u16::from_le_bytes([p[0], p[1]])
                } else {
                    u16::from_be_bytes([p[0], p[1]])
                }
            })
            .collect();
        return String::from_utf16(&units).map_err(|_| bad());
    }
    if let Ok(text) = std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes))
    {
        return Ok(text.into());
    }
    #[cfg(windows)]
    {
        native::decode_gbk(bytes)
    }
    #[cfg(not(windows))]
    {
        Err(bad())
    }
}

/// Compare physical device paths, so DOS aliases never rely on guessed volume numbers.
#[doc(hidden)]
pub fn normalized_path(path: &str, devices: &[(String, String)]) -> Result<String> {
    let bad = || failure("SOURCE_DISCOVERY_PATH", "映射路径不能可靠规范化");
    if path.contains('\0') {
        return Err(bad());
    }
    let mut value = path.replace('/', "\\").to_lowercase();
    for _ in 0..8 {
        if let Some(rest) = value
            .strip_prefix("\\\\?\\unc\\")
            .or_else(|| value.strip_prefix("\\??\\unc\\"))
        {
            value = format!("\\\\{rest}");
        } else if let Some(rest) = value
            .strip_prefix("\\\\?\\")
            .or_else(|| value.strip_prefix("\\??\\"))
        {
            value = rest.into();
        }
        if value.starts_with("\\device\\mup\\") {
            value = format!("\\\\{}", &value[12..]);
        }
        if value.as_bytes().get(1) == Some(&b':') {
            if value.as_bytes().get(2) != Some(&b'\\') || !value.as_bytes()[0].is_ascii_alphabetic()
            {
                return Err(bad());
            }
            let Some((_, target)) = devices
                .iter()
                .find(|(drive, _)| drive.eq_ignore_ascii_case(&value[..2]))
            else {
                return Err(bad());
            };
            value = format!(
                "{}{}",
                target.replace('/', "\\").to_lowercase(),
                &value[2..]
            );
            continue;
        }
        let (prefix, tail) = if let Some(rest) = value.strip_prefix("\\device\\") {
            let (volume, tail) = rest.split_once('\\').ok_or_else(bad)?;
            (format!("\\device\\{volume}"), tail)
        } else if let Some(rest) = value.strip_prefix("\\\\") {
            let mut parts = rest.splitn(3, '\\');
            let server = parts.next().filter(|s| !s.is_empty()).ok_or_else(bad)?;
            let share = parts.next().filter(|s| !s.is_empty()).ok_or_else(bad)?;
            (format!("\\\\{server}\\{share}"), parts.next().unwrap_or(""))
        } else {
            return Err(bad());
        };
        let mut parts = Vec::new();
        for part in tail.split('\\') {
            match part {
                "" | "." => {}
                ".." => {
                    if parts.pop().is_none() {
                        return Err(bad());
                    }
                }
                _ => parts.push(part),
            }
        }
        return Ok(if parts.is_empty() {
            prefix
        } else {
            format!("{prefix}\\{}", parts.join("\\"))
        });
    }
    Err(bad())
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{mem::size_of, time::Instant};
    use windows::{
        Win32::{
            Foundation::{CloseHandle, ERROR_NO_MORE_FILES, FILETIME, HANDLE},
            Globalization::{MB_ERR_INVALID_CHARS, MultiByteToWideChar},
            Storage::FileSystem::{GetLogicalDrives, QueryDosDeviceW},
            System::{
                Diagnostics::ToolHelp::{
                    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                    TH32CS_SNAPPROCESS,
                },
                Memory::{
                    MEM_FREE, MEM_IMAGE, MEM_MAPPED, MEMORY_BASIC_INFORMATION, MemoryRegionInfo,
                    QueryVirtualMemoryInformation, VirtualQueryEx, WIN32_MEMORY_REGION_INFORMATION,
                },
                ProcessStatus::GetMappedFileNameW,
                SystemInformation::{GetNativeSystemInfo, SYSTEM_INFO},
                Threading::{
                    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_NAME_FORMAT,
                    PROCESS_QUERY_INFORMATION, QueryFullProcessImageNameW,
                },
            },
        },
        core::{HRESULT, PCWSTR, PWSTR},
    };
    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    fn os_error(stage: &str, error: windows::core::Error) -> Diagnostic {
        failure(
            "SOURCE_DISCOVERY_PROCESS",
            &format!(
                "只读路径查询失败：stage={stage}, HRESULT={:08x}",
                error.code().0 as u32
            ),
        )
    }
    pub(super) struct Environment {
        started: Instant,
    }
    impl Environment {
        pub fn new() -> Self {
            Self {
                started: Instant::now(),
            }
        }
    }
    impl DiscoveryEnvironment for Environment {
        fn config_directory(&mut self) -> Result<Option<PathBuf>> {
            Ok(std::env::var_os("APPDATA")
                .filter(|v| !v.is_empty())
                .map(|p| PathBuf::from(p).join("Tencent/xwechat/config")))
        }
        fn candidate_pids(&mut self) -> Result<Vec<u32>> {
            let snapshot = Handle(
                unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
                    .map_err(|e| os_error("snapshot", e))?,
            );
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut step = unsafe { Process32FirstW(snapshot.0, &mut entry) };
            let mut pids = Vec::new();
            let mut count = 0;
            loop {
                match step {
                    Ok(()) => {}
                    Err(e) if e.code() == HRESULT::from_win32(ERROR_NO_MORE_FILES.0) => break,
                    Err(e) => return Err(os_error("process_list", e)),
                }
                if count >= 20_000 || self.elapsed_ms() >= 5000 {
                    return Err(failure("SOURCE_DISCOVERY_BUDGET", "进程候选枚举达到边界"));
                }
                count += 1;
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|v| *v == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16(&entry.szExeFile[..len]).map_err(|_| {
                    failure("SOURCE_DISCOVERY_PROCESS_IMAGE", "候选映像名称编码无效")
                })?;
                if wechat_image(&name) {
                    pids.push(entry.th32ProcessID);
                }
                step = unsafe { Process32NextW(snapshot.0, &mut entry) };
            }
            Ok(pids)
        }
        fn open_process(&mut self, pid: u32) -> Result<Box<dyn MappedProcess>> {
            // Query information is sufficient for both APIs; no VM_READ or write rights.
            let handle = Handle(
                unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, false, pid) }
                    .map_err(|e| os_error("open", e))?,
            );
            let mut info = SYSTEM_INFO::default();
            unsafe {
                GetNativeSystemInfo(&mut info);
            }
            Ok(Box::new(Process {
                handle,
                end: info.lpMaximumApplicationAddress as usize as u64 + 1,
            }))
        }
        fn device_paths(&mut self) -> Result<Vec<(String, String)>> {
            let bits = unsafe { GetLogicalDrives() };
            if bits == 0 {
                return Err(os_error(
                    "logical_drives",
                    windows::core::Error::from_thread(),
                ));
            }
            let mut devices = Vec::new();
            for n in 0..26 {
                if bits & (1 << n) == 0 {
                    continue;
                }
                let drive = format!("{}:", (b'A' + n as u8) as char);
                let wide: Vec<_> = drive.encode_utf16().chain(Some(0)).collect();
                let mut buffer = vec![0u16; 32768];
                let length =
                    unsafe { QueryDosDeviceW(PCWSTR(wide.as_ptr()), Some(&mut buffer)) } as usize;
                if length == 0 || length >= buffer.len() {
                    return Err(os_error("dos_device", windows::core::Error::from_thread()));
                }
                let first = buffer[..length]
                    .iter()
                    .position(|v| *v == 0)
                    .ok_or_else(|| failure("SOURCE_DISCOVERY_PATH", "设备路径缺少终止符"))?;
                let target = String::from_utf16(&buffer[..first])
                    .map_err(|_| failure("SOURCE_DISCOVERY_PATH", "设备路径编码无效"))?;
                devices.push((drive, target));
            }
            Ok(devices)
        }
        fn elapsed_ms(&self) -> u64 {
            self.started.elapsed().as_millis().min(u64::MAX as u128) as u64
        }
    }
    struct Process {
        handle: Handle,
        end: u64,
    }
    impl Process {
        fn alive(&self) -> Result<()> {
            let mut code = 0;
            unsafe { GetExitCodeProcess(self.handle.0, &mut code) }
                .map_err(|e| os_error("process_state", e))?;
            if code != 259 {
                return Err(failure(
                    "SOURCE_DISCOVERY_PROCESS_EXITED",
                    "检查过程中候选进程已退出",
                ));
            }
            Ok(())
        }
    }
    impl MappedProcess for Process {
        fn creation_filetime(&mut self) -> Result<u64> {
            self.alive()?;
            let mut created = FILETIME::default();
            let mut exited = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            unsafe {
                GetProcessTimes(
                    self.handle.0,
                    &mut created,
                    &mut exited,
                    &mut kernel,
                    &mut user,
                )
            }
            .map_err(|e| os_error("process_times", e))?;
            if exited.dwHighDateTime != 0 || exited.dwLowDateTime != 0 {
                return Err(failure(
                    "SOURCE_DISCOVERY_PROCESS_EXITED",
                    "映射检查进程已退出",
                ));
            }
            Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
        }
        fn image_path(&mut self) -> Result<String> {
            self.alive()?;
            let mut buffer = vec![0u16; 32768];
            let mut len = buffer.len() as u32;
            unsafe {
                QueryFullProcessImageNameW(
                    self.handle.0,
                    PROCESS_NAME_FORMAT(0),
                    PWSTR(buffer.as_mut_ptr()),
                    &mut len,
                )
            }
            .map_err(|e| os_error("image", e))?;
            String::from_utf16(&buffer[..len as usize])
                .map_err(|_| failure("SOURCE_DISCOVERY_PROCESS_IMAGE", "实际映像路径编码无效"))
        }
        fn next_region(&mut self, address: u64) -> Result<Option<MappedRegion>> {
            self.alive()?;
            if address >= self.end {
                return Ok(None);
            }
            let mut info = MEMORY_BASIC_INFORMATION::default();
            let size = unsafe {
                VirtualQueryEx(
                    self.handle.0,
                    Some(address as usize as *const _),
                    &mut info,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if size != size_of::<MEMORY_BASIC_INFORMATION>() {
                return Err(os_error("region", windows::core::Error::from_thread()));
            }
            let file_path = if info.State != MEM_FREE
                && (info.Type == MEM_MAPPED || info.Type == MEM_IMAGE)
            {
                if info.Type == MEM_MAPPED {
                    let mut region = WIN32_MEMORY_REGION_INFORMATION::default();
                    let mut returned = 0;
                    unsafe {
                        QueryVirtualMemoryInformation(
                            self.handle.0,
                            info.BaseAddress,
                            MemoryRegionInfo,
                            (&mut region as *mut WIN32_MEMORY_REGION_INFORMATION).cast(),
                            size_of::<WIN32_MEMORY_REGION_INFORMATION>(),
                            Some(&mut returned),
                        )
                    }
                    .map_err(|e| os_error("mapping_kind", e))?;
                    if returned != size_of::<WIN32_MEMORY_REGION_INFORMATION>() {
                        return Err(failure(
                            "SOURCE_DISCOVERY_REGION",
                            "映射类型查询结构长度不符",
                        ));
                    }
                    // windows-rs represents the documented individual bit fields as
                    // one _bitfield. Pagefile/physical sections have no disk path.
                    let flags = unsafe { region.Anonymous.Anonymous._bitfield };
                    if flags & ((1 << 3) | (1 << 4)) != 0
                        && flags & ((1 << 1) | (1 << 2) | (1 << 5)) == 0
                    {
                        return Ok(Some(MappedRegion {
                            base: info.BaseAddress as usize as u64,
                            size: info.RegionSize as u64,
                            file_path: None,
                        }));
                    }
                }
                let mut buffer = vec![0u16; 32768];
                let len =
                    unsafe { GetMappedFileNameW(self.handle.0, info.BaseAddress, &mut buffer) }
                        as usize;
                if len == 0 || len >= buffer.len() {
                    return Err(os_error("mapped_path", windows::core::Error::from_thread()));
                }
                Some(
                    String::from_utf16(&buffer[..len])
                        .map_err(|_| failure("SOURCE_DISCOVERY_PATH", "映射文件路径编码无效"))?,
                )
            } else {
                None
            };
            Ok(Some(MappedRegion {
                base: info.BaseAddress as usize as u64,
                size: info.RegionSize as u64,
                file_path,
            }))
        }
    }
    pub(super) fn decode_gbk(bytes: &[u8]) -> Result<String> {
        let count = unsafe { MultiByteToWideChar(936, MB_ERR_INVALID_CHARS, bytes, None) };
        if count <= 0 {
            return Err(failure(
                "SOURCE_DISCOVERY_HINT_FORMAT",
                "配置提示不是UTF8/UTF16或有效GBK",
            ));
        }
        let mut buffer = vec![0u16; count as usize];
        let n = unsafe { MultiByteToWideChar(936, MB_ERR_INVALID_CHARS, bytes, Some(&mut buffer)) };
        if n != count {
            return Err(failure(
                "SOURCE_DISCOVERY_HINT_FORMAT",
                "GBK配置提示转换失败",
            ));
        }
        String::from_utf16(&buffer)
            .map_err(|_| failure("SOURCE_DISCOVERY_HINT_FORMAT", "配置提示Unicode转换失败"))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::INVALID_HANDLE_VALUE,
            System::Memory::{
                CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
                PAGE_READWRITE, UnmapViewOfFile,
            },
        };
        struct View(MEMORY_MAPPED_VIEW_ADDRESS);
        impl Drop for View {
            fn drop(&mut self) {
                unsafe {
                    let _ = UnmapViewOfFile(self.0);
                }
            }
        }
        struct FileCleanup(PathBuf);
        impl Drop for FileCleanup {
            fn drop(&mut self) {
                let parent =
                    fs::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp"))
                        .unwrap();
                assert!(fs::canonicalize(&self.0).unwrap().starts_with(parent));
                fs::remove_file(&self.0).unwrap();
            }
        }
        #[test]
        fn own_pagefile_mapping_is_not_a_path_failure_and_disk_mapping_has_a_path() {
            let mut env = Environment::new();
            // Inspect only this test process's two newly created synthetic sections.
            let mut process = env.open_process(std::process::id()).unwrap();
            {
                let section = Handle(
                    unsafe {
                        CreateFileMappingW(
                            INVALID_HANDLE_VALUE,
                            None,
                            PAGE_READWRITE,
                            0,
                            4096,
                            PCWSTR::null(),
                        )
                    }
                    .unwrap(),
                );
                let view = View(unsafe { MapViewOfFile(section.0, FILE_MAP_READ, 0, 0, 4096) });
                assert!(!view.0.Value.is_null());
                let at = view.0.Value as usize as u64;
                let region = process.next_region(at).unwrap().unwrap();
                assert!(region.base <= at && region.base + region.size > at);
                assert!(
                    region.file_path.is_none(),
                    "pagefile-backed mappings have no disk account path"
                );
            }
            let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
            fs::create_dir_all(&directory).unwrap();
            let name = format!(
                "discovery-native-{}-{}.bin",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            );
            let cleanup = FileCleanup(directory.join(name));
            {
                let file = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&cleanup.0)
                    .unwrap();
                file.set_len(4096).unwrap();
                let section = Handle(
                    unsafe {
                        CreateFileMappingW(
                            HANDLE(file.as_raw_handle()),
                            None,
                            PAGE_READWRITE,
                            0,
                            4096,
                            PCWSTR::null(),
                        )
                    }
                    .unwrap(),
                );
                let view = View(unsafe { MapViewOfFile(section.0, FILE_MAP_READ, 0, 0, 4096) });
                assert!(!view.0.Value.is_null());
                let region = process
                    .next_region(view.0.Value as usize as u64)
                    .unwrap()
                    .unwrap();
                let mapped = region
                    .file_path
                    .expect("file-backed synthetic section must retain a path");
                let devices = env.device_paths().unwrap();
                assert_eq!(
                    normalized_path(&mapped, &devices).unwrap(),
                    normalized_path(
                        &fs::canonicalize(&cleanup.0).unwrap().to_string_lossy(),
                        &devices
                    )
                    .unwrap()
                );
            }
        }
    }
}
