use super::super::super::tests::{Local, fixture};
use super::*;
use crate::domain::{Direction, MediaQuality, MediaRef, MessagePage, ReadMode};

const ASK: &str = "取附件 星辰桥 Example 2026-12-11 | 问题清单";
const SHEET: &str = "问题清单_12.11.XLSX";
const REPORT: &str = "2026-11-26-示例项目小组周报.docx";
const EXCEL_ASK: &str = "把星辰桥 Example 12月11日的那份问题清单 Excel 给我";
const WORD_ASK: &str = "把星辰桥 Example 11月30日的小组周报原件发我";

fn setup() -> (Local, Store, Access) {
    let (guard, mut db, mut scope) = fixture();
    scope.export = true;
    let mut roster = db.conversations(None).unwrap();
    roster
        .iter_mut()
        .find(|c| c.id == "p")
        .unwrap()
        .display_name = "Example".into();
    db.replace_conversation_list(&scope.account, &roster)
        .unwrap();
    (guard, db, scope)
}

fn ask(db: &Store, scope: &Access, q: &str, apply: bool) -> Result<Response> {
    Cursor::default()
        .answer(db, q, Some(scope), apply)
        .expect("未识别附件指令")
}

fn office(entry: &str) -> Vec<u8> {
    let data = Command::new("pwsh.exe")
        .creation_flags(0x08000000)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r#"
        $ErrorActionPreference='Stop'
        $ms=[IO.MemoryStream]::new()
        $zip=[IO.Compression.ZipArchive]::new($ms,[IO.Compression.ZipArchiveMode]::Create,$true)
        foreach($name in '[Content_Types].xml',$env:WX_TEST_ENTRY) {
            $file=$zip.CreateEntry($name).Open()
            $body=switch ($name) {
                'word/document.xml' { '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body/></w:document>' }
                'xl/workbook.xml' { '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets/></workbook>' }
                default { '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>' }
            }
            $file.Write([Text.Encoding]::UTF8.GetBytes($body))
            $file.Dispose()
        }
        $zip.Dispose()
        [Console]::OpenStandardOutput().Write($ms.ToArray())
        "#,
        ])
        .env("WX_TEST_ENTRY", entry)
        .output()
        .unwrap();
    assert!(data.status.success());
    data.stdout
}

struct File<'a>(&'a str, i64, &'a [u8], &'a [u8], MediaQuality);

fn save(db: &mut Store, scope: &Access, chat: &str, files: &[File]) {
    let target = db.conversation(&scope.account, chat).unwrap();
    let messages=files.iter().enumerate().map(|(i,File(name,ts,declared,_,quality))|{
        let digest = format!("{:x}",md5::Md5::digest(declared));
        let ext = name.rsplit_once('.').unwrap().1;
        Message {
            account_id:scope.account.clone(),conversation_id:chat.into(),id:format!("{chat}-{i}"),
            timestamp_ms:Some(*ts),sender_id:Some("test".into()),sender_name:None,
            sequence:Some(i as i64),direction:Direction::Incoming,kind:MessageKind::Other,
            text:Some(format!("<msg><appmsg><title>{name}</title><type>6</type><appattach><fileext>{ext}</fileext><filemd5>{digest}</filemd5><totallen>{}</totallen></appattach></appmsg></msg>",declared.len())),
            media:vec![MediaRef{id:format!("file-{i}"),locator:"synthetic".into(),quality:quality.clone(),mime_type:Some("application/octet-stream".into()),unavailable_reason:None}],
        }
    }).collect();
    let page = MessagePage {
        messages,
        backfill_ids: vec![],
        next_cursor: Some("end".into()),
        has_more: false,
        coverage: Default::default(),
        diagnostics: vec![],
    };
    db.commit_page(&target, &ReadMode::History, None, &page, false)
        .unwrap();
    // save_media 是图片专用入口，在隔离归档内写入导出器实际读取的普通文件记录。
    let media = db.root.join("media");
    fs::create_dir_all(&media).unwrap();
    for (msg, File(_, _, _, actual, quality)) in page.messages.iter().zip(files) {
        if *quality == MediaQuality::Missing {
            continue;
        }
        let path = media.join(sha(actual));
        fs::write(&path, actual).unwrap();
        let n=db.conn.execute("UPDATE media SET json=?1,path=?2 WHERE account=?3 AND conversation=?4 AND message=?5",
            rusqlite::params![serde_json::to_string(&msg.media[0]).unwrap(),path.to_str().unwrap(),scope.account,chat,msg.id]).unwrap();
        assert_eq!(n, 1);
    }
}

