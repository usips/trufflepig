use std::ops::Range;

use tree_sitter::Node;

use super::syntax_names::{declaration, name_tokens};
use super::{Definition, Extraction};

pub(super) struct Binding {
    pub definition: usize,
    pub token: Range<usize>,
    pub scope: Range<usize>,
    pub visible: usize,
    pub resolvable: bool,
    pub blocks_before: bool,
    pub function_boundary: Option<usize>,
    pub namespaces: u8,
}

pub(super) fn text<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    std::str::from_utf8(&source[node.byte_range()]).unwrap_or("")
}

pub(super) fn scope(node: Node<'_>) -> Range<usize> {
    let mut ancestor = node.parent();
    while let Some(parent) = ancestor {
        if matches!(
            parent.kind(),
            "block"
                | "statement_block"
                | "declaration_list"
                | "class_body"
                | "source_file"
                | "program"
                | "chunk"
                | "function_item"
                | "function_declaration"
                | "function_definition"
                | "function_signature_item"
                | "function_signature"
                | "closure_expression"
                | "arrow_function"
                | "function_expression"
                | "method_definition"
        ) {
            return parent.byte_range();
        }
        ancestor = parent.parent();
    }
    node.byte_range()
}

pub(super) fn function_scope(node: Node<'_>) -> Range<usize> {
    let mut ancestor = node.parent();
    while let Some(parent) = ancestor {
        if matches!(
            parent.kind(),
            "function_item"
                | "function_declaration"
                | "function_expression"
                | "arrow_function"
                | "method_definition"
                | "program"
                | "source_file"
        ) {
            return parent.byte_range();
        }
        ancestor = parent.parent();
    }
    node.byte_range()
}

fn add_binding(
    node: Node<'_>,
    name: Node<'_>,
    kind: &str,
    container: Option<&str>,
    source: &[u8],
    result: &mut Extraction,
    bindings: &mut Vec<Binding>,
) {
    let name_text = text(name, source);
    if name_text.is_empty() {
        return;
    }
    let hoisted = matches!(
        kind,
        "function"
            | "struct"
            | "enum"
            | "trait"
            | "type"
            | "constant"
            | "module"
            | "class"
            | "interface"
            | "macro"
    ) && node.kind() != "variable_declarator"
        && result.language != "luau";
    let is_var = matches!(result.language.as_str(), "javascript" | "typescript")
        && node
            .parent()
            .is_some_and(|parent| parent.kind() == "variable_declaration");
    let scope = if is_var {
        function_scope(node)
    } else {
        scope(node)
    };
    let member_property = name.parent().is_some_and(|parent| {
        matches!(
            parent.kind(),
            "dot_index_expression" | "method_index_expression"
        ) || parent.kind() == "member_expression"
            && parent.child_by_field_name("property") == Some(name)
    });
    let resolvable = !matches!(kind, "method" | "field" | "variant")
        && !member_property
        && !conditional(node, source);
    bindings.push(Binding {
        definition: result.definitions.len(),
        token: name.byte_range(),
        visible: if hoisted || is_var || kind == "parameter" {
            scope.start
        } else if kind == "function" {
            node.start_byte()
        } else {
            node.end_byte()
        },
        scope,
        resolvable,
        blocks_before: matches!(result.language.as_str(), "javascript" | "typescript")
            && !member_property,
        function_boundary: (result.language == "rust" && matches!(kind, "variable" | "parameter"))
            .then(|| function_scope(node).start),
        namespaces: match kind {
            "type" | "trait" | "interface" => 2,
            "struct" | "enum" | "class" | "module" => 3,
            "macro" => 4,
            "import" => 7,
            _ => 1,
        },
    });
    result.definitions.push(Definition {
        name: name_text.into(),
        kind: kind.into(),
        start: node.start_byte(),
        end: node.end_byte(),
        container: container.map(str::to_owned),
    });
}

