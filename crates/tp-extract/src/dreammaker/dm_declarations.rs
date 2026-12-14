use super::super::{DefinitionKind, OccurrenceRole, Provenance, RelationshipKind, byte_u32};
use super::{
    Definition, DmDefinition, DmEvidence, DmExtractState, DmLine, DmToken, Extraction, Occurrence,
    Relationship,
};

pub(super) fn handle_directive(state: &mut DmExtractState, line: &DmLine) {
    let tokens = &line.tokens;
    let directive = tokens.get(1).map(|t| t.text.as_str()).unwrap_or("");
    match directive {
        "if" | "ifdef" | "ifndef" => state.conditional_depth += 1,
        "endif" => state.conditional_depth = state.conditional_depth.saturating_sub(1),
        "include" => {
            state.includes = true;
            if let Some(path) = tokens.get(2) {
                state.result.occurrences.push(Occurrence {
                    name: path.text.trim_matches('"').into(),
                    start: byte_u32(path.start),
                    end: byte_u32(path.end),
                    role: OccurrenceRole::Include,
                    target: None,
                    candidates: Box::default(),
                    provenance: Provenance::DmInclude,
                });
            }
        }
        "define" => {
            if let Some(name) = tokens.get(2).filter(|t| t.identifier()) {
                add_definition(
                    &mut state.result,
                    &mut state.definitions,
                    name,
                    line.end,
                    DefinitionKind::Macro,
                    name.text.clone(),
                    None,
                    state.conditional_depth > 0,
                    None,
                );
            }
        }
        _ => {}
    }
    if matches!(directive, "if" | "ifdef" | "ifndef" | "define" | "undef") {
        state.evidence.push(DmEvidence {
            tokens: tokens
                .iter()
                .skip(2 + usize::from(directive == "define"))
                .cloned()
                .collect(),
            procedure: None,
            conditional: true,
        });
    }
}

pub(super) fn handle_parent_type(
    state: &mut DmExtractState,
    tokens: &[DmToken],
    conditional: bool,
) {
    let Some(eq) = tokens.iter().position(|t| t.text == "=") else {
        return;
    };
    let parent = tokens[eq + 1..]
        .iter()
        .take_while(|t| t.identifier() || t.text == "/")
        .map(|t| t.text.as_str())
        .collect::<String>();
    if parent.starts_with('/') {
        let parent_end = tokens[eq + 1..]
            .iter()
            .take_while(|t| t.identifier() || t.text == "/")
            .last()
            .map_or(tokens[eq + 1].end, |token| token.end);
        state.result.occurrences.push(Occurrence {
            name: parent.as_str().into(),
            start: byte_u32(tokens[eq + 1].start),
            end: byte_u32(parent_end),
            role: OccurrenceRole::ParentType,
            target: None,
            candidates: Box::default(),
            provenance: Provenance::DmExplicitParentTypeNoPreproc,
        });
        if let Some(owner) = state.frames.last().and_then(|frame| frame.definition) {
            state.result.relationships.push(Relationship {
                source: byte_u32(owner),
                target: None,
                kind: RelationshipKind::Inheritance,
                evidence_start: byte_u32(tokens[eq + 1].start),
                evidence_end: byte_u32(parent_end),
                provenance: Provenance::DmExplicitParentType,
            });
        }
        if !conditional {
            let base = state.frames.last().map(|f| f.path.as_str()).unwrap_or("");
            state.parents.insert(base.to_owned(), parent);
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal DreamMaker declaration builder passes borrowed extraction state"
)]
pub(super) fn add_definition(
    result: &mut Extraction,
    definitions: &mut Vec<DmDefinition>,
    token: &DmToken,
    end: usize,
    kind: DefinitionKind,
    path: String,
    container: Option<String>,
    conditional: bool,
    local_owner: Option<usize>,
) -> usize {
    let index = result.definitions.len();
    result.definitions.push(Definition {
        name: token.text.as_str().into(),
        kind,
        start: byte_u32(token.start),
        end: byte_u32(end),
        container: container.map(String::into_boxed_str),
    });
    definitions.push(DmDefinition {
        path,
        conditional,
        local_owner,
        scope_end: usize::MAX,
        name_start: token.start,
        name_end: token.end,
    });
    index
}

pub(super) fn declaration(
    tokens: &[DmToken],
    base: &str,
    in_proc: bool,
) -> Option<(String, usize, usize, DefinitionKind)> {
    let absolute = tokens.first()?.text == "/";
    let mut index = usize::from(absolute);
    let mut parts = Vec::with_capacity(8);
    loop {
        let token = tokens.get(index)?;
        if !token.identifier() {
            return None;
        }
        parts.push((token.text.as_str(), index));
        index += 1;
        if tokens.get(index).is_none_or(|t| t.text != "/") {
            break;
        }
        index += 1;
    }
    let next = tokens.get(index).map(|t| t.text.as_str());
    let variable = parts.iter().any(|(s, _)| *s == "var") || base.ends_with("/var");
    let namespace = parts
        .last()
        .is_some_and(|(s, _)| matches!(*s, "proc" | "verb" | "var"));
    let callable = next == Some("(");
    if in_proc && !variable {
        return None;
    }
    if !callable && !variable && !matches!(next, None | Some("{" | "}" | ";")) {
        return None;
    }
    if matches!(
        parts[0].0,
        "return"
            | "if"
            | "else"
            | "for"
            | "while"
            | "switch"
            | "break"
            | "continue"
            | "spawn"
            | "set"
    ) {
        return None;
    }
    let kind = if namespace {
        DefinitionKind::Namespace
    } else if variable {
        if in_proc {
            DefinitionKind::Binding
        } else {
            DefinitionKind::Field
        }
    } else if callable {
        if parts.iter().any(|(s, _)| *s == "verb") || base.ends_with("/verb") {
            DefinitionKind::Verb
        } else {
            DefinitionKind::Proc
        }
    } else {
        DefinitionKind::Type
    };
    let mut path = if absolute {
        String::new()
    } else {
        base.trim_end_matches("/proc")
            .trim_end_matches("/verb")
            .trim_end_matches("/var")
            .to_owned()
    };
    for (part, _) in &parts {
        if !namespace && matches!(*part, "proc" | "verb" | "var") {
            continue;
        }
        path.push('/');
        path.push_str(part);
    }
    Some((path, parts.last()?.1, index, kind))
}

pub(super) fn recover_parameters(
    result: &mut Extraction,
    definitions: &mut Vec<DmDefinition>,
    tokens: &[DmToken],
    open: usize,
    owner: usize,
    conditional: bool,
) {
    let Some(close) = tokens[open..]
        .iter()
        .position(|t| t.text == ")")
        .map(|n| n + open)
    else {
        return;
    };
    for parameter in tokens[open + 1..close].split(|t| t.text == ",") {
        let before_default = parameter.split(|t| t.text == "=").next().unwrap_or(&[]);
        if let Some(name) = before_default.iter().rev().find(|t| t.identifier()) {
            let path = format!("{}/{}", definitions[owner].path, name.text);
            add_definition(
                result,
                definitions,
                name,
                name.end,
                DefinitionKind::Parameter,
                path,
                Some(definitions[owner].path.clone()),
                conditional,
                Some(owner),
            );
        }
    }
}
