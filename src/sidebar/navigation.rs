use super::{CREATE_NO_WINDOW, origin, project, wide};
use serde::Deserialize;
use std::{
    io::{Read, Write},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, POINT},
        UI::WindowsAndMessaging::*,
    },
    core::PCWSTR,
};

pub(super) enum Outcome {
    // The sidebar also handles this outcome, but the UIA helper has no
    // supported readback of WeChat's own message identity and highlight.
    #[expect(
        dead_code,
        reason = "no verified native landing producer in this client"
    )]
    Located(String),
    Archive(String),
    Fallback(String),
}

#[derive(Clone, Copy)]
pub(super) enum Choice {
    Recent,
    One(usize),
}

/// Preserve the same source numbers in the menu and the archive.
pub(super) fn choose(owner: HWND, labels: &[String]) -> Result<Option<Choice>, String> {
    if labels.len() <= 1 {
        return Ok((!labels.is_empty()).then_some(Choice::One(0)));
    }
    unsafe {
        let menu = CreatePopupMenu().map_err(|_| "无法打开来源选择菜单")?;
        let result = (|| {
            AppendMenuW(
                menu,
                MF_STRING,
                1,
                windows::core::w!("最近可核对的原话（仅有快照时查看全部）"),
            )
            .map_err(|_| "无法显示最近来源")?;
            SetMenuDefaultItem(menu, 1, 0).map_err(|_| "无法标记最近来源")?;
            for (index, label) in labels.iter().enumerate() {
                let caption = wide(&format!(
                    "来源 {} · {}",
                    index + 1,
                    label
                        .replace(['\0', '\t', '\n', '\r'], " ")
                        .replace('&', "&&")
                ));
                AppendMenuW(menu, MF_STRING, index + 2, PCWSTR(caption.as_ptr()))
                    .map_err(|_| "无法显示来源选项")?;
            }
            let mut point = POINT::default();
            GetCursorPos(&mut point).map_err(|_| "无法显示来源选择菜单")?;
            let picked = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                Some(0),
                owner,
                None,
            )
            .0;
            Ok(match picked {
                1 => Some(Choice::Recent),
                n if n >= 2 && (n as usize - 2) < labels.len() => Some(Choice::One(n as usize - 2)),
                _ => None,
            })
        })();
        let _ = DestroyMenu(menu);
        result
    }
}

pub(super) fn start(
    request: origin::DocumentRequest,
    selected: Option<Choice>,
    target: Option<(usize, u32)>,
) -> Result<Receiver<Outcome>, String> {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("wechat-origin".into())
        .spawn(move || {
            let outcome = prepare(&project().join("data"), request, selected, target);
            let _ = tx.send(outcome);
        })
        .map_err(|_| "无法启动来源查询".to_owned())?;
    Ok(rx)
}

pub(super) fn prepare(
    root: &std::path::Path,
    request: origin::DocumentRequest,
    choice: Option<Choice>,
    target: Option<(usize, u32)>,
) -> Outcome {
    let (document, files) = match choice {
        // The latest requirement never comes from a file name. Do not
        // inspect a submission attachment when that source wasn't selected.
        Some(Choice::Recent) => (origin::load(root, request), Vec::new()),
        Some(Choice::One(index)) => origin::review_files(root, request, Some(index)),
        None => origin::review_files(root, request, None),
    };
    let outcome = resolve(document, choice, target);
    if let Outcome::Archive(content) | Outcome::Fallback(content) = &outcome {
        super::origin_window::bind_files(content, files);
    }
    outcome
}

