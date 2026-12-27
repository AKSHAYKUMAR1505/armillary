//! What the archive's connection gets while an import runs, and gives back after it.
use super::Archive;
use crate::Result;
use rusqlite::Connection;
use std::sync::atomic::Ordering;

/// Page cache in KiB. Message ids are spread over their whole index, so with SQLite's usual 2 MB a big history
/// reads the same pages from the file again and again.
const CACHE: i64 = -32 * 1024;
/// SQLite's usual limit: with this many pages in the log it syncs the log and copies them into the archive.
const UNSYNCED: i64 = 1000;
/// From here on the next commit is synced, so that the limit is hardly ever reached.
const SYNC_NEXT: i64 = 700;
/// About how many pages the log gets for one message.
const PER_MESSAGE: i64 = 4;
/// The log is copied when it has this many pages (64 MB).
const LONG_LOG: i64 = 16_000;

/// An import writes the same pages of the indexes many times, and copying them into the archive takes longer than
/// writing the log. So the log may get longer here before it is copied. It is synced as often as before: a power
/// failure can never take more commits with it than without this.
pub(super) struct ImportRoom {
    usual_cache: i64,
    usual_checkpoint: i64,
    /// Pages of the log that were in it, in the archive and synced when it was last looked at.
    log: i64,
    copied: i64,
    synced: i64,
    sync_next: bool,
    changes: u64,
}

/// Pages in the log, and how many of them are in the archive.
fn log_size(conn: &Connection, mode: &str) -> rusqlite::Result<(i64, i64)> {
    conn.prepare_cached(&format!("PRAGMA wal_checkpoint({mode})"))?.query_row([], |r| Ok((r.get(1)?, r.get(2)?)))
}

impl ImportRoom {
    /// Before a commit of about this many messages.
    fn prepare(&mut self, conn: &Connection, messages: usize) -> rusqlite::Result<()> {
        let waiting = self.log - self.synced;
        let sync_next = waiting >= SYNC_NEXT || waiting + PER_MESSAGE * messages as i64 >= UNSYNCED;
        if sync_next != self.sync_next {
            conn.pragma_update(None, "synchronous", if sync_next { "FULL" } else { "NORMAL" })?;
            self.sync_next = sync_next;
        }
        self.changes = conn.total_changes();
        Ok(())
    }
    fn open(conn: &Connection) -> rusqlite::Result<Self> {
        let usual = |name: &str| conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0));
        let (log, copied) = log_size(conn, "NOOP")?;
        let room = Self {
            usual_cache: usual("cache_size")?,
            usual_checkpoint: usual("wal_autocheckpoint")?,
            log,
            copied,
            synced: copied,
            sync_next: false,
            changes: 0,
        };
        conn.pragma_update(None, "cache_size", CACHE)?;
        conn.query_row("PRAGMA wal_autocheckpoint=0", [], |_| Ok(()))?;
        Ok(room)
    }
    /// After every commit of the import.
    fn committed(&mut self, conn: &Connection) -> rusqlite::Result<()> {
        let (log, copied) = log_size(conn, "NOOP")?;
        if copied < self.copied || log < self.log {
            // The log was started again, and everything before that is in the archive.
            self.synced = 0;
        } else if self.sync_next && log > self.log && conn.total_changes() != self.changes {
            // Not when the pages come from another copy of the app, which does not sync them like this.
            self.synced = log;
        }
        (self.log, self.copied) = (log, copied);
        self.synced = self.synced.max(copied);
        if log - self.synced >= UNSYNCED || log >= LONG_LOG {
            log_size(conn, "PASSIVE")?;
            (self.log, self.copied) = log_size(conn, "NOOP")?;
            self.synced = self.synced.max(self.copied);
        }
        Ok(())
    }
    fn close(self, conn: &Connection) -> rusqlite::Result<()> {
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "cache_size", self.usual_cache)?;
        conn.query_row(&format!("PRAGMA wal_autocheckpoint={}", self.usual_checkpoint), [], |_| Ok(()))?;
        // The log's file goes back to its usual size when it is started again.
        conn.query_row(&format!("PRAGMA journal_size_limit={}", UNSYNCED * 4096), [], |_| Ok(()))?;
        if log_size(conn, "NOOP")?.0 >= UNSYNCED {
            log_size(conn, "PASSIVE")?;
        }
        Ok(())
    }
}

