//! Fetch an existing, explicitly bound project export. Never enumerate
//! exports or use a path from message text. No extraction or Office reader.
use super::{DocumentRequest, Origin, record::FileIdentity};
use md5::Md5;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{File, OpenOptions},
    io::Read,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::*};

type Check<T> = Result<T, &'static str>;
const NO_BINDING: &str = "没有与此消息绑定的项目导出包。可将已有导出加入项目后重新查看。";
const AMBIGUOUS: &str = "此消息对应的导出、原始消息或附件不唯一，未选择同名文件。";
const MISMATCH: &str = "导出包的会话、消息、附件信息或摘要不一致，请重新核对原包。";
const PATH: &str = "导出路径不可用、包含链接或文件正在修改，未打开目录。";
const TIMEOUT: &str = "核对超时，本次未确认原件。";
const LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, PartialEq, Eq, Deserialize)]
struct Target {
    #[serde(skip)]
    server_id: String,
    account_id: String,
    conversation_id: String,
    message_id: String,
    timestamp_ms: i64,
    sender_id: String,
    outer_direction: String,
    attachment: FileIdentity,
}

#[derive(Deserialize)]
struct Index {
    schema_version: u8,
    materials: Vec<Material>,
}

// Only metadata from selected-material.ps1. Do not copy the chat transcript.
#[derive(Deserialize)]
struct Material {
    account: String,
    conversation_id: String,
    selection_mode: String,
    selected_message_ids: Option<Vec<String>>,
    id: String,
    export_name: String,
}

#[derive(Deserialize)]
struct Manifest {
    account_id: String,
    conversation_id: String,
    selection_mode: String,
    selected_message_ids: Vec<String>,
    count: usize,
    messages: Vec<Row>,
    attachments: Vec<Attachment>,
}

#[derive(Deserialize)]
struct Row {
    id: String,
    timestamp_ms: Option<i64>,
    sender_id: Option<String>,
    direction: String,
    kind: String,
    file: Option<FileFields>,
    #[serde(default)]
    media: Vec<Attachment>,
}

#[derive(Deserialize)]
struct FileFields {
    name: String,
    size_bytes: String,
    md5: String,
    extension: String,
    conflicting_metadata: bool,
}

#[derive(Deserialize, PartialEq)]
struct Attachment {
    message_id: String,
    nested_path: Option<String>,
    forward_entry: Option<String>,
    data_id: Option<String>,
    data_type: Option<String>,
    kind: String,
    name: Option<String>,
    path: Option<String>,
    quality: Option<String>,
    readable_is_derivative: Option<bool>,
    size_bytes: Option<u64>,
    sha256: Option<String>,
    md5: Option<String>,
    unavailable_reason: Option<String>,
}

fn check_time(deadline: Instant) -> Check<()> {
    (Instant::now() < deadline).then_some(()).ok_or(TIMEOUT)
}

// Hold each directory against rename until the operation ends. The final
// component of each open is itself inspected, never followed through a link.
pub(super) fn pin(path: &Path, directory: bool) -> Check<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    if directory {
        options
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0);
    } else {
        options
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags((FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_OPEN_REPARSE_POINT).0);
    }
    let file = options.open(path).map_err(|_| PATH)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(|_| PATH)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0) != directory
        || !directory && info.nNumberOfLinks != 1
    {
        return Err(PATH);
    }
    Ok(file)
}

fn read_json(file: &File, deadline: Instant) -> Check<Vec<u8>> {
    check_time(deadline)?;
    let len = file.metadata().map_err(|_| PATH)?.len();
    if len == 0 || len > 64 * 1024 * 1024 {
        return Err(MISMATCH);
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(len + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| PATH)?;
    check_time(deadline)?;
    if bytes.len() as u64 != len {
        return Err(MISMATCH);
    }
    Ok(bytes)
}

fn decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Check<T> {
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
        .map_err(|_| MISMATCH)
}

fn index(root: &Path, deadline: Instant) -> Check<Index> {
    let dir = root.join("agenda");
    let _dir = pin(&dir, true)?;
    let path = dir.join("selected-materials.json");
    if !path.try_exists().map_err(|_| PATH)? {
        return Err(NO_BINDING);
    }
    let index: Index = decode(&read_json(&pin(&path, false)?, deadline)?)?;
    if index.schema_version != 1 {
        return Err(MISMATCH);
    }
    Ok(index)
}

fn one<T>(mut items: impl Iterator<Item = T>) -> Check<T> {
    let item = items.next().ok_or(MISMATCH)?;
    if items.next().is_some() {
        return Err(AMBIGUOUS);
    }
    Ok(item)
}

fn material<'a>(index: &'a Index, target: &Target) -> Check<&'a Material> {
    let mut matches = index.materials.iter().filter(|m| {
        m.account == target.account_id
            && m.conversation_id == target.conversation_id
            && matches!(m.selection_mode.as_str(), "message_ids" | "server_ids")
            && m.selected_message_ids
                .as_ref()
                .is_some_and(|ids| ids.contains(&target.message_id))
    });
    let entry = matches.next().ok_or(NO_BINDING)?;
    if matches.next().is_some() {
        return Err(AMBIGUOUS);
    }
    let name = &entry.export_name;
    if name.is_empty()
        || name.chars().count() > 80
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
    {
        return Err(PATH);
    }
    Ok(entry)
}