pub(super) fn resolve(
    document: origin::Document,
    choice: Option<Choice>,
    target: Option<(usize, u32)>,
) -> Outcome {
    let Some(choice) = choice else {
        return Outcome::Archive(document.text);
    };
    if matches!(choice, Choice::Recent)
        && !document.sources.is_empty()
        && document.sources.iter().all(|source| source.snapshot)
    {
        return Outcome::Archive(document.text);
    }
    let index = match choice {
        Choice::One(index) => index,
        Choice::Recent => match document.latest() {
            Ok(index) => index,
            Err(reason) => return observation_outcome(Err(reason.into()), &document.text),
        },
    };
    let Some(source) = document.sources.get(index) else {
        return observation_outcome(
            Err("所选日程来源已不存在，未改用其他来源。".into()),
            &document.text,
        );
    };
    if source.snapshot {
        return Outcome::Archive(source.text.clone());
    }
    let observation = match (target, source.navigation_payload()) {
        (_, None) => Err(source
            .problem
            .clone()
            .unwrap_or_else(|| "此来源缺少可核对的微信记录。".into())),
        // The public helper cannot verify a native file bubble. The file
        // descriptor is for archive review only, never send it to the helper.
        (_, Some(payload)) if payload["message_kind"] == "file" => {
            Err("微信未提供可核实的文件气泡标识和高亮，请按下方会话、时间和附件信息复查。".into())
        }
        (None, _) => Err("未找到侧栏所属的微信主窗口。".to_owned()),
        (Some((hwnd, pid)), Some(payload)) => run(hwnd, pid, payload),
    };
    let mut text = String::new();
    match choice {
        Choice::Recent => {
            text.push_str("按原始发言时间核对，提议和待确认通知排在其他原话之后。\n");
            if index > 0 {
                text.push_str(
                    "有较新或并列的来源未作为依据，请逐条核对，不能据此认定旧要求仍有效。\n",
                );
                for other in document.sources.iter().take(index) {
                    let reason = if other.submission && other.navigation_payload().is_some() {
                        "本人表示已交，仅说明提交情况，不能代替交付要求。"
                    } else if other.file_metadata().is_some() {
                        "可核对文件消息，文件名不能代替交付要求。"
                    } else if other.navigation_payload().is_none() {
                        other.problem.as_deref().unwrap_or("身份未能核实")
                    } else {
                        "另有提议或待核对内容"
                    };
                    text.push_str(&format!("来源 {} · {reason}\n", other.source_number));
                }
            }
        }
        Choice::One(_) if document.sources.len() > 1 => {
            if let Ok(recent) = document.latest()
                && recent != index
            {
                text.push_str(&format!(
                    "仅查看所选来源。另可核对来源 {}，请在来源菜单中选择。\n",
                    recent + 1
                ));
            }
        }
        _ => {}
    }
    text.push_str(&source.text);
    observation_outcome(observation, &text)
}

#[derive(Deserialize)]
struct Reply {
    status: String,
    detail: String,
}

fn observation_outcome(observation: Result<Reply, String>, text: &str) -> Outcome {
    let reason = match observation {
        // Never present a helper's free-form string as a landing receipt.
        Ok(reply) if reply.detail.trim().is_empty() => "微信未提供可核对的定位结果。".to_owned(),
        Ok(reply) => match reply.status.as_str() {
            "search_only" => "仅发现聊天记录或搜索窗口，未确认目标会话和气泡落点。",
            "chat_only" => "会话标识相符，未核实发送人、日期时间和完整消息。",
            "highlight_unverified" => "仅看到候选消息，无法核实气泡标识、微信高亮或转发内层条目。",
            "account_unverified" => "未从微信公开控件核实当前账号，未切换聊天。",
            "conversation_unverified" => "未取得与来源一致的会话标识，未按名称切换聊天。",
            "target_changed" => "微信进程、账号或窗口已变化，请重新打开来源。",
            "message_ambiguous" | "landing_ambiguous" => {
                "存在多个候选或时间信息不足，无法确认指定消息。"
            }
            "source_unverified" | "invalid_request" => {
                "来源身份、发送人、时间或转发路径信息不完整。"
            }
            "target_unavailable"
            | "uia_error"
            | "preparation_failed"
            | "timeout"
            | "inspection_incomplete" => "微信窗口或公开控件检查未能完成，未确认消息落点。",
            "results_unavailable" | "uia_unavailable" | "unsupported_source" => {
                "微信未公开可核实的消息行与定位动作。请按下方原话和时间查找。"
            }
            _ => "当前结果无法证明目标气泡身份或微信高亮。",
        }
        .to_owned(),
        Err(reason) => reason,
    };
    Outcome::Fallback(format!("微信定位未确认\n{reason}\n\n本机归档\n{text}"))
}

