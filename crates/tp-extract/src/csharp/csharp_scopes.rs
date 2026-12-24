use std::ops::Range;

use tree_sitter::Node;

use super::super::ancestor_path::{SyntaxSite, walk_sites};
use super::super::bindings::text;

pub(super) fn binding_scope(site: &SyntaxSite<'_, '_>, kind: &str) -> Range<usize> {
    let node = site.node;
    if kind == "local" && node.kind() == "foreach_statement" {
        return node
            .child_by_field_name("body")
            .map_or_else(|| node.byte_range(), |body| body.byte_range());
    }
    for candidate in site.ancestors() {
        let matches = if matches!(kind, "parameter") {
            matches!(
                candidate.kind(),
                "method_declaration"
                    | "constructor_declaration"
                    | "local_function_statement"
                    | "lambda_expression"
                    | "anonymous_method_expression"
                    | "accessor_declaration"
                    | "indexer_declaration"
                    | "record_declaration"
                    | "delegate_declaration"
            )
        } else if matches!(
            kind,
            "field" | "property" | "event" | "method" | "constructor" | "enum_member"
        ) {
            matches!(
                candidate.kind(),
                "declaration_list" | "enum_member_declaration_list" | "compilation_unit"
            )
        } else if matches!(
            kind,
            "class" | "interface" | "struct" | "record" | "enum" | "delegate" | "namespace"
        ) {
            matches!(candidate.kind(), "declaration_list" | "compilation_unit")
        } else if kind == "type_parameter" {
            matches!(
                candidate.kind(),
                "method_declaration"
                    | "class_declaration"
                    | "struct_declaration"
                    | "record_declaration"
                    | "interface_declaration"
                    | "delegate_declaration"
            )
        } else {
            matches!(
                candidate.kind(),
                "block"
                    | "for_statement"
                    | "foreach_statement"
                    | "catch_clause"
                    | "switch_section"
                    | "compilation_unit"
                    | "global_statement"
            )
        };
        if matches {
            return candidate.byte_range();
        }
    }
    node.byte_range()
}

pub(super) fn identifier_tokens<'tree>(node: Node<'tree>, result: &mut Vec<Node<'tree>>) {
    if node.kind() == "identifier" {
        result.push(node);
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        identifier_tokens(child, result);
    }
}

pub(super) fn display_name(node: Node<'_>, source: &[u8]) -> String {
    match node.kind() {
        "qualified_name" => match (
            node.child_by_field_name("qualifier"),
            node.child_by_field_name("name"),
        ) {
            (Some(left), Some(right)) => format!(
                "{}.{}",
                display_name(left, source),
                display_name(right, source)
            ),
            _ => text(node, source).trim().into(),
        },
        "alias_qualified_name" => match (
            node.child_by_field_name("alias"),
            node.child_by_field_name("name"),
        ) {
            (Some(left), Some(right)) => {
                format!("{}::{}", text(left, source), display_name(right, source))
            }
            _ => text(node, source).trim().into(),
        },
        _ => text(node, source).trim().into(),
    }
}

pub(super) fn join(parent: Option<&str>, child: &str) -> String {
    match parent.filter(|value| !value.is_empty()) {
        Some(parent) => format!("{parent}.{child}"),
        None => child.to_owned(),
    }
}

/// The spans from each outermost `#if` to its `#endif`, in source order. The grammar
/// puts directives beside the code they guard, not around it. An open span reaches
/// the end of the file.
pub(super) fn conditional_spans(root: Node<'_>, source: &[u8]) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    if !source.contains(&b'#') {
        return spans;
    }
    let (mut depth, mut start) = (0_usize, 0);
    walk_sites(root, |site| {
        match site.node.kind() {
            "preproc_if" => {
                if depth == 0 {
                    start = site.node.start_byte();
                }
                depth += 1;
            }
            "preproc_endif" if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    spans.push(start..site.node.end_byte());
                }
            }
            _ => {}
        }
        true
    });
    if depth > 0 {
        spans.push(start..source.len());
    }
    spans
}

/// Whether one of the sorted `spans` holds `offset`.
pub(super) fn is_conditional(spans: &[Range<usize>], offset: usize) -> bool {
    let after = spans.partition_point(|span| span.start <= offset);
    after > 0 && offset < spans[after - 1].end
}