fn attachment<'a>(
    manifest: &'a Manifest,
    entry: &Material,
    target: &Target,
) -> Check<(&'a str, &'a str)> {
    // The selected list can be in click order and the transcript in time
    // order. Require an exact bijection, never pair entries by position.
    let selected: BTreeSet<_> = manifest.selected_message_ids.iter().collect();
    if manifest.account_id != target.account_id
        || manifest.conversation_id != target.conversation_id
        || manifest.selection_mode != entry.selection_mode
        || entry.selected_message_ids.as_ref() != Some(&manifest.selected_message_ids)
        || manifest.count != manifest.messages.len()
        || manifest.count != manifest.selected_message_ids.len()
        || selected.len() != manifest.count
        || manifest
            .messages
            .iter()
            .map(|m| &m.id)
            .collect::<BTreeSet<_>>()
            != selected
    {
        return Err(MISMATCH);
    }
    let row = one(manifest
        .messages
        .iter()
        .filter(|m| m.id == target.message_id))?;
    let meta = row.file.as_ref().ok_or(MISMATCH)?;
    let a = one(manifest
        .attachments
        .iter()
        .filter(|a| a.message_id == target.message_id))?;
    let file = &target.attachment;
    let sha = a.sha256.as_deref().ok_or(MISMATCH)?;
    let path = a.path.as_deref().ok_or(PATH)?;
    if row.kind != "file"
        || row.timestamp_ms != Some(target.timestamp_ms)
        || row.sender_id.as_ref() != Some(&target.sender_id)
        || row.direction != target.outer_direction
        || meta.conflicting_metadata
        || meta.name != file.name
        || meta.size_bytes != file.size_bytes.to_string()
        || !meta.md5.eq_ignore_ascii_case(&file.md5)
        || row.media.as_slice() != std::slice::from_ref(a)
        || a.kind != "file"
        || [
            &a.nested_path,
            &a.forward_entry,
            &a.data_id,
            &a.data_type,
            &a.unavailable_reason,
        ]
        .iter()
        .any(|field| field.as_deref().is_some_and(|s| !s.is_empty()))
        || a.name.as_ref() != Some(&file.name)
        || a.quality.as_deref() != Some("original")
        || a.readable_is_derivative != Some(false)
        || a.size_bytes != Some(file.size_bytes)
        || !a
            .md5
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(&file.md5))
        || sha.len() != 64
        || !sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(MISMATCH);
    }
    let (leaf, ext) = path
        .strip_prefix("附件/")
        .and_then(|name| name.split_once('.'))
        .ok_or(PATH)?;
    if leaf.len() != 6
        || !leaf.bytes().all(|c| c.is_ascii_digit())
        || ext.is_empty()
        || !ext.bytes().all(|c| c.is_ascii_alphanumeric())
        || !ext.eq_ignore_ascii_case(&meta.extension)
        || !file
            .name
            .rsplit_once('.')
            .is_some_and(|(_, e)| e.eq_ignore_ascii_case(ext))
    {
        return Err(PATH);
    }
    if manifest
        .attachments
        .iter()
        .filter(|x| {
            x.path
                .as_deref()
                .is_some_and(|s| s.replace('\\', "/").eq_ignore_ascii_case(path))
        })
        .count()
        != 1
    {
        return Err(AMBIGUOUS);
    }
    Ok((path, sha))
}

#[derive(Clone, PartialEq)]
pub(in crate::sidebar) struct Verified {
    pub number: usize,
    origin: Origin,
    target: Target,
    manifest_sha256: String,
    folder: PathBuf,
    file: String,
    sha256: String,
}

