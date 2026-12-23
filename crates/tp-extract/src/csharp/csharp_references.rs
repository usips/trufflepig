use std::collections::HashMap;
use std::ops::Range;

use tree_sitter::Node;

use super::super::ancestor_path::SyntaxSite;
use super::super::binding_index::BindingIndex;
use super::super::bindings::text;
use super::super::{
    DefIndex, Extraction, ExtractionStatus, Occurrence, OccurrenceRole, Provenance, Relationship,
    RelationshipKind, boxed_u32_slice, byte_u32,
};

/// Per-depth memo of [`TypeFields::contains`] for the chain being walked.
#[derive(Default)]
pub(super) struct TypeFields {
    known: Vec<TypeFieldEntry>,
}

struct TypeFieldEntry {
    node: usize,
    in_type_field: bool,
}

pub(super) fn observe(
    site: &SyntaxSite<'_, '_>,
    source: &[u8],
    bindings: &BindingIndex,
    declarations: &[Range<usize>],
    owners: &HashMap<usize, usize>,
    fields: &mut TypeFields,
    result: &mut Extraction,
) {
    let node = site.node;
    let insertion = declarations.partition_point(|range| range.start <= node.start_byte());
    if insertion > 0 && node.end_byte() <= declarations[insertion - 1].end {
        return;
    }
    if site.is_within(&["comment"]) {
        return;
    }
    let inherited = site.is_within(&["base_list", "record_base"]);
    let import = site.is_within(&["using_directive", "extern_alias_directive"]);
    let call = call_name(site);
    let role = if import {
        OccurrenceRole::Import
    } else if call {
        OccurrenceRole::Call
    } else if inherited || type_reference(site, fields) {
        OccurrenceRole::Type
    } else {
        OccurrenceRole::Read
    };
    let name = text(node, source);
    if name.is_empty() {
        return;
    }
    let qualified = site.is_within(&[
        "qualified_name",
        "alias_qualified_name",
        "member_access_expression",
        "member_binding_expression",
    ]);
    let namespace = if role == OccurrenceRole::Type { 2 } else { 1 };
    let (mut target, candidates, limited) = bindings.resolve(name, site, namespace);
    if qualified || inherited || import || result.status != ExtractionStatus::Complete {
        target = None;
    }
    let target = target.and_then(DefIndex::from_usize);
    let provenance = if inherited {
        Provenance::UnresolvedInheritance
    } else if target.is_some() {
        if call {
            Provenance::DirectLexicalCall
        } else {
            Provenance::LexicalBinding
        }
    } else if limited {
        Provenance::CandidateNameTruncated
    } else if candidates.is_empty() {
        Provenance::ObservedSyntax
    } else {
        Provenance::CandidateName
    };
    if call
        && let Some(source_definition) = site
            .ancestors()
            .find_map(|ancestor| owners.get(&ancestor.start_byte()))
    {
        result.relationships.push(Relationship {
            source: byte_u32(*source_definition),
            target,
            kind: RelationshipKind::Calls,
            evidence_start: byte_u32(node.start_byte()),
            evidence_end: byte_u32(node.end_byte()),
            provenance: provenance.clone(),
        });
    }
    result.occurrences.push(Occurrence {
        name: name.into(),
        start: byte_u32(node.start_byte()),
        end: byte_u32(node.end_byte()),
        role,
        target,
        candidates: if target.is_some() {
            Box::default()
        } else {
            boxed_u32_slice(&candidates)
        },
        provenance,
    });
}

fn call_name(site: &SyntaxSite<'_, '_>) -> bool {
    site.ancestors()
        .find(|ancestor| ancestor.kind() == "invocation_expression")
        .and_then(|invocation| invocation.child_by_field_name("function"))
        .and_then(terminal_name)
        .is_some_and(|name| name.id() == site.node.id())
}

fn type_reference(site: &SyntaxSite<'_, '_>, fields: &mut TypeFields) -> bool {
    site.is_within(&[
        "type_pattern",
        "type_parameter_constraint",
        "type_argument_list",
    ]) || fields.contains(site)
}

impl TypeFields {
    /// Whether the site or an ancestor fills its parent's `type` or `returns` field.
    fn contains(&mut self, site: &SyntaxSite<'_, '_>) -> bool {
        let shared = self
            .known
            .iter()
            .zip(site.above)
            .take_while(|(entry, node)| entry.node == node.id())
            .count();
        self.known.truncate(shared);
        for depth in shared..site.above.len() {
            let node = site.above[depth];
            let in_type_field = depth > 0
                && (self.known[depth - 1].in_type_field
                    || fills_type_field(node, site.above[depth - 1]));
            self.known.push(TypeFieldEntry {
                node: node.id(),
                in_type_field,
            });
        }
        site.parent().is_some_and(|parent| {
            self.known.last().is_some_and(|entry| entry.in_type_field)
                || fills_type_field(site.node, parent)
        })
    }
}

fn fills_type_field(node: Node<'_>, parent: Node<'_>) -> bool {
    ["type", "returns"].into_iter().any(|field| {
        parent
            .child_by_field_name(field)
            .is_some_and(|child| child.id() == node.id())
    })
}

fn terminal_name<'tree>(node: Node<'tree>) -> Option<Node<'tree>> {
    match node.kind() {
        "identifier" => Some(node),
        "generic_name" => node.named_child(0),
        "member_access_expression" | "member_binding_expression" | "qualified_name" => {
            terminal_name(node.child_by_field_name("name")?)
        }
        "alias_qualified_name" => terminal_name(node.child_by_field_name("name")?),
        "parenthesized_expression" | "invocation_expression" => terminal_name(
            node.child_by_field_name("function")
                .or_else(|| node.named_child(0))?,
        ),
        _ => None,
    }
}
