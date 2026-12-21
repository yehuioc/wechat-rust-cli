use super::{error, io_error};
use crate::domain::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata},
    io::Read,
    path::{Component, Path, PathBuf},
};

const MAX_FILE_BYTES: u64 = 25 * 1024 * 1024;
const MAX_TEXT_SCAN: u64 = 512 * 1024;
const MAX_OPTIONS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Document {
    root: PathBuf,
    relative: PathBuf,
    #[serde(default)]
    offered_sha256: Option<[u8; 32]>,
}

impl Document {
    pub(super) fn label(&self) -> String {
        format!(
            "{} / {}",
            directory_name(&self.root),
            self.relative.display()
        )
    }

    pub(super) fn pin_choice(&mut self, roots: &[PathBuf]) -> bool {
        self.offered_sha256 = self.open(roots).ok().map(|(_, bytes)| Sha256::digest(bytes).into());
        self.offered_sha256.is_some()
    }

    pub(super) fn pinned(&self) -> bool {
        self.offered_sha256.is_some()
    }

    pub(super) fn open(&self, roots: &[PathBuf]) -> Result<(String, Vec<u8>)> {
        if !roots.contains(&self.root)
            || !self
                .relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(unavailable());
        }
        let path = self.root.join(&self.relative);
        // Refuse links/junctions including parents swapped out since the search.
        validate_path(&self.root, true)?;
        for parent in path.ancestors().skip(1).take_while(|p| *p != self.root) {
            validate_path(parent, true)?;
        }
        validate_path(&path, false)?;
        let real = fs::canonicalize(&path).map_err(io_error)?;
        if !real.starts_with(&self.root) || !is_document(&real) {
            return Err(unavailable());
        }
        let name = real
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(unavailable)?;
        let mut bytes = Vec::new();
        scoped_file(&real, &self.root)?
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(io_error)?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(error(
                "E_PICKUP_SIZE",
                "pickup",
                "附件为空或超出 25 MiB 的本地发送上限",
                "请指定较小的现有文件",
            ));
        }
        if let Some(expected) = self.offered_sha256 {
            if <[u8; 32]>::from(Sha256::digest(&bytes)) != expected {
                return Err(unavailable());
            }
        }
        Ok((name.to_owned(), bytes))
    }
}

fn directory_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if name == "markdown" {
        let parent = path
            .parent()
            .and_then(Path::file_name)
            .unwrap_or_default()
            .to_string_lossy();
        return parent.split("__course_").next().unwrap_or(&parent).into();
    }
    name.into_owned()
}

fn unavailable() -> crate::domain::Diagnostic {
    error(
        "E_PICKUP_FILE",
        "pickup",
        "文件已变化、不可读取或超出配置的检索范围",
        "重新检索并核对本地目录",
    )
}

#[cfg(windows)]
fn is_link(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_link(meta: &Metadata) -> bool {
    meta.file_type().is_symlink()
}

pub(super) fn validate_path(path: &Path, directory: bool) -> Result<()> {
    let meta = fs::symlink_metadata(path).map_err(io_error)?;
    if is_link(&meta)
        || if directory {
            !meta.is_dir()
        } else {
            !meta.is_file()
        }
    {
        return Err(unavailable());
    }
    Ok(())
}

pub(super) fn scoped_file(path: &Path, root: &Path) -> Result<File> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW},
    };
    let file = File::open(path).map_err(io_error)?;
    let handle = HANDLE(file.as_raw_handle());
    let needed = unsafe { GetFinalPathNameByHandleW(handle, &mut [], FILE_NAME_NORMALIZED) };
    if needed == 0 || needed > 32768 {
        return Err(unavailable());
    }
    let mut output = vec![0u16; needed as usize];
    let length =
        unsafe { GetFinalPathNameByHandleW(handle, &mut output, FILE_NAME_NORMALIZED) } as usize;
    if length == 0 || length >= output.len() {
        return Err(unavailable());
    }
    let actual = PathBuf::from(std::ffi::OsString::from_wide(&output[..length]));
    if actual != path || !actual.starts_with(root) || !file.metadata().map_err(io_error)?.is_file() {
        return Err(unavailable());
    }
    Ok(file)
}

pub(super) fn approved_roots(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    #[cfg(not(test))]
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .ok_or_else(unavailable)?;
    #[cfg(test)]
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    let workspace = fs::canonicalize(workspace).map_err(io_error)?;
    let mut roots = Vec::new();
    for path in paths {
        if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
            return Err(unavailable());
        }
        validate_path(path, true)?;
        let dir = fs::canonicalize(path).map_err(io_error)?;
        if dir == workspace
            || !dir.starts_with(&workspace)
            || dir
                .strip_prefix(&workspace)
                .map_err(|_| unavailable())?
                .components()
                .any(|p| p.as_os_str().to_string_lossy().starts_with('.'))
        {
            return Err(unavailable());
        }
        if !roots.contains(&dir) {
            roots.push(dir);
        }
    }
    Ok(roots)
}

fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}

fn is_document(file: &Path) -> bool {
    matches!(
        extension(file).as_str(),
        "md" | "txt" | "pdf" | "doc" | "docx" | "ppt" | "pptx" | "xls" | "xlsx" | "odp" | "odt"
    )
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric() && *c != '的')
        .flat_map(char::to_lowercase)
        .collect()
}

