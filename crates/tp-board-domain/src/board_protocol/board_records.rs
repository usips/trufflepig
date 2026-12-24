//! Versioned replies and the records they contain.
use super::BoardRequestKey;
use super::{
    AttentionReply, BOARD_API, ClaimPage, DoneTasksPage, EntriesPage, EventPage, FeedbackPage,
    HistoryPage, OverviewReply, TaskPage,
};
use crate::{
    board_actor::BoardActor, board_domain_error::Result, board_ids::EventSeq,
    board_vocabulary::FeedbackImportKey,
};
use serde::{Deserialize, Serialize};

mod board_entry_records;
mod board_feedback_records;
mod board_grant_records;
mod board_pending_records;
mod board_plan_records;
mod board_project_records;
mod board_repo_records;
mod board_search_records;
mod board_task_records;
mod board_worker_records;
mod entry_capabilities;

pub use board_entry_records::{
    BoardChange, EntryRecord, EntryState, EntryView, EventRecord, FeedbackVia, InboxReply,
    InboxWait,
};
pub use board_feedback_records::{FeedbackMetadata, FeedbackRecord, RecentCall};
pub use board_grant_records::{GrantRecord, GrantSource};
pub use board_pending_records::{
    PendingNotice, PendingNoticeKind, PendingNoticeReason, PendingReply,
};
pub use board_plan_records::{
    ClaimEndReason, ClaimRecord, ManualCommitLink, PlanLifecycleState, PlanRecord, PlanView,
    ProposalRecord, ReviewEvidence, RevisionDiff, RevisionRecord, RevisionSource, TaskRecord,
};
pub use board_project_records::{ProjectMemberRecord, ProjectRecord};
pub use board_repo_records::{
    COAUTHOR_LIMIT, CommitClaimBasis, CommitClaimLink, CommitCoauthor, CommitLinkGaps,
    CommitLinkResult, CommitPlanLink, LINK_LIMIT, LinkedCommit, RepoRegistration, RepoScanTarget,
    WORKER_REF_LIMIT,
};
pub use board_search_records::{BoardSearchHit, BoardSearchReply, BoardSearchSource};
pub use board_task_records::TaskView;
pub use board_worker_records::{WORKER_FILE_LIMIT, WORKER_FILE_PATH_LIMIT, WorkerRecord};
pub use entry_capabilities::EntryCapabilities;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardReply {
    pub api: u32,
    pub backend: String,
    pub result: BoardResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_seq: Option<EventSeq>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardReceiptState {
    Committed,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardReceipt {
    pub key: BoardRequestKey,
    pub state: BoardReceiptState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<BoardChange>,
}

impl BoardReply {
    pub fn new(backend: impl Into<String>, result: BoardResult) -> Self {
        Self {
            api: BOARD_API,
            backend: backend.into(),
            result,
            snapshot_seq: None,
            warnings: Vec::new(),
        }
    }
    pub fn validate(&self) -> Result<()> {
        if self.api != BOARD_API {
            return Err(coded!(
                BoardApiMismatch,
                "expected {BOARD_API}, received {}",
                self.api
            )
            .into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", content = "data", rename_all = "snake_case")]
pub enum BoardResult {
    Session(Box<SessionRecord>),
    Bye(ByeReply),
    Inbox(Box<InboxReply>),
    Cursor(EventSeq),
    Plan(Box<PlanView>),
    Entry(Box<EntryView>),
    Search(BoardSearchReply),
    Revision(Box<RevisionRecord>),
    Diff(Box<RevisionDiff>),
    Change(Box<BoardChange>),
    Receipt(Box<BoardReceipt>),
    Review(Box<ReviewEvidence>),
    Overview(Box<OverviewReply>),
    Attention(Box<AttentionReply>),
    Feed(Box<EventPage>),
    History(Box<HistoryPage>),
    Entries(Box<EntriesPage>),
    Tasks(Box<TaskPage>),
    TaskView(Box<TaskView>),
    DoneTasks(Box<DoneTasksPage>),
    Claims(Box<ClaimPage>),
    Pending(Box<PendingReply>),
    Feedback(Box<FeedbackPage>),
    Repositories(Vec<RepoScanTarget>),
    Projects(Vec<ProjectRecord>),
    Registered(Box<RepoRegistration>),
    CommitsLinked(Box<CommitLinkResult>),
    Queued { import_key: FeedbackImportKey },
    ScanRecorded,
    RepoPathForgotten,
}

const _: () = assert!(size_of::<BoardResult>() <= 40);

/// What `bye` did to the caller's agent session.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ByeOutcome {
    /// This call ended a live session and recorded a bye entry and event.
    Ended,
    /// The session had already ended; nothing was written.
    AlreadyEnded,
    /// The identity never said hello or wrote; nothing was written.
    NoSession,
}

/// A bye result; `entry`/`seq` name this call's bye for `Ended`, the original
/// bye for `AlreadyEnded` when one exists, and are absent for `NoSession`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ByeReply {
    pub outcome: ByeOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<crate::board_ids::EntryId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<EventSeq>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub actor: BoardActor,
    pub model: Option<String>,
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<super::WorkerAddress>,
    pub cursor: EventSeq,
    pub first_seen: i64,
    pub last_seen: i64,
}
