//! The disposable database one pass stages into.
use super::{index_deadline, live_index, schema};
use crate::index_error::Result;
use rusqlite::Connection;
use tp_runtime::query_deadline::QueryDeadline;

/// The staged build is discarded on failure, so it keeps no journal and never
/// syncs. Resolvers update rows out of order; a small cache writes pages repeatedly.
const STAGED_PRAGMAS: &str =
    "PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF; PRAGMA cache_size=-8192;";

/// Creates the disposable staged database inside a fresh `stage-*` directory.
pub(super) fn open_staged(
    cache: &std::path::Path,
    deadline: Option<&QueryDeadline>,
) -> Result<(tempfile::TempDir, Connection)> {
    let directory = tempfile::Builder::new()
        .prefix("stage-")
        .tempdir_in(cache)?;
    let mut staged = Connection::open(directory.path().join(live_index::INDEX_NAME))?;
    if let Some(deadline) = deadline {
        index_deadline::install(&mut staged, deadline)?;
    }
    staged.execute_batch(STAGED_PRAGMAS)?;
    schema::create_staged(&staged)?;
    if let Some(deadline) = deadline {
        index_deadline::check(deadline)?;
    }
    Ok((directory, staged))
}
