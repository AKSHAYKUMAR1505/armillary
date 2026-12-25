use crate::{
    boundary::{digest, ReadBoundary, MAX_SOURCE_RECORDS},
    readers::jsonl::ReaderError,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};
use std::{fs, path::Path};

pub fn file_uri(path: &Path) -> String {
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let bytes = path.to_string_lossy().replace('\\', "/").into_bytes();
    let mut result = "file:".to_string();
    for byte in bytes {
        if byte.is_ascii_alphanumeric() || b"/:-._~".contains(&byte) {
            result.push(byte as char);
        } else {
            result.push_str(&format!("%{byte:02X}"));
        }
    }
    result.push_str("?mode=ro");
    result
}
pub fn read_sqlite(
    boundary: &ReadBoundary,
    path: &Path,
    query: &str,
) -> Result<Vec<Value>, ReaderError> {
    read_sqlite_bounded(boundary, path, query).map(|r| r.0)
}
pub struct SqliteSnapshot {
    pub conn: Connection,
    pub file_identity: String,
    pub checksum: String,
    /// Byte length of the main database file as captured.
    pub main_len: u64,
    _temp: tempfile::TempDir,
}

impl SqliteSnapshot {
    /// The connection and the private folder that holds the copied files (keep the folder alive
    /// for as long as the connection is used; drop the connection first).
    pub fn into_parts(self) -> (Connection, tempfile::TempDir) {
        (self.conn, self._temp)
    }
}

pub fn open_sqlite_snapshot(
    boundary: &ReadBoundary,
    path: &Path,
) -> Result<SqliteSnapshot, ReaderError> {
    let name = path
        .file_name()
        .ok_or_else(|| ReaderError::Boundary("SQLite source must name a file".into()))?;
    let mut paths = vec![path.to_path_buf()];
    for suffix in ["-wal", "-shm"] {
        let mut companion = name.to_os_string();
        companion.push(suffix);
        paths.push(path.with_file_name(companion));
    }
    for _ in 0..3 {
        let mut captured = vec![];
        for (i, p) in paths.iter().enumerate() {
            match boundary.read(p) {
                Ok(b) => captured.push(Some(b)),
                Err(ReaderError::Io(e)) if i > 0 && e.kind() == std::io::ErrorKind::NotFound => {
                    captured.push(None)
                }
                Err(e) => return Err(e),
            }
        }
        let mut stable = true;
        for (p, before) in paths.iter().zip(&captured) {
            match (before, boundary.read(p)) {
                (Some(a), Ok(b)) if a.file_identity == b.file_identity && a.bytes == b.bytes => {}
                (None, Err(ReaderError::Io(e))) if e.kind() == std::io::ErrorKind::NotFound => {}
                (_, Err(ReaderError::Io(e))) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(e.into())
                }
                (_, Err(e @ (ReaderError::Boundary(_) | ReaderError::CredentialBlocked(_)))) => {
                    return Err(e)
                }
                _ => stable = false,
            }
        }
        if !stable {
            continue;
        }
        let temp = private_folder()?;
        let db = temp.path().join("snapshot.db");
        for (suffix, bytes) in ["", "-wal", "-shm"].iter().zip(&captured) {
            if let Some(b) = bytes {
                let p = temp.path().join(format!("snapshot.db{suffix}"));
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                use std::io::Write;
                options.open(&p)?.write_all(&b.bytes)?;
            }
        }
        let conn = open_private(&db)?;
        check_tables(&conn).map_err(|e| ReaderError::Parse(format!("SQLite database is damaged: {e}")))?;

        let main = captured[0].as_ref().unwrap();
        let mut checksum_bytes = vec![];
        for b in &captured {
            match b {
                Some(b) => {
                    checksum_bytes.extend_from_slice(&(b.bytes.len() as u64).to_be_bytes());
                    checksum_bytes.extend_from_slice(&b.bytes);
                }
                None => checksum_bytes.extend_from_slice(&0_u64.to_be_bytes()),
            }
        }
        return Ok(SqliteSnapshot {
            conn,
            file_identity: main.file_identity.clone(),
            checksum: digest(&checksum_bytes),
            main_len: main.bytes.len() as u64,
            _temp: temp,
        });
    }
    Err(ReaderError::Changed(
        "SQLite source changed during snapshot; retry".into(),
    ))
}

