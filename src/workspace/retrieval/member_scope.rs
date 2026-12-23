//! Which members a query searches, from its selectors and the home member.
use crate::cli_errors::CodedContext;
use crate::{cli::Arguments, workspace::member_root::MemberRoot};
use anyhow::{Result, ensure};

/// Members to search. Without a selector, only the home member is searched when
/// one exists (`implicit_home`); `search` widens to all members when home has no
/// hits, but never while home itself is warming or unavailable.
pub(in crate::workspace) struct Scope {
    pub members: Vec<usize>,
    pub words: Vec<String>,
    pub implicit_home: bool,
}

pub(in crate::workspace) fn scope(roots: &[MemberRoot], options: &Arguments) -> Result<Scope> {
    let mut selection = options.member.clone().map(|m| format!("in:{m}"));
    let mut words = Vec::with_capacity(options.words.len());
    for argument in &options.words {
        let mut remaining = String::new();
        for chunk in argument.split_inclusive(char::is_whitespace) {
            let word = chunk.trim_end();
            if word.starts_with("in:") || matches!(word, "ws:home" | "ws:all") {
                ensure!(
                    selection.as_ref().is_none_or(|old| old == word),
                    coded!(InvalidScope, "conflicting workspace selectors")
                );
                selection = Some(word.to_owned());
            } else {
                remaining.push_str(chunk);
            }
        }
        if !remaining.trim().is_empty() {
            words.push(remaining.trim_end().to_owned());
        }
    }
    let home = roots
        .iter()
        .find(|root| root.is_home)
        .map(|root| root.name());
    let implicit_home = selection.is_none() && home.is_some();
    let selected = match selection.as_deref() {
        Some("ws:home") => {
            Some(home.with_coded_context(|| coded!(MemberRequired, "ws:home has no home member"))?)
        }
        Some("ws:all") => None,
        None => home,
        Some(s) => Some(s.strip_prefix("in:").unwrap_or(s)),
    };
    if let Some(name) = selected {
        ensure!(
            roots.iter().any(|m| m.name() == name),
            crate::workspace::unknown_member(
                name,
                &roots.iter().map(MemberRoot::name).collect::<Vec<_>>()
            )
        );
    }
    let mut members: Vec<_> = roots
        .iter()
        .enumerate()
        .filter(|(_, m)| selected.is_none_or(|n| m.name() == n))
        .map(|(i, _)| i)
        .collect();
    members.sort_by_key(|&i| (Some(roots[i].name()) != home, roots[i].name()));
    Ok(Scope {
        members,
        words,
        implicit_home,
    })
}

/// Outcome of querying the implicit home member before widening.
#[derive(Clone, Copy, Debug)]
pub(super) enum HomeOutcome<'a> {
    Unanswered { state: &'a str },
    EmptyLinkedWorktree,
    EmptyPrimary,
    AnsweredWithHits,
}

/// Scope of an unselected query after the home member ran, and whether to widen:
/// `home`, `home (ws:all adds N members)`, `all (no home hits)` (widens), or,
/// when home did not answer or is a linked worktree,
/// `home (STATE; ws:all searches N members)`.
pub(super) fn implicit_home_scope(others: usize, outcome: HomeOutcome<'_>) -> (String, bool) {
    let plural = if others == 1 { "" } else { "s" };
    if others == 0 {
        return ("home".to_owned(), false);
    }
    match outcome {
        HomeOutcome::Unanswered { state } => {
            let state = state.replace('_', " ");
            (
                format!("home ({state}; ws:all searches {others} member{plural})"),
                false,
            )
        }
        HomeOutcome::EmptyLinkedWorktree => (
            format!("home (linked worktree; ws:all searches {others} member{plural})"),
            false,
        ),
        HomeOutcome::EmptyPrimary => ("all (no home hits)".to_owned(), true),
        HomeOutcome::AnsweredWithHits => {
            (format!("home (ws:all adds {others} member{plural})"), false)
        }
    }
}
