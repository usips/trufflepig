//! Stages an observed tree into a disposable database: every file's facts,
//! plus bytes, extraction cache rows, and lexical regions for each file whose
//! published revision does not stand
//! ([staged build](../../docs/index-storage-contract.md#staged-build)).
mod extraction_reuse;
mod fact_rows;
mod file_stat;
mod resolver_sources;
mod scan_tally;
mod tree_observation;
mod update_scope;

pub(crate) use extraction_reuse::extraction_cache_version;
pub(super) use extraction_reuse::{MAX_FACTS, grammar, limit_facts};
pub(super) use fact_rows::write_candidates;
#[cfg(test)]
pub(super) use fact_rows::{ResolverInput, TEST_UNSTAGED_INPUT};
use fact_rows::{insert_facts, insert_module_definition};
#[cfg(test)]
pub(super) use file_stat::TEST_PASS_START_SKEW_NS;
pub(super) use tree_observation::{StatRefresh, TreeObservation};
pub(super) use update_scope::PublishedState;
#[cfg(test)]
pub(super) use update_scope::{ScopeRule, TEST_DISABLED_RULE};

use super::contents::{insert_content, read_content};

use super::{Coverage, index_checkpoint::IndexCheckpoint, index_deadline, regions};
use crate::index_error::{IndexContext, Result};
use extraction_reuse::{
    FactsOrigin, cached_extraction, insert_extraction_cache, published_extraction,
};
use file_stat::FileStat;
use resolver_sources::copy_resolver_sources;
use rusqlite::{Connection, Transaction, params};
use scan_tally::ScanTally;
use std::path::Path;
use tp_extract::Extraction;
use tp_runtime::query_deadline::QueryDeadline;
use tree_observation::{FileSource, ObservedFile};
use update_scope::{UpdateScope, is_module};

pub(crate) const MAX_SOURCE_BYTES: u64 = 2 * 1024 * 1024;

#[cfg(test)]
thread_local! {
    /// Test counter: source files read from disk by this thread.
    pub(super) static TEST_SOURCE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Test counter: files whose facts this thread staged.
    pub(super) static TEST_SCOPED_FILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The tree a pass stages, and what it knows of the publication it updates.
pub(super) struct StageInputs<'a> {
    pub(super) root: &'a Path,
    pub(super) regions_current: bool,
    pub(super) published: PublishedState,
}

