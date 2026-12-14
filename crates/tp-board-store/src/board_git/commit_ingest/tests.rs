mod coauthor_records;
mod commit_records;
mod linked_warning_cache;
mod repository_paths;
mod scan_cache;
mod scan_resilience;
mod warning_subjects;

use super::*;
use crate::repo_identity::tests::FixtureRegistration;
use std::collections::BTreeSet;
use tp_board_domain::board_ids::EventSeq;
use tp_board_domain::board_protocol::{
    BoardError, BoardErrorCode, BoardReply, CommitLinkResult, WorkerAddress,
};
use tp_kernel::identity::GitOid;
use tp_kernel::request_context::ActorOrigin;
use tp_test_support::GitFixture;

#[derive(Default)]
struct TestBackend {
    linked: Vec<LinkedCommit>,
    requests: usize,
    request_actors: Vec<BoardActor>,
    request_origins: Vec<Option<ActorOrigin>>,
    fail_next_link: bool,
    rejected_oids: BTreeSet<GitOid>,
    unknown_plans: Vec<PlanId>,
    unknown_workers: Vec<WorkerAddress>,
    scan_errors: Vec<Option<String>>,
    forgotten: usize,
    fail_forget: bool,
    manual_oids: BTreeSet<(RepoKey, GitOid)>,
}
impl BoardBackend for TestBackend {
    fn handle(&mut self, request: &BoardRequest) -> std::result::Result<BoardReply, BoardError> {
        let result = match &request.op {
            BoardOp::LinkCommits { commits } => {
                self.requests += 1;
                self.request_actors.push(request.actor.clone());
                self.request_origins.push(request.origin.clone());
                if self.fail_next_link {
                    self.fail_next_link = false;
                    return Err(anyhow::anyhow!(coded!(
                        BoardUnavailable,
                        "injected linking failure"
                    ))
                    .into());
                }
                if let Some(commit) = commits
                    .iter()
                    .find(|commit| self.rejected_oids.contains(&commit.oid))
                {
                    return Err(BoardError::new(
                        BoardErrorCode::InvalidOptions,
                        format!("fixture rejects commit {}", commit.oid),
                    ));
                }
                self.linked.extend(commits.iter().cloned());
                BoardResult::CommitsLinked(Box::new(CommitLinkResult {
                    inserted: commits.len() as u64,
                    unknown_plans: self.unknown_plans.clone(),
                    unknown_tasks: Vec::new(),
                    unknown_workers: self.unknown_workers.clone(),
                }))
            }
            BoardOp::ForgetRepoPath { .. } => {
                if self.fail_forget {
                    return Err(anyhow::anyhow!("database is locked: cleanup fixture").into());
                }
                self.forgotten += 1;
                BoardResult::RepoPathForgotten
            }
            BoardOp::RecordScan { error, .. } => {
                self.scan_errors.push(error.clone());
                BoardResult::ScanRecorded
            }
            _ => panic!("unexpected test operation"),
        };
        Ok(BoardReply::new("test", result))
    }
    fn import_feedback(
        &mut self,
        request: &BoardRequest,
    ) -> std::result::Result<BoardReply, BoardError> {
        self.handle(request)
    }
    fn max_seq(&self) -> std::result::Result<EventSeq, BoardError> {
        Ok(EventSeq::new(0))
    }
    fn linked_commit_oids(
        &self,
        repo_key: &RepoKey,
        oids: &[GitOid],
    ) -> std::result::Result<BTreeSet<GitOid>, BoardError> {
        Ok(oids
            .iter()
            .filter(|oid| {
                self.manual_oids
                    .iter()
                    .any(|(key, id)| key == repo_key && id == *oid)
                    || self.linked.iter().any(|commit| {
                        &commit.repo_key == repo_key
                            && commit.oid == **oid
                            && commit.plans.iter().any(|link| link.task_ordinal.is_some())
                    })
            })
            .cloned()
            .collect())
    }
}

fn actor() -> BoardActor {
    BoardActor::new(
        "fixture",
        "fixture-host",
        HarnessLabel::parse("codex").unwrap(),
        "git-test",
    )
    .unwrap()
}
fn target(fixture: &GitFixture) -> RepoScanTarget {
    RepoScanTarget {
        registration: fixture.registration(),
        oldest_plan_at: 1_700_000_000,
        plans: vec![PlanId::new(7).unwrap()],
        scan_error: None,
    }
}
fn linked_message(subject: &str) -> String {
    format!(
        "{subject}\n\nPlan: P7\nPlan-Task: P7.3\nCo-authored-by: Model claim <noreply@openai.com>"
    )
}
