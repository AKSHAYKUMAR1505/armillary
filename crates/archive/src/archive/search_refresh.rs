//! Repair the text of individual hits without replacing other hits or
//! holding a writer while reading and decoding messages.
use super::{index_text, stored_session, writing, Archive, HAS_SEARCH_VERSION, SEARCH_TEXT_VERSION};
use crate::{ArchiveError, ContentBlock, Message, Result};
use rusqlite::{params, Connection, ErrorCode, OpenFlags, OptionalExtension};
use std::sync::{atomic::Ordering, Arc, TryLockError};
use std::time::Duration;

const PAGE: u32 = 128;
const MAX_WRITES: usize = 8;
const MAX_BYTES: usize = 64 * 1024;
/// SQLite copies its log into the archive when a commit leaves this many pages in it.
const LOG_PAGES: i64 = 1000;
/// While an import runs: a page cache of 32 MB instead of 2, because message ids are spread over their whole index,
/// and a log of 64 MB, because an import writes the same pages many times. Usually the copying is also what syncs
/// the log, so with a longer one every commit has to be synced. SQLite does that inside the commit, no matter what
/// another copy of the app writes. If a step fails the later ones are left out, and what is set then is safe too.
const IMPORTING: &str = "PRAGMA cache_size=-32768; PRAGMA synchronous=FULL; PRAGMA wal_autocheckpoint=16000";
const USUAL: &str = "PRAGMA wal_autocheckpoint=1000; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-2000";

/// Includes time waiting for the archive connection, not just time inside SQLite.
#[must_use]
pub struct ImportGuard(Arc<Archive>);

impl Drop for ImportGuard {
    fn drop(&mut self) {
        self.0.imports.fetch_sub(1, Ordering::SeqCst);
        self.0.set_room();
    }
}

impl Archive {
    pub fn prioritize_import(self: &Arc<Self>) -> ImportGuard {
        self.imports.fetch_add(1, Ordering::SeqCst);
        self.set_room();
        ImportGuard(self.clone())
    }

    /// Sets what fits the number of imports. Without it an import is only slower.
    fn set_room(&self) {
        let Ok(conn) = self.conn.lock() else { return };
        // Counted under the lock, so that the last guard to come or go decides.
        if self.imports.load(Ordering::SeqCst) != 0 {
            let _ = conn.execute_batch(IMPORTING);
        } else if conn.execute_batch(USUAL).is_ok() && log_pages(&conn).is_ok_and(|(log, _)| log >= LOG_PAGES) {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
        }
    }

    /// Stop and join this worker before replacing the file. Unpark it on stop
    /// so a busy database or a running import never delays shutdown.
    pub fn refresh_search(&self, stopped: impl FnMut() -> bool) -> Result<()> {
        self.refresh_with_wait(stopped, std::thread::park_timeout)
    }

    fn refresh_with_wait(
        &self,
        mut stopped: impl FnMut() -> bool,
        mut wait: impl FnMut(Duration),
    ) -> Result<()> {
        let mut worker = None;
        let mut cache = MessageCache::default();
        let mut after = 0;
        let mut delay = Duration::from_millis(5);
        while !stopped() {
            match self.refresh_step(&mut worker, &mut cache, after, &mut stopped) {
                Ok(Step::Done) => break,
                Ok(Step::Next(last)) => {
                    after = last;
                    delay = Duration::from_millis(5);
                    continue;
                }
                Ok(Step::Retry) => {}
                Err(ArchiveError::Sqlite(e))
                    if matches!(
                        e.sqlite_error_code(),
                        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                    ) => {}
                Err(e) => return Err(e),
            }
            if !stopped() {
                wait(delay);
                delay = (delay * 2).min(Duration::from_millis(500));
            }
        }
        Ok(())
    }

