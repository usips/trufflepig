use crate::{
    results::Hit,
    source,
    store::{ContentReader, Store},
};
use rusqlite::Row;

/// Builds a hit from metadata columns and loads source bytes only when its
/// revision differs from the one cached by this reader.
pub(super) struct HitRowReader<'conn> {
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
            contents: ContentReader::new(&store.conn).map_err(as_sqlite)?,
        })
    }

    /// Source bytes of `revision`, reused while it repeats.
    pub(super) fn source(&mut self, revision: &str) -> rusqlite::Result<&[u8]> {
        self.contents.read(revision).map_err(as_sqlite)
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
        let bytes = self.source(columns.revision)?;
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

/// Row callbacks can only return SQLite errors.
fn as_sqlite(error: crate::index_error::IndexError) -> rusqlite::Error {
    match error {
        crate::index_error::IndexError::Sqlite(error) => *error,
        error => rusqlite::Error::ToSqlConversionFailure(Box::new(error)),
    }
}