pub(in crate::sidebar) struct Pinned {
    pub directory: PathBuf,
    _handles: Vec<File>,
}

fn verify(
    root: &Path,
    origin: &Origin,
    target: Target,
    number: usize,
    deadline: Instant,
) -> Check<(Verified, Pinned)> {
    check_time(deadline)?;
    let mut locks = vec![pin(root, true)?];
    let bindings = index(root, deadline)?;
    let entry = material(&bindings, &target)?;
    let exports = root.join("exports");
    let folder = exports.join(&entry.export_name);
    for path in [&exports, &folder] {
        locks.push(pin(path, true)?);
    }
    let manifest_file = pin(&folder.join("messages.json"), false)?;
    let bytes = read_json(&manifest_file, deadline)?;
    if format!("{:x}", Sha256::digest(&bytes)) != entry.id {
        return Err("导出清单的 SHA-256 已变化，请重新核对原包。");
    }
    locks.push(manifest_file);
    let manifest: Manifest = decode(&bytes).map_err(|_| "导出清单字段不完整或格式不匹配。")?;
    let (relative, sha) = attachment(&manifest, entry, &target)?;
    check_time(deadline)?;
    let directory = folder.join("附件");
    locks.push(pin(&directory, true)?);
    let mut file = pin(&folder.join(relative), false)?;
    if file.metadata().map_err(|_| PATH)?.len() != target.attachment.size_bytes {
        return Err(MISMATCH);
    }
    let mut size = 0u64;
    let mut short = Md5::new();
    let mut full = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        check_time(deadline)?;
        let count = file.read(&mut buffer).map_err(|_| PATH)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        short.update(&buffer[..count]);
        full.update(&buffer[..count]);
    }
    if size != target.attachment.size_bytes
        || format!("{:x}", short.finalize()) != target.attachment.md5
        || !format!("{:x}", full.finalize()).eq_ignore_ascii_case(sha)
    {
        return Err(MISMATCH);
    }
    check_time(deadline)?;
    locks.push(file);
    Ok((
        Verified {
            number,
            origin: origin.clone(),
            target,
            manifest_sha256: entry.id.clone(),
            folder,
            file: relative.to_owned(),
            sha256: sha.to_owned(),
        },
        Pinned {
            directory,
            _handles: locks,
        },
    ))
}

impl Verified {
    pub fn label(&self) -> String {
        format!("来源 {} · {}", self.number, self.target.attachment.name)
    }

    pub fn report(&self) -> String {
        format!(
            "已核对本机导出原件 · {} 字节\n文件摘要与原消息 MD5 及导出清单 SHA-256 一致。仅核对字节，未读取文档正文。\n位置：{}\nSHA-256：{}\n",
            self.target.attachment.size_bytes,
            self.folder.join(&self.file).display(),
            self.sha256
        )
    }

