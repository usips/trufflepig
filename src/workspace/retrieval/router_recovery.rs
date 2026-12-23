//! One bounded current-source retry when a member's index owner was replaced.
use super::{WorkspaceQuery, member_fusion::MemberFusion, member_search::SearchedMember};
use crate::cli_errors::{ErrorCodeExt, replaced_executable};
use crate::workspace::{
    MemberRoot,
    stateless_queries::{RouterReplacementAnswer, eligible},
};
use anyhow::Result;
use tp_kernel::coded_error::{CodedError, ErrorCode};

struct RecoveryFailure {
    member: String,
    reason: String,
}

/// A query retries at most once, for the first member whose owner was replaced.
#[derive(Default)]
pub(super) struct RouterRecovery {
    attempted: bool,
    failure: Option<RecoveryFailure>,
}

impl RouterRecovery {
    /// The complete current-source page, when this member needed a retry and it
    /// covered everything.
    pub(super) fn attempt(
        &mut self,
        request: &WorkspaceQuery<'_>,
        member: &MemberRoot,
        searched: &SearchedMember,
        fallback: &mut impl FnMut(&WorkspaceQuery<'_>, &MemberRoot) -> Result<RouterReplacementAnswer>,
    ) -> Result<Option<String>> {
        let replaced_owner = searched.answer.as_ref().err().is_some_and(|error| {
            replaced_executable(error).is_some()
                || ErrorCode::RouterBinaryReplaced.is_named_in(error)
        });
        if self.attempted || !replaced_owner || !eligible(request.options) {
            return Ok(None);
        }
        self.attempted = true;
        let reason = match fallback(request, member) {
            Ok(_) if request.deadline.cancelled() => {
                anyhow::bail!(coded!(TimedOut, "query was cancelled"));
            }
            Ok(answer) if answer.complete => return Ok(Some(answer.output)),
            Ok(answer) => answer
                .incomplete_reason
                .unwrap_or_else(|| "current-source coverage incomplete".to_owned()),
            Err(error) if request.deadline.cancelled() => return Err(error),
            Err(error) => short_reason(&error),
        };
        self.failure = Some(RecoveryFailure {
            member: member.name().to_owned(),
            reason,
        });
        Ok(None)
    }

    /// Records a failed retry on the member's coverage row.
    pub(super) fn annotate(&self, fusion: &mut MemberFusion, member: &MemberRoot) {
        if let Some(failure) = &self.failure
            && failure.member == member.name()
        {
            fusion.annotate_router_recovery_failure(member.name(), &failure.reason);
        }
    }

    /// The error of a query no member answered after a failed retry.
    pub(super) fn unanswered(
        &self,
        request: &WorkspaceQuery<'_>,
        verb: &str,
    ) -> Option<anyhow::Error> {
        let RecoveryFailure { member, reason } = self.failure.as_ref()?;
        let code = if request.deadline.expired() {
            ErrorCode::TimedOut
        } else {
            ErrorCode::WorkspaceUnavailable
        };
        Some(
            CodedError::new(
                code,
                format!(
                    "no workspace member answered after bounded current-source recovery for {member}; \
                     absence=not_proven; recovery={reason}; rerun from the same checkout with `--no-cache` before `{verb}`"
                ),
            )
            .into(),
        )
    }
}

fn short_reason(error: &anyhow::Error) -> String {
    let reason = format!("{error:#}");
    let mut short: String = reason.chars().take(120).collect();
    if reason.chars().count() > 120 {
        short.push('…');
    }
    short
}