#[test]
fn prepared_bytes_are_one_verified_original_and_rechecked_when_resumed() {
    use MediaQuality::Original;
    let (_guard, mut db, mut scope) = setup();
    // 以最近一次对应月日构造本地项目，两个省略年份的真实说法每年都只对应一天。
    let now = now_ms();
    let year = clock(&db, now).unwrap()[..4].parse::<i32>().unwrap();
    let last = |date: &str| {
        (year - 1..=year)
            .rev()
            .map(|y| conversation::start_ms(&db, &format!("{y}-{date}T00:00:00+08:00")).unwrap())
            .find(|&t| t < now)
            .unwrap()
    };
    let day = last("12-11");
    let other = last("11-30");
    let since = clock(&db, day.min(other)).unwrap();
    let dir = directory(&db).unwrap();
    for (file, key) in [
        ("agenda.json", "project_snapshots"),
        ("project-sources.json", "projects"),
    ] {
        let mut config = load_json(&dir, file).unwrap();
        config[key][0]["since"] = json!(since);
        fs::write(dir.join(file), config.to_string()).unwrap();
    }
    scope.projects.values_mut().next().unwrap().since = since;
    let word = office("word/document.xml");
    let sheet = office("xl/workbook.xml");
    save(
        &mut db,
        &scope,
        "p",
        &[
            File(SHEET, day, &sheet, &sheet, Original),
            File(REPORT, other, &word, &word, Original),
            File("同毫秒另一个文档.docx", day, &word, &word, Original),
            File(SHEET, day - 1, &sheet, &sheet, Original),
            File(SHEET, day + DAY, &sheet, &sheet, Original),
        ],
    );
    save(
        &mut db,
        &scope,
        "g1",
        &[File(SHEET, day, &sheet, &sheet, Original)],
    );
    assert_eq!(
        ask(
            &db,
            &scope,
            &ASK.replace("2026-12-11", &clock(&db, day).unwrap()[..10]),
            false
        )
        .err()
        .unwrap()
        .code,
        "E_OWNER_PREVIEW"
    );
    assert!(!db.root.join("exports").exists());
    for (request, original, expected, id) in [
        (EXCEL_ASK, SHEET, &sheet, "p-0"),
        (WORD_ASK, REPORT, &word, "p-1"),
    ] {
        let Response::Prepared { name, path, bytes } = ask(&db, &scope, request, true).unwrap()
        else {
            panic!("未取得附件")
        };
        assert_eq!(name, original);
        assert_eq!(&bytes, expected);
        let dir = path.parent().unwrap().parent().unwrap();
        let doc = load_json(dir, "messages.json").unwrap();
        assert_eq!(doc["selected_message_ids"], json!([id]));
        assert_eq!(doc["attachments"].as_array().unwrap().len(), 1);
        let digest = sha(expected);
        assert_eq!(attachment_bytes(&db, &path, &name, &digest).unwrap(), bytes);
        assert!(attachment_bytes(&db, &path, "改名.xlsx", &digest).is_err());
        assert!(attachment_bytes(&db, &path, &name, &"0".repeat(64)).is_err());
        assert!(
            attachment_bytes(&db, &db.root.join("media").join(&digest), &name, &digest).is_err()
        );
        fs::write(&path, b"changed").unwrap();
        assert!(attachment_bytes(&db, &path, &name, &digest).is_err());
        fs::write(&path, expected).unwrap();
        db.conn
            .execute(
                "UPDATE messages SET json=json_set(json,'$.sender_id','different') WHERE id=?1",
                [id],
            )
            .unwrap();
        assert!(attachment_bytes(&db, &path, &name, &digest).is_err());
    }
}

