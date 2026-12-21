use super::*;

// Bind the original and exported byte streams independently. Archive locators
// are never used as filesystem paths. The stored media hash supplies the only
// permitted leaf below the canonical media directory.
fn archived(db: &Store, msg: &Message, item: &Value, digest: &str) -> Result<()> {
    let [reference] = msg.media.as_slice() else {
        return Err(missing());
    };
    let stored = media_digests(db, msg).map_err(|_| missing())?;
    let rows = db.media(&msg.account_id, &msg.conversation_id, Some(&msg.id))?;
    let [row] = rows.as_slice() else {
        return Err(missing());
    };
    let root = db.root.join("media");
    if !valid_id(digest)
        || stored.as_slice() != [digest]
        || item["id"] != reference.id
        || row.path.as_ref() != Some(&root.join(digest))
        || row.media.quality != reference.quality
        || row
            .container
            .as_ref()
            .is_some_and(|v| v.readable_is_derivative)
        || item["quality"] != json!(reference.quality)
    {
        return Err(unavailable());
    }
    file_pickup::validate_path(&root, true).map_err(|_| unavailable())?;
    let original = read_file(&root, digest, LIMIT).map_err(|_| missing())?;
    if sha(&original) != digest {
        return Err(unavailable());
    }
    Ok(())
}

fn image_ext(bytes: &[u8], initial: bool) -> Result<&'static str> {
    let format = image::guess_format(bytes).map_err(|_| unavailable())?;
    let ext = match format {
        image::ImageFormat::Png => "png",
        image::ImageFormat::Jpeg => "jpg",
        image::ImageFormat::Bmp => "bmp",
        image::ImageFormat::Gif => "gif",
        image::ImageFormat::WebP => "webp",
        _ => return Err(unavailable()),
    };
    if initial {
        let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        reader.decode().map_err(|_| unavailable())?;
    }
    Ok(ext)
}

fn asset(
    db: &Store,
    dir: &Path,
    msg: &Message,
    record: &Value,
    item: &Value,
    index: usize,
    initial: bool,
) -> Result<bool> {
    let kind = s(record, "kind");
    if item["message_id"] != msg.id
        || item["kind"] != kind
        || item["readable_is_derivative"] != false
        || !s(item, "nested_path").is_empty()
        || !s(item, "forward_entry").is_empty()
        || !item["unavailable_reason"].is_null()
        || !matches!(s(item, "quality"), "original" | "unverified")
    {
        return Err(missing());
    }
    let size = item["size_bytes"].as_u64().ok_or_else(missing)?;
    if size > LIMIT {
        return Err(oversized());
    }
    let images = msg.kind == MessageKind::Image;
    let ext = s(item, "path")
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .ok_or_else(unavailable)?;
    if !(if images {
        matches!(ext, "png" | "jpg" | "gif" | "bmp" | "webp")
    } else {
        attachment::extension(s(item, "name")).is_ok_and(|v| v == ext)
    }) {
        return Err(unavailable());
    }
    let leaf = format!("{index:06}.{ext}");
    if item["path"] != format!("附件/{leaf}") {
        return Err(unavailable());
    }
    let assets = dir.join("附件");
    file_pickup::validate_path(&assets, true).map_err(|_| unavailable())?;
    let bytes = read_file(&assets, &leaf, LIMIT).map_err(|_| missing())?;
    let digest = sha(&bytes);
    if size != bytes.len() as u64 || item["sha256"] != digest {
        return Err(unavailable());
    }
    match s(item, "source") {
        "archive" => archived(db, msg, item, &digest)?,
        "local" if !images && item["id"].is_null() => (),
        _ => return Err(unavailable()),
    }
    if images {
        if kind != "image"
            || image_ext(&bytes, initial)? != ext
            || !record["text"].is_null()
            || !record["file"].is_null()
        {
            return Err(unavailable());
        }
        return Ok(item["quality"] == "unverified");
    }
    let meta = attachment::card(msg).ok_or_else(unavailable)?;
    if kind != "file"
        || item["quality"] != "original"
        || item["name"] != meta.name
        || record["text"] != meta.name
        || record["file"]["name"] != meta.name
        || meta.size != size
        || item["md5"] != meta.md5
        || format!("{:x}", md5::Md5::digest(&bytes)) != meta.md5
        || initial && !attachment::document(ext, &bytes)
    {
        return Err(unavailable());
    }
    Ok(false)
}

