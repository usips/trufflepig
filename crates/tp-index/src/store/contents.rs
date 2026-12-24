//! Source bytes in `contents`: one checksummed zstd frame per revision, with
//! its length and last line number in plain columns.
use super::republish_request::report_damage;
use crate::index_error::{IndexError, Result};
use crate::source::read_contained;
use rusqlite::{CachedStatement, Connection, OptionalExtension, params};
use tp_kernel::path_codec::decode_path;

/// Source text shrinks about 3.5 times at this level; 9 saves 7% more.
const LEVEL: i32 = 3;

/// Stores `source` under `revision`; false when that revision is already stored.
pub(crate) fn insert_content(conn: &Connection, revision: &str, source: &[u8]) -> Result<bool> {
    let mut compressor = zstd::bulk::Compressor::new(LEVEL)?;
    compressor.include_checksum(true)?;
    let inserted = conn
        .prepare_cached(
            "INSERT OR IGNORE INTO contents(revision,length,last_line,bytes) VALUES(?1,?2,?3,?4)",
        )?
        .execute(params![
            revision,
            i64::try_from(source.len())?,
            last_line(source),
            compressor.compress(source)?
        ])?;
    Ok(inserted == 1)
}

/// Copies `revision` between databases as stored, once its bytes are checked;
/// a damaged frame is replaced by one from the file on disk.
pub(super) fn copy_content(
    source: &mut ContentReader<'_>,
    target: &Connection,
    revision: &str,
) -> Result<()> {
    source.read(revision)?;
    if source.recovered {
        insert_content(target, revision, &source.bytes)?;
        return Ok(());
    }
    let mut select = source
        .conn
        .prepare_cached("SELECT length,last_line,bytes FROM contents WHERE revision=?1")?;
    let mut rows = select.query([revision])?;
    if let Some(row) = rows.next()? {
        target
            .prepare_cached(
                "INSERT OR IGNORE INTO contents(revision,length,last_line,bytes) VALUES(?1,?2,?3,?4)",
            )?
            .execute(params![
                revision,
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get_ref(2)?.as_blob()?
            ])?;
    }
    Ok(())
}

/// The number of the last line; a final newline does not start another.
fn last_line(source: &[u8]) -> i64 {
    let newlines = memchr::memchr_iter(b'\n', source).count() as i64;
    1 + newlines - i64::from(source.ends_with(b"\n"))
}

/// The bytes stored for `revision`, or `None` when it is not stored.
pub fn read_content(conn: &Connection, revision: &str) -> Result<Option<Vec<u8>>> {
    let mut reader = ContentReader::new(conn)?;
    Ok(if reader.load(revision)? {
        Some(reader.into_bytes())
    } else {
        None
    })
}

/// Treats damaged bytes as absent, for readers that only lose detail by it.
pub(crate) fn undamaged<T>(read: Result<Option<T>>) -> Result<Option<T>> {
    match read {
        Err(error) if error.is_damaged_contents() => Ok(None),
        read => read,
    }
}

/// Reads stored bytes, keeping the last revision; callers visit one file's rows
/// together, so each file is decompressed once.
pub(crate) struct ContentReader<'conn> {
    conn: &'conn Connection,
    select: CachedStatement<'conn>,
    decompressor: zstd::bulk::Decompressor<'static>,
    revision: Option<Box<str>>,
    bytes: Vec<u8>,
    /// `bytes` came from the file on disk because the stored ones are damaged.
    recovered: bool,
}

impl<'conn> ContentReader<'conn> {
    pub(crate) fn new(conn: &'conn Connection) -> Result<Self> {
        Ok(Self {
            conn,
            select: conn.prepare_cached("SELECT length,bytes FROM contents WHERE revision=?1")?,
            decompressor: zstd::bulk::Decompressor::new()?,
            revision: None,
            bytes: Vec::new(),
            recovered: false,
        })
    }

    /// The bytes of `revision`; an unknown revision is an error.
    pub(crate) fn read(&mut self, revision: &str) -> Result<&[u8]> {
        if !self.load(revision)? {
            return Err(IndexError::msg(format!(
                "published contents missing for revision {revision}"
            )));
        }
        Ok(&self.bytes)
    }

    /// The bytes of `revision`, or `None` when it is not stored.
    pub(crate) fn find(&mut self, revision: &str) -> Result<Option<&[u8]>> {
        Ok(self.load(revision)?.then_some(self.bytes.as_slice()))
    }

