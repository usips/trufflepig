//! Applies a [`PublicationDiff`] inside the publication transaction, writing
//! only rows that differ. An empty live index takes the same path.
use super::publication_diff::{PublicationDiff, StagedFile};
use super::resolver_rows;
use super::stored_blobs::{
    ReplacedFacts, add_contents, add_extraction_cache, drop_stale_contents,
    drop_stale_extraction_cache, facts_to_replace,
};
use crate::index_error::Result;
use crate::store::definition_id::file_definitions;
use crate::store::facts::{FactsError, FactsView};
use crate::store::interning::intern_name;
use crate::store::live_facts::{
    DefinitionRow, occurrence_names, write_definitions, write_name_files,
};
use crate::store::scan::{extraction_cache_version, grammar};
use rusqlite::{Connection, OptionalExtension, params};

/// Lexical documents deleted and inserted by one publication.
pub(super) struct DocumentChurn {
    pub(super) changed: usize,
}

pub(super) fn apply(tx: &Connection, diff: &PublicationDiff) -> Result<DocumentChurn> {
    // Postings are found through the old facts, so keep those about to change.
    let replaced = facts_to_replace(tx)?;
    let mut changed_documents = 0;
    for file in &diff.removed {
        changed_documents += delete_regions(tx, file.id)?;
        delete_file(tx, file.id, file.facts_id, &replaced)?;
    }
    write_files(tx, diff)?;
    add_contents(tx, diff)?;
    add_extraction_cache(tx)?;
    write_names(tx, diff, &replaced)?;
    for file in &diff.files {
        if !file.facts_stand() || file.takes_synthetic_definitions() {
            write_definitions(tx, file.live_id, &staged_definitions(tx, file.id)?)?;
        }
    }
    resolver_rows::write(tx, diff)?;
    for file in diff.files.iter().filter(|file| file.restaged) {
        if let Some(live) = &file.previous {
            changed_documents += delete_regions(tx, live.id)?;
        }
        changed_documents += write_regions(tx, file)?;
    }
    drop_stale_contents(tx, diff)?;
    drop_stale_extraction_cache(tx, diff)?;
    Ok(DocumentChurn {
        changed: changed_documents,
    })
}

fn delete_regions(tx: &Connection, file_id: i64) -> Result<usize> {
    let documents = tx
        .prepare_cached("DELETE FROM main.documents WHERE rowid IN (SELECT id FROM main.regions WHERE file_id=?1)")?
        .execute([file_id])?;
    tx.prepare_cached("DELETE FROM main.regions WHERE file_id=?1")?
        .execute([file_id])?;
    Ok(documents)
}

fn delete_file(
    tx: &Connection,
    file_id: i64,
    facts_id: Option<i64>,
    replaced: &ReplacedFacts,
) -> Result<()> {
    let old = old_facts(tx, facts_id, replaced)?;
    move_names(tx, file_id, &old, &[])?;
    let range = file_definitions(file_id);
    tx.prepare_cached("DELETE FROM main.definition_rows WHERE id BETWEEN ?1 AND ?2")?
        .execute([range.start(), range.end()])?;
    resolver_rows::delete(tx, file_id)?;
    tx.prepare_cached("DELETE FROM main.files WHERE id=?1")?
        .execute([file_id])?;
    Ok(())
}

fn write_files(tx: &Connection, diff: &PublicationDiff) -> Result<()> {
    for file in diff.files.iter().filter(|file| !file.row_unchanged()) {
        let [size, mtime, ctime, inode, device] = file.stat;
        tx.prepare_cached(
            "INSERT INTO main.files(id,path,revision,language,status,bytes,stat_size,stat_mtime_ns,stat_ctime_ns,stat_inode,stat_device)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,language=excluded.language,
               status=excluded.status,bytes=excluded.bytes,stat_size=excluded.stat_size,
               stat_mtime_ns=excluded.stat_mtime_ns,stat_ctime_ns=excluded.stat_ctime_ns,
               stat_inode=excluded.stat_inode,stat_device=excluded.stat_device",
        )?
        .execute(params![
            file.live_id,
            file.path,
            file.revision,
            file.language,
            file.status,
            file.bytes,
            size,
            mtime,
            ctime,
            inode,
            device
        ])?;
    }
    Ok(())
}

