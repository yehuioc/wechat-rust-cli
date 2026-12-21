//! Synthetic archive and in-memory model transport only.
use super::*;
use crate::domain::{Conversation, ConversationKind, MediaData, MediaRef, MessagePage};
use std::{
    cell::{Cell, RefCell},
    io::Cursor,
    path::PathBuf,
};

fn picture(w: u32, h: u32, format: image::ImageFormat) -> Vec<u8> {
    let mut data = Cursor::new(Vec::new());
    image::RgbImage::from_pixel(w, h, image::Rgb([67, 121, 200]))
        .write_to(&mut data, format)
        .unwrap();
    data.into_inner()
}

#[test]
fn visual_cost_uses_dimensions_count_and_remaining_prompt_space() {
    use image::ImageFormat::*;
    for format in [Png, Jpeg, WebP, Gif] {
        let pixels = picture(1024, 1024, format);
        let url = format!("data:image/fixture;base64,{}", STANDARD.encode(pixels));
        let cost = vision_budget::Cost::image(&url);
        assert!((cost + cost).fits(26_500), "{format:?}");
        assert!(!(cost + cost).fits(27_000));
    }
    let url = format!(
        "data:image/png;base64,{}",
        STANDARD.encode(picture(8, 8, Png))
    );
    assert!(vision_budget::fits(1024, &[url.as_str(); 16]));
    assert!(!vision_budget::fits(1024, &[url.as_str(); 17]));
    assert!(!vision_budget::fits(1, &["data:image/png;base64,?"]));
    assert!(!vision_budget::fits(usize::MAX, &[&url]));
}

struct Archive(PathBuf);