// Only the already-visible outer row is compared in the helper. Keep
// neighboring messages, search hints and the inner text in the sidebar.
fn observation_request(hwnd: usize, pid: u32, payload: &serde_json::Value) -> serde_json::Value {
    let mut source = serde_json::Map::new();
    for key in [
        "schema_version",
        "archive_verified",
        "client_verified",
        "account_id",
        "conversation_id",
        "conversation_name",
        "conversation_name_match_count",
        "sender_name",
        "message_id",
        "message_kind",
        "timestamp_ms",
        "text",
        "archive_match_count",
        "archive_second_count",
        "archive_match_count_complete",
        "nested_path",
    ] {
        source.insert(key.into(), payload[key].clone());
    }
    let has_inner = payload["inner_text"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty());
    source.insert("has_inner_text".into(), has_inner.into());
    serde_json::json!({"main_hwnd": hwnd, "main_pid": pid, "source": source})
}

fn run(hwnd: usize, pid: u32, payload: &serde_json::Value) -> Result<Reply, String> {
    let input = serde_json::to_vec(&observation_request(hwnd, pid, payload))
        .map_err(|_| "无法准备微信消息定位请求")?;
    let system = std::env::var_os("SystemRoot").ok_or("找不到 Windows PowerShell")?;
    let executable =
        std::path::Path::new(&system).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut child = Command::new(executable)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Sta",
            "-ExecutionPolicy",
            "RemoteSigned",
            "-File",
        ])
        .arg(project().join("scripts/locate-sidebar-origin.ps1"))
        .current_dir(project())
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "无法启动微信原生定位")?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    thread::scope(|workers| {
        let writer = workers.spawn(move || stdin.write_all(&input));
        let reader = workers.spawn(move || {
            let mut bytes = Vec::new();
            stdout.take(65_537).read_to_end(&mut bytes).map(|_| bytes)
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(_)) => return Err("微信定位进程提早结束，无法核对落点。".into()),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(60)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("微信定位未在时限内返回，落点未确认。".into());
                }
            }
        }
        writer
            .join()
            .ok()
            .and_then(Result::ok)
            .ok_or("微信定位请求传递失败")?;
        let bytes = reader
            .join()
            .ok()
            .and_then(Result::ok)
            .ok_or("无法读取微信定位结果")?;
        serde_json::from_slice(&bytes).map_err(|_| "微信定位返回了无法识别的结果".into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_receives_the_outer_row_but_no_private_search_context() {
        let payload = serde_json::json!({
            "message_id":"outer", "text":"卡片标题", "client_verified":false,
            "nested_path":"/1/0", "inner_text":"私密原话",
            "anchor":{"text":"私密邻居"}, "context_before":["私密前文"],
            "context_after":["私密后文"], "query":{"text":"私密短句"}
        });
        let request = observation_request(0, 0, &payload);
        assert_eq!(request["source"]["message_id"], "outer");
        assert_eq!(request["source"]["nested_path"], "/1/0");
        assert_eq!(request["source"]["has_inner_text"], true);
        assert_eq!(request["source"]["client_verified"], false);
        assert!(!request.to_string().contains("私密"));
    }

    #[test]
    fn only_an_observation_is_available_even_if_a_legacy_helper_claims_success() {
        for (status, detail) in [
            ("verified", "旧版声称成功"),
            ("located", "已定位到指定消息"),
            ("unknown", "已定位到指定消息"),
            ("search_only", "已定位到指定消息"),
            ("chat_only", "已定位到指定消息"),
            ("highlight_unverified", "看到了候选消息"),
            ("near_source", "邻近消息可见"),
            ("target_changed", "客户端已重启"),
            ("interaction_unavailable", "切换应用"),
        ] {
            let reply = Reply {
                status: status.into(),
                detail: detail.into(),
            };
            let Outcome::Fallback(text) = observation_outcome(Ok(reply), "所选来源") else {
                panic!("UIA observation reported a native landing");
            };
            assert!(text.starts_with("微信定位未确认"));
            assert!(!text.contains("旧版声称成功") && !text.contains("已定位到指定消息"));
            assert!(text.ends_with("本机归档\n所选来源"));
        }
    }
}
