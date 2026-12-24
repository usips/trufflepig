//! Brings the source bytes that resolvers read into a staged build.
use crate::index_error::{IndexContext, Result};
use crate::store::module_config::{is_module_config, rojo_project};
use crate::store::php_resolver::is_php_input;
use rusqlite::Connection;
use std::path::Path;
use tp_kernel::path_codec::encode_path;

/// Copies the published bytes that resolvers read and this pass did not stage:
/// module configuration, and PHP input whose facts are staged.
pub(super) fn copy_resolver_sources(conn: &Connection, live_index: &Path) -> Result<()> {
    let live_index = live_index.to_str().context("non-UTF8 cache directory")?;
    conn.execute("ATTACH DATABASE ?1 AS live_index", [live_index])?;
    let copied = copy_attached_sources(conn);
    let detached = conn.execute_batch("DETACH DATABASE live_index");
    copied?;
    Ok(detached?)
}

fn copy_attached_sources(conn: &Connection) -> Result<()> {
    let mut wanted = Vec::new();
    {
        let mut statement = conn.prepare(
            "SELECT path,revision,id IN (SELECT file_id FROM main.standing) FROM main.files
             WHERE revision IS NOT NULL",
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
    let mut copy = conn.prepare(
        "INSERT OR IGNORE INTO main.contents(revision,length,last_line,bytes)
         SELECT revision,length,last_line,bytes FROM live_index.contents WHERE revision=?1",
    )?;
    for revision in &wanted {
        copy.execute([revision])?;
    }
    // The project file's name is itself configuration, copied above.
    if let Some(project) = rojo_project(conn)? {
        conn.execute(
            "INSERT OR IGNORE INTO main.contents(revision,length,last_line,bytes)
             SELECT c.revision,c.length,c.last_line,c.bytes FROM live_index.contents c
             JOIN main.files f ON f.revision=c.revision WHERE f.path=?1",
            [encode_path(&project)],
        )?;
    }
    Ok(())
}