pub(super) fn manifest(
    db: &Store,
    dir: &Path,
    selection: &Selection,
    initial: bool,
) -> Result<(String, usize)> {
    file_pickup::validate_path(&db.root.join("exports"), true).map_err(|_| unavailable())?;
    file_pickup::validate_path(dir, true).map_err(|_| unavailable())?;
    let raw = read_file(dir, "messages.json", MAX_DATA)?;
    let doc: Value = parse(&raw)?;
    let mut by_id: BTreeMap<_, _> = selection
        .messages
        .iter()
        .map(|m| (m.id.as_str(), m))
        .collect();
    let first = selection.messages.first().ok_or_else(unavailable)?;
    let last = selection.messages.last().ok_or_else(unavailable)?;
    let since = clock(db, first.timestamp_ms.ok_or_else(unavailable)?)?;
    let before = clock(
        db,
        last.timestamp_ms
            .and_then(|n| n.checked_add(1))
            .ok_or_else(unavailable)?,
    )?;
    if doc["account_id"] != first.account_id
        || doc["conversation_id"] != first.conversation_id
        || doc["selection_mode"] != "message_ids"
        || doc["count"] != by_id.len()
        || doc["selected_message_ids"] != json!(by_id.keys().collect::<Vec<_>>())
        || doc["since"] != since
        || doc["before"] != before
        || doc["cards"] != json!([])
        || doc["missing_attachments"] != json!([])
        || doc["markdown_sha256"] != sha(&read_file(dir, "对话.md", MAX_DATA)?)
    {
        return Err(unavailable());
    }
    let mut ordered = vec![];
    let mut inventory = vec![];
    let mut files = vec![];
    let mut gaps = 0;
    for record in array(&doc, "messages") {
        let msg = by_id.remove(s(record, "id")).ok_or_else(unavailable)?;
        let expected = &selection.messages[ordered.len()];
        // Image IDs can have different lexical and archive order in the same
        // second. An explanation or @ cannot move before the image batch.
        if expected.id != msg.id
            && (expected.kind != MessageKind::Image || msg.kind != MessageKind::Image)
            || record["timestamp_ms"] != json!(msg.timestamp_ms)
            || record["sequence"] != json!(msg.sequence)
            || record["sender_id"] != json!(msg.sender_id)
            || record["sender_name"] != json!(msg.sender_name)
            || record["direction"] != "outgoing"
            || !record["unavailable_reason"].is_null()
            || ["forwarded", "quote", "description", "url"]
                .iter()
                .any(|k| !record[*k].is_null())
        {
            return Err(unavailable());
        }
        if msg.kind == MessageKind::Text {
            if record["kind"] != "text"
                || record["text"] != json!(msg.text)
                || !record["file"].is_null()
                || record["media"] != json!([])
            {
                return Err(unavailable());
            }
        } else {
            let [item] = array(record, "media") else {
                return Err(missing());
            };
            inventory.push(item);
            if msg.kind == MessageKind::Other {
                files.push(item);
            }
            gaps += usize::from(asset(db, dir, msg, record, item, inventory.len(), initial)?);
        }
        ordered.push(msg);
    }
    if !by_id.is_empty()
        || doc["archive_sha256"] != fingerprint(ordered.into_iter())?
        || doc["attachments"] != json!(inventory)
        || doc["files"] != json!(files)
        || doc["incomplete_entries"] != gaps
    {
        return Err(unavailable());
    }
    Ok((sha(&raw), gaps))
}
