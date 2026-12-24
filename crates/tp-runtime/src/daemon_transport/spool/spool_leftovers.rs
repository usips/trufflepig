//! Ages at which spool files count as abandoned.

use super::{HEARTBEAT, request_id};
use crate::daemon_transport::CLIENT_REPLY_WAIT;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

pub(super) const ORPHAN_AGE: Duration = Duration::from_secs(300);
pub(super) const QUARANTINE_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Removes what a starting server finds and no client can still wait for.
pub(super) fn remove_abandoned(path: &Path) {
    if transient_file(path) {
        remove_older_than(path, CLIENT_REPLY_WAIT);
    } else {
        remove_orphan(path);
    }
}

/// Keeps published feedback until import and quarantines for thirty days.
pub(super) fn remove_orphan(path: &Path) {
    if path.file_name().is_some_and(|name| name == HEARTBEAT)
        || path
            .extension()
            .is_some_and(|extension| extension == "feedback")
    {
        return;
    }
    let maximum_age = if path
        .extension()
        .is_some_and(|extension| extension == "quarantine")
    {
        QUARANTINE_AGE
    } else {
        ORPHAN_AGE
    };
    remove_older_than(path, maximum_age);
}

fn transient_file(path: &Path) -> bool {
    if ["request", "reply", "claimed"]
        .into_iter()
        .any(|extension| request_id(path, extension).is_some())
    {
        return true;
    }
    if path.extension().is_some_and(|extension| extension == "tmp") {
        return path.file_stem().is_some_and(|stem| {
            let original = Path::new(stem);
            ["request", "reply", "claimed"]
                .into_iter()
                .any(|extension| request_id(original, extension).is_some())
        });
    }
    false
}

fn remove_older_than(path: &Path, maximum_age: Duration) {
    let old = fs::symlink_metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age > maximum_age);
    if old {
        let _ = fs::remove_file(path);
    }
}