/// A folder that only this user can open, whatever the umask is.
fn private_folder() -> std::io::Result<tempfile::TempDir> {
    let mut folder = tempfile::Builder::new();
    #[cfg(unix)]
    folder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    folder.prefix("armillary-sqlite-").tempdir()
}

fn open_private(db: &Path) -> Result<Connection, ReaderError> {
    let conn = Connection::open_with_flags(
        file_uri(db),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| ReaderError::Parse(format!("SQLite snapshot: {e}")))?;
    conn.pragma_update(None, "query_only", true)
        .map_err(|e| ReaderError::Parse(e.to_string()))?;
    Ok(conn)
}

/// A private copy of a database that may be large and in use.
pub struct LiveSnapshot {
    // Before the folder, so that SQLite closes its files first.
    pub conn: Connection,
    /// Byte length of the main database file as captured.
    pub main_len: u64,
    _temp: tempfile::TempDir,
}

/// Open a private copy of a database of any size that its app may be writing to. On APFS the copy is
/// a clone: it takes no time and no space, and nothing is read before a query asks for it. Where a
/// clone is not possible the file is read whole as by `open_sqlite_snapshot`, with its size limit;
/// gigabytes are never copied.
///
/// Unlike `open_sqlite_snapshot` this does not check the tables. The caller checks those it reads.
pub fn open_live_sqlite(boundary: &ReadBoundary, path: &Path) -> Result<LiveSnapshot, ReaderError> {
    #[cfg(target_os = "macos")]
    if let Some(snapshot) = clone_live(boundary, path, &mut || {})? {
        return Ok(snapshot);
    }
    let SqliteSnapshot { conn, main_len, _temp, .. } = open_sqlite_snapshot(boundary, path)?;
    Ok(LiveSnapshot { conn, main_len, _temp })
}

/// How often a clone is tried again when a checkpoint of the app came in between, and the longest
/// wait before the next try. All tries together take less than two seconds.
#[cfg(target_os = "macos")]
const CLONE_TRIES: u32 = 24;
#[cfg(target_os = "macos")]
const CLONE_WAIT_MS: u64 = 80;

