//! Deterministic review evidence assembly and ordered, explicit budget trimming.

mod history_drills;
mod ssot_diff;
use history_drills::HistoryDrillGate;
pub use ssot_diff::{SsotDiff, SsotHunk, build_ssot_diff};

use crate::commit_trailers::coauthors_match_claim;
use serde::{Deserialize, Serialize};
use std::path::Path;
use tp_board_domain::board_ids::PlanRevision;
use tp_board_domain::board_protocol::{
    ClaimRecord, EntryRecord, FeedbackRecord, LinkedCommit, ManualCommitLink, PlanRecord,
    ProposalRecord, RepoScanTarget, ReviewEvidence, TaskRecord,
};
use tp_kernel::identity::GitOid;
use tp_kernel::request_context::HarnessLabel;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewPacket {
    pub plan: PlanRecord,
    pub base: PlanRevision,
    pub head: PlanRevision,
    pub agent: Option<HarnessLabel>,
    pub ssot_diff: SsotDiff,
    pub entries: Vec<EntryRecord>,
    pub tasks: Vec<TaskRecord>,
    pub claims: Vec<ClaimRecord>,
    pub linked: Vec<ReviewCommit>,
    pub unlinked: Vec<ReviewCommit>,
    pub crossed: Vec<CrossedCommit>,
    pub open_proposals: Vec<ProposalRecord>,
    pub open_questions: Vec<EntryRecord>,
    pub open_feedback: Vec<FeedbackRecord>,
    pub scan_errors: Vec<String>,
    pub omitted: ReviewOmitted,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReviewOmitted {
    pub entries: usize,
    pub diff_context_lines: usize,
    pub diff_body_lines: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewCommit {
    #[serde(flatten)]
    pub commit: LinkedCommit,
    pub drill: Option<String>,
    /// Durable manual links, ordered by task and then link receipt.
    pub manual_links: Vec<ManualCommitLink>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CrossedCommit {
    pub repo_key: tp_board_domain::board_ids::RepoKey,
    pub oid: tp_kernel::identity::GitOid,
    pub task: tp_board_domain::board_ids::TaskId,
    pub claimant: tp_board_domain::board_actor::BoardActor,
    pub claim_entry: tp_board_domain::board_ids::EntryId,
    pub scope: tp_board_domain::board_vocabulary::EntryText,
}

/// Assemble evidence only; git scans and board reads belong to the caller.
pub fn assemble_review(
    evidence: &ReviewEvidence,
    agent: Option<&HarnessLabel>,
    repositories: &[RepoScanTarget],
    unlinked: Vec<LinkedCommit>,
    mut scan_errors: Vec<String>,
) -> ReviewPacket {
    let mut entries = evidence
        .entries
        .iter()
        .filter(|entry| agent.is_none_or(|agent| &entry.actor.harness == agent))
        .cloned()
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.seq);
    let mut tasks = evidence.tasks.clone();
    tasks.sort_by_key(|task| task.id.ordinal);
    let mut claims = evidence
        .claims
        .iter()
        .filter(|claim| agent.is_none_or(|agent| &claim.actor.harness == agent))
        .cloned()
        .collect::<Vec<_>>();
    claims.sort_by_key(|claim| (claim.claimed_at, claim.task.ordinal, claim.entry));
    let mut commits = evidence.commits.clone();
    commits.sort_by(|a, b| {
        (a.committed_at, &a.repo_key, &a.oid).cmp(&(b.committed_at, &b.repo_key, &b.oid))
    });
    let crossed = find_crossed_commits(evidence, &commits);
    let mut drill_gate = HistoryDrillGate::default();
    // Linked identities leave the unlinked list. The caller filters scan
    // warnings per repository before flattening them into packet diagnostics.
    let linked_ids: std::collections::BTreeSet<(tp_board_domain::board_ids::RepoKey, GitOid)> =
        commits
            .iter()
            .map(|commit| (commit.repo_key.clone(), commit.oid.clone()))
            .collect();
    let linked = attach_linked_commits(evidence, commits, repositories, &mut drill_gate);
    let unlinked = prepare_unlinked_commits(
        evidence,
        unlinked,
        &linked_ids,
        repositories,
        &mut drill_gate,
    );
    for repository in repositories {
        if let Some(error) = &repository.scan_error {
            scan_errors.push(error.clone());
        }
    }
    scan_errors.sort();
    scan_errors.dedup();
    ReviewPacket {
        plan: evidence.plan.clone(),
        base: evidence.base.id,
        head: evidence.head.id,
        agent: agent.cloned(),
        ssot_diff: build_ssot_diff(&evidence.base, &evidence.head),
        entries,
        tasks,
        claims,
        linked,
        unlinked,
        crossed,
        open_proposals: evidence.open_proposals.clone(),
        open_questions: evidence.open_questions.clone(),
        open_feedback: evidence.open_feedback.clone(),
        scan_errors,
        omitted: ReviewOmitted::default(),
    }
}

fn find_crossed_commits(evidence: &ReviewEvidence, commits: &[LinkedCommit]) -> Vec<CrossedCommit> {
    let mut crossed = Vec::new();
    for commit in commits {
        for link in &commit.plans {
            if link.plan_id != evidence.plan.id {
                continue;
            }
            let Some(ordinal) = link.task_ordinal else {
                continue;
            };
            for claim in &evidence.claims {
                if claim.task.ordinal.get() != ordinal
                    || claim.task.plan != link.plan_id
                    || commit.committed_at < claim.claimed_at
                    || claim.ended_at.is_some_and(|end| commit.committed_at >= end)
                    || coauthors_match_claim(&commit.coauthors, claim.vendor, &claim.actor.harness)
                {
                    continue;
                }
                crossed.push(CrossedCommit {
                    repo_key: commit.repo_key.clone(),
                    oid: commit.oid.clone(),
                    task: claim.task,
                    claimant: claim.actor.clone(),
                    claim_entry: claim.entry,
                    scope: claim.scope.clone(),
                });
            }
        }
    }
    crossed
}

fn attach_linked_commits(
    evidence: &ReviewEvidence,
    commits: Vec<LinkedCommit>,
    repositories: &[RepoScanTarget],
    drill_gate: &mut HistoryDrillGate,
) -> Vec<ReviewCommit> {
    commits
        .into_iter()
        .map(|commit| {
            let mut review = drill_commit(commit, repositories, drill_gate);
            review.manual_links = evidence
                .manual_links
                .iter()
                .filter(|link| {
                    link.repo_key == review.commit.repo_key
                        && link.oid == review.commit.oid
                        && link.task.plan == evidence.plan.id
                        && evidence.tasks.iter().any(|task| task.id == link.task)
                })
                .cloned()
                .collect();
            review
                .manual_links
                .sort_by_key(|link| (link.task.ordinal, link.seq, link.entry));
            review
        })
        .collect()
}

fn prepare_unlinked_commits(
    evidence: &ReviewEvidence,
    unlinked: Vec<LinkedCommit>,
    linked_ids: &std::collections::BTreeSet<(tp_board_domain::board_ids::RepoKey, GitOid)>,
    repositories: &[RepoScanTarget],
    drill_gate: &mut HistoryDrillGate,
) -> Vec<ReviewCommit> {
    let mut unlinked = unlinked
        .into_iter()
        .filter(|commit| {
            commit.committed_at >= evidence.base.created_at
                && commit.committed_at <= evidence.window_end
                && !linked_ids.contains(&(commit.repo_key.clone(), commit.oid.clone()))
        })
        .collect::<Vec<_>>();
    unlinked.sort_by(|a, b| (&a.repo_key, &a.oid).cmp(&(&b.repo_key, &b.oid)));
    unlinked.dedup_by(|a, b| a.repo_key == b.repo_key && a.oid == b.oid);
    unlinked.sort_by(|a, b| {
        (a.committed_at, &a.repo_key, &a.oid).cmp(&(b.committed_at, &b.repo_key, &b.oid))
    });
    unlinked
        .into_iter()
        .map(|commit| drill_commit(commit, repositories, drill_gate))
        .collect()
}

fn drill_commit(
    commit: LinkedCommit,
    repositories: &[RepoScanTarget],
    gate: &mut HistoryDrillGate,
) -> ReviewCommit {
    let candidates = repositories
        .iter()
        .filter(|target| target.registration.repo_key == commit.repo_key)
        .map(|target| &target.registration.common_dir)
        .collect::<std::collections::BTreeSet<_>>();
    let drill = candidates.into_iter().find_map(|common| {
        let root = if common.file_name().is_some_and(|name| name == ".git") {
            common.parent().unwrap_or(common.as_path())
        } else {
            common.as_path()
        };
        gate.available(root, common, &commit.oid).then(|| {
            format!(
                "trufflepig-agent --root {} diff {}",
                shell_path(root),
                commit.oid
            )
        })
    });
    ReviewCommit {
        commit,
        drill,
        manual_links: Vec::new(),
    }
}

fn shell_path(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\"'\"'"))
}

impl ReviewPacket {
    pub fn trim_diff_context(&mut self) {
        for hunk in &mut self.ssot_diff.hunks {
            self.omitted.diff_context_lines += hunk.context_before.len() + hunk.context_after.len();
            hunk.context_before.clear();
            hunk.context_after.clear();
        }
    }

    pub fn trim_diff_body(&mut self) {
        self.omitted.diff_body_lines += self
            .ssot_diff
            .hunks
            .iter()
            .map(|hunk| hunk.removed.len() + hunk.added.len())
            .sum::<usize>();
        self.ssot_diff.hunks.clear();
        self.ssot_diff.next = Some(format!(
            "board show {}@{}..{}",
            self.base.plan, self.base.revision, self.head.revision
        ));
    }
}
