//! Local Git scans; only accepted complete scans advance edge-local digests.
use crate::board_store_error::Result;
use crate::commit_trailers::attributed_to;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tp_board_domain::BoardBackend;
use tp_board_domain::board_actor::BoardActor;
use tp_board_domain::board_ids::{PlanId, RepoKey, TaskId};
use tp_board_domain::board_protocol::{
    BoardOp, BoardRequest, BoardResult, LinkedCommit, RepoRegistration, RepoScanTarget,
    WorkerAddress,
};
use tp_kernel::coded_error::ErrorChain;
use tp_kernel::request_context::HarnessLabel;

mod commit_scanner;
mod commit_warnings;
#[cfg(test)]
mod tests;
use commit_scanner::{collect_tips, scan_log};
pub use commit_warnings::suppress_linked_warnings;

const COMMIT_LIMIT: usize = 2000;
const MISSING_REPOSITORY_GRACE: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, Default)]
pub struct IngestReport {
    pub scanned: u64,
    pub skipped: u64,
    pub inserted: u64,
    pub unknown_plans: Vec<PlanId>,
    pub unknown_tasks: Vec<TaskId>,
    pub unknown_workers: Vec<WorkerAddress>,
    pub completed: Vec<RepoRegistration>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct UnlinkedScan {
    pub commits: Vec<LinkedCommit>,
    pub warnings: Vec<String>,
    #[cfg(test)]
    pub complete: bool,
    pub scan_error: Option<String>,
}

#[derive(Default)]
pub struct RepoIngestor {
    completed: HashMap<(RepoKey, PathBuf), CompletedScan>,
    missing: HashMap<(RepoKey, PathBuf), Instant>,
}

struct CompletedScan {
    stamp: ScanStamp,
    unknown_plans: Vec<PlanId>,
    unknown_tasks: Vec<TaskId>,
    unknown_workers: Vec<WorkerAddress>,
    warnings: Vec<String>,
}

#[derive(PartialEq)]
struct ScanStamp {
    digest: [u8; 32],
    since: i64,
    plans: Vec<PlanId>,
}

impl RepoIngestor {
    pub fn ingest(
        &mut self,
        backend: &mut dyn BoardBackend,
        actor: &BoardActor,
        targets: &[RepoScanTarget],
        timeout: Duration,
    ) -> Result<IngestReport> {
        let deadline = Instant::now() + timeout;
        let mut report = IngestReport::default();
        for target in targets {
            if target.registration.host != actor.host {
                report.skipped += 1;
                continue;
            }
            let key = (
                target.registration.repo_key.clone(),
                target.registration.common_dir.clone(),
            );
            if std::fs::metadata(&target.registration.common_dir)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            {
                let first_missing = self.missing.entry(key.clone()).or_insert_with(Instant::now);
                if first_missing.elapsed() >= MISSING_REPOSITORY_GRACE {
                    match backend.handle(&scan_maintenance_request(
                        actor,
                        BoardOp::ForgetRepoPath {
                            repo_key: target.registration.repo_key.clone(),
                            host: actor.host.clone(),
                            common_dir: target.registration.common_dir.clone(),
                        },
                    )) {
                        Ok(reply) if matches!(reply.result, BoardResult::RepoPathForgotten) => {
                            self.completed.remove(&key);
                            self.missing.remove(&key);
                        }
                        Ok(_) => report
                            .errors
                            .push("board_scan: unexpected repository cleanup reply".into()),
                        Err(error) => report.errors.push(format!(
                            "{}: repository cleanup failed: {error}",
                            target.registration.common_dir.display()
                        )),
                    }
                } else if !target.plans.is_empty() {
                    report.errors.push(format!(
                        "{}: repository common directory is missing; cleanup waits for grace period",
                        target.registration.common_dir.display()
                    ));
                }
                report.skipped += 1;
                continue;
            }
            self.missing.remove(&key);
            if target.plans.is_empty() {
                report.skipped += 1;
                continue;
            }
            let result = self.ingest_one(backend, actor, target, deadline, &mut report);
            if let Err(error) = result {
                let message = format!(
                    "{}: {}",
                    target.registration.common_dir.display(),
                    ErrorChain(&error)
                );
                report.errors.push(message.clone());
                if let Err(error) = record_scan(backend, actor, &target.registration, Some(message))
                {
                    report
                        .errors
                        .push(format!("record_scan: {}", ErrorChain(&error)));
                }
            }
        }
        report.unknown_plans.sort_unstable();
        report.unknown_plans.dedup();
        report.unknown_tasks.sort_unstable();
        report.unknown_tasks.dedup();
        let mut seen_workers =
            std::collections::HashSet::with_capacity(report.unknown_workers.len());
        report
            .unknown_workers
            .retain(|worker| seen_workers.insert(worker.clone()));
        let mut seen = std::collections::HashSet::with_capacity(report.errors.len());
        report.errors.retain(|error| seen.insert(error.clone()));
        Ok(report)
    }

