//! Read one exact archive image. The source locator is identity evidence,
//! never a path to open. Only the content-addressed local blob is readable.
use super::{Document, DocumentRequest, Origin, anchor, files};
use crate::{
    core::store::Store,
    domain::{MediaQuality, MessageKind},
};
use sha2::{Digest, Sha256};
use std::{
    io::{Cursor, Read},
    path::{Path, PathBuf},
    time::Duration,
};

const BINDING: &str = "图片消息与媒体记录不一致，未按时间或文件名替代。";
const MISSING: &str = "这条图片消息没有可用的本机副本。";
const CHANGED: &str = "原消息或图片在打开依据后有变化，请重新查看依据。";
const FILE: &str = "图片文件缺失、含链接或不在本机归档媒体目录。";
const LIMIT: &str = "图片超过本机预览的安全尺寸。";
const DECODE: &str = "本机图片格式不支持或内容已损坏。";
type Check<T> = Result<T, &'static str>;

pub(in crate::sidebar) enum ViewItem {
    File(files::Verified),
    Pictures(Gallery),
}

#[derive(PartialEq, Eq)]
struct Proof {
    server: Option<String>,
    message: [u8; 32],
    sha: String,
    quality: MediaQuality,
    derivative: bool,
}

#[derive(Clone)]
pub(in crate::sidebar) struct Slide {
    pub number: usize,
    pub time: String,
    pub details: Option<String>,
    origin: Origin,
    proof: Result<std::sync::Arc<Proof>, String>,
}

pub(in crate::sidebar) struct Gallery {
    pub root: PathBuf,
    pub slides: Vec<Slide>,
    pub index: usize,
}

pub(in crate::sidebar) struct Frame {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
    pub quality: &'static str,
    pub digest: String,
}

pub(super) fn candidates(request: &DocumentRequest, only: Option<usize>) -> Vec<(usize, Origin)> {
    let selected = only.and_then(|i| request.origins.get(i));
    if only.is_some() && selected.is_none_or(|o| !o.image() || o.snapshot()) {
        return vec![];
    }
    request
        .origins
        .iter()
        .enumerate()
        .filter(|(_, o)| {
            o.image()
                && !o.snapshot()
                && selected.is_none_or(|s| {
                    (s.account.as_ref(), s.conversation_id.as_ref())
                        == (o.account.as_ref(), o.conversation_id.as_ref())
                })
        })
        .map(|(i, o)| (i, o.clone()))
        .collect()
}

pub(super) fn prepare(
    root: &Path,
    candidates: Vec<(usize, Origin)>,
    doc: &Document,
    only: Option<usize>,
) -> Option<Gallery> {
    if candidates.is_empty() {
        return None;
    }
    let db = Store::open_read_only(root, Duration::from_millis(350)).ok();
    let index = match only {
        Some(i) => candidates.iter().position(|(j, _)| *j == i)?,
        None => 0,
    };
    let slides = candidates
        .into_iter()
        .map(|(i, origin)| {
            let guide = &doc.sources[i];
            let proof = if guide.image_bound {
                db.as_ref()
                    .ok_or(MISSING)
                    .and_then(|db| proof(db, &origin, guide.database_server_id.clone()))
                    .map(std::sync::Arc::new)
                    .map_err(str::to_owned)
            } else {
                Err(guide.problem.clone().unwrap_or_else(|| BINDING.to_owned()))
            };
            let time = origin
                .outer_timestamp_ms
                .and_then(super::china_time)
                .map(|s| s[5..19].to_owned())
                .unwrap_or_default();
            Slide {
                number: i + 1,
                time,
                origin,
                proof,
                details: only.map(|_| guide.text.clone()),
            }
        })
        .collect();
    Some(Gallery {
        root: root.to_owned(),
        slides,
        index,
    })
}

