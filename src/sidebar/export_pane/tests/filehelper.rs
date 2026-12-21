//! Explicit, local acceptance of the five already archived December 12 samples.
//! The only write is the normal checked export. Never load a source or open a folder.
use super::*;
use crate::{
    domain::Message,
    sidebar::{archive::Archive, project_files},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fs, io::Read, path::Path};

const CHAT: &str = "filehelper";
const NAME: &str = "文件传输助手";
const START: &str = "2026-12-12 23:24:00";
const END: &str = "2026-12-12 23:38:00";
const DOCX: &str = "7b7fbdb0691f38e5066a700879fcaef563af80d9d09608c4bf6ae31d329c1c71";
const CASES: [(&str, &[usize]); 3] = [("AC", &[0, 2]), ("BD", &[1, 3]), ("E", &[4])];

fn enabled(control: HWND) -> bool {
    unsafe { IsWindowEnabled(control).as_bool() }
}

// Use the same picker, custom fields, preview worker and list as the visible pane.
// No Load/Confirm transition: missing archive rows must fail without refreshing them.
fn preview(pane: &mut Pane, host: HWND) -> Vec<Message> {
    pane.load_sessions();
    wait(pane, host);
    search(pane, NAME);
    let archive = Archive::open(&pane.data)
        .ok()
        .expect("无法只读打开现有归档");
    let matches: Vec<_> = pane
        .filtered
        .iter()
        .enumerate()
        .filter_map(|(row, &i)| {
            let s = &pane.sessions[i];
            if s.id != CHAT || s.display_name != NAME {
                return None;
            }
            let (raw, _) = archive
                .conversation(&s.account_id, CHAT)
                .ok()
                .expect("无法核对助手身份");
            (raw.identity_verified
                && raw.kind == ConversationKind::Other
                && raw.display_name == NAME)
                .then_some(row)
        })
        .collect();
    let [row] = matches.as_slice() else {
        panic!("未唯一匹配已核实的文件传输助手")
    };
    select(pane, *row);
    let session = pane
        .selected_unique_session()
        .cloned()
        .expect("选择的会话不唯一");
    assert!(
        session.archived && session.id == CHAT && session.display_name == NAME,
        "助手未归档或选择已变化"
    );
    preset(
        pane,
        Preset::OPTIONS
            .iter()
            .position(|(p, _)| *p == Preset::Custom)
            .expect("没有自定义时段"),
    );
    for (field, id, value) in [(pane.ui.since, SINCE, START), (pane.ui.before, BEFORE, END)] {
        assert!(
            control_visible(field) && enabled(field),
            "自定义输入框不可用"
        );
        set_text(field, value);
        pane.command(id, EN_CHANGE);
    }
    let range = TimeRange::Between {
        start: START.into(),
        end: END.into(),
    };
    assert!(
        pane.prepare_request().is_ok_and(|r| r.range == range
            && r.account_id == session.account_id
            && r.conversation_id == CHAT)
            && range.load_bounds().ok() == Some(1_797_089_040_000..1_797_089_880_000)
            && enabled(pane.ui.preview)
            && control_visible(pane.ui.preview),
        "预览会话或北京时间边界不符"
    );
    pane.command(PREVIEW, BN_CLICKED);
    wait(pane, host);
    assert!(
        pane.complete_view()
            && pane.preview.as_ref().is_some_and(|p| p.total == 5)
            && send(pane.ui.kind, CB_GETCURSEL, 0, 0).0 == 0
            && pane.shown == [0, 1, 2, 3, 4]
            && pane.loaded.is_none()
            && pane.pending_load.is_none()
            && pane.output.is_none()
            && text(pane.ui.context).contains(TIME_ZONE)
            && text(pane.ui.context).contains(&range.caption()),
        "预览未取得该时段五条完整记录，停止导出"
    );

    let kinds = ["普通文字", "普通文字", "普通文件", "合并转发", "合并转发"];
    let mut messages = Vec::new();
    for (i, minute) in [24i64, 25, 28, 32, 37].into_iter().enumerate() {
        let item = pane.message_at(i).expect("五条预览未完整显示");
        let m = archive
            .message(&session.account_id, CHAT, &item.id)
            .ok()
            .expect("预览消息无法在归档中核实");
        let ms = m.timestamp_ms.expect("样本缺少发送时间");
        let start = 1_797_089_040_000 + (minute - 24) * 60_000;
        assert!(
            m.id == item.id
                && m.account_id == session.account_id
                && m.conversation_id == CHAT
                && (start..start + 60_000).contains(&ms)
                && item.kind == kinds[i]
                && item.time == format!("2026-12-12 23:{minute}:{:02} +08:00", (ms - start) / 1000),
            "第 {} 条样本的身份、时间或类型不符",
            i + 1
        );
        messages.push(m);
    }
    assert!(
        messages.iter().map(|m| &m.id).collect::<HashSet<_>>().len() == 5
            && messages[0]
                .text
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty())
            && messages[0].text == messages[1].text
            && pane
                .message_at(2)
                .is_some_and(|m| m.text.to_ascii_lowercase().ends_with(".docx")),
        "未匹配五个不同编号、同文 A/B 或 Word C"
    );
    messages
}