impl Drop for Archive {
    fn drop(&mut self) {
        let parent = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp")
            .canonicalize()
            .unwrap();
        assert_eq!(
            self.0.canonicalize().unwrap().parent(),
            Some(parent.as_path())
        );
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn message(seq: i64) -> Message {
    let mut msg = Message {
        account_id: "synthetic".into(),
        conversation_id: "class".into(),
        id: seq.to_string(),
        sequence: Some(seq),
        timestamp_ms: Some(seq * 1000),
        sender_id: Some("peer".into()),
        sender_name: None,
        direction: Direction::Incoming,
        kind: MessageKind::Image,
        text: None,
        media: vec![MediaRef {
            id: format!("img-{seq}"),
            locator: "private-test-locator".into(),
            mime_type: None,
            quality: MediaQuality::Original,
            unavailable_reason: None,
        }],
    };
    if seq == 48 || seq == 50 {
        msg.kind = MessageKind::Text;
        msg.text = Some(
            if seq == 48 {
                "更正为周三"
            } else {
                "下一条未读"
            }
            .into(),
        );
        msg.media.clear();
    }
    if seq == 51 {
        for n in 1..4 {
            msg.media.push(MediaRef {
                id: format!("img-{seq}-{n}"),
                ..msg.media[0].clone()
            });
        }
    }
    msg
}

#[test]
fn long_visual_history_review_and_failure_preserve_pixels_and_queue() {
    let parent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    fs::create_dir_all(&parent).unwrap();
    let dir = parent.join(format!("reply-vision-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let archive = Archive(dir);
    let mut db = Store::open(&archive.0).unwrap();
    let chat = Conversation {
        id: "class".into(),
        account_id: "synthetic".into(),
        display_name: "合成班群".into(),
        kind: ConversationKind::Group,
        identity_verified: true,
    };
    db.save_conversations(std::slice::from_ref(&chat)).unwrap();
    let scope = ConversationConfig::new(chat.clone());
    let config = ModelConfig::for_device();
    let small = picture(1280, 1024, image::ImageFormat::Png);
    let large = picture(3072, 3072, image::ImageFormat::Png);
    let bytes = |seq| {
        if (44..=47).contains(&seq) || seq == 51 {
            &large
        } else {
            &small
        }
    };
    // The old byte-only test admitted all of these images to one request.
    assert!((small.len() * 44 + large.len() * 4) * 2 < BATCH_TOTAL);
    for (live, range) in [(false, 1..=48), (true, 49..=50)] {
        let mut page = MessagePage {
            messages: range.map(message).collect(),
            next_cursor: Some("end".into()),
            has_more: false,
            diagnostics: vec![],
            backfill_ids: vec![],
            coverage: Default::default(),
        };
        if !live {
            page.messages.push(message(51));
        }
        let mode = if live {
            ReadMode::Incremental
        } else {
            ReadMode::History
        };
        db.commit_page(&chat, &mode, None, &page, live).unwrap();
        for msg in &page.messages {
            for reference in &msg.media {
                db.save_media(
                    &chat,
                    &msg.id,
                    reference,
                    &MediaData {
                        bytes: bytes(msg.sequence.unwrap()).clone(),
                        mime_type: "image/png".into(),
                        quality: MediaQuality::Original,
                        container: None,
                    },
                )
                .unwrap();
            }
        }
    }
    let target = db.message("synthetic", "class", "49").unwrap();
    for fail in ["history", "review", "final", "none"] {
        let history = RefCell::new(Vec::new());
        let reviews = RefCell::new(Vec::new());
        let decided = Cell::new(false);
        let request = |payload: &Value, check: &dyn Fn() -> Result<()>| {
            check()?;
            let system = payload["messages"][0]["content"].as_str().unwrap();
            let parts = payload["messages"][1]["content"].as_array().unwrap();
            let text = parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>();
            let urls = parts
                .iter()
                .filter_map(|p| p["image_url"]["url"].as_str())
                .collect::<Vec<_>>();
            assert!(vision_budget::fits(
                system.len() + text.iter().map(|s| s.len()).sum::<usize>(),
                &urls
            ));
            assert!(!payload.to_string().contains("private-test-locator"));
            let mut review = false;
            let mut trigger = 0;
            for (i, part) in parts.iter().enumerate() {
                let Some(line) = part["text"].as_str() else {
                    continue;
                };
                if line == REVIEW_LABEL {
                    review = true;
                }
                let Ok(meta) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                let seq = meta["id"].as_str().unwrap().parse::<i64>().unwrap();
                assert!(seq < 50);
                if seq == 48 {
                    assert_eq!(meta["text"], "更正为周三");
                } else {
                    let url = parts[i + 2]["image_url"]["url"].as_str().unwrap();
                    let original = STANDARD.decode(url.split_once(',').unwrap().1).unwrap();
                    assert!(original == *bytes(seq), "original image changed for {seq}");
                }
                if meta["trigger"] == true {
                    assert_eq!(seq, 49);
                    trigger += 1;
                } else if review {
                    reviews.borrow_mut().push(seq);
                } else if !decided.get() {
                    history.borrow_mut().push(seq);
                }
            }
            assert_eq!(trigger, 1);
            let answer = if system.contains(NOTE_PROMPT) {
                if (fail == "history" && history.borrow().len() > 16)
                    || (fail == "review" && review)
                {
                    return Err(model_error("E_MODEL_CONTEXT_LIMIT"));
                }
                "合成笔记，保留后续更正及原始编号。".into()
            } else if system.contains(FINAL_PROMPT) {
                assert!(!decided.replace(true));
                assert_eq!(*history.borrow(), (1..=48).collect::<Vec<_>>());
                json!({"action":"review","ids":["44","45","46","47"]}).to_string()
            } else {
                assert!(system.contains(REVIEW_PROMPT));
                assert_eq!(*reviews.borrow(), [44, 45, 46, 47]);
                if fail == "final" {
                    return Err(model_error("E_MODEL_HTTP"));
                }
                json!({"action":"reply","text":"周三见"}).to_string()
            };
            Ok(
                json!({"choices":[{"message":{"content":answer},"finish_reason":"stop"}]})
                    .to_string()
                    .into_bytes(),
            )
        };
        let model = Model {
            config: &config,
            scope: &scope,
            request: &request,
            draft: None,
            live: None,
            snapshot: None,
            cancelled: None,
        };
        let result = generate_checked(&db, &target, &model);
        match fail {
            "none" => assert_eq!(result.unwrap(), "周三见"),
            "final" => assert_eq!(result.unwrap_err().code, "E_MODEL_HTTP"),
            _ => assert_eq!(result.unwrap_err().code, "E_MODEL_CONTEXT_LIMIT"),
        }
        assert!(
            db.state(crate::core::reply::DELIVERY_PERMIT)
                .unwrap()
                .is_none()
        );
    }
    // One indivisible trigger exceeds the estimate on its own. It must
    // reach the final request intact without forcing one call per old row.
    let target = db.message("synthetic", "class", "51").unwrap();
    let pages = Cell::new(0);
    let readings = Cell::new(0);
    let request = |payload: &Value, _: &dyn Fn() -> Result<()>| {
        let system = payload["messages"][0]["content"].as_str().unwrap();
        let parts = payload["messages"][1]["content"].as_array().unwrap();
        let n = parts.iter().filter(|p| p["type"] == "image_url").count();
        let answer = if system.contains(NOTE_PROMPT) {
            assert!(n <= 16);
            pages.set(pages.get() + 1);
            "合成笔记".into()
        } else if system.contains(FINAL_PROMPT) {
            assert_eq!(n, 4);
            assert!(pages.get() < 10, "history pages: {}", pages.get());
            json!({"action":"reply","text":"A47","image_evidence":[{"id":"51","value":"A47"}]})
                .to_string()
        } else {
            assert_eq!(n, 1);
            readings.set(readings.get() + 1);
            // The final independent transcription disagrees; no usable draft.
            json!({"text":if readings.get() == 8 {"A41"} else {"A47"}, "certain":true}).to_string()
        };
        Ok(
            json!({"choices":[{"message":{"content":answer},"finish_reason":"stop"}]})
                .to_string()
                .into_bytes(),
        )
    };
    let model = Model {
        config: &config,
        scope: &scope,
        request: &request,
        draft: None,
        live: None,
        snapshot: None,
        cancelled: None,
    };
    assert_eq!(
        generate_checked(&db, &target, &model).unwrap_err().code,
        "E_IMAGE_UNCONFIRMED"
    );
    assert_eq!(readings.get(), 8);
    drop(db);
    let reopened = Store::open(&archive.0).unwrap();
    let jobs = reopened.jobs(5).unwrap();
    assert_eq!(
        jobs.iter()
            .map(|j| j.message_id.as_str())
            .collect::<Vec<_>>(),
        ["50", "49"]
    );
    assert!(
        jobs.iter()
            .all(|j| j.state == "pending" && j.reply.is_none())
    );
}
