//! 本人指令只选择一个已授权的当前会话。时间、输出名和脚本名均由本机确定。
use super::*;
use crate::domain::Conversation;
use std::os::windows::fs::OpenOptionsExt;

mod attachment;
mod delivery;
pub(in crate::core::pickup) use delivery::DeliveryProof;
pub(super) use delivery::answer as delivery;

pub(super) fn attachment_request(text: &str) -> bool {
    attachment::recognizes(text)
}

pub(super) fn attachment_bytes(
    db: &Store,
    path: &Path,
    name: &str,
    wanted: &str,
) -> Result<Vec<u8>> {
    attachment::read(db, path, name, wanted)
}

const LIMIT: u64 = 25 * 1024 * 1024;
const DAY: i64 = 86_400_000;
const BEIJING: i64 = 8 * 3_600_000;

fn usage() -> Diagnostic {
    issue(
        "E_OWNER_EXPORT_REQUEST",
        "请按「导出项目名 会话全名 昨天的聊天记录」指定一个项目和一个会话。时间可用今天、昨天、最近七天或最近三十天。",
    )
}

fn unverified() -> Diagnostic {
    issue(
        "E_OWNER_EXPORT_VERIFY",
        "无法核实本次导出的会话、时段或资料包内容，未返回文件。请重新导出。",
    )
}

fn requested(input: &str) -> Result<(&str, &'static str)> {
    if input.contains(['\r', '\n']) {
        return Err(usage());
    }
    let body = input.trim().trim_end_matches(['。', '！', '!']);
    let body = body
        .strip_suffix("聊天记录")
        .or_else(|| body.strip_suffix("聊天"))
        .ok_or_else(usage)?
        .trim_end();
    let body = body.strip_suffix('的').unwrap_or(body).trim_end();
    [
        "昨天",
        "今天",
        "最近七天",
        "最近7天",
        "最近三十天",
        "最近30天",
    ]
    .into_iter()
    .find_map(|when| body.strip_suffix(when).map(|who| (who.trim_end(), when)))
    .ok_or_else(usage)
}

pub(super) fn identifies(name: &str, project: &str) -> bool {
    let alias = name.strip_suffix("项目").unwrap_or(name);
    let stem = project.strip_suffix("项目").unwrap_or(project);
    !alias.is_empty()
        && (name == project
            || alias == stem
            || (stem.ends_with(alias) && query::project_match(alias, stem)))
}

pub(super) fn chat(db: &Store, scope: &Access, project: &str, who: &str) -> Result<Conversation> {
    // 有分隔符时保留会话名内的空格。连写时枚举合法项目名前缀，余下部分
    // 必须唯一、完整对应当前会话。禁止靠某个群名恰好包含短名称来选择。
    let mut eligible = scope
        .projects
        .keys()
        .filter(|p| query::project_match(who, p));
    if eligible.next().map(String::as_str) != Some(project)
        || eligible.next().is_some()
        || identifies(who, project)
    {
        return Err(usage());
    }
    let mut targets = BTreeSet::new();
    for (at, _) in who
        .char_indices()
        .skip(1)
        .take_while(|(at, _)| *at <= project.len() + "项目".len())
    {
        let (name, rest) = who.split_at(at);
        if !identifies(name, project) {
            continue;
        }
        if rest.starts_with(char::is_whitespace) {
            targets.clear();
            targets.insert(rest.trim_start());
            break;
        }
        targets.insert(rest);
    }
    if targets.is_empty() {
        return Err(usage());
    }
    let doc = Snapshot::load(db)?;
    scope.project(db, &doc, project)?;
    let allowed = scope.projects.get(project).ok_or_else(changed)?;
    let roster = db.conversations(None)?;
    if roster
        .iter()
        .any(|c| c.account_id == scope.account && (c.display_name == who || c.id == who))
    {
        return Err(usage());
    }
    let mut matching = roster.into_iter().filter(|c| {
        c.account_id == scope.account
            && (targets.contains(c.display_name.as_str()) || targets.contains(c.id.as_str()))
    });
    let unknown = || {
        issue(
            "E_OWNER_EXPORT_CHAT",
            "会话不在本项目内，或无法唯一确认。请核对当前会话全名或编号。",
        )
    };
    let chat = matching.next().ok_or_else(unknown)?;
    if matching.next().is_some()
        || !chat.identity_verified
        || !matches!(
            chat.kind,
            ConversationKind::Friend | ConversationKind::Group
        )
        || !allowed.chats.contains(&chat.id)
        || [chat.id.as_str(), scope.account.as_str()]
            .iter()
            .any(|v| v.starts_with(['-', '–', '—', '―']) || v.chars().any(char::is_control))
    {
        return Err(unknown());
    }
    Ok(chat)
}