/// Points each changed file at its facts and moves its name postings.
fn write_names(tx: &Connection, diff: &PublicationDiff, replaced: &ReplacedFacts) -> Result<()> {
    let version = extraction_cache_version();
    let first_load = diff.is_first_load();
    let mut postings = Vec::new();
    for file in diff.files.iter().filter(|file| !file.facts_stand()) {
        let facts_id: Option<i64> = match &file.revision {
            Some(revision) => tx
                .prepare_cached("SELECT id FROM main.extraction_cache WHERE revision=?1 AND grammar=?2 AND version=?3")?
                .query_row(params![revision, grammar(&file.path), version], |row| row.get(0))
                .optional()?,
            None => None,
        };
        let facts = stored_facts(tx, facts_id)?;
        let module_references = match &facts {
            Some(facts) => FactsView::parse(facts)?.has_module_references(),
            None => false,
        };
        tx.prepare_cached("UPDATE main.files SET facts_id=?2,module_references=?3 WHERE id=?1")?
            .execute(params![file.live_id, facts_id, module_references])?;
        let new = match &facts {
            Some(facts) => names_in(facts)?,
            None => Vec::new(),
        };
        if first_load {
            postings.reserve(new.len());
            for name in new {
                postings.push((intern_name(tx, name)?, file.live_id));
            }
        } else {
            let previous = file.previous.as_ref().and_then(|live| live.facts_id);
            let old = old_facts(tx, previous, replaced)?;
            move_names(tx, file.live_id, &old, &new)?;
        }
    }
    // Sorted inserts fill the table's pages; random ones would leave a third empty.
    postings.sort_unstable();
    let mut insert =
        tx.prepare_cached("INSERT OR IGNORE INTO main.name_files(name_id,file_id) VALUES(?1,?2)")?;
    for (name, file) in postings {
        insert.execute([name, file])?;
    }
    Ok(())
}

/// What a file's postings were built from.
enum OldFacts {
    /// The file had no facts, so it has no postings.
    Absent,
    Stored(Vec<u8>),
    /// The row is gone, so nothing says which postings to drop.
    Lost,
}

fn old_facts(tx: &Connection, id: Option<i64>, replaced: &ReplacedFacts) -> Result<OldFacts> {
    let Some(id) = id else {
        return Ok(OldFacts::Absent);
    };
    if let Some(facts) = replaced.get(&id) {
        return Ok(OldFacts::Stored(facts.clone()));
    }
    Ok(stored_facts(tx, Some(id))?.map_or(OldFacts::Lost, OldFacts::Stored))
}

/// Replaces the postings of the `old` facts with those of the `new` facts.
/// Without readable old facts every posting of the file is dropped first.
fn move_names(tx: &Connection, file_id: i64, old: &OldFacts, new: &[&str]) -> Result<()> {
    let old = match old {
        OldFacts::Absent => Some(Vec::new()),
        OldFacts::Stored(facts) => names_in(facts).ok(),
        OldFacts::Lost => None,
    };
    let old = match old {
        Some(names) => names,
        None => {
            tx.prepare_cached("DELETE FROM main.name_files WHERE file_id=?1")?
                .execute([file_id])?;
            Vec::new()
        }
    };
    write_name_files(tx, file_id, &old, new)
}

fn names_in(facts: &[u8]) -> std::result::Result<Vec<&str>, FactsError> {
    occurrence_names(&FactsView::parse(facts)?)
}

fn stored_facts(tx: &Connection, id: Option<i64>) -> Result<Option<Vec<u8>>> {
    let Some(id) = id else {
        return Ok(None);
    };
    Ok(tx
        .prepare_cached("SELECT facts FROM main.extraction_cache WHERE id=?1")?
        .query_row([id], |row| row.get(0))
        .optional()?)
}

fn staged_definitions(tx: &Connection, file_id: i64) -> Result<Vec<DefinitionRow>> {
    let range = file_definitions(file_id);
    let mut statement = tx.prepare_cached(
        "SELECT id-?1,start,end,name,kind,container FROM staged.definitions WHERE id BETWEEN ?1 AND ?2 ORDER BY id",
    )?;
    let rows = statement.query_map([range.start(), range.end()], |row| {
        Ok(DefinitionRow {
            ordinal: row.get(0)?,
            start: row.get(1)?,
            end: row.get(2)?,
            name: row.get(3)?,
            kind: row.get(4)?,
            container: row.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Inserts a restaged file's regions and their documents under fresh region ids.
fn write_regions(tx: &Connection, file: &StagedFile) -> Result<usize> {
    let mut select = tx.prepare_cached(
        "SELECT r.start,r.end,r.name,r.kind,d.name,d.expanded,d.body,d.path,r.content_key
         FROM staged.regions r JOIN staged.documents d ON d.id=r.id WHERE r.file_id=?1 ORDER BY r.id",
    )?;
    let mut region = tx.prepare_cached(
        "INSERT INTO main.regions(file_id,start,end,name,kind,content_key) VALUES(?1,?2,?3,?4,?5,?6)",
    )?;
    let mut document = tx.prepare_cached(
        "INSERT INTO main.documents(rowid,name,expanded,body,path) VALUES(?1,?2,?3,?4,?5)",
    )?;
    let mut inserted = 0;
    let mut rows = select.query([file.id])?;
    while let Some(row) = rows.next()? {
        let id = region.insert(params![
            file.live_id,
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<Vec<u8>>>(8)?
        ])?;
        document.execute(params![
            id,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, String>(7)?
        ])?;
        inserted += 1;
    }
    Ok(inserted)
}
