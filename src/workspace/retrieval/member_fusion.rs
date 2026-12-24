//! Member answers become coverage rows and quota-bounded ranked lists that
//! interleave round-robin by member rank; raw scores are never compared.
use super::{
    member_coverage::{member_row, searched_row, short_reason},
    member_scope::{HomeOutcome, implicit_home_scope, widened_scope},
    member_search::{FoundMember, MemberAnswer, SearchedMember},
    timeout_without_member_answer,
};
use crate::cli_errors::{CodeDetailExt, ErrorCodeExt, is_index_warming};
use crate::workspace::{
    WorkspaceConfig,
    member_root::MemberRoot,
    result_cache::{OwnedEntry, WorkspaceSet},
};
use anyhow::{Result, ensure};
use tp_index::{
    results::{OMITTED_HITS_KEY, ResultEntry, record_omitted_hits},
    search,
    store::Store,
};
use tp_kernel::coded_error::{CodeDetail, CodedError, ErrorCode};

/// Workspace results as members answer, before interleaving.
pub(super) struct MemberFusion {
    set: WorkspaceSet,
    lists: Vec<std::vec::IntoIter<OwnedEntry>>,
    /// Per owner: its coverage row and, when reranking, its answering store.
    owner_rows: Vec<usize>,
    stores: Vec<Option<Store>>,
    /// Where the first timed-out member's deadline expired.
    first_timeout_phase: Option<&'static str>,
}

/// Home-member outcome flags passed to [`MemberFusion::settle_home_scope`].
#[derive(Clone, Copy, Debug)]
pub(super) struct HomeScopeInput<'a> {
    pub state: &'a str,
    pub resolved: bool,
    pub worktree: bool,
    /// A `file:` value names paths home has.
    pub own_paths: bool,
}

/// The interleaved result set with what the merged rerank needs per owner.
pub(super) struct FusedMembers {
    pub set: WorkspaceSet,
    /// `set.coverage` index of each owner's row.
    pub owner_rows: Vec<usize>,
    /// Each owner's answering store, present only when reranking.
    pub stores: Vec<Option<Store>>,
}

impl MemberFusion {
    pub fn new(config: &WorkspaceConfig, roots: &[MemberRoot]) -> Self {
        let home = roots.iter().find(|root| root.is_home);
        Self {
            set: WorkspaceSet {
                workspace: config.name.clone(),
                home: home.map(|root| root.name().to_owned()),
                owners: Vec::with_capacity(roots.len()),
                coverage: Vec::with_capacity(roots.len()),
                hits: Vec::new(),
                truncated: false,
                scope: None,
            },
            lists: Vec::with_capacity(roots.len()),
            owner_rows: Vec::with_capacity(roots.len()),
            stores: Vec::with_capacity(roots.len()),
            first_timeout_phase: None,
        }
    }

