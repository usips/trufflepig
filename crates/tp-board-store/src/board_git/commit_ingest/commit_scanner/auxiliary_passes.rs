//! Best-effort passes beside a listing: misplaced-trailer warnings and commit
//! statistics. Neither may fail a scan or use the time its final checks need.

use super::passes::{GREP_FORMAT, MISPLACED_PATTERN, log_args, parse_grep_log, parse_stats};
use super::{COMMIT_LIMIT, GitTips};
use crate::{board_store_error::BoardStoreError, commit_trailers::ParsedCommit};
use std::time::{Duration, Instant};
use tp_board_domain::board_protocol::RepoRegistration;
use tp_kernel::coded_error::ErrorChain;
use tp_runtime::git_runner::run_bounded;

const AUXILIARY_BUDGET: Duration = Duration::from_secs(1);
const FINAL_SCAN_RESERVE: Duration = Duration::from_millis(500);

#[cfg(test)]
thread_local! {
    static EXPIRE_AFTER_MAIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(in crate::board_git::commit_ingest) fn expire_next_auxiliary_budget() {
    EXPIRE_AFTER_MAIN.with(|expire| expire.set(true));
}

/// Time a statistics pass may take before the final checks.
pub(super) fn statistics_budget(deadline: Instant) -> Duration {
    deadline
        .saturating_duration_since(Instant::now())
        .saturating_sub(FINAL_SCAN_RESERVE)
        .min(AUXILIARY_BUDGET)
}

/// Best-effort body grep for trailers outside the final paragraph.
pub(super) fn warn_misplaced_trailers(
    registration: &RepoRegistration,
    tips: &GitTips,
    since: &str,
    deadline: Instant,
    warnings: &mut Vec<String>,
) {
    #[cfg(test)]
    let deadline = EXPIRE_AFTER_MAIN.with(|expire| {
        if expire.replace(false) {
            Instant::now()
        } else {
            deadline
        }
    });
    let cap = format!("--max-count={}", COMMIT_LIMIT + 1);
    let grep_budget = deadline
        .saturating_duration_since(Instant::now())
        .saturating_sub(AUXILIARY_BUDGET + FINAL_SCAN_RESERVE)
        .min(AUXILIARY_BUDGET);
    if grep_budget.is_zero() {
        warnings.push(
            "board_scan: trailer_check_skipped: misplaced-trailer scan budget exhausted".into(),
        );
        return;
    }
    match run_bounded(
        &registration.common_dir,
        &log_args(
            &tips.detached,
            since,
            &cap,
            GREP_FORMAT,
            &["-E", "-i", "--grep", MISPLACED_PATTERN],
        ),
        grep_budget,
    )
    .map_err(BoardStoreError::from)
    .and_then(|bytes| parse_grep_log(&bytes))
    {
        Ok(misplaced) => warnings.extend(
            misplaced
                .into_iter()
                .map(|oid| format!("board_scan: {oid}: misplaced_trailers")),
        ),
        Err(error) => warnings.push(format!(
            "board_scan: trailer_check_skipped: misplaced-trailer scan unavailable: {}",
            ErrorChain(&error)
        )),
    }
}

pub(super) fn attach_commit_stats(
    common_dir: &std::path::Path,
    args: &[&str],
    budget: Duration,
    records: &mut [ParsedCommit],
    warnings: &mut Vec<String>,
) {
    match run_bounded(common_dir, args, budget)
        .map_err(BoardStoreError::from)
        .and_then(|bytes| parse_stats(&bytes))
    {
        Ok(stats) => {
            for record in records {
                if let Some(&(files, insertions, deletions)) = stats.get(&record.commit.oid) {
                    record.commit.files = files;
                    record.commit.insertions = insertions;
                    record.commit.deletions = deletions;
                }
            }
        }
        Err(error) => warnings.push(format!(
            "board_scan: commit statistics unavailable: {}",
            ErrorChain(&error)
        )),
    }
}