pub(super) fn collect(
    node: Node<'_>,
    source: &[u8],
    container: Option<&str>,
    result: &mut Extraction,
    bindings: &mut Vec<Binding>,
) {
    if matches!(
        node.kind(),
        "comment" | "line_comment" | "block_comment" | "string" | "string_literal"
    ) {
        return;
    }
    let mut owned_container: Option<String> = None;
    let mut static_container: Option<&str> = None;
    // An `impl` header names its items' container (`impl Trait for A`), which
    // `sym:A::b` reads; `extern` block items carry the foreign-item marker `map` omits.
    if node.kind() == "foreign_mod_item" || is_unsafe_extern_block(node) {
        static_container = Some(super::FOREIGN_ITEM_CONTAINER);
    } else if node.kind() == "impl_item" {
        owned_container = Some(impl_header_container(node, source));
    }
    if let Some((kind, name)) = declaration(node) {
        let mut names = Vec::with_capacity(4);
        name_tokens(name, &mut names);
        for token in names {
            add_binding(node, token, kind, container, source, result, bindings);
        }
        if matches!(
            kind,
            "function" | "method" | "class" | "struct" | "enum" | "trait" | "module" | "interface"
        ) {
            owned_container = Some(match container {
                Some(parent) => format!("{parent}::{}", text(name, source)),
                None => text(name, source).into(),
            });
            static_container = None;
        }
    }
    if node.kind() == "variable_list" && ancestor_kind(node, "variable_declaration") {
        let mut cursor = node.walk();
        for name in node.children_by_field_name("name", &mut cursor) {
            if name.kind() == "identifier" {
                let declaration = node.parent().unwrap_or(node);
                add_binding(
                    declaration,
                    name,
                    "variable",
                    container,
                    source,
                    result,
                    bindings,
                );
            }
        }
    }
    if node.kind() == "field"
        && let Some(name) = node
            .child_by_field_name("name")
            .filter(|n| n.kind() == "identifier")
    {
        add_binding(node, name, "field", container, source, result, bindings);
    }
    if node.kind() == "identifier"
        && node
            .parent()
            .is_some_and(|parent| matches!(parent.kind(), "import_clause" | "namespace_import"))
    {
        add_binding(node, node, "import", container, source, result, bindings);
    }
    if matches!(
        node.kind(),
        "identifier" | "object_pattern" | "array_pattern" | "assignment_pattern" | "rest_pattern"
    ) && node.parent().is_some_and(|parent| {
        matches!(parent.kind(), "formal_parameters" | "closure_parameters")
            || parent.kind() == "arrow_function"
                && parent.child_by_field_name("parameter") == Some(node)
    }) {
        let mut names = Vec::with_capacity(4);
        name_tokens(node, &mut names);
        for name in names {
            add_binding(node, name, "parameter", container, source, result, bindings);
        }
    }
    if node.kind() == "use_declaration"
        && let Some(argument) = node.child_by_field_name("argument")
    {
        collect_use(argument, source, container, result, bindings);
    }
    let next_container = owned_container
        .as_deref()
        .or(static_container)
        .or(container);
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect(child, source, next_container, result, bindings);
    }
}

fn impl_header_container(node: Node<'_>, source: &[u8]) -> String {
    let header_end = node
        .child_by_field_name("body")
        .map_or(node.end_byte(), |n| n.start_byte());
    String::from_utf8_lossy(&source[node.start_byte()..header_end])
        .trim()
        .into()
}

/// Rust 2024 `unsafe extern "C" { .. }` parses in the pinned grammar as an
/// ERROR ending in `extern_modifier`, followed by a block statement.
fn is_unsafe_extern_block(node: Node<'_>) -> bool {
    node.kind() == "expression_statement"
        && node.prev_named_sibling().is_some_and(|error| {
            error.is_error()
                && error
                    .named_child(error.named_child_count().saturating_sub(1))
                    .is_some_and(|last| last.kind() == "extern_modifier")
        })
}

fn conditional(node: Node<'_>, source: &[u8]) -> bool {
    let mut current = Some(node);
    while let Some(ancestor) = current {
        let mut previous = ancestor.prev_named_sibling();
        while let Some(attribute) = previous.filter(|n| n.kind() == "attribute_item") {
            if text(attribute, source).contains("cfg") {
                return true;
            }
            previous = attribute.prev_named_sibling();
        }
        current = ancestor.parent();
    }
    text(node, source).contains("#[cfg")
}

fn collect_use(
    node: Node<'_>,
    source: &[u8],
    container: Option<&str>,
    result: &mut Extraction,
    bindings: &mut Vec<Binding>,
) {
    let name = match node.kind() {
        "identifier" => Some(node),
        "scoped_identifier" => node.child_by_field_name("name"),
        "use_as_clause" => node.child_by_field_name("alias"),
        _ => None,
    };
    if let Some(name) = name {
        add_binding(node, name, "import", container, source, result, bindings);
    } else if let Some(list) = node.child_by_field_name("list") {
        collect_use(list, source, container, result, bindings);
    } else if node.kind() == "use_list" {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            collect_use(child, source, container, result, bindings);
        }
    }
}

pub(super) fn ancestor_kind(node: Node<'_>, kind: &str) -> bool {
    let mut parent = node.parent();
    while let Some(current) = parent {
        if current.kind() == kind {
            return true;
        }
        if matches!(
            current.kind(),
            "block" | "statement_block" | "source_file" | "program" | "chunk"
        ) {
            break;
        }
        parent = current.parent();
    }
    false
}
