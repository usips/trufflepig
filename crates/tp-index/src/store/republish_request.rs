//! A marker in the index cache by which a reader that found the index missing or
//! behind the working tree asks the serving daemon to reconcile without pacing
//! and ahead of daemons nobody waits for.
use std::{fs, path::Path};

const REPUBLISH_MARKER: &str = "republish-requested";

/// Asks the daemon serving `cache` for a prompt reconcile. Best effort: in a
/// read-only cache the reader only waits for the paced one.
pub fn request_republish(cache: &Path) {
    let _ = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.join(REPUBLISH_MARKER));
}

/// Consumes a pending request; a later one asks for another reconcile.
pub fn take_republish_request(cache: &Path) -> bool {
    fs::remove_file(cache.join(REPUBLISH_MARKER)).is_ok()
}
