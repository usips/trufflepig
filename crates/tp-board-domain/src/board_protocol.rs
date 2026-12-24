//! Versioned, typed board operations and evidence returned by the backend.
mod board_authority_codes;
mod board_errors;
mod board_identity;
mod board_progress;
mod board_records;
mod board_requests;
mod board_verdict;
#[cfg(test)]
mod tests;

pub use super::board_collections::*;
pub use crate::board_vocabulary::{AuthorityRole, WorkerEndReason, WorkerRole};
pub use board_authority_codes::AuthoritySource;
pub use board_errors::{BoardError, BoardErrorCode};
pub use board_identity::{WorkerAddress, WorkerHandle};
pub use board_progress::{
    GateStatus, PROGRESS_ETA_LIMIT_SECS, ProgressEvidence, ProgressFact, ProgressGateFact,
    ProgressGateInput, ProgressHead, ProgressInput, ProgressStep, ProgressTests,
};
pub use board_records::{
    BoardChange, BoardReceipt, BoardReceiptState, BoardReply, BoardResult, BoardSearchHit,
    BoardSearchReply, BoardSearchSource, ByeOutcome, ByeReply, COAUTHOR_LIMIT, ClaimEndReason,
    ClaimRecord, CommitClaimBasis, CommitClaimLink, CommitCoauthor, CommitLinkGaps,
    CommitLinkResult, CommitPlanLink, EntryCapabilities, EntryRecord, EntryState, EntryView,
    EventRecord, FeedbackMetadata, FeedbackRecord, FeedbackVia, GrantRecord, GrantSource,
    InboxReply, InboxWait, LINK_LIMIT, LinkedCommit, ManualCommitLink, PendingNotice,
    PendingNoticeKind, PendingNoticeReason, PendingReply, PlanLifecycleState, PlanRecord, PlanView,
    ProjectMemberRecord, ProjectRecord, ProposalRecord, RecentCall, RepoRegistration,
    RepoScanTarget, ReviewEvidence, RevisionDiff, RevisionRecord, RevisionSource, SessionRecord,
    TaskRecord, TaskView, WORKER_FILE_LIMIT, WORKER_FILE_PATH_LIMIT, WORKER_REF_LIMIT,
    WorkerRecord,
};
pub use board_requests::{
    AgentClaims, BoardOp, BoardRequest, BoardRequestKey, ClaimDelegate, ClaimResume,
    DoneTasksPeriod, DoneTasksTimeRange, EntriesQuery, ReadScope, WorkerAddOp,
};
pub use board_verdict::ReviewVerdict;

use crate::board_domain_error::Result;

pub const BOARD_API: u32 = 16;
pub const BOARD_WRITE_RECEIPT_RETENTION_SECS: i64 = 600;

fn validate_claim(value: &str, field: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err(coded!(
            InvalidOptions,
            "{field} must contain 1..256 bytes without control characters"
        )
        .into());
    }
    Ok(())
}

fn bounded_metadata(value: &str, limit: usize, field: &str) -> Result<()> {
    if value.len() > limit || value.contains('\0') {
        return Err(coded!(
            InvalidOptions,
            "{field} exceeds {limit} bytes or contains NUL"
        )
        .into());
    }
    Ok(())
}

/// Typed operations return domain evidence; edge rendering and git stay outside it.
pub trait BoardBackend: Send {
    fn handle(&mut self, request: &BoardRequest) -> std::result::Result<BoardReply, BoardError>;
    fn import_feedback(
        &mut self,
        request: &BoardRequest,
    ) -> std::result::Result<BoardReply, BoardError>;
    fn max_seq(&self) -> std::result::Result<crate::board_ids::EventSeq, BoardError>;
    /// Compares listed commits of one repository with the stored links, writing nothing.
    fn commit_link_gaps(
        &self,
        repo_key: &crate::board_ids::RepoKey,
        commits: &[LinkedCommit],
    ) -> std::result::Result<CommitLinkGaps, BoardError>;
    fn linked_commit_oids(
        &self,
        repo_key: &crate::board_ids::RepoKey,
        oids: &[tp_kernel::identity::GitOid],
    ) -> std::result::Result<std::collections::BTreeSet<tp_kernel::identity::GitOid>, BoardError>;
}
