//! Fair rank merging of independent published member snapshots. Phases:
//! [member search](member_search), round-robin [fusion](member_fusion), one
//! opt-in [rerank](fused_rerank) of the merged window, then page assembly.
mod fused_rerank;
mod inline_member_index;
mod member_coverage;
mod member_fusion;
pub(super) mod member_scope;
mod member_search;
mod router_recovery;
#[cfg(test)]
mod tests;
mod unanswered;

use super::{WorkspaceConfig, home_index::HomeIndexPolicy, result_cache::WorkspaceResults};
use crate::cli::{Arguments, search_recovery::RetryScope};
use crate::workspace::MemberRoot;
use crate::workspace::workspace_discovery::WorkspaceMembers;
use anyhow::Result;
use member_fusion::MemberFusion;
use member_scope::{Scope, scope};
use member_search::{MemberAnswer, MemberCommand, MemberRole, SearchedMember, search_member};
use router_recovery::RouterRecovery;
use std::{path::Path, time::Duration};
use tp_index::semantic_runtime::SemanticSession;
use tp_kernel::{coded_error::CodedError, request_context::RequestContext};
use tp_runtime::{output::OutputBudget, query_deadline::QueryDeadline};

/// One workspace retrieval command (`search`, `refs`, or `map`) and where it
/// reads and persists results.
pub(super) struct WorkspaceQuery<'a> {
    pub config: &'a WorkspaceConfig,
    /// Workspace cache: result sets, query vectors, and the rerank identity.
    pub cache: &'a Path,
    pub results: &'a WorkspaceResults,
    pub options: &'a Arguments,
    pub context: &'a RequestContext,
    pub deadline: QueryDeadline,
    pub policy: HomeIndexPolicy,
}

/// Time all members added by widening share; those left when it ends are named.
const WIDENING_LIMIT: Duration = Duration::from_secs(3);

impl WorkspaceQuery<'_> {
    fn with_deadline(&self, deadline: QueryDeadline) -> Self {
        Self { deadline, ..*self }
    }
}

/// Runs a workspace query: `--no-daemon` indexes members inline; otherwise
/// members answer from published indexes ([`HomeIndexPolicy::for_search`]).
pub(super) fn search(
    config: &WorkspaceConfig,
    cache: &Path,
    results: &WorkspaceResults,
    options: &Arguments,
    context: &RequestContext,
    session: &mut SemanticSession,
    deadline: QueryDeadline,
) -> Result<String> {
    let request = WorkspaceQuery {
        config,
        cache,
        results,
        options,
        context,
        deadline,
        policy: HomeIndexPolicy::for_search(options.no_daemon),
    };
    search_with_policy(&request, session)
}

pub(super) fn search_with_policy(
    request: &WorkspaceQuery,
    session: &mut SemanticSession,
) -> Result<String> {
    search_with_policy_using(request, session, search_member, |request, member| {
        super::stateless_queries::run_after_router_replacement(
            request.config,
            request.options,
            &request.deadline,
            member,
        )
    })
}

