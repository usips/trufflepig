//! Removes caches that recorded diagnostics but neither an index nor a root. Nothing
//! names their root, so only disuse can retire them.
use super::{acquire_daemon_lock, idle};
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

/// Whether `cache` held only idle diagnostics and was removed.
#[expect(
    clippy::print_stderr,
    reason = "router diagnostics cleanup diagnostic on stderr"
)]
pub(super) fn remove_unmarked_diagnostics(cache: &Path, now: SystemTime) -> bool {
    let removable = || holds_only_diagnostics(cache) && idle(cache, now);
    if !removable() {
        return false;
    }
    let Some(_lock) = acquire_daemon_lock(cache, Duration::ZERO) else {
        return false;
    };
    if !removable() || fs::remove_dir_all(cache).is_err() {
        return false;
    }
    eprintln!(
        "trufflepig: removed idle diagnostics without a root in {}",
        cache.display()
    );
    true
}

/// A root cache (named by its root's hash) with a `diagnostics` directory and at
/// most a daemon lease beside it. Any other entry keeps it.
fn holds_only_diagnostics(cache: &Path) -> bool {
    let hashed = cache
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit()));
    if !hashed || !cache.join("diagnostics").is_dir() {
        return false;
    }
    fs::read_dir(cache).is_ok_and(|mut entries| {
        entries.all(|entry| {
            entry.is_ok_and(|entry| {
                let name = entry.file_name();
                name == "diagnostics" || name == "daemon.lock"
            })
        })
    })
}

#[cfg(test)]
mod tests;