    /// Adds one member's answer under an equal share of the staging capacity
    /// among `members` queued members; returns the member's coverage state.
    pub fn admit(
        &mut self,
        member: &MemberRoot,
        searched: SearchedMember,
        members: usize,
    ) -> Result<&'static str> {
        let SearchedMember {
            answer,
            progress_source,
        } = searched;
        let (mut row, state) = match answer {
            Ok(MemberAnswer::Found(answer)) => {
                (self.admit_found(member, *answer, members)?, "searched")
            }
            Ok(MemberAnswer::NotSearched(reason)) => {
                // One command shows how; repeating it per member would crowd out hits.
                let repeated = self
                    .set
                    .coverage
                    .iter()
                    .any(|row| row["state"] == "not_searched");
                let short = reason.split_once("; ").map_or(&*reason, |(cause, _)| cause);
                self.leave_out(member, if repeated { short } else { &reason });
                return Ok("not_searched");
            }
            Ok(MemberAnswer::Warming(reason)) => {
                let mut row = member_row(member, "warming");
                if let Some(reason) = reason {
                    row["reason"] = reason.into();
                }
                (row, "warming")
            }
            Err(error) => {
                let state = if is_index_warming(&error) {
                    "warming"
                } else if ErrorCode::TimedOut.is_code_of(&error) {
                    "timed_out"
                } else {
                    "unavailable"
                };
                if state == "timed_out" && self.first_timeout_phase.is_none() {
                    let recheck = CodeDetail::CurrentSourceRecheck;
                    self.first_timeout_phase = Some(if recheck.is_anywhere_in(&error) {
                        "current_source_recheck"
                    } else {
                        "member_processing"
                    });
                }
                let mut row = member_row(member, state);
                if matches!(state, "unavailable" | "timed_out") {
                    row["reason"] = short_reason(&error).into();
                }
                (row, state)
            }
        };
        if let Some(source) = &progress_source {
            row["index_progress_source"] = serde_json::to_value(source)?;
        }
        self.set.coverage.push(row);
        Ok(state)
    }

    /// Records a member that a widened query did not search.
    pub fn leave_out(&mut self, member: &MemberRoot, reason: &str) {
        let mut row = member_row(member, "not_searched");
        row["reason"] = reason.into();
        self.set.coverage.push(row);
        self.set.truncated = true;
    }

    /// Records the scope of a query that widened past an empty home.
    pub fn settle_widened_scope(&mut self, other_members: usize, command: &str) {
        let unsearched: Vec<&str> = self
            .set
            .coverage
            .iter()
            .filter(|row| row["state"] != "searched")
            .filter_map(|row| row["member"].as_str())
            .collect();
        self.set.scope = Some(widened_scope(other_members, &unsearched, command));
        self.set.truncated |= !unsearched.is_empty();
    }

    /// Records why a failed member's bounded current-source retry did not answer.
    pub fn annotate_router_recovery_failure(&mut self, member: &str, reason: &str) {
        let Some(row) = self
            .set
            .coverage
            .iter_mut()
            .rev()
            .find(|row| row["member"] == member && row["state"] == "unavailable")
        else {
            return;
        };
        let original = row["reason"]
            .as_str()
            .unwrap_or("router_binary_replaced")
            .to_owned();
        let mut visible: String = original.chars().take(80).collect();
        if original.chars().count() > 80 {
            visible.push('…');
        }
        row["reason"] = format!("{visible}; --no-cache fallback incomplete").into();
        if !row["issues"].is_object() {
            row["issues"] = serde_json::json!({});
        }
        row["issues"]["router_fallback"] = serde_json::json!({
            "mode": "no_cache",
            "status": "incomplete",
            "reason": reason,
        });
    }

    fn admit_found(
        &mut self,
        member: &MemberRoot,
        answer: FoundMember,
        members: usize,
    ) -> Result<serde_json::Value> {
        let FoundMember {
            mut owner,
            found,
            fallback,
            store,
            own_paths: _,
        } = answer;
        // A member cannot reserve the full workspace staging capacity before others run.
        let hit_quota = tp_index::results::MAX_HITS / members;
        owner.coverage = found.coverage.clone();
        let owner_index = self.set.owners.len();
        let mut hits = found.hits;
        let over_quota: usize = hits
            .iter()
            .skip(hit_quota)
            .map(|hit| hit.repeats_usize().unwrap_or(1))
            .sum();
        hits.truncate(hit_quota);
        let entries: Vec<OwnedEntry> = hits
            .into_iter()
            .enumerate()
            .map(|(rank, hit)| OwnedEntry {
                owner: owner_index,
                member_rank: rank + 1,
                worktree_differs: hit.differs
                    || fallback.as_ref().is_some_and(|(_, d)| d.flags(&hit)),
                entry: ResultEntry::LiveSource(hit),
            })
            .collect();
        let truncated = found.truncated || over_quota > 0;
        let mut row = searched_row(
            member,
            owner.generation,
            entries.len(),
            truncated,
            &found.coverage,
        );
        if let Some(detail) = found.coverage.get("worktree_reextraction") {
            describe_worktree_reextraction(&mut row, detail);
        }
        if let Some((fallback, differing_files)) = &fallback {
            let differing = entries.iter().filter(|e| e.worktree_differs).count();
            fallback.describe(&mut row, differing_files, differing);
        }
        for key in search::REFERENCE_COVERAGE_KEYS
            .into_iter()
            .chain([OMITTED_HITS_KEY])
        {
            if let Some(value) = found.coverage.get(key) {
                row[key] = value.clone();
            }
        }
        record_omitted_hits(&mut row, over_quota);
        self.set.truncated |= truncated;
        self.set.owners.push(owner);
        self.owner_rows.push(self.set.coverage.len());
        self.stores.push(store);
        self.lists.push(entries.into_iter());
        Ok(row)
    }

    /// Records the implicit home scope after home answered; returns whether
    /// the query widens to the other members.
    pub fn settle_home_scope(
        &mut self,
        other_members: usize,
        home: HomeScopeInput<'_>,
        command: &str,
    ) -> bool {
        let home_hits = home.resolved || self.lists.first().is_some_and(|list| list.len() > 0);
        let incomplete_home = self.set.coverage.last().is_some_and(stopped_early);
        let outcome = if incomplete_home {
            HomeOutcome::Unanswered {
                state: "incomplete",
            }
        } else if self.lists.is_empty() {
            HomeOutcome::Unanswered { state: home.state }
        } else if home_hits {
            HomeOutcome::AnsweredWithHits
        } else if home.worktree {
            HomeOutcome::EmptyLinkedWorktree
        } else if home.own_paths {
            HomeOutcome::EmptyOwnPaths
        } else {
            HomeOutcome::EmptyPrimary
        };
        self.set.scope = implicit_home_scope(other_members, outcome, command);
        self.set.scope.is_none()
    }

    /// Fails an unanswerable query, then interleaves member ranks round-robin.
    pub fn interleave(
        mut self,
        map_miss: Option<CodedError>,
        implicit_home: bool,
    ) -> Result<FusedMembers> {
        if self.lists.iter().all(|list| list.len() == 0)
            && let Some(miss) = map_miss
        {
            anyhow::bail!(miss);
        }
        if let Some(error) = timeout_without_member_answer(
            self.set.owners.len(),
            &self.set.coverage,
            self.first_timeout_phase,
        ) {
            return Err(error);
        }
        // An unselected query whose home is not answering reports that on an empty page.
        ensure!(
            !self.set.owners.is_empty() || implicit_home,
            coded!(
                WorkspaceUnavailable,
                "no selected member has an available published index; inspect ws status or use --no-daemon"
            )
        );
        self.set
            .hits
            .reserve(self.lists.iter().map(|list| list.len()).sum());
        loop {
            let before = self.set.hits.len();
            for list in &mut self.lists {
                self.set.hits.extend(list.next());
            }
            if self.set.hits.len() == before {
                break;
            }
        }
        Ok(FusedMembers {
            set: self.set,
            owner_rows: self.owner_rows,
            stores: self.stores,
        })
    }
}