fn search_with_policy_using<SearchMember, RouterFallback>(
    request: &WorkspaceQuery,
    session: &mut SemanticSession,
    mut search_member: SearchMember,
    mut router_fallback: RouterFallback,
) -> Result<String>
where
    SearchMember: FnMut(
        &WorkspaceQuery<'_>,
        &MemberCommand<'_>,
        &MemberRoot,
        MemberRole,
        &mut Option<CodedError>,
    ) -> Result<SearchedMember>,
    RouterFallback: FnMut(
        &WorkspaceQuery<'_>,
        &MemberRoot,
    ) -> Result<super::stateless_queries::RouterReplacementAnswer>,
{
    let invocation_root = request.options.root.canonicalize()?;
    let roots = request.config.member_roots(&invocation_root)?;
    let Scope {
        members: mut queue,
        words,
        implicit_home,
    } = scope(&roots, request.options)?;
    let command = MemberCommand::prepare(request, &words, invocation_root, session)?;
    let mut fusion = MemberFusion::new(request.config, &roots);
    let mut map_miss = None;
    let mut position = 0;
    let mut recovery = RouterRecovery::default();
    let mut answered_members = 0;
    let mut widened: Option<WorkspaceQuery<'_>> = None;
    while position < queue.len() {
        let index = queue[position];
        position += 1;
        let member = &roots[index];
        if let Some(limited) = &widened
            && limited.deadline.time_expired()
        {
            fusion.leave_out(member, "widening time limit reached");
            continue;
        }
        let role = match (position, &widened) {
            (1, _) => MemberRole::First,
            (_, Some(_)) => MemberRole::Widened,
            _ => MemberRole::Selected,
        };
        let request = widened.as_ref().unwrap_or(request);
        let searched = search_member(request, &command, member, role, &mut map_miss)?;
        let own_paths =
            matches!(&searched.answer, Ok(MemberAnswer::Found(found)) if found.own_paths);
        if let Some(output) = recovery.attempt(request, member, &searched, &mut router_fallback)? {
            return Ok(output);
        }
        let state = fusion.admit(member, searched, queue.len())?;
        if state == "searched" {
            answered_members += 1;
        }
        recovery.annotate(&mut fusion, member);
        // A map whose path home resolved is answered there, even by an empty outline.
        let resolved_map = command.verb == "map" && state == "searched" && map_miss.is_none();
        if implicit_home
            && position == 1
            && fusion.settle_home_scope(
                roots.len() - 1,
                member_fusion::HomeScopeInput {
                    state,
                    resolved: resolved_map,
                    worktree: member.worktree.is_some(),
                    own_paths,
                },
                request.options,
            )
        {
            widened = Some(request.with_deadline(request.deadline.capped(WIDENING_LIMIT)));
            queue.extend((0..roots.len()).filter(|&i| i != index));
        }
    }
    if widened.is_some() {
        fusion.settle_widened_scope(roots.len() - 1, command.verb);
    }
    if answered_members == 0
        && let Some(error) = recovery.unanswered(request, command.verb)
    {
        return Err(error);
    }
    let mut fused = fusion.interleave(map_miss, implicit_home)?;
    if command.rerank {
        fused_rerank::rerank_once(&mut fused, request, &command, &*session);
    }
    let retry_scope = if widened.is_some() {
        RetryScope::Widened
    } else if implicit_home {
        RetryScope::ImplicitHome
    } else {
        RetryScope::Original
    };
    first_page(request, fused.set, retry_scope)
}

fn first_page(
    request: &WorkspaceQuery,
    set: super::result_cache::WorkspaceSet,
    retry_scope: RetryScope,
) -> Result<String> {
    let incomplete_miss = set.incomplete_miss(set.hits.len());
    let id = request.results.save(set)?;
    let options = request.options;
    let budget = OutputBudget::new(options.budget)?.with_format(options.output_format());
    let page = request.results.page(&id, 0, options.limit, &budget)?;
    if incomplete_miss {
        return retry_scope.suggest(options, &budget, page);
    }
    Ok(page)
}

fn timeout_without_member_answer(
    answered_members: usize,
    coverage: &[serde_json::Value],
    phase: Option<&'static str>,
) -> Option<anyhow::Error> {
    if answered_members > 0 {
        return None;
    }
    let timed_out = coverage
        .iter()
        .find(|member| member["state"] == "timed_out")?;
    let member = timed_out["member"].as_str().unwrap_or("unknown");
    let reason = timed_out["reason"]
        .as_str()
        .unwrap_or("query deadline expired");
    let phase = phase.unwrap_or("member_processing");
    let mut details = serde_json::json!({
        "absence": "not_proven",
        "fallback": "show path:FILE",
        "member": member,
        "phase": phase,
        "reason": reason,
    });
    if let Some(root) = timed_out["root"].as_str() {
        details["root"] = root.into();
    }
    Some(anyhow::anyhow!(coded!(
        TimedOut,
        "query deadline expired before any member answered; details={details}"
    )))
}
