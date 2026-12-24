//! Pages through every commit that carries a plan trailer. A page holds no commit
//! bodies, so listing the whole window costs one short Git process per page.

use super::{
    GitTips, LogScan, attach_commit_stats, deduplicate, statistics_budget, warn_misplaced_trailers,
};
use crate::{
    board_store_error::Result,
    commit_trailers::{LOG_FORMAT, ParsedCommit, parse_log},
    repo_identity::remaining,
};
use std::time::Instant;
use tp_board_domain::board_protocol::RepoRegistration;
use tp_kernel::identity::GitOidHex;
use tp_runtime::git_runner::run_bounded;

/// Commits whose statistics one Git process reads.
const STATISTICS_CHUNK: usize = 10;
const PLAN_TRAILER_PATTERN: &str = "^Plan(-Task|-Worker)?[[:space:]]*:";

/// Lists plan commits since `since`, newest first, `page` at a time. Refs that move
/// between pages change the tip digest, which the caller compares afterwards.
pub(in crate::board_git::commit_ingest) fn list_plan_commits(
    registration: &RepoRegistration,
    tips: &GitTips,
    since: i64,
    page: usize,
    deadline: Instant,
) -> Result<LogScan> {
    if tips.is_empty {
        return Ok(LogScan::empty());
    }
    let since = format!("--since=@{since}");
    let cap = format!("--max-count={page}");
    let mut records: Vec<ParsedCommit> = Vec::new();
    let mut warnings = Vec::new();
    let mut listed = 0;
    loop {
        let skip = format!("--skip={listed}");
        let filter = ["-E", "-i", "--grep", PLAN_TRAILER_PATTERN, &skip];
        let bytes = run_bounded(
            &registration.common_dir,
            &super::log_args(&tips.detached, &since, &cap, LOG_FORMAT, &filter),
            remaining(deadline)?,
        )?;
        let parsed = parse_log(&bytes, &registration.repo_key)?;
        listed += parsed.record_count;
        records.extend(parsed.records);
        warnings.extend(parsed.warnings);
        if parsed.record_count < page {
            break;
        }
    }
    warn_misplaced_trailers(registration, tips, &since, deadline, &mut warnings);
    deduplicate(&mut warnings);
    Ok(LogScan {
        records,
        complete: true,
        warnings,
    })
}

/// Best-effort file and line counts for the commits about to be linked. They share
/// one budget in chunks, so a slow object read costs its chunk and the later ones only.
pub(in crate::board_git::commit_ingest) fn attach_statistics(
    registration: &RepoRegistration,
    records: &mut [ParsedCommit],
    deadline: Instant,
    warnings: &mut Vec<String>,
) {
    let ends = Instant::now() + statistics_budget(deadline);
    let known = warnings.len();
    for chunk in records.chunks_mut(STATISTICS_CHUNK) {
        let budget = ends.saturating_duration_since(Instant::now());
        if budget.is_zero() || warnings.len() > known {
            return;
        }
        let oids: Vec<GitOidHex> = chunk
            .iter()
            .map(|record| record.commit.oid.to_hex())
            .collect();
        let mut args = vec![
            "log",
            "--no-walk=unsorted",
            "--shortstat",
            "--no-decorate",
            "--no-color",
            "--no-notes",
            "--no-renames",
            super::STATS_FORMAT,
        ];
        args.extend(oids.iter().map(GitOidHex::as_str));
        args.push("--");
        attach_commit_stats(&registration.common_dir, &args, budget, chunk, warnings);
    }
}
