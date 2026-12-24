//! Whether the published rows were derived the way this build derives them, so a
//! pass may keep the rows of files that did not change.
use super::{php_resolver, regions, scan};
use crate::index_error::Result;
use rusqlite::{Connection, OptionalExtension};

/// Identifies how this build turns a tree into rows other than regions: the
/// extraction, its encoding, and the resolvers.
pub(super) fn rows_contract() -> String {
    format!(
        "{}:{}",
        scan::extraction_cache_version(),
        php_resolver::SHARED_RESOLVER_REVISION
    )
}

/// Whether the live regions were built by this binary's region construction.
pub(super) fn regions_current(conn: &Connection) -> Result<bool> {
    holds_contract(conn, "regions_contract", &regions::contract())
}

/// Whether unchanged files may keep their published rows; false when nothing
/// is published.
pub(super) fn rows_current(conn: &Connection) -> Result<bool> {
    Ok(regions_current(conn)? && holds_contract(conn, "rows_contract", &rows_contract())?)
}

fn holds_contract(conn: &Connection, key: &str, contract: &str) -> Result<bool> {
    let stored: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(stored.is_some_and(|stored| stored == contract))
}
