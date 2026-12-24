//! Inserts one file's extracted facts into a staged build as plain rows: every
//! definition, and only the occurrences and relationships a resolver reads.
//! The rest stays in the file's facts blob.
use crate::index_error::Result;
use crate::store::definition_id::{MODULE_ORDINAL, definition_id};
use crate::store::facts::MAX_CANDIDATES;
use rusqlite::{Transaction, params};
use tp_extract::{Extraction, Occurrence, RelationshipKind, SourceLanguage};

/// Whether a resolver may read or rewrite this occurrence: the module resolver
/// takes path roles, and the PHP resolvers take whole PHP files.
fn is_resolver_input(language: SourceLanguage, occurrence: &Occurrence) -> bool {
    language == SourceLanguage::Php || occurrence.role.is_module_path()
}

/// Inserts one file's extracted facts with statements compiled once per connection.
pub(in crate::store) fn insert_facts(
    tx: &Transaction<'_>,
    file_id: i64,
    extraction: &Extraction,
) -> Result<()> {
    let mut definitions = tx.prepare_cached(
        "INSERT INTO definitions(id,file_id,name,kind,start,end,container) VALUES(?1,?2,?3,?4,?5,?6,?7)",
    )?;
    for (ordinal, definition) in (0..).zip(&extraction.definitions) {
        definitions.execute(params![
            definition_id(file_id, ordinal),
            file_id,
            definition.name.as_ref(),
            definition.kind.as_str(),
            i64::from(definition.start),
            i64::from(definition.end),
            definition.container.as_deref()
        ])?;
    }
    let mut occurrences = tx.prepare_cached(
        "INSERT INTO occurrences(file_id,ordinal,name,start,end,role,target,candidates,provenance) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
    )?;
    let mut candidates = String::new();
    let count = extraction.definitions.len();
    let known = |index: u32| ((index as usize) < count).then(|| definition_id(file_id, index));
    for (ordinal, occurrence) in (0_u32..).zip(&extraction.occurrences) {
        if !is_resolver_input(extraction.language, occurrence) {
            continue;
        }
        let ids = occurrence.candidates.iter().copied().filter_map(known);
        write_candidates(ids.take(MAX_CANDIDATES), &mut candidates);
        occurrences.execute(params![
            file_id,
            ordinal,
            occurrence.name.as_ref(),
            i64::from(occurrence.start),
            i64::from(occurrence.end),
            occurrence.role.as_str(),
            occurrence.target.and_then(|index| known(index.as_u32())),
            candidates,
            occurrence.provenance.as_str()
        ])?;
    }
    let mut relationships = tx.prepare_cached(
        "INSERT INTO relationships(source,target,kind,file_id,start,end,provenance) VALUES(?1,?2,?3,?4,?5,?6,?7)",
    )?;
    for relationship in &extraction.relationships {
        if relationship.kind == RelationshipKind::Calls {
            continue;
        }
        let Some(source) = known(relationship.source) else {
            continue;
        };
        let target = relationship.target.and_then(|index| known(index.as_u32()));
        relationships.execute(params![
            source,
            target,
            relationship.kind.as_str(),
            file_id,
            i64::from(relationship.evidence_start),
            i64::from(relationship.evidence_end),
            relationship.provenance.as_str()
        ])?;
    }
    Ok(())
}

/// The file-level `module` definition that spans a non-text source.
pub(in crate::store) fn insert_module_definition(
    tx: &Transaction<'_>,
    file_id: i64,
    path: &str,
    length: usize,
) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO definitions(id,file_id,name,kind,start,end,container) VALUES(?1,?2,?3,'module',0,?4,NULL)",
    )?
    .execute(params![
        definition_id(file_id, MODULE_ORDINAL),
        file_id,
        path,
        length as i64
    ])?;
    Ok(())
}

/// Writes candidate ids as a JSON array into `buffer`; an empty set is `[]`.
pub(in crate::store) fn write_candidates(ids: impl Iterator<Item = i64>, buffer: &mut String) {
    use std::fmt::Write;
    buffer.clear();
    buffer.push('[');
    for (position, id) in ids.enumerate() {
        if position > 0 {
            buffer.push(',');
        }
        let _ = write!(buffer, "{id}");
    }
    buffer.push(']');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_are_a_json_array_in_order() {
        let mut buffer = String::from("stale");
        write_candidates([].into_iter(), &mut buffer);
        assert_eq!(buffer, "[]");
        write_candidates([20, 10].into_iter(), &mut buffer);
        assert_eq!(buffer, "[20,10]");
    }
}