    fn ingest_one(
        &mut self,
        backend: &mut dyn BoardBackend,
        actor: &BoardActor,
        target: &RepoScanTarget,
        deadline: Instant,
        report: &mut IngestReport,
    ) -> Result<()> {
        let registration = &target.registration;
        let tips = collect_tips(registration, deadline)?;
        let mut plans = target.plans.clone();
        plans.sort_unstable();
        plans.dedup();
        let since = target.oldest_plan_at.saturating_sub(86_400);
        let stamp = ScanStamp {
            digest: tips.digest,
            since,
            plans,
        };
        let key = (
            registration.repo_key.clone(),
            registration.common_dir.clone(),
        );
        if let Some(completed) = self
            .completed
            .get(&key)
            .filter(|completed| completed.stamp == stamp && target.scan_error.is_none())
        {
            append_scan_diagnostics(
                backend,
                &registration.repo_key,
                &ScanDiagnostics {
                    unknown_plans: &completed.unknown_plans,
                    unknown_tasks: &completed.unknown_tasks,
                    unknown_workers: &completed.unknown_workers,
                    warnings: &completed.warnings,
                },
                report,
            )?;
            report.skipped += 1;
            report.completed.push(registration.clone());
            return Ok(());
        }
        report.scanned += 1;
        let mut scan = scan_log(registration, &tips, since, true, deadline)?;
        let commits: Vec<LinkedCommit> = scan
            .records
            .into_iter()
            .filter(|record| !record.commit.plans.is_empty())
            .map(|record| record.commit)
            .collect();
        let result = link_scanned_commits(backend, actor, commits, &mut scan.warnings)?;
        report.inserted += result.inserted;
        append_scan_diagnostics(
            backend,
            &registration.repo_key,
            &ScanDiagnostics {
                unknown_plans: &result.unknown_plans,
                unknown_tasks: &result.unknown_tasks,
                unknown_workers: &result.unknown_workers,
                warnings: &scan.warnings,
            },
            report,
        )?;
        if !scan.complete {
            return Err(coded!(BoardScan, "commit scan exceeds {COMMIT_LIMIT} records").into());
        }
        if collect_tips(registration, deadline)?.digest != tips.digest {
            return Err(coded!(BoardScan, "Git tips changed during scan").into());
        }
        record_scan(backend, actor, registration, None)?;
        report.completed.push(registration.clone());
        self.completed.insert(
            key,
            CompletedScan {
                stamp,
                unknown_plans: result.unknown_plans,
                unknown_tasks: result.unknown_tasks,
                unknown_workers: result.unknown_workers,
                warnings: scan.warnings,
            },
        );
        Ok(())
    }
}

struct ScanDiagnostics<'a> {
    unknown_plans: &'a [PlanId],
    unknown_tasks: &'a [TaskId],
    unknown_workers: &'a [WorkerAddress],
    warnings: &'a [String],
}

fn append_scan_diagnostics(
    backend: &mut dyn BoardBackend,
    repo_key: &RepoKey,
    diagnostics: &ScanDiagnostics<'_>,
    report: &mut IngestReport,
) -> Result<()> {
    report
        .unknown_plans
        .extend_from_slice(diagnostics.unknown_plans);
    report
        .unknown_tasks
        .extend_from_slice(diagnostics.unknown_tasks);
    report
        .unknown_workers
        .extend_from_slice(diagnostics.unknown_workers);
    report.errors.extend(
        diagnostics
            .unknown_workers
            .iter()
            .map(|worker| format!("board_scan: {worker}: unknown worker handle")),
    );
    let mut warnings = diagnostics.warnings.to_vec();
    suppress_linked_warnings(backend, repo_key, &mut warnings)?;
    report.errors.extend(warnings);
    Ok(())
}