/// Stages `observation` into `conn`; `previous` is the live index. Every file
/// gets its row and module definition, those in scope also their facts. Returns the
/// coverage, scan fingerprint, and stats to record if the pass publishes nothing.
pub(super) fn stage(
    conn: &mut Connection,
    previous: &Connection,
    observation: TreeObservation,
    inputs: &StageInputs<'_>,
    deadline: Option<&QueryDeadline>,
    mut checkpoint: Option<&mut IndexCheckpoint>,
) -> Result<(Coverage, String, StatRefresh)> {
    check_deadline(deadline)?;
    let mut refresh = StatRefresh::default();
    let cache_version = extraction_cache_version();
    let mut tally = ScanTally::new();
    let scope = UpdateScope::plan(previous, &observation, inputs.published)?;
    let transaction = conn.transaction()?;
    for mut file in observation.files {
        check_deadline(deadline)?;
        if !scope.contains(&file) {
            stage_standing(&transaction, &file, &mut tally)?;
            refresh.note(&file);
            if let Some(checkpoint) = checkpoint.as_deref_mut()
                && file.revision.is_some()
            {
                checkpoint.publication_reused_file()?;
            }
            continue;
        }
        #[cfg(test)]
        TEST_SCOPED_FILES.set(TEST_SCOPED_FILES.get() + 1);
        if matches!(file.source, FileSource::Pending) {
            file.read_pending(inputs.root);
        }
        check_deadline(deadline)?;
        let extraction =
            file_extraction(&file, previous, cache_version, checkpoint.as_deref_mut())?;
        check_deadline(deadline)?;
        let stable = inputs.regions_current
            && !file.damaged
            && extraction.stands_in_live_index()
            && file.published.as_ref().is_some_and(|published| {
                published.revision == file.revision && published.status != "cancelled"
            });
        let (language, status) = extraction.language_and_status(&file);
        refresh.note(&file);
        tally.file(
            &file.path,
            file.read_status,
            file.length,
            file.revision.as_deref(),
            status,
            file.revision.is_some(),
        );
        let file_id = insert_file(&transaction, &file, language, status)?;
        if !stable {
            transaction
                .prepare_cached("INSERT INTO restaged(file_id) VALUES(?1)")?
                .execute([file_id])?;
        }
        let (Some(revision), Some(extraction)) = (file.revision.as_deref(), extraction.facts)
        else {
            continue;
        };
        let loaded;
        let source = match &file.source {
            FileSource::Read(source) => Some(source.as_slice()),
            _ if stable => None,
            _ => {
                loaded = published_source(previous, revision)?;
                Some(loaded.as_slice())
            }
        };
        if let (false, Some(source)) = (stable, source) {
            insert_extraction_cache(
                &transaction,
                revision,
                &file.path,
                cache_version,
                &extraction,
            )?;
            insert_content(&transaction, revision, source)?;
        }
        insert_facts(&transaction, file_id, &extraction)?;
        if extraction.language != "text" {
            insert_module_definition(&transaction, file_id, &file.path, file.length as usize)?;
        }
        if let (false, Some(source)) = (stable, source) {
            regions::insert(
                &transaction,
                file_id,
                &file.path,
                source,
                &extraction.definitions,
            )?;
        }
    }
    check_deadline(deadline)?;
    transaction.commit()?;
    copy_resolver_sources(conn, previous)?;
    if let Some(checkpoint) = checkpoint
        && observation.walk_failures == 0
    {
        checkpoint.pass_completed()?;
    }
    let (coverage, fingerprint) = tally.finish(observation.walk_failures);
    Ok((coverage, fingerprint, refresh))
}

fn check_deadline(deadline: Option<&QueryDeadline>) -> Result<()> {
    deadline.map_or(Ok(()), index_deadline::check)
}

/// Stages a file whose published rows stay: resolvers see that it exists and
/// may name its module, and publication leaves its rows alone.
fn stage_standing(
    transaction: &Transaction<'_>,
    file: &ObservedFile,
    tally: &mut ScanTally,
) -> Result<()> {
    let published = file
        .published
        .as_ref()
        .context("a standing file has no published row")?;
    tally.file(
        &file.path,
        file.read_status,
        file.length,
        file.revision.as_deref(),
        &published.status,
        file.revision.is_some(),
    );
    let language = tp_extract::language(&file.path);
    let file_id = insert_file(transaction, file, language, &published.status)?;
    transaction
        .prepare_cached("INSERT INTO standing(file_id) VALUES(?1)")?
        .execute([file_id])?;
    if file.revision.is_some() && is_module(&file.path) {
        insert_module_definition(transaction, file_id, &file.path, file.length as usize)?;
    }
    Ok(())
}

/// A file's facts and their origin; both are absent for a file without a revision.
struct FileExtraction {
    facts: Option<Extraction>,
    origin: Option<FactsOrigin>,
}

impl FileExtraction {
    /// Whether the live rows were derived from these facts. Facts of a retained
    /// checkpoint were extracted because the live index lacked them.
    fn stands_in_live_index(&self) -> bool {
        self.origin
            .is_none_or(|origin| origin == FactsOrigin::LiveIndex)
    }

    fn language_and_status(&self, file: &ObservedFile) -> (&'static str, &'static str) {
        self.facts.as_ref().map_or_else(
            || (tp_extract::language(&file.path), file.read_status),
            |facts| (facts.language.as_str(), facts.status.as_str()),
        )
    }
}

