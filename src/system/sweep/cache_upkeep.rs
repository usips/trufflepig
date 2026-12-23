//! Upkeep of kept caches.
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
