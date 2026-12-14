//! Workspace repository identity probing, registration, and post-write sync.

use super::{
    BoardArguments, BoardError, BoardErrorCode, BoardHost, BoardOp, BoardResult, Duration,
    QueryDeadline, RequestContext, Result, lock_before, origin_request,
};
use tp_board_domain::board_actor::BoardActor;
use tp_board_domain::board_protocol::RepoRegistration;
use tp_board_store::BoardConfig;
use tp_kernel::coded_error::ErrorChain;

pub(super) struct RegistrationContext<'a> {
    pub(super) options: &'a BoardArguments,
    pub(super) context: &'a RequestContext,
    pub(super) config: &'a BoardConfig,
    pub(super) actor: &'a BoardActor,
    pub(super) deadline: &'a QueryDeadline,
}

impl BoardHost {
    pub(super) fn resolve_workspace_registration(
        &self,
        reg: &RegistrationContext<'_>,
        op: &BoardOp,
        warnings: &mut Vec<String>,
    ) -> Result<Option<RepoRegistration>> {
        let mut registration = self.probe_workspace_registration(reg, op, warnings);
        if let Some(proposed) = registration.clone() {
            if op.registers_workspace() {
                self.register_write_repo(reg, proposed, &mut registration, warnings)?;
            } else {
                self.resolve_read_repo_key(reg, &proposed, &mut registration, warnings)?;
            }
        }
        Ok(registration)
    }

    fn probe_workspace_registration(
        &self,
        reg: &RegistrationContext<'_>,
        op: &BoardOp,
        warnings: &mut Vec<String>,
    ) -> Option<RepoRegistration> {
        let probe = if (reg.options.board.all && matches!(op, BoardOp::Inbox { .. }))
            || matches!(
                op,
                BoardOp::LinkCommit { .. }
                    | BoardOp::UnlinkCommit { .. }
                    | BoardOp::Pending { .. }
                    | BoardOp::Receipt { .. }
                    | BoardOp::Bye
            ) {
            Ok(tp_board_store::repo_identity::RegistrationProbe {
                registration: None,
                warning: None,
                status: None,
            })
        } else {
            lock_before(
                &self.inner.registrations,
                reg.deadline,
                "repository identity",
            )
            .and_then(|mut cache| {
                cache
                    .register(
                        &reg.options.root,
                        &reg.actor.host,
                        op.plan_id(),
                        &reg.config.repos,
                        reg.deadline.cap(Duration::from_secs(5)),
                    )
                    .map_err(Into::into)
            })
        };
        match probe {
            Ok(probe) => {
                let diagnostic = if matches!(
                    op,
                    BoardOp::Show { .. } | BoardOp::Overview { .. } | BoardOp::Review { .. }
                ) {
                    probe.status
                } else {
                    probe.warning
                };
                if let Some(diagnostic) = diagnostic {
                    warnings.push(diagnostic);
                }
                probe.registration
            }
            Err(error) => {
                warnings.push(format!("repository registration: {}", ErrorChain(&error)));
                None
            }
        }
    }

    fn register_write_repo(
        &self,
        reg: &RegistrationContext<'_>,
        proposed: RepoRegistration,
        registration: &mut Option<RepoRegistration>,
        warnings: &mut Vec<String>,
    ) -> Result<()> {
        match self.handle_by(
            &origin_request(
                reg.context,
                reg.actor.clone(),
                BoardOp::RegisterRepo {
                    registration: Box::new(proposed),
                },
            ),
            reg.deadline,
        ) {
            Ok(reply) => match reply.result {
                BoardResult::Registered(effective) => *registration = Some(*effective),
                _ => warnings
                    .push("board_api_mismatch: unexpected repository registration reply".into()),
            },
            Err(error)
                if error.board_error().map(|error| error.code)
                    == Some(BoardErrorCode::InvalidOptions) =>
            {
                return Err(error);
            }
            Err(error) => warnings.push(format!("repository registration: {}", ErrorChain(&error))),
        }
        Ok(())
    }

    /// Reads use the durable identity without modifying registration rows.
    fn resolve_read_repo_key(
        &self,
        reg: &RegistrationContext<'_>,
        proposed: &RepoRegistration,
        registration: &mut Option<RepoRegistration>,
        warnings: &mut Vec<String>,
    ) -> Result<()> {
        match self.repositories(reg.actor, None, reg.deadline) {
            Ok(targets) => {
                if let Some(target) = targets.iter().find(|target| {
                    target.registration.common_dir == proposed.common_dir
                        && target.registration.host == proposed.host
                }) {
                    if let Some(configured) = &proposed.origin_override
                        && configured != &target.registration.repo_key
                    {
                        return Err(BoardError::new(
                            BoardErrorCode::InvalidOptions,
                            format!(
                                concat!(
                                    "origin override {configured} conflicts with ",
                                    "registered repository identity {}"
                                ),
                                target.registration.repo_key,
                                configured = configured
                            ),
                        )
                        .into());
                    }
                    if let Some(current) = registration {
                        current.repo_key = target.registration.repo_key.clone();
                    }
                }
            }
            Err(error) => warnings.push(format!(
                "repository identity lookup: {}",
                ErrorChain(&error)
            )),
        }
        Ok(())
    }

    pub(super) fn sync_post_write_registration(
        &self,
        reg: &RegistrationContext<'_>,
        mut registration: RepoRegistration,
        result: &BoardResult,
        warnings: &mut Vec<String>,
    ) {
        // New/proposal decisions reveal their plan only after the transaction.
        if registration.plan_id.is_none()
            && let BoardResult::Change(change) = result
        {
            registration.plan_id = change.plan;
        }
        if let Err(error) = self.handle_by(
            &origin_request(
                reg.context,
                reg.actor.clone(),
                BoardOp::RegisterRepo {
                    registration: Box::new(registration),
                },
            ),
            reg.deadline,
        ) {
            warnings.push(format!("repository registration: {}", ErrorChain(&error)));
        }
    }
}
