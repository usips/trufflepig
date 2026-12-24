//! Publishes source bytes and extraction facts, which are keyed by content and
//! shared by the files that have it.
use super::publication_diff::PublicationDiff;
use crate::index_error::Result;
use crate::store::scan::{extraction_cache_version, grammar};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};

/// Adds the bytes of restaged revisions, replacing a damaged copy of them.
pub(super) fn add_contents(tx: &Connection, diff: &PublicationDiff) -> Result<()> {
    let restaged = diff.files.iter().filter(|file| file.restaged);
    for revision in restaged.filter_map(|file| file.revision.as_deref()) {
        tx.prepare_cached(
            "INSERT INTO main.contents(revision,length,last_line,bytes)
             SELECT revision,length,last_line,bytes FROM staged.contents WHERE revision=?1
             ON CONFLICT(revision) DO UPDATE SET length=excluded.length,
               last_line=excluded.last_line,bytes=excluded.bytes WHERE bytes IS NOT excluded.bytes",
        )?
        .execute([revision])?;
    }
    Ok(())
}

/// Drops the bytes of superseded revisions that no file references.
pub(super) fn drop_stale_contents(tx: &Connection, diff: &PublicationDiff) -> Result<()> {
    let current: HashSet<&str> = diff
        .files
        .iter()
        .filter_map(|file| file.revision.as_deref())
        .collect();
    let superseded = diff
        .superseded()
        .filter_map(|live| live.revision.as_deref())
        .filter(|revision| !current.contains(revision));
    for revision in superseded {
        tx.prepare_cached("DELETE FROM main.contents WHERE revision=?1")?
            .execute([revision])?;
    }
    Ok(())
}

/// Stored facts by row id that this publication overwrites.
pub(super) type ReplacedFacts = HashMap<i64, Vec<u8>>;

/// Rows whose key is staged with other facts: a cancelled extraction that has
/// now finished, or damaged facts extracted again.
pub(super) fn facts_to_replace(tx: &Connection) -> Result<ReplacedFacts> {
    let mut statement = tx.prepare(
        "SELECT live.id,live.facts FROM staged.extraction_cache new JOIN main.extraction_cache live
           ON live.revision=new.revision AND live.grammar=new.grammar AND live.version=new.version
         WHERE live.facts IS NOT new.facts",
    )?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Adds staged facts; a row keeps its id when its facts change.
pub(super) fn add_extraction_cache(tx: &Connection) -> Result<()> {
    tx.execute_batch(
        "INSERT INTO main.extraction_cache(revision,grammar,version,facts)
         SELECT revision,grammar,version,facts FROM staged.extraction_cache WHERE true
         ON CONFLICT(revision,grammar,version) DO UPDATE SET facts=excluded.facts
           WHERE facts IS NOT excluded.facts;",
    )?;
    Ok(())
}

/// Drops the facts of superseded files that no other file shares. A pass that
/// staged every file also drops rows of other versions and seeded leftovers.
pub(super) fn drop_stale_extraction_cache(tx: &Connection, diff: &PublicationDiff) -> Result<()> {
    let version = extraction_cache_version();
    let needed: HashSet<(&str, &str)> = diff
        .files
        .iter()
        .filter_map(|file| Some((file.revision.as_deref()?, grammar(&file.path))))
        .collect();
    let mut stale = Vec::new();
    if diff.files.iter().any(|file| file.standing) {
        let mut key =
            tx.prepare("SELECT revision,grammar FROM main.extraction_cache WHERE id=?1")?;
        for id in diff.superseded().filter_map(|live| live.facts_id) {
            let mut rows = key.query([id])?;
            if let Some(row) = rows.next()?
                && !needed.contains(&(row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?))
            {
                stale.push(id);
            }
        }
        return delete_facts(tx, &stale);
    }
    let mut statement =
        tx.prepare("SELECT id,revision,grammar,version FROM main.extraction_cache")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let key = (row.get_ref(1)?.as_str()?, row.get_ref(2)?.as_str()?);
        if row.get::<_, i64>(3)? != version || !needed.contains(&key) {
            stale.push(row.get::<_, i64>(0)?);
        }
    }
    delete_facts(tx, &stale)
}

fn delete_facts(tx: &Connection, stale: &[i64]) -> Result<()> {
    for id in stale {
        tx.prepare_cached("DELETE FROM main.extraction_cache WHERE id=?1")?
            .execute([id])?;
    }
    Ok(())
}