fn file_extraction(
    file: &ObservedFile,
    previous: &Connection,
    cache_version: i64,
    checkpoint: Option<&mut IndexCheckpoint>,
) -> Result<FileExtraction> {
    let mut checkpoint = checkpoint;
    let Some(revision) = file.revision.as_deref() else {
        return Ok(FileExtraction {
            facts: None,
            origin: None,
        });
    };
    if let Some(checkpoint) = checkpoint.as_deref_mut()
        && let Some(facts) = checkpoint.extraction(
            &file.path,
            Some(revision),
            file.read_status,
            file.length,
            cache_version,
        )?
    {
        checkpoint.reused_file(&file.path)?;
        return Ok(FileExtraction {
            facts: Some(facts),
            origin: Some(FactsOrigin::Checkpoint),
        });
    }
    let (facts, origin) = match &file.source {
        FileSource::Read(source) => {
            cached_extraction(previous, &file.path, revision, source, cache_version)?
        }
        _ => match published_extraction(previous, &file.path, revision, cache_version)? {
            Some(facts) => (facts, FactsOrigin::LiveIndex),
            None => {
                let source = published_source(previous, revision)?;
                cached_extraction(previous, &file.path, revision, &source, cache_version)?
            }
        },
    };
    if let Some(checkpoint) = checkpoint {
        if origin == FactsOrigin::LiveIndex {
            checkpoint.publication_reused_file()?;
        } else if facts.status != "cancelled" && checkpoint.retains_new_extractions() {
            checkpoint.completed_file(
                &file.path,
                Some(revision),
                file.read_status,
                file.length,
                cache_version,
                &facts,
            )?;
        }
    }
    Ok(FileExtraction {
        facts: Some(facts),
        origin: Some(origin),
    })
}

fn insert_file(
    tx: &Transaction<'_>,
    file: &ObservedFile,
    language: &str,
    status: &str,
) -> Result<i64> {
    let [size, mtime, ctime, inode, device] = FileStat::columns(file.stat.as_ref());
    tx.prepare_cached(
        "INSERT INTO files(path,revision,language,status,bytes,stat_size,stat_mtime_ns,stat_ctime_ns,stat_inode,stat_device)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
    )?
    .execute(params![
        file.path,
        file.revision,
        language,
        status,
        file.length as i64,
        size,
        mtime,
        ctime,
        inode,
        device
    ])?;
    Ok(tx.last_insert_rowid())
}

/// The published bytes of `revision`; observation reuses a revision only while they exist.
fn published_source(previous: &Connection, revision: &str) -> Result<Vec<u8>> {
    read_content(previous, revision)?
        .with_context(|| format!("published contents missing for revision {revision}"))
}

pub(crate) fn resolved_fingerprint(scan_fingerprint: &str, resolver_revision: &str) -> String {
    let mut fingerprint = blake3::Hasher::new();
    fingerprint.update(b"trufflepig-resolved-index-v1");
    fingerprint.update(scan_fingerprint.as_bytes());
    fingerprint.update(resolver_revision.as_bytes());
    fingerprint.finalize().to_hex().to_string()
}

fn read_source(
    root: &Path,
    relative: &Path,
    metadata: &std::fs::Metadata,
) -> (Option<Vec<u8>>, &'static str, u64) {
    let length = metadata.len();
    if length > MAX_SOURCE_BYTES {
        return (None, "resource_excluded", length);
    }
    #[cfg(test)]
    TEST_SOURCE_READS.set(TEST_SOURCE_READS.get() + 1);
    let source = match crate::source::read_contained(root, relative, MAX_SOURCE_BYTES as usize) {
        Ok(source) => source,
        Err(error) => {
            return (
                None,
                if tp_kernel::coded_error::ErrorCode::SourceExcluded.matches(&error) {
                    "resource_excluded"
                } else {
                    "read_error"
                },
                length,
            );
        }
    };
    if source.contains(&0) {
        return (None, "binary_excluded", source.len() as u64);
    }
    let length = source.len() as u64;
    (Some(source), "read", length)
}
