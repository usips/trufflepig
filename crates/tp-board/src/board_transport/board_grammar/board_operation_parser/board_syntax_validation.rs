//! Shared flag, word-count, recipient, and optional-text validation.
use crate::{board_grammar::BoardArguments, board_transport_error::Result};
use tp_board_domain::{board_actor::BoardRecipient, board_vocabulary::EntryText};
use tp_kernel::coded_error::CodedContext;

pub(super) fn check_flags(options: &BoardArguments, allowed: &[&str]) -> Result<()> {
    let board = &options.board;
    for (name, present) in [
        ("body", board.body.is_some()),
        ("to", board.to.is_some()),
        ("supersedes", board.supersedes.is_some()),
        ("board", board.board_scope.is_some()),
        ("plan", board.plan.is_some()),
        ("scope", board.scope.is_some()),
        ("section", board.section.is_some()),
        ("after", board.after.is_some()),
        ("through", board.through.is_some()),
        ("open", board.open),
        ("all", board.all),
        ("project", board.project.is_some()),
        ("resume", board.resume.is_some()),
        ("for", board.for_value.is_some()),
        ("role", board.worker_role.is_some()),
        ("model", board.model.is_some()),
        ("effort", board.effort.is_some()),
        ("worker", board.worker.is_some()),
        ("files", !board.files.is_empty()),
        ("head", board.head.is_some()),
        ("step", board.step.is_some()),
        ("tests", board.tests.is_some()),
        ("gate", !board.gates.is_empty()),
        ("eta", board.eta.is_some()),
        ("verdict", board.verdict.is_some()),
        (
            "text",
            board.board_text.is_some() || board.board_payload.is_some(),
        ),
        ("recent-calls", board.recent_calls.is_some()),
        ("wait", options.wait),
    ] {
        if present && !allowed.contains(&name) {
            let flag = if name == "text" { "board-text" } else { name };
            return Err(coded!(
                InvalidOptions,
                "--{flag} is not valid for this board command"
            )
            .into());
        }
    }
    Ok(())
}

pub(super) fn recipient(options: &BoardArguments) -> Result<Option<BoardRecipient>> {
    options
        .board
        .to
        .as_deref()
        .map(BoardRecipient::parse)
        .transpose()
        .map_err(Into::into)
}

pub(super) fn optional_text(value: &str) -> Result<Option<EntryText>> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        EntryText::new(value.to_owned())
            .map(Some)
            .map_err(Into::into)
    }
}

pub(super) fn word<'a>(options: &'a BoardArguments, index: usize, usage: &str) -> Result<&'a str> {
    options
        .words
        .get(index)
        .map(String::as_str)
        .with_coded_context(|| coded!(Usage, "{usage}"))
        .map_err(Into::into)
}

pub(super) fn fixed_words(
    options: &BoardArguments,
    minimum: usize,
    maximum: usize,
    usage: &str,
) -> Result<()> {
    if !(minimum..=maximum).contains(&options.words.len()) {
        return Err(coded!(Usage, "{usage}").into());
    }
    Ok(())
}