fn choose(pane: &mut Pane, rows: &[usize]) {
    assert!(enabled(pane.ui.messages) && pane.complete_view());
    for row in 0..5 {
        let checked = rows.contains(&row);
        let old = send(pane.ui.messages, LB_GETSEL, row, 0).0;
        assert!(old >= 0);
        if (old != 0) != checked {
            assert!(
                send(
                    pane.ui.messages,
                    LB_SETSEL,
                    usize::from(checked),
                    row as isize
                )
                .0 >= 0
            );
            pane.command(MESSAGES, LBN_SELCHANGE);
            assert!(
                pane.output.is_none()
                    && text(pane.ui.output).is_empty()
                    && !control_visible(pane.ui.open),
                "改选后仍能打开旧目录"
            );
        }
    }
    assert!(
        enabled(pane.ui.export_selected)
            && control_visible(pane.ui.export_selected)
            && !enabled(pane.ui.export_range),
        "勾选导出按钮状态不正确"
    );
}

#[test]
fn synthetic_reselection_and_nested_identity() {
    let (host, mut pane) = fixture();
    deliver(&mut pane, Job::Sessions(vec![session("a", CHAT, NAME)]));
    select(&mut pane, 0);
    pane.request = Some(pane.prepare_request().unwrap());
    let samples = (0..5)
        .map(|i| {
            serde_json::from_value::<Message>(serde_json::json!({
                "account_id":"a", "conversation_id":CHAT, "id":format!("sample-{i}"),
                "timestamp_ms":1_797_089_040_000_i64 + i * 60_000_i64, "text":"同文",
                "direction":"outgoing", "kind":"text", "media":[]
            }))
            .unwrap()
        })
        .collect::<Vec<_>>();
    let preview = samples
        .iter()
        .map(|m| export_io::ExportMessage {
            id: m.id.clone(),
            ..messages().remove(0)
        })
        .collect();
    deliver(
        &mut pane,
        Job::Preview(export_io::ExportPreview {
            messages: preview,
            total: 5,
            truncated: false,
        }),
    );
    for (_, rows) in CASES {
        choose(&mut pane, rows);
        let ids = pane.export_request(true).unwrap().selected_ids.unwrap();
        assert!(ids.iter().eq(rows.iter().map(|&i| &samples[i].id)));
    }
    crate::sidebar::assert_hidden_host(host.0);
    let file = serde_json::json!({"nested_path":"/1/1", "forward_entry":"2.2"});
    let mut e = serde_json::json!({
        "kind":"forwarded", "media":[file],
        "forwarded":{"detail_status":"parsed","records":[
            {"kind":"text","nested_path":"/0","forward_entry":"1","text":"同文","source_time_seconds":"1797089100"},
            {"kind":"forwarded","nested_path":"/1","forward_entry":"2",
             "forwarded":{"detail_status":"parsed","records":[
                 {"kind":"text","nested_path":"/1/0","forward_entry":"2.1","text":"同文","source_time_seconds":"1797089040"},
                 {"kind":"file","nested_path":"/1/1","forward_entry":"2.2","attachment":file}
             ]}}
        ]}
    });
    assert!(verified_leaf(&e, 4, &samples).is_some());
    e["forwarded"]["records"][0]["source_time_seconds"] = "1797089040".into();
    assert!(verified_leaf(&e, 4, &samples).is_none());
    e["forwarded"]["records"][0]["source_time_seconds"] = "1797089100".into();
    e["forwarded"]["records"][1]["forwarded"]["records"][1]["nested_path"] = "/1".into();
    assert!(verified_leaf(&e, 4, &samples).is_none());
}

