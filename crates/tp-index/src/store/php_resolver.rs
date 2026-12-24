mod hierarchy_index;
mod parent_lookup;
mod parent_projection;
mod php_names;
mod php_parents;
mod xenforo;

#[cfg(test)]
mod tests;

use crate::index_error::Result;
use crate::store::inheritance::DerivedBudget;
use rusqlite::Connection;

/// Bump when any resolver would store other rows for the same tree.
pub(crate) const SHARED_RESOLVER_REVISION: &str = "content-ordered-candidates-v2";

/// Whether the PHP resolvers read the file at `path`: PHP source and the XenForo
/// metadata selected by [`xenforo`]'s queries, whose `LIKE` ignores ASCII case.
pub(super) fn is_php_input(path: &str) -> bool {
    tp_extract::source_language(path) == tp_extract::SourceLanguage::Php
        || xenforo::is_metadata_path(path)
}

pub(super) fn resolve(conn: &mut Connection) -> Result<()> {
    let classes = php_names::class_index(conn)?;
    php_names::resolve(conn, &classes)?;

    let aliases = xenforo::load_alias_source(conn)?;
    let mut hierarchy = php_parents::build_index(conn, |name| {
        xenforo::canonicalize_class_name(name, &aliases)
    })?;
    let mut budget = DerivedBudget::new();
    php_parents::project(conn, &hierarchy, &mut budget)?;
    xenforo::resolve(conn, &classes, &mut hierarchy, &aliases, &mut budget)?;
    parent_projection::resolve_parent_calls(conn, &hierarchy, &mut budget)?;
    conn.execute(
        "DELETE FROM relationships WHERE kind=?1",
        [tp_extract::php_markers::MARKER_KIND],
    )?;
    Ok(())
}
