//! Removes history caches of repositories whose Git common directory was deleted.
use super::{modified_within, vanished_root};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// Sweeps `<base>/history`; caches written within `grace` or leased stay.
#[expect(
    clippy::print_stderr,
    reason = "router history cleanup diagnostics on stderr"
)]
pub(super) fn sweep_histories(
    base: &Path,
    home: Option<&Path>,
    now: SystemTime,
    grace: Duration,
) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let Ok(entries) = fs::read_dir(base.join("history")) else {
        return removed;
    };
    for cache in entries.flatten().map(|entry| entry.path()) {
        if fs::symlink_metadata(&cache).map_or(true, |cache| {
            !cache.is_dir() || modified_within(&cache, now, grace)
        }) {
            continue;
        }
        let deleted = |common: &Path| vanished_root::repository_deleted(common, base, home);
        match tp_history::history_retention::remove_deleted_repository(&cache, deleted) {
            Ok(Some(common_dir)) => {
                eprintln!(
                    "trufflepig: removed history cache {} for deleted repository {}",
                    cache.display(),
                    common_dir.display()
                );
                removed.push(cache);
            }
            Ok(None) => {}
            Err(error) => eprintln!(
                "trufflepig: history cleanup failed in {}: {error:#}",
                cache.display()
            ),
        }
    }
    removed
}

#[cfg(test)]
mod tests;
