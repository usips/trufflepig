//! One bounded step of linking: newest missing commits first, each in its own Board
//! write, so other Board calls run between them.

use super::commit_scanner::{LogScan, attach_statistics};
use crate::board_store_error::Result;
use crate::commit_trailers::ParsedCommit;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use tp_board_domain::BoardBackend;
use tp_board_domain::board_actor::BoardActor;
use tp_board_domain::board_protocol::{
    BoardOp, BoardRequest, BoardResult, CommitLinkResult, LinkedCommit, RepoRegistration,
};
use tp_kernel::identity::GitOid;
use tp_kernel::request_context::HarnessLabel;

/// Most commits one pass links in one repository.
pub(super) const LINKS_PER_PASS: usize = 100;
/// A pass starts no further link write after this long.
const LINK_BUDGET: Duration = Duration::from_secs(2);

pub(super) struct LinkPass {
    pub(super) linked: CommitLinkResult,
    /// Commits with missing links that this pass did not reach.
    pub(super) remaining: usize,
}

/// Links up to [`LINKS_PER_PASS`] listed commits whose links are not stored yet.
pub(super) fn link_missing(
    backend: &mut dyn BoardBackend,
    actor: &BoardActor,
    registration: &RepoRegistration,
    scan: &mut LogScan,
    rejected: &mut HashMap<GitOid, String>,
    deadline: Instant,
) -> Result<LinkPass> {
    let mut records = std::mem::take(&mut scan.records);
    records.retain(|record| !record.commit.plans.is_empty());
    let commits: Vec<LinkedCommit> = records.iter().map(|record| record.commit.clone()).collect();
    let gaps = backend.commit_link_gaps(&registration.repo_key, &commits)?;
    rejected.retain(|oid, _| gaps.linkable.contains(oid));
    records.retain(|record| {
        gaps.linkable.contains(&record.commit.oid) && !rejected.contains_key(&record.commit.oid)
    });
    let missing = records.len();
    records.truncate(LINKS_PER_PASS);
    attach_statistics(registration, &mut records, deadline, &mut scan.warnings);

    let mut linked = gaps.unknown;
    let started = Instant::now();
    let mut reached = 0;
    for record in records {
        if reached > 0 && (started.elapsed() >= LINK_BUDGET || Instant::now() >= deadline) {
            break;
        }
        link_commit(backend, actor, record, rejected, &mut linked)?;
        reached += 1;
    }
    scan.warnings.extend(rejected.values().cloned());
    linked.unknown_plans.sort_unstable();
    linked.unknown_plans.dedup();
    linked.unknown_tasks.sort_unstable();
    linked.unknown_tasks.dedup();
    let mut seen = HashSet::with_capacity(linked.unknown_workers.len());
    linked
        .unknown_workers
        .retain(|worker| seen.insert(worker.clone()));
    Ok(LinkPass {
        linked,
        remaining: missing - reached,
    })
}

fn link_commit(
    backend: &mut dyn BoardBackend,
    actor: &BoardActor,
    record: ParsedCommit,
    rejected: &mut HashMap<GitOid, String>,
    linked: &mut CommitLinkResult,
) -> Result<()> {
    let oid = record.commit.oid.clone();
    let system_actor = BoardActor::new(
        actor.user.clone(),
        actor.host.clone(),
        HarnessLabel::parse("system")?,
        "ingest",
    )?;
    let request = BoardRequest::system(
        system_actor,
        BoardOp::LinkCommits {
            commits: vec![record.commit],
        },
    )
    .with_system_origin("ingest")?;
    let reply = match backend.handle(&request) {
        Ok(reply) => reply,
        Err(error) if error.code.is_domain_answer() => {
            let warning = format!("board_scan: commit {oid} rejected: {error}");
            rejected.insert(oid, warning);
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let BoardResult::CommitsLinked(reply) = reply.result else {
        return Err(coded!(BoardScan, "unexpected commit-link reply").into());
    };
    linked.inserted += reply.inserted;
    linked.unknown_plans.extend(reply.unknown_plans);
    linked.unknown_tasks.extend(reply.unknown_tasks);
    linked.unknown_workers.extend(reply.unknown_workers);
    Ok(())
}
