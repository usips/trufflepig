//! Conservative DreamMaker recovery over original bytes; no preprocessor execution.
//! Definitions and evidence are recovered facts, with conditional resolution disabled.

mod dm_candidates;
mod dm_declarations;
mod dm_lex;
mod dm_resolve;
#[cfg(test)]
mod tests;

use super::{
    Definition, DefinitionKind, Extraction, ExtractionStatus, Occurrence, Relationship,
    SourceLanguage, byte_u32,
};
use dm_declarations::{
    add_definition, declaration, handle_directive, handle_parent_type, recover_parameters,
};
use dm_lex::{DmLine, DmToken, tokenize};
use std::collections::HashMap;

const MAX_FACTS: usize = 50_000;
const MAX_CANDIDATES: usize = 64;

pub(super) struct DmDefinition {
    path: String,
    conditional: bool,
    local_owner: Option<usize>,
    scope_end: usize,
    name_start: usize,
    name_end: usize,
}

pub(super) struct DmFrame {
    path: String,
    indent: usize,
    brace: Option<usize>,
    definition: Option<usize>,
    procedure: Option<usize>,
}

pub(super) struct DmEvidence {
    tokens: Vec<DmToken>,
    procedure: Option<usize>,
    conditional: bool,
}

pub(super) struct DmExtractState {
    result: Extraction,
    definitions: Vec<DmDefinition>,
    frames: Vec<DmFrame>,
    evidence: Vec<DmEvidence>,
    parents: HashMap<String, String>,
    bindings: Vec<(usize, usize, usize)>,
    braces: usize,
    conditional_depth: usize,
    includes: bool,
}

pub(super) fn extract(source: &[u8]) -> Extraction {
    let (lines, complete) = tokenize(source);
    let mut state = DmExtractState {
        result: Extraction {
            language: SourceLanguage::DreamMaker,
            status: if complete {
                ExtractionStatus::Recovered
            } else {
                ExtractionStatus::RecoveredIncomplete
            },
            ..Extraction::default()
        },
        definitions: Vec::new(),
        frames: Vec::new(),
        evidence: Vec::with_capacity(lines.len()),
        parents: HashMap::new(),
        bindings: Vec::new(),
        braces: 0,
        conditional_depth: 0,
        includes: false,
    };
    for line in &lines {
        if !process_line(&mut state, line) {
            break;
        }
    }
    while !state.frames.is_empty() {
        close_frame(&mut state.frames, &mut state.result, source.len());
    }
    if state.conditional_depth > 0 {
        state.result.status = ExtractionStatus::RecoveredIncomplete;
    }
    dm_resolve::resolve(
        &mut state.result,
        &state.definitions,
        state.evidence,
        &state.parents,
        state.includes,
    );
    state.result
}

fn process_line(state: &mut DmExtractState, line: &DmLine) -> bool {
    let tokens = &line.tokens;
    if tokens.is_empty() {
        return true;
    }
    // A header can add parameters, so reserve its entire token count.
    if state.result.definitions.len()
        + state.result.occurrences.len()
        + state.result.relationships.len()
        + tokens.len()
        + 2
        > MAX_FACTS
    {
        state.result.status = ExtractionStatus::RecoveredIncomplete;
        return false;
    }
    let closing = tokens.iter().take_while(|t| t.text == "}").count();
    let effective_braces = state.braces.saturating_sub(closing);
    while state
        .bindings
        .last()
        .is_some_and(|(_, indent, depth)| line.indent < *indent || effective_braces < *depth)
    {
        if let Some((index, _, _)) = state.bindings.pop() {
            state.definitions[index].scope_end = tokens[0].start;
        }
    }
    if tokens[0].text == "#" {
        handle_directive(state, line);
        return true;
    }
    while state.frames.last().is_some_and(|frame| match frame.brace {
        Some(depth) => effective_braces < depth,
        None => line.indent <= frame.indent,
    }) {
        close_frame(&mut state.frames, &mut state.result, tokens[0].start);
    }
    let procedure = state.frames.iter().rev().find_map(|f| f.procedure);
    let conditional = state.conditional_depth > 0;
    if procedure.is_none() && tokens[0].text == "parent_type" {
        handle_parent_type(state, tokens, conditional);
    } else {
        let parsed = {
            let base = state.frames.last().map(|f| f.path.as_str()).unwrap_or("");
            declaration(tokens, base, procedure.is_some())
        };
        if let Some((path, name_index, path_end, kind)) = parsed {
            handle_declaration(
                state,
                line,
                path,
                name_index,
                path_end,
                kind,
                procedure,
                conditional,
            );
        } else {
            state.evidence.push(DmEvidence {
                tokens: line.tokens.clone(),
                procedure,
                conditional,
            });
        }
    }
    for token in tokens {
        if token.text == "{" {
            state.braces += 1;
        }
        if token.text == "}" {
            state.braces = state.braces.saturating_sub(1);
        }
    }
    true
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal DreamMaker declaration state update"
)]
fn handle_declaration(
    state: &mut DmExtractState,
    line: &DmLine,
    path: String,
    name_index: usize,
    path_end: usize,
    kind: DefinitionKind,
    procedure: Option<usize>,
    conditional: bool,
) {
    let tokens = &line.tokens;
    let container = path
        .rsplit_once('/')
        .map(|(parent, _)| parent.to_owned())
        .filter(|s| !s.is_empty());
    let local = (kind == DefinitionKind::Binding)
        .then_some(procedure)
        .flatten();
    let index = add_definition(
        &mut state.result,
        &mut state.definitions,
        &tokens[name_index],
        line.end,
        kind,
        path.clone(),
        container,
        conditional,
        local,
    );
    state.result.definitions[index].start = byte_u32(tokens[0].start);
    if kind == DefinitionKind::Binding {
        state.bindings.push((index, line.indent, state.braces));
    }
    if matches!(kind, DefinitionKind::Proc | DefinitionKind::Verb) {
        push_frame_if_open(state, path, line.indent, tokens, index, Some(index));
        recover_parameters(
            &mut state.result,
            &mut state.definitions,
            tokens,
            path_end,
            index,
            conditional,
        );
        let tail = tokens
            .iter()
            .position(|t| t.text == ")")
            .map_or(tokens.len(), |n| n + 1);
        state.evidence.push(DmEvidence {
            tokens: tokens[tail..].to_vec(),
            procedure: Some(index),
            conditional,
        });
    } else if matches!(kind, DefinitionKind::Type | DefinitionKind::Namespace) {
        push_frame_if_open(state, path, line.indent, tokens, index, None);
    } else {
        state.evidence.push(DmEvidence {
            tokens: tokens[path_end..].to_vec(),
            procedure,
            conditional,
        });
    }
}

fn push_frame_if_open(
    state: &mut DmExtractState,
    path: String,
    indent: usize,
    tokens: &[DmToken],
    index: usize,
    procedure: Option<usize>,
) {
    let open = tokens.iter().filter(|t| t.text == "{").count();
    let close = tokens.iter().filter(|t| t.text == "}").count();
    if open == 0 || open > close {
        state.frames.push(DmFrame {
            path,
            indent,
            brace: (open > 0).then_some(state.braces + 1),
            definition: Some(index),
            procedure,
        });
    }
}

fn close_frame(frames: &mut Vec<DmFrame>, result: &mut Extraction, end: usize) {
    if let Some(index) = frames.pop().and_then(|frame| frame.definition) {
        result.definitions[index].end = byte_u32(end);
    }
}