fn at_original_time(entry: &Value, original: &Message) -> bool {
    let Some(seconds) = original.timestamp_ms.map(|n| n / 1000) else {
        return false;
    };
    if let Some(source) = entry["source_time_seconds"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        return source.parse::<i64>().ok() == Some(seconds);
    }
    let minute = seconds.rem_euclid(3600) / 60;
    entry["source_time"]
        .as_str()
        .is_some_and(|time| time.contains(&format!("23:{minute:02}")))
}

// A and B are identical text. The forwarded text must also identify the right
// send time; position or a text hit by itself is not sufficient evidence.
fn verified_leaf<'a>(
    outer: &'a Value,
    index: usize,
    samples: &[Message],
) -> Option<(&'a Value, &'static str, &'static str)> {
    let media = outer["media"].as_array()?;
    let [file] = media.as_slice() else {
        return None;
    };
    if index == 2 {
        return (outer["kind"] == "file" && outer["file"]["name"] == file["name"])
            .then_some((file, "", ""));
    }
    if outer["kind"] != "forwarded" {
        return None;
    }
    let pair = |node: &'a Value| {
        let forward = &node["forwarded"];
        let [left, right] = forward["records"].as_array()?.as_slice() else {
            return None;
        };
        (forward["detail_status"] == "parsed").then_some((left, right))
    };
    let text_matches = |node: &Value, i: usize, path: &str, number: &str| {
        node["kind"] == "text"
            && node["nested_path"] == path
            && node["forward_entry"] == number
            && node["text"].as_str() == samples[i].text.as_deref()
            && at_original_time(node, &samples[i])
    };
    let (left, right) = pair(outer)?;
    let (a, c, path, number) = if index == 4 {
        if !text_matches(left, 1, "/0", "1")
            || right["kind"] != "forwarded"
            || right["nested_path"] != "/1"
            || right["forward_entry"] != "2"
        {
            return None;
        }
        let (a, c) = pair(right)?;
        if !text_matches(a, 0, "/1/0", "2.1") {
            return None;
        }
        (a, c, "/1/1", "2.2")
    } else {
        if index != 3 || !text_matches(left, 0, "/0", "1") {
            return None;
        }
        (left, right, "/1", "2")
    };
    (a["attachment"].is_null()
        && c["kind"] == "file"
        && c["nested_path"] == path
        && c["forward_entry"] == number
        && &c["attachment"] == file)
        .then_some((file, path, number))
}

