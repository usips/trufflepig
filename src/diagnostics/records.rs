use super::DeliveryReceipt;
use serde::{Deserialize, Serialize};
use tp_kernel::request_context::RequestContext;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticsMode {
    Off,
    #[default]
    Metadata,
    Detailed,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    More,
    References,
    Map,
    Search,
    Show,
    Context,
    HistoryIndex,
    HistoryStatus,
    History,
    Since,
    Diff,
    Blame,
    Index,
    Status,
    Doctor,
    SessionStart,
    SessionEnd,
    Audit,
    ForgetLogs,
    Board,
    Feedback,
    Help,
    Version,
    Usage,
    Other,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    Empty,
    BudgetTooSmall,
    InvalidInput,
    Unavailable,
    Stale,
    Failure,
}

/// Identity is captured when emitted, independently of the expiring result set.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EmittedIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member: Option<String>,
    pub repository: String,
    pub path: String,
    pub content_revision: String,
    pub commit: Option<String>,
    pub blob: Option<String>,
    pub start_byte: usize,
    pub end_byte: usize,
    pub original_rank: Option<usize>,
    pub source_body: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RequestEvent {
    pub schema_version: u32,
    pub context: RequestContext,
    pub stage: EventStage,
    pub timestamp: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member: Option<String>,
    pub operation: Operation,
    pub outcome: Outcome,
    pub elapsed_micros: u64,
    pub stderr_accepted_bytes: usize,
    pub receipt: Option<DeliveryReceipt>,
    pub retrieval: Option<tp_index::search::telemetry::RetrievalTrace>,
    pub residency: Option<tp_index::semantic_runtime::ResidencySample>,
    pub probes: Vec<tp_index::probes::ProbeResult>,
    pub coverage: Option<tp_index::store::Coverage>,
    pub emitted: Vec<EmittedIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_query: Option<String>,
    pub truncated: bool,
}

impl RequestEvent {
    pub fn new(context: RequestContext, operation: Operation, outcome: Outcome) -> Self {
        Self {
            schema_version: 1,
            context,
            stage: EventStage::Delivery,
            timestamp: now(),
            workspace: None,
            member: None,
            operation,
            outcome,
            elapsed_micros: 0,
            stderr_accepted_bytes: 0,
            receipt: None,
            retrieval: None,
            residency: None,
            probes: Vec::new(),
            coverage: None,
            emitted: Vec::new(),
            raw_query: None,
            truncated: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventStage {
    Server,
    Delivery,
    Maintenance,
}

/// Longest lane error an event keeps; a record holds at most 64 KiB.
const MAX_FAILURE_BYTES: usize = 8 * 1024;

pub(super) fn sanitize(event: &mut RequestEvent, mode: DiagnosticsMode) {
    if event.probes.len() > 6 {
        event.probes.truncate(6);
        event.truncated = true;
    }
    let detailed = mode == DiagnosticsMode::Detailed;
    if !detailed {
        event.raw_query = None;
    }
    for lane in event
        .retrieval
        .iter_mut()
        .flat_map(|trace| &mut trace.lanes)
    {
        if !detailed {
            lane.failure = None;
        } else if let Some(failure) = &mut lane.failure
            && failure.len() > MAX_FAILURE_BYTES
        {
            *failure = failure[..failure.floor_char_boundary(MAX_FAILURE_BYTES)].into();
            event.truncated = true;
        }
    }
    fn bound(value: &mut String, maximum: usize, truncated: &mut bool) {
        if value.len() > maximum {
            let mut end = maximum;
            while !value.is_char_boundary(end) {
                end -= 1;
            }
            value.truncate(end);
            *truncated = true;
        }
    }
    bound(&mut event.context.request_id, 64, &mut event.truncated);
    for value in [
        &mut event.context.session,
        &mut event.context.client,
        &mut event.context.diagnostic_session,
    ]
    .into_iter()
    .flatten()
    {
        bound(value, 128, &mut event.truncated);
    }
    if let Some(origin) = &mut event.context.origin {
        bound(&mut origin.session, 128, &mut event.truncated);
    }
    if let Some(query) = &mut event.raw_query {
        bound(query, 4096, &mut event.truncated);
    }
    if event.retrieval.as_ref().is_some_and(|trace| {
        trace
            .lanes
            .iter()
            .any(|lane| lane.candidate_records_omitted > 0)
    }) {
        event.truncated = true;
    }
    if event.emitted.len() > 128 {
        event.emitted.truncate(128);
        event.truncated = true;
    }
    for value in [&mut event.workspace, &mut event.member]
        .into_iter()
        .flatten()
    {
        bound(value, 128, &mut event.truncated);
    }
    for identity in &mut event.emitted {
        if let Some(root) = &mut identity.owner_root {
            bound(root, 1024, &mut event.truncated);
        }
        if let Some(member) = &mut identity.member {
            bound(member, 64, &mut event.truncated);
        }
        bound(&mut identity.repository, 1024, &mut event.truncated);
        bound(&mut identity.path, 4096, &mut event.truncated);
        bound(&mut identity.content_revision, 128, &mut event.truncated);
        for oid in [&mut identity.commit, &mut identity.blob]
            .into_iter()
            .flatten()
        {
            bound(oid, 64, &mut event.truncated);
        }
    }
}

pub(super) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
