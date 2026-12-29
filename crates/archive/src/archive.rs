//! Transactional CF v1 archive. Rejected reads change diagnostics only.
use crate::{
    error::{ArchiveError, Result},
    model::*,
    schema,
};
pub use armillary_model::stable_session_id;
use armillary_model::{CopiesShown, COPIES_SHOWN};
use rusqlite::{params, Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    cell::OnceCell,
    collections::{BTreeSet, HashMap},
    path::Path,
    sync::{atomic::AtomicUsize, Mutex},
    time::{Duration, Instant},
};

mod search;
mod search_refresh;
pub use search::{SearchHits, SessionHead};
pub use search_refresh::ImportGuard;

/// Private-use sentinels that wrap a hit inside an FTS snippet. Source text can legitimately
/// contain any markup (including `<mark>`), so highlighting never uses markup.
pub const HIT_START: char = '\u{E000}';
pub const HIT_END: char = '\u{E001}';

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HitKind {
    Message,
    Tool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub session_id: String,
    pub message_id: String,
    pub seq: u32,
    pub block_index: u32,
    pub kind: HitKind,
    pub snippet: String,
    pub score: f64,
    pub at: Option<i64>,
}
#[derive(Debug, Clone, Default)]
pub struct SessionFilter {
    pub agent: Option<String>,
    pub project: Option<String>,
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub status: Option<String>,
    pub model: Option<String>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}
