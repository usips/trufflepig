use super::super::{
    DefIndex, DefinitionKind, ExtractionStatus, OccurrenceRole, Provenance, RelationshipKind,
    boxed_u32_slice, byte_u32,
};
use super::dm_candidates::{DmLookup, keyword, recover_signal_argument};
use super::{DmDefinition, DmEvidence, Extraction, MAX_FACTS, Occurrence, Relationship};
use std::collections::HashMap;

struct ResolveContext<'a> {
    result: &'a Extraction,
    definitions: &'a [DmDefinition],
    lookup: DmLookup<'a>,
    parents: &'a HashMap<String, String>,
    complete: bool,
    includes: bool,
    base_count: usize,
}

pub(super) fn resolve(
    result: &mut Extraction,
    definitions: &[DmDefinition],
    evidence: Vec<DmEvidence>,
    parents: &HashMap<String, String>,
    includes: bool,
) {
    let (occurrences, relationships, fact_limit) = {
        let context = ResolveContext {
            result,
            definitions,
            lookup: DmLookup::new(result, definitions),
            parents,
            complete: result.status == ExtractionStatus::Recovered,
            includes,
            base_count: result.definitions.len()
                + result.occurrences.len()
                + result.relationships.len(),
        };
        let mut occurrences = Vec::new();
        let mut relationships = Vec::new();
        let mut fact_limit = resolve_overrides(&context, &mut occurrences, &mut relationships);
        if !fact_limit {
            fact_limit = resolve_sites(&context, evidence, &mut occurrences, &mut relationships);
        }
        (occurrences, relationships, fact_limit)
    };
    result.occurrences.extend(occurrences);
    result.relationships.extend(relationships);
    if fact_limit {
        result.status = ExtractionStatus::RecoveredIncomplete;
    }
    if result.status != ExtractionStatus::Recovered {
        for occurrence in &mut result.occurrences {
            occurrence.target = None;
            occurrence
                .provenance
                .append_suffix(";incomplete-extraction");
        }
        for relationship in &mut result.relationships {
            relationship.target = None;
            relationship
                .provenance
                .append_suffix(";incomplete-extraction");
        }
    }
}

fn resolve_overrides(
    context: &ResolveContext<'_>,
    occurrences: &mut Vec<Occurrence>,
    relationships: &mut Vec<Relationship>,
) -> bool {
    let mut prior_procedures = HashMap::with_capacity(context.definitions.len());
    for (index, definition) in context.definitions.iter().enumerate() {
        if context.base_count + occurrences.len() + relationships.len() + 2 > MAX_FACTS {
            return true;
        }
        if !matches!(
            context.result.definitions[index].kind,
            DefinitionKind::Proc | DefinitionKind::Verb
        ) {
            continue;
        }
        if let Some(previous) = prior_procedures.insert(definition.path.as_str(), index) {
            let target = (context.complete
                && !context.includes
                && !definition.conditional
                && !context.definitions[previous].conditional)
                .then_some(previous)
                .and_then(DefIndex::from_usize);
            occurrences.push(Occurrence {
                name: context.result.definitions[index].name.clone(),
                start: byte_u32(definition.name_start),
                end: byte_u32(definition.name_end),
                role: OccurrenceRole::Override,
                target,
                candidates: Box::from([byte_u32(previous)]),
                provenance: Provenance::DmSameTypeOverrideOrder,
            });
            relationships.push(Relationship {
                source: byte_u32(index),
                target,
                kind: RelationshipKind::Override,
                evidence_start: byte_u32(definition.name_start),
                evidence_end: byte_u32(definition.name_end),
                provenance: Provenance::DmSameTypeOverrideOrder,
            });
        }
    }
    false
}

fn resolve_sites(
    context: &ResolveContext<'_>,
    evidence: Vec<DmEvidence>,
    occurrences: &mut Vec<Occurrence>,
    relationships: &mut Vec<Relationship>,
) -> bool {
    for site in evidence {
        let tokens = &site.tokens;
        for (position, token) in tokens.iter().enumerate() {
            if context.base_count + occurrences.len() + relationships.len() + 3 > MAX_FACTS {
                return true;
            }
            let next = tokens.get(position + 1).map(|t| t.text.as_str());
            if token.text == "."
                && next == Some(".")
                && tokens.get(position + 2).is_some_and(|t| t.text == "(")
            {
                if let Some(owner) = site.procedure {
                    resolve_parent_call(
                        context,
                        &site,
                        owner,
                        token.start,
                        tokens[position + 1].end,
                        occurrences,
                        relationships,
                    );
                }
                continue;
            }
            if !token.identifier() || keyword(&token.text) {
                continue;
            }
            resolve_identifier(context, &site, position, occurrences, relationships);
        }
    }
    false
}