fn link_scanned_commits(
    backend: &mut dyn BoardBackend,
    actor: &BoardActor,
    commits: Vec<LinkedCommit>,
    warnings: &mut Vec<String>,
) -> Result<tp_board_domain::board_protocol::CommitLinkResult> {
    let mut result = tp_board_domain::board_protocol::CommitLinkResult::default();
    let system_actor = BoardActor::new(
        actor.user.clone(),
        actor.host.clone(),
        HarnessLabel::parse("system")?,
        "ingest",
    )?;
    for commit in commits {
        let oid = commit.oid.clone();
        let request = BoardRequest::system(
            system_actor.clone(),
            BoardOp::LinkCommits {
                commits: vec![commit],
            },
        )
        .with_system_origin("ingest")?;
        let reply = match backend.handle(&request) {
            Ok(reply) => reply,
            Err(error) if error.code.is_domain_answer() => {
                warnings.push(format!("board_scan: commit {oid} rejected: {error}"));
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        let BoardResult::CommitsLinked(linked) = reply.result else {
            return Err(coded!(BoardScan, "unexpected commit-link reply").into());
        };
        result.inserted += linked.inserted;
        result.unknown_plans.extend(linked.unknown_plans);
        result.unknown_tasks.extend(linked.unknown_tasks);
        result.unknown_workers.extend(linked.unknown_workers);
    }
    let mut seen_workers = std::collections::HashSet::with_capacity(result.unknown_workers.len());
    result
        .unknown_workers
        .retain(|worker| seen_workers.insert(worker.clone()));
    Ok(result)
}

fn record_scan(
    backend: &mut dyn BoardBackend,
    actor: &BoardActor,
    registration: &RepoRegistration,
    error: Option<String>,
) -> Result<()> {
    let reply = backend.handle(&scan_maintenance_request(
        actor,
        BoardOp::RecordScan {
            repo_key: registration.repo_key.clone(),
            host: registration.host.clone(),
            common_dir: registration.common_dir.clone(),
            error,
        },
    ))?;
    if !matches!(reply.result, BoardResult::ScanRecorded) {
        return Err(coded!(BoardScan, "unexpected scan-status reply").into());
    }
    Ok(())
}

fn scan_maintenance_request(actor: &BoardActor, op: BoardOp) -> BoardRequest {
    if actor.harness.is_system() {
        BoardRequest::system(actor.clone(), op)
    } else {
        BoardRequest::new(actor.clone(), op)
    }
}

pub fn find_unlinked(
    registration: &RepoRegistration,
    since: i64,
    agent: &HarnessLabel,
    timeout: Duration,
) -> Result<UnlinkedScan> {
    let deadline = Instant::now() + timeout;
    let tips = collect_tips(registration, deadline)?;
    let scan = scan_log(registration, &tips, since, false, deadline)?;
    let mut scan_error = (!scan.complete)
        .then(|| format!("board_scan: unlinked scan exceeds {COMMIT_LIMIT} records"));
    if collect_tips(registration, deadline)?.digest != tips.digest {
        scan_error = Some("board_scan: Git tips changed during unlinked scan".to_owned());
    }
    let commits = scan
        .records
        .into_iter()
        .filter(|record| !record.has_plan_trailer && attributed_to(&record.commit, agent))
        .map(|record| record.commit)
        .collect();
    Ok(UnlinkedScan {
        commits,
        warnings: scan.warnings,
        #[cfg(test)]
        complete: scan_error.is_none(),
        scan_error,
    })
}

/// Reads one commit's metadata exactly as a scan does, without trailer links.
pub fn read_commit(
    registration: &RepoRegistration,
    oid: &tp_kernel::identity::GitOid,
    timeout: Duration,
) -> Result<LinkedCommit> {
    commit_scanner::read_commit(registration, oid, Instant::now() + timeout)
}