    fn load(&mut self, revision: &str) -> Result<bool> {
        if self.revision.as_deref() == Some(revision) {
            return Ok(true);
        }
        self.revision = None;
        let Self {
            select,
            decompressor,
            bytes,
            ..
        } = self;
        let found = select
            .query_row([revision], |row| {
                let length = usize::try_from(row.get::<_, i64>(0)?).unwrap_or(0);
                Ok(decompress(
                    decompressor,
                    row.get_ref(1)?.as_blob()?,
                    length,
                    bytes,
                ))
            })
            .optional()?;
        let Some(decompressed) = found else {
            return Ok(false);
        };
        self.recovered = !decompressed;
        if !decompressed {
            report_damage(self.conn, revision);
            self.bytes = undamaged_source(self.conn, revision)?;
        }
        self.revision = Some(revision.into());
        Ok(true)
    }

    fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// The file on disk whose bytes still are `revision`; the error names the file.
fn undamaged_source(conn: &Connection, revision: &str) -> Result<Vec<u8>> {
    let mut statement = conn.prepare(
        "SELECT f.path,(SELECT value FROM meta WHERE key='root') FROM files f
         WHERE f.revision=?1 ORDER BY f.path",
    )?;
    let mut rows = statement.query([revision])?;
    let mut damaged: Option<Box<str>> = None;
    while let Some(row) = rows.next()? {
        let path = row.get_ref(0)?.as_str()?;
        if let Some(root) = row.get_ref(1)?.as_str_or_null()? {
            let limit = usize::try_from(super::MAX_SOURCE_BYTES)?;
            let current = read_contained(&decode_path(root)?, &decode_path(path)?, limit);
            if let Ok(bytes) = current
                && blake3::hash(&bytes).to_hex().as_str() == revision
            {
                return Ok(bytes);
            }
        }
        damaged.get_or_insert_with(|| path.into());
    }
    Err(IndexError::DamagedContents {
        file: damaged.unwrap_or_else(|| format!("revision {revision}").into()),
    })
}

/// Decompresses one frame, which must hold exactly `length` bytes; false when it
/// does not. Space is reserved for no more than the frame itself announces.
fn decompress(
    decompressor: &mut zstd::bulk::Decompressor<'static>,
    frame: &[u8],
    length: usize,
    output: &mut Vec<u8>,
) -> bool {
    output.clear();
    let announced = zstd::zstd_safe::get_frame_content_size(frame)
        .ok()
        .flatten();
    if announced != Some(length as u64) {
        return false;
    }
    output.reserve_exact(length);
    decompressor
        .decompress_to_buffer(frame, output)
        .is_ok_and(|written| written == length)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with(source: &[u8]) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::store::schema::create_live(&conn).unwrap();
        assert!(insert_content(&conn, "r", source).unwrap());
        conn
    }

    #[test]
    fn contents_round_trip_with_their_line_count() {
        for (source, lines) in [
            (&b""[..], 1),
            (b"a", 1),
            (b"a\n", 1),
            (b"a\nb", 2),
            (b"\n\n", 2),
        ] {
            let conn = store_with(source);
            assert_eq!(read_content(&conn, "r").unwrap().unwrap(), source);
            let stored: [i64; 2] = conn
                .query_row("SELECT length,last_line FROM contents", [], |row| {
                    Ok([row.get(0)?, row.get(1)?])
                })
                .unwrap();
            assert_eq!(stored, [source.len() as i64, lines]);
        }
        let conn = store_with(b"a");
        assert!(!insert_content(&conn, "r", b"a").unwrap());
        assert!(read_content(&conn, "absent").unwrap().is_none());
    }

    #[test]
    fn damaged_frames_are_typed_errors() {
        let source = b"fn alpha() { beta(); }\n".repeat(40);
        let conn = store_with(&source);
        let frame: Vec<u8> = conn
            .query_row("SELECT bytes FROM contents", [], |row| row.get(0))
            .unwrap();
        for position in 0..frame.len() {
            let mut damaged = frame.clone();
            damaged[position] ^= 0x10;
            conn.execute("UPDATE contents SET bytes=?1", [&damaged])
                .unwrap();
            // A flipped reserved or window bit may leave the content intact.
            match read_content(&conn, "r") {
                Ok(read) => assert_eq!(read.unwrap(), source, "byte {position}"),
                Err(error) => assert!(error.is_damaged_contents(), "byte {position}: {error}"),
            }
        }
        conn.execute("UPDATE contents SET bytes=?1,length=length+1", [&frame])
            .unwrap();
        assert!(read_content(&conn, "r").unwrap_err().is_damaged_contents());
    }
}
