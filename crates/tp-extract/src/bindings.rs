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
    kind: super::DefinitionKind,
    container: Option<&str>,
    source: &[u8],
    result: &mut Extraction,
    bindings: &mut Vec<Binding>,
) {
    use super::{DefinitionKind, SourceLanguage};
    let name_text = text(name, source);
    if name_text.is_empty() {
        return;
    }
    let hoisted = matches!(
        kind,
        DefinitionKind::Function
            | DefinitionKind::Struct
            | DefinitionKind::Enum
            | DefinitionKind::Trait
            | DefinitionKind::Type
            | DefinitionKind::Constant
            | DefinitionKind::Module
            | DefinitionKind::Class
            | DefinitionKind::Interface
            | DefinitionKind::Macro
    ) && node.kind() != "variable_declarator"
        && result.language != SourceLanguage::Luau;
    let is_var = matches!(
        result.language,
        SourceLanguage::JavaScript | SourceLanguage::TypeScript
    ) && node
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
    let resolvable = !matches!(
        kind,
        DefinitionKind::Method | DefinitionKind::Field | DefinitionKind::Variant
    ) && !member_property
        && !conditional(node, source);
    bindings.push(Binding {
        definition: result.definitions.len(),
        token: name.byte_range(),
        visible: if hoisted || is_var || kind == DefinitionKind::Parameter {
            scope.start
        } else if kind == DefinitionKind::Function {
            node.start_byte()
        } else {
            node.end_byte()
        },
        scope,
        resolvable,
        blocks_before: matches!(
            result.language,
            SourceLanguage::JavaScript | SourceLanguage::TypeScript
        ) && !member_property,
        function_boundary: (result.language == SourceLanguage::Rust
            && matches!(kind, DefinitionKind::Variable | DefinitionKind::Parameter))
        .then(|| function_scope(node).start),
        namespaces: match kind {
            DefinitionKind::Type | DefinitionKind::Trait | DefinitionKind::Interface => 2,
            DefinitionKind::Struct
            | DefinitionKind::Enum
            | DefinitionKind::Class
            | DefinitionKind::Module => 3,
            DefinitionKind::Macro => 4,
            DefinitionKind::Import => 7,
            _ => 1,
        },
    });
    result.definitions.push(Definition {
        name: name_text.into(),
        kind,
        start: super::byte_u32(node.start_byte()),
        end: super::byte_u32(node.end_byte()),
        container: container.map(Into::into),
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
        use super::DefinitionKind;
        let mut names = Vec::with_capacity(4);
        name_tokens(name, &mut names);
        for token in names {
            add_binding(node, token, kind, container, source, result, bindings);
        }
        if matches!(
            kind,
            DefinitionKind::Function
                | DefinitionKind::Method
                | DefinitionKind::Class
                | DefinitionKind::Struct
                | DefinitionKind::Enum
                | DefinitionKind::Trait
                | DefinitionKind::Module
                | DefinitionKind::Interface
        ) {
            owned_container = Some(match container {
                Some(parent) => format!("{parent}::{}", text(name, source)),
                None => text(name, source).into(),
            });
            static_container = None;
        }
    }
    collect_secondary_bindings(node, source, container, result, bindings);
    let next_container = owned_container
        .as_deref()
        .or(static_container)
        .or(container);
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect(child, source, next_container, result, bindings);
    }
}

fn collect_secondary_bindings(
    node: Node<'_>,
    source: &[u8],
    container: Option<&str>,
    result: &mut Extraction,
    bindings: &mut Vec<Binding>,
) {
    if node.kind() == "variable_list" && ancestor_kind(node, "variable_declaration") {
        let mut cursor = node.walk();
        for name in node.children_by_field_name("name", &mut cursor) {
            if name.kind() == "identifier" {
                let declaration = node.parent().unwrap_or(node);
                add_binding(
                    declaration,
                    name,
                    super::DefinitionKind::Variable,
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
        add_binding(
            node,
            name,
            super::DefinitionKind::Field,
            container,
            source,
            result,
            bindings,
        );
    }
    if node.kind() == "identifier"
        && node
            .parent()
            .is_some_and(|parent| matches!(parent.kind(), "import_clause" | "namespace_import"))
    {
        add_binding(
            node,
            node,
            super::DefinitionKind::Import,
            container,
            source,
            result,
            bindings,
        );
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
            add_binding(
                node,
                name,
                super::DefinitionKind::Parameter,
                container,
                source,
                result,
                bindings,
            );
        }
    }
    if node.kind() == "use_declaration"
        && let Some(argument) = node.child_by_field_name("argument")
    {
        collect_use(argument, source, container, result, bindings);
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
        add_binding(
            node,
            name,
            super::DefinitionKind::Import,
            container,
            source,
            result,
            bindings,
        );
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