#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    pub agent: Option<String>,
    pub project: Option<String>,
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}
/// Smallest and largest message time of one session (Unix ms). These are activity times, not an
/// end: `None` means no message of the session has a known time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionActivity {
    pub first_at: Option<i64>,
    pub last_at: Option<i64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Project {
    pub root: String,
    pub sessions: u32,
}
/// More than the import has, so that none is prepared twice in a run.
const KEPT_STATEMENTS: usize = 96;
/// Longest first-prompt text `first_user_texts` returns (in characters).
pub const FIRST_TEXT_MAX_CHARS: usize = 4096;
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: u64,
    pub limit: u32,
    pub offset: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveStats {
    pub agents: u64,
    pub installs: u64,
    pub sessions: u64,
    pub messages: u64,
    pub tool_calls: u64,
    pub search_rows: u64,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportOutcome {
    pub applied: bool,
    pub sessions: u64,
    pub reason: Option<String>,
    /// The sessions that did not come in, when the reason is `conflicting_sequence`.
    pub refused: Vec<String>,
}
pub struct Archive {
    conn: Mutex<Connection>,
    imports: AtomicUsize,
}
impl Archive {
    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_file(path, true)
    }
    fn open_file(path: &Path, create: bool) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let mut options = std::fs::OpenOptions::new();
            options
                .read(true)
                .write(true)
                .create(create)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW);
            let file = options
                .open(path)
                .map_err(|e| ArchiveError::Invalid(format!("archive file: {e}")))?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|e| ArchiveError::Invalid(e.to_string()))?;
        }
        if create {
            Self::init(Connection::open(path)?)
        } else {
            use rusqlite::OpenFlags;
            Self::init(Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )?)
        }
    }
    /// Replace the in-memory fallback only after the existing file opens successfully.
    pub fn retry_open(&self, path: &Path) -> Result<()> {
        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if guard.path().is_some_and(|p| !p.is_empty()) {
            return invalid("the archive is already open");
        }
        let reopened = Self::open_file(path, false)?;
        *guard = reopened.conn.into_inner().unwrap_or_else(|e| e.into_inner());
        Ok(())
    }
    /// Delete archive and reset (R2-REV-3): close the database file, delete it with its -wal,
    /// -shm and -journal files, and open a new empty archive at the same path. Runs under the
    /// connection lock, so every holder of this handle sees either the old or the new archive and
    /// none of the old content survives on disk.
    pub fn reset_to_empty(&self, path: &Path) -> Result<()> {
        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let placeholder = Connection::open_in_memory()?;
        let old = std::mem::replace(&mut *guard, placeholder);
        // Checkpoint first so closing cannot leave a -wal behind; a failure here is not fatal
        // because the files are deleted next anyway.
        let _ = old.pragma_update(None, "wal_checkpoint", "TRUNCATE");
        old.close().map_err(|(_, e)| ArchiveError::Sqlite(e))?;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut name = path.as_os_str().to_os_string();
            name.push(suffix);
            match std::fs::remove_file(std::path::PathBuf::from(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(ArchiveError::Invalid(format!("could not remove the archive file: {e}"))),
            }
        }
        let fresh = Self::open(path)?;
        *guard = fresh.conn.into_inner().unwrap_or_else(|e| e.into_inner());
        Ok(())
    }
    fn init(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", true)?;
        use_wal(&conn)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(search_refresh::LOG_FILE)?;
        conn.set_prepared_statement_cache_capacity(KEPT_STATEMENTS);
        let version: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > schema::LATEST_VERSION {
            return Err(ArchiveError::Invalid(
                "archive schema is newer than this build".into(),
            ));
        }
        if version < schema::LATEST_VERSION {
            let tx = writing(&mut conn)?;
            // Another copy of the app may have made the tables while this one waited.
            let version = schema::current_version(&tx)?;
            for v in version + 1..=schema::LATEST_VERSION {
                schema::migrate(&tx, v)?;
                // The v1 tables are moved aside by migration 2 and copied over once, right after it.
                if v == 2 {
                    migrate_legacy(&tx)?;
                }
            }
            schema::set_version(&tx, schema::LATEST_VERSION)?;
            tx.commit()?;
        }
        // The adapter whose source a diagnostic is about, so that a run over some agents can drop the old notices of
        // those agents only. A source key does not tell it. The column can be empty and the version stays, so
        // released versions still open the archive and add their own diagnostics to it.
        let adapter = "SELECT 1 FROM pragma_table_info('import_diagnostics') WHERE name='adapter_id'";
        if !conn.prepare(adapter)?.exists([])? {
            let tx = writing(&mut conn)?;
            // Another copy of the app may have added it while this one waited.
            if !tx.prepare(adapter)?.exists([])? {
                tx.execute_batch("ALTER TABLE import_diagnostics ADD COLUMN adapter_id TEXT")?;
            }
            tx.commit()?;
        }
        // Also fill once on archives where an earlier build already made read_again.
        let read_again = "SELECT count(*)=2 FROM sqlite_master WHERE type='table'
                          AND name IN ('read_again','unchecked_sources')";
        if !conn.query_row(read_again, [], |r| r.get::<_, bool>(0))? {
            let tx = writing(&mut conn)?;
            if !tx.query_row(read_again, [], |r| r.get::<_, bool>(0))? {
                tx.execute_batch(schema::READ_AGAIN)?;
            }
            tx.commit()?;
        }
        if older_writer_seen(&conn)? {
            let tx = writing(&mut conn)?;
            queue_copies_of_older_writes(&tx)?;
            tx.commit()?;
        }
        // Older builds name the message columns on insert. Their rows remain ordinary history.
        let restored = "SELECT 1 FROM pragma_table_info('messages') WHERE name='restored'";
        if !conn.prepare(restored)?.exists([])? {
            let tx = writing(&mut conn)?;
            if !tx.prepare(restored)?.exists([])? {
                tx.execute_batch("ALTER TABLE messages ADD COLUMN restored INTEGER NOT NULL DEFAULT 0;
                    CREATE INDEX IF NOT EXISTS idx_source_sessions_session ON source_sessions(session_id);
                    CREATE INDEX idx_restored ON messages(session_id) WHERE restored=1;")?;
            }
            tx.commit()?;
        }
        // The list of sessions, and the first and last time of each, without reading records and messages. Made once
        // for an older archive. Released versions keep both up to date too. If the disk is nearly full or another
        // copy of the app writes, a later start tries again: without them the list is only slower.
        if !conn.query_row(schema::HAS_LIST_INDEXES, [], |r| r.get::<_, bool>(0))?
            && search_refresh::free_space(&conn).is_none_or(|free| free > search_refresh::FREE_SPACE)
        {
            let _ = conn.execute_batch(schema::LIST_INDEXES);
        }
        Ok(Self {
            conn: Mutex::new(conn),
            imports: AtomicUsize::new(0),
        })
    }
    pub fn schema_version(&self) -> Result<u32> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }
    pub fn register_agent(&self, agent: &Agent) -> Result<()> {
        if agent.id.is_empty() {
            return invalid("agent id is empty");
        }
        self.conn.lock().unwrap().execute("INSERT INTO agents(id,name,vendor,family,kind) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET name=excluded.name,vendor=excluded.vendor,family=excluded.family,kind=excluded.kind WHERE (name,vendor,family,kind) IS NOT (excluded.name,excluded.vendor,excluded.family,excluded.kind)",params![agent.id,agent.name,agent.vendor,agent.family,agent.kind])?;
        Ok(())
    }
    pub fn register_install(&self, install: &Install) -> Result<()> {
        if install.id.is_empty() || install.profile_id.is_empty() {
            return invalid("installation id or profile is empty");
        }
        self.conn.lock().unwrap().execute("INSERT INTO installs(id,agent_id,payload) VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET payload=excluded.payload",params![install.id,install.agent_id,serde_json::to_string(install)?])?;
        Ok(())
    }
    pub fn agents(&self) -> Result<Vec<Agent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id,name,vendor,family,kind FROM agents ORDER BY id")?;
        let out = stmt
            .query_map([], |r| {
                Ok(Agent {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    vendor: r.get(2)?,
                    family: r.get(3)?,
                    kind: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(out)
    }
    pub fn import_batch(&self, batch: &ImportBatch) -> Result<ImportOutcome> {
        let key = batch.source.key();
        let mut conn = self.conn.lock().unwrap();
        let tx = writing(&mut conn)?;
        // An older version can write while this archive is open. Act on its notes
        // before this batch replaces the checkpoint and removes the note.
        if older_writer_seen(&tx)? {
            queue_copies_of_older_writes(&tx)?;
        }
        // Only a complete snapshot spends the request, even if refused. A failed read
        // can be tried on the next scan, and a database failure rolls back the request.
        // A refused copy that would have had a document of its own keeps the request, so
        // that its words are not forgotten and the file is named until it can come in.
        let again = batch.read_status == ReadStatus::Complete
            && matches!(batch.mode, ImportMode::Snapshot)
            && is_read_again(&tx, &key)?;
        if again {
            tx.run("DELETE FROM read_again WHERE source_key=?1", params![key])?;
            tx.execute_batch("SAVEPOINT reread")?;
        }
        // A conflict discovered during insertion must survive rollback.
        let mut notice = None;
        let result = Self::apply_batch(&tx, batch, Pass { again, ..Pass::default() }, &mut notice);
        let refused = match &result {
            Ok(outcome) => outcome.reason.as_deref() == Some("conflicting_sequence"),
            Err(_) => notice.is_some(),
        };
        let ask_again = again && refused && keeps_branches(&batch.source);
        if let Err(e) = &result {
            let rejected = notice.unwrap_or_else(|| ImportDiagnostic {
                source_key: key,
                code: "rejected".into(),
                message: e.to_string(),
                retryable: false,
            });
            if again && matches!(e, ArchiveError::Invalid(_)) {
                tx.execute_batch("ROLLBACK TO reread")?;
                if ask_again {
                    request_reading(&tx, &batch.source.key())?;
                }
                diagnostic(&tx, &batch.source.adapter_id, &rejected)?;
                tx.commit()?;
            } else {
                drop(tx);
                diagnostic(&conn, &batch.source.adapter_id, &rejected)?;
            }
        } else {
            if ask_again {
                request_reading(&tx, &batch.source.key())?;
            }
            tx.commit()?;
        }
        result
    }
    fn apply_batch(
        tx: &Transaction<'_>,
        batch: &ImportBatch,
        pass: Pass<'_>,
        notice: &mut Option<ImportDiagnostic>,
    ) -> Result<ImportOutcome> {
        let key = batch.source.key();
        let again = pass.again;
        for d in &batch.diagnostics {
            if d.source_key != key {
                return invalid("diagnostic source does not match batch");
            }
            if d.code != COPIES_SHOWN {
                diagnostic(tx, &batch.source.adapter_id, d)?;
            }
        }
        if batch.read_status != ReadStatus::Complete {
            diagnostic(
                tx,
                &batch.source.adapter_id,
                &ImportDiagnostic {
                    source_key: key,
                    code: "incomplete".into(),
                    message: "read did not produce a complete batch; accepted data preserved"
                        .into(),
                    retryable: true,
                },
            )?;
            return Ok(ImportOutcome {
                reason: Some("incomplete".into()),
                ..Default::default()
            });
        }
        validate_batch(batch)?;
        let dated = with_task_times(tx, batch)?;
        // A growing fork child read without its parent is merged with what is stored, see the guard below.
        let merged_batch: ImportBatch;
        let mut fork_merged: BTreeSet<String> = BTreeSet::new();
        let mut batch = dated.as_ref().unwrap_or(batch);
        let (left_out, other_words) = without_taken_back(tx, batch)?;
        if let Some(without) = &left_out {
            batch = without;
        }
        let prior: Option<(String, bool)> = tx
            .one(
                "SELECT provenance,tombstoned FROM sources WHERE source_key=?1",
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let mut replay = false;
        let mut new_generation = false;
        let mut newer_reading = false;
        if let Some((payload, tombstoned)) = &prior {
            let old: SourceProvenance = serde_json::from_str(payload)?;
            let p = &batch.source;
            let stale = p.generation < old.generation
                || (p.generation == old.generation
                    && p.checkpoint.revision < old.checkpoint.revision);
            let same_revision =
                p.generation == old.generation && p.checkpoint.revision == old.checkpoint.revision;
            if stale || (*tombstoned && p.generation <= old.generation) {
                diagnostic(tx,&batch.source.adapter_id,&ImportDiagnostic{source_key:key,code:"stale".into(),message:"older generation/revision or deleted source replay; accepted data preserved".into(),retryable:false})?;
                return Ok(ImportOutcome {
                    reason: Some("stale".into()),
                    ..Default::default()
                });
            }
            if let Some(merge) = merge_growing_fork(tx, &key, batch, Some(old.generation))? {
                match merge {
                    ForkMerge::Merged(merged, sessions) => {
                        fork_merged = sessions;
                        merged_batch = merged;
                        batch = &merged_batch;
                    }
                    ForkMerge::Refused(reason) => return Ok(shorter_fork(reason)),
                }
            }
            if same_revision {
                if p.checkpoint != old.checkpoint || p.file_identity != old.file_identity {
                    return invalid("conflicting batch at the same generation/revision");
                }
                // Idempotent replay cannot smuggle content or a live mutation
                // under a checkpoint accepted from a different payload.
                let waiting = if pass.waiting { BTreeSet::new() } else { left_out_before(tx, &key, batch, &old)? };
                if !waiting.is_empty() {
                    // The rest is a replay. Only what did not fit is tried again.
                    let rest = only(batch, |n| !waiting.contains(&n.session.id));
                    let rest = Self::apply_batch(tx, &rest, pass, notice)?;
                    let mut tried = only(batch, |n| waiting.contains(&n.session.id));
                    let mut live = Vec::new();
                    for m in std::mem::take(&mut tried.live_updates) {
                        if !is_older_than_live(tx, &m)? {
                            live.push(m);
                        }
                    }
                    tried.live_updates = live;
                    let tried = Self::apply_batch(tx, &tried, Pass { waiting: true, listed: pass.listed.or(Some(&batch.sessions)), ..pass }, notice)?;
                    let refused = |o: &ImportOutcome| o.reason.as_deref() == Some("conflicting_sequence");
                    return Ok(ImportOutcome {
                        applied: rest.applied || tried.applied,
                        sessions: rest.sessions + tried.sessions,
                        reason: if refused(&rest) { rest.reason } else { tried.reason },
                        refused: [rest.refused, tried.refused].concat(),
                    });
                }
                if !pass.waiting {
                    verify_replay(tx, batch)?;
                }
                if !again && !pass.waiting {
                    // A requested read can be refused at an already accepted checkpoint.
                    // Recheck conflicts with restored rows until the copies agree. A replay
                    // must never restore rows itself or request another read.
                    if matches!(batch.mode, ImportMode::Snapshot) {
                        let mut restored = tx.prepare_cached(
                            "SELECT 1 FROM messages WHERE session_id=?1 AND restored=1 AND source_key<>?2",
                        )?;
                        for n in &batch.sessions {
                            if restored.exists(params![n.session.id, key])? {
                                if let Some(OtherFile::Conflict(seq)) = against_other_file(tx, &key, n, true)? {
                                    return conflicting_sequence(tx, &batch.source, &n.session, seq);
                                }
                            }
                        }
                    }
                    return Ok(ImportOutcome { reason: Some("replay".into()), ..Default::default() });
                }
                replay = !pass.waiting;
            }
            new_generation = p.generation > old.generation;
            newer_reading = !replay && !new_generation && p.adapter_version != old.adapter_version;
            let shorter = p.checkpoint.offset < old.checkpoint.offset || p.checkpoint.records < old.checkpoint.records;
            // Another importer can count the same file differently, or tell by another file that the source is
            // still the same. This is no sign of a truncation or a rotation when the reading still has every
            // accepted message.
            if !new_generation
                && (p.file_identity != old.file_identity || shorter)
                && !(newer_reading && holds_accepted(tx, &key, p.generation, &batch.sessions)?)
            {
                return invalid("rotation or truncation requires a new observed generation");
            }
            if let ImportMode::Append { from } = &batch.mode {
                if new_generation || from != &old.checkpoint {
                    return invalid("append checkpoint does not match accepted source");
                }
            }
        } else if matches!(batch.mode, ImportMode::Append { .. }) {
            return invalid("append requires an accepted base snapshot");
        } else if let Some(merge) = merge_growing_fork(tx, &key, batch, None)? {
            match merge {
                ForkMerge::Merged(merged, sessions) => {
                    fork_merged = sessions;
                    merged_batch = merged;
                    batch = &merged_batch;
                }
                ForkMerge::Refused(reason) => return Ok(shorter_fork(reason)),
            }
        }
        // Turns that this file says were taken back do not stay in the conversation. The rules below then
        // compare what is left. A refused file has moved nothing.
        tx.execute_batch("SAVEPOINT apart")?;
        // The sessions that do not agree with what is stored, and at which number.
        let mut misfits: Vec<(&Session, Option<u32>)> = Vec::new();
        let set_apart = if replay || !matches!(batch.mode, ImportMode::Snapshot) {
            BTreeSet::new()
        } else {
            bring_back(tx, batch)?;
            let (changed, other) = set_taken_back_apart(tx, &batch.source, &batch.sessions)?;
            misfits.extend(other.into_iter().map(|(s, seq)| (s, Some(seq))));
            for n in &batch.sessions {
                if let Some(seq) = other_words.get(&n.session.id) {
                    misfits.push((&n.session, Some(*seq)));
                }
            }
            changed
        };
        // Sessions another file of this store already holds, because the agent's folder or the file was moved
        // or copied. The file that has more of the session is the one it is kept from.
        let mut held_elsewhere = HashMap::new();
        let mut moved_here = BTreeSet::new();
        let mut went_another_way = false;
        let mut save_previous = BTreeSet::new();
        let mut restore = HashMap::new();
        if matches!(batch.mode, ImportMode::Snapshot) {
            for normalized in &batch.sessions {
                if misfits.iter().any(|(m, _)| m.id == normalized.session.id) {
                    continue;
                }
                if has_only_what_was_taken_back(tx, &key, normalized, &batch.sessions)? {
                    held_elsewhere.insert(normalized.session.id.clone(), vec![]);
                    continue;
                }
                match against_other_file(tx, &key, normalized, replay)? {
                    Some(OtherFile::Conflict(seq)) => {
                        misfits.push((&normalized.session, Some(seq)));
                    }
                    // This file knows more of the session, although it is not longer.
                    Some(OtherFile::HasAll { .. }) if set_apart.contains(&normalized.session.id) => {
                        moved_here.insert(normalized.session.id.clone());
                    }
                    Some(OtherFile::Restore { common }) => {
                        restore.insert(normalized.session.id.clone(), common);
                    }
                    Some(OtherFile::HasAll { cleaned }) => {
                        held_elsewhere.insert(normalized.session.id.clone(), cleaned);
                    }
                    Some(OtherFile::Fork) => {
                        save_previous.insert(normalized.session.id.clone());
                        moved_here.insert(normalized.session.id.clone());
                    }
                    Some(OtherFile::HasLess) => {
                        moved_here.insert(normalized.session.id.clone());
                    }
                    Some(OtherFile::Branch) => went_another_way = true,
                    None => {}
                }
            }
        }
        // The session stays with the other file, and this one has a document of its own from here on. The rules
        // for a file that is read again are the same there. An unchanged file is only here because words it
        // shared with the session may be gone from it, so it is written like a new reading.
        let shared = batch;
        let own;
        let (batch, replay) = if went_another_way {
            own = as_saved_copy(batch);
            (&own, false)
        } else {
            (batch, replay)
        };
        // Sessions whose replaced file still holds every message accepted from the file before it.
        let mut carried_on = BTreeSet::new();
        if !replay && matches!(batch.mode, ImportMode::Snapshot) {
            for normalized in &batch.sessions {
                if renumbered_only(tx, &key, batch.source.generation, normalized)? {
                    carried_on.insert(normalized.session.id.clone());
                }
            }
        }
        // Sessions whose shortened fork reading was merged with what is stored replace their rows.
        carried_on.extend(fork_merged);
        // Find rebased or conflicting event sequences before any write. A
        // message at an already-accepted (session, seq) with a different id
        // cannot be stored; rows a same-generation snapshot replaces are exempt.
        // Append batches keep their own typed "must advance" rejection below.
        let copies = copies_shown(batch);
        if !replay && !matches!(batch.mode, ImportMode::Append { .. }) {
            let replaced = (matches!(batch.mode, ImportMode::Snapshot) && !new_generation).then_some(batch.source.generation);
            for normalized in &batch.sessions {
                let id = &normalized.session.id;
                if held_elsewhere.contains_key(id) || moved_here.contains(id) || misfits.iter().any(|(m, _)| m.id == *id) {
                    continue;
                }
                let left = Beside::load(tx, &key, normalized, replaced)?;
                let mut fits = left.fits(tx, normalized, carried_on.contains(id))?;
                // An older reader can have put the same messages in another order, or read less of them. A reading
                // that has every one takes their place, also when a part is from a file before this one.
                if (left.own_moved || !matches!(fits, Fits::Yes))
                    && !carried_on.contains(id)
                    && accounts_for(tx, &key, normalized, batch, &copies)?
                {
                    carried_on.insert(id.clone());
                    fits = left.fits(tx, normalized, true)?;
                }
                match fits {
                    Fits::Yes => {}
                    Fits::OtherAt(seq) => misfits.push((&normalized.session, Some(seq))),
                    Fits::OtherWords => misfits.push((&normalized.session, None)),
                }
            }
        }
        if !misfits.is_empty() {
            // A conversation and what was taken back in it stay together.
            let out: BTreeSet<_> = batch.sessions.iter().map(|n| &n.session)
                .filter(|s| misfits.iter().any(|(m, _)| m.id == s.id || belong_together(m, s)))
                .map(|s| s.id.clone())
                .collect();
            if batch.sessions.iter().any(|n| !out.contains(&n.session.id)) {
                // A file with many sessions: these stay as they are stored, and the others come in. The request
                // makes sure that these are tried again, also when the file does not change.
                tx.execute_batch("ROLLBACK TO apart")?;
                let rest = only(batch, |n| !out.contains(&n.session.id));
                let outcome = Self::apply_batch(tx, &rest, Pass { listed: pass.listed.or(Some(&batch.sessions)), ..pass }, notice)?;
                for (session, seq) in &misfits {
                    conflicting_message(tx, &batch.source, &session.id, *seq)?;
                }
                diagnostic(tx, &batch.source.adapter_id, &conflict_notice(&batch.source, &misfits))?;
                request_reading(tx, &key)?;
                let refused = [outcome.refused, out.into_iter().collect()].concat();
                return Ok(ImportOutcome { reason: Some("conflicting_sequence".into()), refused, ..outcome });
            }
            let part = pass.listed.is_some() || batch.sessions.len() > 1;
            if part || misfits.iter().any(|(_, seq)| seq.is_some()) {
                tx.execute_batch("ROLLBACK TO apart")?;
                // Tried again, also when the file does not change. A file with one session waits until it does.
                if pass.waiting || (again && batch.sessions.len() > 1) {
                    request_reading(tx, &key)?;
                }
                for (session, seq) in &misfits {
                    conflicting_message(tx, &batch.source, &session.id, *seq)?;
                }
                // The notice names the sessions of a file that has more than one.
                diagnostic(tx, &batch.source.adapter_id, &conflict_notice(&batch.source, if part { &misfits } else { &[] }))?;
                return Ok(ImportOutcome {
                    reason: Some("conflicting_sequence".into()),
                    refused: out.into_iter().collect(),
                    ..Default::default()
                });
            }
            // The first message that says something else is refused below.
        }
        // Only now, because a refused batch must not take anything away.
        let mut taken_over = HashMap::new();
        if newer_reading && matches!(batch.mode, ImportMode::Snapshot) && !batch.sessions.is_empty() {
            taken_over = drop_misread_sessions(tx, &key, batch, pass.listed.unwrap_or(&batch.sessions))?;
        }
        if !replay && pass.listed.is_none() && matches!(batch.mode, ImportMode::Snapshot) {
            drop_fork_under_another_id(tx, &key, batch)?;
            take_out_started_thread(tx, batch)?;
        }
        if !replay {
            tx.run("INSERT INTO sources(source_key,store_id,source_path,provenance,tombstoned) VALUES(?1,?2,?3,?4,0) ON CONFLICT(source_key) DO UPDATE SET provenance=excluded.provenance,tombstoned=0",params![key,batch.source.store.id,batch.source.source_path,serde_json::to_string(&batch.source)?])?;
            // Our own snapshot handles shortening below, in this transaction.
            if prior.is_some() {
                tx.run("DELETE FROM unchecked_sources WHERE source_key=?1", params![key])?;
            }
        }
        if went_another_way {
            for n in &shared.sessions {
                leave_session(tx, &key, &n.session.id)?;
            }
        }
        for normalized in &batch.sessions {
            // A requested replay only fills gaps, or takes over from a deleted owner.
            // It must not replace unrelated sessions or reapply live actions.
            if replay && !moved_here.contains(&normalized.session.id) {
                if let Some(&common) = restore.get(&normalized.session.id) {
                    restore_tail(tx, &key, normalized, common)?;
                }
                continue;
            }
            if let Some(cleaned) = held_elsewhere.get(&normalized.session.id) {
                replace_with_cleaned(tx, &normalized.session.id, cleaned)?;
                // A copy that got shorter can withdraw its own recovered suffix.
                let id = &normalized.session.id;
                let last = normalized.messages.last().map_or(0, |m| m.seq);
                if tx.run(
                    "DELETE FROM messages WHERE session_id=?1 AND restored=1 AND source_key=?2 AND source_generation=?3 AND seq>?4",
                    params![id, key, batch.source.generation as i64, last],
                )? > 0 {
                    // A third live file can still have them.
                    read_others_again(tx, &key, id)?;
                    if let Some(mut owner) = stored_session(tx, id)? {
                        finish_session(tx, &mut owner)?;
                    }
                }
                tx.run(
                    "INSERT OR IGNORE INTO source_sessions(source_key,session_id) VALUES(?1,?2)",
                    params![key, normalized.session.id],
                )?;
                if is_cline_task(&normalized.session) {
                    take_in_task(tx, &normalized.session.id, normalized.session.clone(), &normalized.messages)?;
                }
                continue;
            }
            let mut session = normalized.session.clone();
            let previous: Option<String> = tx
                .one(
                    "SELECT payload FROM sessions WHERE id=?1",
                    params![session.id],
                    |r| r.get(0),
                )
                .optional()?;
            let mut replaced = None;
            if let Some(previous) = previous {
                let mut previous = without_guessed_end(serde_json::from_str(&previous)?);
                // A session can be missing from the first read of the new file and turn up in a later one.
                let from = &previous.provenance;
                if save_previous.contains(&session.id) {
                    // Another copy that agreed with this branch does not agree with the session any more.
                    read_others_again(tx, &key, &session.id)?;
                    save_fork(tx, previous)?;
                } else if moved_here.contains(&session.id) {
                    // This file has every message. The rows come back below under its ids. Tokens that only the
                    // other file counted stay with the session.
                    if is_cline_task(&previous) && session.transcript_priority() == 2 {
                        name_task_usage(&mut previous, &session.id);
                    }
                    let earlier = EarlierUsage::missing_from(&previous, &session);
                    session.usage = earlier.with(&session)?;
                    replaced = Some(earlier);
                    if tx.prepare_cached("SELECT 1 FROM messages WHERE session_id=?1 AND restored=1")?.exists(params![session.id])? {
                        // The recovered messages go too. A third file can still have them.
                        read_others_again(tx, &key, &session.id)?;
                    }
                    tx.run("DELETE FROM messages WHERE session_id=?1", params![session.id])?;
                    let start = session.started_at;
                    keep_earlier(previous, &mut session);
                    if session.transcript_priority() == 2 {
                        session.started_at = session.started_at.into_iter().chain(start).min();
                    }
                } else if carried_on.contains(&session.id) {
                    // The new file has the messages, but not always the counts: Codex writes them as records of
                    // their own, and a backup can end before the last one. After an importer change the kept
                    // counts are not used, as for any other replaced file.
                    let same_importer = from.adapter_version == batch.source.adapter_version;
                    let earlier = if same_importer {
                        EarlierUsage::missing_from(&previous, &session)
                    } else {
                        EarlierUsage::of(&previous)
                    };
                    session.usage = earlier.with(&session)?;
                    replaced = Some(earlier);
                    keep_earlier(previous, &mut session);
                } else if new_generation || (from.key() == key && from.generation < batch.source.generation) {
                    let earlier = EarlierUsage::of(&previous);
                    session.usage = earlier.with(&session)?;
                    replaced = Some(earlier);
                    keep_earlier(previous, &mut session);
                } else if matches!(batch.mode, ImportMode::Append { .. }) {
                    let earlier = EarlierUsage::load(tx, &key, &session.id)?;
                    append_to(previous, &mut session, earlier)?;
                } else if from.key() != key {
                    // Neither file has all of the other, so the counts of both belong to the session.
                    let earlier = EarlierUsage::missing_from(&previous, &session);
                    session.usage = earlier.with(&session)?;
                    replaced = Some(earlier);
                    keep_earlier(previous, &mut session);
                } else if let Some(earlier) = said_by_another_too(tx, batch, &previous, &session)? {
                    session.usage = earlier.with(&session)?;
                    replaced = Some(earlier);
                } else if let Some(earlier) = EarlierUsage::load(tx, &key, &session.id)? {
                    session.usage = earlier.with(&session)?;
                }
            }
            if let Some(dropped) = taken_over.remove(&session.id) {
                // The tokens of the session that was taken for this one, together with what is kept apart already.
                let kept = match replaced.take() {
                    Some(earlier) => Some(earlier),
                    None => EarlierUsage::load(tx, &key, &session.id)?,
                };
                let mut all = dropped;
                if let Some(kept) = kept.filter(|k| k.adapter_version == all.adapter_version) {
                    let known: BTreeSet<_> = kept.observations.iter().map(|o| o.event_id.clone()).collect();
                    all.observations.retain(|o| !known.contains(&o.event_id));
                    all.observations.splice(0..0, kept.observations);
                }
                session.usage = all.with(&normalized.session)?;
                replaced = Some(all);
            }
            write_session(tx, &session)?;
            tx.run(
                "INSERT OR IGNORE INTO source_sessions(source_key,session_id) VALUES(?1,?2)",
                params![key, session.id],
            )?;
            if let Some(earlier) = replaced {
                earlier.save(tx, &key, &session.id)?;
            }
            if keeps_branches(&batch.source) && loses_words(tx, &session.id, normalized)? {
                // A copy that agreed until now can have them, and gets a document of its own if it must.
                read_others_again(tx, &key, &session.id)?;
            }
            if matches!(batch.mode, ImportMode::Snapshot) && !new_generation {
                if only_got_shorter(tx, &key, batch.source.generation, normalized)? {
                    // Another live file can still have the messages that go now.
                    read_others_again(tx, &key, &session.id)?;
                }
                // Source absence is not deletion. Only content for sessions
                // explicitly present in this complete snapshot is replaced.
                tx.run(
                    "DELETE FROM messages WHERE source_key=?1 AND session_id=?2 AND source_generation=?3",
                    params![key, session.id, batch.source.generation as i64],
                )?;
            }
            if carried_on.contains(&session.id) {
                // The same messages come back below, with the ids they have in the new file.
                tx.run(
                    "DELETE FROM messages WHERE source_key=?1 AND session_id=?2",
                    params![key, session.id],
                )?;
            }
            // Recovered rows can fill a gap, but never block a real message. A native event
            // may also come back at a different position after the file was rewritten.
            if tx.prepare_cached("SELECT 1 FROM messages WHERE session_id=?1 AND restored=1")?
                .exists(params![session.id])?
            {
                let mut remove = tx.prepare_cached(
                    "DELETE FROM messages WHERE restored=1 AND ((session_id=?1 AND seq=?2) OR id=?3)",
                )?;
                for m in &normalized.messages {
                    remove.execute(params![session.id, m.seq, m.id])?;
                }
            }
            for message in &normalized.messages {
                let prior: Option<String> = tx
                    .one(
                        "SELECT payload FROM messages WHERE id=?1",
                        params![message.id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(prior) = prior {
                    let old: Message = serde_json::from_str(&prior)?;
                    if old == *message {
                        continue;
                    }
                    if !Accepted::new(&old).is(|old| old == message) {
                        *notice = Some(conflict_notice(&batch.source, &[]));
                        return invalid("append or rotation changes an accepted native event; request a complete snapshot");
                    }
                    // The search text follows below, with the whole session.
                    store_payload(tx, message)?;
                    continue;
                }
                if matches!(batch.mode, ImportMode::Append { .. }) {
                    let maximum: Option<u32> = tx.one(
                        "SELECT max(seq) FROM messages WHERE session_id=?1 AND restored=0",
                        params![session.id],
                        |r| r.get(0),
                    )?;
                    if maximum.is_some_and(|n| message.seq <= n) {
                        return invalid("append event sequence must advance");
                    }
                }
                tx.run("INSERT INTO messages(id,session_id,source_key,source_generation,seq,at,payload) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![message.id,session.id,key,batch.source.generation as i64,message.seq,message.at,serde_json::to_string(message)?])?;
            }
            if batch.sessions.iter().any(|n| is_taken_back_in(&session, &n.session)) {
                // This file says so too, also of what an earlier one had taken back, see `bring_back`.
                let mut said = tx.prepare_cached("UPDATE messages SET source_generation=?3 WHERE id=?1 AND source_key=?2")?;
                for m in &normalized.messages {
                    said.execute(params![m.id, key, batch.source.generation as i64])?;
                }
            }
            finish_session(tx, &mut session)?;
        }
        if !replay && !went_another_way && matches!(batch.mode, ImportMode::Snapshot) {
            for n in &batch.sessions {
                join_copy_of_task(tx, &n.session)?;
            }
        }
        if replay {
            let sessions = (restore.len() + moved_here.len()) as u64;
            return Ok(ImportOutcome {
                applied: sessions > 0,
                sessions,
                reason: (sessions == 0).then(|| "replay".into()),
                ..Default::default()
            });
        }
        for mutation in &batch.live_updates {
            apply_live(tx, mutation)?;
        }
        Ok(ImportOutcome {
            applied: true,
            sessions: batch.sessions.len() as u64,
            ..Default::default()
        })
    }
    pub fn source_checkpoint(&self, key: &str) -> Result<Option<SourceProvenance>> {
        let conn = self.conn.lock().unwrap();
        let p: Option<String> = conn
            .one(
                "SELECT provenance FROM sources WHERE source_key=?1 AND tombstoned=0",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        p.map(|p| serde_json::from_str(&p).map_err(Into::into))
            .transpose()
    }
    /// Whether a source has to be read whole although it did not change, see `read_again` in the schema.
    pub fn needs_reading(&self, key: &str) -> Result<bool> {
        is_read_again(&self.conn.lock().unwrap(), key)
    }
    /// How many sessions and messages the archive keeps from a source, for an importer that does not read an
    /// unchanged source again.
    pub fn source_totals(&self, key: &str) -> Result<(u32, u32)> {
        let conn = self.conn.lock().unwrap();
        let mut s = conn.prepare_cached(
            "SELECT (SELECT count(*) FROM source_sessions WHERE source_key=?1),
                    (SELECT count(*) FROM messages WHERE source_key=?1)",
        )?;
        Ok(s.query_row(params![key], |r| Ok((r.get(0)?, r.get(1)?)))?)
    }
    /// The project folders of all sessions that came through one importer, also those it files under
    /// another agent.
    pub fn projects_of_adapter(&self, adapter_id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut s = conn.prepare_cached(
            "SELECT DISTINCT project_root FROM sessions
             WHERE project_root IS NOT NULL AND json_extract(payload,'$.provenance.adapter_id')=?1",
        )?;
        let out = s.query_map(params![adapter_id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(out)
    }
    /// The project folders of all sessions of an agent.
    pub fn projects_of_agent(&self, agent_id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut s = conn
            .prepare("SELECT DISTINCT project_root FROM sessions WHERE agent_id=?1 AND project_root IS NOT NULL")?;
        let out = s.query_map(params![agent_id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(out)
    }
    /// Whether this reading still has every message and token accepted from its source in `generation`. An importer
    /// asks before it takes the smaller numbers of a newer reader for a truncated file.
    pub fn reading_holds_accepted(&self, key: &str, generation: u64, sessions: &[NormalizedSession]) -> Result<bool> {
        holds_accepted(&self.conn.lock().unwrap(), key, generation, sessions)
    }
    /// Notes that a file got smaller, or that another one took its place, although no session of that reading came
    /// in. Without it, a later reading that is longer again would pass for the accepted file that went on, and would
    /// replace the stored messages. The source is read again until every session of it fits. The importer calls this
    /// for agents that keep all sessions in one database. Others keep one session per file and can edit an earlier
    /// message there. Such a file is followed when it is as long as before.
    pub fn remember_refused(&self, source: &SourceProvenance) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = writing(&mut conn)?;
        let key = source.key();
        let known: Option<String> = tx
            .one("SELECT provenance FROM sources WHERE source_key=?1 AND tombstoned=0", params![key], |r| r.get(0))
            .optional()?;
        let Some(known) = known else { return Ok(()) };
        let known: SourceProvenance = serde_json::from_str(&known)?;
        if source.generation <= known.generation {
            return Ok(());
        }
        queue_copies_of_older_writes(&tx)?;
        tx.run("UPDATE sources SET provenance=?2 WHERE source_key=?1", params![key, serde_json::to_string(source)?])?;
        tx.run("DELETE FROM unchecked_sources WHERE source_key=?1", params![key])?;
        request_reading(&tx, &key)?;
        tx.commit()?;
        Ok(())
    }
    pub fn confirm_source_deleted(&self, deletion: &ConfirmedSourceDeletion) -> Result<()> {
        if deletion.evidence.kind != "confirmed_source_deletion"
            || deletion.evidence.detail.is_empty()
        {
            return invalid("source deletion requires explicit confirmed_source_deletion evidence");
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = writing(&mut conn)?;
        let key = deletion.source.key();
        let old: Option<String> = tx
            .query_row(
                "SELECT provenance FROM sources WHERE source_key=?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        let Some(old) = old else {
            return invalid("cannot confirm deletion of an unknown source");
        };
        let old: SourceProvenance = serde_json::from_str(&old)?;
        if old != deletion.source {
            return invalid("deletion does not match the latest accepted checkpoint");
        }
        let ids = {
            let mut s = tx.prepare("SELECT session_id FROM source_sessions WHERE source_key=?1")?;
            let v = s
                .query_map(params![key], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            v
        };
        // A session that another live file still has stays whole. The archive does not know which messages
        // that file holds, so the rows are not given to it: they stay marked as read from the deleted file,
        // where no snapshot of another file can delete them. They go away only with the last live file.
        for id in &ids {
            let shared: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM source_sessions o JOIN sources s ON s.source_key=o.source_key WHERE o.session_id=?1 AND s.source_key<>?2 AND s.tombstoned=0)",
                params![id, key],
                |r| r.get(0),
            )?;
            if !shared {
                continue;
            }
            let Some(session) = stored_session(&tx, id)? else {
                continue;
            };
            // The accepted counts of the deleted file follow the session in the same way. The session's usage has
            // every count once, also those that were kept apart before.
            if !session.usage.observations.is_empty() {
                EarlierUsage::of(&session).save(&tx, &key, id)?;
            }
        }
        tx.execute(
            "DELETE FROM source_sessions WHERE source_key=?1",
            params![key],
        )?;
        for id in ids {
            clear_index(&tx, &id)?;
            let remains: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM source_sessions WHERE session_id=?1)",
                params![id],
                |r| r.get(0),
            )?;
            if !remains {
                tx.execute("DELETE FROM sessions WHERE id=?1", params![id])?;
            } else {
                let payload: String = tx.query_row(
                    "SELECT payload FROM sessions WHERE id=?1",
                    params![id],
                    |r| r.get(0),
                )?;
                let session: Session = serde_json::from_str(&payload)?;
                index_session(&tx, &session, &load_messages(&tx, &id)?)?;
            }
        }
        tx.execute(
            "UPDATE sources SET tombstoned=1 WHERE source_key=?1",
            params![key],
        )?;
        tx.execute("DELETE FROM read_again WHERE source_key=?1", params![key])?;
        diagnostic(
            &tx,
            &deletion.source.adapter_id,
            &ImportDiagnostic {
                source_key: key,
                code: "deleted".into(),
                message: deletion.evidence.detail.clone(),
                retryable: false,
            },
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn diagnostics(&self, key: &str) -> Result<Vec<ImportDiagnostic>> {
        let conn = self.conn.lock().unwrap();
        let mut s =
            conn.prepare_cached("SELECT payload FROM import_diagnostics WHERE source_key=?1 ORDER BY id")?;
        decode_rows(&mut s, params![key])
    }
    /// Newest diagnostics first across all sources; `limit` is clamped to 1..=500.
    pub fn recent_diagnostics(&self, limit: u32) -> Result<Vec<ImportDiagnostic>> {
        let conn = self.conn.lock().unwrap();
        let mut s =
            conn.prepare("SELECT payload FROM import_diagnostics ORDER BY id DESC LIMIT ?1")?;
        decode_rows(&mut s, params![limit.clamp(1, 500)])
    }
    /// Drop every diagnostic of one source. The importer calls this before it imports a fresh read
    /// of that source, so the rows describe its latest read only (R-3, r2 fix round 2).
    pub fn clear_diagnostics(&self, key: &str) -> Result<()> {
        self.conn
            .lock()
            .unwrap()
            .run("DELETE FROM import_diagnostics WHERE source_key=?1", params![key])?;
        Ok(())
    }
    /// Drop the diagnostics with one of `codes` whose source is not in `keep` and whose adapter `was_read`
    /// (after a run, the sources and the adapters it read: a notice for a file that is gone). The adapter is
    /// None for a diagnostic of an earlier build. Returns how many rows went.
    pub fn retain_diagnostics(
        &self,
        codes: &[&str],
        keep: &std::collections::HashSet<String>,
        was_read: &dyn Fn(Option<&str>) -> bool,
    ) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let rows: Vec<(i64, String, Option<String>, String)> = conn
            .prepare("SELECT id,source_key,adapter_id,payload FROM import_diagnostics")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut dropped = 0usize;
        for (id, key, adapter, payload) in rows {
            let d: ImportDiagnostic = serde_json::from_str(&payload)?;
            if codes.contains(&d.code.as_str()) && !keep.contains(&key) && was_read(adapter.as_deref()) {
                conn.execute("DELETE FROM import_diagnostics WHERE id=?1", params![id])?;
                dropped += 1;
            }
        }
        Ok(dropped)
    }
    /// Like `recent_diagnostics`, plus every older row with one of `codes`, newest first: the Field
    /// Guide's notices never fall out of its list behind newer diagnostics.
    pub fn recent_diagnostics_keeping(&self, limit: u32, codes: &[&str]) -> Result<Vec<ImportDiagnostic>> {
        let limit = limit.clamp(1, 500) as usize;
        let conn = self.conn.lock().unwrap();
        let mut s = conn.prepare("SELECT payload FROM import_diagnostics ORDER BY id DESC")?;
        let all: Vec<ImportDiagnostic> = decode_rows(&mut s, [])?;
        Ok(all
            .into_iter()
            .enumerate()
            .filter(|(i, d)| *i < limit || codes.contains(&d.code.as_str()))
            .map(|(_, d)| d)
            .collect())
    }
    pub fn get_session(&self, id: &str) -> Result<Option<Session>> {
        let conn = self.conn.lock().unwrap();
        let p: Option<String> = conn
            .query_row(
                "SELECT payload FROM sessions WHERE id=?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        p.map(|p| serde_json::from_str(&p).map_err(Into::into))
            .transpose()
    }
    pub fn session_messages(&self, id: &str) -> Result<Vec<Message>> {
        load_messages(&self.conn.lock().unwrap(), id)
    }
    /// One stored message by its id (the id search hits carry).
    pub fn get_message(&self, id: &str) -> Result<Option<Message>> {
        let conn = self.conn.lock().unwrap();
        let p: Option<String> = conn
            .query_row("SELECT payload FROM messages WHERE id=?1", params![id], |r| r.get(0))
            .optional()?;
        p.map(|p| serde_json::from_str(&p).map_err(Into::into)).transpose()
    }
    /// Smallest and largest message time per session, for every id passed (an id with no known
    /// message time gets `SessionActivity::default()`). Unknown times are ignored, never zero.
    pub fn session_activity<S: AsRef<str>>(&self, ids: &[S]) -> Result<HashMap<String, SessionActivity>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            // Apart, each is one step in the index. Together they read every time of the session.
            "SELECT (SELECT MIN(at) FROM messages WHERE session_id=?1),(SELECT MAX(at) FROM messages WHERE session_id=?1)",
        )?;
        let mut out = HashMap::with_capacity(ids.len());
        for id in ids {
            let id = id.as_ref();
            let (first_at, last_at) =
                stmt.query_row(params![id], |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?)))?;
            out.insert(id.to_string(), SessionActivity { first_at, last_at });
        }
        Ok(out)
    }
    /// For each session id, the text of the first user message that has a non-blank text block
    /// (messages scanned in seq order, at most `FIRST_TEXT_SCAN` user messages), cut to
    /// `FIRST_TEXT_MAX_CHARS` characters. Sessions without such a message have no entry.
    pub fn first_user_texts<S: AsRef<str>>(&self, ids: &[S]) -> Result<HashMap<String, String>> {
        const FIRST_TEXT_SCAN: u32 = 100;
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT payload FROM messages WHERE session_id=?1 AND json_extract(payload,'$.role')='user' ORDER BY seq LIMIT ?2",
        )?;
        let mut out = HashMap::new();
        for id in ids {
            let id = id.as_ref();
            let mut rows = stmt.query(params![id, FIRST_TEXT_SCAN])?;
            'rows: while let Some(row) = rows.next()? {
                let message: Message = serde_json::from_str(&row.get::<_, String>(0)?)?;
                for block in &message.blocks {
                    if let ContentBlock::Text { text } = block {
                        if !text.trim().is_empty() {
                            out.insert(id.to_string(), text.chars().take(FIRST_TEXT_MAX_CHARS).collect());
                            break 'rows;
                        }
                    }
                }
            }
        }
        Ok(out)
    }
    /// Count a shared session after import without decoding its messages.
    pub fn session_message_count(&self, id: &str) -> Result<u32> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.one("SELECT count(*) FROM messages WHERE session_id=?1", params![id], |r| r.get(0))?)
    }
    pub fn messages_page(&self, id: &str, limit: u32, offset: u32) -> Result<Page<Message>> {
        let limit = limit.clamp(1, 200);
        let conn = self.conn.lock().unwrap();
        let total: u64 = conn.query_row(
            "SELECT count(*) FROM messages WHERE session_id=?1",
            params![id],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let mut s = conn.prepare(
            "SELECT payload FROM messages WHERE session_id=?1 ORDER BY seq LIMIT ?2 OFFSET ?3",
        )?;
        Ok(Page {
            items: decode_rows(&mut s, params![id, limit, offset])?,
            total,
            limit,
            offset,
        })
    }
    /// Every known project with the number of its sessions, without reading their records.
    pub fn projects(&self) -> Result<Vec<Project>> {
        let conn = self.conn.lock().unwrap();
        let mut s = conn.prepare(
            "SELECT project_root,count(*) FROM sessions WHERE project_root<>'' GROUP BY project_root ORDER BY project_root",
        )?;
        let rows = s.query_map([], |r| Ok(Project { root: r.get(0)?, sessions: r.get(1)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    pub fn sessions_query(&self, f: &SessionFilter) -> Result<Page<Session>> {
        let limit = f.limit.unwrap_or(50).clamp(1, 200);
        let offset = f.offset.unwrap_or(0);
        let conn = self.conn.lock().unwrap();
        const WHERE:&str="WHERE (?1 IS NULL OR agent_id=?1) AND (?2 IS NULL OR project_root=?2) AND (?3 IS NULL OR started_at>=?3) AND (?4 IS NULL OR started_at<=?4) AND (?5 IS NULL OR status=?5) AND (?6 IS NULL OR model=?6)";
        let total: u64 = conn.query_row(
            &format!("SELECT count(*) FROM sessions {WHERE}"),
            params![f.agent, f.project, f.from, f.to, f.status, f.model],
            |r| r.get::<_, i64>(0),
        )? as u64;
        // Pick the rows first. A record holds the usage of every message, so sorting whole records is slow.
        let mut s = conn.prepare(&format!(
            "SELECT payload FROM sessions WHERE id IN (SELECT id FROM sessions {WHERE} ORDER BY started_at DESC,id LIMIT ?7 OFFSET ?8) ORDER BY started_at DESC,id"
        ))?;
        Ok(Page {
            items: decode_rows(
                &mut s,
                params![f.agent, f.project, f.from, f.to, f.status, f.model, limit, offset],
            )?,
            total,
            limit,
            offset,
        })
    }
    pub fn live_list(&self) -> Result<Vec<Live>> {
        let conn = self.conn.lock().unwrap();
        let mut s = conn.prepare("SELECT payload FROM live ORDER BY observed_at DESC")?;
        decode_rows(&mut s, [])
    }
    pub fn live_update(&self, mutation: &LiveMutation) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = writing(&mut conn)?;
        apply_live(&tx, mutation)?;
        tx.commit()?;
        Ok(())
    }
    pub fn stats(&self) -> Result<ArchiveStats> {
        let conn = self.conn.lock().unwrap();
        let count = |table: &str| -> Result<u64> {
            Ok(
                conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
                    r.get::<_, i64>(0)
                })? as u64,
            )
        };
        let tools:u64=conn.query_row("SELECT count(*) FROM messages,json_each(messages.payload,'$.blocks') WHERE json_extract(json_each.value,'$.type')='tool_call'",[],|r|r.get::<_,i64>(0))? as u64;
        Ok(ArchiveStats {
            agents: count("agents")?,
            installs: count("installs")?,
            sessions: count("sessions")?,
            messages: count("messages")?,
            tool_calls: tools,
            search_rows: count("search_index")?,
        })
    }
    pub fn compact(&self) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = writing(&mut conn)?;
        let sessions = {
            let mut s = tx.prepare("SELECT payload FROM sessions")?;
            decode_rows::<Session, _>(&mut s, [])?
        };
        for s in sessions {
            index_session(&tx, &s, &load_messages(&tx, &s.id)?)?;
        }
        tx.commit()?;
        conn.execute_batch("VACUUM; PRAGMA optimize;")?;
        Ok(())
    }
}
/// A new file changes to WAL once, and needs to be alone for that. SQLite does not wait by itself when another
/// copy of the app does the same at that moment.
fn use_wal(conn: &Connection) -> Result<()> {
    let started = Instant::now();
    loop {
        match conn.pragma_update(None, "journal_mode", "WAL") {
            Err(e)
                if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && started.elapsed() < Duration::from_secs(5) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            done => return Ok(done?),
        }
    }
}
/// The import runs the same few statements for every message, so they are kept ready instead of being prepared
/// anew each time.
trait Kept {
    fn run(&self, sql: &str, params: impl rusqlite::Params) -> rusqlite::Result<usize>;
    fn one<T>(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
        read: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T>;
}
impl Kept for Connection {
    fn run(&self, sql: &str, params: impl rusqlite::Params) -> rusqlite::Result<usize> {
        self.prepare_cached(sql)?.execute(params)
    }
    fn one<T>(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
        read: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        self.prepare_cached(sql)?.query_row(params, read)
    }
}
/// A transaction that will write. It waits for another copy of the app before it reads: one that reads first
/// and writes later is refused as soon as the other wrote in between ("database is locked").
fn writing(conn: &mut Connection) -> Result<Transaction<'_>> {
    Ok(conn.transaction_with_behavior(TransactionBehavior::Immediate)?)
}
fn invalid<T>(m: &str) -> Result<T> {
    Err(ArchiveError::Invalid(m.into()))
}
fn decode_rows<T: DeserializeOwned, P: rusqlite::Params>(
    s: &mut rusqlite::Statement<'_>,
    p: P,
) -> Result<Vec<T>> {
    s.query_map(p, |r| r.get::<_, String>(0))?
        .map(|r| Ok(serde_json::from_str(&r?)?))
        .collect()
}
fn load_messages(conn: &Connection, id: &str) -> Result<Vec<Message>> {
    let mut s = conn.prepare_cached("SELECT payload FROM messages WHERE session_id=?1 ORDER BY seq")?;
    decode_rows(&mut s, params![id])
}
fn older_writer_seen(conn: &Connection) -> Result<bool> {
    Ok(conn.prepare_cached("SELECT 1 FROM unchecked_sources")?.exists([])?)
}
/// Older writers advance checkpoints without asking for another read of the other
/// copies. Handle each of their updates once, even if several apps are open.
fn queue_copies_of_older_writes(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "INSERT OR IGNORE INTO read_again(source_key)
         SELECT other.source_key FROM unchecked_sources changed
         JOIN sources writer ON writer.source_key=changed.source_key
         JOIN source_sessions own ON own.source_key=changed.source_key
         JOIN source_sessions other ON other.session_id=own.session_id
         JOIN sources s ON s.source_key=other.source_key
         JOIN sessions session ON session.id=own.session_id
         WHERE other.source_key<>changed.source_key AND s.tombstoned=0 AND writer.tombstoned=0
           AND writer.source_path=json_extract(session.payload,'$.provenance.source_path');
         DELETE FROM unchecked_sources;",
    )?;
    Ok(())
}
fn is_read_again(conn: &Connection, key: &str) -> Result<bool> {
    Ok(conn.one("SELECT EXISTS(SELECT 1 FROM read_again JOIN sources USING(source_key) WHERE source_key=?1 AND tombstoned=0)", params![key], |r| r.get(0))?)
}
fn request_reading(tx: &Transaction<'_>, key: &str) -> Result<()> {
    tx.run("INSERT OR IGNORE INTO read_again(source_key) SELECT source_key FROM sources WHERE source_key=?1", params![key])?;
    Ok(())
}
/// Asks for one more read of the other live files that have a session.
fn read_others_again(tx: &Transaction<'_>, key: &str, session: &str) -> Result<()> {
    tx.run(
        "INSERT OR IGNORE INTO read_again(source_key)
         SELECT o.source_key FROM source_sessions o JOIN sources s ON s.source_key=o.source_key
         WHERE o.session_id=?1 AND o.source_key<>?2 AND s.tombstoned=0",
        params![session, key],
    )?;
    Ok(())
}
/// Whether a file that was rewritten in place has only the first messages of what was accepted from it.
fn only_got_shorter(tx: &Transaction<'_>, key: &str, generation: u64, normalized: &NormalizedSession) -> Result<bool> {
    let kept: u32 = tx.one(
        "SELECT count(*) FROM messages WHERE session_id=?1 AND source_key=?2 AND source_generation=?3",
        params![normalized.session.id, key, generation as i64],
        |r| r.get(0),
    )?;
    if normalized.messages.len() >= kept as usize {
        return Ok(false);
    }
    let mut stmt = tx.prepare_cached(
        "SELECT payload FROM messages WHERE session_id=?1 AND source_key=?2 AND source_generation=?3 ORDER BY seq",
    )?;
    let accepted: Vec<Message> = decode_rows(&mut stmt, params![normalized.session.id, key, generation as i64])?;
    Ok(accepted.iter().zip(&normalized.messages).all(|(a, b)| same_message(a, b)))
}
fn finish_session(tx: &Transaction<'_>, session: &mut Session) -> Result<()> {
    let messages = load_messages(tx, &session.id)?;
    session.turns = count_turns(&messages);
    write_session(tx, session)?;
    index_session(tx, session, &messages)
}
fn count_turns(messages: &[Message]) -> u32 {
    messages
        .iter()
        .filter(|m| {
            m.role == "user"
                && m.blocks.iter().any(|b| {
                    matches!(b, ContentBlock::Text { .. } | ContentBlock::Code { .. })
                })
        })
        .count() as u32
}
fn write_session(tx: &Transaction<'_>, s: &Session) -> Result<()> {
    tx.run("INSERT INTO sessions(id,agent_id,native_id,store_id,project_root,title,started_at,ended_at,status,model,payload) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11) ON CONFLICT(id) DO UPDATE SET agent_id=excluded.agent_id,project_root=excluded.project_root,title=excluded.title,started_at=excluded.started_at,ended_at=excluded.ended_at,status=excluded.status,model=excluded.model,payload=excluded.payload",params![s.id,s.agent_id,s.native_id,s.provenance.store.id,s.project_root,s.title,s.started_at,s.ended_at,s.status,s.model,serde_json::to_string(s)?])?;
    Ok(())
}
// Older builds name all three columns on insert. Leave the archive schema version alone:
// their writes get NULL. Version 1 still escaped string-encoded function arguments.
// Version 2 could include NULs, which truncate parts of FTS5 snippets. Version 3 wrote numbers in
// string-encoded function arguments in another way than the agent did.
const SEARCH_TEXT_VERSION: i64 = 4;
const HAS_SEARCH_VERSION: &str =
    "SELECT 1 FROM pragma_table_info('search_rows') WHERE name='text_version'";

fn clear_index(tx: &Transaction<'_>, id: &str) -> Result<()> {
    tx.run("DELETE FROM search_index WHERE rowid IN (SELECT rowid FROM search_rows WHERE session_id=?1)",params![id])?;
    tx.run("DELETE FROM search_rows WHERE session_id=?1", params![id])?;
    Ok(())
}
// A NUL separates tokens, but snippet() can drop everything from it to the
// next highlight or the end. Change only the indexed copy.
fn index_text(block: &ContentBlock) -> String {
    let text = block.search_text();
    if text.contains('\0') {
        text.replace('\0', " ")
    } else {
        text
    }
}

fn index_session(tx: &Transaction<'_>, s: &Session, messages: &[Message]) -> Result<()> {
    // An import can run before background maintenance, or after its DDL failed.
    let insert = if tx.prepare_cached(HAS_SEARCH_VERSION)?.exists([])? {
        format!("INSERT INTO search_rows(rowid,session_id,message_id,text_version) VALUES(?1,?2,?3,{SEARCH_TEXT_VERSION})")
    } else {
        "INSERT INTO search_rows(rowid,session_id,message_id) VALUES(?1,?2,?3)".to_owned()
    };
    clear_index(tx, &s.id)?;
    for m in messages {
        for (index, b) in m.blocks.iter().enumerate() {
            let kind = if matches!(
                b,
                ContentBlock::ToolCall { .. } | ContentBlock::ToolResult { .. }
            ) {
                "tool"
            } else {
                "message"
            };
            tx.run("INSERT INTO search_index(text,session_id,message_id,seq,block_index,kind,at,agent_id,project_root) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",params![index_text(b),s.id,m.id,m.seq,index as u32,kind,m.at,s.agent_id,s.project_root])?;
            tx.run(
                &insert,
                params![tx.last_insert_rowid(), s.id, m.id],
            )?;
        }
    }
    Ok(())
}
fn diagnostic(conn: &Connection, adapter_id: &str, d: &ImportDiagnostic) -> Result<()> {
    conn.run(
        "INSERT INTO import_diagnostics(source_key,adapter_id,payload) VALUES(?1,?2,?3)",
        params![d.source_key, adapter_id, serde_json::to_string(d)?],
    )?;
    Ok(())
}
fn validate_batch(b: &ImportBatch) -> Result<()> {
    let p = &b.source;
    if !p.store.valid()
        || p.source_id.is_empty()
        || p.adapter_id.is_empty()
        || p.adapter_version.is_empty()
        || p.file_identity.is_empty()
    {
        return invalid("invalid source provenance");
    }
    if p.source_path.is_empty()
        || Path::new(&p.source_path).is_absolute()
        || p.source_path.split('/').any(|c| c == ".." || c.is_empty())
    {
        return invalid("source path must be store-relative");
    }
    if p.generation == 0
        || p.generation > MAX_SAFE_INTEGER
        || p.checkpoint.revision == 0
        || p.checkpoint.revision > MAX_SAFE_INTEGER
        || p.checkpoint.offset > MAX_SAFE_INTEGER
        || p.checkpoint.records > MAX_SAFE_INTEGER
        || p.checkpoint.digest.len() != 64
        || !p.checkpoint.digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return invalid("invalid checkpoint");
    }
    let key = p.key();
    let mut sessions = BTreeSet::new();
    for n in &b.sessions {
        let s = &n.session;
        if s.provenance != *p
            || s.id != normalized_session_id(&p.store.id, s.native_id.as_deref(), &p.source_path)
            || s.native_id.as_deref().is_some_and(str::is_empty)
            || s.agent_id.is_empty()
            || !sessions.insert(&s.id)
        {
            return invalid("invalid or duplicate normalized session identity/provenance");
        }
        if s.started_at
            .is_some_and(|t| t.unsigned_abs() > MAX_SAFE_INTEGER)
            || s.ended_at
                .is_some_and(|t| t.unsigned_abs() > MAX_SAFE_INTEGER)
            || matches!((s.started_at,s.ended_at),(Some(a),Some(z)) if z<a)
        {
            return invalid("invalid session timestamp");
        }
        if (s.ended_at.is_some() || ["done", "closed", "completed"].contains(&s.status.as_str()))
            && s.completion.is_none()
        {
            return invalid("completion requires native evidence");
        }
        if Usage::from_observations(s.usage.observations.clone()).map_err(ArchiveError::Invalid)?
            != s.usage
        {
            return invalid("usage totals do not match explicit observations");
        }
        let mut seq = 0;
        let mut ids = BTreeSet::new();
        for m in &n.messages {
            if m.session_id != s.id
                || m.id.is_empty()
                || m.seq <= seq
                || !ids.insert(&m.id)
                || m.blocks.is_empty()
            {
                return invalid("invalid ordered message");
            }
            if m.id
                != normalized_message_id(
                    &s.id,
                    m.native_id.as_deref(),
                    &key,
                    p.generation,
                    m.seq,
                )
            {
                return invalid("message id does not match shared identity algorithm");
            }
            if m.at.is_some_and(|t| t.unsigned_abs() > MAX_SAFE_INTEGER) {
                return invalid("message timestamp outside JSON-safe range");
            }
            for block in &m.blocks {
                if matches!(block,ContentBlock::ToolCall{call_id,..}|ContentBlock::ToolResult{call_id,..} if call_id.is_empty())
                {
                    return invalid("tool block requires call id");
                }
            }
            seq = m.seq;
        }
    }
    for m in &b.live_updates {
        if !sessions.contains(&m.session_id) {
            return invalid("batch live action must refer to an imported session");
        }
    }
    Ok(())
}
/// The usage a session had when its file was replaced. A later read of the new file replaces that file's
/// own counts, so the counts of the file before it are kept apart.
#[derive(Serialize, Deserialize)]
struct EarlierUsage {
    adapter_version: String,
    observations: Vec<UsageObservation>,
}
impl EarlierUsage {
    fn of(previous: &Session) -> Self {
        Self {
            adapter_version: previous.provenance.adapter_version.clone(),
            observations: previous.usage.observations.clone(),
        }
    }
    /// The counts of `previous`, another reading of the same session, that `session` does not have. Running totals
    /// all stay, because they show the order. An event that the agent gave no id is named after its file, so the
    /// same count at the same time is the same event. Another importer version may count a reply differently, so
    /// from an older one only times that are new are taken.
    fn missing_from(previous: &Session, session: &Session) -> Self {
        let mut earlier = Self::of(previous);
        let mut new = session.usage.observations.clone();
        let ids = |list: &[UsageObservation]| list.iter().map(|o| o.event_id.clone()).collect::<BTreeSet<_>>();
        let (old_ids, new_ids) = (ids(&earlier.observations), ids(&new));
        let times: BTreeSet<_> = new.iter().map(|o| o.at).collect();
        let same_importer = earlier.adapter_version == session.provenance.adapter_version;
        // They are not added up, so one that is in both does no harm.
        if same_importer && earlier.observations.iter().all(|o| o.semantics == UsageSemantics::Cumulative) {
            return earlier;
        }
        earlier.observations.retain(|o| {
            !new_ids.contains(&o.event_id) && (same_importer || new.is_empty() || o.at.is_some() && !times.contains(&o.at))
        });
        new.retain(|o| !old_ids.contains(&o.event_id));
        earlier.observations.retain(|o| {
            let count = |o: &UsageObservation| (o.at, o.input_tokens, o.output_tokens);
            let same = new.iter().position(|n| count(n) == count(o));
            same.map(|i| new.swap_remove(i)).is_none()
        });
        // What is left was compared with this reading, so it goes on with it.
        earlier.adapter_version.clone_from(&session.provenance.adapter_version);
        earlier
    }
    /// The counts kept apart for the session. The row can belong to another file, also to one that was confirmed
    /// deleted: its counts belong to the session while a file has it. An archive of schema 4 can have several
    /// rows, each with counts of its own, and the first save puts one row in their place. So they are read together.
    fn load(tx: &Transaction<'_>, key: &str, session_id: &str) -> Result<Option<Self>> {
        let mut rows = tx.prepare_cached(
            "SELECT payload FROM earlier_usage WHERE session_id=?1 ORDER BY source_key<>?2,source_key",
        )?;
        let mut rows = decode_rows::<Self, _>(&mut rows, params![session_id, key])?.into_iter();
        let Some(mut all) = rows.next() else {
            return Ok(None);
        };
        // The counts of another importer version cannot be told apart from these.
        for row in rows.filter(|row| row.adapter_version == all.adapter_version).collect::<Vec<_>>() {
            all.observations = merge_usage(&row.observations, &all.observations);
        }
        Ok(Some(all))
    }
    /// Takes the place of every row of the session. What is saved comes from the session's own usage, which has
    /// the counts of those rows already.
    fn save(&self, tx: &Transaction<'_>, key: &str, session_id: &str) -> Result<()> {
        tx.run("DELETE FROM earlier_usage WHERE session_id=?1", params![session_id])?;
        tx.run("INSERT INTO earlier_usage(source_key,session_id,payload) VALUES(?1,?2,?3)",params![key,session_id,serde_json::to_string(self)?])?;
        Ok(())
    }
    /// The usage of `session`, as read from the new file, together with the earlier counts. The new
    /// file's own count of an event it still holds is the one to keep. Another importer version may name
    /// the same events differently, and then the old counts cannot be told apart from the new ones.
    fn with(&self, session: &Session) -> Result<Usage> {
        let new = &session.usage.observations;
        let same_importer = self.adapter_version == session.provenance.adapter_version;
        let all = if same_importer { merge_usage(&self.observations, new) } else { new.clone() };
        Usage::from_observations(all).map_err(ArchiveError::Invalid)
    }
}
/// Two readings of one session in one list, without the counts of `earlier` that `new` has as well.
fn merge_usage(earlier: &[UsageObservation], new: &[UsageObservation]) -> Vec<UsageObservation> {
    let again: BTreeSet<_> = new.iter().map(|o| &o.event_id).collect();
    let count = |o: &UsageObservation| (o.at, o.input_tokens, o.output_tokens);
    let mut counts: Vec<_> = new.iter().map(count).collect();
    let mut seen = BTreeSet::new();
    let mut kept = Vec::new();
    for o in earlier {
        // An event the new reading still holds is counted from there. Without a native id its count and
        // time are the only thing the two readings can be compared by.
        let duplicate = counts.iter().position(|c| *c == count(o)).map(|i| counts.swap_remove(i)).is_some();
        if !again.contains(&o.event_id) && seen.insert(&o.event_id) && !duplicate {
            kept.push(o.clone());
        }
    }
    // A running total is the last one that was written. The clock can be set back, so the order inside a file
    // is never changed, and the same total is the same place in both, whatever its time. If only one of the two
    // readings has the end of the other, it goes on after it. Otherwise the one that ends with the higher total
    // is last, because a running total grows. For equal ones it is the one with the latest time, and a count
    // without a time is older than one with a time.
    let total = |o: &UsageObservation| (o.input_tokens, o.output_tokens);
    let same = |a: &UsageObservation, b: &UsageObservation| {
        a.event_id == b.event_id || count(a) == count(b) || (running_total(a).is_some() && running_total(b).is_some() && total(a) == total(b))
    };
    let has = |list: &[UsageObservation], last: Option<&UsageObservation>| {
        last.is_some_and(|last| list.iter().any(|o| same(o, last)))
    };
    let end = |list: &[UsageObservation]| {
        (list.last().and_then(running_total), list.iter().filter_map(|o| o.at).max())
    };
    let earlier_goes_on =
        !has(new, earlier.last()) && (has(earlier, new.last()) || end(earlier) > end(new));
    let new = new.iter().cloned();
    if earlier_goes_on { new.chain(kept).collect() } else { kept.into_iter().chain(new).collect() }
}
/// The tokens of a running total, or none for a count of another kind.
fn running_total(o: &UsageObservation) -> Option<u64> {
    (o.semantics == UsageSemantics::Cumulative)
        .then(|| o.input_tokens.unwrap_or(0).saturating_add(o.output_tokens.unwrap_or(0)))
}
/// Puts the part of a session that was appended to its file behind what the archive already holds of it. When the
/// running total of an earlier file is the last one, a lower total in the part has not come that far yet, and the
/// earlier one stays last.
fn append_to(previous: Session, session: &mut Session, earlier: Option<EarlierUsage>) -> Result<()> {
    let mut observations = previous.usage.observations.clone();
    let mut part = std::mem::take(&mut session.usage.observations);
    let last = observations.last();
    let from_earlier = earlier.is_some_and(|e| last.is_some_and(|last| e.observations.contains(last)));
    let lower = part.last().and_then(running_total) < last.and_then(running_total);
    if from_earlier && lower && part.last().is_some_and(|o| running_total(o).is_some()) {
        // Repeated events alone must not move any accepted observation. Still pass them
        // to from_observations so a changed count for the same id is refused.
        let accepted: BTreeSet<_> = observations.iter().map(|o| &o.event_id).collect();
        if part.iter().any(|o| !accepted.contains(&o.event_id)) {
            // If the part repeats the earlier total, keep that event at the
            // end. Preserve the repeat for the usual conflict check.
            if let Some(index) =
                last.and_then(|last| part.iter().position(|o| o.event_id == last.event_id))
            {
                observations.push(part.remove(index));
            }
            std::mem::swap(&mut observations, &mut part);
        }
    }
    observations.append(&mut part);
    session.usage = Usage::from_observations(observations).map_err(ArchiveError::Invalid)?;
    keep_earlier(previous, session);
    Ok(())
}
/// Carries over what the archive knows from the earlier part of a session that is appended to, or whose
/// file was replaced.
fn keep_earlier(previous: Session, session: &mut Session) {
    session.started_at = previous.started_at.or(session.started_at);
    if session.completion.is_none() && !tells_its_end(session) {
        session.completion = previous.completion;
        session.ended_at = previous.ended_at;
        if session.completion.is_some() {
            session.status = previous.status;
        }
    }
    session.project_root = session.project_root.take().or(previous.project_root);
    session.title = session.title.take().or(previous.title);
    session.model = session.model.take().or(previous.model);
    session.installation_id = session.installation_id.take().or(previous.installation_id);
    session.parent_id = session.parent_id.take().or(previous.parent_id);
    session.native_parent_id = session.native_parent_id.take().or(previous.native_parent_id);
}
/// Whether a file that took the place of an earlier one (a new generation) goes on where that one was: it
/// still holds every message accepted from it, unchanged and at its place, and only the ids differ. Those
/// of messages without a native id name the generation, so they change whenever a file is replaced: by an
/// agent that saves a new file and renames it, or by a copy that a backup brought back. A call can have got
/// its answer since, or a reader that knows more finds it now.
fn renumbered_only(
    tx: &Transaction<'_>,
    key: &str,
    generation: u64,
    normalized: &NormalizedSession,
) -> Result<bool> {
    let mut accepted = tx.prepare_cached(
        "SELECT payload FROM messages WHERE session_id=?1 AND source_key=?2 AND source_generation<?3 AND restored=0",
    )?;
    let accepted: Vec<Message> =
        decode_rows(&mut accepted, params![normalized.session.id, key, generation as i64])?;
    let new: HashMap<u32, &Message> = normalized.messages.iter().map(|m| (m.seq, m)).collect();
    let mut renumbered = false;
    for mut old in accepted {
        let Some(now) = new.get(&old.seq) else {
            return Ok(false);
        };
        renumbered |= old.id != now.id;
        old.id.clone_from(&now.id);
        if !Accepted::new(&old).is(|old| old == *now || adds_answers(old, now)) {
            return Ok(false);
        }
    }
    Ok(renumbered)
}
/// A newer importer reads a file again. A session that the older one found in the same bytes, and that is
/// not in them now, was never there: a part of another one was taken for it. One that the agent deleted
/// before is from earlier bytes, and stays. When the file grew, only a session without an id of its own
/// goes, if the file now names the one session it has. All of it only when no other file has the session,
/// and when a session of this batch has every message of it: nothing that was archived is lost.
/// Gives the token counts of a dropped session to the one that has its messages.
fn drop_misread_sessions(
    tx: &Transaction<'_>,
    key: &str,
    batch: &ImportBatch,
    listed: &[NormalizedSession],
) -> Result<HashMap<String, EarlierUsage>> {
    let mut taken_over: HashMap<String, EarlierUsage> = HashMap::new();
    let mut held = tx.prepare_cached("SELECT session_id FROM source_sessions WHERE source_key=?1")?;
    let held: Vec<String> = held.query_map(params![key], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for id in held.iter().filter(|id| listed.iter().all(|n| n.session.id != **id)) {
        let elsewhere: bool = tx.one(
            "SELECT EXISTS(SELECT 1 FROM source_sessions WHERE session_id=?1 AND source_key<>?2)",
            params![id, key],
            |r| r.get(0),
        )?;
        let named_now = matches!(listed, [only] if only.session.native_id.is_some());
        let misread = stored_session(tx, id)?.is_some_and(|s| {
            s.provenance.checkpoint.digest == batch.source.checkpoint.digest || (s.native_id.is_none() && named_now)
        });
        if elsewhere || !misread {
            continue;
        }
        let accepted = load_messages(tx, id)?;
        let Some(dropped) = stored_session(tx, id)? else {
            continue;
        };
        // Nothing says that a session with its own id and no messages is one of these: Cline's database lists
        // several, each read on its own.
        if accepted.is_empty() && dropped.native_id.is_some() {
            continue;
        }
        let Some(same) = batch.sessions.iter().find(|n| holds_all(&n.messages, &accepted)) else {
            continue;
        };
        // Two of them would mix their counts, and then neither can be told from the other.
        if taken_over.contains_key(&same.session.id) {
            continue;
        }
        taken_over.insert(same.session.id.clone(), EarlierUsage::missing_from(&dropped, &same.session));
        drop_session(tx, id)?;
    }
    Ok(taken_over)
}
/// A message the archive holds, to compare with a new reading of it. Up to 0.1.4 the data of a picture or a document
/// in a tool result was stored. It is left out now, so a message that differs from the new reading only by this data
/// is the same one, and the reading can take its place. Nothing else may differ.
struct Accepted<'a> {
    stored: &'a Message,
    cleaned: OnceCell<Option<Message>>,
}
impl<'a> Accepted<'a> {
    fn new(stored: &'a Message) -> Self {
        Self { stored, cleaned: OnceCell::new() }
    }
    fn is(&self, same: impl Fn(&Message) -> bool) -> bool {
        same(self.stored) || self.cleaned().is_some_and(same)
    }
    /// The message without the data, or none when it has no such data. Made only when it is needed, and once.
    fn cleaned(&self) -> Option<&Message> {
        self.cleaned.get_or_init(|| without_inline_data(self.stored)).as_ref()
    }
}
fn without_inline_data(stored: &Message) -> Option<Message> {
    if !stored.blocks.iter().any(|b| matches!(b, ContentBlock::ToolResult { .. })) {
        return None;
    }
    let mut cleaned = stored.clone();
    let mut dropped = false;
    for block in &mut cleaned.blocks {
        if let ContentBlock::ToolResult { output, .. } = block {
            dropped |= drop_inline_data(output);
        }
    }
    dropped.then_some(cleaned)
}
fn store_payload(tx: &Transaction<'_>, message: &Message) -> Result<()> {
    tx.run("UPDATE messages SET payload=?2 WHERE id=?1", params![message.id, serde_json::to_string(message)?])?;
    Ok(())
}
/// Takes the data of pictures out of messages that stay with another file, also from the search.
fn replace_with_cleaned(tx: &Transaction<'_>, session_id: &str, cleaned: &[Message]) -> Result<()> {
    if cleaned.is_empty() {
        return Ok(());
    }
    for message in cleaned {
        store_payload(tx, message)?;
    }
    if let Some(session) = stored_session(tx, session_id)? {
        index_session(tx, &session, &load_messages(tx, session_id)?)?;
    }
    Ok(())
}
/// Whether every one of `old` is in `new`, in the same order. The two importers may have given a message
/// another id or another time, so what counts is who wrote it and what it says.
fn holds_all(new: &[Message], old: &[Message]) -> bool {
    let content = |m: &Message| {
        let mut m = without_ids(m);
        m.session_id.clear();
        m.native_id = None;
        m.at = None;
        m.seq = 0;
        m
    };
    let mut new = new.iter();
    old.iter().all(|o| {
        let wanted = content(o);
        let wanted = Accepted::new(&wanted);
        new.any(|n| {
            wanted.is(|wanted| {
                let mut found = content(n);
                for (now, before) in found.blocks.iter_mut().zip(&wanted.blocks) {
                    if matches!(now, ContentBlock::ToolCall { .. }) && is_empty_copilot_call(before) {
                        now.clone_from(before);
                    }
                }
                found == *wanted
            })
        })
    })
}
/// Whether a reading has every message that was accepted from this source in this generation: in the same
/// session, in the same order, by the same role, with every block. A newer importer can add blocks and
/// messages, and it numbers them anew, so ids and numbers do not count. It can also find that a note of the program
/// was taken for words of the user. What it says about the session takes
/// the place of the accepted details, so no token total may be lower and nothing that `keep_earlier` keeps may be gone.
fn holds_accepted(conn: &Connection, key: &str, generation: u64, sessions: &[NormalizedSession]) -> Result<bool> {
    for new in sessions {
        let old: Option<String> = conn
            .one("SELECT payload FROM sessions WHERE id=?1", params![new.session.id], |r| r.get(0))
            .optional()?;
        let Some(old) = old else { continue };
        let (old, new): (Session, _) = (serde_json::from_str(&old)?, &new.session);
        let end_can_go = tells_its_end(new);
        if new.usage.input_tokens < old.usage.input_tokens
            || new.usage.output_tokens < old.usage.output_tokens
            || (old.title.is_some() && new.title.is_none())
            || (old.project_root.is_some() && new.project_root.is_none())
            || (old.model.is_some() && new.model.is_none())
            || (old.started_at.is_some() && new.started_at.is_none())
            || (old.ended_at.is_some() && new.ended_at.is_none() && !end_can_go)
            || (old.completion.is_some() && new.completion.is_none() && !end_can_go)
            || (old.installation_id.is_some() && new.installation_id.is_none())
            || (old.parent_id.is_some() && new.parent_id.is_none())
            || (old.native_parent_id.is_some() && new.native_parent_id.is_none())
        {
            return Ok(false);
        }
    }
    let mut stmt =
        conn.prepare_cached("SELECT payload FROM messages WHERE source_key=?1 AND source_generation=?2 ORDER BY session_id,seq")?;
    let accepted: Vec<Message> = decode_rows(&mut stmt, params![key, generation as i64])?;
    Ok(accepted.chunk_by(|a, b| a.session_id == b.session_id).all(|old| {
        let Some(new) = sessions.iter().find(|s| s.session.id == old[0].session_id) else {
            return false;
        };
        holds_messages(&new.messages, old)
    }))
}
/// Whether every one of `old` is in `new`, in the same order, with every block, as `holds_accepted` says.
fn holds_messages(new: &[Message], old: &[Message]) -> bool {
    let has_blocks = |new: &Message, old: &Message| {
        let mut blocks = new.blocks.iter();
        old.blocks.iter().all(|o| blocks.any(|n| n == o))
    };
    let mut new = new.iter();
    old.iter().all(|o| {
        let old = Accepted::new(o);
        let role = |n: &Message| n.role == o.role || (o.role == "user" && n.role == "system");
        new.any(|n| role(n) && (n.at.is_some() || o.at.is_none()) && old.is(|o| has_blocks(n, o)))
    })
}
/// Whether every stored row still appears in the reading by the native-id-aware rule, in order.
fn rows_held(stored: &[Message], new: &[Message]) -> bool {
    let mut reading = new.iter();
    stored.iter().all(|row| reading.any(|m| held_row(row, m)))
}
/// The rollout readers that prepend a fork's inherited history, see `keeps_rollouts` in the adapters.
fn keeps_fork_rollouts(adapter_id: &str) -> bool {
    matches!(adapter_id, "codex-cli" | "open-interpreter")
}
/// What merging a growing fork child's shortened reading with the stored conversation decided.
enum ForkMerge {
    /// The batch with each merged session's messages replaced by the stored inherited prefix plus
    /// the new reading, and the sessions whose stored rows the merged reading replaces.
    Merged(ImportBatch, BTreeSet<String>),
    /// The reading must be refused, with the reason the outcome carries.
    Refused(&'static str),
}
enum ForkSession {
    /// Nothing is stored from this file, or the reading still holds every stored row.
    Skip,
    /// What is stored starts with the same message as the reading, so nothing inherited is stored.
    SameStart,
    Merged(Vec<Message>),
    Refused(&'static str),
}
fn shorter_fork(reason: &str) -> ImportOutcome {
    ImportOutcome { reason: Some(reason.into()), ..Default::default() }
}
/// A fork child whose parent copy is cut or gone reads without the inherited messages, and says so
/// with a "fork_boundary" diagnostic. While the child only grows, that reading must not freeze it
/// out: the archive keeps what is stored and takes the new messages in after them. The child's own
/// stored rows must be the start of the new reading, in order, same message by same message; what
/// comes beyond them is appended after everything stored. Anything else is refused, so a shortened
/// reading never replaces a longer one and a changed own history loses nothing. None when the
/// normal rules decide, because the reading has all that is stored.
fn merge_growing_fork(
    tx: &Transaction<'_>,
    key: &str,
    batch: &ImportBatch,
    accepted: Option<u64>,
) -> Result<Option<ForkMerge>> {
    if !matches!(batch.mode, ImportMode::Snapshot)
        || !keeps_fork_rollouts(&batch.source.adapter_id)
        || !batch.diagnostics.iter().any(|d| d.code == "fork_boundary")
    {
        return Ok(None);
    }
    let holds = match accepted {
        Some(generation) => holds_accepted(tx, key, generation, &batch.sessions)?,
        None => true,
    };
    let mut merged = batch.clone();
    let mut replaced = BTreeSet::new();
    let mut same_start = false;
    for (index, normalized) in batch.sessions.iter().enumerate() {
        match merge_fork_session(tx, &batch.source, normalized)? {
            ForkSession::Skip => {}
            ForkSession::SameStart => same_start = true,
            ForkSession::Merged(messages) => {
                merged.sessions[index].messages = messages;
                replaced.insert(normalized.session.id.clone());
            }
            ForkSession::Refused(reason) => return Ok(Some(ForkMerge::Refused(reason))),
        }
    }
    Ok(if !replaced.is_empty() {
        Some(ForkMerge::Merged(merged, replaced))
    } else if holds || same_start {
        None
    } else {
        Some(ForkMerge::Refused("shorter_fork_reading"))
    })
}
/// The file that a fork's stored messages are from: the one that is read, or the same rollout before
/// Codex compressed it, unpacked it or moved it to or from its archive folder.
fn fork_owner(tx: &Transaction<'_>, source: &SourceProvenance, id: &str) -> Result<Option<SourceProvenance>> {
    let mut stmt = tx.prepare_cached(
        "SELECT DISTINCT s.provenance FROM messages m JOIN sources s ON s.source_key=m.source_key WHERE m.session_id=?1 AND m.restored=0",
    )?;
    let owners: Vec<SourceProvenance> = decode_rows(&mut stmt, params![id])?;
    if let Some(own) = owners.iter().position(|o| o.key() == source.key()) {
        return Ok(owners.into_iter().nth(own));
    }
    fn name(source: &SourceProvenance) -> &str {
        source.source_path.rsplit('/').next().unwrap_or_default().trim_end_matches(".zst")
    }
    Ok(match <[SourceProvenance; 1]>::try_from(owners) {
        Ok([other]) if name(&other) == name(source) => Some(other),
        _ => None,
    })
}
fn merge_fork_session(
    tx: &Transaction<'_>,
    source: &SourceProvenance,
    normalized: &NormalizedSession,
) -> Result<ForkSession> {
    let id = &normalized.session.id;
    let Some(owner) = fork_owner(tx, source, id)? else {
        return Ok(ForkSession::Skip);
    };
    let same_reader = owner.adapter_version == source.adapter_version;
    let mut stmt = tx.prepare_cached(
        "SELECT payload FROM messages WHERE session_id=?1 AND source_key=?2 ORDER BY seq",
    )?;
    let stored: Vec<Message> = decode_rows(&mut stmt, params![id, owner.key()])?;
    if stored.is_empty() {
        return Ok(ForkSession::Skip);
    }
    // Whether the reading still holds every stored row, by the same rule that decides which stored
    // row a new message is, so equal words said twice are not taken for one message.
    if rows_held(&stored, &normalized.messages) {
        return Ok(ForkSession::Skip);
    }
    let new = &normalized.messages;
    if new.first().is_some_and(|m| same_record(&stored[0], m)) {
        return Ok(ForkSession::SameStart);
    }
    // Another file's rows or a recovered copy decide by the rules for several files, not by this one.
    // A copy that only agreed, such as a compressed one that is gone since, has no rows here.
    let foreign: bool = tx.one(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE session_id=?1 AND (source_key<>?2 OR restored<>0))",
        params![id, owner.key()],
        |r| r.get(0),
    )?;
    if foreign {
        return Ok(ForkSession::Refused("shorter_fork_reading"));
    }
    let parent: Option<String> = match normalized.session.native_parent_id.as_deref() {
        Some(parent) => tx
            .one(
                "SELECT id FROM sessions WHERE store_id=?1 AND native_id=?2 AND id<>?3",
                params![source.store.id, parent, id],
                |r| r.get(0),
            )
            .optional()?,
        None => None,
    };
    let parent = parent.map(|parent| load_messages(tx, &parent)).transpose()?;
    let Some(split) = own_messages_start(&stored, new, parent.as_deref(), same_reader) else {
        return Ok(ForkSession::Refused("fork_own_messages_changed"));
    };
    let own = &stored[split..];
    let appended = &new[own.len()..];
    if appended.is_empty() {
        // Nothing new comes in; the refusal of a shortened reading stands.
        return Ok(ForkSession::Refused("shorter_fork_reading"));
    }
    let mut messages: Vec<Message> = Vec::with_capacity(stored.len() + appended.len());
    messages.extend(stored[..split].iter().cloned());
    for (index, row) in own.iter().enumerate() {
        // The new reading's words keep the id and the number of the stored row, so the same
        // logical message stays the same row.
        let mut message = new[index].clone();
        message.id = row.id.clone();
        message.seq = row.seq;
        messages.push(message);
    }
    // New messages go in after everything stored, in the reading's order. Their numbers cannot be
    // the ones a full reading would give them (the parent prefix records are unknown here), but
    // the order is what the display follows, and a returning parent replaces the rows wholesale.
    let mut next = stored.last().map_or(0, |m| m.seq);
    for message in appended {
        let mut message = message.clone();
        next += 1;
        message.seq = next;
        message.id =
            normalized_message_id(id, message.native_id.as_deref(), &source.key(), source.generation, message.seq);
        messages.push(message);
    }
    Ok(ForkSession::Merged(messages))
}
/// Where the messages that `new` begins with start in what is stored. What comes before them is
/// inherited, and `new` does not have it. None if that cannot be told for sure.
fn own_messages_start(stored: &[Message], new: &[Message], parent: Option<&[Message]>, same_reader: bool) -> Option<usize> {
    // A newer reader can word the same message differently, so the record it comes from decides there.
    let same = |old: &Message, now: &Message| held_row(old, now) || (!same_reader && same_record(old, now));
    let fits = |split: usize| {
        let own = &stored[split..];
        own.len() <= new.len() && own.iter().zip(new).all(|(old, now)| same(old, now))
    };
    let found: Vec<usize> = (0..stored.len()).filter(|&split| fits(split)).collect();
    // The ids that the agent gave leave no doubt.
    if let Some(&split) = found.iter().find(|&&split| stored[split..].iter().zip(new).all(|(old, now)| old.native_id.is_some() && now.native_id.is_some())) {
        return Some(split);
    }
    // Without ids equal words can be two messages. The parent's own copy tells what is inherited.
    if let Some(parent) = parent {
        let inherited = |row: &Message| parent.iter().any(|p| same_logical_message(row, p));
        let split = stored.iter().position(|row| !inherited(row)).unwrap_or(stored.len());
        if found.contains(&split) && !stored[split..].iter().any(inherited) {
            return Some(split);
        }
    }
    match found[..] {
        [split] => Some(split),
        // No message of the reading is stored, so all of them are new.
        [] if stored.iter().chain(new).all(|m| m.native_id.is_some())
            && !new.iter().any(|m| stored.iter().any(|row| row.native_id == m.native_id)) =>
        {
            Some(stored.len())
        }
        _ => None,
    }
}
/// Whether two readings of one file took these messages from the same record, whatever they say.
fn same_record(old: &Message, new: &Message) -> bool {
    (old.role == new.role || (old.role == "user" && new.role == "system"))
        && match (&old.native_id, &new.native_id) {
            (Some(old), Some(new)) => old == new,
            _ => old.at.is_some() && old.at == new.at,
        }
}
/// Whether two stored copies name the same logical message, to tell the inherited rows from the
/// child's own. The id the agent gave decides when both copies have one, so equal words said twice
/// stay two messages; without one, who wrote the message and what it says decide.
fn same_logical_message(a: &Message, b: &Message) -> bool {
    if let (Some(x), Some(y)) = (&a.native_id, &b.native_id) {
        if x != y {
            return false;
        }
    }
    let role = |x: &Message, y: &Message| x.role == y.role || (x.role == "user" && y.role == "system");
    if !role(a, b) && !role(b, a) {
        return false;
    }
    let fits = |old: &Message, new: &Message| {
        let mut blocks = new.blocks.iter();
        old.blocks.iter().all(|o| blocks.any(|n| n == o))
    };
    Accepted::new(a).is(|a| fits(a, b)) || Accepted::new(b).is(|b| fits(b, a))
}
/// Whether a new reading still holds a stored row: the same logical message, with no word lost, as
/// `holds_messages` compares. The id the agent gave gates the comparison when both readings have
/// one, so a shifted number or a new id does not make a different message, and equal words said
/// twice are not taken for one another.
fn held_row(stored: &Message, new: &Message) -> bool {
    if let (Some(x), Some(y)) = (&stored.native_id, &new.native_id) {
        if x != y {
            return false;
        }
    }
    let role = new.role == stored.role || (stored.role == "user" && new.role == "system");
    role && (new.at.is_some() || stored.at.is_none()) && Accepted::new(stored).is(|s| {
        let mut blocks = new.blocks.iter();
        s.blocks.iter().all(|o| blocks.any(|n| n == o))
    })
}
/// Whether every reading of the session says if it is over. In Kimi Code the user archives a session and can bring it
/// back, and its file says which of the two holds now. So a reading without an end takes an earlier end away.
fn tells_its_end(session: &Session) -> bool {
    session.agent_id == "kimi-code-cli"
}
/// Up to 0.1.8 the time of the last change of a Kimi Code session was stored as its end. It is not one, so nothing
/// has to keep it.
fn without_guessed_end(mut session: Session) -> Session {
    if session.agent_id == "kimi-code-cli"
        && session.completion.as_ref().is_some_and(|c| c.detail == "session state updatedAt")
    {
        session.completion = None;
        session.ended_at = None;
        session.status = "unknown".into();
    }
    session
}
/// Up to 0.1.8 a fork that Kimi Code's older engine made was stored under the id of the session it came from, which
/// was refused then. A Kimi Code file is about one session, so when it has another id now, what was stored from this
/// very file under the old one is the same session. It goes only if this reading has every message of it, also of
/// what another file added. Otherwise both stay.
fn drop_fork_under_another_id(tx: &Transaction<'_>, key: &str, batch: &ImportBatch) -> Result<()> {
    let [now] = &batch.sessions[..] else { return Ok(()) };
    if batch.source.adapter_id != "kimi-code-cli" {
        return Ok(());
    }
    let mut held = tx.prepare("SELECT session_id FROM source_sessions WHERE source_key=?1 AND session_id<>?2")?;
    let held: Vec<String> = held.query_map(params![key, now.session.id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    for id in held {
        let Some(old) = stored_session(tx, &id)?.filter(|old| old.provenance.key() == key) else { continue };
        let fewer_tokens = now.session.usage.input_tokens < old.usage.input_tokens
            || now.session.usage.output_tokens < old.usage.output_tokens;
        if !fewer_tokens && holds_messages(&now.messages, &load_messages(tx, &id)?) {
            drop_session(tx, &id)?;
        }
    }
    Ok(())
}
/// Up to 0.1.8 a thread that Open Interpreter started was stored under the id of the thread that a session began
/// with, together with it if no two of their messages had the same number. What was stored there from this very
/// file goes, if this reading has every message of it at the same place. The file is known by its name, because
/// it can have been archived or compressed since. The other thread keeps its own messages and tokens.
fn take_out_started_thread(tx: &Transaction<'_>, batch: &ImportBatch) -> Result<()> {
    let [now] = &batch.sessions[..] else { return Ok(()) };
    if batch.source.adapter_id != "open-interpreter" {
        return Ok(());
    }
    let name = batch.source.source_path.rsplit('/').next().unwrap_or_default();
    let mut held = tx.prepare(
        "SELECT o.session_id,s.provenance FROM source_sessions o JOIN sources s ON s.source_key=o.source_key
         WHERE s.store_id=?1 AND o.session_id<>?2 AND substr('/'||s.source_path,-length(?3)-1)='/'||?3",
    )?;
    let held: Vec<(String, String)> = held
        .query_map(params![batch.source.store.id, now.session.id, name.trim_end_matches(".zst")], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let places: HashMap<_, _> = now.messages.iter().map(|m| (m.seq, m)).collect();
    for (id, file) in held {
        let file: SourceProvenance = serde_json::from_str(&file)?;
        let key = file.key();
        let mut stored = tx.prepare_cached("SELECT payload FROM messages WHERE session_id=?1 AND source_key=?2 ORDER BY seq")?;
        let mut stored: Vec<Message> = decode_rows(&mut stored, params![id, key])?;
        let is_here = |old: &mut Message| {
            old.session_id.clone_from(&now.session.id);
            places.get(&old.seq).is_some_and(|m| Accepted::new(old).is(|old| same_message(old, m) || adds_answers(old, m)))
        };
        if stored.is_empty() || !stored.iter_mut().all(is_here) {
            continue;
        }
        tx.run("DELETE FROM messages WHERE session_id=?1 AND source_key=?2", params![id, key])?;
        tx.run("DELETE FROM source_sessions WHERE session_id=?1 AND source_key=?2", params![id, key])?;
        let left = load_messages(tx, &id)?;
        let Some(mut other) = stored_session(tx, &id)?.filter(|_| !left.is_empty()) else {
            drop_session(tx, &id)?;
            continue;
        };
        // That version named a count after the file and the number of the record.
        let of_file: BTreeSet<_> = (1..=file.checkpoint.records as u32)
            .map(|n| normalized_usage_id(&id, None, &key, file.generation, n))
            .collect();
        other.usage.observations.retain(|o| !of_file.contains(&o.event_id));
        other.usage = Usage::from_observations(other.usage.observations).map_err(ArchiveError::Invalid)?;
        if other.provenance.key() == key {
            // The file that is named after the thread, if there is one.
            let own: String = tx.one(
                "SELECT s.provenance FROM source_sessions o JOIN sources s ON s.source_key=o.source_key
                 WHERE o.session_id=?1 ORDER BY instr(s.source_path,?2)=0,s.source_path LIMIT 1",
                params![id, other.native_id],
                |r| r.get(0),
            )?;
            other.provenance = serde_json::from_str(&own)?;
            other.started_at = left.iter().filter_map(|m| m.at).min();
        }
        if let Some(mut earlier) = EarlierUsage::load(tx, &key, &id)? {
            earlier.observations.retain(|o| !of_file.contains(&o.event_id));
            earlier.save(tx, &other.provenance.key(), &id)?;
        }
        finish_session(tx, &mut other)?;
    }
    Ok(())
}
fn drop_session(tx: &Transaction<'_>, id: &str) -> Result<()> {
    clear_index(tx, id)?;
    tx.run("DELETE FROM messages WHERE session_id=?1", params![id])?;
    tx.run("DELETE FROM source_sessions WHERE session_id=?1", params![id])?;
    tx.run("DELETE FROM sessions WHERE id=?1", params![id])?;
    Ok(())
}
/// Up to 0.1.2 a tool call of GitHub Copilot CLI came in without its name, input and files, and had the type
/// of its event as the name. Any tool call says at least as much.
fn is_empty_copilot_call(block: &ContentBlock) -> bool {
    matches!(block, ContentBlock::ToolCall { name, input, files, .. }
        if name == "tool.execution_start" && input.is_null() && files.is_empty())
}
/// The file that was not updated, and the sessions in it when the others came in.
fn conflict_notice(source: &SourceProvenance, sessions: &[(&Session, Option<u32>)]) -> ImportDiagnostic {
    const NAMED: usize = 3;
    let mut message = format!("Not updated, conflicting messages in {}", source.source_path);
    for (i, (session, _)) in sessions.iter().take(NAMED).enumerate() {
        let name = session.title.as_deref().or(session.native_id.as_deref()).unwrap_or(&session.id);
        let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect();
        message += &format!("{} \"{name}\"", if i == 0 { ":" } else { "," });
    }
    if sessions.len() > NAMED {
        message += &format!(" and {} more", sessions.len() - NAMED);
    }
    ImportDiagnostic { source_key: source.key(), code: "conflict".into(), message, retryable: false }
}
/// The technical diagnostic. The Field Guide shows the notice.
fn conflicting_message(tx: &Transaction<'_>, source: &SourceProvenance, id: &str, seq: Option<u32>) -> Result<()> {
    let found = match seq {
        Some(seq) => format!("a different accepted message at seq {seq}"),
        None => "other words in an accepted message".into(),
    };
    diagnostic(
        tx,
        &source.adapter_id,
        &ImportDiagnostic {
            source_key: source.key(),
            code: "conflicting_sequence".into(),
            message: format!(
                "session {id} already has {found}; a rebased or conflicting event sequence was refused and accepted data preserved"
            ),
            retryable: false,
        },
    )
}
fn conflicting_sequence(
    tx: &Transaction<'_>,
    source: &SourceProvenance,
    session: &Session,
    seq: u32,
) -> Result<ImportOutcome> {
    conflicting_message(tx, source, &session.id, Some(seq))?;
    // The Field Guide needs the rejected file's relative name, even when it has no accepted checkpoint.
    diagnostic(tx, &source.adapter_id, &conflict_notice(source, &[]))?;
    Ok(ImportOutcome {
        reason: Some("conflicting_sequence".into()),
        refused: vec![session.id.clone()],
        ..Default::default()
    })
}
/// How a batch, or a part of it, is applied.
#[derive(Clone, Copy, Default)]
struct Pass<'a> {
    /// The source was noted for another read, see `read_again` in the schema.
    again: bool,
    /// Sessions that did not fit when the rest of this unchanged source was accepted.
    waiting: bool,
    /// Every session of the reading, when this batch has only some of them.
    listed: Option<&'a [NormalizedSession]>,
}
fn only(batch: &ImportBatch, keep: impl Fn(&NormalizedSession) -> bool) -> ImportBatch {
    let sessions: Vec<_> = batch.sessions.iter().filter(|n| keep(n)).cloned().collect();
    let kept = |id: &String| sessions.iter().any(|n| n.session.id == *id);
    ImportBatch {
        source: batch.source.clone(),
        mode: batch.mode.clone(),
        read_status: batch.read_status,
        // The others are stored already.
        diagnostics: batch.diagnostics.iter().filter(|d| d.code == COPIES_SHOWN).cloned().collect(),
        live_updates: batch.live_updates.iter().filter(|m| kept(&m.session_id)).cloned().collect(),
        sessions,
    }
}
/// The sessions of an unchanged source that did not come in when it was accepted: they still have what an earlier
/// reading said, or are only known from another file.
fn left_out_before(
    tx: &Transaction<'_>,
    key: &str,
    batch: &ImportBatch,
    accepted: &SourceProvenance,
) -> Result<BTreeSet<String>> {
    let mut waiting = BTreeSet::new();
    if !matches!(batch.mode, ImportMode::Snapshot) {
        return Ok(waiting);
    }
    let one = batch.sessions.len() < 2;
    let mut from_here = tx.prepare_cached("SELECT 1 FROM source_sessions WHERE source_key=?1 AND session_id=?2")?;
    for n in &batch.sessions {
        let Some(stored) = stored_session(tx, &n.session.id)? else { continue };
        let out = if stored.provenance.key() == key {
            // The only session waits when nothing came in, see `remember_refused`.
            if one { stored.provenance.generation < accepted.generation } else { stored.provenance != *accepted }
        } else {
            // A copy that went another way is a document of its own there.
            !one && !keeps_branches(&batch.source) && !from_here.exists(params![key, stored.id])?
        };
        if out {
            waiting.insert(stored.id);
        }
    }
    // What was taken back is kept out together with its conversation, also when nothing is stored of it yet.
    let with_them: Vec<_> = batch.sessions.iter().map(|n| &n.session)
        .filter(|s| batch.sessions.iter().any(|n| waiting.contains(&n.session.id) && belong_together(s, &n.session)))
        .map(|s| s.id.clone())
        .collect();
    waiting.extend(with_them);
    Ok(waiting)
}
/// What is stored of a session and stays when a new reading of its file is written.
struct Beside {
    /// Id, number, and whether it is from the same file.
    rows: Vec<(String, u32, bool)>,
    /// A message from an earlier reading of the same file is not at its place in this one.
    own_moved: bool,
}
enum Fits {
    Yes,
    /// Another message has this number.
    OtherAt(u32),
    /// A message says something else now.
    OtherWords,
}
impl Beside {
    /// `replaced` is the generation whose messages this reading replaces anyway.
    fn load(tx: &Transaction<'_>, key: &str, new: &NormalizedSession, replaced: Option<u64>) -> Result<Self> {
        let mut stmt = tx.prepare_cached(
            "SELECT id,seq,source_key=?2 FROM messages
             WHERE session_id=?1 AND restored=0 AND NOT (source_key=?2 AND source_generation IS ?3)",
        )?;
        let rows: Vec<(String, u32, bool)> = stmt
            .query_map(params![new.session.id, key, replaced.map(|g| g as i64)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut own_moved = false;
        if rows.iter().any(|(_, _, own)| *own) {
            let now: HashMap<_, _> = new.messages.iter().map(|m| (m.id.as_str(), m.seq)).collect();
            own_moved = rows.iter().any(|(id, seq, own)| *own && now.get(id.as_str()) != Some(seq));
        }
        Ok(Self { rows, own_moved })
    }
    /// Whether the reading can be written beside these rows, or, when it takes the place of those from its own
    /// file (`carried_on`), beside the others.
    fn fits(&self, tx: &Transaction<'_>, new: &NormalizedSession, carried_on: bool) -> Result<Fits> {
        let rows = || self.rows.iter().filter(|(_, _, own)| !(carried_on && *own));
        if rows().next().is_none() {
            return Ok(Fits::Yes);
        }
        let places: HashMap<u32, &str> = rows().map(|(id, seq, _)| (*seq, id.as_str())).collect();
        let ids: BTreeSet<&str> = places.values().copied().collect();
        if let Some(m) = new.messages.iter().find(|m| places.get(&m.seq).is_some_and(|id| *id != m.id)) {
            return Ok(Fits::OtherAt(m.seq));
        }
        for m in new.messages.iter().filter(|m| ids.contains(m.id.as_str())) {
            let old: String = tx.one("SELECT payload FROM messages WHERE id=?1", params![m.id], |r| r.get(0))?;
            let old: Message = serde_json::from_str(&old)?;
            if old != *m && !Accepted::new(&old).is(|old| old == m) {
                return Ok(Fits::OtherWords);
            }
        }
        Ok(Fits::Yes)
    }
}
/// What the reader found out about copies, see `CopiesShown` in the model.
fn copies_shown(batch: &ImportBatch) -> CopiesShown {
    let told = batch.diagnostics.iter().find(|d| d.code == COPIES_SHOWN);
    told.and_then(|d| serde_json::from_str(&d.message).ok()).unwrap_or_default()
}
/// Whether a reading has every message that is stored of this session from the same file, in any order. The id that
/// the agent gave tells which one it is. Each stored message needs one of its own, unless the file says that it is a
/// copy. A newer reader can show more of it, never less.
fn accounts_for(
    tx: &Transaction<'_>,
    key: &str,
    new: &NormalizedSession,
    batch: &ImportBatch,
    copies: &CopiesShown,
) -> Result<bool> {
    let mut stmt = tx.prepare_cached("SELECT payload FROM messages WHERE session_id=?1 AND source_key=?2 ORDER BY seq")?;
    let stored: Vec<Message> = decode_rows(&mut stmt, params![new.session.id, key])?;
    let by_id = |messages: &'_ [Message]| -> HashMap<String, usize> {
        messages.iter().enumerate().filter_map(|(i, m)| Some((m.native_id.clone()?, i))).collect()
    };
    let now = by_id(&new.messages);
    // A copy can be shown in the conversation or in what was taken back in it.
    let other = batch.sessions.iter().find(|n| belong_together(&n.session, &new.session));
    let other = other.map_or(&[][..], |n| &n.messages);
    let there = by_id(other);
    let copies = [&new.session.native_id, &new.session.native_parent_id].into_iter().flatten().find_map(|id| copies.get(id));
    let known: BTreeSet<_> = stored.iter().filter_map(|m| m.native_id.as_deref()).collect();
    // The agent can have written a message again under another id. Then its time and its words tell which one it is.
    let mut others: Vec<_> =
        new.messages.iter().filter(|m| m.native_id.as_deref().is_none_or(|id| !known.contains(id))).collect();
    let mut holds = |old: &Message| {
        let same_time = |now: &Message| old.at.is_some() && old.at == now.at;
        if let Some(id) = &old.native_id {
            if let Some(&i) = now.get(id) {
                let now = &new.messages[i];
                return (old.at.is_none() || same_time(now)) && still_says(old, now, true);
            }
            if let Some(shown) = copies.and_then(|c| c.get(id)) {
                let shown = now.get(shown).map(|&i| &new.messages[i]).or_else(|| there.get(shown).map(|&i| &other[i]));
                return shown.is_some_and(|now| still_says(old, now, false) || (same_time(now) && is_shortened(old, now)));
            }
        }
        let found = others.iter().position(|now| same_time(now) && still_says(old, now, false));
        found.map(|i| others.remove(i)).is_some()
    };
    // The data of a picture is not kept, see `Accepted`.
    Ok(stored.iter().all(|old| holds(old) || without_inline_data(old).is_some_and(|old| holds(&old))))
}
/// Whether a message of a new reading says all that the stored one said.
/// `longer`: it is known to be the same message, so it can have been written on since.
fn still_says(old: &Message, now: &Message, longer: bool) -> bool {
    let words = |old: &str, now: &str| now.trim() == old.trim() || (longer && now.trim_start().starts_with(old.trim()));
    let holds = |now: &ContentBlock, old: &ContentBlock| match (old, now) {
        _ if old == now => true,
        (
            ContentBlock::ToolCall { call_id, native_id, name, input, files },
            ContentBlock::ToolCall { call_id: now_id, native_id: now_native, name: now_name, input: now_input, files: now_files },
        ) => {
            let same_id = match (native_id, now_native) {
                (Some(old), Some(now)) => old == now,
                _ => call_id == now_id,
            };
            // Without an id of the agent, a copy got another one from the reader.
            let no_id = native_id.is_none() && now_native.is_none();
            // An older reader did not find the name and the input of some calls. Then only the id says which one it is.
            let same_words = if name == "unknown" && input.is_null() {
                same_id
            } else {
                (same_id || no_id) && name == now_name && input == now_input
            };
            same_words && files.iter().all(|f| now_files.contains(f))
        }
        (ContentBlock::Text { text: old }, ContentBlock::Text { text: now }) => words(old, now),
        // It read the answer of a tool as text.
        (ContentBlock::Text { text: old }, ContentBlock::ToolResult { output: serde_json::Value::String(now), .. }) => words(old, now),
        (
            ContentBlock::ToolResult { call_id, output: serde_json::Value::String(old), is_error: before },
            ContentBlock::ToolResult { call_id: now_id, output: serde_json::Value::String(now), is_error },
        ) => (call_id == now_id || call_id.is_empty() || now_id.is_empty()) && before == is_error && words(old, now),
        _ => false,
    };
    let role = now.role == old.role || (old.role == "user" && now.role == "system");
    role && Accepted::new(old).is(|old| {
        // Every block has one of its own, in any order: the parts of a message can be sorted better now.
        let mut blocks: Vec<_> = now.blocks.iter().collect();
        old.blocks.iter().all(|o| {
            let found = blocks.iter().position(|n| *n == o).or_else(|| blocks.iter().position(|n| holds(n, o)));
            found.map(|i| blocks.swap_remove(i)).is_some()
                || matches!(o, ContentBlock::Text { text } if text.trim().is_empty())
        })
    })
}
/// Whether a copy of a tool answer, as the file says it is, has only the note that Hermes left when it shortened it.
fn is_shortened(old: &Message, now: &Message) -> bool {
    let size = |m: &Message| m.blocks.iter().map(|b| b.search_text().len()).sum::<usize>();
    fn calls(m: &Message) -> impl Iterator<Item = &String> {
        m.blocks.iter().filter_map(|b| match b {
            ContentBlock::ToolResult { call_id, .. } => Some(call_id),
            _ => None,
        })
    }
    // Up to 0.1.8 the answer was stored as text, without the id of its call.
    let same_call = calls(old).next().is_none() || calls(old).eq(calls(now));
    old.role == "tool" && now.role == "tool" && same_call && size(old) < size(now)
}
/// What another file of the same store has of a session, compared with the file that is read now.
enum OtherFile {
    /// With the messages whose picture data the new reading leaves out, as they are without it.
    HasAll { cleaned: Vec<Message> },
    HasLess,
    /// A better placed transcript disagrees with an archived branch.
    Fork,
    /// This file disagrees with the session, which stays where it is. It gets a document of its own.
    Branch,
    /// A known backup can supply only the part beyond the owner's messages.
    Restore { common: usize },
    Conflict(u32),
}
/// Compares a session with what the archive holds of it from another file. `None`: no other file has it, or
/// the two went different ways, and then neither can stand for the other.
fn against_other_file(
    tx: &Transaction<'_>,
    key: &str,
    normalized: &NormalizedSession,
    replay: bool,
) -> Result<Option<OtherFile>> {
    let Some(stored) = stored_session(tx, &normalized.session.id)?.filter(|s| s.provenance.key() != key) else {
        return Ok(None);
    };
    // A request is for a whole source. Only sessions already shared with it qualify.
    if replay && !tx.prepare_cached(
        "SELECT 1 FROM source_sessions WHERE source_key=?1 AND session_id=?2
         UNION ALL SELECT 1 FROM messages WHERE source_key=?1 AND session_id=?2 AND restored=1",
    )?.exists(params![key, stored.id])? {
        return Ok(None);
    }
    // A changed copy must cover the entire accepted history to take over. Only
    // an unchanged copy filling a gap compares with the live owner's part alone.
    let recovering = replay && tx.prepare_cached(
        "SELECT 1 FROM sources WHERE source_key=?1 AND tombstoned=0",
    )?.exists(params![stored.provenance.key()])?;
    let mut real = tx.prepare_cached("SELECT payload FROM messages WHERE session_id=?1 AND restored=0 ORDER BY seq")?;
    let mut accepted = if recovering { decode_rows(&mut real, params![stored.id])? } else { load_messages(tx, &stored.id)? };
    // Cline gives the old task's messages IDs and times when it continues
    // them as a session. Compare the words before treating that as a fork.
    if let Some(comparison) = cline_continuation(&stored, &accepted, normalized) {
        return Ok(Some(comparison));
    }
    let branches = keeps_branches(&normalized.session.provenance);
    let mut cleaned = same_start(&accepted, &normalized.messages);
    if let Err(at) = cleaned {
        // One of the two can have been read, or written, before the tools it called had answered.
        if !recovering && has_answers_too(&normalized.messages, &accepted) {
            return Ok(Some(OtherFile::HasLess));
        }
        if !recovering && has_answers_too(&accepted, &normalized.messages) {
            return Ok(Some(OtherFile::HasAll { cleaned: vec![] }));
        }
        // A backup made while the last reply was being written has nothing of its own.
        if branches && holds_words(&accepted, &normalized.messages) {
            return Ok(Some(OtherFile::HasAll { cleaned: vec![] }));
        }
        if branches && holds_words(&normalized.messages, &accepted) {
            return Ok(Some(OtherFile::HasLess));
        }
        // Only a complete new reading in the agent's normal location can
        // displace an archived fork. Do not repurpose a combined history.
        if normalized.session.transcript_priority() > stored.transcript_priority()
            && tx.prepare_cached(
                "SELECT 1 FROM source_sessions WHERE session_id=?1 AND source_key=?2
                 AND NOT EXISTS (SELECT 1 FROM messages WHERE session_id=?1
                     AND (source_key<>?2 OR source_generation<>?3 OR restored=1))",
            )?.exists(params![stored.id, stored.provenance.key(), stored.provenance.generation as i64])?
            && stored_session(tx, &copy_id(&stored))?.is_none()
        {
            return Ok(Some(OtherFile::Fork));
        }
        // Recovered rows only fill gaps. A copy that goes on in another way there is
        // compared with what the owner itself has, as if nothing had been recovered.
        let another_way = || Ok(branches.then_some(OtherFile::Branch));
        if recovering || !tx.prepare_cached(
            "SELECT 1 FROM messages WHERE session_id=?1 AND restored=1 AND seq=?2",
        )?.exists(params![stored.id, accepted[at].seq])? {
            return another_way();
        }
        accepted = decode_rows(&mut real, params![stored.id])?;
        cleaned = same_start(&accepted, &normalized.messages);
        if cleaned.is_err() {
            return another_way();
        }
    }
    let Ok(cleaned) = cleaned else {
        return Ok(None);
    };
    let (old, new) = (accepted.len(), normalized.messages.len());
    let tokens = |u: &Usage| u.input_tokens.unwrap_or(0).saturating_add(u.output_tokens.unwrap_or(0));
    let more = new > old || (new == old && tokens(&normalized.session.usage) > tokens(&stored.usage));
    if recovering && more {
        // Another copy may already have filled a gap. Only skip an identical
        // message, and check the whole batch before restoring any of it.
        let mut rows = tx.prepare_cached("SELECT payload FROM messages WHERE session_id=?1 AND restored=1")?;
        let recovered: Vec<Message> = decode_rows(&mut rows, params![stored.id])?;
        let positions: HashMap<_, _> = recovered.iter().map(|m| (m.seq, m)).collect();
        let ids: HashMap<_, _> = recovered.iter().map(|m| (&m.id, m.seq)).collect();
        for m in &normalized.messages {
            if positions.get(&m.seq).is_some_and(|old| !same_message(old, m))
                || ids.get(&m.id).is_some_and(|seq| *seq != m.seq)
            {
                return Ok(Some(if branches { OtherFile::Branch } else { OtherFile::Conflict(m.seq) }));
            }
        }
        return Ok(Some(OtherFile::Restore { common: old }));
    }
    Ok(Some(if more { OtherFile::HasLess } else { OtherFile::HasAll { cleaned } }))
}
/// The agents with one file per conversation, whose whole folder is read, so also a backup next to it. A copy
/// that went another way is kept as a document of its own there. For the others it is refused and named.
fn keeps_branches(source: &SourceProvenance) -> bool {
    matches!(source.adapter_id.as_str(), "cline" | "roo-code" | "kilo-code" | "continue")
}
fn copy_id(session: &Session) -> String {
    normalized_session_id(&session.provenance.store.id, None, &session.provenance.source_path)
}

fn name_saved_copy(copy: &mut Session) {
    copy.id = copy_id(copy);
    copy.native_id = None;
    copy.title = Some(format!("Saved copy of {}", copy.title.as_deref().unwrap_or(&copy.provenance.source_path)));
}
/// The same reading as a document that is named after its file instead of the agent's session.
fn as_saved_copy(batch: &ImportBatch) -> ImportBatch {
    let mut batch = batch.clone();
    let (key, generation) = (batch.source.key(), batch.source.generation);
    for n in &mut batch.sessions {
        name_saved_copy(&mut n.session);
        for m in &mut n.messages {
            m.session_id.clone_from(&n.session.id);
            m.id = normalized_message_id(&n.session.id, m.native_id.as_deref(), &key, generation, m.seq);
        }
    }
    batch
}
/// Takes a file out of a session that another file has. Messages that it had put into a gap there go with it.
fn leave_session(tx: &Transaction<'_>, key: &str, id: &str) -> Result<()> {
    if tx.run("DELETE FROM messages WHERE session_id=?1 AND source_key=?2 AND restored=1", params![id, key])? > 0 {
        // A third file can still have them.
        read_others_again(tx, key, id)?;
        if let Some(mut owner) = stored_session(tx, id)? {
            finish_session(tx, &mut owner)?;
        }
    }
    tx.run("DELETE FROM source_sessions WHERE source_key=?1 AND session_id=?2", params![key, id])?;
    Ok(())
}
/// Whether a new reading of a session leaves out words the archive has of it now. A last reply that grew has them.
fn loses_words(tx: &Transaction<'_>, id: &str, new: &NormalizedSession) -> Result<bool> {
    Ok(!holds_words(&new.messages, &load_messages(tx, id)?))
}
/// Whether `all` starts with every message of `part`, whose last reply can still have been growing.
fn holds_words(all: &[Message], part: &[Message]) -> bool {
    part.len() <= all.len() && session_continues_task(part, all)
}

/// Tells whether a message of one reading of a session is in `list`, another reading or what was taken back in it.
/// Without an id of its own it has to be at the same place. That is looked up first, because a message can be long.
fn is_in(list: &[Message]) -> impl Fn(&Message) -> bool + '_ {
    let ids: BTreeSet<_> = list.iter().filter_map(|m| m.native_id.as_deref()).collect();
    let places: HashMap<_, _> = list.iter().filter(|m| m.native_id.is_none()).map(|m| (m.seq, m)).collect();
    let plain = |m: &Message| {
        let mut m = without_ids(m);
        m.session_id.clear();
        m
    };
    move |m| match m.native_id.as_deref() {
        Some(id) => ids.contains(id),
        None => places.get(&m.seq).is_some_and(|other| {
            let other = plain(other);
            Accepted::new(m).is(|m| plain(m) == other)
        }),
    }
}
/// Moves the messages that a file says were taken back out of the conversation, together with their tokens.
/// They come back below in the session for them. When another file has the conversation, only if nothing else
/// differs. Gives the conversations that changed, and those that stay as they are, because a message there has the ID
/// of one that was taken back and says something else, with its number.
fn set_taken_back_apart<'a>(
    tx: &Transaction<'_>,
    source: &SourceProvenance,
    sessions: &'a [NormalizedSession],
) -> Result<(BTreeSet<String>, Vec<(&'a Session, u32)>)> {
    let key = source.key();
    let key = key.as_str();
    let (mut changed, mut other_words) = (BTreeSet::new(), Vec::new());
    for back in sessions {
        let Some(now) = sessions.iter().find(|n| is_taken_back_in(&back.session, &n.session)) else { continue };
        let id = &now.session.id;
        let Some(mut stored) = stored_session(tx, id)? else { continue };
        let (gone, left): (Vec<_>, Vec<_>) = load_messages(tx, id)?.into_iter().partition(is_in(&back.messages));
        let covers = || left.len() <= now.messages.len() && same_start(&left, &now.messages).is_ok();
        if gone.is_empty() || (stored.provenance.key() != key && !covers()) {
            continue;
        }
        let taken_back = by_native_id(&back.messages);
        let mut other = None;
        for m in &gone {
            let same = m.native_id.as_deref().and_then(|id| taken_back.get(id)).is_none_or(|now| says_no_less(m, now));
            // The file can write its own message anew while it goes on, as everywhere else.
            if !same && !is_from(tx, &m.id, key, source.generation)? {
                other = Some(m.seq);
                break;
            }
        }
        if let Some(seq) = other {
            other_words.push((&now.session, seq));
            continue;
        }
        for m in &gone {
            tx.run("DELETE FROM messages WHERE id=?1", params![m.id])?;
        }
        let without = |all: &[UsageObservation]| without_counts(all, &back.session.usage.observations);
        if let Some(mut earlier) = EarlierUsage::load(tx, key, id)? {
            earlier.observations = without(&earlier.observations);
            earlier.save(tx, key, id)?;
        }
        stored.usage = Usage::from_observations(without(&stored.usage.observations)).map_err(ArchiveError::Invalid)?;
        write_session(tx, &stored)?;
        changed.insert(id.clone());
    }
    Ok((changed, other_words))
}
/// What is stored of a conversation as taken back: the messages of which this very file said so (`own`), or the others.
fn stored_as_taken_back(
    tx: &Transaction<'_>,
    source: &SourceProvenance,
    conversation: &Session,
    own: bool,
) -> Result<Option<(Session, Vec<Message>)>> {
    let Some(native_id) = &conversation.native_id else { return Ok(None) };
    let id = stable_session_id(&conversation.provenance.store.id, &taken_back_id(native_id));
    let Some(back) = stored_session(tx, &id)?.filter(|back| is_taken_back_in(back, conversation)) else { return Ok(None) };
    let mut stored = tx.prepare_cached(
        "SELECT payload FROM messages WHERE session_id=?1 AND (source_key=?2 AND source_generation=?3)=?4 ORDER BY seq",
    )?;
    let messages: Vec<Message> = decode_rows(&mut stored, params![id, source.key(), source.generation as i64, own])?;
    Ok((!messages.is_empty()).then_some((back, messages)))
}
/// An older copy of a file still has turns in the conversation that were taken back since. They stay where they are
/// stored, so this gives the reading without them, or none when it has no such turns. A message with the ID of one of
/// them that says something else is from another history: its number, for each conversation that has one. Turns that
/// the stored conversation still has are left alone.
fn without_taken_back(tx: &Transaction<'_>, batch: &ImportBatch) -> Result<(Option<ImportBatch>, HashMap<String, u32>)> {
    let (mut without, mut other_words) = (None::<ImportBatch>, HashMap::new());
    if !matches!(batch.mode, ImportMode::Snapshot) {
        return Ok((without, other_words));
    }
    let key = batch.source.key();
    for (i, n) in batch.sessions.iter().enumerate() {
        let Some((back, mut stored)) = stored_as_taken_back(tx, &batch.source, &n.session, false)? else { continue };
        // A copy was made while they were taken back, and the conversation went on with them. There they stay.
        let conversation = load_messages(tx, &n.session.id)?;
        let still_there = is_in(&conversation);
        stored.retain(|m| !still_there(m));
        if stored.is_empty() {
            continue;
        }
        if has_only_what_was_taken_back(tx, &key, n, &batch.sessions)? {
            continue;
        }
        let (taken_back, by_id) = (is_in(&stored), by_native_id(&stored));
        let is_same = |m: &Message| {
            let old = m.native_id.as_deref().and_then(|id| by_id.get(id));
            old.is_none_or(|old| says_no_less(old, m) || says_no_less(m, old))
        };
        if !n.messages.iter().any(&taken_back) {
            continue;
        }
        if let Some(m) = n.messages.iter().find(|m| taken_back(m) && !is_same(m)) {
            other_words.insert(n.session.id.clone(), m.seq);
            continue;
        }
        // Some agents number what is left anew, and the others keep every message at its place in the file.
        let mut place = tx.prepare_cached("SELECT seq FROM messages WHERE id=?1")?;
        let mut anew = false;
        for m in n.messages.iter().filter(|m| m.native_id.is_some() && !taken_back(m)) {
            let stored: Option<u32> = place.query_row(params![m.id], |r| r.get(0)).optional()?;
            if stored.is_some() {
                anew = stored != Some(m.seq);
                if anew {
                    break;
                }
            }
        }
        let now = &mut without.get_or_insert_with(|| batch.clone()).sessions[i];
        let (mut gone, mut gone_at) = (0, BTreeSet::new());
        now.messages.retain_mut(|m| {
            if taken_back(m) {
                gone += 1;
                gone_at.insert(m.at);
                return false;
            }
            if anew {
                m.seq -= gone;
                m.id = normalized_message_id(&m.session_id, m.native_id.as_deref(), &key, batch.source.generation, m.seq);
            }
            true
        });
        now.session.turns = count_turns(&now.messages);
        // The tokens of what the same file shows again are not among them, see `bring_back`.
        let shown_at: BTreeSet<_> = now.messages.iter().map(|m| m.at).filter(|at| !gone_at.contains(at)).collect();
        let taken: Vec<_> = back.usage.observations.iter().filter(|o| !shown_at.contains(&o.at)).cloned().collect();
        let left = without_counts(&now.session.usage.observations, &taken);
        now.session.usage = Usage::from_observations(left).map_err(ArchiveError::Invalid)?;
    }
    Ok((without, other_words))
}
/// The file that took turns back has them in the conversation again. They leave the session for them, with their
/// tokens, and the conversation gets them from this reading.
fn bring_back(tx: &Transaction<'_>, batch: &ImportBatch) -> Result<()> {
    for n in &batch.sessions {
        let Some((mut back, stored)) = stored_as_taken_back(tx, &batch.source, &n.session, true)? else { continue };
        let (shown, now) = (is_in(&n.messages), by_native_id(&n.messages));
        let is_same = |m: &Message| {
            let now = m.native_id.as_deref().and_then(|id| now.get(id));
            now.is_none_or(|now| says_no_less(m, now))
        };
        let again: Vec<_> = stored.iter().filter(|m| shown(m) && is_same(m)).collect();
        if again.is_empty() {
            continue;
        }
        for m in &again {
            tx.run("DELETE FROM messages WHERE id=?1", params![m.id])?;
        }
        let stay = load_messages(tx, &back.id)?;
        if stay.is_empty() && !batch.sessions.iter().any(|other| other.session.id == back.id) {
            drop_session(tx, &back.id)?;
            continue;
        }
        // An older copy can show the turns that stay here too. Their counts stay with them.
        let stay_at: BTreeSet<_> = stay.iter().map(|m| m.at).collect();
        let again_at: BTreeSet<_> = again.iter().map(|m| m.at).collect();
        let mut counts = n.session.usage.observations.clone();
        counts.retain(|o| again_at.contains(&o.at) || !stay_at.contains(&o.at));
        if let Some(mut earlier) = EarlierUsage::load(tx, &batch.source.key(), &back.id)? {
            earlier.observations = without_counts(&earlier.observations, &counts);
            earlier.save(tx, &batch.source.key(), &back.id)?;
        }
        let left = without_counts(&back.usage.observations, &counts);
        back.usage = Usage::from_observations(left).map_err(ArchiveError::Invalid)?;
        finish_session(tx, &mut back)?;
    }
    Ok(())
}
/// This file does not say any more that some turns were taken back, but another one did, so they stay in the session
/// for them. Gives the counts that stay with them, or none when there are no such turns.
fn said_by_another_too(
    tx: &Transaction<'_>,
    batch: &ImportBatch,
    previous: &Session,
    back: &Session,
) -> Result<Option<EarlierUsage>> {
    let Some(n) = batch.sessions.iter().find(|n| is_taken_back_in(back, &n.session)) else { return Ok(None) };
    let Some((_, stay)) = stored_as_taken_back(tx, &batch.source, &n.session, false)? else { return Ok(None) };
    let mut earlier = EarlierUsage::load(tx, &batch.source.key(), &back.id)?.unwrap_or_else(|| EarlierUsage {
        adapter_version: previous.provenance.adapter_version.clone(),
        observations: vec![],
    });
    if earlier.adapter_version != previous.provenance.adapter_version {
        return Ok(None);
    }
    let at: BTreeSet<_> = stay.iter().map(|m| m.at).collect();
    let known = [&earlier.observations[..], &back.usage.observations].concat();
    let mut left = without_counts(&previous.usage.observations, &known);
    left.retain(|o| at.contains(&o.at));
    if left.is_empty() {
        return Ok(None);
    }
    earlier.observations.extend(left);
    Ok(Some(earlier))
}
/// The counts of `all` without those that `taken` has too. An ID names the session as well, so the count and the
/// time tell which ones are the same.
fn without_counts(all: &[UsageObservation], taken: &[UsageObservation]) -> Vec<UsageObservation> {
    let count = |o: &UsageObservation| (o.at, o.input_tokens, o.output_tokens);
    let mut taken: Vec<_> = taken.iter().map(count).collect();
    let mut all = all.to_vec();
    all.retain(|o| taken.iter().position(|c| *c == count(o)).map(|i| taken.swap_remove(i)).is_none());
    all
}
fn by_native_id(messages: &[Message]) -> HashMap<&str, &Message> {
    messages.iter().filter_map(|m| Some((m.native_id.as_deref()?, m))).collect()
}
/// Whether two messages with one ID of the agent are the same one, and the new reading has all of it.
fn says_no_less(old: &Message, now: &Message) -> bool {
    (old.at.is_none() || old.at == now.at) && still_says(old, now, true)
}
/// Whether a stored message was read from this very file.
fn is_from(tx: &Transaction<'_>, id: &str, key: &str, generation: u64) -> Result<bool> {
    let mut found = tx.prepare_cached("SELECT 1 FROM messages WHERE id=?1 AND source_key=?2 AND source_generation=?3")?;
    Ok(found.exists(params![id, key, generation as i64])?)
}
fn belong_together(a: &Session, b: &Session) -> bool {
    is_taken_back_in(a, b) || is_taken_back_in(b, a)
}
fn is_taken_back_in(back: &Session, conversation: &Session) -> bool {
    conversation.native_id.is_some()
        && back.native_parent_id == conversation.native_id
        && back.native_id == conversation.native_id.as_deref().map(taken_back_id)
}
/// Whether this is an older copy of a conversation: all it has beyond the other file was taken back there since.
fn has_only_what_was_taken_back(
    tx: &Transaction<'_>,
    key: &str,
    copy: &NormalizedSession,
    sessions: &[NormalizedSession],
) -> Result<bool> {
    let session = &copy.session;
    let Some(native_id) = &session.native_id else { return Ok(false) };
    if sessions.iter().any(|n| is_taken_back_in(&n.session, session)) {
        return Ok(false);
    }
    let back = load_messages(tx, &stable_session_id(&session.provenance.store.id, &taken_back_id(native_id)))?;
    if back.is_empty() || stored_session(tx, &session.id)?.is_none_or(|s| s.provenance.key() == key) {
        return Ok(false);
    }
    let taken_back = is_in(&back);
    let left: Vec<_> = copy.messages.iter().filter(|m| !taken_back(m)).cloned().collect();
    let accepted = load_messages(tx, &session.id)?;
    Ok(left.len() < copy.messages.len() && left.len() <= accepted.len() && same_start(&accepted, &left).is_ok())
}

/// Keep the old branch as a document identified by its original file. Its
/// counts stay with it. The caller rebuilds the native session and its search
/// index in the same transaction, without inheriting this branch's metadata.
fn save_fork(tx: &Transaction<'_>, mut copy: Session) -> Result<()> {
    let key = copy.provenance.key();
    let original = copy.id.clone();
    name_saved_copy(&mut copy);
    write_session(tx, &copy)?;
    tx.run("UPDATE source_sessions SET session_id=?1 WHERE source_key=?2 AND session_id=?3",
        params![copy.id, key, original])?;
    tx.run("UPDATE earlier_usage SET session_id=?1 WHERE session_id=?2", params![copy.id, original])?;
    let mut messages = load_messages(tx, &original)?;
    for m in &mut messages {
        let old = m.id.clone();
        m.session_id.clone_from(&copy.id);
        m.id = normalized_message_id(&copy.id, m.native_id.as_deref(), &key, copy.provenance.generation, m.seq);
        tx.run("UPDATE messages SET id=?1,session_id=?2,payload=?3 WHERE id=?4",
            params![m.id, copy.id, serde_json::to_string(m)?, old])?;
    }
    index_session(tx, &copy, &messages)
}

/// Compares a task with the Cline session that continues it. Anything else goes through the usual check.
fn cline_continuation(stored: &Session, old: &[Message], new: &NormalizedSession) -> Option<OtherFile> {
    let (task, session) = if is_cline_task(stored) && new.session.transcript_priority() == 2 {
        (old, new.messages.as_slice())
    } else if is_cline_task(&new.session) && stored.transcript_priority() == 2 {
        (new.messages.as_slice(), old)
    } else {
        return None;
    };
    if !cline_session_continues_task(task, session) {
        return None;
    }
    // A single running total cannot represent two counts that each exceed the other
    // in one direction. Let both files keep their observations in that case.
    if !comparable_counts(stored, &new.session) {
        return Some(OtherFile::Branch);
    }
    // The comparison above already showed the session has every word of the task, so the session wins
    // whatever the message counts say: message boundaries do not count in it.
    Some(if new.session.transcript_priority() == 2 { OtherFile::HasLess } else { OtherFile::HasAll { cleaned: vec![] } })
}

/// The files of an old Cline task. One of them names the source.
const TASK_FILES: [&str; 3] = ["task_metadata.json", "api_conversation_history.json", "ui_messages.json"];

/// Whether this is a reading of a Cline task and not of a session, also from a backup folder.
fn is_cline_task(session: &Session) -> bool {
    let path = &session.provenance.source_path;
    session.provenance.adapter_id == "cline"
        && session.transcript_priority() < 2
        && path.rsplit('/').next().is_some_and(|name| TASK_FILES.contains(&name))
}
fn fewer_tokens(a: &Usage, b: &Usage) -> bool {
    a.input_tokens < b.input_tokens || a.output_tokens < b.output_tokens
}

fn comparable_counts(a: &Session, b: &Session) -> bool {
    !fewer_tokens(&a.usage, &b.usage) || !fewer_tokens(&b.usage, &a.usage)
}

/// The one count of a task has the same id as the one of the session that continues it, because the id is made from
/// the session's. Under a name of its own it is kept, and the higher of the two running totals is the last one.
/// Cline adds the tokens of the task to the session, so the session normally says more.
fn name_task_usage(task: &mut Session, session_id: &str) {
    let shared = stable_id("usage-summary", &[session_id]);
    let own = stable_id("usage-summary", &[&copy_id(task)]);
    for o in task.usage.observations.iter_mut().filter(|o| o.event_id == shared) {
        o.event_id.clone_from(&own);
    }
}
/// Gives messages of a session the times that the same words have in `earlier`, where those are earlier. Cline does
/// not take the times of a task along: in the session the old messages have the time at which it was continued. Only
/// a time from before `start`, where the session's own file says that it began, can come from the task. The rule is the
/// same for the stored session and for every reading of its file, so that the two agree. Returns the places of the
/// changed ones.
fn take_times(earlier: &[Message], now: &mut [Message], start: Option<i64>) -> Vec<usize> {
    let mut changed = Vec::new();
    let mut last = None;
    for (from, to) in cline_shared_words(earlier, now).0 {
        // A message that has the words of several gets the time of the first one.
        if last.replace(to) == Some(to) {
            continue;
        }
        let Some(at) = earlier[from].at.filter(|at| start.is_none_or(|start| *at < start)) else { continue };
        if now[to].at.is_none_or(|now| at < now) {
            now[to].at = Some(at);
            changed.push(to);
        }
    }
    changed
}
/// A reading of a session with the times of the task it continues. The archive knows them from the task, or from the
/// last reading of the session, which got them the same way, so they stay when the task's files are gone. None when
/// the reading is right as it is.
fn with_task_times(tx: &Transaction<'_>, batch: &ImportBatch) -> Result<Option<ImportBatch>> {
    let [now] = &batch.sessions[..] else { return Ok(None) };
    if !matches!(batch.mode, ImportMode::Snapshot) || now.session.transcript_priority() != 2 {
        return Ok(None);
    }
    let Some(stored) = stored_session(tx, &now.session.id)? else { return Ok(None) };
    let start = now.session.started_at;
    if is_cline_task(&stored) {
        if !comparable_counts(&stored, &now.session) {
            return Ok(None);
        }
    } else if stored.provenance.key() != batch.source.key() || !tx.prepare_cached(
        "SELECT 1 FROM source_sessions JOIN sources USING(source_key)
         WHERE session_id=?1 AND source_key<>?2 AND json_extract(provenance,'$.adapter_id')='cline'
         AND (source_path LIKE '%/task_metadata.json' OR source_path LIKE '%/api_conversation_history.json'
              OR source_path LIKE '%/ui_messages.json')",
    )?.exists(params![stored.id, batch.source.key()])? {
        return Ok(None);
    }
    if !tx.prepare_cached("SELECT 1 FROM messages WHERE session_id=?1 AND at<?2")?
            .exists(params![stored.id, start.unwrap_or(i64::MAX)])?
    {
        return Ok(None);
    }
    let old = load_messages(tx, &stored.id)?;
    if is_cline_task(&stored) && !cline_session_continues_task(&old, &now.messages) {
        return Ok(None);
    }
    let mut dated = batch.clone();
    if take_times(&old, &mut dated.sessions[0].messages, start).is_empty() {
        return Ok(None);
    }
    dated.sessions[0].session.started_at = stored.started_at.into_iter().chain(start).min();
    Ok(Some(dated))
}
/// Joins a task with the stored session that continues it. The session has every word already. What only the task
/// has goes to it: the times of its messages, its start, its tokens, and details the session does not name. False
/// when the session does not have every word, or when the tokens of the two cannot be compared. Then nothing changes.
fn take_in_task(tx: &Transaction<'_>, id: &str, mut task: Session, words: &[Message]) -> Result<bool> {
    let Some(mut session) = stored_session(tx, id)?.filter(|s| {
        s.transcript_priority() == 2 && s.agent_id == "cline" && s.id == id
            && s.provenance.store == task.provenance.store && s.native_id == task.native_id
    }) else {
        return Ok(false);
    };
    let mut messages = load_messages(tx, id)?;
    if words.is_empty() || !cline_session_continues_task(words, &messages) {
        return Ok(false);
    }
    let key = task.provenance.key();
    let kept = EarlierUsage::load(tx, &session.provenance.key(), id)?;
    if kept.as_ref().is_none_or(|k| k.observations.is_empty()) {
        // Even an empty row records that the task contributed metadata, for verify_replay.
        name_task_usage(&mut task, id);
        let own = EarlierUsage::missing_from(&task, &session);
        let usage = own.with(&session)?;
        if fewer_tokens(&usage, &task.usage) || fewer_tokens(&usage, &session.usage) {
            return Ok(false);
        }
        session.usage = usage;
        own.save(tx, &key, id)?;
    } else if fewer_tokens(&session.usage, &task.usage) {
        // Counts kept apart already cannot be told from the session's own ones here.
        return Ok(false);
    }
    for at in take_times(words, &mut messages, session.started_at) {
        let m = &messages[at];
        tx.run("UPDATE messages SET at=?2,payload=?3 WHERE id=?1", params![m.id, m.at, serde_json::to_string(m)?])?;
    }
    // From here on the task is another file of this session. It is read again when the session loses words.
    tx.run("INSERT OR IGNORE INTO source_sessions(source_key,session_id) VALUES(?1,?2)", params![key, id])?;
    let start = session.started_at;
    keep_earlier(task, &mut session);
    session.started_at = session.started_at.into_iter().chain(start).min();
    write_session(tx, &session)?;
    index_session(tx, &session, &messages)?;
    Ok(true)
}
/// The saved copy of the task with the id of this session, if there is one.
fn join_copy_of_task(tx: &Transaction<'_>, session: &Session) -> Result<()> {
    let Some(native) = session.native_id.as_deref().filter(|_| session.provenance.adapter_id == "cline" && session.transcript_priority() > 0) else {
        return Ok(());
    };
    for name in TASK_FILES {
        let id = normalized_session_id(&session.provenance.store.id, None, &format!("tasks/{native}/{name}"));
        if let Some(copy) = stored_session(tx, &id)? {
            join_saved_copy(tx, &copy)?;
        }
    }
    Ok(())
}
/// Takes away the saved copy of a Cline task when the session that continues the task has every word of it, after
/// `take_in_task`. It must be what this program made of the task's own file in Cline's folder: a backup that somebody
/// made, a copy that another file has a part in and one that differs anywhere stay. True when the copy is gone.
fn join_saved_copy(tx: &Transaction<'_>, copy: &Session) -> Result<bool> {
    let path = &copy.provenance.source_path;
    let Some(folder) = path.split('/').nth(1) else { return Ok(false) };
    let mut task = copy.clone();
    task.native_id = Some(folder.to_owned());
    let Some(title) = copy.title.as_deref().and_then(|t| t.strip_prefix("Saved copy of ")) else { return Ok(false) };
    task.title = (title != path).then(|| title.to_owned());
    if copy.agent_id != "cline" || copy.native_id.is_some() || copy.id != copy_id(copy)
        || !is_cline_task(&task) || task.transcript_priority() != 1
    {
        return Ok(false);
    }
    let id = stable_session_id(&copy.provenance.store.id, folder);
    // task_metadata.json can override the folder's id. A saved copy has no native id any more,
    // but the reader named its count with the original one. A saved count that names another id
    // refuses the join. The file Cline really writes has no task id and no counts, so without any
    // record the folder id and the word proof below are enough. When the API or UI file was
    // primary, the reader always used the folder name.
    if path.ends_with("/task_metadata.json")
        && !copy.usage.observations.is_empty()
        && !matches!(&copy.usage.observations[..],
            [o] if o.event_id == stable_id("usage-summary", &[&id]) && o.semantics == UsageSemantics::Cumulative)
    {
        return Ok(false);
    }
    let shared = tx.prepare_cached(
        "SELECT 1 WHERE NOT EXISTS (SELECT 1 FROM source_sessions JOIN sources USING(source_key)
                                    WHERE session_id=?1 AND source_key=?2 AND tombstoned=0 AND provenance=?4)
         UNION ALL SELECT 1 FROM source_sessions WHERE session_id=?1 AND source_key<>?2
         UNION ALL SELECT 1 FROM messages WHERE session_id=?1 AND (source_key<>?2 OR source_generation<>?3 OR restored=1)
         UNION ALL SELECT 1 FROM live WHERE session_id=?1",
    )?.exists(params![copy.id, copy.provenance.key(), copy.provenance.generation as i64, serde_json::to_string(&copy.provenance)?])?;
    // A recovered tail from another file does not prove that the session itself has the task.
    if shared || tx.prepare_cached(
        "SELECT 1 FROM messages m JOIN sessions s ON s.id=m.session_id JOIN sources f USING(source_key)
         WHERE m.session_id=?1 AND (m.restored=1 OR f.tombstoned=1
            OR f.source_path<>json_extract(s.payload,'$.provenance.source_path'))",
    )?.exists(params![id])? {
        return Ok(false);
    }
    if !take_in_task(tx, &id, task, &load_messages(tx, &copy.id)?)? {
        return Ok(false);
    }
    drop_session(tx, &copy.id)?;
    Ok(true)
}

/// Compares the messages up to the end of the shorter list. Gives the accepted ones whose picture data the
/// new reading leaves out, as they are without it, or the place of the first one that differs.
fn same_start(accepted: &[Message], now: &[Message]) -> std::result::Result<Vec<Message>, usize> {
    let mut cleaned = Vec::new();
    for (at, (stored, now)) in accepted.iter().zip(now).enumerate() {
        if same_message(stored, now) {
            continue;
        }
        let stored = Accepted::new(stored);
        if !stored.is(|stored| same_message(stored, now)) {
            return Err(at);
        }
        cleaned.extend(stored.cleaned().cloned());
    }
    Ok(cleaned)
}
/// Whether `all` has every message of `part` at its place, and what it has more up to there are only calls and
/// answers of tools: an earlier version of a reader did not know them, or the tool had not answered yet.
fn has_answers_too(all: &[Message], part: &[Message]) -> bool {
    let Some(end) = part.last().map(|m| m.seq) else { return true };
    let mut all = all.iter();
    let whole = part.iter().all(|p| {
        all.by_ref().find(|m| m.seq == p.seq || !m.blocks.iter().all(of_tool)).is_some_and(|m| {
            m.seq == p.seq && Accepted::new(p).is(|p| same_message(p, m) || adds_answers(p, m))
        })
    });
    whole && all.take_while(|m| m.seq <= end).next().is_none()
}
/// Whether `now` is the message `old` with more calls or answers of tools. An earlier version of a reader may not
/// have known the id of a call.
fn adds_answers(old: &Message, now: &Message) -> bool {
    let block = |b: &ContentBlock| {
        let mut b = b.clone();
        match &mut b {
            ContentBlock::ToolCall { call_id, native_id, .. } => {
                call_id.clear();
                *native_id = None;
            }
            ContentBlock::ToolResult { call_id, .. } => call_id.clear(),
            _ => {}
        }
        b
    };
    let mut old_blocks = old.blocks.iter().map(block).peekable();
    let only_more = now.blocks.iter().all(|b| old_blocks.next_if_eq(&block(b)).is_some() || of_tool(b));
    only_more
        && old_blocks.next().is_none()
        && (&old.native_id, &old.role, old.at, old.seq) == (&now.native_id, &now.role, now.at, now.seq)
}
fn of_tool(block: &ContentBlock) -> bool {
    matches!(block, ContentBlock::ToolCall { .. } | ContentBlock::ToolResult { .. })
}
/// The files agree up to the end of the shorter one. Leave the owner's provenance
/// and message ids alone. Another copy may already have filled some gaps.
fn restore_tail(
    tx: &Transaction<'_>,
    key: &str,
    copy: &NormalizedSession,
    common: usize,
) -> Result<()> {
    let id = &copy.session.id;
    let Some(mut owner) = stored_session(tx, id)? else {
        return invalid("missing session for a live copy");
    };
    tx.run(
        "INSERT OR IGNORE INTO source_sessions(source_key,session_id) VALUES(?1,?2)",
        params![key, id],
    )?;
    let generation = copy.session.provenance.generation as i64;
    let mut add = tx.prepare_cached(
        "INSERT INTO messages(id,session_id,source_key,source_generation,seq,at,payload,restored)
         VALUES(?1,?2,?3,?4,?5,?6,?7,1) ON CONFLICT(session_id,seq) DO NOTHING",
    )?;
    for m in &copy.messages[common..] {
        add.execute(params![m.id, id, key, generation, m.seq, m.at, serde_json::to_string(m)?])?;
    }
    // Keep the copy's observations alongside any already retained from older generations.
    // Reuse the same merge on the owner's next snapshot and on checkpoint replay.
    let mut earlier = EarlierUsage::of(&copy.session);
    if let Some(kept) = EarlierUsage::load(tx, &owner.provenance.key(), id)? {
        // A different importer may have counted the same events differently. Its
        // observations cannot be merged and must not displace the owner's saved counts.
        if earlier.adapter_version != owner.provenance.adapter_version {
            return finish_session(tx, &mut owner);
        }
        if kept.adapter_version == earlier.adapter_version {
            // Keep the ids already in the owner's usage when another copy reports
            // the same counts. A replay merges this row with the owner alone.
            earlier.observations = merge_usage(&earlier.observations, &kept.observations);
        }
    }
    owner.usage = earlier.with(&owner)?;
    earlier.save(tx, key, id)?;
    finish_session(tx, &mut owner)
}

/// Whether two files hold the same message. The ids of a message, and of a tool call, that the agent gave
/// no id name the file they were read from.
fn same_message(a: &Message, b: &Message) -> bool {
    without_ids(a) == without_ids(b)
}
fn without_ids(m: &Message) -> Message {
    let mut m = m.clone();
    m.id.clear();
    for block in &mut m.blocks {
        if let ContentBlock::ToolCall { call_id, .. } | ContentBlock::ToolResult { call_id, .. } = block {
            call_id.clear();
        }
    }
    m
}
fn stored_session(tx: &Connection, id: &str) -> Result<Option<Session>> {
    let payload: Option<String> = tx
        .one("SELECT payload FROM sessions WHERE id=?1", params![id], |r| r.get(0))
        .optional()?;
    Ok(payload.map(|p| serde_json::from_str(&p)).transpose()?)
}
fn verify_replay(tx: &Transaction<'_>, b: &ImportBatch) -> Result<()> {
    for n in &b.sessions {
        let Some(current) = stored_session(tx, &n.session.id)? else {
            if keeps_branches(&b.source) && stored_session(tx, &copy_id(&n.session))?.is_some() {
                continue;
            }
            return invalid("checkpoint replay contains an unknown session");
        };
        // Another file owns the session metadata and may have replaced some of
        // this copy's messages since its last read. A requested reread checks the prefix separately.
        if current.provenance.key() != b.source.key() {
            continue;
        }
        let mut replayed = n.session.clone();
        let earlier = EarlierUsage::load(tx, &b.source.key(), &n.session.id)?;
        if matches!(b.mode, ImportMode::Append { .. }) {
            // Adding the same part once more changes nothing.
            append_to(current.clone(), &mut replayed, earlier)?;
            replayed.turns = current.turns;
        } else if b.source.generation > 1 || earlier.is_some() {
            // What was accepted for a replaced or copied file includes what the file before it held. Archives
            // of schema 3 and older did not keep that usage apart, so there the accepted one stands in for it.
            replayed.usage = earlier.unwrap_or_else(|| EarlierUsage::of(&current)).with(&replayed)?;
            keep_earlier(current.clone(), &mut replayed);
            replayed.turns = current.turns;
        }
        if current != replayed {
            return invalid("checkpoint replay changes session metadata");
        }
        for m in &n.messages {
            let old: Option<String> = tx
                .one(
                    "SELECT payload FROM messages WHERE id=?1",
                    params![m.id],
                    |r| r.get(0),
                )
                .optional()?;
            if old
                .as_ref()
                .map(|p| serde_json::from_str::<Message>(p))
                .transpose()?
                .as_ref()
                != Some(m)
            {
                return invalid("checkpoint replay changes accepted message");
            }
        }
    }
    // Identical update/remove actions are harmless; replay does not apply them.
    Ok(())
}
/// Whether something newer is known about a live session. A reading that is tried again can have been made before it.
fn is_older_than_live(tx: &Transaction<'_>, m: &LiveMutation) -> Result<bool> {
    let at = match &m.action {
        LiveAction::Preserve => return Ok(false),
        LiveAction::Remove { evidence } => evidence.at,
        LiveAction::Update { value } => Some(value.observed_at),
    };
    let known: Option<i64> = tx
        .one("SELECT observed_at FROM live WHERE session_id=?1", params![m.session_id], |r| r.get(0))
        .optional()?;
    Ok(known.is_some_and(|known| at.is_none_or(|at| at < known)))
}
fn apply_live(tx: &Transaction<'_>, m: &LiveMutation) -> Result<()> {
    match &m.action {
        LiveAction::Preserve => {}
        LiveAction::Remove { evidence } => {
            if evidence.kind.is_empty() || evidence.detail.is_empty() {
                return invalid("live removal needs evidence");
            }
            let old: Option<i64> = tx
                .query_row(
                    "SELECT observed_at FROM live WHERE session_id=?1",
                    params![m.session_id],
                    |r| r.get(0),
                )
                .optional()?;
            if old.is_some_and(|old| evidence.at.is_none_or(|at| at < old)) {
                return invalid(
                    "live removal must have evidence at least as new as the stored observation",
                );
            }
            tx.execute(
                "DELETE FROM live WHERE session_id=?1",
                params![m.session_id],
            )?;
        }
        LiveAction::Update { value: l } => {
            if l.session_id != m.session_id
                || l.observed_at.unsigned_abs() > MAX_SAFE_INTEGER
                || l.since.is_some_and(|t| t > l.observed_at)
                || l.expires_at.is_some_and(|t| t < l.observed_at)
                || (l.state != LiveState::Unknown
                    && (l.evidence.is_empty() || l.confidence == Confidence::Unknown))
            {
                return invalid("live state requires observation time, valid bounds and evidence");
            }
            let old: Option<i64> = tx
                .query_row(
                    "SELECT observed_at FROM live WHERE session_id=?1",
                    params![m.session_id],
                    |r| r.get(0),
                )
                .optional()?;
            if old.is_some_and(|old| old > l.observed_at) {
                return invalid("stale live observation");
            }
            tx.execute("INSERT INTO live(session_id,observed_at,payload) VALUES(?1,?2,?3) ON CONFLICT(session_id) DO UPDATE SET observed_at=excluded.observed_at,payload=excluded.payload",params![m.session_id,l.observed_at,serde_json::to_string(l)?])?;
        }
    }
    Ok(())
}
/// Migrate v1 content without inventing profile identity or reliable lifecycle.
/// The unresolved legacy store is separate until integration explicitly reimports.
fn migrate_legacy(tx: &Transaction<'_>) -> Result<()> {
    let originals = {
        let mut stmt=tx.prepare("SELECT id,agent_id,native_id,project_root,title,started_at,ended_at,model,status,turns,tokens_in,tokens_out,parent_id FROM legacy_sessions ORDER BY id")?;
        let v = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, i64>(10)?,
                    r.get::<_, i64>(11)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        v
    };
    let mut migrated_ids = std::collections::BTreeMap::new();
    for (
        old_id,
        agent_id,
        native_id,
        project,
        title,
        started,
        ended,
        model,
        status,
        tokens_in,
        tokens_out,
    ) in originals
    {
        let store = StoreIdentity::new(
            &format!("legacy:{agent_id}"),
            "legacy://unresolved",
            "legacy-unresolved",
        );
        let id = stable_session_id(&store.id, &native_id);
        migrated_ids.insert(old_id.clone(), id.clone());
        let mut provenance = SourceProvenance {
            store,
            source_id: "legacy-v1".into(),
            adapter_id: "legacy-v1".into(),
            adapter_version: "1".into(),
            source_path: format!("sessions/{old_id}"),
            file_identity: format!("legacy:{old_id}"),
            generation: 1,
            checkpoint: Checkpoint {
                revision: 1,
                offset: 0,
                records: 0,
                digest: stable_id("legacy-checkpoint", &[&old_id]),
            },
        };
        let key = provenance.key();
        let rows = {
            let mut s = tx.prepare(
                "SELECT seq,role,text,at FROM legacy_messages WHERE session_id=?1 ORDER BY seq",
            )?;
            let v = s
                .query_map(params![old_id], |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            v
        };
        let mut messages = vec![];
        for (seq, role, text, at) in rows {
            let seq = seq
                .checked_add(1)
                .ok_or_else(|| ArchiveError::Invalid("legacy seq overflow".into()))?;
            messages.push(Message {
                id: normalized_message_id(&id, None, &key, 1, seq),
                session_id: id.clone(),
                native_id: None,
                seq,
                role,
                at: (at != 0).then_some(at),
                blocks: vec![ContentBlock::Text { text }],
            });
        }
        let tools = {
            let mut s=tx.prepare("SELECT seq,name,input_summary,result_summary,files FROM legacy_tool_calls WHERE session_id=?1 ORDER BY seq")?;
            let v = s
                .query_map(params![old_id], |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            v
        };
        for (seq, name, input, result, files) in tools {
            let seq = seq
                .checked_add(1)
                .ok_or_else(|| ArchiveError::Invalid("legacy seq overflow".into()))?;
            let call_id = stable_id("tool", &[&id, &format!("legacy:{seq}")]);
            let mut blocks = vec![ContentBlock::ToolCall {
                call_id: call_id.clone(),
                native_id: None,
                name,
                input: serde_json::Value::String(input),
                files: serde_json::from_str(&files)?,
            }];
            if !result.is_empty() {
                blocks.push(ContentBlock::ToolResult {
                    call_id,
                    output: serde_json::Value::String(result),
                    is_error: None,
                });
            }
            if let Some(m) = messages.iter_mut().find(|m| m.seq == seq) {
                m.blocks.extend(blocks);
            } else {
                messages.push(Message {
                    id: normalized_message_id(&id, None, &key, 1, seq),
                    session_id: id.clone(),
                    native_id: None,
                    seq,
                    role: "assistant".into(),
                    at: None,
                    blocks,
                });
            }
        }
        messages.sort_by_key(|m| m.seq);
        provenance.checkpoint.offset = messages.len() as u64;
        provenance.checkpoint.records = messages.len() as u64;
        tx.execute(
            "INSERT INTO sources(source_key,store_id,source_path,provenance) VALUES(?1,?2,?3,?4)",
            params![
                key,
                provenance.store.id,
                provenance.source_path,
                serde_json::to_string(&provenance)?
            ],
        )?;
        let usage = Usage::from_observations(vec![UsageObservation {
            event_id: stable_id("usage-summary", &[&id]),
            semantics: UsageSemantics::Unknown,
            input_tokens: Some(
                u64::try_from(tokens_in)
                    .map_err(|_| ArchiveError::Invalid("negative legacy usage".into()))?,
            ),
            output_tokens: Some(
                u64::try_from(tokens_out)
                    .map_err(|_| ArchiveError::Invalid("negative legacy usage".into()))?,
            ),
            at: None,
        }])
        .map_err(ArchiveError::Invalid)?;
        let session = Session {
            id: id.clone(),
            agent_id,
            installation_id: None,
            native_id: Some(native_id),
            provenance,
            project_root: (!project.is_empty()).then_some(project),
            title: (!title.is_empty()).then_some(title),
            started_at: (started != 0).then_some(started),
            ended_at: None,
            model,
            status: "unknown".into(),
            completion: None,
            turns: messages.iter().filter(|m| m.role == "user").count() as u32,
            usage,
            parent_id: None,
            native_parent_id: None,
        };
        write_session(tx, &session)?;
        tx.execute(
            "INSERT INTO source_sessions(source_key,session_id) VALUES(?1,?2)",
            params![key, id],
        )?;
        for m in &messages {
            tx.execute("INSERT INTO messages(id,session_id,source_key,source_generation,seq,at,payload) VALUES(?1,?2,?3,1,?4,?5,?6)",params![m.id,id,key,m.seq,m.at,serde_json::to_string(m)?])?;
        }
        index_session(tx, &session, &messages)?;
        // The column for the adapter comes after the migrations.
        let d = ImportDiagnostic{source_key:key,code:"legacy_identity_unresolved".into(),message:format!("v1 session {old_id} migrated without guessing a profile; prior lifecycle={status}, prior ended_at={ended:?}, prior parent link requires source reimport"),retryable:false};
        tx.execute("INSERT INTO import_diagnostics(source_key,payload) VALUES(?1,?2)", params![d.source_key, serde_json::to_string(&d)?])?;
    }
    let live_rows = {
        let mut s = tx.prepare("SELECT session_id,since FROM legacy_live")?;
        let v = s
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        v
    };
    for (old, since) in live_rows {
        if let Some(id) = migrated_ids.get(&old) {
            let l = Live {
                session_id: id.clone(),
                state: LiveState::Unknown,
                since: None,
                observed_at: since,
                evidence: vec![Evidence {
                    kind: "legacy_unverified".into(),
                    detail: "v1 live state has no observation evidence".into(),
                    native_event_id: None,
                    at: Some(since),
                }],
                confidence: Confidence::Unknown,
                process: None,
                expires_at: None,
            };
            tx.execute(
                "INSERT INTO live(session_id,observed_at,payload) VALUES(?1,?2,?3)",
                params![id, since, serde_json::to_string(&l)?],
            )?;
        }
    }
    let installs = {
        let mut s = tx.prepare("SELECT agent_id,version,paths FROM legacy_installs")?;
        let v = s
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        v
    };
    for (agent_id, version, paths) in installs {
        let install = Install {
            id: stable_id(
                "installation",
                &[&agent_id, "legacy-unresolved", "legacy-unresolved"],
            ),
            agent_id,
            version,
            executable_path: None,
            profile_id: "legacy-unresolved".into(),
            store_ids: vec![],
            paths: serde_json::from_str(&paths)?,
        };
        tx.execute(
            "INSERT INTO installs(id,agent_id,payload) VALUES(?1,?2,?3)",
            params![
                install.id,
                install.agent_id,
                serde_json::to_string(&install)?
            ],
        )?;
    }
    tx.execute_batch("DROP TABLE legacy_live; DROP TABLE legacy_messages; DROP TABLE legacy_tool_calls; DROP TABLE legacy_sessions; DROP TABLE legacy_installs; DROP TABLE legacy_search_rows; DROP TABLE legacy_search_index;")?;
    Ok(())
}