impl Archive {
    /// Runs one write of an import, with more room when somebody holds an `ImportGuard`.
    pub(super) fn with_room<T>(&self, messages: usize, write: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut conn = self.conn.lock().unwrap();
        let mut room = self.room.lock().unwrap();
        if room.is_none() && self.imports.load(Ordering::SeqCst) != 0 {
            *room = ImportRoom::open(&conn).ok();
        }
        let mut fine = room.as_mut().is_none_or(|room| room.prepare(&conn, messages).is_ok());
        let done = write(&mut conn);
        fine = fine && room.as_mut().is_none_or(|room| room.committed(&conn).is_ok());
        if !fine {
            let _ = room.take().map(|room| room.close(&conn));
        }
        done
    }
    /// Another file is open now, with a connection of its own.
    pub(super) fn forget_room(&self) {
        *self.room.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    /// The last import is done.
    pub(super) fn end_room(&self) {
        let (Ok(conn), Ok(mut room)) = (self.conn.lock(), self.room.lock()) else { return };
        if self.imports.load(Ordering::SeqCst) == 0 {
            if let Some(room) = room.take() {
                let _ = room.close(&conn);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn settings(a: &Archive) -> [i64; 3] {
        let conn = a.conn.lock().unwrap();
        ["cache_size", "wal_autocheckpoint", "synchronous"]
            .map(|name| conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0)).unwrap())
    }
    /// A commit of about this many pages.
    fn write(a: &Archive, pages: usize) {
        a.with_room(0, |conn| {
            let tx = conn.transaction()?;
            tx.execute_batch("CREATE TABLE IF NOT EXISTS filler(x)")?;
            for _ in 0..pages {
                tx.execute("INSERT INTO filler VALUES(zeroblob(3900))", [])?;
            }
            Ok(tx.commit()?)
        })
        .unwrap();
    }
    /// The log, what of it is in the archive, and what still waits to be synced.
    fn log(a: &Archive) -> (i64, i64, i64) {
        let real = log_size(&a.conn.lock().unwrap(), "NOOP").unwrap();
        let room = a.room.lock().unwrap();
        let room = room.as_ref().unwrap();
        assert_eq!(real, (room.log, room.copied));
        (room.log, room.copied, room.log - room.synced)
    }

    #[test]
    fn the_usual_settings_come_back_after_the_last_import() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let a = Arc::new(Archive::open(&path).unwrap());
        let usual = settings(&a);
        assert_eq!(usual[1..], [1000, 1]);
        write(&a, 1);
        assert_eq!(settings(&a), usual, "a write outside of an import");

        let (first, second) = (a.prioritize_import(), a.prioritize_import());
        write(&a, 1);
        assert_eq!(settings(&a), [CACHE, 0, 1]);
        drop(first);
        assert_eq!(settings(&a), [CACHE, 0, 1], "another import still runs");
        a.with_room(5000, |conn| Ok(assert_eq!(conn.query_row("PRAGMA synchronous", [], |r| r.get(0)), Ok(2)))).unwrap();
        // Deleting the archive ends the connection that had the room.
        a.reset_to_empty(&path).unwrap();
        assert_eq!(settings(&a), usual);
        write(&a, 1);
        assert_eq!(settings(&a), [CACHE, 0, 1]);
        drop(second);
        assert_eq!(settings(&a), usual);
        assert!(a.room.lock().unwrap().is_none());
    }

    #[test]
    fn what_another_copy_of_the_app_writes_does_not_count_as_synced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let a = Arc::new(Archive::open(&path).unwrap());
        let other = Connection::open(&path).unwrap();
        let _import = a.prioritize_import();
        write(&a, 800);
        let waiting = log(&a).2;
        // This import stores nothing, for example because the file did not change.
        a.with_room(0, |_| Ok(other.execute_batch("INSERT INTO filler VALUES(zeroblob(9000))")?)).unwrap();
        assert!(log(&a).2 > waiting && waiting >= SYNC_NEXT);
        write(&a, 1);
        assert_eq!(log(&a).2, 0);
    }

    #[test]
    fn the_log_gets_longer_but_never_waits_longer_for_a_sync() {
        let dir = tempfile::tempdir().unwrap();
        let a = Arc::new(Archive::open(&dir.path().join("archive.db")).unwrap());
        let import = a.prioritize_import();
        let mut longest = 0;
        for _ in 0..100 {
            write(&a, 90);
            let (pages, copied, waiting) = log(&a);
            assert_eq!(copied, 0);
            assert!(waiting < UNSYNCED, "{waiting} pages wait");
            longest = longest.max(pages);
        }
        assert!(longest > 9000, "{longest}");
        // One commit alone is above the limit and nothing said so before it: copied at once, as always.
        write(&a, 1500);
        let (pages, copied, waiting) = log(&a);
        assert_eq!((pages, waiting), (copied, 0));
        // The log starts again. What it had before does not count for the new one.
        write(&a, 90);
        let (pages, copied, waiting) = log(&a);
        assert!(pages < 200 && copied == 0 && waiting == pages, "{pages} {copied} {waiting}");
        while log(&a).1 == 0 {
            write(&a, 900);
            assert!(log(&a).0 < LONG_LOG + UNSYNCED);
        }
        write(&a, 500);
        write(&a, 600);
        drop(import);
        let (pages, copied) = log_size(&a.conn.lock().unwrap(), "NOOP").unwrap();
        assert!(pages > UNSYNCED && pages == copied, "an import leaves no long log: {pages} {copied}");
    }
}
