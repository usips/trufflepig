use crate::{
    index_error::Result,
    results::Hit,
    source,
    store::{ContentReader, NamedFile, Store},
};
use rusqlite::Row;

/// Files named in `unsearched_paths`; `damaged_files` has the full count.
const UNSEARCHED_PATH_SAMPLE: usize = 5;

/// Builds a hit from metadata columns and loads source bytes only when its
/// revision differs from the one cached by this reader. A file whose stored
/// bytes are damaged yields hits without lines, and [`leave_out_unreadable`]
/// drops them unless the recheck replaced them from the file on disk.
pub(super) struct HitRowReader<'conn> {
    store: &'conn Store,
    contents: ContentReader<'conn>,
}

/// The columns [`HitRowReader::read`] expects, in order.
#[derive(Clone, Copy)]
pub(super) struct HitColumns<'a> {
    pub(super) path: &'a str,
    pub(super) revision: &'a str,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) name: &'a str,
    pub(super) kind: &'a str,
    pub(super) container: Option<&'a str>,
    pub(super) provenance: &'a str,
}

impl<'conn> HitRowReader<'conn> {
    pub(super) fn new(store: &'conn Store) -> rusqlite::Result<Self> {
        Ok(Self {
            store,
            contents: ContentReader::new(&store.conn).map_err(as_sqlite)?,
        })
    }

    /// Source bytes of a file at `revision`, reused while it repeats; empty, and
    /// noted as unreadable, when they are damaged.
    pub(super) fn source(&mut self, path: &str, revision: &str) -> rusqlite::Result<&[u8]> {
        match self.contents.read(revision) {
            Ok(bytes) => Ok(bytes),
            Err(error) if error.is_damaged_contents() => {
                self.store.note_unreadable(path, revision, false);
                Ok(&[])
            }
            Err(error) => Err(as_sqlite(error)),
        }
    }

    pub(super) fn read(&mut self, row: &Row<'_>) -> rusqlite::Result<Hit> {
        self.hit(&HitColumns {
            path: row.get_ref(0)?.as_str()?,
            revision: row.get_ref(1)?.as_str()?,
            start: row.get::<_, i64>(2)? as usize,
            end: row.get::<_, i64>(3)? as usize,
            name: row.get_ref(4)?.as_str()?,
            kind: row.get_ref(5)?.as_str()?,
            container: row.get_ref(6)?.as_str_or_null()?,
            provenance: row.get_ref(7)?.as_str()?,
        })
    }

    pub(super) fn hit(&mut self, columns: &HitColumns<'_>) -> rusqlite::Result<Hit> {
        let HitColumns { start, end, .. } = *columns;
        let bytes = self.source(columns.path, columns.revision)?;
        let (start_line, end_line) = source::line_span(bytes, start, end);
        let (name, kind) = (columns.name, columns.kind);
        Ok(
            Hit::new(columns.path, start, end, start_line, end_line, name, kind)
                .with_revision(Some(columns.revision))
                .with_container(columns.container)
                .with_provenance(Some(columns.provenance)),
        )
    }
}

/// Drops hits whose lines could not be read, and names their files in `coverage`
/// as [unsearched](../../../docs/index-contract.md#coherent-publication), with
/// files passed over by [`unless_unreadable`]. Returns whether any file is missing.
pub(super) fn leave_out_unreadable(
    store: &Store,
    hits: &mut Vec<Hit>,
    coverage: &mut serde_json::Value,
) -> bool {
    let unreadable = store.take_unreadable();
    let skipped = unreadable.iter().filter(|file| file.skipped);
    let mut dropped: Vec<Box<str>> = skipped.map(|file| file.path.clone()).collect();
    hits.retain(|hit| {
        let revision = hit.revision();
        let lost = unreadable
            .iter()
            .find(|file| file.path == hit.path && revision == Some(file.revision.as_ref()));
        if let Some(file) = lost
            && !dropped.contains(&file.path)
        {
            dropped.push(file.path.clone());
        }
        lost.is_none()
    });
    if dropped.is_empty() {
        return false;
    }
    let mut named = coverage["unsearched_paths"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let room = UNSEARCHED_PATH_SAMPLE.saturating_sub(named.len());
    let labels = dropped.iter().take(room);
    named.extend(labels.map(|path| format!("{path} (damaged_contents)").into()));
    coverage["unsearched_paths"] = named.into();
    coverage["damaged_files"] = dropped.len().into();
    true
}

/// `read` of one file, or `None` when neither its facts nor its bytes can be
/// read; the file is then noted for [`leave_out_unreadable`].
pub(super) fn unless_unreadable<T>(
    store: &Store,
    file: &NamedFile,
    read: Result<T>,
) -> Result<Option<T>> {
    match read {
        Ok(read) => Ok(Some(read)),
        Err(error) if error.is_damaged_contents() => {
            store.note_unreadable(&file.path, &file.revision, true);
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Row callbacks can only return SQLite errors.
fn as_sqlite(error: crate::index_error::IndexError) -> rusqlite::Error {
    match error {
        crate::index_error::IndexError::Sqlite(error) => *error,
        error => rusqlite::Error::ToSqlConversionFailure(Box::new(error)),
    }
}
