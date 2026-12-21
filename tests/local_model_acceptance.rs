//! Opt-in PLAN 06 exercise. The model is real. Only the incoming feed and final
//! WeChat transport are synthetic. The loopback tests use a supplied endpoint.
//! The Windows bundled test starts the installed model via the production CLI.
//! After loading scripts/env.ps1, use the following libtest filters:
//! - bundled:: --include-ignored --test-threads=1 --nocapture (installed model)
//! - --ignored --skip bundled:: --test-threads=1 --nocapture (supplied endpoint)
use image::{ImageFormat, Rgb, RgbImage};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Cursor,
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use wechat_cli::{
    adapter::WeChatAdapter,
    core::{
        actor::AdapterClient,
        config::{ConversationConfig, DatabaseSettings, ModelConfig, ReplyConfig, SourceConfig},
        runtime,
        store::{Job, Store},
    },
    domain::*,
};

const ACCOUNT: &str = "acceptance-only";
const GROUP: &str = "synthetic@chatroom";
const ORIGINAL: &str = "筹备会原定3月12日，请每人带一把折叠伞。下一张图是会场编号。";
const CHANGE: &str = "正式更正，筹备会改到3月19日，原日期作废。携带物品不变，会场仍按引用的旧图。";
const QUESTION: &str = "筹备会最后是谁改的日期？请只说改期人姓名、最终日期（阿拉伯数字，写成M月D日）、最初要求携带的物品和所引用旧图上的会场编号（连续四位数字），不列旧日期和其他人的姓名。";
const FILLERS: i64 = 56;

fn model() -> ModelConfig {
    let endpoint = env::var("WECHAT_ACCEPTANCE_ENDPOINT").expect("explicit loopback endpoint required");
    let port = endpoint
        .strip_prefix("http://127.0.0.1:")
        .and_then(|s| s.strip_suffix("/v1/chat/completions"))
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|p| *p != 0)
        .expect("only http://127.0.0.1:<port>/v1/chat/completions is allowed");
    assert!(endpoint == format!("http://127.0.0.1:{port}/v1/chat/completions"));
    // Both paths require a bearer token. Supply Cargo's public package name only.
    assert!(env::var("CARGO_PKG_NAME").as_deref() == Ok(env!("CARGO_PKG_NAME")));
    let config = ModelConfig {
        endpoint,
        model: env::var("WECHAT_ACCEPTANCE_MODEL").expect("explicit local vision model required"),
        api_key_env: "CARGO_PKG_NAME".into(),
        system_prompt: String::new(),
        vision: true,
        context_messages: 0,
        max_reply_chars: 300,
        timeout_seconds: 120,
    };
    config.validate().unwrap();
    config
}

fn group() -> Conversation {
    Conversation {
        account_id: ACCOUNT.into(),
        id: GROUP.into(),
        display_name: "合成筹备群".into(),
        identity_verified: true,
        kind: ConversationKind::Group,
    }
}

fn message(seq: i64, id: &str, speaker: &str, text: &str) -> Message {
    Message {
        account_id: ACCOUNT.into(),
        conversation_id: GROUP.into(),
        id: id.into(),
        sender_id: Some(format!("member-{speaker}")),
        sender_name: Some(speaker.into()),
        sequence: Some(seq),
        timestamp_ms: Some(1_770_000_000_000 + seq * 1000),
        direction: Direction::Incoming,
        kind: MessageKind::Text,
        text: Some(text.into()),
        media: vec![],
    }
}

fn history() -> Vec<Message> {
    let mut photo = message(2, "db:photo", "李晨", "");
    photo.kind = MessageKind::Image;
    photo.text = None;
    photo.media.push(MediaRef {
        id: "poster".into(),
        locator: "synthetic-poster".into(),
        mime_type: Some("image/png".into()),
        quality: MediaQuality::Original,
        unavailable_reason: None,
    });
    let mut messages = vec![message(1, "original", "陈琳", ORIGINAL), photo];
    for n in 1..=FILLERS {
        let (name, text) = if n % 2 == 0 {
            ("陈琳", "校对完毕")
        } else {
            ("李晨", "已归档")
        };
        messages.push(message(
            n + 2,
            &format!("note-{n}"),
            name,
            &format!("通讯稿第{n}篇{text}。"),
        ));
    }
    let mut change = message(
        FILLERS + 3,
        "change",
        "林乔",
        &format!(
            "<msg><appmsg><type>57</type><title>{CHANGE}</title><refermsg><type>3</type>\
         <displayname>李晨</displayname><svrid>126</svrid><createtime>1770000002</createtime>\
         <referdesc>会场编号</referdesc></refermsg></appmsg></msg>"
        ),
    );
    change.kind = MessageKind::Other;
    messages.push(change);
    messages
}

fn page(messages: Vec<Message>, cursor: &str) -> MessagePage {
    MessagePage {
        messages,
        backfill_ids: vec![],
        next_cursor: Some(cursor.into()),
        has_more: false,
        coverage: Coverage {
            reached_start: true,
            reached_end: true,
            ..Coverage::default()
        },
        diagnostics: vec![],
    }
}

