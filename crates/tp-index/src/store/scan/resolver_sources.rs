//! Brings the source bytes that resolvers read into a staged build.
use crate::index_error::Result;
use crate::store::contents::{ContentReader, insert_content};
use crate::store::module_config::{is_module_config, rojo_project};
use crate::store::php_resolver::is_php_input;
use rusqlite::{Connection, OptionalExtension};
use tp_kernel::path_codec::encode_path;

/// Copies the published bytes that resolvers read and this pass did not stage:
/// module configuration, and PHP input whose facts are staged. Reading them
/// through their checks keeps damage out of the staged build.
pub(super) fn copy_resolver_sources(conn: &Connection, live: &Connection) -> Result<()> {
    let transaction = conn.unchecked_transaction()?;
    let mut wanted = Vec::new();
    {
        let mut statement = transaction.prepare(
            "SELECT path,revision,id IN (SELECT file_id FROM standing) FROM files
             WHERE revision IS NOT NULL AND revision NOT IN (SELECT revision FROM contents)",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let path = row.get_ref(0)?.as_str()?;
            let standing: bool = row.get(2)?;
            if is_module_config(path) || !standing && is_php_input(path) {
                wanted.push(row.get::<_, String>(1)?);
            }
        }
    }
    let mut published = ContentReader::new(live)?;
    for revision in &wanted {
        insert_content(&transaction, revision, published.read(revision)?)?;
    }
    // The project file's name is itself configuration, copied above.
    if let Some(project) = rojo_project(&transaction)? {
        let revision: Option<String> = transaction
            .query_row(
                "SELECT revision FROM files WHERE path=?1 AND revision IS NOT NULL
                   AND revision NOT IN (SELECT revision FROM contents)",
                [encode_path(&project)],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(revision) = revision {
            insert_content(&transaction, &revision, published.read(&revision)?)?;
        }
    }
    transaction.commit()?;
    Ok(())
}