    fn refresh_step(
        &self,
        worker: &mut Option<Connection>,
        cache: &mut MessageCache,
        after: i64,
        stopped: &mut impl FnMut() -> bool,
    ) -> Result<Step> {
        if self.imports.load(Ordering::SeqCst) != 0 {
            return Ok(Step::Retry);
        }
        let Some(db) = worker else {
            let path = match self.conn.try_lock() {
                Ok(guard) => guard.path().map(str::to_owned),
                Err(TryLockError::WouldBlock) => return Ok(Step::Retry),
                Err(TryLockError::Poisoned(_)) => return Ok(Step::Done),
            };
            let Some(path) = path.filter(|p| !p.is_empty()) else {
                return Ok(Step::Done);
            };
            let mut db = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )?;
            db.busy_timeout(Duration::ZERO)?;
            db.pragma_update(None, "synchronous", "NORMAL")?;
            if !db.prepare(HAS_SEARCH_VERSION)?.exists([])? {
                let tx = writing(&mut db)?;
                if !tx.prepare(HAS_SEARCH_VERSION)?.exists([])? {
                    tx.execute_batch("ALTER TABLE search_rows ADD COLUMN text_version INTEGER")?;
                }
                tx.commit()?;
            }
            *worker = Some(db);
            return Ok(Step::Next(after));
        };
        let version = data_version(db)?;
        let page = prepare_page(db, after, version, cache, stopped)?;
        if page.last == after || stopped() {
            return Ok(Step::Done);
        }
        if self.imports.load(Ordering::SeqCst) != 0 {
            return Ok(Step::Retry);
        }
        page.write(db, version)
    }
}

enum Step {
    Done,
    Retry,
    Next(i64),
}

struct Page {
    last: i64,
    rows: Vec<(i64, Option<String>)>,
}

/// Pages in the log, and how many of them are in the archive.
fn log_pages(db: &Connection) -> rusqlite::Result<(i64, i64)> {
    db.query_row("PRAGMA wal_checkpoint(NOOP)", [], |r| Ok((r.get(1)?, r.get(2)?)))
}

fn data_version(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("PRAGMA data_version", [], |r| r.get(0))
}

impl Page {
    fn write(self, db: &mut Connection, version: i64) -> Result<Step> {
        if self.rows.is_empty() {
            return Ok(Step::Next(self.last));
        }
        let tx = writing(db)?;
        // A reimport can reuse even the same rowid, session and message ids.
        // On this connection any intervening external commit changes data_version.
        // Check after BEGIN IMMEDIATE, before trusting any prepared text.
        if data_version(&tx)? != version {
            return Ok(Step::Retry);
        }
        {
            let mut update = tx.prepare_cached("UPDATE search_index SET text=?1 WHERE rowid=?2")?;
            let mut mark = tx.prepare_cached("UPDATE search_rows SET text_version=?2 WHERE rowid=?1")?;
            for (id, text) in self.rows {
                if let Some(text) = text {
                    update.execute(params![text, id])?;
                }
                mark.execute([id, SEARCH_TEXT_VERSION])?;
            }
        }
        tx.commit()?;
        Ok(Step::Next(self.last))
    }
}

// index_session writes each message's blocks together. Keep just that message,
// even across write steps, until another connection commits or the ids change.
#[derive(Default)]
struct MessageCache {
    version: i64,
    session_id: String,
    message_id: String,
    message: Option<Message>,
}

impl MessageCache {
    fn get(
        &mut self,
        payload: &mut rusqlite::Statement<'_>,
        version: i64,
        sid: String,
        mid: String,
    ) -> rusqlite::Result<Option<&Message>> {
        if self.version != version || self.session_id != sid || self.message_id != mid {
            *self = Self::default();
            let raw: Option<String> = payload.query_row(params![mid, sid], |r| r.get(0)).optional()?;
            self.message = raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Message>(s).ok())
                .filter(|m| m.id == mid && m.session_id == sid);
            self.version = version;
            self.session_id = sid;
            self.message_id = mid;
        }
        Ok(self.message.as_ref())
    }
}