/// Clone the database and its write-ahead log so that both belong together, or `None` where the file
/// system cannot clone.
///
/// The order matters. In WAL mode the app only appends to the log, until a checkpoint copies the log
/// into the main file; only after a complete checkpoint may the log start over. So the main file is
/// cloned first and the log second, and the pair is taken only if the main file is the same file with
/// the same size and time of change before the first and after the second clone:
/// - No checkpoint wrote to the main file in between, so the log cannot have started over with
///   content that this copy of the main file lacks.
/// - Commits appended in between are only more log. SQLite drops an unfinished one at its end, because
///   its checksums or its commit record are missing.
/// - A checkpoint that was half done before the first clone is harmless: the log still has every page.
///
/// So a log that grows does not need another try, and an app that never stops writing cannot keep
/// this from succeeding. The shared memory file is not cloned; SQLite builds it from the log.
///
/// `between` runs between the two clones, for the tests.
#[cfg(target_os = "macos")]
fn clone_live(
    boundary: &ReadBoundary,
    path: &Path,
    between: &mut dyn FnMut(),
) -> Result<Option<LiveSnapshot>, ReaderError> {
    // The boundary refuses a link that leads out of the approved folders. For one that stays inside,
    // SQLite keeps the log beside the file it leads to.
    let path = &boundary.open(path).and_then(|_| Ok(path.canonicalize()?))?;
    let companion = |suffix: &str| {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        std::path::PathBuf::from(name)
    };
    let (wal, journal) = (companion("-wal"), companion("-journal"));
    for attempt in 0..CLONE_TRIES {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis((u64::from(attempt) * 10).min(CLONE_WAIT_MS)));
        }
        let temp = private_folder()?;
        let db = temp.path().join("snapshot.db");
        let main = boundary.open(path)?;
        let before = (main.file_identity.clone(), main.metadata.len(), main.metadata.modified()?);
        if !clone_file(&main.file, &db)? {
            return Ok(None);
        }
        between();
        match boundary.open(&wal) {
            Ok(log) => {
                if !clone_file(&log.file, &temp.path().join("snapshot.db-wal"))? {
                    return Ok(None);
                }
            }
            Err(ReaderError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        // A database in the older rollback mode is changed in place while this file exists.
        let in_place = fs::symlink_metadata(&journal).is_ok_and(|m| m.len() > 0);
        let after = match boundary.open(path) {
            Ok(f) => (f.file_identity, f.metadata.len(), f.metadata.modified()?),
            Err(ReaderError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if in_place || before != after || fs::metadata(&db)?.len() != before.1 {
            continue;
        }
        return Ok(Some(LiveSnapshot { conn: open_private(&db)?, main_len: before.1, _temp: temp }));
    }
    Err(ReaderError::Changed("SQLite source changed during snapshot; retry".into()))
}

/// Clone an open file to a path that does not exist yet. False where that is not supported.
#[cfg(target_os = "macos")]
fn clone_file(source: &fs::File, target: &Path) -> Result<bool, ReaderError> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt, unix::fs::PermissionsExt};
    let name = std::ffi::CString::new(target.as_os_str().as_bytes())
        .map_err(|_| ReaderError::Boundary("NUL in path".into()))?;
    // SAFETY: the descriptor stays open for the call and the absolute target path is NUL-terminated.
    if unsafe { libc::fclonefileat(source.as_raw_fd(), libc::AT_FDCWD, name.as_ptr(), 0) } != 0 {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOTSUP | libc::EXDEV | libc::ENOSYS) => Ok(false),
            _ => Err(error.into()),
        };
    }
    fs::set_permissions(target, fs::Permissions::from_mode(0o600))?;
    Ok(true)
}

/// A damaged database can still give a part of its rows, which must not pass for the whole history. Virtual
/// tables are left out: they can need a module that only their app has.
fn check_tables(conn: &Connection) -> Result<(), String> {
    let find = || -> rusqlite::Result<Vec<String>> {
        let mut tables = conn.prepare("SELECT name FROM sqlite_master WHERE type='table' AND rootpage>0")?;
        let names = tables.query_map([], |r| r.get(0))?.collect();
        names
    };
    find().map_err(|e| e.to_string())?.iter().try_for_each(|table| check_table(conn, table))
}

pub(crate) fn check_table(conn: &Connection, table: &str) -> Result<(), String> {
    let sql = format!("PRAGMA quick_check('{}')", table.replace('\'', "''"));
    let found: String = conn.query_row(&sql, [], |r| r.get(0)).map_err(|e| e.to_string())?;
    if found != "ok" {
        return Err(format!("table {table} cannot be read"));
    }
    Ok(())
}

