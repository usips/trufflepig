//! Stored form of a [`WorkspaceSet`]: packed entries beside each hit's owner.

use super::{MemberSnapshot, OwnedEntry, WorkspaceSet};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ops::Range;
use tp_index::results::{self, PackedEntries};

const MAX_OWNERS: usize = 32;

/// Which member a stored hit came from and its rank there.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
struct HitOwnership(u32, u32, bool);

const _: () = assert!(size_of::<HitOwnership>() <= 16);

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct PackedWorkspaceSet {
    workspace: String,
    home: Option<String>,
    owners: Vec<MemberSnapshot>,
    coverage: Vec<Value>,
    truncated: bool,
    scope: Option<String>,
    ownership: Vec<HitOwnership>,
    pub(super) entries: PackedEntries,
}

impl PackedWorkspaceSet {
    /// Packs the first `keep` hits; the rest are counted in their member's row.
    pub(super) fn pack(set: &WorkspaceSet, keep: usize) -> Self {
        let (kept, dropped) = set.hits.split_at(keep);
        let mut coverage = set.coverage.clone();
        for (index, owner) in set.owners.iter().enumerate() {
            let Some(row) = coverage.iter_mut().find(|row| row["member"] == owner.name) else {
                continue;
            };
            let owned = |hits: &[OwnedEntry]| hits.iter().filter(|hit| hit.owner == index).count();
            row["retained"] = owned(kept).into();
            let omitted: usize = dropped
                .iter()
                .filter(|hit| hit.owner == index)
                .map(|hit| results::matched_hits(&hit.entry))
                .sum();
            if omitted > 0 {
                row["truncated"] = true.into();
                results::record_omitted_hits(row, omitted);
            }
        }
        Self {
            workspace: set.workspace.clone(),
            home: set.home.clone(),
            owners: set.owners.clone(),
            coverage,
            truncated: set.truncated || !dropped.is_empty(),
            scope: set.scope.clone(),
            ownership: kept
                .iter()
                .map(|hit| {
                    HitOwnership(
                        hit.owner as u32,
                        hit.member_rank as u32,
                        hit.worktree_differs,
                    )
                })
                .collect(),
            entries: PackedEntries::pack(kept.iter().map(|hit| &hit.entry)),
        }
    }

    /// Decodes a stored payload and rejects entries without a recorded owner.
    pub(crate) fn decode(payload: &[u8]) -> Result<Self> {
        let set: Self = results::decode(payload)?;
        ensure!(
            set.owners.len() <= MAX_OWNERS
                && set.entries.len() <= results::MAX_HITS
                && set.ownership.len() == set.entries.len()
                && set
                    .ownership
                    .iter()
                    .all(|hit| (hit.0 as usize) < set.owners.len()),
            coded!(ResultUnavailable, "invalid workspace ownership")
        );
        Ok(set)
    }

    /// The set with only the hits in `window`, which `hits[0]` starts.
    pub(crate) fn into_window(self, id: &str, window: Range<usize>) -> Result<WorkspaceSet> {
        let entries = self.entries.window(id, window.clone())?;
        let hits = self.ownership[window]
            .iter()
            .zip(entries)
            .map(
                |(&HitOwnership(owner, member_rank, worktree_differs), entry)| OwnedEntry {
                    owner: owner as usize,
                    member_rank: member_rank as usize,
                    entry,
                    worktree_differs,
                },
            )
            .collect();
        Ok(WorkspaceSet {
            workspace: self.workspace,
            home: self.home,
            owners: self.owners,
            coverage: self.coverage,
            hits,
            truncated: self.truncated,
            scope: self.scope,
        })
    }

    /// The owner and entry at `index`, for audit records.
    pub(crate) fn owned_entry(
        &self,
        id: &str,
        index: usize,
    ) -> Option<(&MemberSnapshot, OwnedEntry)> {
        let &HitOwnership(owner, member_rank, worktree_differs) = self.ownership.get(index)?;
        let entry = self.entries.window(id, index..index + 1).ok()?.pop()?;
        let owned = OwnedEntry {
            owner: owner as usize,
            member_rank: member_rank as usize,
            entry,
            worktree_differs,
        };
        Some((self.owners.get(owned.owner)?, owned))
    }
}