fn resolve_parent_call(
    context: &ResolveContext<'_>,
    site: &DmEvidence,
    owner: usize,
    start: usize,
    end: usize,
    occurrences: &mut Vec<Occurrence>,
    relationships: &mut Vec<Relationship>,
) {
    let (candidates, truncated) = context.lookup.parent_candidates(
        owner,
        context.definitions,
        context.result,
        context.parents,
    );
    let target = candidates
        .last()
        .copied()
        .filter(|&i| {
            context.complete
                && !truncated
                && !context.includes
                && !site.conditional
                && !context.definitions[owner].conditional
                && !context.definitions[i].conditional
                && context.definitions[i].path == context.definitions[owner].path
                && i < owner
                && candidates
                    .iter()
                    .all(|&n| !context.definitions[n].conditional)
        })
        .and_then(DefIndex::from_usize);
    let base = if target.is_some() {
        Provenance::DmSameTypeOverrideOrder
    } else {
        Provenance::DmParentUnverified
    };
    let provenance = annotate_truncation(base, truncated);
    occurrences.push(Occurrence {
        name: "..".into(),
        start: byte_u32(start),
        end: byte_u32(end),
        role: OccurrenceRole::ParentCall,
        target,
        candidates: boxed_u32_slice(&candidates),
        provenance: provenance.clone(),
    });
    relationships.push(Relationship {
        source: byte_u32(owner),
        target,
        kind: RelationshipKind::ParentCall,
        evidence_start: byte_u32(start),
        evidence_end: byte_u32(end),
        provenance,
    });
}

fn resolve_identifier(
    context: &ResolveContext<'_>,
    site: &DmEvidence,
    position: usize,
    occurrences: &mut Vec<Occurrence>,
    relationships: &mut Vec<Relationship>,
) {
    let tokens = &site.tokens;
    let token = &tokens[position];
    let next = tokens.get(position + 1).map(|t| t.text.as_str());
    let previous = position
        .checked_sub(1)
        .and_then(|n| tokens.get(n))
        .map(|t| t.text.as_str());
    let (candidates, mut truncated) = context.lookup.candidates(&token.text);
    let binding =
        if context.complete && !site.conditional && !matches!(previous, Some("." | ":" | "/")) {
            let (binding, limited) = context.lookup.binding(
                site.procedure,
                &token.text,
                token.start,
                context.definitions,
            );
            truncated |= limited;
            binding
        } else {
            None
        }
        .and_then(DefIndex::from_usize);
    let call = next == Some("(");
    let signal = matches!(
        token.text.as_str(),
        "SEND_SIGNAL" | "RegisterSignal" | "UnregisterSignal"
    );
    let macro_reference = candidates
        .iter()
        .any(|&i| context.result.definitions[i].kind == DefinitionKind::Macro);
    let (role, rel_kind) = if signal {
        (OccurrenceRole::SignalCall, RelationshipKind::SignalCall)
    } else if call {
        (OccurrenceRole::Call, RelationshipKind::Call)
    } else if macro_reference {
        (
            OccurrenceRole::MacroReference,
            RelationshipKind::MacroReference,
        )
    } else {
        (OccurrenceRole::Reference, RelationshipKind::Reference)
    };
    let base = if binding.is_some() {
        Provenance::DmLexicalBinding
    } else if signal {
        Provenance::DmObservedSignalPattern
    } else {
        Provenance::DmNameCandidatesNoPreproc
    };
    let provenance = annotate_truncation(base, truncated);
    occurrences.push(Occurrence {
        name: token.text.as_str().into(),
        start: byte_u32(token.start),
        end: byte_u32(token.end),
        role,
        target: binding,
        candidates: boxed_u32_slice(&candidates),
        provenance: provenance.clone(),
    });
    if call && let Some(owner) = site.procedure {
        relationships.push(Relationship {
            source: byte_u32(owner),
            target: binding,
            kind: rel_kind,
            evidence_start: byte_u32(token.start),
            evidence_end: byte_u32(token.end),
            provenance,
        });
    }
    if signal {
        recover_signal_argument(occurrences, tokens, position);
    }
}

fn annotate_truncation(mut provenance: Provenance, truncated: bool) -> Provenance {
    if truncated {
        provenance.append_suffix(";candidates-truncated");
    }
    provenance
}
