use super::*;
use crate::core::pickup::agenda::tests::{Local, fixture};
use crate::domain::{MediaData, MediaRef, MessagePage, ReadMode};

const ASK: &str = "把星辰桥的演示截图发给我";
const EXPLICIT: &str = "取交付包 星辰桥 | 演示截图和说明";

fn ps(script: &str) -> Command {
    let mut cmd = Command::new("pwsh.exe");
    cmd.current_dir(env!("CARGO_MANIFEST_DIR"))
        .creation_flags(0x08000000)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])
        .stdin(Stdio::null());
    cmd
}

fn json_output(child: &mut Command) -> Value {
    let result = child.output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}

fn png(n: u32) -> Vec<u8> {
    let mut output = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(50 + n, 30)
        .write_to(&mut output, image::ImageFormat::Png)
        .unwrap();
    output.into_inner()
}

fn page(db: &mut Store, scope: &Access, chat: &str, messages: Vec<Message>) {
    let conversation = db.conversation(&scope.account, chat).unwrap();
    db.commit_page(
        &conversation,
        &ReadMode::History,
        None,
        &MessagePage {
            messages,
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

fn setup() -> (Local, Store, Access) {
    let (guard, mut db, scope) = fixture();
    let scope = scope.with_chat(true, true).unwrap();
    let ts = now_ms() - 600_000;
    // Generate real origin, status_key and event fields using the existing producer.
    // Deliberately reverse the picture IDs relative to the archive order.
    let task = json_output(ps(r#"
        $ErrorActionPreference='Stop'
        [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
        . ./scripts/project-tasks.ps1
        $ts=[long]$env:WX_STAMP
        function New-TestRow($chat,$id,$type,$text,$at) {
            [pscustomobject]@{account=$env:WX_TEST_USER;project=$env:WX_PROJECT;conversation_id=$chat;
                group='测试组';kind=if ($chat -eq 'p') {'direct'} else {'group'};message_id=$id;
                message_kind=$type;sender='测试';sender_id=$env:WX_TEST_USER;direction='outgoing';timestamp_ms=$at;text=$text}
        }
        $request=New-TestRow p request text 'PRIVATE_REQUIREMENT' ($ts-5000)
        $request.direction='incoming'
        $promise=New-TestRow p promise text 'PRIVATE_PROMISE' ($ts-4000)
        $explanation=New-TestRow g1 desc text '功能说明，已核对页面。' ($ts+2000)
        $batch=@(5..1 | ForEach-Object { New-TestRow g1 "shot-$_" image $null $ts })
        $batch+=@($explanation,(New-TestRow g1 mention text '@小林' ($ts+3000)))
        $demo=[pscustomobject]@{message=$request;promise=$promise;needsMention=$true;
            batch=[pscustomobject]@{items=$batch;images=5;explanation=$explanation}}
        New-ProjectDemoTask $demo | ConvertTo-Json -Depth 12 -Compress
    "#).env("WX_STAMP",ts.to_string()).env("WX_TEST_USER",&scope.account)
        .env("WX_PROJECT",scope.projects.keys().next().unwrap()));
    let mut messages = Vec::new();
    for n in 1..=8 {
        let (id, kind, text, offset) = match n {
            6 => (
                "unrelated".to_owned(),
                MessageKind::Text,
                Some("OTHER_SAME_SECOND".into()),
                0,
            ),
            7 => (
                "desc".to_owned(),
                MessageKind::Text,
                Some("功能说明，已核对页面。".into()),
                2000,
            ),
            8 => (
                "mention".to_owned(),
                MessageKind::Text,
                Some("@小林".into()),
                3000,
            ),
            _ => (format!("shot-{n}"), MessageKind::Image, None, 0),
        };
        let media = if n <= 5 {
            vec![MediaRef {
                id: format!("asset-{n}"),
                locator: format!("synthetic-{n}"),
                quality: MediaQuality::Unverified,
                mime_type: Some("image/png".into()),
                unavailable_reason: None,
            }]
        } else {
            vec![]
        };
        messages.push(Message {
            account_id: scope.account.clone(),
            conversation_id: "g1".into(),
            id,
            sender_id: Some(scope.account.clone()),
            sender_name: Some("测试".into()),
            timestamp_ms: Some(ts + offset),
            sequence: Some(n),
            direction: Direction::Outgoing,
            kind,
            text,
            media,
        });
    }
    page(&mut db, &scope, "g1", messages.clone());
    let group = db.conversation(&scope.account, "g1").unwrap();
    for (i, msg) in messages.iter().take(5).enumerate() {
        db.save_media(
            &group,
            &msg.id,
            &msg.media[0],
            &MediaData {
                bytes: png(i as u32 + 1),
                mime_type: "image/png".into(),
                quality: MediaQuality::Unverified,
                container: None,
            },
        )
        .unwrap();
    }
    let dir = directory(&db).unwrap();
    let mut doc = load_json(&dir, "agenda.json").unwrap();
    doc["project_tasks"].as_array_mut().unwrap().push(task);
    fs::write(dir.join("agenda.json"), doc.to_string()).unwrap();
    (guard, db, scope)
}

fn unpack(path: &Path) -> Value {
    json_output(ps(r#"
        $ErrorActionPreference='Stop'
        [Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
        $z=[IO.Compression.ZipFile]::OpenRead($env:WX_TEST_ZIP)
        try {
            $docs=@{}
            foreach ($item in $z.Entries) {
                $stream=$item.Open()
                try {
                    if ($item.FullName -in '对话.md','messages.json') {
                        $reader=[IO.StreamReader]::new($stream)
                        $docs[$item.FullName]=$reader.ReadToEnd()
                    } else {
                        $docs[$item.FullName]=[Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream)).ToLowerInvariant()
                    }
                } finally { $stream.Dispose() }
            }
            if ($z.Entries.Count -ne $docs.Count) {exit 2}
            $docs | ConvertTo-Json -Compress
        } finally { $z.Dispose() }
    "#).env("WX_TEST_ZIP",path))
}

#[test]
fn phone_extracts_only_the_selected_submission_and_rechecks_every_original() {
    let (_guard, db, scope) = setup();
    let mut c = Cursor::default();
    assert_eq!(
        c.answer(&db, EXPLICIT, Some(&scope), false)
            .unwrap()
            .err()
            .unwrap()
            .code,
        "E_OWNER_PREVIEW"
    );
    assert!(!db.root.join("exports").exists());
    let Response::Prepared { name, bytes, path } =
        c.answer(&db, ASK, Some(&scope), true).unwrap().unwrap()
    else {
        panic!("expected package")
    };
    assert!(name.contains("演示截图和说明") && name.contains("原图质量未确认"));
    assert_eq!(bytes, fs::read(&path).unwrap());
    let files = unpack(&path);
    assert_eq!(files.as_object().unwrap().len(), 7);
    let manifest: Value = serde_json::from_str(s(&files, "messages.json")).unwrap();
    assert_eq!(manifest["count"], 7);
    assert_eq!(manifest["incomplete_entries"], 5);
    assert_eq!(manifest["conversation_id"], "g1");
    assert_eq!(
        manifest["selected_message_ids"],
        json!([
            "desc", "mention", "shot-1", "shot-2", "shot-3", "shot-4", "shot-5"
        ])
    );
    let markdown = s(&files, "对话.md");
    for expected in ["功能说明，已核对页面。", "@小林", "原图质量待证"] {
        assert!(markdown.contains(expected));
    }
    for rejected in [
        "PRIVATE_",
        "OTHER_SAME_SECOND",
        "unrelated",
        "promise",
        "request",
    ] {
        assert!(!files.to_string().contains(rejected), "{rejected}");
    }
    for n in 1..=5 {
        assert_eq!(files[format!("附件/{n:06}.png")], sha(&png(n)));
    }
    let proof: DataUse =
        serde_json::from_value(serde_json::to_value(c.take_view_use().unwrap()).unwrap()).unwrap();
    assert!(matches!(proof, DataUse::Delivery(_)));
    scope.recheck(&db, &proof).unwrap();
    let mut revoked = scope.clone();
    revoked.chat_query = false;
    assert!(revoked.recheck(&db, &proof).is_err());
    let original = db.root.join("media").join(sha(&png(3)));
    fs::write(&original, png(999)).unwrap();
    assert!(scope.recheck(&db, &proof).is_err());
    fs::write(original, png(3)).unwrap();
    scope.recheck(&db, &proof).unwrap();
    fs::write(&path, b"PK\x03\x04changed").unwrap();
    assert!(scope.recheck(&db, &proof).is_err());
}