fn window(db: &Store, since: &str, when: &str, now: i64) -> Result<(String, String, bool)> {
    let today = (now + BEIJING).div_euclid(DAY) * DAY - BEIJING;
    let (start, end) = match when {
        "昨天" => (today - DAY, today),
        "今天" => (today, now),
        "最近七天" | "最近7天" => (today - 6 * DAY, now),
        "最近三十天" | "最近30天" => (today - 29 * DAY, now),
        _ => return Err(usage()),
    };
    let first = conversation::start_ms(db, since)?.max(start);
    if first >= end {
        return Err(issue(
            "E_OWNER_EXPORT_RANGE",
            "所选时段不在项目可读取的时间内，未导出。",
        ));
    }
    Ok((clock(db, first)?, clock(db, end)?, first > start))
}

fn clock(db: &Store, ms: i64) -> Result<String> {
    const CLOCK: &str =
        "SELECT strftime('%Y-%m-%dT%H:%M:%f0000+08:00',?1/1000.0,'unixepoch','+8 hours')";
    db.conn
        .query_row(CLOCK, [ms], |r| r.get(0))
        .map_err(|_| invalid())
}

pub(super) fn script(name: &str) -> Command {
    let mut cmd = Command::new("pwsh.exe");
    cmd.creation_flags(0x08000000)
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-File"])
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("scripts")
                .join(name),
        )
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn run<T: serde::de::DeserializeOwned>(cmd: &mut Command, message: &str) -> Result<T> {
    let output = cmd
        .output()
        .map_err(|_| issue("E_OWNER_EXPORT_START", "电脑上的导出脚本未能启动。"))?;
    if !output.status.success() {
        return Err(issue("E_OWNER_EXPORT_FAILED", message));
    }
    serde_json::from_slice(&output.stdout).map_err(|_| unverified())
}

#[derive(Deserialize)]
struct Export {
    output: PathBuf,
    messages: usize,
    incomplete_entries: usize,
    missing_attachments: usize,
}

// 这里只读取本次选择的范围，避免在 Rust 中重复加载整段聊天和嵌套转发。
#[derive(Deserialize)]
struct Manifest {
    account_id: String,
    conversation_id: String,
    selection_mode: String,
    since: String,
    before: String,
    count: usize,
}

#[derive(Clone, Serialize, Deserialize)]
struct Package {
    path: PathBuf,
    sha256: String,
    bytes: u64,
    messages: usize,
    incomplete_entries: usize,
    missing_attachments: usize,
    has_gaps: bool,
    has_instructions: bool,
}

// 脚本的路径回执不能成为任意文件读取接口。先按本次随机输出名限定文件，
// 再通过现有的文件句柄校验和有界读取核对实际交给发送方的同一份字节。
fn checked_zip(root: &Path, stem: &str, receipt: &Package) -> Result<(PathBuf, Vec<u8>)> {
    let leaf = receipt
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(unverified)?;
    let nonce = leaf
        .strip_prefix(stem)
        .and_then(|v| v.strip_prefix('-'))
        .and_then(|v| v.strip_suffix(".zip"))
        .ok_or_else(unverified)?;
    if nonce.len() != 32
        || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
        || receipt.path.parent() != Some(root)
        || receipt.has_instructions
    {
        return Err(unverified());
    }
    if receipt.bytes > LIMIT {
        return Err(issue(
            "E_PICKUP_SIZE",
            "聊天资料包超过 25 MiB，未发送。请缩短导出时段。",
        ));
    }
    file_pickup::validate_path(root, true).map_err(|_| unverified())?;
    let base = fs::canonicalize(root).map_err(|_| unverified())?;
    let bytes = read_file(&base, leaf, LIMIT).map_err(|_| unverified())?;
    if bytes.len() as u64 != receipt.bytes
        || !bytes.starts_with(b"PK\x03\x04")
        || sha(&bytes) != receipt.sha256
    {
        return Err(unverified());
    }
    Ok((base.join(leaf), bytes))
}

