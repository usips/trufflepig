//! Numbered store files. The highest number is current; a damaged file keeps its
//! name, so connections still open on it never touch the WAL of its replacement.
use super::{BATCH_ROWS, VectorRow, insert};
use crate::{
    content_identity::ContentKey,
    semantic_error::{Result, SemanticContext},
    vector_codec,
};
use fs2::FileExt;
use rusqlite::{Connection, OpenFlags, params};
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) const SCHEMA_VERSION: i64 = 1;
/// Holds five rows; a 4 KiB page holds one and wastes a quarter of itself.
const PAGE_SIZE: u64 = 16 * 1024;
pub(super) const WRITER_CACHE: &str = "PRAGMA cache_size=-2048;";
const PREFIX: &str = "vectors-";
const SUFFIX: &str = ".sqlite3";
/// Left by a reader that found damage, since readers cannot replace the file.
const SUSPECT: &str = "vectors.suspect";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StoreFile {
    pub number: u32,
    pub path: PathBuf,
}

/// The current store file of `directory`, if it has one.
pub(super) fn current(directory: &Path) -> Result<Option<StoreFile>> {
    Ok(numbered(directory)?
        .into_iter()
        .max_by_key(|file| file.number))
}

fn numbered(directory: &Path) -> Result<Vec<StoreFile>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut files = Vec::with_capacity(2);
    for entry in entries {
        let entry = entry?;
        let number = entry.file_name().to_str().and_then(|name| {
            name.strip_prefix(PREFIX)?
                .strip_suffix(SUFFIX)?
                .parse()
                .ok()
        });
        if let Some(number) = number {
            files.push(StoreFile {
                number,
                path: entry.path(),
            });
        }
    }
    Ok(files)
}

/// Reports damage a reader met; the next writer checks the file.
pub(super) fn mark_suspect(directory: &Path) {
    let _ = File::create(directory.join(SUSPECT));
}

/// Opens the current file for writing, creating the first one. A file that cannot be
/// opened as a store, or that is suspect and fails its check, is set aside first.
pub(super) fn open_current(directory: &Path) -> Result<(StoreFile, Connection)> {
    let suspect = directory.join(SUSPECT);
    if suspect.exists() {
        if let Some(file) = current(directory)?
            && !passes_check(&file.path)
        {
            set_aside(directory, file.number)?;
        }
        let _ = fs::remove_file(suspect);
    }
    let file = match current(directory)? {
        Some(file) => file,
        None => create_after(directory, None)?,
    };
    match connect(&file.path) {
        Ok(Some(db)) => Ok((file, db)),
        Ok(None) => reopen_after(directory, &file),
        Err(error) if error.is_sqlite_damaged() => reopen_after(directory, &file),
        Err(error) => Err(error),
    }
}

fn reopen_after(directory: &Path, damaged: &StoreFile) -> Result<(StoreFile, Connection)> {
    let file = create_after(directory, Some(damaged.number))?;
    let db = connect(&file.path)?.context("new vector store has another schema")?;
    Ok((file, db))
}

/// Replaces file `damaged` with the next number unless another process already did.
pub(super) fn set_aside(directory: &Path, damaged: u32) -> Result<()> {
    create_after(directory, Some(damaged)).map(|_| ())
}

fn passes_check(path: &Path) -> bool {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|db| {
            db.busy_timeout(Duration::from_secs(10))?;
            db.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0))
        })
        .is_ok_and(|result| result == "ok")
}

/// `None` when the file holds another schema.
fn connect(path: &Path) -> Result<Option<Connection>> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_secs(10))?;
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != SCHEMA_VERSION {
        return Ok(None);
    }
    db.execute_batch("PRAGMA synchronous=NORMAL;")?;
    db.execute_batch(WRITER_CACHE)?;
    db.pragma_update(
        None,
        "max_page_count",
        i64::try_from(crate::STORE_BYTES / PAGE_SIZE).unwrap_or(i64::MAX),
    )?;
    Ok(Some(db))
}

