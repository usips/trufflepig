use std::ops::Range;

use tree_sitter::Node;

use super::ancestor_path::{SyntaxSite, parent_below};
use super::syntax_names::{declaration, name_tokens, table_member};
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

/// A node being bound. `conditional` holds when it or an ancestor directly
/// follows a `cfg` attribute.
struct BindingSite<'path, 'tree> {
    syntax: SyntaxSite<'path, 'tree>,
    conditional: bool,
}

/// Comments and strings hold no declarations or references.
pub(super) fn is_opaque(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "comment" | "line_comment" | "block_comment" | "string" | "string_literal"
    )
}

pub(super) fn text<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    std::str::from_utf8(&source[node.byte_range()]).unwrap_or("")
}

fn scope(site: &SyntaxSite<'_, '_>) -> Range<usize> {
    for parent in site.ancestors() {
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
    }
    site.node.byte_range()
}

pub(super) fn function_scope(site: &SyntaxSite<'_, '_>) -> Range<usize> {
    for parent in site.ancestors() {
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
    }
    site.node.byte_range()
}

fn add_binding(
    site: &BindingSite<'_, '_>,
    name: Node<'_>,
    kind: super::DefinitionKind,
    container: Option<&str>,
    source: &[u8],
    result: &mut Extraction,
    bindings: &mut Vec<Binding>,
) {
    use super::{DefinitionKind, SourceLanguage};
    let node = site.syntax.node;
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
    ) && site
        .syntax
        .parent()
        .is_some_and(|parent| parent.kind() == "variable_declaration");
    let scope = if is_var {
        function_scope(&site.syntax)
    } else {
        scope(&site.syntax)
    };
    let member_property = parent_below(&site.syntax, name).is_some_and(|parent| {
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
        && !site.conditional
        && !text(node, source).contains("#[cfg");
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
        .then(|| function_scope(&site.syntax).start),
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

pub(super) fn collect_root(
    root: Node<'_>,
    source: &[u8],
    result: &mut Extraction,
    bindings: &mut Vec<Binding>,
) {
    let mut above = Vec::with_capacity(64);
    collect(root, false, &mut above, source, None, result, bindings);
}

fn collect<'tree>(
    node: Node<'tree>,
    conditional: bool,
    above: &mut Vec<Node<'tree>>,
    source: &[u8],
    container: Option<&str>,
    result: &mut Extraction,
    bindings: &mut Vec<Binding>,
) {
    if is_opaque(node) {
        return;
    }
    let site = BindingSite {
        syntax: SyntaxSite::new(node, above),
        conditional,
    };
    let mut owned_container: Option<String> = None;
    let mut static_container: Option<&str> = None;
    // An `impl` header names its items' container (`impl Trait for A`), which
    // `sym:A::b` reads; `extern` block items carry the foreign-item marker `map` omits.
    if node.kind() == "foreign_mod_item" || is_unsafe_extern_block(node) {
        static_container = Some(super::FOREIGN_ITEM_CONTAINER);
    } else if node.kind() == "impl_item" {
        owned_container = Some(impl_header_container(node, source));
    }
    if let Some((kind, name)) = declaration(&site.syntax) {
        use super::DefinitionKind;
        let mut names = Vec::with_capacity(4);
        name_tokens(name, &mut names);
        let nested = |part: &str| match container {
            Some(parent) => format!("{parent}::{part}"),
            None => part.to_owned(),
        };
        // A Luau member belongs to its table: `Job` contains the `run` of `Job:run`.
        let member = table_member(name);
        let table = member
            .as_ref()
            .map(|member| nested(text(member.table, source)));
        let owner = table.as_deref().or(container);
        for token in names {
            add_binding(&site, token, kind, owner, source, result, bindings);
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
            owned_container = Some(match (&table, &member) {
                (Some(table), Some(member)) => format!("{table}.{}", text(member.name, source)),
                _ => nested(text(name, source)),
            });
            static_container = None;
        }
    }
    collect_secondary_bindings(&site, source, container, result, bindings);
    let next_container = owned_container
        .as_deref()
        .or(static_container)
        .or(container);
    let mut cursor = node.walk();
    let mut attributed = false;
    above.push(node);
    for child in node.named_children(&mut cursor) {
        collect(
            child,
            conditional || attributed,
            above,
            source,
            next_container,
            result,
            bindings,
        );
        attributed =
            child.kind() == "attribute_item" && (attributed || text(child, source).contains("cfg"));
    }
    above.pop();
}

fn collect_secondary_bindings(
    site: &BindingSite<'_, '_>,
    source: &[u8],
    container: Option<&str>,
    result: &mut Extraction,
    bindings: &mut Vec<Binding>,
) {
    let node = site.syntax.node;
    let parent = site.syntax.parent();
    if node.kind() == "variable_list" && ancestor_kind(&site.syntax, "variable_declaration") {
        let declaration = match site.syntax.above.split_last() {
            Some((parent, above)) => SyntaxSite::new(*parent, above),
            None => SyntaxSite::new(node, &[]),
        };
        let declaration = BindingSite {
            syntax: declaration,
            conditional: site.conditional,
        };
        let mut cursor = node.walk();
        for name in node.children_by_field_name("name", &mut cursor) {
            if name.kind() == "identifier" {
                add_binding(
                    &declaration,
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
            site,
            name,
            super::DefinitionKind::Field,
            container,
            source,
            result,
            bindings,
        );
    }
    if node.kind() == "identifier"
        && parent
            .is_some_and(|parent| matches!(parent.kind(), "import_clause" | "namespace_import"))
    {
        add_binding(
            site,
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
    ) && parent.is_some_and(|parent| {
        matches!(parent.kind(), "formal_parameters" | "closure_parameters")
            || parent.kind() == "arrow_function"
                && parent.child_by_field_name("parameter") == Some(node)
    }) {
        let mut names = Vec::with_capacity(4);
        name_tokens(node, &mut names);
        for name in names {
            add_binding(
                site,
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
        let mut above = site.syntax.above.to_vec();
        above.push(node);
        let mut uses = UseClauses {
            above,
            conditional: site.conditional,
            source,
            container,
        };
        uses.collect(argument, result, bindings);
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

/// The names one `use` declaration binds.
struct UseClauses<'context, 'tree> {
    above: Vec<Node<'tree>>,
    conditional: bool,
    source: &'context [u8],
    container: Option<&'context str>,
}

impl<'tree> UseClauses<'_, 'tree> {
    fn collect(&mut self, node: Node<'tree>, result: &mut Extraction, bindings: &mut Vec<Binding>) {
        let name = match node.kind() {
            "identifier" => Some(node),
            "scoped_identifier" => node.child_by_field_name("name"),
            "use_as_clause" => node.child_by_field_name("alias"),
            _ => None,
        };
        if let Some(name) = name {
            add_binding(
                &BindingSite {
                    syntax: SyntaxSite::new(node, &self.above),
                    conditional: self.conditional,
                },
                name,
                super::DefinitionKind::Import,
                self.container,
                self.source,
                result,
                bindings,
            );
            return;
        }
        self.above.push(node);
        if let Some(list) = node.child_by_field_name("list") {
            self.collect(list, result, bindings);
        } else if node.kind() == "use_list" {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                self.collect(child, result, bindings);
            }
        }
        self.above.pop();
    }
}

pub(super) fn ancestor_kind(site: &SyntaxSite<'_, '_>, kind: &str) -> bool {
    for current in site.ancestors() {
        if current.kind() == kind {
            return true;
        }
        if matches!(
            current.kind(),
            "block" | "statement_block" | "source_file" | "program" | "chunk"
        ) {
            break;
        }
    }
    false
}