#[test]
fn dates_and_names_must_be_unambiguous() {
    let (_guard, db, scope) = setup();
    let date = "2026-12-11";
    let now = conversation::start_ms(&db, "2026-12-13T13:00:00+08:00").unwrap();
    let since = "2026-10-20T00:00:00+08:00";
    let excel = request(EXCEL_ASK).unwrap();
    let word = request(WORD_ASK).unwrap();
    assert!(word.matches(REPORT) && excel.matches(SHEET));
    assert!(!excel.matches("问题清单.docx") && !excel.matches("问题清单.xlsx.exe"));
    assert_eq!(
        range(&db, since, excel.date, now).unwrap(),
        range(&db, since, date, now).unwrap()
    );
    assert!(range(&db, "2025-10-21T00:00:00+08:00", excel.date, now).is_err());
    assert!(range(&db, since, "2026-11-31", now).is_err());
    assert!(range(&db, since, "2026-12-14", now).is_err());
    assert!(range(&db, since, "2026-10-19", now).is_err());
    assert_eq!(
        ask(&db, &scope, ASK, true).err().unwrap().code,
        "E_OWNER_ATTACHMENT_MISSING"
    );
    assert!(!db.root.join("exports").exists());
}

#[test]
fn missing_or_ambiguous_original_never_falls_back_to_a_package_or_another_document() {
    use MediaQuality::*;
    let (_guard, mut db, mut scope) = setup();
    let t = conversation::start_ms(&db, "2026-12-11T01:00:00+08:00").unwrap();
    let raw = b"test";
    save(
        &mut db,
        &scope,
        "p",
        &[
            File(SHEET, t, raw, raw, Original),
            File(SHEET, t, raw, b"", Missing),
            File("未下载.txt", t, raw, b"", Missing),
            File("仅预览.txt", t, raw, raw, Thumbnail),
            File("同名错件.txt", t, raw, b"else", Original),
            File("不确定.txt", t, raw, raw, Unverified),
            File("伪装.xlsx", t, raw, raw, Original),
            File("脚本.ps1", t, raw, raw, Original),
        ],
    );
    scope.export = false;
    assert!(ask(&db, &scope, ASK, true).is_err());
    scope.export = true;
    assert_eq!(
        ask(&db, &scope, ASK, true).err().unwrap().code,
        "E_OWNER_ATTACHMENT_AMBIGUOUS"
    );
    for query in [
        ASK.replace("Example", "M1"),
        ASK.replace("Example", "p"),
        ASK.replace("Example", "c"),
        ASK.replace("问题清单", ""),
        ASK.replace("问题清单", "脚本"),
        ASK.replace("问题清单", "../测试"),
        format!("{ASK}？"),
    ] {
        assert!(ask(&db, &scope, &query, true).is_err(), "{query}");
    }
    assert!(matches!(
        ask(&db, &scope, &ASK.replace("星辰桥", "别的"), true),
        Ok(Response::Text(_))
    ));
    assert!(!db.root.join("exports").exists());
    for title in ["未下载", "仅预览", "同名错件", "不确定", "伪装"] {
        let query = ASK.replace("问题清单", title);
        assert_eq!(
            ask(&db, &scope, &query, true).err().unwrap().code,
            "E_OWNER_ATTACHMENT_UNVERIFIED",
            "{query}"
        );
    }
    assert!(!document("xlsx", &office("word/document.xml")));
    assert!(!document("docx", b"PK\x03\x04fake"));
    assert!(!document("txt", b"MZ\x00\x01"));
    assert!(document("md", b"# Notes"));
    assert!(document("pdf", b"%PDF-1.4\n%%EOF"));
}