/// Only the private snapshot is opened by SQLite. Source DB, WAL and SHM are
/// read through the same no-follow boundary and checked again after copying.
pub fn read_sqlite_bounded(
    boundary: &ReadBoundary,
    path: &Path,
    query: &str,
) -> Result<(Vec<Value>, String, u64, String), ReaderError> {
    let first = query
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if first != "select" && first != "with" {
        return Err(ReaderError::Parse(
            "SQLite query must be SELECT or WITH".into(),
        ));
    }
    let snapshot = open_sqlite_snapshot(boundary, path)?;
    let mut stmt = snapshot
        .conn
        .prepare(query)
        .map_err(|e| ReaderError::Parse(e.to_string()))?;
    if !stmt.readonly() {
        return Err(ReaderError::Parse("write query rejected".into()));
    }
    let names: Vec<_> = stmt.column_names().map(|s| s.to_string()).collect();
    let mut rows = stmt
        .query([])
        .map_err(|e| ReaderError::Parse(e.to_string()))?;
    let mut out = vec![];
    while let Some(row) = rows.next().map_err(|e| ReaderError::Parse(e.to_string()))? {
        if out.len() >= MAX_SOURCE_RECORDS {
            return Err(ReaderError::Limit("too many SQLite rows".into()));
        }
        let mut obj = Map::new();
        for (i, name) in names.iter().enumerate() {
            let value = match row
                .get_ref(i)
                .map_err(|e| ReaderError::Parse(e.to_string()))?
            {
                rusqlite::types::ValueRef::Null => Value::Null,
                rusqlite::types::ValueRef::Integer(v) => Value::from(v),
                rusqlite::types::ValueRef::Real(v) => serde_json::Number::from_f64(v)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
                rusqlite::types::ValueRef::Text(v) => Value::String(
                    std::str::from_utf8(v)
                        .map_err(|e| ReaderError::Parse(e.to_string()))?
                        .to_owned(),
                ),
                rusqlite::types::ValueRef::Blob(_) => {
                    return Err(ReaderError::Parse(
                        "BLOB requires a dedicated decoder or SQL projection".into(),
                    ))
                }
            };
            obj.insert(name.clone(), value);
        }
        out.push(Value::Object(obj));
    }
    let len = out.len() as u64;
    Ok((out, snapshot.file_identity, len, snapshot.checksum))
}

#[cfg(all(test, target_os = "macos"))]
mod live_tests {
    use super::*;

    fn count(conn: &Connection) -> i64 {
        conn.query_row("SELECT count(*) FROM a", [], |r| r.get(0)).unwrap()
    }

    /// Between the two clones the app writes everything into the main file and starts its log over. The
    /// old main file and the new log do not belong together; the pair must not be taken.
    #[test]
    fn a_checkpoint_between_the_clones_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live.db");
        let app = Connection::open(&path).unwrap();
        app.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE a(x); CREATE TABLE b(x);
             INSERT INTO a VALUES(1); INSERT INTO b VALUES(1);",
        )
        .unwrap();
        let boundary = ReadBoundary::new(&[dir.path().to_path_buf()]).unwrap();
        let mut calls = 0;
        let mut between = || {
            calls += 1;
            if calls <= 3 {
                app.execute_batch(
                    "PRAGMA wal_checkpoint(TRUNCATE);
                     BEGIN; INSERT INTO a VALUES(2); INSERT INTO b VALUES(2); COMMIT;",
                )
                .unwrap();
            }
        };
        let snapshot = clone_live(&boundary, &path, &mut between).unwrap().expect("this volume can clone");
        assert_eq!(count(&snapshot.conn), 4);
        assert_eq!(snapshot.conn.query_row("SELECT count(*) FROM b", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
        drop(snapshot);
        assert_eq!(calls, 4, "three pairs were refused");

        // A log that only grows needs no other try.
        let mut calls = 0;
        let mut grow = || {
            calls += 1;
            app.execute_batch("INSERT INTO a VALUES(3)").unwrap();
        };
        clone_live(&boundary, &path, &mut grow).unwrap().unwrap();
        assert_eq!(calls, 1);

        // An app that never leaves the file alone ends in an error and not in a wrong copy.
        let mut always = || app.execute_batch("INSERT INTO a VALUES(4); PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        assert!(matches!(clone_live(&boundary, &path, &mut always), Err(ReaderError::Changed(_))));
    }

    #[test]
    fn a_copy_is_private_and_goes_away() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live.db");
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE a(x)").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let boundary = ReadBoundary::new(&[dir.path().to_path_buf()]).unwrap();
        let snapshot = clone_live(&boundary, &path, &mut || {}).unwrap().unwrap();
        let folder = snapshot._temp.path().to_path_buf();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&folder), mode(&folder.join("snapshot.db"))), (0o700, 0o600));
        assert!(snapshot.conn.execute_batch("INSERT INTO a VALUES(1)").is_err(), "read only");
        drop(snapshot);
        assert!(!folder.exists());
    }
}
