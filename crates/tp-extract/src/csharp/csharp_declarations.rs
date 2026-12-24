use std::collections::HashMap;
use std::ops::Range;

use tree_sitter::Node;

use super::super::ancestor_path::SyntaxSite;
use super::super::bindings::{Binding, text};
use super::super::{
    DefIndex, Definition, DefinitionKind, Extraction, Occurrence, OccurrenceRole, Provenance,
    byte_u32,
};
use super::csharp_scopes::{
    binding_scope, display_name, has_conditional_ancestor, identifier_tokens, join,
};

#[derive(Clone, Copy)]
enum SymbolVisibility {
    NonResolvableHoisted,
    LexicalResolvable,
    HoistedResolvable,
}

#[expect(
    clippy::too_many_lines,
    reason = "single exhaustive AST node kind dispatch for C# declarations"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "recursive C# declaration walk passes its ancestor chain and extraction state"
)]
pub(super) fn collect<'tree>(
    node: Node<'tree>,
    above: &mut Vec<Node<'tree>>,
    source: &[u8],
    container: Option<&str>,
    result: &mut Extraction,
    bindings: &mut Vec<Binding>,
    declarations: &mut Vec<Range<usize>>,
    owners: &mut HashMap<usize, usize>,
) {
    if node.kind() == "comment" {
        return;
    }
    if node.kind() == "compilation_unit" {
        let mut current = container.map(str::to_owned);
        let mut cursor = node.walk();
        above.push(node);
        for child in node.named_children(&mut cursor) {
            collect(
                child,
                above,
                source,
                current.as_deref(),
                result,
                bindings,
                declarations,
                owners,
            );
            if child.kind() == "file_scoped_namespace_declaration"
                && let Some(name) = child.child_by_field_name("name")
            {
                current = Some(join(current.as_deref(), &display_name(name, source)));
            }
        }
        above.pop();
        return;
    }

    let site = SyntaxSite::new(node, above);
    let mut child_container: Option<String> = None;
    let (kind, name) = match node.kind() {
        "namespace_declaration" | "file_scoped_namespace_declaration" => {
            let Some(name) = node.child_by_field_name("name") else {
                return;
            };
            let label = display_name(name, source);
            add_symbol(
                &site,
                name,
                &label,
                DefinitionKind::Namespace,
                container,
                2,
                SymbolVisibility::NonResolvableHoisted,
                result,
                bindings,
                declarations,
                owners,
            );
            child_container = Some(join(container, &label));
            (None, None)
        }
        "implicit_parameter" => (Some(DefinitionKind::Parameter), Some(node)),
        "variable_declarator" => {
            let kind = if site.is_within(&["event_field_declaration"]) {
                DefinitionKind::Event
            } else if site.is_within(&["field_declaration"]) {
                DefinitionKind::Field
            } else {
                DefinitionKind::Local
            };
            (Some(kind), node.child_by_field_name("name"))
        }
        "foreach_statement" => {
            if let Some(left) = node.child_by_field_name("left") {
                let mut names = Vec::with_capacity(2);
                identifier_tokens(left, &mut names);
                for name in names {
                    add_symbol(
                        &site,
                        name,
                        text(name, source),
                        DefinitionKind::Local,
                        container,
                        1,
                        SymbolVisibility::LexicalResolvable,
                        result,
                        bindings,
                        declarations,
                        owners,
                    );
                }
            }
            (None, None)
        }
        other => match named_declaration_kind(other) {
            Some(kind) => (Some(kind), node.child_by_field_name("name")),
            None => (None, None),
        },
    };

    if let (Some(kind), Some(name)) = (kind, name) {
        let display = display_name(name, source);
        let type_symbol = matches!(
            kind,
            DefinitionKind::Class
                | DefinitionKind::Interface
                | DefinitionKind::Struct
                | DefinitionKind::Record
                | DefinitionKind::Enum
                | DefinitionKind::Delegate
                | DefinitionKind::TypeParameter
                | DefinitionKind::Namespace
        );
        let visibility = match kind {
            DefinitionKind::Local | DefinitionKind::Parameter => {
                SymbolVisibility::LexicalResolvable
            }
            DefinitionKind::TypeParameter | DefinitionKind::Function => {
                SymbolVisibility::HoistedResolvable
            }
            _ => SymbolVisibility::NonResolvableHoisted,
        };
        add_symbol(
            &site,
            name,
            &display,
            kind,
            container,
            if type_symbol { 2 } else { 1 },
            visibility,
            result,
            bindings,
            declarations,
            owners,
        );
        if is_container_kind(kind) {
            child_container = Some(join(container, &display));
        }
    }

    let child_container = child_container.as_deref().or(container);
    let mut cursor = node.walk();
    above.push(node);
    for child in node.named_children(&mut cursor) {
        collect(
            child,
            above,
            source,
            child_container,
            result,
            bindings,
            declarations,
            owners,
        );
    }
    above.pop();
}

