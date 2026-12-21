//! Separate durable ownership, local execution and the first network submission.
//! This module only saves response references. Chat ZIPs and private work drafts
//! stay in their existing directories, never in a second plaintext cache.
use super::*;
use crate::core::store::{key, sql_error};
use std::io::Read;

const CONTROL_REVISION: &str = "pickup_control_revision";
const PAUSED_REVISION: &str = "pickup_paused_revision";
pub(super) const LAST_POLL: &str = "pickup_last_poll";
pub(super) const POLL_ERROR: &str = "pickup_poll_error";

#[derive(Deserialize, Serialize)]
pub(super) struct Execution {
    id: String,
    at: i64,
    answer: Option<StoredResponse>,
    #[serde(default)]
    needs_review: bool,
    #[serde(default)]
    agenda: agenda::DataUse,
}

#[derive(Serialize, Deserialize)]
enum StoredResponse {
    Text(String),
    Document(Document),
    Generated {
        name: String,
        path: PathBuf,
        sha256: String,
    },
}

fn artifact_error() -> crate::domain::Diagnostic {
    error(
        "E_PICKUP_ARTIFACT_CHANGED",
        "pickup",
        "生成的文件已更改、失效或超过 25 MiB，未发出。",
        "请在电脑上核对原件。",
    )
}

