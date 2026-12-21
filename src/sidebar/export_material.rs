//! User-initiated reuse of a verified, local sidebar export.
use super::{
    export_io::{self, ExportResult, run_json, script},
    projects::Project,
};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Clone, Deserialize)]
pub(super) struct Package {
    pub path: PathBuf,
    sha256: String,
    messages: usize,
    attachments: usize,
    has_gaps: bool,
}

impl Package {
    pub fn locate(&self, data: &Path) -> Result<(), String> {
        let root = data
            .join("exports")
            .canonicalize()
            .map_err(|_| "找不到导出目录")?;
        let path = self
            .path
            .canonicalize()
            .map_err(|_| "压缩包已移除，请重新导出打包")?;
        if path.parent() != Some(root.as_path())
            || export_io::read_document(&path)?.1 != self.sha256
        {
            return Err("压缩包已变化，请重新导出打包".into());
        }
        std::process::Command::new("explorer.exe")
            .arg("/select,")
            .arg(&self.path)
            .spawn()
            .map(|_| ())
            .map_err(|_| "无法定位压缩包".into())
    }

    pub fn caption(&self) -> String {
        format!(
            "已打包 {} 条消息、{} 份附件{}。未发送。\r\n{}\r\nSHA-256  {}",
            self.messages,
            self.attachments,
            if self.has_gaps {
                "，有缺失或待核对内容"
            } else {
                ""
            },
            self.path.display(),
            self.sha256
        )
    }
}

pub(super) fn package(export: &ExportResult, data: &Path) -> Result<Package, String> {
    let _documents = export.verify(data)?;
    let result: Package = run_json(
        script("package-chat.ps1")
            .arg("-Directory")
            .arg(&export.directory)
            .arg("-DataDirectory")
            .arg(data),
        "打包",
    )?;
    if result.messages != export.count
        || !result.path.is_file()
        || result.path.parent() != export.directory.parent()
        || result.path.extension().is_none_or(|e| e != "zip")
        || result.sha256.len() != 64
        || !result.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("无法确认本次压缩包，请检查导出目录。".into());
    }
    Ok(result)
}

fn require_checked(export: &ExportResult) -> Result<(), String> {
    // The whole visible range also uses a frozen ID list. Only an explicit
    // checked export represents consent to attach these messages to a project.
    if !export.checked || export.count == 0 || export.account.trim().is_empty() {
        return Err("请先勾选消息并使用「仅导出勾选」。".into());
    }
    Ok(())
}

pub(super) fn projects(export: &ExportResult, data: &Path) -> Result<Vec<String>, String> {
    require_checked(export)?;
    #[derive(Deserialize)]
    struct List {
        projects: Vec<Project>,
    }
    let list: List = run_json(
        script("project-tracking.ps1")
            .args(["-Action", "list", "-Account", &export.account])
            .arg("-AgendaDirectory")
            .arg(data.join("agenda")),
        "读取项目",
    )?;
    let names: Vec<_> = list
        .projects
        .into_iter()
        .filter(|p| p.account == export.account && !p.name.trim().is_empty())
        .map(|p| p.name)
        .collect();
    if names.is_empty() {
        return Err("没有同账号项目，请先在「项目」中建立项目。".into());
    }
    Ok(names)
}

