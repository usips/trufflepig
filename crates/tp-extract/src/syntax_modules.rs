use tree_sitter::Node;

use super::bindings::text;
use super::{
    Extraction, Occurrence, OccurrenceRole, Provenance, Relationship, RelationshipKind,
    SourceLanguage, byte_u32,
};

pub(super) fn collect(node: Node<'_>, source: &[u8], result: &mut Extraction) {
    if node.kind() == "import_statement"
        && let Some(module) = node.child_by_field_name("source")
    {
        module_occurrence(module, OccurrenceRole::ImportPath, source, result);
    }
    if matches!(node.kind(), "function_call" | "call_expression") {
        let callee = node
            .child_by_field_name("name")
            .or_else(|| node.child_by_field_name("function"));
        if callee.is_some_and(|name| text(name, source) == "require")
            && let Some(args) = node.child_by_field_name("arguments")
        {
            if let Some(module) = args
                .named_child(0)
                .filter(|child| matches!(child.kind(), "string" | "string_literal"))
            {
                module_occurrence(module, OccurrenceRole::Require, source, result);
            }
            if result.language == SourceLanguage::Luau
                && let Some(module) = args
                    .named_child(0)
                    .filter(|child| child.kind() == "dot_index_expression")
            {
                let name = text(module, source);
                if name.starts_with("game.")
                    && name.split('.').all(|part| {
                        !part.is_empty()
                            && part
                                .bytes()
                                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    })
                {
                    result.occurrences.push(Occurrence {
                        name: name.into(),
                        start: byte_u32(module.start_byte()),
                        end: byte_u32(module.end_byte()),
                        role: OccurrenceRole::Require,
                        target: None,
                        candidates: Box::default(),
                        provenance: Provenance::RojoInstancePath,
                    });
                }
            }
        }
    }
    if matches!(node.kind(), "return_statement" | "export_statement") {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            let value = if child.kind() == "expression_list" {
                child.named_child(0).unwrap_or(child)
            } else {
                child
            };
            let name = text(value, source);
            let node_start = byte_u32(node.start_byte());
            let matches: Vec<_> = result
                .definitions
                .iter()
                .enumerate()
                .filter(|(_, d)| d.name.as_ref() == name && d.start < node_start)
                .map(|(index, _)| index)
                .collect();
            if matches.len() == 1 {
                result.relationships.push(Relationship {
                    source: byte_u32(matches[0]),
                    target: None,
                    kind: RelationshipKind::ExportCandidate,
                    evidence_start: byte_u32(value.start_byte()),
                    evidence_end: byte_u32(value.end_byte()),
                    provenance: Provenance::ObservedReturnOrExport,
                });
            }
        }
    }
    if matches!(
        node.kind(),
        "comment" | "line_comment" | "block_comment" | "string" | "string_literal"
    ) {
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect(child, source, result);
    }
}

fn module_occurrence(node: Node<'_>, role: OccurrenceRole, source: &[u8], result: &mut Extraction) {
    let raw = text(node, source);
    let Some(name) = raw
        .strip_prefix(['\'', '"'])
        .and_then(|value| value.strip_suffix(['\'', '"']))
    else {
        return;
    };
    let shadowed = role == OccurrenceRole::Require
        && node
            .parent()
            .and_then(|arguments| arguments.parent())
            .and_then(|call| {
                call.child_by_field_name("name")
                    .or_else(|| call.child_by_field_name("function"))
            })
            .is_some_and(|callee| {
                let start = byte_u32(callee.start_byte());
                result
                    .occurrences
                    .iter()
                    .any(|occurrence| occurrence.start == start && occurrence.target.is_some())
            });
    result.occurrences.push(Occurrence {
        name: name.into(),
        start: byte_u32(node.start_byte()),
        end: byte_u32(node.end_byte()),
        role,
        target: None,
        candidates: Box::default(),
        provenance: if shadowed {
            Provenance::ShadowedRequirePath
        } else {
            Provenance::LiteralModulePath
        },
    });
}