    // Click-time verification includes the current archive and inverse
    // server mapping. A stale view cannot authorize a changed directory.
    pub fn recheck(&self, root: &Path) -> Check<Pinned> {
        let deadline = Instant::now() + LIMIT;
        let document = super::load(
            root,
            DocumentRequest::new("", "", std::slice::from_ref(&self.origin)),
        );
        let current = descriptor(document.sources.first().ok_or(MISMATCH)?)?;
        if current != self.target {
            return Err(MISMATCH);
        }
        let (next, pin) = verify(root, &self.origin, current, self.number, deadline)?;
        if next != *self {
            return Err(MISMATCH);
        }
        Ok(pin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::store::Store;

    #[test]
    fn a_late_hash_or_an_unsafe_package_path_cannot_bind() {
        assert_eq!(
            check_time(Instant::now() - Duration::from_millis(1)),
            Err(TIMEOUT)
        );
        let target = Target {
            server_id: "1".into(),
            account_id: "a".into(),
            conversation_id: "c".into(),
            message_id: "m".into(),
            timestamp_ms: 1,
            sender_id: "s".into(),
            outer_direction: "incoming".into(),
            attachment: FileIdentity {
                name: "sample.txt".into(),
                md5: "1".repeat(32),
                size_bytes: 1,
            },
        };
        for name in [
            "..",
            "x/../outside",
            "drive:ads",
            r"other\share",
            "invalid.",
        ] {
            let index = Index {
                schema_version: 1,
                materials: vec![Material {
                    account: "a".into(),
                    conversation_id: "c".into(),
                    selection_mode: "message_ids".into(),
                    selected_message_ids: Some(vec!["m".into()]),
                    id: "0".repeat(64),
                    export_name: name.into(),
                }],
            };
            assert!(matches!(material(&index, &target), Err(PATH)));
        }
    }

    #[test]
    #[ignore = "only existing agenda materials listed in WECHAT_ORIGIN_TEST_MANIFESTS"]
    fn authorized_bound_file_copies_match_raw_message_digests() {
        // Only exact file-message metadata. No searching neighbors or
        // extra conversations and no Office document parser or opener.
        let raw = std::env::var("WECHAT_ORIGIN_TEST_MANIFESTS")
            .expect("exact list of already bound manifest hashes required");
        let authorized: std::collections::HashSet<_> = raw.split(',').collect();
        assert!(
            !authorized.is_empty()
                && authorized
                    .iter()
                    .all(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        );
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let mut index = index(&root, Instant::now() + LIMIT).unwrap();
        index
            .materials
            .retain(|m| authorized.contains(m.id.as_str()));
        assert_eq!(index.materials.len(), authorized.len());
        assert!(
            authorized
                .iter()
                .all(|digest| index.materials.iter().any(|m| m.id == *digest))
        );
        let archive = super::super::Archive::open(&root).unwrap();
        let config = Store::open_read_only(&root, Duration::from_millis(350))
            .unwrap()
            .source_config()
            .unwrap();
        let agenda: serde_json::Value =
            decode(&std::fs::read(root.join("agenda/agenda.json")).unwrap()).unwrap();
        let mut checked = 0;
        for entry in &index.materials {
            let ids = entry.selected_message_ids.as_ref().unwrap();
            let mut origins = agenda["project_tasks"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|task| task["origins"].as_array().into_iter().flatten())
                .filter(|o| {
                    o["message_kind"] == "file"
                        && o["account"] == entry.account
                        && o["conversation_id"] == entry.conversation_id
                        && ids.iter().any(|id| o["message_id"] == *id)
                });
            let origin: Origin =
                serde_json::from_value(origins.next().expect("missing bound origin").clone())
                    .unwrap();
            assert!(origins.all(|o| o["message_id"].as_str() == origin.message_id.as_deref()));
            let message = origin.archived(Some(&archive)).unwrap();
            let body = origin.body(&message).unwrap();
            assert!(body.kind == "file" && origin.path().is_none());
            let server_id = super::super::anchor::indexed_server_id(&config, &message)
                .unwrap()
                .unwrap();
            let target = Target {
                server_id,
                attachment: super::super::record::file_identity(message.text.as_deref().unwrap())
                    .unwrap(),
                account_id: message.account_id,
                conversation_id: message.conversation_id,
                message_id: message.id,
                timestamp_ms: message.timestamp_ms.unwrap(),
                sender_id: message.sender_id.unwrap(),
                outer_direction: origin.outer_direction.clone().unwrap(),
            };
            let (result, _pins) =
                verify(&root, &origin, target, 1, Instant::now() + LIMIT).unwrap();
            assert!(
                result.manifest_sha256 == entry.id
                    && result.report().contains("已核对本机导出原件")
            );
            checked += 1;
        }
        println!("verified_packages={checked} checked_message_md5_and_export_sha256=true");
    }
}

fn descriptor(guide: &super::anchor::SourceGuide) -> Check<Target> {
    let payload = guide.navigation_payload().ok_or(MISMATCH)?;
    if payload["archive_verified"] != true
        || payload["message_kind"] != "file"
        || !payload["nested_path"].is_null()
        || payload["archive_second_count"] != 1
        || payload["archive_match_count_complete"] != true
    {
        return Err(MISMATCH);
    }
    let mut target: Target = serde_json::from_value(payload.clone()).map_err(|_| MISMATCH)?;
    target.server_id = guide.database_server_id.clone().ok_or(MISMATCH)?;
    Ok(target)
}

pub(super) struct Review {
    pub only: Option<usize>,
    pub verified: Vec<Verified>,
    deadline: Instant,
}

impl Review {
    pub(super) fn new(only: Option<usize>) -> Self {
        Self {
            only,
            verified: Vec::new(),
            deadline: Instant::now() + LIMIT,
        }
    }

    pub(super) fn check(
        &mut self,
        root: &Path,
        origin: &Origin,
        guide: &super::anchor::SourceGuide,
    ) -> Check<String> {
        let (file, _pins) = verify(
            root,
            origin,
            descriptor(guide)?,
            guide.source_number,
            self.deadline,
        )?;
        let report = file.report();
        self.verified.push(file);
        Ok(report)
    }
}