fn generated_file(db: &Store, path: &std::path::Path, name: &str, wanted: &str) -> Result<Vec<u8>> {
    let parent = path.parent().ok_or_else(artifact_error)?;
    if parent.file_name().is_some_and(|folder| folder == "附件") {
        return agenda::attachment_bytes(db, path, name, wanted);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    let directory = match ext {
        "txt" => db.root.join("agenda/工作底稿"),
        "zip" => db.root.join("exports"),
        _ => return Err(artifact_error()),
    };
    for part in directory.ancestors().take_while(|p| *p != db.root) {
        file_pickup::validate_path(part, true).map_err(|_| artifact_error())?;
    }
    let base = std::fs::canonicalize(directory).map_err(|_| artifact_error())?;
    if std::fs::canonicalize(parent).map_err(|_| artifact_error())? != base {
        return Err(artifact_error());
    }
    file_pickup::validate_path(path, false).map_err(|_| artifact_error())?;
    let mut buf = Vec::new();
    const MAX: u64 = 25 * 1024 * 1024;
    file_pickup::scoped_file(path, &base)
        .map_err(|_| artifact_error())?
        .take(MAX + 1)
        .read_to_end(&mut buf)
        .map_err(|_| artifact_error())?;
    if buf.is_empty() || buf.len() as u64 > MAX || format!("{:x}", Sha256::digest(&buf)) != wanted {
        return Err(artifact_error());
    }
    Ok(buf)
}

impl StoredResponse {
    fn freeze(reply: Response, roots: &[PathBuf]) -> Self {
        match reply {
            Response::Text(text) => Self::Text(text),
            Response::File(mut document) => {
                if !document.pinned() && !document.pin_choice(roots) {
                    return Self::Text(artifact_error().message);
                }
                Self::Document(document)
            }
            Response::Prepared { name, path, bytes } => Self::Generated {
                name,
                path,
                sha256: format!("{:x}", Sha256::digest(bytes)),
            },
        }
    }

    fn response(&self, db: &Store) -> Result<Response> {
        Ok(match self {
            Self::Text(text) => Response::Text(text.clone()),
            Self::Document(doc) => Response::File(doc.clone()),
            Self::Generated { name, path, sha256 } => Response::Prepared {
                name: name.clone(),
                bytes: generated_file(db, path, name, sha256)?,
                path: path.clone(),
            },
        })
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Signal {
    pub(super) mode: String,
    at: i64,
    pub(super) revision: String,
}
impl Signal {
    pub(super) fn read(db: &Store) -> Result<Self> {
        let (mode, revision): (String, String) = db
            .conn
            .query_row(
                "SELECT COALESCE((SELECT value FROM state WHERE key=?1),'running'),
             COALESCE((SELECT value FROM state WHERE key=?2),'')",
                [CONTROL, CONTROL_REVISION],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(sql_error)?;
        let at = revision
            .split(':')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        Ok(Self { mode, at, revision })
    }

    pub(super) fn issue(db: &Store, mode: &str) -> Result<()> {
        let stamp = format!(
            "{}:{:016x}",
            crate::domain::now_ms(),
            getrandom::u64().map_err(|_| weixin::failure("E_PICKUP_STATE"))?
        );
        let tx = db.conn.unchecked_transaction().map_err(sql_error)?;
        db.set_state(CONTROL, mode)?;
        db.set_state(CONTROL_REVISION, &stamp)?;
        tx.commit().map_err(sql_error)
    }

    pub(super) fn interrupted(&self, db: &Store, stop: &AtomicBool) -> Result<bool> {
        Ok(stop.load(Ordering::Relaxed) || *self != Self::read(db)?)
    }
    pub(super) fn floor(&self, started: i64) -> i64 {
        started.max(self.at.saturating_add(1))
    }
    pub(super) fn acknowledged(&self, db: &Store) -> Result<bool> {
        Ok(self.mode == "paused" && db.state(PAUSED_REVISION)?.as_ref() == Some(&self.revision))
    }
    pub(super) fn acknowledge_pause(&self, db: &Store) -> Result<()> {
        if self.mode == "paused" && !self.acknowledged(db)? {
            db.set_state(PAUSED_REVISION, &self.revision)?;
        }
        Ok(())
    }
}

impl Session {
    pub(super) fn execution_status(&self) -> Option<&'static str> {
        self.execution.as_ref().map(|step| {
            if step.needs_review {
                "review"
            } else if step.answer.is_some() {
                "prepared"
            } else {
                "started"
            }
        })
    }
    fn pending_id(&self, account: &Account, access: Option<&agenda::Access>) -> Result<String> {
        let input = self
            .pending
            .front()
            .ok_or_else(|| weixin::failure("E_PICKUP_STATE"))?;
        // A channel-local message number alone cannot authenticate an unrelated
        // native event. Only a verified relay may propagate this canonical id.
        let original = key(&[
            "ilink",
            &account.ilink_bot_id,
            &account.ilink_user_id,
            &input.id,
        ]);
        let owner = access
            .map(agenda::Access::account)
            .unwrap_or(&account.ilink_user_id);
        filehelper::request_key(owner, &original).ok_or_else(|| weixin::failure("E_PICKUP_STATE"))
    }

    fn claim(&mut self, db: &Store, id: &str) -> Result<bool> {
        if let Some(step) = &self.execution {
            if step.id != id {
                return Err(weixin::failure("E_PICKUP_STATE"));
            }
            return Ok(true);
        }
        self.execution = Some(Execution {
            id: id.into(),
            at: crate::domain::now_ms(),
            answer: None,
            needs_review: false,
            agenda: agenda::DataUse::None,
        });
        if filehelper::claim_request(db, id, None, || self.save(db))? {
            return Ok(true);
        }
        self.execution = None;
        let duplicate = self
            .pending
            .pop_front()
            .ok_or_else(|| weixin::failure("E_PICKUP_STATE"))?;
        self.processed.extend(duplicate.identities().cloned());
        while self.processed.len() > 20_000 {
            self.processed.pop_front();
        }
        self.ignored = self.ignored.saturating_add(1);
        self.save(db)?;
        Ok(false)
    }

    pub(super) fn execute_once(
        &mut self,
        db: &Store,
        account: &Account,
        roots: &[PathBuf],
        access: Option<&agenda::Access>,
    ) -> Result<Option<Response>> {
        let id = self.pending_id(account, access)?;
        let resumed = self.execution.is_some();
        if !self.claim(db, &id)? {
            return Ok(None);
        }
        if !resumed {
            let text = self.pending.front().expect("claimed").text.clone();
            // A composite view may omit a paused project. Track the
            // scopes actually rendered, including on a post-restart retry.
            let _ = self.agenda.take_view_use();
            let mut data_use = self.agenda.data_use(&text, access);
            let outcome = self.dispatch(db, roots, &text, access, true);
            if let Some(rendered) = self.agenda.take_view_use() {
                data_use = rendered;
            }
            let step = self.execution.as_mut().expect("claimed");
            step.agenda = if outcome.is_ok() {
                data_use
            } else {
                agenda::DataUse::None
            };
            step.needs_review = outcome
                .as_ref()
                .is_err_and(|d| d.code == "E_OWNER_WRITE_UNVERIFIED");
            step.answer = Some(StoredResponse::freeze(
                outcome.unwrap_or_else(|d| Response::Text(d.message)),
                roots,
            ));
            self.save(db)?;
        } else if self.execution.as_ref().is_some_and(|s| s.answer.is_none()) {
            // A process died between admission and saving the local response.
            // Neither the absence of an answer nor a pause permits replaying a write.
            let step = self.execution.as_mut().expect("claimed");
            step.needs_review = true;
            step.answer = Some(StoredResponse::Text(
                "上次处理意外中断，本地结果待核对。未重复执行，请先查项目或底稿。".into(),
            ));
            self.options.clear();
            self.previous_query.clear();
            self.agenda = agenda::Cursor::default();
            self.save(db)?;
        }
        let step = self.execution.as_ref().expect("claimed");
        if step.needs_review && self.review_id.as_ref() != Some(&step.id) {
            self.review_id = Some(step.id.clone());
            self.review_at = Some(step.at);
            self.save(db)?;
        }
        let result = step
            .answer
            .as_ref()
            .ok_or_else(|| weixin::failure("E_PICKUP_STATE"))?;
        Ok(Some(
            result
                .response(db)
                .unwrap_or_else(|d| Response::Text(d.message)),
        ))
    }
    pub(super) fn data_use(&self) -> agenda::DataUse {
        self.execution
            .as_ref()
            .map(|s| s.agenda.clone())
            .unwrap_or_default()
    }
    pub(super) fn authorized(
        &self,
        db: &Store,
        account: &Account,
        roots: &[PathBuf],
        used: &agenda::DataUse,
    ) -> Result<bool> {
        let grant = agenda::load_access(db, account)?;
        if self.permission_id
            != grant
                .as_ref()
                .map(|a| a.revision.as_str())
                .unwrap_or_default()
            || scopes(db)? != roots
        {
            return Ok(false);
        }
        if matches!(used, agenda::DataUse::None) {
            return Ok(true);
        }
        if let Some(scope) = grant {
            return Ok(scope.recheck(db, used).is_ok());
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TestRoot(PathBuf);
    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fixture() -> (TestRoot, Store, Account, Session, Vec<PathBuf>) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp/tests")
            .join(format!("owner-exec-{:016x}", getrandom::u64().unwrap()));
        let guard = TestRoot(root.clone());
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs/DAY11图形原理.md"), "选定的原件").unwrap();
        let db = Store::open(&root).unwrap();
        let roots = file_pickup::approved_roots(&[root.join("docs")]).unwrap();
        db.set_state(ROOTS, &encode(&roots).unwrap()).unwrap();
        let account:Account = serde_json::from_value(json!({"ilink_bot_id":"bot","ilink_user_id":"owner","token":"dummy","base":"https://invalid.example"})).unwrap();
        let mut state = load_session(&db, &account).unwrap();
        state.bind_roots(&roots);
        state.pending.push_back(serde_json::from_value(json!({
            "id":"1234","text":"把DAY11图形原理的文稿发给我","context":"fixture","sequence":"seq:2345"
        })).unwrap());
        state.save(&db).unwrap();
        (guard, db, account, state, roots)
    }

    #[test]
    fn restart_preserves_pending_output_but_never_reruns_a_claimed_operation() {
        let (_tmp, db, who, mut session, roots) = fixture();
        let id = session.pending_id(&who, None).unwrap();
        assert!(session.claim(&db, &id).unwrap());
        let mut recovered = load_session(&db, &who).unwrap();
        let Some(Response::Text(text)) = recovered.execute_once(&db, &who, &roots, None).unwrap()
        else {
            panic!()
        };
        assert!(text.contains("未重复执行"));
        assert_eq!(recovered.review_id.as_deref(), Some(id.as_str()));
        assert_eq!(
            load_session(&db, &who).unwrap().execution_status(),
            Some("review")
        );
        let incoming = recovered.pending.pop_front().unwrap();
        recovered.admit(&who, &incoming, ItemKind::Text);
        recovered.save(&db).unwrap();
        let mut restart = load_session(&db, &who).unwrap();
        assert!(restart.recover());
        assert!(restart.execution.is_none());
        assert!(restart.pending.is_empty());
        assert_eq!(restart.unknown_count, 1);
        // Emulate a retry after eviction from the legacy bounded dedup list.
        restart.processed.clear();
        restart.pending.push_back(incoming);
        assert!(
            restart
                .execute_once(&db, &who, &roots, None)
                .unwrap()
                .is_none()
        );
        assert!(restart.pending.is_empty());
        assert_eq!(restart.unknown_count, 1);
    }

    #[test]
    fn prepared_file_is_bound_by_digest_and_authorization_after_pause() {
        let (_tmp, db, who, mut session, roots) = fixture();
        let response = session
            .execute_once(&db, &who, &roots, None)
            .unwrap()
            .unwrap();
        let (name, bytes) = response.attachment(&roots).unwrap();
        assert_eq!(bytes, "选定的原件".as_bytes());
        let mut state = load_session(&db, &who).unwrap();
        assert_eq!(state.execution_status(), Some("prepared"));
        assert!(
            state
                .authorized(&db, &who, &roots, &state.data_use())
                .unwrap()
        );
        fs::write(roots[0].join(name), "相同路径的其他材料").unwrap();
        let resumed = state
            .execute_once(&db, &who, &roots, None)
            .unwrap()
            .unwrap();
        assert!(resumed.attachment(&roots).is_err());
        let different = std::fs::canonicalize(&db.root).unwrap();
        db.set_state(ROOTS, &encode(&vec![different.clone()]).unwrap())
            .unwrap();
        assert!(
            !state
                .authorized(&db, &who, &roots, &state.data_use())
                .unwrap()
        );
        assert!(state.bind_roots(&[different]));
        assert!(state.execution.is_none() && state.pending.is_empty());
    }

    #[test]
    fn generated_draft_is_not_regenerated_after_first_write() {
        let (_tmp, db, _, _, roots) = fixture();
        let dir = db.root.join("agenda/工作底稿");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("report.txt");
        let bytes = b"generated report".to_vec();
        fs::write(&file, &bytes).unwrap();
        let frozen = StoredResponse::freeze(
            Response::Prepared {
                name: "report.txt".into(),
                path: file.clone(),
                bytes: bytes.clone(),
            },
            &roots,
        );
        let ready: StoredResponse =
            serde_json::from_slice(&serde_json::to_vec(&frozen).unwrap()).unwrap();
        assert_eq!(
            ready.response(&db).unwrap().attachment(&roots).unwrap().1,
            bytes
        );
        fs::write(&file, b"changed by owner").unwrap();
        assert!(ready.response(&db).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"changed by owner");
        let outside = db.root.join("docs/export.zip");
        fs::write(&outside, &bytes).unwrap();
        assert!(generated_file(&db, &outside, "export.zip", &format!("{:x}", Sha256::digest(&bytes))).is_err());
    }

    #[test]
    fn pause_resume_during_one_poll_invalidates_its_result_and_sets_a_new_floor() {
        let (_tmp, db, _, _, _) = fixture();
        let stop = AtomicBool::new(false);
        let original = Signal::read(&db).unwrap();
        Signal::issue(&db, "paused").unwrap();
        let paused = Signal::read(&db).unwrap();
        assert!(original.interrupted(&db, &stop).unwrap());
        assert!(!paused.acknowledged(&db).unwrap());
        paused.acknowledge_pause(&db).unwrap();
        assert!(paused.acknowledged(&db).unwrap());
        Signal::issue(&db, "running").unwrap();
        let current = Signal::read(&db).unwrap();
        assert!(original.interrupted(&db, &stop).unwrap());
        assert!(!current.interrupted(&db, &stop).unwrap());
        assert!(current.floor(1) > paused.at);
        Signal::issue(&db, "stopping").unwrap();
        assert!(current.interrupted(&db, &stop).unwrap());
    }
}
