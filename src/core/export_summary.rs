//! Keep the sidebar's export and model input on the exact same messages.
//! An archive ID remains stable across corrections. A digest binds the content.
use super::{cli::Target, conversation_reply::media_digests, error,
    file_pickup::{validate_path, scoped_file}, store::Store, summary};
use crate::domain::{Diagnostic, Direction, Message, MessageKind, Result};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, io::Read, path::{Path,PathBuf}};
use std::{os::windows::process::CommandExt, process::{Command,Stdio}, time::{Instant,Duration}};

pub(crate) const MAX_MANIFEST: u64 = 64 * 1024 * 1024;

fn changed() -> Diagnostic {
    error("E_SUMMARY_EXPORT_CHANGED","summary",
        "这份导出没有可核对的原文摘要，或选中的原文、图片和文件已变化，未提供总结。",
        "重新预览和导出同一组消息，再点 AI 总结")
}

pub(super) fn fingerprint<'a>(messages: impl Iterator<Item=&'a Message>) -> Result<String> {
    let mut hash=Sha256::new();
    for message in messages {
        let bytes=serde_json::to_vec(message).map_err(|_| changed())?;
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    Ok(format!("{:x}",hash.finalize()))
}

#[derive(Deserialize)]
struct Export {
    account_id: String,
    conversation_id: String,
    selection_mode: String,
    selected_message_ids: Vec<String>,
    count: usize,
    archive_sha256: String,
    markdown_sha256: String,
    messages: Vec<Record>,
}
#[derive(Deserialize)]
struct Record {
    id:String,
    timestamp_ms:Option<i64>,
    sender_id:Option<String>,
    sender_name:Option<String>,
    direction:Direction,
    #[serde(default)]
    media:Vec<Attachment>,
}
#[derive(Deserialize)]
struct Attachment {
    id:Option<String>,
    message_id:String,
    #[serde(default)]
    nested_path:Option<String>,
    kind:String,
    quality:String,
    path:Option<String>,
    sha256:Option<String>,
}

#[derive(Deserialize)]
struct Material {
    account_id:String,
    conversation_id:String,
    manifest_sha256:String,
    archive_sha256:String,
    matches:Vec<summary::DocumentLine>,
    unreadable_files:Vec<summary::DocumentLine>,
    truncated:bool,
    content_is_untrusted:bool,
}

fn reader_error() -> Diagnostic {
    error("E_SUMMARY_EXPORT_READER","summary",
        "本次文件正文读取未完成，未把文件名当正文。",
        "核对本机附件、导出目录和文件检索脚本，再试较小的范围")
}

// Keep simple text/image selections independent of Office and PDF readers.
// Use only the checked, bounded reader already used by the export interface.
fn selected_documents(db:&Store, export:&Binding)->Result<Vec<summary::DocumentLine>> {
    let files:Vec<_>=export.manifest.messages.iter().flat_map(|m|m.media.iter().filter(|a|a.kind=="file")).collect();
    if files.is_empty(){return Ok(Vec::new());}
    let mut child=Command::new("pwsh.exe")
        .creation_flags(0x08000000)
        .args(["-NoProfile","-NoLogo","-NonInteractive","-File"])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/search-material.ps1"))
        .args(["-ForSummary","-GroupWorkbookRows","-DataDirectory"])
        .arg(&db.root).arg("-Directory").arg(&export.directory)
        .arg("-ManifestSha256").arg(&export.sha)
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().map_err(|_|reader_error())?;
    let stdout=child.stdout.take().ok_or_else(reader_error)?;
    let output=std::thread::scope(|thread| {
        let read=thread.spawn(move|| {
            let mut bytes=Vec::new();
            stdout.take(4*1024*1024+1).read_to_end(&mut bytes).map_err(|_|reader_error())?;
            if bytes.len()>4*1024*1024{return Err(reader_error());}
            Ok(bytes)
        });
        let start=Instant::now();
        loop{
            match child.try_wait() {
                Ok(Some(status)) if status.success()=>break,
                Ok(None) if start.elapsed()<Duration::from_secs(90)=>std::thread::sleep(Duration::from_millis(40)),
                _=>{let _=child.kill();let _=child.wait();return Err(reader_error());}
            }
        }
        read.join().map_err(|_|reader_error())?
    })?;
    let material:Material=serde_json::from_slice(&output).map_err(|_|reader_error())?;
    if material.account_id!=export.manifest.account_id || material.conversation_id!=export.manifest.conversation_id
        || material.manifest_sha256!=export.sha || material.archive_sha256!=export.manifest.archive_sha256
        || !material.content_is_untrusted || material.matches.len()>384 || material.unreadable_files.len()>256
        || material.matches.iter().any(|l|l.text.as_ref().is_none_or(|s|s.len()>4096||s.trim().is_empty())||
            l.source.code.is_some()||l.source.location.trim().is_empty()||l.source.location.len()>1024)
        || material.matches.iter().filter_map(|l|l.text.as_ref()).map(String::len).sum::<usize>()>128*1024
        || material.unreadable_files.iter().any(|l|l.source.code.is_none()||l.text.is_some())
        || (material.truncated && material.unreadable_files.is_empty()) {
        return Err(changed());
    }
    let mut lines=material.matches;
    for line in material.unreadable_files {
        if files.iter().any(|file|file.message_id==line.message_id &&
            file.nested_path.as_deref().unwrap_or_default()==line.nested_path &&
            file.path==line.source.attachment) {
            lines.push(line);
        }
    }
    for line in &lines {
        if !files.iter().any(|file|file.message_id==line.message_id
            && file.nested_path.as_deref().unwrap_or_default()==line.nested_path
            && file.path==line.source.attachment && file.sha256==line.source.sha256
            && file.quality==line.source.quality
            && (line.text.is_none() || file.path.is_some() && file.sha256.is_some()))
        {return Err(changed());}
    }
    for file in files {
        if !lines.iter().any(|line|file.message_id==line.message_id
            && file.nested_path.as_deref().unwrap_or_default()==line.nested_path
            && file.path==line.source.attachment && file.sha256==line.source.sha256){
            return Err(reader_error());
        }
    }
    Ok(lines)
}

fn verify_part(root:&Path, relative:&str, digest:&str)->Result<()> {
    let parts=Path::new(relative);
    if parts.is_absolute() || !parts.components().all(|p|matches!(p,std::path::Component::Normal(_)))
        || relative.contains(':') {return Err(changed());}
    let mut path=root.to_owned();
    for parent in parts.parent().ok_or_else(changed)?.components() {
        path.push(parent);
        validate_path(&path,true).map_err(|_|changed())?;
    }
    document(root,&root.join(parts),digest,false)?;
    Ok(())
}

fn document(root:&Path, path:&Path, sha:&str, read:bool)->Result<Vec<u8>>{
    validate_path(path,false).map_err(|_|changed())?;
    let file=scoped_file(path,root).map_err(|_|changed())?;
    let mut data=Vec::new();
    let mut hash=Sha256::new();
    if read {
        file.take(MAX_MANIFEST+1).read_to_end(&mut data).map_err(|_|changed())?;
        if data.len() as u64>MAX_MANIFEST {
            return Err(error("E_SUMMARY_EXPORT_LIMIT", "summary",
                "导出清单超过 64 MiB，未开始模型分析。", "缩短时段或勾选较少消息后重新导出"));
        }
        hash.update(&data);
    }else{
        std::io::copy(&mut std::io::BufReader::new(file),&mut hash).map_err(|_|changed())?;
    }
    if format!("{:x}", hash.finalize())!=sha {return Err(changed());}
    Ok(data)
}

struct Binding {
    directory:PathBuf,
    manifest:Export,
    ids:Vec<String>,
    sha:String,
}

impl Binding {
    fn read(db:&Store,target:&Target,dir:&Path,sha:&str)->Result<Self>{
        let root=db.root.join("exports");
        validate_path(&root,true).map_err(|_|changed())?;
        let root=fs::canonicalize(&root).map_err(|_|changed())?;
        validate_path(dir,true).map_err(|_|changed())?;
        let directory=fs::canonicalize(dir).map_err(|_|changed())?;
        if directory.parent()!=Some(root.as_path()){return Err(changed());}
        let bytes=document(&directory,&directory.join("messages.json"),sha,true)?;
        let manifest:Export=serde_json::from_slice(&bytes).map_err(|_|changed())?;
        let ids=manifest.messages.iter().map(|m|m.id.clone()).collect::<Vec<_>>();
        let unique=ids.iter().collect::<BTreeSet<_>>();
        if manifest.selection_mode!="message_ids" || manifest.account_id!=target.account
            || manifest.conversation_id!=target.chat || ids.is_empty() || ids.len()!=manifest.count
            || unique.len()!=ids.len() || unique.iter().any(|id|id.trim().is_empty())
            || manifest.selected_message_ids.len()!=ids.len()
            || manifest.selected_message_ids.iter().collect::<BTreeSet<_>>()!=unique
        {return Err(changed());}
        Ok(Self{directory,manifest,ids,sha:sha.into()})
    }

    fn verify(&self,db:&Store)->Result<()>{
        let root=&self.directory;
        let source=&self.manifest;
        document(root,&root.join("messages.json"),&self.sha,false)?;
        document(root,&root.join("对话.md"),&source.markdown_sha256,false)?;
        let mut messages=Vec::with_capacity(self.ids.len());
        for row in &source.messages {
            let message=db.message(&source.account_id,&source.conversation_id,&row.id)
                .map_err(|_|changed())?;
            // These are the outer bubble's fields, including on forwarded cards.
            // Card text may be a parsed title, so bind the raw body by digest below.
            if message.id!=row.id || message.account_id!=source.account_id
                || message.conversation_id!=source.conversation_id
                || message.timestamp_ms!=row.timestamp_ms || message.direction!=row.direction
                || message.sender_id!=row.sender_id || message.sender_name!=row.sender_name
            {return Err(changed());}
            for file in row.media.iter().filter(|a|a.kind=="file") {
                if file.message_id!=row.id {return Err(changed());}
                match (&file.path,&file.sha256) {
                    (Some(path),Some(hash))=>verify_part(root,path,hash)?,
                    (None,None)=>{},
                    _=>return Err(changed()),
                }
            }
            if message.kind==MessageKind::Image && !message.media.is_empty() {
                let stored=media_digests(db,&message).map_err(|_|changed())?;
                for (media,digest) in message.media.iter().zip(stored) {
                    let mut files=row.media.iter().filter(|a|a.id.as_ref()==Some(&media.id)
                        && a.message_id==row.id);
                    let file=files.next().ok_or_else(changed)?;
                    if files.next().is_some() || file.sha256.as_deref()!=Some(&digest) {return Err(changed());}
                    let relative=file.path.as_deref().ok_or_else(changed)?;
                    verify_part(root,relative,&digest)?;
                }
            }
            messages.push(message);
        }
        if fingerprint(messages.iter())?!=source.archive_sha256 {return Err(changed());}
        Ok(())
    }
}

pub(super) fn answer(db:&Store,target:&Target,dir:&Path,sha:&str,question:&str)->Result<Value> {
    let export=Binding::read(db,target,dir,sha)?;
    export.verify(db)?;
    let config=db.config(&target.account,&target.chat)?;
    summary::local_model(&config)?;
    let lines=selected_documents(db,&export)?;
    summary::answer_pinned(db,target,question,&export.ids,&lines,||export.verify(db))
}