#[derive(Deserialize)]
struct Origin {
    source: Option<String>,
    sent_at: Option<String>,
    outer_sender_id: Option<String>,
    source_sender_name: Option<String>,
    outer_sender_name: Option<String>,
    attachment_name: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Material {
    pub id: String,
    pub title: String,
    account: String,
    conversation_id: String,
    display_name: String,
    added_at: String,
    count: usize,
    attachments: usize,
    missing_attachments: usize,
    incomplete_entries: usize,
    state: String,
    directory: Option<PathBuf>,
    origins: Vec<Origin>,
}

impl Material {
    pub fn can_open(&self) -> bool {
        matches!(self.state.as_str(), "ready" | "partial") && self.directory.is_some()
    }
    pub fn detail(&self, project: &str) -> String {
        let state = match self.state.as_str() {
            "ready" => "文件已核对",
            "partial" => "有缺失或未确认的原件",
            "missing" => "导出文件缺失，仅保留添加时原文",
            _ => "导出内容已变化，仅保留添加时原文",
        };
        let mut text = format!(
            "{project}\r\n{} · {}\r\n添加于 {}\r\n{} 条消息 · {} 份附件\r\n{} · 缺附件 {} 份，不完整 {} 项\r\n仅本次选取，不改变跟踪来源。",
            self.display_name,
            self.account,
            self.added_at,
            self.count,
            self.attachments,
            state,
            self.missing_attachments,
            self.incomplete_entries
        );
        for origin in &self.origins {
            let sender = origin
                .source_sender_name
                .as_ref()
                .or(origin.outer_sender_name.as_ref())
                .or(origin.outer_sender_id.as_ref())
                .map(String::as_str)
                .unwrap_or("发送者未知");
            let body = origin
                .source
                .as_ref()
                .filter(|s| !s.is_empty())
                .or(origin.attachment_name.as_ref())
                .map(String::as_str)
                .unwrap_or("无可读文字");
            let time = origin.sent_at.as_deref().unwrap_or("时间待核对");
            text.push_str(&format!("\r\n\r\n{sender} · {time}\r\n{body}"));
        }
        text
    }
}

#[derive(Deserialize)]
struct Added {
    project: String,
    account: String,
    added: bool,
    material: Material,
}

pub(super) fn add(export: &ExportResult, project: &str, data: &Path) -> Result<String, String> {
    require_checked(export)?;
    let _documents = export.verify(data)?;
    let result: Added = run_json(
        script("selected-material.ps1")
            .args(["-Action", "add", "-Project", project])
            .arg("-Directory")
            .arg(&export.directory)
            .arg("-DataDirectory")
            .arg(data),
        "添加材料",
    )?;
    let row = result.material;
    if result.project != project
        || result.account != export.account
        || row.account != export.account
        || row.conversation_id != export.chat
        || row.id != export.manifest_hash
        || row.count != export.count
        || !row.can_open()
        || row.directory.as_ref() != Some(&export.directory)
    {
        return Err("添加结果与本次导出不符，请在项目中核对。".into());
    }
    Ok(format!(
        "「{project}」{} {} 条材料{}。未更改跟踪来源。",
        if result.added {
            "已添加"
        } else {
            "已收录"
        },
        row.count,
        if row.state == "partial" {
            "，有缺失或待核对内容"
        } else {
            ""
        }
    ))
}

#[derive(Deserialize)]
struct List {
    project: String,
    account: String,
    materials: Vec<Material>,
}

pub(super) fn list(project: &str, account: &str, data: &Path) -> Result<Vec<Material>, String> {
    let result: List = run_json(
        script("selected-material.ps1")
            .args(["-Action", "list", "-Project", project])
            .arg("-DataDirectory")
            .arg(data),
        "读取项目材料",
    )?;
    if result.project != project
        || account.is_empty()
        || result.account != account
        || result.materials.iter().any(|m| m.account != account)
    {
        return Err("项目或账号已变化，请返回并刷新项目。".into());
    }
    Ok(result.materials)
}

pub(super) fn open(project: &str, account: &str, id: &str, data: &Path) -> Result<(), String> {
    let directory = list(project, account, data)?
        .into_iter()
        .find(|m| m.id == id && m.can_open())
        .and_then(|m| m.directory)
        .ok_or("材料已变化或缺失，请刷新后核对。")?;
    export_io::open_directory(&directory, data)
}

pub(super) fn create_task(
    project: &str,
    account: &str,
    id: &str,
    title: &str,
    date: &str,
    data: &Path,
) -> Result<String, String> {
    if title.trim().is_empty()
        || !list(project, account, data)?
            .iter()
            .any(|m| m.id == id && m.can_open())
    {
        return Err("请核对待办标题和材料，刷新后重试。".into());
    }
    let mut command = script("project-task-action.ps1");
    command
        .args([
            "-Action",
            "create",
            "-Project",
            project,
            "-MaterialKey",
            id,
            "-Title",
            title,
        ])
        .arg("-AgendaDirectory")
        .arg(data.join("agenda"));
    if !date.is_empty() {
        command.arg("-Date").arg(date);
    }
    #[derive(Deserialize)]
    struct Receipt {
        task_id: String,
        project: String,
        account: String,
        material_id: String,
        created: bool,
        title: String,
        planned_date: Option<String>,
    }
    let receipt: Receipt = run_json(&mut command, "创建待办")?;
    let uncertain = "无法核实待办，请先刷新「当前安排」核对，避免重复创建。";
    if receipt.project != project
        || receipt.account != account
        || receipt.material_id != id
        || receipt.created
            && (receipt.title != title
                || receipt.planned_date.as_deref().unwrap_or_default() != date)
    {
        return Err(uncertain.into());
    }
    let file = std::fs::File::open(data.join("agenda/agenda.json")).map_err(|_| uncertain)?;
    let agenda: super::Agenda =
        serde_json::from_reader(std::io::BufReader::new(file)).map_err(|_| uncertain)?;
    if !agenda.project_tasks.iter().any(|task| {
        task.project == project
            && task.task.id.as_ref() == Some(&receipt.task_id)
            && task.task.title == receipt.title
    }) {
        return Err(uncertain.into());
    }
    Ok(if receipt.created {
        format!("已创建「{}」，可在「当前安排」查看。", receipt.title)
    } else {
        format!(
            "本次材料已关联「{}」，未重复创建或更改原待办。",
            receipt.title
        )
    })
}
