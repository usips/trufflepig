//! Upkeep of kept caches: compressing logs and keeping vector stores.
#[cfg(feature = "semantic")]
use super::vanished_root;
#[cfg(feature = "semantic")]
use std::time::SystemTime;
use std::{fs, path::Path};

/// Covers root and workspace caches, whose daemons may have exited long ago.
#[expect(
    clippy::print_stderr,
    reason = "router diagnostics compression failure on stderr"
)]
pub(super) fn compress_diagnostics(base: &Path) -> usize {
    let caches = [base.to_owned(), base.join("workspaces")]
        .into_iter()
        .filter_map(|parent| fs::read_dir(parent).ok())
        .flat_map(|entries| entries.flatten());
    let mut compressed = 0;
    for cache in caches {
        let directory = cache.path().join("diagnostics");
        match crate::diagnostics::segments::compress_closed(&directory) {
            Ok(segments) => compressed += segments,
            Err(error) => eprintln!(
                "trufflepig: diagnostics compression failed in {}: {error:#}",
                directory.display()
            ),
        }
    }
    compressed
}

/// Runs last, so caches of deleted roots no longer keep vectors.
#[cfg(feature = "semantic")]
#[expect(
    clippy::print_stderr,
    reason = "router vector upkeep diagnostics on stderr"
)]
pub(super) fn maintain_vectors(
    base: &Path,
    home: Option<&Path>,
    now: SystemTime,
) -> tp_index::vector_upkeep::VectorUpkeep {
    let seconds = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |now| now.as_secs() as i64);
    let report = tp_index::vector_upkeep::maintain(base, seconds, |common| {
        vanished_root::repository_deleted(common, base, home)
    });
    for moved in &report.moved {
        eprintln!(
            "trufflepig: moved {} vectors out of {}",
            moved.added,
            moved.cache.display()
        );
    }
    for kept in &report.kept {
        eprintln!(
            "trufflepig: vectors of {} cannot be moved and stay: {}",
            kept.cache.display(),
            kept.reason
        );
    }
    for store in &report.collected {
        eprintln!(
            "trufflepig: removed {} of {} vectors in {}",
            store.outcome.removed,
            store.outcome.stored,
            store.store.display()
        );
    }
    report
}