/// Whether a member answered without examining every file its query needed, so
/// an empty answer does not show that the member has no match.
pub(super) fn stopped_early(row: &serde_json::Value) -> bool {
    ["worktree_reextraction", "live_scan"]
        .iter()
        .any(|stage| row["issues"][stage]["status"] == "incomplete")
}

/// Marks a parent-fallback row partial and truncated with its re-extraction detail.
fn describe_worktree_reextraction(row: &mut serde_json::Value, detail: &serde_json::Value) {
    row["partial"] = true.into();
    row["truncated"] = true.into();
    if let Some(unsearched) = detail["unsearched_paths"].as_u64()
        && detail["unsearched_paths_exact"] == true
    {
        let known = row["unsearched"].as_u64().unwrap_or(0);
        row["unsearched"] = known.saturating_add(unsearched).into();
        if unsearched > 0 {
            if !row["unsearched_kinds"].is_array() {
                row["unsearched_kinds"] = serde_json::Value::Array(Vec::new());
            }
            if let Some(kinds) = row["unsearched_kinds"].as_array_mut()
                && !kinds.iter().any(|kind| kind == "worktree_reextraction")
            {
                kinds.push("worktree_reextraction".into());
            }
        }
    }
    row["issues"]["worktree_reextraction"] = detail.clone();
}
