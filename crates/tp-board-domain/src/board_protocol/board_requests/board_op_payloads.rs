//! Boxed payloads for large `BoardOp` variants so `BoardOp` stays within 128 bytes.
use crate::{
    board_collections::EntryCursor,
    board_ids::{EntryId, EventSeq, PlanId, TaskId},
    board_protocol::WorkerHandle,
    board_vocabulary::{EntryKind, EntryText, WorkerRole},
};
use serde::{Deserialize, Serialize};
use tp_kernel::request_context::HarnessLabel;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntriesQuery {
    pub plan: Option<PlanId>,
    pub kind: Option<EntryKind>,
    pub harness: Option<HarnessLabel>,
    pub user: Option<String>,
    pub host: Option<String>,
    pub task: Option<TaskId>,
    pub references: Option<EntryId>,
    pub after: Option<EntryCursor>,
    pub before: Option<EntryCursor>,
    pub through: Option<EventSeq>,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerAddOp {
    pub task: TaskId,
    pub handle: WorkerHandle,
    pub role: WorkerRole,
    pub model: String,
    pub effort: Option<String>,
    pub scope: EntryText,
    pub files: Vec<String>,
}
