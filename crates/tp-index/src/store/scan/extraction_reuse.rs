//! Durable extraction facts keyed by revision, grammar, and
//! [`extraction_cache_version`] ([cache identity](../../../docs/index-storage-contract.md#extraction-cache-identity)).
use crate::index_error::Result;
use crate::store::facts::{decode_extraction, encode_extraction};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use tp_extract::{
    DefinitionKind, Extraction, ExtractionStatus, OccurrenceRole, Provenance, RelationshipKind,
    SourceLanguage,
};

/// A file with more facts than this keeps none and reports `fact_limit`.
pub(in crate::store) const MAX_FACTS: usize = 50_000;
pub(in crate::store) const EXTRACTION_CONTRACT_REVISION: u32 = 6;

/// Locked `tree-sitter*` package versions, extracted from `Cargo.lock` by `build.rs`.
const GRAMMAR_VERSIONS: &str = env!("TRUFFLEPIG_GRAMMAR_VERSIONS");

/// Keys durable extractions on the extraction contract, their encoding, and
/// grammar crate versions only, so unrelated dependency changes keep cached facts.
pub(crate) fn extraction_cache_version() -> i64 {
    let mut version = blake3::Hasher::new();
    version.update(b"trufflepig-extraction-cache-v2");
    version.update(&EXTRACTION_CONTRACT_REVISION.to_le_bytes());
    version.update(GRAMMAR_VERSIONS.as_bytes());
    version.update(&[crate::store::facts::FORMAT]);
    // Stored facts hold vocabulary positions, so any change to a list is another version.
    for word in fact_vocabulary() {
        version.update(word.as_bytes());
        version.update(b"\0");
    }
    let [b0, b1, b2, b3, b4, b5, b6, b7, ..] = *version.finalize().as_bytes();
    i64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7])
}

/// Every word whose list position the facts encoding stores.
fn fact_vocabulary() -> impl Iterator<Item = &'static str> {
    let languages = SourceLanguage::ALL.iter().map(|word| word.as_str());
    let statuses = ExtractionStatus::ALL.iter().map(|word| word.as_str());
    let definitions = DefinitionKind::ALL.iter().map(|word| word.as_str());
    let roles = OccurrenceRole::ALL.iter().map(|word| word.as_str());
    let relationships = RelationshipKind::ALL.iter().map(|word| word.as_str());
    let provenances = Provenance::STATIC.iter().map(Provenance::as_str);
    languages
        .chain(statuses)
        .chain(definitions)
        .chain(roles)
        .chain(relationships)
        .chain(provenances)
}

/// The cache grammar key: the path's final extension.
pub(in crate::store) fn grammar(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or("")
}

/// The previous publication's completed extraction for `revision`, if it holds
/// one. Facts that fail their checks are a miss, so the file is extracted again.
pub(in crate::store) fn published_extraction(
    previous: &Connection,
    path: &str,
    revision: &str,
    cache_version: i64,
) -> Result<Option<Extraction>> {
    let cached: Option<Vec<u8>> = previous
        .prepare_cached(
            "SELECT facts FROM extraction_cache WHERE revision=?1 AND grammar=?2 AND version=?3",
        )?
        .query_row(params![revision, grammar(path), cache_version], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(facts) = cached else {
        return Ok(None);
    };
    let Ok(mut extraction) = decode_extraction(&facts) else {
        return Ok(None);
    };
    if extraction.status == "cancelled" {
        return Ok(None);
    }
    limit_facts(&mut extraction);
    Ok(Some(extraction))
}

/// Where a file's facts came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FactsOrigin {
    /// The live index holds them at the current version.
    LiveIndex,
    /// An interrupted pass extracted them because the live index lacked them.
    Checkpoint,
    /// This pass extracted them.
    Extracted,
}

/// The extraction for `source`, from the live index when it holds one.
pub(in crate::store) fn cached_extraction(
    previous: &Connection,
    path: &str,
    revision: &str,
    source: &[u8],
    cache_version: i64,
) -> Result<(Extraction, FactsOrigin)> {
    if let Some(extraction) = published_extraction(previous, path, revision, cache_version)? {
        return Ok((extraction, FactsOrigin::LiveIndex));
    }
    let mut extraction = tp_extract::extract(path, source);
    limit_facts(&mut extraction);
    Ok((extraction, FactsOrigin::Extracted))
}

pub(in crate::store) fn limit_facts(extraction: &mut Extraction) {
    if extraction.definitions.len() + extraction.occurrences.len() + extraction.relationships.len()
        > MAX_FACTS
    {
        extraction.definitions.clear();
        extraction.occurrences.clear();
        extraction.relationships.clear();
        extraction.status = tp_extract::ExtractionStatus::FactLimit;
    }
}

pub(in crate::store) fn insert_extraction_cache(
    staged: &Transaction<'_>,
    revision: &str,
    path: &str,
    cache_version: i64,
    extraction: &Extraction,
) -> Result<()> {
    staged
        .prepare_cached(
            "INSERT OR IGNORE INTO extraction_cache(revision,grammar,version,facts) VALUES(?1,?2,?3,?4)",
        )?
        .execute(params![
            revision,
            grammar(path),
            cache_version,
            encode_extraction(extraction)
        ])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extraction_cache_version_keys_on_grammar_crates_only() {
        assert!(
            GRAMMAR_VERSIONS.contains("tree-sitter="),
            "{GRAMMAR_VERSIONS}"
        );
        assert!(
            GRAMMAR_VERSIONS.contains("tree-sitter-rust="),
            "{GRAMMAR_VERSIONS}"
        );
        assert!(
            GRAMMAR_VERSIONS
                .split(';')
                .all(|entry| entry.starts_with("tree-sitter")),
            "{GRAMMAR_VERSIONS}"
        );
    }
}
