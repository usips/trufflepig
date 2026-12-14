//! Backend request runs: CLI commands onto the board host.
mod host_done;
mod host_registration;
mod host_review;
#[cfg(test)]
mod tests;
use super::super::{
    BoardHost,
    board_wait::{inbox_has_events, waiter_transient},
    board_writer::{BoardHostBackendAccess, check_deadline, lock_before},
};
use super::scope_read_repo_key;
use crate::{
    board_grammar::{self, BoardArguments, BoardCommand},
    board_render::{render_cli_reply, render_reply},
    board_transport_error::Result,
};
use host_registration::RegistrationContext;
use std::time::Duration;
use tp_board_domain::board_actor::BoardActor;
use tp_board_domain::board_protocol::{
    AgentClaims, BoardError, BoardErrorCode, BoardOp, BoardReply, BoardRequest, BoardResult,
    CommitLinkResult, ReadScope, RepoRegistration,
};
use tp_board_store::BoardConfig;
use tp_kernel::coded_error::CodedContext;
use tp_kernel::request_context::RequestContext;
use tp_runtime::{
    output::OutputBudget,
    query_deadline::{QUERY_DEADLINE, QueryDeadline},
};

impl BoardHost {
    pub fn select_project_scope(
        &self,
        op: &mut BoardOp,
        selector: &str,
        actor_host: &str,
        deadline: &QueryDeadline,
    ) -> Result<()> {
        tp_board_store::board_projects::validate_scope_selection(op)?;
        let projects = self.projects(actor_host, deadline)?;
        tp_board_store::board_projects::select_scope(op, selector, &projects).map_err(Into::into)
    }

    /// Dispatches concrete reads and writes, holding the writer only for backend work.
    pub fn run(
        &self,
        options: &BoardArguments,
        context: &RequestContext,
        deadline: QueryDeadline,
    ) -> Result<String> {
        check_deadline(&deadline)?;
        let command = board_grammar::parse(options, None)?;
        let deadline = local_read_deadline(&command, deadline);
        if matches!(&command, BoardCommand::Web { .. }) {
            return Err(coded!(InvalidOptions, "board web must run on the client").into());
        }
        let config = self.config()?;
        let actor = config.actor(context.client.as_deref(), context.session.as_deref())?;
        let budget = OutputBudget::new(options.budget)?.with_format(options.output_format());
        let BoardCommand::Op(op) = command else {
            return self.run_ingest(&config, &actor, &budget, &deadline);
        };
        let mut warnings = Vec::new();
        let register_write = op.registers_workspace();
        let reg_ctx = RegistrationContext {
            options,
            context,
            config: &config,
            actor: &actor,
            deadline: &deadline,
        };
        let registration = self.resolve_workspace_registration(&reg_ctx, &op, &mut warnings)?;
        let request = self.prepare_op_request(
            options,
            context,
            actor.clone(),
            *op,
            registration.as_ref(),
            &deadline,
        )?;
        if let BoardOp::Review { base, agent } = &request.op {
            return self.run_review(
                &request,
                *base,
                agent.as_ref(),
                &budget,
                &deadline,
                warnings,
            );
        }
        let mut reply = if options.wait && matches!(&request.op, BoardOp::Inbox { .. }) {
            self.wait_inbox(&request, &deadline)?
        } else {
            self.handle_by(&request, &deadline)?
        };
        if let Some(registration) = registration.filter(|_| register_write) {
            self.sync_post_write_registration(&reg_ctx, registration, &reply.result, &mut warnings);
        }
        reply.warnings.extend(warnings);
        let rendered = render_cli_reply(&reply, &budget, options.board.project.as_deref())?;
        if matches!(&request.op, BoardOp::Inbox { after: None, .. })
            && let Some(rendered_through) = rendered.acknowledge_seq
            && let Err(error) = self.handle_by(
                &origin_request(
                    context,
                    actor,
                    BoardOp::AcknowledgeInbox { rendered_through },
                ),
                &deadline,
            )
            && !(options.wait && !inbox_has_events(&reply) && waiter_transient(&error))
        {
            return Err(error);
        }
        Ok(rendered.text)
    }

    fn run_ingest(
        &self,
        config: &BoardConfig,
        actor: &BoardActor,
        budget: &OutputBudget,
        deadline: &QueryDeadline,
    ) -> Result<String> {
        let scan_deadline =
            deadline.capped(deadline.remaining().saturating_sub(Duration::from_secs(2)));
        let (targets, report) = self.ingest(actor, None, &scan_deadline)?;
        let mut reply = BoardReply::new(
            format!("local:{}", config.db_path.display()),
            BoardResult::CommitsLinked(Box::new(CommitLinkResult {
                inserted: report.inserted,
                unknown_plans: report.unknown_plans,
                unknown_tasks: report.unknown_tasks,
                unknown_workers: report.unknown_workers,
            })),
        );
        reply.warnings = report.errors;
        let _ = targets;
        Ok(render_reply(&reply, budget)?.text)
    }

    fn prepare_op_request(
        &self,
        options: &BoardArguments,
        context: &RequestContext,
        actor: BoardActor,
        mut op: BoardOp,
        registration: Option<&RepoRegistration>,
        deadline: &QueryDeadline,
    ) -> Result<BoardRequest> {
        if let BoardOp::Feedback { metadata, .. } = &mut op {
            if let Some(registration) = registration {
                metadata.repo_key = Some(registration.repo_key.clone());
            }
            crate::enrich_feedback_cwd(
                metadata,
                &options.root,
                deadline.cap(Duration::from_secs(2)),
            );
        }
        if let Some(selector) = options.board.project.as_deref()
            && !self.validate_done_project(&op, selector, &actor.host, deadline)?
        {
            if selector == "unscoped" {
                *op.read_scope_mut().with_coded_context(|| {
                    coded!(InvalidOptions, "--project requires a scoped read")
                })? = ReadScope::Unscoped;
            } else {
                self.select_project_scope(&mut op, selector, &actor.host, deadline)?;
            }
        }
        scope_read_repo_key(&mut op, registration, options.board.all);
        let mut request = origin_request(context, actor, op);
        if options.board.agent_model.is_some() || options.board.agent_effort.is_some() {
            request.claims = Some(AgentClaims {
                model: options.board.agent_model.clone(),
                effort: options.board.agent_effort.clone(),
            });
        }
        request.validate()?;
        Ok(request)
    }
}

fn local_read_deadline(command: &BoardCommand, deadline: QueryDeadline) -> QueryDeadline {
    match command {
        BoardCommand::Op(op) if op.is_read_only() => deadline.capped(QUERY_DEADLINE),
        _ => deadline,
    }
}

fn origin_request(context: &RequestContext, actor: BoardActor, op: BoardOp) -> BoardRequest {
    let mut request = BoardRequest::new(actor, op);
    request.origin = context.origin.clone();
    request
}
