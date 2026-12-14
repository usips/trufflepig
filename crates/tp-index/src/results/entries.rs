//! Tagged persisted identities share one result cache and expiry policy.
use super::Hit;
use serde::{Deserialize, Serialize};
use tp_kernel::identity::{ByteSpan, ContentRevision, GitOid};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoricalSource {
    pub repository: String,
    pub commit: GitOid,
    pub blob: GitOid,
    pub revision: ContentRevision,
    pub path: String,
    pub span: ByteSpan,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommitEntry {
    #[serde(default)]
    pub handle: String,
    pub repository: String,
    pub commit: GitOid,
    pub parent: Option<GitOid>,
    pub summary: String,
    pub committer_time: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChangeEntry {
    #[serde(default)]
    pub handle: String,
    pub name: String,
    pub status: String,
    pub before: Option<HistoricalSource>,
    pub after: Option<HistoricalSource>,
    pub correspondence: String,
}

#[expect(
    clippy::large_enum_variant,
    reason = "LiveSource is the hot search variant kept inline; Commit and Change are boxed cold variants"
)]
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "entry", rename_all = "snake_case")]
pub enum ResultEntry {
    LiveSource(Hit),
    Commit(Box<CommitEntry>),
    Change(Box<ChangeEntry>),
}

const _: () = assert!(size_of::<ResultEntry>() <= 104);

impl ResultEntry {
    pub fn set_handle(&mut self, handle: String) {
        match self {
            Self::LiveSource(hit) => hit.handle = handle.into_boxed_str(),
            Self::Commit(commit) => commit.handle = handle,
            Self::Change(change) => change.handle = handle,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StoredResultSet {
    pub generation: i64,
    pub coverage: serde_json::Value,
    pub truncated: bool,
    pub hits: Vec<ResultEntry>,
}