fn search_terms(request: &str) -> Vec<String> {
    let mut text = request.to_lowercase();
    for filler in [
        ".md", ".txt", ".xlsx", ".xls", ".docx", ".doc", ".odt", ".odp",
        "幻灯片",
        "发给我",
        "给我发",
        "帮我",
        "给我",
        "我要",
        "我想要",
        "请把",
        "发回来",
        "发一下",
        "发我",
        "一下",
        "找出来",
        "找一下",
        "找",
        "那一份",
        "那份",
        "这份",
        "那节课",
        "这节课",
        "这门课",
        "课程",
        "文稿",
        "讲稿",
        "转录",
        "课件",
        "原件",
        "pptx",
        "ppt",
        "pdf",
        "docx",
        "markdown",
        "文件",
        "小李讲",
        "李老师讲",
        "小李",
        "李老师",
        "关于",
        "有关",
        "主题是",
    ] {
        text = text.replace(filler, " ");
    }
    let mut terms = Vec::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        let word = normalize(word.trim_matches(['把', '请', '的', '讲', '课', '吧', '吗']));
        if !word.is_empty() {
            terms.push(word);
        }
    }
    terms
}

pub(super) fn follow_up(request: &str, previous: &str) -> String {
    if search_terms(request).is_empty() && !requested_extensions(request).is_empty() {
        format!("{request} {}", search_terms(previous).join(" "))
    } else {
        request.to_owned()
    }
}

fn requested_extensions(request: &str) -> &[&str] {
    let lower = request.to_lowercase();
    if lower.contains("pptx") {
        &["pptx"]
    } else if lower.contains("ppt") {
        &["ppt", "pptx"]
    } else if lower.contains("幻灯片") || lower.contains("课件") {
        &["ppt", "pptx", "odp"]
    } else if lower.contains("pdf") {
        &["pdf"]
    } else if lower.contains("docx") {
        &["docx"]
    } else if lower.contains(".doc") {
        &["doc"]
    } else if lower.contains(".xlsx") {
        &["xlsx"]
    } else if lower.contains(".xls") {
        &["xls"]
    } else if lower.contains(".txt") {
        &["txt"]
    } else if lower.contains(".odp") {
        &["odp"]
    } else if lower.contains(".odt") {
        &["odt"]
    } else if lower.contains("markdown") || lower.contains(".md") {
        &["md"]
    } else if lower.contains("文稿") || lower.contains("讲稿") || lower.contains("转录") {
        &["md", "txt", "doc", "docx", "pdf"]
    } else {
        &[]
    }
}

pub(super) enum Matches {
    NeedsDetails,
    None,
    WrongFormat(Vec<Document>),
    Found(Vec<Document>),
}

pub(super) fn search(roots: &[PathBuf], request: &str) -> Result<Matches> {
    let exact = request.trim().trim_matches(['"', '“', '”', '《', '》']);
    let terms = search_terms(request);
    let formats = requested_extensions(request);
    let mut title_matches = Vec::new();
    let mut content_matches = Vec::new();
    let verified = approved_roots(roots)?;
    if verified != roots {
        return Err(unavailable());
    }
    for root in verified {
        let mut pending = vec![root.clone()];
        while let Some(dir) = pending.pop() {
            validate_path(&dir, true)?;
            if fs::canonicalize(&dir).map_err(io_error)? != dir {
                return Err(unavailable());
            }
            for entry in fs::read_dir(dir).map_err(io_error)? {
                let entry = entry.map_err(io_error)?;
                let path = entry.path();
                let meta = fs::symlink_metadata(&path).map_err(io_error)?;
                if is_link(&meta) || entry.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                if meta.is_dir() {
                    pending.push(path);
                    continue;
                }
                if !meta.is_file() || !is_document(&path) {
                    continue;
                }
                let relative = path.strip_prefix(&root).map_err(|_| unavailable())?;
                let scope = normalize(&format!("{} {}", directory_name(&root), relative.display()));
                let exact_name = exact.eq_ignore_ascii_case(&entry.file_name().to_string_lossy());
                let document = Document {
                    root: root.clone(),
                    relative: relative.to_owned(),
                    offered_sha256: None,
                };
                if exact_name
                    || (!terms.is_empty() && terms.iter().all(|term| matches_term(&scope, term)))
                {
                    title_matches.push((u8::from(exact_name), path, document));
                } else if !terms.is_empty() && matches!(extension(&path).as_str(), "md" | "txt") {
                    let mut bytes = Vec::new();
                    scoped_file(&path, &root)?
                        .take(MAX_TEXT_SCAN)
                        .read_to_end(&mut bytes)
                        .map_err(io_error)?;
                    let body = normalize(&String::from_utf8_lossy(&bytes));
                    if terms
                        .iter()
                        .all(|term| matches_term(&scope, term) || matches_term(&body, term))
                    {
                        content_matches.push((0, path, document));
                    }
                }
            }
        }
    }
    let mut found = if title_matches.is_empty() {
        content_matches
    } else {
        title_matches
    };
    if found.is_empty() {
        return Ok(if terms.is_empty() {
            Matches::NeedsDetails
        } else {
            Matches::None
        });
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.dedup_by(|a, b| a.1 == b.1);
    if found[0].0 == 1 {
        found.retain(|r| r.0 == 1);
    }
    let eligible: Vec<_> = found
        .iter()
        .filter(|r| formats.is_empty() || formats.contains(&extension(&r.1).as_str()))
        .take(MAX_OPTIONS)
        .map(|r| r.2.clone())
        .collect();
    Ok(if eligible.is_empty() {
        Matches::WrongFormat(found.into_iter().take(MAX_OPTIONS).map(|r| r.2).collect())
    } else {
        Matches::Found(eligible)
    })
}

fn matches_term(text: &str, term: &str) -> bool {
    text.match_indices(term).any(|(start, _)| {
        // DAY1 must not select DAY10, DAY11, … .
        !term.ends_with(|c: char| c.is_ascii_digit())
            || !text
                .as_bytes()
                .get(start + term.len())
                .is_some_and(u8::is_ascii_digit)
    })
}