fn prepare(
    db: &Store,
    scope: &Access,
    project: &str,
    input: &str,
    apply: bool,
) -> Result<Response> {
    if !scope.export {
        return Err(issue(
            "E_OWNER_ACTION_DENIED",
            "尚未授权本人助手导出项目会话。",
        ));
    }
    let (who, when) = requested(input)?;
    let selected = chat(db, scope, project, who)?;
    let (since, before, clipped) = window(db, &scope.projects[project].since, when, now_ms())?;
    if !apply {
        return Err(issue(
            "E_OWNER_PREVIEW",
            "本次仅预览，未生成或发送聊天资料包。需要写入时在本机指定 --apply。",
        ));
    }
    let absolute = std::path::absolute(&db.root).map_err(|_| invalid())?;
    let data = absolute.to_str().ok_or_else(invalid)?;
    let data = Path::new(data.strip_prefix(r"\\?\").unwrap_or(data));
    let root = data.join("exports");
    file_pickup::validate_path(data, true)?;
    if root.try_exists().map_err(|_| invalid())? {
        file_pickup::validate_path(&root, true)?;
    }
    let stem = format!("owner-{:016x}", getrandom::u64().map_err(|_| invalid())?);
    let dir = root.join(&stem);
    let export: Export = run(
        script("export-chat.ps1")
            .arg("-DataDirectory")
            .arg(data)
            .args([
                "-Account",
                &scope.account,
                "-ConversationId",
                &selected.id,
                "-Since",
                &since,
                "-Before",
                &before,
                "-OutputName",
                &stem,
            ]),
        "聊天导出失败，未返回文件。请检查电脑上的本地归档。",
    )?;
    if export.output != dir {
        return Err(unverified());
    }
    if export.messages == 0 {
        return Ok(text_response(
            "所选时段内没有可读的本地归档消息，未发送文件。".into(),
        ));
    }
    file_pickup::validate_path(&root, true)?;
    file_pickup::validate_path(&dir, true)?;
    let manifest_path = dir.join("messages.json");
    file_pickup::validate_path(&manifest_path, false)?;
    // 固定清单直至 ZIP 完成。导出器在清单内绑定 Markdown 和逐项附件的摘要，
    // 打包器据此校验所有解压字节，重启回传仅保留本次 ZIP。
    let manifest_file = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&manifest_path)
        .map_err(|_| unverified())?;
    let manifest: Manifest = serde_json::from_reader(std::io::BufReader::new(&manifest_file))
        .map_err(|_| unverified())?;
    if manifest.account_id != scope.account
        || manifest.conversation_id != selected.id
        || manifest.selection_mode != "range"
        || manifest.since != since
        || manifest.before != before
        || manifest.count != export.messages
    {
        return Err(unverified());
    }
    let package: Package = run(
        script("package-chat.ps1")
            .arg("-DataDirectory")
            .arg(data)
            .arg("-Directory")
            .arg(&dir),
        "资料包校验失败，未返回文件。请检查本次导出。",
    )?;
    drop(manifest_file);
    if package.messages != export.messages
        || package.incomplete_entries != export.incomplete_entries
        || package.missing_attachments != export.missing_attachments
    {
        return Err(unverified());
    }
    let (path, bytes) = checked_zip(&root, &stem, &package)?;
    if chat(db, scope, project, who)? != selected {
        return Err(changed());
    }
    let label: String = selected
        .display_name
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        .take(40)
        .collect();
    let restricted = if clipped { "-仅项目时段" } else { "" };
    let gaps =
        if package.has_gaps || package.incomplete_entries > 0 || package.missing_attachments > 0 {
            "-有缺项"
        } else {
            ""
        };
    Ok(Response::Prepared {
        name: format!("{label}-{when}-本机归档{restricted}{gaps}.zip"),
        bytes,
        path,
    })
}

pub(super) fn answer(
    db: &Store,
    scope: &Access,
    project: &str,
    text: &str,
    apply: bool,
) -> Option<Result<Response>> {
    if attachment_request(text) {
        return Some(attachment::prepare(db, scope, project, text, apply));
    }
    let text = text.trim();
    let body = text
        .strip_prefix('请')
        .unwrap_or(text)
        .trim_start()
        .strip_prefix("导出")?;
    Some(prepare(db, scope, project, body, apply))
}

#[cfg(test)]
mod tests {
    use super::super::tests::fixture;
    use super::*;
    use crate::domain::{Direction, Message, MessageKind, MessagePage, ReadMode};

    const PROJECT: &str = "示例大学星辰桥";
    const ASK: &str = "导出星辰桥项目 Example 昨天的聊天记录";

    fn delivered(path: &Path) -> Value {
        let contents = Command::new("pwsh.exe")
            .creation_flags(0x08000000)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                r#"
                $ErrorActionPreference='Stop'
                $z=[IO.Compression.ZipFile]::OpenRead($env:WX_TEST_ZIP)
                try {
                    if ($z.Entries.Count -ne 2 -or !$z.GetEntry('对话.md')) { exit 2 }
                    $reader=[IO.StreamReader]::new($z.GetEntry('messages.json').Open())
                    try {
                        [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
                        [Console]::Write($reader.ReadToEnd())
                    } finally { $reader.Dispose() }
                } finally { $z.Dispose() }
            "#,
            ])
            .env("WX_TEST_ZIP", path)
            .output()
            .unwrap();
        assert!(contents.status.success());
        serde_json::from_slice(&contents.stdout).unwrap()
    }

    #[test]
    fn explicit_names_and_dates_never_expand_the_grant() {
        let (_guard, mut db, mut access) = fixture();
        let mut roster = db.conversations(None).unwrap();
        for row in &mut roster {
            row.display_name = match row.id.as_str() {
                "p" => "Example",
                "g1" => "示例大学星辰桥项目",
                "g2" => "示例-示例大学星辰桥项目群",
                _ => "班级群",
            }
            .into();
        }
        db.replace_conversation_list(&access.account, &roster)
            .unwrap();
        assert_eq!(
            answer(&db, &access, PROJECT, ASK, true)
                .unwrap()
                .err()
                .unwrap()
                .code,
            "E_OWNER_ACTION_DENIED"
        );
        access.export = true;
        assert!(
            answer(
                &db,
                &access,
                PROJECT,
                "不要导出星辰桥项目 Example 昨天的聊天记录",
                true
            )
            .is_none()
        );
        assert_eq!(
            answer(&db, &access, PROJECT, ASK, false)
                .unwrap()
                .err()
                .unwrap()
                .code,
            "E_OWNER_PREVIEW"
        );
        assert_eq!(
            answer(
                &db,
                &access,
                PROJECT,
                "导出星辰桥项目 示例大学星辰桥项目 最近七天聊天",
                false
            )
            .unwrap()
            .err()
            .unwrap()
            .code,
            "E_OWNER_PREVIEW"
        );
        for bad in [
            "导出星辰桥项目 Example 的聊天记录",
            "导出 Example 昨天的聊天记录",
            "导出星辰桥项目 昨天的聊天",
            "导出星辰桥项目 星辰桥项目 昨天的聊天",
            "导出星辰桥项目 班级群 昨天的聊天",
            "导出其他项目 Example 昨天的聊天",
            "导出星辰桥项目 Example 昨天的聊天并发给别人",
            "导出星辰桥项目 Example 昨天的聊天？",
        ] {
            assert!(
                answer(&db, &access, PROJECT, bad, true).unwrap().is_err(),
                "{bad}"
            );
        }
        let together = "导出星辰桥项目Example昨天的聊天记录";
        assert_eq!(
            answer(&db, &access, PROJECT, together, false)
                .unwrap()
                .err()
                .unwrap()
                .code,
            "E_OWNER_PREVIEW"
        );
        roster
            .iter_mut()
            .find(|c| c.id == "g2")
            .unwrap()
            .display_name = "项目Example".into();
        db.replace_conversation_list(&access.account, &roster)
            .unwrap();
        assert_eq!(
            answer(&db, &access, PROJECT, together, true)
                .unwrap()
                .err()
                .unwrap()
                .code,
            "E_OWNER_EXPORT_CHAT"
        );
        assert_eq!(
            answer(&db, &access, PROJECT, ASK, false)
                .unwrap()
                .err()
                .unwrap()
                .code,
            "E_OWNER_PREVIEW"
        );
        roster
            .iter_mut()
            .find(|c| c.id == "g1")
            .unwrap()
            .display_name = "Example".into();
        db.replace_conversation_list(&access.account, &roster)
            .unwrap();
        assert_eq!(
            answer(&db, &access, PROJECT, ASK, true)
                .unwrap()
                .err()
                .unwrap()
                .code,
            "E_OWNER_EXPORT_CHAT"
        );
        roster
            .iter_mut()
            .find(|c| c.id == "p")
            .unwrap()
            .identity_verified = false;
        db.replace_conversation_list(&access.account, &roster)
            .unwrap();
        assert_eq!(
            answer(&db, &access, PROJECT, ASK, true)
                .unwrap()
                .err()
                .unwrap()
                .code,
            "E_OWNER_AGENDA_SCOPE"
        );
        assert!(!db.root.join("exports").exists());
    }

    #[test]
    fn beijing_calendar_intersects_project_start_and_request_time() {
        let (_guard, db, _) = fixture();
        let now = 1_796_054_400_000 + 1_234; // 2026-12-01 00:00:01.234 +08:00
        assert_eq!(
            window(&db, "2026-10-01T00:00:00+08:00", "最近七天", now).unwrap(),
            (
                "2026-11-25T00:00:00.0000000+08:00".into(),
                "2026-12-01T00:00:01.2340000+08:00".into(),
                false
            )
        );
        assert_eq!(
            window(&db, "2026-11-30T01:30:00.1231000Z", "昨天", now).unwrap(),
            (
                "2026-11-30T09:30:00.1240000+08:00".into(),
                "2026-12-01T00:00:00.0000000+08:00".into(),
                true
            )
        );
        assert!(window(&db, "2026-12-01T00:00:00+08:00", "昨天", now).is_err());
        assert!(window(&db, "invalid", "昨天", now).is_err());
    }

    #[test]
    fn owner_request_returns_only_verified_zip_for_this_chat_and_time() {
        let (_guard, mut db, mut access) = fixture();
        access.export = true;
        let mut current = db.conversations(None).unwrap();
        current
            .iter_mut()
            .find(|c| c.id == "p")
            .unwrap()
            .display_name = "Example".into();
        db.replace_conversation_list(&access.account, &current)
            .unwrap();
        let today = (now_ms() + BEIJING).div_euclid(DAY) * DAY - BEIJING;
        for id in ["p", "g1"] {
            let target = db.conversation(&access.account, id).unwrap();
            let rows = [
                (today - DAY - 1, "before"),
                (today - DAY, "first"),
                (today - 1, "missing"),
                (today, "after"),
                (today + DAY, "future"),
            ]
            .into_iter()
            .enumerate()
            .map(|(i, (time, body))| Message {
                account_id: access.account.clone(),
                conversation_id: id.into(),
                id: format!("{id}-{body}"),
                sender_id: Some("test".into()),
                sender_name: None,
                timestamp_ms: Some(time),
                sequence: Some(i as i64),
                direction: Direction::Incoming,
                kind: if body == "missing" {
                    MessageKind::Image
                } else {
                    MessageKind::Text
                },
                text: Some(body.into()),
                media: vec![],
            })
            .collect();
            db.commit_page(
                &target,
                &ReadMode::History,
                None,
                &MessagePage {
                    messages: rows,
                    backfill_ids: vec![],
                    next_cursor: Some("end".into()),
                    has_more: false,
                    coverage: Default::default(),
                    diagnostics: vec![],
                },
                false,
            )
            .unwrap();
        }
        let Response::Prepared { name, bytes, path } = Cursor::default()
            .answer(&db, ASK, Some(&access), true)
            .unwrap()
            .unwrap()
        else {
            panic!("未返回聊天资料包")
        };
        assert!(name.ends_with("有缺项.zip"));
        let root = db.root.join("exports");
        assert_eq!(path.parent(), Some(root.canonicalize().unwrap().as_path()));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        // 独立打开实际交给回传端的 ZIP，检查两个时段端点和同一项目中的另一会话。
        let doc = delivered(&path);
        assert_eq!(doc["conversation_id"], "p");
        assert_eq!(doc["count"], 2);
        assert_eq!(doc["messages"][0]["id"], "p-first");
        assert_eq!(doc["messages"][1]["id"], "p-missing");
        assert_eq!(doc["missing_attachments"][0]["message_id"], "p-missing");
        let leaf = path.file_name().unwrap().to_str().unwrap();
        let stem = leaf.rsplit_once('-').unwrap().0;
        let mut result = Package {
            path: root.join(leaf),
            sha256: sha(&bytes),
            bytes: bytes.len() as u64,
            messages: 2,
            incomplete_entries: 1,
            missing_attachments: 1,
            has_gaps: true,
            has_instructions: false,
        };
        assert!(checked_zip(&root, "owner-0000000000000000", &result).is_err());
        result.path = db.root.join(leaf);
        assert!(checked_zip(&root, stem, &result).is_err());
        result.path = root.join(leaf);
        result.bytes = LIMIT + 1;
        assert_eq!(
            checked_zip(&root, stem, &result).unwrap_err().code,
            "E_PICKUP_SIZE"
        );
        result.bytes = bytes.len() as u64;
        result.sha256 = "0".repeat(64);
        assert!(checked_zip(&root, stem, &result).is_err());

        // 将起点改到昨天的最后一毫秒，旧授权失效。重新授权后，
        // 最近七天只能取到新起点及今天的消息，不能取未来记录。
        let since: String = db
            .conn
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1/1000.0, 'unixepoch')",
                [today - 1],
                |r| r.get(0),
            )
            .unwrap();
        let agenda = directory(&db).unwrap();
        for (file, key) in [
            ("agenda.json", "project_snapshots"),
            ("project-sources.json", "projects"),
        ] {
            let mut state = load_json(&agenda, file).unwrap();
            state[key][0]["since"] = json!(since);
            fs::write(agenda.join(file), state.to_string()).unwrap();
        }
        let ask = "导出星辰桥项目Example最近七天聊天";
        assert_eq!(
            answer(&db, &access, PROJECT, ask, true)
                .unwrap()
                .err()
                .unwrap()
                .code,
            "E_OWNER_AGENDA_SCOPE"
        );
        access.projects.get_mut(PROJECT).unwrap().since = since;
        let Response::Prepared {
            path: recent, name, ..
        } = Cursor::default()
            .answer(&db, ask, Some(&access), true)
            .unwrap()
            .unwrap()
        else {
            panic!("未返回裁剪后的资料包")
        };
        assert_ne!(recent, path);
        assert!(name.contains("仅项目时段") && name.contains("有缺项"));
        let clipped = delivered(&recent);
        assert_eq!(clipped["count"], 2);
        assert_eq!(clipped["messages"][0]["id"], "p-missing");
        assert_eq!(clipped["messages"][1]["id"], "p-after");
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}
