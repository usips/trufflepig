//! Deadline-bound ref discovery and complete, bounded commit scans.
mod auxiliary_passes;
mod passes;
mod plan_commit_listing;
pub(super) use plan_commit_listing::{attach_statistics, list_plan_commits};

use super::COMMIT_LIMIT;
use crate::{
    board_store_error::{BoardStoreError, Result},
    commit_trailers::{LOG_FORMAT, ParsedCommit, parse_log},
    repo_identity::{detached_head, remaining},
};
#[cfg(test)]
pub(super) use auxiliary_passes::expire_next_auxiliary_budget;
use auxiliary_passes::{attach_commit_stats, statistics_budget, warn_misplaced_trailers};
use passes::{STATS_FORMAT, log_args, parse_stats};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};
use tp_board_domain::board_protocol::{LinkedCommit, RepoRegistration};
use tp_kernel::identity::{GitOid, GitOidHex};
use tp_runtime::git_runner::{run_bounded, run_bounded_strict};

const TIP_LIMIT: usize = 4096;

pub(super) struct GitTips {
    detached: Vec<GitOidHex>,
    pub(super) digest: [u8; 32],
    is_empty: bool,
}

/// Ref discovery stays strict: a ref warning can hide an entire branch tip. The
/// digest also covers a shallow boundary, which moves without moving any tip.
pub(super) fn collect_tips(registration: &RepoRegistration, deadline: Instant) -> Result<GitTips> {
    let common = &registration.common_dir;
    let refs = run_bounded_strict(
        common,
        &["for-each-ref", "--format=%(objectname)", "refs/heads"],
        remaining(deadline)?,
    )?;
    let mut all = BTreeSet::new();
    for oid in std::str::from_utf8(&refs)?.lines() {
        all.insert(GitOid::parse(oid)?);
    }
    if all.len() > TIP_LIMIT {
        return Err(coded!(BoardScan, "branch tips exceed resource limit").into());
    }
    let mut detached = BTreeSet::new();
    add_detached(common, &mut detached, deadline)?;
    let worktrees = match std::fs::read_dir(common.join("worktrees")) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(coded!(BoardScan, "enumerate linked worktrees")
                .caused_by(error)
                .into());
        }
    };
    let mut count = 0;
    for entry in worktrees.into_iter().flatten() {
        remaining(deadline)?;
        count += 1;
        if count > TIP_LIMIT {
            return Err(coded!(BoardScan, "linked worktrees exceed resource limit").into());
        }
        let entry = entry?;
        if !entry.file_type()?.is_dir() || !entry.path().join("HEAD").is_file() {
            continue;
        }
        add_detached(&entry.path(), &mut detached, deadline)?;
    }
    all.extend(detached.iter().cloned());
    if all.len() > TIP_LIMIT {
        return Err(coded!(BoardScan, "repository tips exceed resource limit").into());
    }
    let mut hasher = blake3::Hasher::new();
    for oid in &all {
        hasher.update(oid.to_hex().as_bytes());
        hasher.update(b"\n");
    }
    match std::fs::read(common.join("shallow")) {
        Ok(boundary) => {
            hasher.update(b"shallow\n");
            hasher.update(&boundary);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(coded!(BoardScan, "read the shallow boundary")
                .caused_by(error)
                .into());
        }
    }
    Ok(GitTips {
        detached: detached.into_iter().map(|oid| oid.to_hex()).collect(),
        digest: *hasher.finalize().as_bytes(),
        is_empty: all.is_empty(),
    })
}

fn add_detached(
    path: &std::path::Path,
    tips: &mut BTreeSet<GitOid>,
    deadline: Instant,
) -> Result<()> {
    if let Some(head) = detached_head(path, deadline)? {
        tips.insert(head);
    }
    Ok(())
}

pub(super) struct LogScan {
    pub(super) records: Vec<ParsedCommit>,
    pub(super) complete: bool,
    pub(super) warnings: Vec<String>,
}

impl LogScan {
    fn empty() -> Self {
        Self {
            records: Vec::new(),
            complete: true,
            warnings: Vec::new(),
        }
    }
}

/// Reads one commit's metadata exactly as a scan does, without trailer links.
pub(super) fn read_commit(
    registration: &RepoRegistration,
    oid: &GitOid,
    deadline: Instant,
) -> Result<LinkedCommit> {
    let oid_hex = oid.to_hex();
    let args = [
        "log",
        "-1",
        "--no-decorate",
        "--no-color",
        "--no-notes",
        "--no-renames",
        LOG_FORMAT,
        oid_hex.as_str(),
        "--",
    ];
    let bytes = run_bounded(&registration.common_dir, &args, remaining(deadline)?)?;
    let parsed = parse_log(&bytes, &registration.repo_key)?;
    let mut records = parsed.records.into_iter();
    let (Some(mut record), None) = (records.next(), records.next()) else {
        return Err(coded!(BoardLink, "commit metadata is unavailable").into());
    };
    if parsed.record_count != 1 {
        return Err(coded!(BoardLink, "commit metadata is unavailable").into());
    }
    let stats_budget = remaining(deadline)?.min(Duration::from_secs(1));
    if !stats_budget.is_zero() {
        let stats_args = [
            "log",
            "--shortstat",
            "-1",
            "--no-decorate",
            "--no-color",
            "--no-notes",
            "--no-renames",
            STATS_FORMAT,
            oid_hex.as_str(),
            "--",
        ];
        if let Ok(stats) = run_bounded(&registration.common_dir, &stats_args, stats_budget)
            .map_err(BoardStoreError::from)
            .and_then(|bytes| parse_stats(&bytes))
            && let Some(&(files, insertions, deletions)) = stats.get(oid)
        {
            record.commit.files = files;
            record.commit.insertions = insertions;
            record.commit.deletions = deletions;
        }
    }
    record.commit.plans = Vec::new();
    Ok(record.commit)
}

/// Scans the newest [`COMMIT_LIMIT`] commits, whatever trailers they carry.
pub(super) fn scan_log(
    registration: &RepoRegistration,
    tips: &GitTips,
    since: i64,
    deadline: Instant,
) -> Result<LogScan> {
    if tips.is_empty {
        return Ok(LogScan::empty());
    }
    let since = format!("--since=@{since}");
    let cap = format!("--max-count={}", COMMIT_LIMIT + 1);
    // Per-commit passes tolerate Git warnings: NUL framing and the strict tip
    // digest re-check still gate scan completion.
    let bytes = run_bounded(
        &registration.common_dir,
        &log_args(&tips.detached, &since, &cap, LOG_FORMAT, &[]),
        remaining(deadline)?,
    )?;
    let parsed = parse_log(&bytes, &registration.repo_key)?;
    let complete = parsed.record_count <= COMMIT_LIMIT;
    let mut records = parsed.records;
    records.truncate(COMMIT_LIMIT);
    let mut warnings = parsed.warnings;
    warn_misplaced_trailers(registration, tips, &since, deadline, &mut warnings);
    let stats_budget = statistics_budget(deadline);
    if !records.is_empty() && !stats_budget.is_zero() {
        let args = log_args(&tips.detached, &since, &cap, STATS_FORMAT, &["--shortstat"]);
        attach_commit_stats(
            &registration.common_dir,
            &args,
            stats_budget,
            &mut records,
            &mut warnings,
        );
    }
    deduplicate(&mut warnings);
    Ok(LogScan {
        records,
        complete,
        warnings,
    })
}

fn deduplicate(warnings: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::with_capacity(warnings.len());
    warnings.retain(|warning| seen.insert(warning.clone()));
}
