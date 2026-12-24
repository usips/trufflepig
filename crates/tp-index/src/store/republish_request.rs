//! Requests from readers to the next pass, kept as files in the index cache. A
//! reader that finds the index missing or behind the working tree asks the
//! serving daemon to reconcile without pacing and ahead of daemons nobody waits
//! for. One that meets damaged rows also records their revision, which stays
//! recorded until a pass has published them again.
use super::live_index::INDEX_NAME;
use rusqlite::Connection;
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::Write as _,
    path::Path,
};

const REPUBLISH_MARKER: &str = "republish-requested";
const DAMAGED_REVISIONS: &str = "damaged-revisions";
/// Damage past this many bytes of revisions waits for repairs to make room.
const MAX_DAMAGED_BYTES: usize = 64 * 1024;

/// Asks the daemon serving `cache` for a prompt reconcile. Best effort: in a
/// read-only cache the reader only waits for the paced one.
pub fn request_republish(cache: &Path) {
    let _ = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.join(REPUBLISH_MARKER));
}

/// Consumes a pending request; a later one asks for another reconcile.
pub fn take_republish_request(cache: &Path) -> bool {
    fs::remove_file(cache.join(REPUBLISH_MARKER)).is_ok()
}

/// Asks the next pass over the index `conn` has open to restage `revision`,
/// whose stored facts or contents failed their checks. Damage already recorded
/// asks for nothing more, so a repair that keeps failing stays paced.
pub(super) fn report_damage(conn: &Connection, revision: &str) {
    let Some(cache) = conn.path().map(Path::new).and_then(served_cache) else {
        return;
    };
    let recorded = recorded_damage(cache);
    if recorded.lines().any(|line| line == revision) || recorded.len() > MAX_DAMAGED_BYTES {
        return;
    }
    let opened = OpenOptions::new()
        .create(true)
        .append(true)
        .open(cache.join(DAMAGED_REVISIONS));
    let recorded = opened.and_then(|mut file| file.write_all(format!("{revision}\n").as_bytes()));
    if recorded.is_ok() {
        request_republish(cache);
    }
}

/// The cache of a live index; a staged build has the same file name in a
/// directory of its own, and an in-memory view has no path.
fn served_cache(database: &Path) -> Option<&Path> {
    let cache = database.parent()?;
    let staged = cache.file_name()?.to_str()?.starts_with("stage-");
    (!staged && database.ends_with(INDEX_NAME)).then_some(cache)
}

/// The revisions whose rows the next pass must replace.
pub(super) fn damaged_revisions(cache: &Path) -> BTreeSet<String> {
    recorded_damage(cache).lines().map(str::to_owned).collect()
}

/// Forgets `repaired` after a pass has published. Damage recorded meanwhile stays.
pub(super) fn clear_repaired(cache: &Path, repaired: &BTreeSet<String>) {
    if repaired.is_empty() {
        return;
    }
    let left: String = recorded_damage(cache)
        .lines()
        .filter(|line| !repaired.contains(*line))
        .flat_map(|line| [line, "\n"])
        .collect();
    let file = cache.join(DAMAGED_REVISIONS);
    let _ = if left.is_empty() {
        fs::remove_file(file)
    } else {
        fs::write(file, left)
    };
}

fn recorded_damage(cache: &Path) -> String {
    fs::read_to_string(cache.join(DAMAGED_REVISIONS)).unwrap_or_default()
}
