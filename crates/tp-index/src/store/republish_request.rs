//! A marker in the index cache by which a reader asks for the next pass: because
//! the index is missing or behind the working tree, or because stored rows of
//! some revisions are damaged. The serving daemon reconciles without pacing and
//! ahead of daemons nobody waits for; the pass restages the named revisions.
use super::live_index::INDEX_NAME;
use rusqlite::Connection;
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::Write as _,
    path::Path,
};

const REPUBLISH_MARKER: &str = "republish-requested";
/// Damaged revisions of a request the daemon took, until a pass repairs them.
const ACCEPTED_MARKER: &str = "republish-accepted";
/// Damage past this many bytes of revisions waits for the next reader.
const MAX_MARKER_BYTES: usize = 64 * 1024;

/// Asks the daemon serving `cache` for a prompt reconcile. Best effort: in a
/// read-only cache the reader only waits for the paced one.
pub fn request_republish(cache: &Path) {
    append(&cache.join(REPUBLISH_MARKER), "");
}

/// Asks the next pass over the index `conn` has open to restage `revision`,
/// whose stored facts or contents failed their checks.
pub(super) fn report_damage(conn: &Connection, revision: &str) {
    let Some(database) = conn.path().map(Path::new) else {
        return;
    };
    let cache = database.parent().filter(|cache| {
        // A staged build has the same file name in a directory of its own.
        let staged = cache
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("stage-"));
        !staged && database.ends_with(INDEX_NAME)
    });
    if let Some(cache) = cache {
        append(&cache.join(REPUBLISH_MARKER), revision);
    }
}

/// Consumes a pending request; a later one asks for another reconcile. Damage
/// it names stays recorded for the pass.
pub fn take_republish_request(cache: &Path) -> bool {
    let marker = cache.join(REPUBLISH_MARKER);
    let damaged = revisions(&marker);
    let taken = fs::remove_file(marker).is_ok();
    if taken {
        restore_damaged(cache, &damaged);
    }
    taken
}

/// The revisions reported as damaged, no longer recorded.
pub(super) fn take_damaged(cache: &Path) -> BTreeSet<String> {
    let mut damaged = BTreeSet::new();
    for name in [REPUBLISH_MARKER, ACCEPTED_MARKER] {
        let marker = cache.join(name);
        let named = revisions(&marker);
        if !named.is_empty() {
            let _ = fs::remove_file(marker);
            damaged.extend(named);
        }
    }
    damaged
}

/// Records damage again after a pass that did not publish.
pub(super) fn restore_damaged(cache: &Path, damaged: &BTreeSet<String>) {
    for revision in damaged {
        append(&cache.join(ACCEPTED_MARKER), revision);
    }
}

fn revisions(marker: &Path) -> BTreeSet<String> {
    let recorded = fs::read_to_string(marker).unwrap_or_default();
    recorded
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn append(marker: &Path, revision: &str) {
    let recorded = fs::read_to_string(marker).unwrap_or_default();
    if recorded.lines().any(|line| line == revision) || recorded.len() > MAX_MARKER_BYTES {
        return;
    }
    let opened = OpenOptions::new().create(true).append(true).open(marker);
    if let (Ok(mut marker), false) = (opened, revision.is_empty()) {
        let _ = marker.write_all(format!("{revision}\n").as_bytes());
    }
}