fn prepare_page(
    db: &Connection,
    after: i64,
    db_version: i64,
    cache: &mut MessageCache,
    stopped: &mut impl FnMut() -> bool,
) -> Result<Page> {
    // Page on the existing integer primary key. Building a new partial index on
    // a large file would itself need an archive-wide write lock.
    let candidates = db
        .prepare_cached(
            "SELECT rowid,session_id,message_id,coalesce(text_version,0)
         FROM search_rows WHERE rowid>?1 ORDER BY rowid LIMIT ?2",
        )?
        .query_map(params![after, PAGE], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut page = Page {
        last: after,
        rows: Vec::new(),
    };
    let mut session = None;
    let (mut writes, mut bytes) = (0, 0);
    let mut hit = db.prepare_cached(
        "SELECT kind,block_index,
                CASE WHEN (kind='tool' AND ?4<2) OR instr(text,char(0))>0 THEN text END
         FROM search_index
         WHERE rowid=?1 AND session_id=?2 AND message_id=?3",
    )?;
    let mut payload = db.prepare_cached("SELECT payload FROM messages WHERE id=?1 AND session_id=?2")?;
    for (id, sid, mid, version) in candidates {
        if version >= SEARCH_TEXT_VERSION {
            page.last = id;
            continue;
        }
        if stopped() {
            return Ok(Page {
                last: after,
                rows: Vec::new(),
            });
        }
        if session.as_ref().is_some_and(|s| s != &sid) {
            break;
        }
        if session.is_none() {
            match stored_session(db, &sid) {
                Ok(Some(s)) if s.id == sid => session = Some(sid.clone()),
                Ok(_) | Err(ArchiveError::Json(_)) => {
                    page.last = id;
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        let old = hit
            .query_row(params![id, sid, mid, version], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .optional()?;
        let Some((kind, index, old)) = old else {
            page.last = id;
            continue;
        };
        let mut replacement = None;
        if let Some(old) = old {
            if !page.rows.is_empty() && bytes + old.len() > MAX_BYTES {
                break;
            }
            let new = if kind == "tool" && version < 2 {
                let block = cache
                    .get(&mut payload, db_version, sid, mid)?
                    .and_then(|m| m.blocks.get(index as usize));
                let Some(block @ (ContentBlock::ToolCall { .. } | ContentBlock::ToolResult { .. })) = block
                else {
                    // Do not mark undecodable content. Retry it on the next launch.
                    page.last = id;
                    continue;
                };
                index_text(block)
            } else {
                old.replace('\0', " ")
            };
            if new != old {
                // An indivisible large FTS hit gets a transaction to itself.
                bytes += new.len() + old.len();
                if bytes > MAX_BYTES && !page.rows.is_empty() {
                    break;
                }
                writes += 1;
                replacement = Some(new);
            }
        }
        page.rows.push((id, replacement));
        page.last = id;
        if writes == MAX_WRITES || bytes >= MAX_BYTES {
            break;
        }
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_longer_log_comes_only_with_a_sync_of_every_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let a = Arc::new(Archive::open(&path).unwrap());
        let settings = || {
            let conn = a.conn.lock().unwrap();
            ["wal_autocheckpoint", "synchronous", "cache_size"]
                .map(|name| conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get::<_, i64>(0)).unwrap())
        };
        // 2 is FULL and 1 is NORMAL, which leaves the sync to the copying of the log.
        let (usual, importing) = ([LOG_PAGES, 1, -2000], [16000, 2, -32768]);
        assert_eq!(settings(), usual);

        let (first, second) = (a.prioritize_import(), a.prioritize_import());
        let mut batch = crate::ImportBatch {
            source: crate::SourceProvenance {
                store: crate::StoreIdentity::new("test", "fixture://test", "p"),
                source_id: "s".into(),
                adapter_id: "test".into(),
                adapter_version: "1".into(),
                source_path: "a".into(),
                file_identity: "f".into(),
                generation: 1,
                checkpoint: crate::Checkpoint { revision: 1, offset: 0, records: 0, digest: "0".repeat(64) },
            },
            mode: crate::ImportMode::Snapshot,
            read_status: crate::ReadStatus::Complete,
            sessions: vec![],
            diagnostics: vec![],
            live_updates: vec![],
        };
        a.import_batch(&batch).unwrap();
        assert_eq!(settings(), importing);
        batch.source.generation = 0;
        a.import_batch(&batch).unwrap_err();
        assert_eq!(settings(), importing, "after an error");
        drop(first);
        assert_eq!(settings(), importing, "another import still runs");

        let log = || log_pages(&a.conn.lock().unwrap()).unwrap();
        a.conn.lock().unwrap().execute_batch("CREATE TABLE filler AS SELECT zeroblob(6000000) AS x").unwrap();
        assert!(log().0 > LOG_PAGES && log().1 == 0, "{:?}", log());
        drop(second);
        assert_eq!(settings(), usual);
        assert_eq!(log().0, log().1, "the import leaves no long log");

        // Deleting the archive opens another connection.
        let import = a.prioritize_import();
        a.reset_to_empty(&path).unwrap();
        assert_eq!(settings(), usual);
        drop(import);
        assert_eq!(settings(), usual);
    }

    #[test]
    fn consecutive_hits_read_one_payload_until_another_writer_commits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let db = Connection::open(&path).unwrap();
        let other = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE messages(payload TEXT)").unwrap();
        let message = r#"{"id":"m","session_id":"s","seq":1,"role":"user","blocks":[]}"#;
        db.execute("INSERT INTO messages VALUES(?1)", [message]).unwrap();
        let mut payload = db.prepare("SELECT payload FROM messages WHERE ?1='m' AND ?2='s'").unwrap();
        let mut cache = MessageCache::default();
        let mut read = |mid: &str| {
            cache.get(&mut payload, data_version(&db).unwrap(), "s".into(), mid.into())
                .unwrap().map(|m| m.seq)
        };
        assert_eq!(read("m"), Some(1));
        assert_eq!(read("m"), Some(1));
        other.execute("UPDATE messages SET payload=json_set(payload,'$.seq',2)", []).unwrap();
        assert_eq!(read("m"), Some(2));
        assert_eq!(read("missing"), None);
        assert_eq!(read("missing"), None);
        assert_eq!(payload.get_status(rusqlite::StatementStatus::Run), 3);
    }

    #[test]
    fn import_then_busy_writer_back_off_and_resume_the_same_pass() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let a = Arc::new(Archive::open(&path).unwrap());
        let other = Connection::open(&path).unwrap();
        let mut import = Some(a.prioritize_import());
        let mut delays = Vec::new();
        a.refresh_with_wait(
            || false,
            |delay| {
                assert!(!other.prepare(HAS_SEARCH_VERSION).unwrap().exists([]).unwrap());
                delays.push(delay);
                match delays.len() {
                    1 => {
                        other.execute_batch("BEGIN IMMEDIATE").unwrap();
                        drop(import.take());
                    }
                    2 => {}
                    3 => other.execute_batch("ROLLBACK").unwrap(),
                    _ => panic!("worker did not resume"),
                }
            },
        )
        .unwrap();
        assert_eq!(delays.len(), 3);
        assert!(delays.windows(2).all(|d| d[0] < d[1]));
        assert!(other.prepare(HAS_SEARCH_VERSION).unwrap().exists([]).unwrap());
    }

    #[test]
    fn reusing_a_row_id_after_preparation_invalidates_the_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let a = Archive::open(&path).unwrap();
        a.refresh_search(|| false).unwrap();
        let mut db = Connection::open(&path).unwrap();
        db.execute_batch(
            "INSERT INTO search_rows VALUES(1,'s','m',NULL);
                          INSERT INTO search_index(rowid,text) VALUES(1,'old')",
        )
        .unwrap();
        let version = data_version(&db).unwrap();
        let page = Page {
            last: 1,
            rows: vec![(1, Some("stale".into()))],
        };
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "UPDATE search_index SET text='fresh' WHERE rowid=1;
             INSERT OR REPLACE INTO search_rows VALUES(1,'s','m',NULL);",
            )
            .unwrap();
        assert!(matches!(page.write(&mut db, version).unwrap(), Step::Retry));
        assert!(db
            .prepare(
                "SELECT 1 FROM search_rows r JOIN search_index i ON i.rowid=r.rowid
                            WHERE r.text_version IS NULL AND i.text='fresh'"
            )
            .unwrap()
            .exists([])
            .unwrap());
    }
}