fn proof(db: &Store, origin: &Origin, server: Option<String>) -> Check<Proof> {
    let (account, chat, id) = origin.key().ok_or(BINDING)?;
    let message = db.message(account, chat, id).map_err(|_| CHANGED)?;
    if message.kind != MessageKind::Image
        || origin.path().is_some()
        || origin.snapshot()
        || (
            message.account_id.as_str(),
            message.conversation_id.as_str(),
            message.id.as_str(),
        ) != (account, chat, id)
        || message.timestamp_ms != origin.outer_timestamp_ms
        || message.sender_id != origin.outer_sender_id
        || origin.body(&message).is_err()
    {
        return Err(BINDING);
    }
    let cfg = db.source_config().map_err(|_| BINDING)?;
    if anchor::indexed_server_id(&cfg, &message)? != server {
        return Err(CHANGED);
    }
    let [reference] = message.media.as_slice() else {
        return Err(if message.media.is_empty() {
            MISSING
        } else {
            BINDING
        });
    };
    let records = db.media(account, chat, Some(id)).map_err(|_| BINDING)?;
    let [record] = records.as_slice() else {
        return Err(if records.is_empty() { MISSING } else { BINDING });
    };
    // Store::media returns the two JSON references, not the SQL key.
    let stored_id: String = db
        .conn
        .query_row(
            "SELECT id FROM media WHERE account=?1 AND conversation=?2 AND message=?3",
            rusqlite::params![account, chat, id],
            |r| r.get(0),
        )
        .map_err(|_| BINDING)?;
    if reference.id.trim().is_empty()
        || reference.locator.trim().is_empty()
        || stored_id != reference.id
        || record.source.id != reference.id
        || record.media.id != reference.id
        || record.source.locator != reference.locator
        || record.media.locator != reference.locator
        || record.media.quality != reference.quality
        || record.message_id != id
    {
        return Err(BINDING);
    }
    if reference.quality == MediaQuality::Missing {
        return Err(MISSING);
    }
    let path = record.path.as_deref().ok_or(MISSING)?;
    let sha = path.file_name().and_then(|s| s.to_str()).ok_or(FILE)?;
    if sha.len() != 64
        || !sha.bytes().all(|b| b.is_ascii_hexdigit())
        || path != db.root.join("media").join(sha)
    {
        return Err(FILE);
    }
    if !origin.media_sha256.is_empty()
        && (origin.media_sha256.len() != 1 || !sha.eq_ignore_ascii_case(&origin.media_sha256[0]))
    {
        return Err(BINDING);
    }
    let digest = Sha256::digest(serde_json::to_vec(&message).map_err(|_| BINDING)?).into();
    Ok(Proof {
        server,
        message: digest,
        sha: sha.into(),
        quality: reference.quality.clone(),
        derivative: record
            .container
            .as_ref()
            .is_some_and(|c| c.readable_is_derivative),
    })
}

impl Slide {
    pub fn load(&self, root: &Path) -> Result<Frame, String> {
        let expected = self.proof.as_ref().map_err(Clone::clone)?;
        let db = Store::open_read_only(root, Duration::from_millis(350)).map_err(|_| MISSING)?;
        if &proof(&db, &self.origin, expected.server.clone())? != expected.as_ref() {
            return Err(CHANGED.into());
        }
        let dir = db.root.join("media");
        let _root = files::pin(root, true).map_err(|_| FILE)?;
        let _dir = files::pin(&dir, true).map_err(|_| FILE)?;
        let file = files::pin(&dir.join(&expected.sha), false).map_err(|_| FILE)?;
        let len = file.metadata().map_err(|_| FILE)?.len();
        if len == 0 || len > 64 * 1024 * 1024 {
            return Err(LIMIT.into());
        }
        let mut bytes = Vec::with_capacity(len as usize);
        file.take(len + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| FILE)?;
        if bytes.len() as u64 != len || format!("{:x}", Sha256::digest(&bytes)) != expected.sha {
            return Err("图片 SHA-256 与归档记录不一致，未显示此副本。".into());
        }
        let mut reader = image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|_| DECODE)?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(16384);
        limits.max_image_height = Some(16384);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        use image::ImageDecoder;
        let decoder = reader.into_decoder().map_err(|_| DECODE)?;
        let (w, h) = decoder.dimensions();
        if w == 0
            || h == 0
            || u64::from(w) * u64::from(h) > 24_000_000
            || decoder.total_bytes() > 128 * 1024 * 1024
        {
            return Err(LIMIT.into());
        }
        let mut pixels = image::DynamicImage::from_decoder(decoder)
            .map_err(|_| DECODE)?
            .into_rgba8()
            .into_raw();
        // Win32 top-down BGRX, composited onto white.
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            let alpha = u16::from(pixel[3]);
            if alpha != 255 {
                for channel in &mut pixel[..3] {
                    *channel = (255 - (255 - u16::from(*channel)) * alpha / 255) as u8;
                }
                pixel[3] = 255;
            }
        }
        if &proof(&db, &self.origin, expected.server.clone())? != expected.as_ref() {
            return Err(CHANGED.into());
        }
        let quality = match (&expected.quality, expected.derivative) {
            (MediaQuality::Thumbnail, _) => "缩略图，非原图",
            (_, true) => "可读派生图，非原图",
            (MediaQuality::Original, false) => "归档标记原件",
            (MediaQuality::Unverified, false) => "本机图片，原件质量未核实",
            (MediaQuality::Missing, _) => return Err(MISSING.into()),
        };
        Ok(Frame {
            width: w as i32,
            height: h as i32,
            pixels,
            quality,
            digest: expected.sha.clone(),
        })
    }
}