// One fresh number per process, shared by both positive tests. No fonts, text
// chunks, image title, OCR hints or data-dependent message IDs are provided.
struct Poster {
    number: String,
    bytes: Vec<u8>,
    sha: String,
}

fn digits(number: &str) -> impl Iterator<Item = (u32, usize)> {
    number
        .bytes()
        .enumerate()
        .map(|(pos, n)| (pos as u32, (n - b'2') as usize))
}

fn clear_image(number: &str) -> RgbImage {
    // Render unbroken strokes rather than 5x7 pixel islands. These are
    // x,y points of the digits 2..9, scaled and antialiased in memory.
    #[rustfmt::skip]
        const GLYPHS: [&[u8]; 8] = [
            &[2,16, 5,8, 11,3, 19,0, 29,0, 37,3, 43,9, 45,16, 44,24, 40,31, 2,71, 46,71],
            &[2,12, 8,4, 17,0, 30,0, 39,4, 44,11, 44,21, 41,27, 33,33, 21,34, 33,34, 41,38, 46,46, 46,56, 42,64, 34,70, 24,72, 14,71, 6,67, 0,59],
            &[36,72, 36,0, 0,49, 48,49],
            &[44,1, 9,1, 5,33, 14,28, 26,26, 35,28, 43,34, 47,43, 47,54, 43,63, 35,70, 23,72, 13,71, 5,66, 1,60],
            &[42,9, 36,3, 27,0, 19,1, 11,6, 5,15, 2,26, 1,42, 3,55, 8,65, 16,71, 25,72, 35,70, 43,63, 46,53, 45,43, 40,34, 32,29, 22,28, 13,30, 6,36, 2,44],
            &[0,1, 46,1, 29,29, 20,49, 14,72],
            &[23,34, 13,32, 5,25, 4,16, 7,7, 14,2, 23,0, 33,2, 40,7, 43,16, 42,24, 35,31, 23,34, 11,37, 3,44, 1,53, 4,63, 12,70, 23,72, 35,70, 43,64, 46,55, 45,46, 38,38, 23,34],
            &[5,63, 11,69, 20,72, 28,71, 36,66, 42,57, 45,46, 46,30, 44,17, 39,7, 31,1, 22,0, 12,2, 4,9, 1,19, 2,29, 7,38, 15,43, 25,44, 34,42, 41,36, 45,28],
        ];
    let mut canvas = RgbImage::from_pixel(600, 240, Rgb([255, 255, 255]));
    for (pos, digit) in digits(number) {
        for segment in GLYPHS[digit].windows(4).step_by(2) {
            let [x, y, x1, y1] = <[u8; 4]>::try_from(segment).unwrap().map(f32::from);
            let (dx, dy) = (x1 - x, y1 - y);
            for py in 0..92 {
                for px in 0..68 {
                    let (a, b) = (px as f32 - x - 10., py as f32 - y - 10.);
                    let t = ((a * dx + b * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
                    if (a - t * dx).powi(2) + (b - t * dy).powi(2) <= 20.25 {
                        for i in 0..2 {
                            for j in 0..2 {
                                canvas.put_pixel(
                                    22 + 140 * pos + 2 * px + i,
                                    28 + 2 * py + j,
                                    Rgb([0, 0, 0]),
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    image::imageops::blur(&canvas, 0.9)
}

// Retain the original 5x7 rendering so the observed OCR errors stay reproducible.
fn pixelated_image(number: &str) -> RgbImage {
    const GLYPHS: [[u8; 7]; 8] = [
        [14, 17, 1, 2, 4, 8, 31],
        [30, 1, 1, 14, 1, 1, 30],
        [2, 6, 10, 18, 31, 2, 2],
        [31, 16, 16, 30, 1, 1, 30],
        [14, 16, 16, 30, 17, 17, 14],
        [31, 1, 2, 4, 8, 8, 8],
        [14, 17, 17, 14, 17, 17, 14],
        [14, 17, 17, 15, 1, 1, 14],
    ];
    let mut canvas = RgbImage::from_pixel(600, 240, Rgb([255, 255, 255]));
    for (pos, digit) in digits(number) {
        for (row, mask) in GLYPHS[digit].iter().enumerate() {
            for col in 0..5 {
                if mask & (16 >> col) != 0 {
                    let x0 = 40 + 140 * pos + 20 * col;
                    let y0 = 50 + 20 * row as u32;
                    for y in y0..y0 + 20 {
                        for x in x0..x0 + 20 {
                            canvas.put_pixel(x, y, Rgb([0, 0, 0]));
                        }
                    }
                }
            }
        }
    }

    canvas
}

fn encode_poster(number: &str, canvas: RgbImage) -> Poster {
    assert!(
        !serde_json::to_string(&(history(), QUESTION))
            .unwrap()
            .contains(number)
    );
    let mut png = Cursor::new(Vec::new());
    canvas.write_to(&mut png, ImageFormat::Png).unwrap();
    let bytes = png.into_inner();
    let sha = format!("{:x}", Sha256::digest(&bytes));
    Poster {
        number: number.to_owned(),
        bytes,
        sha,
    }
}

fn poster() -> &'static Poster {
    static IMAGE: OnceLock<Poster> = OnceLock::new();
    IMAGE.get_or_init(|| {
        loop {
            let mut choices = (b'2'..=b'9').collect::<Vec<_>>();
            let number: String = (0..4)
                .map(|_| char::from(choices.swap_remove(getrandom::u64().unwrap() as usize % choices.len())))
                .collect();
            let image = encode_poster(&number, clear_image(&number));
            if !image.sha.contains(&number) {
                break image; // The archive names the file with this digest.
            }
        }
    })
}

struct Fixture(PathBuf);
impl Fixture {
    fn new(auto_reply: bool, photo_data: Option<&Poster>) -> Self {
        Self::with_model(photo_data, Some((model(), auto_reply)))
    }

    fn with_model(photo_data: Option<&Poster>, setup: Option<(ModelConfig, bool)>) -> Self {
        // Only this freshly created child of the project's .tmp directory
        // can be opened or cleaned up. None leaves even the first grant to CLI.
        let root = fs::canonicalize(env!("CARGO_MANIFEST_DIR")).unwrap();
        let base = fs::canonicalize(root.join(".tmp")).unwrap();
        assert_eq!(base, root.join(".tmp"));
        let path = base.join(format!("local-model-{:016x}", getrandom::u64().unwrap()));
        fs::create_dir(&path).unwrap();
        let temp = Self(path);
        let mut db = Store::open(&temp.0).unwrap();
        temp.bind_quote(&db);
        db.save_conversations(&[group()]).unwrap();
        if let Some((model, auto_reply)) = setup {
            let mut cfg = ConversationConfig::new(group());
            cfg.reply = ReplyConfig::FullModel(model);
            cfg.auto_reply = auto_reply;
            db.save_config(&cfg).unwrap();
        }
        let messages = history();
        let photo = messages[1].clone();
        db.commit_page(
            &group(),
            &ReadMode::History,
            None,
            &page(messages, "history"),
            false,
        )
        .unwrap();
        if let Some(image) = photo_data {
            assert!(!image.sha.contains(&image.number));
            let path = db
                .save_media(
                    &group(),
                    &photo.id,
                    &photo.media[0],
                    &MediaData {
                        bytes: image.bytes.clone(),
                        mime_type: "image/png".into(),
                        quality: MediaQuality::Original,
                        container: None,
                    },
                )
                .unwrap();
            assert_eq!(path.file_name().unwrap().to_str().unwrap(), image.sha);
        }
        assert!(db.jobs(2).unwrap().is_empty());
        temp
    }

    fn bind_quote(&self, db: &Store) {
        // Same synthetic source index shape as core_reply_deadline. A quoted
        // server ID must resolve to an old image in this group, never a path.
        let storage = self.0.join("storage");
        let cache = self.0.join("cache");
        fs::create_dir(&cache).unwrap();
        db.save_source_config(&SourceConfig::Database(DatabaseSettings {
            expected_account_id: ACCOUNT.into(),
            cache_root: cache.clone(),
            db_storage_root: storage.clone(),
            key_env: "SYNTHETIC_ONLY".into(),
            key_file: None,
            image_decoder: None,
            max_file_bytes: 1024 * 1024,
        }))
        .unwrap();
        let index = rusqlite::Connection::open(cache.join("source-index.sqlite")).unwrap();
        index
            .execute_batch(
                "
            CREATE TABLE binding(id TEXT);
            CREATE TABLE servers(talker TEXT,server TEXT,mid TEXT);
            CREATE TABLE records(talker TEXT,mid TEXT,alias TEXT,current_server TEXT);
            CREATE TABLE aliases(alias TEXT,mid TEXT);
            CREATE TABLE alias_servers(alias TEXT,server TEXT);
            INSERT INTO aliases VALUES('poster','db:photo');
            INSERT INTO alias_servers VALUES('poster','126');
        ",
            )
            .unwrap();
        let binding = format!(
            "{:x}",
            Sha256::digest(format!("{ACCOUNT}\0{}", storage.display()))
        );
        index
            .execute("INSERT INTO binding VALUES(?1)", [binding])
            .unwrap();
        index
            .execute("INSERT INTO servers VALUES(?1,'126','db:photo')", [GROUP])
            .unwrap();
        index
            .execute(
                "INSERT INTO records VALUES(?1,'db:photo','poster','126')",
                [GROUP],
            )
            .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if fs::canonicalize(&self.0).as_ref().ok() == Some(&self.0) {
            for _ in 0..30 {
                if fs::remove_dir_all(&self.0).is_ok() {
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        if !thread::panicking() {
            panic!("failed to clean up synthetic fixture {:?}", self.0);
        }
    }
}

fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn check_answer(text: &str, expected_number: Option<&str>) {
    // Inspect the generated answer itself. Matching any field of the report
    // would trivially pass by finding the user's question or archived quotes.
    let compact = compact(text);
    assert!(
        compact.contains("林乔") && !["陈琳", "李晨", "王哲"].iter().any(|name| compact.contains(name)),
        "应仅将改期归给林乔"
    );
    assert!(
        compact.contains("3月19日") && !compact.contains("3月12"),
        "应保留最新日期且不再报旧日期"
    );
    assert!(compact.contains("折叠伞"), "未保留最初的携带要求");
    let numbers: Vec<_> = compact
        .split(|ch: char| !ch.is_ascii_digit())
        .filter(|s| s.len() >= 4)
        .collect();
    assert!(
        numbers == expected_number.as_slice(),
        "会场编号未与仅存在旧图像素中的数字唯一吻合，合成图 {:?}，识别到 {:?}",
        expected_number,
        numbers
    );
}

#[test]
#[ignore = "requires WECHAT_ACCEPTANCE_ENDPOINT and WECHAT_ACCEPTANCE_MODEL"]
fn cli_summary_cites_early_agreement_corrected_date_and_original_pixels() {
    check_summary(poster(), false);
}

#[cfg(windows)]
#[test]
#[ignore = "requires pwsh, WECHAT_ACCEPTANCE_ENDPOINT and WECHAT_ACCEPTANCE_MODEL"]
fn cli_summary_uses_only_the_exported_messages_and_rejects_a_changed_copy() {
    // A short selected history previously lost the speaker even though the
    // full history produced the right attribution with these same pixels.
    check_export(&encode_poster("7695", clear_image("7695")));
    check_export(poster());
}

#[cfg(windows)]
fn check_export(image: &Poster) {
    let tmp = Fixture::new(false, Some(image));
    // The official exporter resolves the CLI relative to its own location.
    // Bind it to this build in the disposable fixture, not the running release.
    let scripts = tmp.0.join("scripts");
    let bin = tmp.0.join("target/x86_64-pc-windows-msvc/release");
    fs::create_dir(&scripts).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::hard_link(env!("CARGO_BIN_EXE_wechat-cli"), bin.join("wechat-cli.exe")).unwrap();
    for file in [
        "export-chat.ps1",
        "export-chat-attachments.ps1",
        "export-chat-local.cs",
    ] {
        fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("scripts")
                .join(file),
            scripts.join(file),
        )
        .unwrap();
    }
    let selection = json!({"account_id":ACCOUNT,"conversation_id":GROUP,
        "message_ids":["original","db:photo","change"]});
    fs::write(tmp.0.join("selection.json"), selection.to_string()).unwrap();
    let export = Command::new("pwsh")
        .current_dir(&tmp.0)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-File",
            "scripts/export-chat.ps1",
            "-DataDirectory",
            ".",
            "-Account",
            ACCOUNT,
            "-ConversationId",
            GROUP,
            "-MessageIdsFile",
            "selection.json",
            "-OutputName",
            "chosen",
        ])
        .output()
        .unwrap();
    assert!(
        export.status.success(),
        "合成消息导出失败 {}",
        String::from_utf8_lossy(&export.stderr)
    );
    let receipt: Value = serde_json::from_slice(&export.stdout).unwrap();
    assert_eq!(receipt["messages"], 3);
    assert_eq!(receipt["images"], 1);
    let dir = tmp.0.join("exports/chosen");
    let raw = fs::read(dir.join("messages.json")).unwrap();
    let sha = format!("{:x}", Sha256::digest(&raw));
    let manifest: Value = serde_json::from_slice(&raw).unwrap();
    // selected_message_ids is a set. The actual records remain chronological.
    assert_eq!(
        manifest["selected_message_ids"],
        json!(["change", "db:photo", "original"])
    );
    let ids: Vec<_> = manifest["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| &m["id"])
        .collect();
    assert_eq!(json!(ids), selection["message_ids"]);
    let bound = || {
        let mut cmd = summary_command(&tmp);
        cmd.arg("--export-directory")
            .arg(&dir)
            .arg("--export-sha256")
            .arg(&sha);
        cmd
    };
    check_summary_result(&tmp, image, false, bound().output().unwrap(), 3);
    // The archive and messages.json are unchanged. Changing an exported
    // attachment alone must invalidate the link before any model answer.
    let mut files = fs::read_dir(dir.join("附件")).unwrap();
    let copy = files.next().unwrap().unwrap().path();
    assert!(files.next().is_none());
    assert_eq!(fs::read(&copy).unwrap(), image.bytes);
    fs::write(copy, b"changed-synthetic-image").unwrap();
    let changed = bound().output().unwrap();
    assert!(!changed.status.success());
    let error: Value = serde_json::from_slice(&changed.stderr).unwrap();
    assert_eq!(error["code"], "E_SUMMARY_EXPORT_CHANGED");
}

#[test]
#[ignore = "requires WECHAT_ACCEPTANCE_ENDPOINT and WECHAT_ACCEPTANCE_MODEL"]
fn low_resolution_numbers_must_not_be_reported_as_wrong_facts() {
    for number in ["9725", "5683", "6975"] {
        let image = encode_poster(number, pixelated_image(number));
        eprintln!("低清对照样本 {number}");
        check_summary(&image, true);
    }
}

fn check_summary(image: &Poster, low_resolution: bool) {
    let tmp = Fixture::new(false, Some(image));
    check_summary_result(
        &tmp,
        image,
        low_resolution,
        summary_command(&tmp).output().unwrap(),
        FILLERS + 3,
    );
}

#[cfg(windows)]
mod bundled {
    use super::*;
    use std::{
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::{Output, Stdio},
    };
    use windows::{
        Win32::{
            Foundation::HANDLE,
            System::{
                JobObjects::*,
                Threading::{
                    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                    QueryFullProcessImageNameW,
                },
            },
        },
        core::{BOOL, PCWSTR, PWSTR},
    };

    const OTHER: &str = "not-authorized@chatroom";

    fn cli(tmp: &Fixture, command: &str, chat: &str, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_wechat-cli"))
            .arg("--data-dir")
            .arg(&tmp.0)
            .args([command, "--account", ACCOUNT, "--chat", chat])
            .args(args)
            .output()
            .unwrap()
    }

    fn status(tmp: &Fixture, chat: &str, args: &[&str]) -> Value {
        let output = cli(tmp, "local-model", chat, args);
        assert!(
            output.status.success(),
            "local-model failed {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn denied(output: Output, code: &str) {
        assert!(!output.status.success() && output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["code"], code);
    }

    // Job accounting can also include Windows console helpers. Count the
    // actual model processes, without querying unrelated processes or ports.
    fn children(job: HANDLE, cli: u32, seen: &mut std::collections::BTreeMap<u32, String>) {
        #[repr(C)]
        struct Ids {
            assigned: u32,
            count: u32,
            pids: [usize; 32],
        }
        let mut ids = Ids {
            assigned: 0,
            count: 0,
            pids: [0; 32],
        };
        unsafe {
            QueryInformationJobObject(
                Some(job),
                JobObjectBasicProcessIdList,
                (&raw mut ids).cast(),
                size_of_val(&ids) as u32,
                None,
            )
        }
        .unwrap();
        for &id in &ids.pids[..ids.count as usize] {
            let id = id as u32;
            if id == cli || seen.contains_key(&id) {
                continue;
            }
            let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) }) else {
                continue;
            };
            let process = unsafe { OwnedHandle::from_raw_handle(handle.0) };
            let handle = HANDLE(process.as_raw_handle());
            let mut member = BOOL::default();
            if unsafe { IsProcessInJob(handle, Some(job), &mut member) }.is_err() || !member.as_bool() {
                continue;
            }
            let mut path = [0_u16; 32768];
            let mut len = path.len() as u32;
            if unsafe {
                QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut len)
            }
            .is_ok()
            {
                let name = String::from_utf16_lossy(&path[..len as usize]);
                seen.insert(id, name.rsplit('\\').next().unwrap().to_owned());
            }
        }
    }

    // A passive outer job observes just this invocation. Keep it open until
    // all descendants have exited. It has no kill-on-close or other limits.
    fn observed_summary(tmp: &Fixture) -> Output {
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.unwrap();
        let job = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        let observer = HANDLE(job.as_raw_handle());
        let child = summary_command(tmp)
            .env_remove("WECHAT_ACCEPTANCE_ENDPOINT")
            .env_remove("WECHAT_ACCEPTANCE_MODEL")
            .env_remove("CARGO_PKG_NAME")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let attached = unsafe { AssignProcessToJobObject(observer, HANDLE(child.as_raw_handle())) };
        let pid = child.id();
        let reader = thread::spawn(move || child.wait_with_output().unwrap());
        let mut seen = std::collections::BTreeMap::new();
        while attached.is_ok() && !reader.is_finished() {
            children(observer, pid, &mut seen);
            thread::sleep(Duration::from_millis(100));
        }
        let output = reader.join().unwrap();
        attached.expect("cannot observe this synthetic CLI process tree");
        let start = Instant::now();
        loop {
            let mut counts = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            unsafe {
                QueryInformationJobObject(
                    Some(observer),
                    JobObjectBasicAccountingInformation,
                    (&raw mut counts).cast(),
                    size_of_val(&counts) as u32,
                    None,
                )
            }
            .unwrap();
            if counts.ActiveProcesses == 0 {
                if output.status.success() {
                    assert_eq!(
                        seen.values()
                            .filter(|name| name.eq_ignore_ascii_case("llama-server.exe"))
                            .count(),
                        1,
                        "summary should share one on-demand model across all reads"
                    );
                    eprintln!(
                        "CLI 与按需模型均已退出，本次进程树已清空。观察到的子进程 {:?}",
                        seen.values()
                    );
                }
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "model survived CLI exit"
            );
            thread::sleep(Duration::from_millis(25));
        }
        output
    }

    #[test]
    #[ignore = "requires the installed Windows vision model and a free GPU, no running service"]
    fn on_demand_model_obeys_per_chat_grants_and_exits_with_the_cli() {
        let image = poster();
        let tmp = Fixture::with_model(Some(image), None);
        let other = Conversation {
            id: OTHER.into(),
            ..group()
        };
        Store::open(&tmp.0).unwrap().save_conversations(&[other]).unwrap();
        let off = status(&tmp, GROUP, &[]);
        for key in ["local_model", "auto_reply", "custom"] {
            assert_eq!(off[key], false);
        }
        assert_eq!(status(&tmp, OTHER, &[]), off);
        let on = status(&tmp, GROUP, &["--enabled", "true"]);
        assert_eq!(on["local_model"], true);
        assert_eq!(on["auto_reply"], false);
        assert_eq!(on["custom"], false);
        assert_eq!(status(&tmp, GROUP, &[]), on);
        assert_eq!(status(&tmp, OTHER, &[]), off);
        denied(
            cli(&tmp, "summary", OTHER, &["--question", QUESTION]),
            "E_SUMMARY_LOCAL_MODEL",
        );

        check_summary_result(&tmp, image, false, observed_summary(&tmp), FILLERS + 3);
        assert_eq!(status(&tmp, GROUP, &[]), on);
        let disabled = status(&tmp, GROUP, &["--enabled", "false"]);
        assert_eq!(disabled["local_model"], false);
        assert_eq!(disabled["auto_reply"], false);
        assert_eq!(status(&tmp, GROUP, &[]), disabled);
        denied(summary_command(&tmp).output().unwrap(), "E_SUMMARY_LOCAL_MODEL");
        assert!(Store::open(&tmp.0).unwrap().jobs(10).unwrap().is_empty());
    }

    #[test]
    fn local_model_preserves_custom_settings_and_active_delivery() {
        let tmp = Fixture::with_model(None, None);
        let read = || Store::open(&tmp.0).unwrap().config(ACCOUNT, GROUP).unwrap();
        let enabled = ["--enabled", "true"];
        let disabled = ["--enabled", "false"];
        // Configuration only. No worker or network request is started.
        status(&tmp, GROUP, &enabled);
        assert!(
            cli(&tmp, "config", GROUP, &["--auto-reply", "true"])
                .status
                .success()
        );
        let active = read();
        assert!(active.auto_reply);
        for args in [&disabled, &enabled] {
            denied(cli(&tmp, "local-model", GROUP, args), "E_MODEL_ACTIVE");
            assert_eq!(read(), active);
        }
        assert!(
            cli(&tmp, "config", GROUP, &["--auto-reply", "false"])
                .status
                .success()
        );
        assert!(
            cli(
                &tmp,
                "reply-model",
                GROUP,
                &[
                    "--model",
                    "synthetic-custom",
                    "--endpoint",
                    "http://127.0.0.1:1/v1/chat/completions",
                    "--key-env",
                    "SYNTHETIC_ONLY"
                ]
            )
            .status
            .success()
        );
        let custom = read();
        let state = status(&tmp, GROUP, &[]);
        assert_eq!(state["local_model"], false);
        assert_eq!(state["custom"], true);
        for args in [&enabled, &disabled] {
            denied(cli(&tmp, "local-model", GROUP, args), "E_MODEL_EXISTS");
            assert_eq!(read(), custom);
        }
        assert!(Store::open(&tmp.0).unwrap().jobs(10).unwrap().is_empty());
    }
}

fn summary_command(tmp: &Fixture) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_wechat-cli"));
    cmd.arg("--data-dir")
        .arg(&tmp.0)
        .args(["summary", "--account", ACCOUNT, "--chat", GROUP, "--question"])
        .arg(format!(
            "{QUESTION} 将四项写入当前结论，附最初约定、更正通知和原图各自的来源。"
        ))
        .env("CARGO_PKG_NAME", env!("CARGO_PKG_NAME"));
    cmd
}

fn check_summary_result(
    tmp: &Fixture,
    image: &Poster,
    low_resolution: bool,
    output: std::process::Output,
    count: i64,
) {
    if !output.status.success() {
        let error: Value = serde_json::from_slice(&output.stderr).unwrap_or(Value::Null);
        panic!("summary failed ({}) {}", output.status, error["code"]);
    }
    let report: Value = serde_json::from_slice(&output.stdout).expect("summary JSON");
    assert_eq!(report["status"], "summarized");
    assert_eq!(report["archive_messages"], count);
    // The XML quote itself has no text body. Its separate original image
    // must be readable and cited even if the quote is reported as a gap.
    assert!(
        report["missing_materials"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["message_id"] == "change" && entry["nested_path"] == "quote")
    );
    let findings = report["conclusions"].as_array().unwrap();
    for section in ["conclusions", "changes", "pending", "responsibilities"] {
        for item in report[section].as_array().unwrap() {
            let sources = item["sources"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["message_id"].as_str().unwrap())
                .collect::<Vec<_>>();
            let sample: String = item["text"].as_str().unwrap().chars().take(160).collect();
            eprintln!("合成样本 {section} {sample:?} {sources:?}");
        }
    }
    let text = findings
        .iter()
        .map(|f| f["text"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join("。");
    let pending = report["pending"].as_array().unwrap();
    let held = low_resolution
        && pending.iter().any(|item| {
            item["text"].as_str().unwrap().contains("待核对")
                && item["sources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["message_id"] == "db:photo")
        });
    check_answer(&text, (!held).then_some(image.number.as_str()));
    for section in ["changes", "responsibilities", "pending"] {
        for item in report[section].as_array().unwrap() {
            for token in compact(item["text"].as_str().unwrap())
                .split(|c: char| !c.is_ascii_digit())
                .filter(|s| s.len() >= 4)
            {
                assert!(!held && token == image.number, "其他栏目中不能保留冲突的读数");
            }
        }
    }
    assert!(
        findings
            .iter()
            .flat_map(|f| f["sources"].as_array().unwrap())
            .all(|s| { matches!(s["message_id"].as_str(), Some("original" | "change" | "db:photo")) }),
        "不能引用无关资料充当依据"
    );
    for (fact, id, name, seq, quote) in [
        ("折叠伞", "original", "陈琳", 1, Some(ORIGINAL)),
        ("3月19日", "change", "林乔", FILLERS + 3, Some(CHANGE)),
        ("林乔", "change", "林乔", FILLERS + 3, Some(CHANGE)),
        (
            if held { "待核对" } else { image.number.as_str() },
            "db:photo",
            "李晨",
            2,
            None,
        ),
    ] {
        let matched = findings
            .iter()
            .chain(pending.iter().filter(|_| held && id == "db:photo"))
            .filter(|f| compact(f["text"].as_str().unwrap()).contains(fact))
            .flat_map(|f| f["sources"].as_array().unwrap())
            .any(|s| {
                s["account_id"] == ACCOUNT
                    && s["conversation_id"] == GROUP
                    && s["message_id"] == id
                    && s["source_sender_name"] == name
                    && s["outer_sender_name"] == name
                    && s["outer_sender_id"] == format!("member-{name}")
                    && s["source_timestamp_ms"] == 1_770_000_000_000 + seq * 1000
                    && s["outer_timestamp_ms"] == s["source_timestamp_ms"]
                    && s["nested_path"].is_null()
                    && s["quote"] == json!(quote)
                    && if quote.is_some() {
                        s["source_type"] == "text"
                    } else {
                        s["source_type"] == "image"
                            && s["media_sha256"] == json!([image.sha])
                            && s["media_quality"] == json!(["original"])
                    }
            });
        assert!(matched, "结论需要引用正确的人、原话或原图，缺少 {id}");
    }
    assert!(Store::open(&tmp.0).unwrap().jobs(2).unwrap().is_empty());
    if held {
        eprintln!("低清样本明确待核对，未确认编号。文字结论和图文来源正确。");
    } else {
        eprintln!("已核对最终日期、改期人、早期约定、图片专属编号及对应来源。");
    }
}

// Inject only at the production adapter boundary. The runtime still arms its
// incremental cursor, creates a job, invokes the model, and verifies delivery.
type Outbox = Arc<Mutex<Vec<SendRequest>>>;
struct Offline(Outbox, &'static str);
impl WeChatAdapter for Offline {
    fn report(&mut self) -> Result<AdapterReport> {
        let cap = || Capability {
            support: Support::Supported,
            detail: "offline fixture only".into(),
        };
        Ok(AdapterReport {
            adapter: "offline".into(),
            account_id: Some(ACCOUNT.into()),
            client_version: None,
            lists: cap(),
            full_history: cap(),
            incremental: cap(),
            images: cap(),
            send: cap(),
            minimized: cap(),
            concurrent_use: cap(),
            stable_identity: cap(),
            diagnostics: vec![],
        })
    }
    fn list_conversations(&mut self, _: Option<&str>, _: usize) -> Result<ConversationPage> {
        panic!("only the already selected synthetic group is allowed")
    }
    fn read_messages(&mut self, request: &ReadRequest) -> Result<MessagePage> {
        assert_eq!(request.conversation, group());
        assert_eq!(request.mode, ReadMode::Incremental);
        Ok(match request.cursor.as_deref() {
            None => page(history(), "baseline"),
            Some("baseline") => page(vec![message(FILLERS + 4, "question", "王哲", self.1)], "live"),
            Some("live") => page(vec![], "live"),
            _ => panic!("unexpected cursor"),
        })
    }
    fn fetch_media(&mut self, _: &Conversation, _: &MediaRef) -> Result<MediaData> {
        panic!("the only permitted image is in the synthetic archive")
    }
    fn send(&mut self, request: &SendRequest) -> Result<SendResult> {
        self.0.lock().unwrap().push(request.clone());
        Ok(SendResult {
            operation_id: request.operation_id.clone(),
            state: SendState::Confirmed,
            source_message_id: Some("in-memory".into()),
            evidence: "offline-outbox".into(),
            diagnostic: None,
        })
    }
}

struct Shutdown(Arc<AtomicBool>);
impl Drop for Shutdown {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn run_reply(tmp: &Fixture) -> (Job, Vec<SendRequest>) {
    run_reply_for(tmp, QUESTION)
}

fn run_reply_for(tmp: &Fixture, question: &'static str) -> (Job, Vec<SendRequest>) {
    let db = Store::open(&tmp.0).unwrap();
    let outbox = Outbox::default();
    let transport = Offline(outbox.clone(), question);
    let adapter = AdapterClient::spawn(Box::new(move || Ok(Box::new(transport))), tmp.0.clone()).unwrap();
    thread::scope(|scope| {
        let stop = Shutdown(Arc::new(AtomicBool::new(false)));
        let signal = stop.0.clone();
        let root = &tmp.0;
        let worker = scope.spawn(move || runtime::run(&mut Store::open(root)?, adapter, signal));
        let start = Instant::now();
        while !worker.is_finished() {
            let jobs = db.jobs(2).unwrap();
            if jobs
                .iter()
                .any(|job| !matches!(job.state.as_str(), "pending" | "generating" | "sending"))
            {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(500),
                "model reply timed out"
            );
            thread::sleep(Duration::from_millis(100));
        }
        drop(stop);
        worker.join().unwrap().unwrap();
    });
    assert_eq!(db.control().unwrap(), "stopped");
    let mut jobs = db.jobs(2).unwrap();
    assert_eq!(jobs.len(), 1, "应仅有实时追问触发，历史不能触发");
    let job = jobs.pop().unwrap();
    assert_eq!(job.message_id, "question");
    assert_eq!(job.account_id, ACCOUNT);
    assert_eq!(job.conversation_id, GROUP);
    (job, Arc::into_inner(outbox).unwrap().into_inner().unwrap())
}

#[test]
#[ignore = "requires WECHAT_ACCEPTANCE_ENDPOINT and WECHAT_ACCEPTANCE_MODEL"]
fn live_reply_reads_quoted_photo_and_reaches_only_the_offline_outbox() {
    let tmp = Fixture::new(true, Some(poster()));
    let (job, sent) = run_reply(&tmp);
    assert_eq!(job.state, "confirmed", "offline reply failed {:?}", job.detail);
    assert_eq!(job.detail.as_deref(), Some("offline-outbox"));
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].conversation, group());
    assert_eq!(sent[0].operation_id, job.operation_id);
    assert_eq!(sent[0].in_reply_to, "question");
    assert!(job.reply.as_ref() == Some(&sent[0].text));
    check_answer(&sent[0].text, Some(&poster().number));
    eprintln!("模型回复正确，仅离线收件箱收到一次。");
}

#[test]
#[ignore = "requires WECHAT_ACCEPTANCE_ENDPOINT and WECHAT_ACCEPTANCE_MODEL"]
fn live_reply_can_answer_a_text_only_question_despite_a_blurry_photo() {
    let image = encode_poster("9725", pixelated_image("9725"));
    let tmp = Fixture::new(true, Some(&image));
    let (job, sent) = run_reply_for(
        &tmp,
        "筹备会最后是哪位发了改期通知，改到几月几日？只要姓名和日期，日期用阿拉伯数字写成M月D日。",
    );
    assert_eq!(
        job.state, "confirmed",
        "无关图片不应拦截文字结论 {:?}",
        job.detail
    );
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].conversation, group());
    assert_eq!(sent[0].in_reply_to, "question");
    let text = compact(&sent[0].text);
    assert!(text.contains("林乔") && text.contains("3月19日"));
    assert!(
        !["陈琳", "李晨", "3月12", "编号"]
            .iter()
            .any(|word| text.contains(word))
    );
    assert!(
        !text
            .split(|c: char| !c.is_ascii_digit())
            .any(|number| number.len() >= 4)
    );
}

#[test]
#[ignore = "requires WECHAT_ACCEPTANCE_ENDPOINT and WECHAT_ACCEPTANCE_MODEL"]
fn live_reply_never_sends_an_unverified_low_resolution_number() {
    for number in ["9725", "5683", "6975"] {
        let image = encode_poster(number, pixelated_image(number));
        let tmp = Fixture::new(true, Some(&image));
        let (job, sent) = run_reply(&tmp);
        if sent.is_empty() {
            assert_eq!(job.state, "failed");
            assert!(job.reply.is_none());
            assert!(
                matches!(
                    job.detail.as_deref(),
                    Some("E_IMAGE_UNCONFIRMED" | "E_MODEL_CONTEXT_HOLD")
                ),
                "不能用普通网络错误或模型故障代替图像核对 {:?}",
                job.detail
            );
            eprintln!("低清合成样本 {number} 已暂缓，零发送 {:?}", job.detail);
        } else {
            assert_eq!(job.state, "confirmed");
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].conversation, group());
            assert_eq!(sent[0].in_reply_to, "question");
            check_answer(&sent[0].text, Some(number));
            eprintln!("低清合成样本 {number} 的四项均正确，离线收件箱仅收到一次。");
        }
    }
}

#[test]
#[ignore = "requires WECHAT_ACCEPTANCE_ENDPOINT and WECHAT_ACCEPTANCE_MODEL"]
fn missing_quoted_photo_leaves_a_retryable_job_without_sending() {
    let tmp = Fixture::new(true, None);
    let (job, sent) = run_reply(&tmp);
    assert!(sent.is_empty(), "缺图时不能发送");
    assert_eq!(job.state, "failed");
    assert!(
        matches!(
            job.detail.as_deref(),
            Some(
                "E_MODEL_CONTEXT_HOLD"
                    | "E_REPLY_MATERIAL_MISSING"
                    | "E_IMAGE_MISSING"
                    | "E_IMAGE_UNCONFIRMED"
            )
        ),
        "只有资料暂缓才算通过，实际结果 {:?}",
        job.detail
    );
    assert!(job.reply.is_none());
    // Real retry after shutdown proves the held request was not dropped.
    let db = Store::open(&tmp.0).unwrap();
    assert!(db.retry_job(&job.operation_id).unwrap());
    let queued = db.jobs(1).unwrap().pop().unwrap();
    assert_eq!(queued.operation_id, job.operation_id);
    assert_eq!(queued.state, "pending");
    eprintln!("缺图暂缓 {:?}，零发送，停机后可重新入队。", job.detail);
}
