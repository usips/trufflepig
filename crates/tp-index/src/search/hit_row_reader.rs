use crate::{results::Hit, source, store::Store};
use rusqlite::{Row, Statement};

/// Builds a hit from metadata columns and fetches source bytes only when its
/// revision differs from the one cached by this reader.
pub(super) struct HitRowReader<'conn> {
    contents: Statement<'conn>,
    cached_revision: Option<String>,
    cached_bytes: Vec<u8>,
}

impl<'conn> HitRowReader<'conn> {
    pub(super) fn new(store: &'conn Store) -> rusqlite::Result<Self> {
        Ok(Self {
            contents: store
                .conn
                .prepare("SELECT bytes FROM contents WHERE revision=?1")?,
            cached_revision: None,
            cached_bytes: Vec::new(),
        })
    }

    /// Source bytes of the row's revision (column 1), reused while it repeats.
    pub(super) fn source(&mut self, row: &Row<'_>) -> rusqlite::Result<&[u8]> {
        let revision = row.get_ref(1)?.as_str()?;
        if self.cached_revision.as_deref() != Some(revision) {
            self.contents.query_row([revision], |content| {
                let bytes = content.get_ref(0)?.as_blob()?;
                self.cached_bytes.clear();
                self.cached_bytes.extend_from_slice(bytes);
                Ok(())
            })?;
            self.cached_revision = Some(revision.to_owned());
        }
        Ok(&self.cached_bytes)
    }

    pub(super) fn read(&mut self, row: &Row<'_>) -> rusqlite::Result<Hit> {
        self.source(row)?;
        let path = row.get_ref(0)?.as_str()?;
        let revision = row.get_ref(1)?.as_str()?;
        let start = row.get::<_, i64>(2)? as usize;
        let end = row.get::<_, i64>(3)? as usize;
        let (start_line, end_line) = source::line_span(&self.cached_bytes, start, end);
        let name = row.get_ref(4)?.as_str()?;
        let kind = row.get_ref(5)?.as_str()?;
        let container = row.get_ref(6)?.as_str_or_null()?;
        let provenance = row.get_ref(7)?.as_str()?;
        Ok(Hit::new(path, start, end, start_line, end_line, name, kind)
            .with_revision(Some(revision))
            .with_container(container)
            .with_provenance(Some(provenance)))
    }
}