fn verify(data: &Path, result: &export_io::ExportResult, rows: &[usize], samples: &[Message]) {
    let [manifest, mut md] = result.verify(data).ok().expect("导出目录、清单或正文变化");
    let doc: Value = serde_json::from_reader(manifest)
        .ok()
        .expect("导出清单无效");
    let mut markdown = String::new();
    assert!(
        md.read_to_string(&mut markdown).is_ok()
            && doc["markdown_sha256"] == format!("{:x}", Sha256::digest(markdown.as_bytes()))
            && markdown.contains(
                "开始（含）2026-12-12 23:24:00 +08:00，结束（不含）2026-12-12 23:38:00 +08:00"
            ),
        "导出正文与清单或含首不含尾的时间不符"
    );
    let selected = doc["selected_message_ids"].as_array().expect("无勾选编号");
    let messages = doc["messages"].as_array().expect("无导出记录");
    assert!(
        result.checked
            && result.chat == CHAT
            && result.account == samples[0].account_id
            && result.count == rows.len()
            && doc["account_id"] == result.account
            && doc["conversation_id"] == CHAT
            && doc["selection_mode"] == "message_ids"
            && doc["since"] == "2026-12-12T23:24:00.0000000+08:00"
            && doc["before"] == "2026-12-12T23:38:00.0000000+08:00"
            && selected.len() == rows.len()
            && messages.len() == rows.len()
            && doc["count"] == rows.len()
            && doc["missing_attachments"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && doc["incomplete_entries"] == 0,
        "导出的会话、时段、选择方式或完整性不符"
    );
    for (&i, entry) in rows.iter().zip(messages) {
        let m = &samples[i];
        assert!(
            selected.iter().any(|id| id == &m.id)
                && entry["id"] == m.id
                && entry["timestamp_ms"].as_i64() == m.timestamp_ms
                && entry["sender_id"].as_str() == m.sender_id.as_deref()
                && entry["direction"] == serde_json::json!(m.direction)
                && markdown.contains(&format!("| 消息 {}", m.id)),
            "实际导出的消息身份、时间、发送人或顺序与预览不符"
        );
        if i < 2 {
            assert!(
                entry["kind"] == "text"
                    && entry["text"].as_str() == m.text.as_deref()
                    && entry["media"].as_array().is_some_and(Vec::is_empty),
                "同文消息发生替换"
            );
        }
    }
    let (file, path, number) =
        verified_leaf(messages.last().unwrap(), *rows.last().unwrap(), samples)
            .expect("C、D 或 E 的原话、原时间、转发层级或文件位置不符");
    assert!(
        file["message_id"] == messages.last().unwrap()["id"]
            && file["nested_path"] == path
            && file["forward_entry"] == number
            && file["kind"] == "file"
            && file["quality"] == "original"
            && file["size_bytes"] == 831
            && file["sha256"] == DOCX
            && ["attachments", "files"].iter().all(|key| doc[*key]
                .as_array()
                .is_some_and(|all| all.as_slice() == [file.clone()])),
        "文件与对应气泡、转发位置或原件清单不一致"
    );
    let relative = file["path"].as_str().expect("没有实际文件");
    assert!(
        relative
            .strip_prefix("附件/")
            .is_some_and(|leaf| !leaf.contains(['/', '\\', ':']) && leaf.ends_with(".docx"))
            && markdown.contains(&format!("]({relative})"))
            && (path.is_empty() || markdown.contains(&format!("条目 {path}"))),
        "导出正文没有指向同一份 Word 文件"
    );
    let copy = result.directory.join(relative);
    assert!(
        copy.canonicalize().is_ok_and(|file| result
            .directory
            .canonicalize()
            .is_ok_and(|root| file.starts_with(root)))
            && fs::metadata(&copy).is_ok_and(|m| m.len() == 831)
            && export_io::read_document(&copy).is_ok_and(|(_, digest)| digest == DOCX),
        "DOCX 字节或 SHA-256 与原件不符"
    );
}

#[test]
#[ignore = "requires WECHAT_SIDEBAR_FILEHELPER_TEST=AC-BD-E-20261212; reads real archive and publishes three checked exports"]
fn archived_checked_exports() {
    assert!(
        std::env::var("WECHAT_SIDEBAR_FILEHELPER_TEST").as_deref() == Ok("AC-BD-E-20261212"),
        "未明确选择这次文件传输助手归档验收"
    );
    let root = project_files();
    assert!(
        root.join("target/x86_64-pc-windows-msvc/release/wechat-cli.exe")
            .is_file()
            && root.join("scripts/export-chat.ps1").is_file()
    );
    let (host, mut pane) = fixture();
    pane.data = root.join("data");
    let samples = preview(&mut pane, host.0);
    let exports = pane.data.join("exports");
    let mut seen = HashSet::new();
    if exports.exists() {
        for entry in fs::read_dir(&exports).ok().expect("无法核对历史目录") {
            seen.insert(entry.ok().expect("无法核对目录名").path());
        }
    }
    let mut results = vec![];
    for (label, rows) in CASES {
        choose(&mut pane, rows);
        let ids = pane.selected_ids().ok().expect("勾选状态无效");
        assert!(
            ids.iter().eq(rows.iter().map(|&i| &samples[i].id)),
            "勾选编号或次序有误"
        );
        super::super::super::super::assert_hidden_host(host.0);
        pane.command(EXPORT_SELECTED, BN_CLICKED);
        assert!(pane.job.is_some() && !enabled(pane.ui.export_selected));
        wait(&mut pane, host.0);
        let result = pane.output.clone().expect("勾选导出没有返回目录");
        assert!(
            result.directory.parent() == Some(exports.as_path())
                && seen.insert(result.directory.clone())
                && text(pane.ui.output).contains(&result.directory.to_string_lossy()[..]),
            "显示的是旧目录或其他目录"
        );
        verify(&pane.data, &result, rows, &samples);
        let name = result
            .directory
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        assert!(
            name.len() == 29
                && name.strip_prefix("chat-").is_some_and(|suffix| suffix
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() || b == b'-')),
            "导出目录不是本次自动生成的目录"
        );
        println!("{label} 导出已核对，含 831 字节原始 DOCX，位于 data/exports/{name}。");
        results.push(result);
    }
    for ((_, rows), result) in CASES.iter().zip(&results) {
        verify(&pane.data, result, rows, &samples);
    }
    super::super::super::super::assert_hidden_host(host.0);
}