/// Creates the file after `previous`, filled with what `previous` can still yield.
/// Returns the current file instead when another process created it first.
fn create_after(directory: &Path, previous: Option<u32>) -> Result<StoreFile> {
    let _lock = CreationLock::acquire(directory)?;
    let files = numbered(directory)?;
    let latest = files.iter().max_by_key(|file| file.number);
    if let Some(latest) = latest
        && Some(latest.number) != previous
    {
        return Ok(latest.clone());
    }
    let number = previous.map_or(1, |number| number + 1);
    let path = directory.join(format!("{PREFIX}{number:08}{SUFFIX}"));
    let staged = directory.join("vectors.new");
    remove_database(&staged)?;
    let mut db = Connection::open(&staged)?;
    db.pragma_update(None, "page_size", PAGE_SIZE as i64)?;
    // Nothing names the staged file yet, so it is synced once, before its rename.
    db.execute_batch(
        "PRAGMA auto_vacuum=INCREMENTAL; PRAGMA synchronous=OFF;
         CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
         CREATE TABLE vectors(id INTEGER PRIMARY KEY,key BLOB UNIQUE NOT NULL,vector BLOB NOT NULL);
         CREATE TABLE unused(key BLOB PRIMARY KEY,since INTEGER NOT NULL) WITHOUT ROWID;
         CREATE TABLE imports(source TEXT PRIMARY KEY,stamp TEXT NOT NULL,kept TEXT);
         INSERT INTO meta VALUES('id',lower(hex(randomblob(16))));",
    )?;
    db.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    if let Some(latest) = latest {
        salvage(&latest.path, &mut db)?;
    }
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.close().map_err(|(_, error)| error)?;
    File::open(&staged)?.sync_all()?;
    fs::rename(&staged, &path).context("publish vector store")?;
    // The damaged file stays for inspection; no name is ever used again, so files
    // set aside before it can go.
    for old in files.iter().filter(|file| Some(file.number) != previous) {
        remove_database(&old.path)?;
    }
    Ok(StoreFile { number, path })
}

/// Copies every valid vector readable from either end of a damaged file.
fn salvage(damaged: &Path, target: &mut Connection) -> Result<()> {
    let Ok(source) = Connection::open_with_flags(damaged, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return Ok(());
    };
    source.busy_timeout(Duration::from_secs(10))?;
    for order in ["ASC", "DESC"] {
        let Ok(mut statement) = source.prepare(&format!(
            "SELECT key,vector FROM vectors NOT INDEXED ORDER BY id {order}"
        )) else {
            return Ok(());
        };
        let Ok(mut rows) = statement.query([]) else {
            return Ok(());
        };
        let mut batch = Vec::with_capacity(BATCH_ROWS);
        let complete = loop {
            match rows.next() {
                Ok(Some(row)) => batch.extend(stored_row(row)),
                Ok(None) => break true,
                Err(_) => break false,
            }
            if batch.len() == BATCH_ROWS {
                keep(target, &batch)?;
                batch.clear();
            }
        };
        keep(target, &batch)?;
        if complete {
            break;
        }
    }
    Ok(())
}

fn stored_row(row: &rusqlite::Row<'_>) -> Option<VectorRow> {
    let key = ContentKey::from_bytes(row.get_ref(0).ok()?.as_blob().ok()?)?;
    let vector = vector_codec::decode(row.get_ref(1).ok()?.as_blob().ok()?)?;
    Some((key, vector_codec::encode(&vector).ok()?))
}

/// Adds rows whose key is not stored yet.
pub(super) fn keep(target: &mut Connection, rows: &[VectorRow]) -> Result<u64> {
    insert(
        target,
        "INSERT OR IGNORE INTO vectors(key,vector) VALUES(?1,?2)",
        rows,
    )
}

fn remove_database(path: &Path) -> Result<()> {
    for suffix in ["-journal", "-shm", "-wal", ""] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match fs::remove_file(&name) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// The store's identity; it changes when vectors may have been lost.
pub(super) fn identity(db: &Connection) -> Result<String> {
    Ok(
        db.query_row("SELECT value FROM meta WHERE key='id'", [], |row| {
            row.get(0)
        })?,
    )
}

pub(super) fn read_time(db: &Connection, key: &str) -> Result<Option<i64>> {
    use rusqlite::OptionalExtension;
    Ok(db
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |row| {
            row.get::<_, String>(0)
        })
        .optional()?
        .and_then(|value| value.parse().ok()))
}

pub(super) fn write_time(db: &Connection, key: &str, time: i64) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO meta VALUES(?1,?2)",
        params![key, time.to_string()],
    )?;
    Ok(())
}

/// Serializes the creation of store files between processes.
struct CreationLock(File);

impl CreationLock {
    fn acquire(directory: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join("vectors.lock"))?;
        FileExt::lock_exclusive(&file)?;
        Ok(Self(file))
    }
}

impl Drop for CreationLock {
    fn drop(&mut self) {
        // A forked child may hold a copy until it execs, so closing is not enough.
        let _ = FileExt::unlock(&self.0);
    }
}