fn named_declaration_kind(node_kind: &str) -> Option<DefinitionKind> {
    Some(match node_kind {
        "class_declaration" => DefinitionKind::Class,
        "interface_declaration" => DefinitionKind::Interface,
        "struct_declaration" => DefinitionKind::Struct,
        "record_declaration" => DefinitionKind::Record,
        "enum_declaration" => DefinitionKind::Enum,
        "delegate_declaration" => DefinitionKind::Delegate,
        "method_declaration" => DefinitionKind::Method,
        "constructor_declaration" => DefinitionKind::Constructor,
        "local_function_statement" => DefinitionKind::Function,
        "property_declaration" => DefinitionKind::Property,
        "event_declaration" => DefinitionKind::Event,
        "enum_member_declaration" => DefinitionKind::EnumMember,
        "type_parameter" => DefinitionKind::TypeParameter,
        "parameter" => DefinitionKind::Parameter,
        "catch_declaration" | "declaration_expression" => DefinitionKind::Local,
        _ => return None,
    })
}

fn is_container_kind(kind: DefinitionKind) -> bool {
    matches!(
        kind,
        DefinitionKind::Class
            | DefinitionKind::Interface
            | DefinitionKind::Struct
            | DefinitionKind::Record
            | DefinitionKind::Enum
            | DefinitionKind::Delegate
            | DefinitionKind::Method
            | DefinitionKind::Constructor
            | DefinitionKind::Function
            | DefinitionKind::Property
            | DefinitionKind::Field
            | DefinitionKind::Event
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal C# declaration builder passes borrowed AST and extraction state"
)]
fn add_symbol(
    site: &SyntaxSite<'_, '_>,
    name: Node<'_>,
    spelling: &str,
    kind: DefinitionKind,
    container: Option<&str>,
    namespaces: u8,
    visibility: SymbolVisibility,
    result: &mut Extraction,
    bindings: &mut Vec<Binding>,
    declarations: &mut Vec<Range<usize>>,
    owners: &mut HashMap<usize, usize>,
) {
    if spelling.is_empty() {
        return;
    }
    let node = site.node;
    let definition = result.definitions.len();
    let scope = binding_scope(site, kind.as_str());
    let token = name.byte_range();
    let conditional = has_conditional_ancestor(site);
    let hoisted = !matches!(visibility, SymbolVisibility::LexicalResolvable);
    let resolvable = !matches!(visibility, SymbolVisibility::NonResolvableHoisted);
    bindings.push(Binding {
        definition,
        token: token.clone(),
        visible: if hoisted { scope.start } else { token.end },
        scope,
        resolvable: resolvable && !conditional,
        blocks_before: false,
        function_boundary: None,
        namespaces,
    });
    result.definitions.push(Definition {
        name: spelling.into(),
        kind,
        start: byte_u32(node.start_byte()),
        end: byte_u32(node.end_byte()),
        container: container.map(Into::into),
    });
    result.occurrences.push(Occurrence {
        name: spelling.into(),
        start: byte_u32(token.start),
        end: byte_u32(token.end),
        role: OccurrenceRole::Declaration,
        target: DefIndex::from_usize(definition),
        candidates: Box::default(),
        provenance: Provenance::SyntaxDeclaration,
    });
    declarations.push(token);
    if matches!(
        kind,
        DefinitionKind::Method
            | DefinitionKind::Constructor
            | DefinitionKind::Function
            | DefinitionKind::Property
            | DefinitionKind::Field
            | DefinitionKind::Event
    ) {
        owners.insert(node.start_byte(), definition);
    }
}
