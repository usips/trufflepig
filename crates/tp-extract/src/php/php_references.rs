use tree_sitter::Node;

use crate::php_markers::{Marker, encode};

use super::super::ancestor_path::SyntaxSite;
use super::super::{
    DefIndex, DefinitionKind, ExtractionStatus, OccurrenceRole, Provenance, RelationshipKind,
    byte_u32,
};
use super::candidate_list::CandidateList;
use super::names::{canonical, final_segment, terminal_name, text};
use super::php_declarations::Catalog;
use super::php_scopes::{class_site, namespace_at};
use super::{Extraction, Occurrence, Relationship};

pub(super) fn collect(root: Node<'_>, source: &[u8], catalog: &Catalog, result: &mut Extraction) {
    collect_at(root, &mut Vec::with_capacity(64), source, catalog, result);
}

fn collect_at<'tree>(
    node: Node<'tree>,
    above: &mut Vec<Node<'tree>>,
    source: &[u8],
    catalog: &Catalog,
    result: &mut Extraction,
) {
    if matches!(node.kind(), "comment" | "php_tag" | "text") {
        return;
    }
    let site = SyntaxSite::new(node, above);
    match node.kind() {
        "function_call_expression" => {
            if let Some(function) = node.child_by_field_name("function")
                && let Some(name) = static_name(function)
            {
                observe_call(name, "function", source, &site, catalog, result);
            }
        }
        "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression" => {
            observe_scoped_call(&site, source, catalog, result);
        }
        "object_creation_expression" => observe_object_creation(&site, source, catalog, result),
        "class_constant_access_expression" => {
            observe_class_constant(&site, source, catalog, result)
        }
        "scoped_property_access_expression" => {
            observe_scoped_property(&site, source, catalog, result)
        }
        "member_access_expression" | "nullsafe_member_access_expression" => {
            observe_member_access(node, source, catalog, result)
        }
        "use_declaration" => observe_trait_use(&site, source, catalog, result),
        "variable_name" => observe_variable(&site, source, catalog, result),
        "name" | "qualified_name" | "relative_name" => {
            observe_named_reference(&site, source, catalog, result)
        }
        _ => {}
    }
    let mut cursor = node.walk();
    above.push(node);
    for child in node.named_children(&mut cursor) {
        collect_at(child, above, source, catalog, result);
    }
    above.pop();
}

fn observe_named_reference(
    site: &SyntaxSite<'_, '_>,
    source: &[u8],
    catalog: &Catalog,
    result: &mut Extraction,
) {
    let node = site.node;
    if is_suppressed_name(node, catalog) || is_nested_name_component(site) {
        return;
    }
    if in_import_or_trait_use(site) || in_call_name(site) || in_object_name(site) {
        return;
    }
    if is_type_context(site) {
        observe_type(site, source, catalog, result);
    } else if is_constant_context(site) {
        observe_constant(node, source, catalog, result);
    }
}

/// Observes a type name that is a direct child of `site`.
fn observe_child_type(
    child: Node<'_>,
    site: &SyntaxSite<'_, '_>,
    source: &[u8],
    catalog: &Catalog,
    result: &mut Extraction,
) {
    let mut above = Vec::with_capacity(site.above.len() + 1);
    above.extend_from_slice(site.above);
    above.push(site.node);
    observe_type(&SyntaxSite::new(child, &above), source, catalog, result);
}

fn observe_type(
    site: &SyntaxSite<'_, '_>,
    source: &[u8],
    catalog: &Catalog,
    result: &mut Extraction,
) {
    let node = site.node;
    let raw = text(node, source);
    let namespace = namespace_at(&catalog.regions, node.start_byte());
    let (canonical_name, resolved) =
        canonical(raw, namespace, &catalog.imports, "class", node.start_byte());
    let raw_placeholder = is_xfcp_placeholder(raw);
    let placeholder = raw_placeholder || (resolved && is_xfcp_placeholder(&canonical_name));
    let imported_placeholder_alias = raw_placeholder
        && !raw.contains('\\')
        && resolved
        && canonical_name != super::names::join(namespace, raw);
    let name = if raw_placeholder && !imported_placeholder_alias {
        raw.to_owned()
    } else {
        canonical_name
    };
    let candidates = if resolved && !placeholder {
        candidates_for_type(&name, catalog)
    } else {
        CandidateList::default()
    };
    let provenance = if placeholder {
        Provenance::XenforoGeneratedPlaceholder
    } else if resolved {
        Provenance::PhpFqcn
    } else {
        Provenance::PhpAmbiguousImport
    };
    result.occurrences.push(Occurrence {
        name: name.into_boxed_str(),
        start: byte_u32(node.start_byte()),
        end: byte_u32(node.end_byte()),
        role: OccurrenceRole::Type,
        target: None,
        provenance: candidates.mark(provenance),
        candidates: candidates.definitions,
    });
    if let Some((source_definition, kind)) = inheritance_owner(site, catalog) {
        result.relationships.push(Relationship {
            source: byte_u32(source_definition),
            target: None,
            kind,
            evidence_start: byte_u32(node.start_byte()),
            evidence_end: byte_u32(node.end_byte()),
            provenance: Provenance::UnresolvedInheritance,
        });
    } else if let Some(source_definition) = trait_owner(site, catalog) {
        result.relationships.push(Relationship {
            source: byte_u32(source_definition),
            target: None,
            kind: RelationshipKind::UsesTrait,
            evidence_start: byte_u32(node.start_byte()),
            evidence_end: byte_u32(node.end_byte()),
            provenance: Provenance::UnresolvedTraitUse,
        });
    }
}

fn is_xfcp_placeholder(name: &str) -> bool {
    final_segment(name)
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("XFCP_"))
}

fn observe_call(
    node: Node<'_>,
    call_kind: &str,
    source: &[u8],
    expression: &SyntaxSite<'_, '_>,
    catalog: &Catalog,
    result: &mut Extraction,
) {
    if is_suppressed_name(node, catalog) {
        return;
    }
    let raw = text(node, source);
    let namespace = namespace_at(&catalog.regions, node.start_byte());
    let (name, resolved) = if call_kind == "function" {
        canonical(
            raw,
            namespace,
            &catalog.imports,
            "function",
            node.start_byte(),
        )
    } else {
        (raw.to_owned(), true)
    };
    let candidates = if resolved && call_kind == "function" {
        candidates_for_call(&name, None, catalog)
    } else if call_kind == "method" {
        candidates_for_call(
            raw,
            method_container(expression.node, source, catalog).as_deref(),
            catalog,
        )
    } else {
        CandidateList::default()
    };
    result.occurrences.push(Occurrence {
        name: name.into_boxed_str(),
        start: byte_u32(node.start_byte()),
        end: byte_u32(node.end_byte()),
        role: OccurrenceRole::Call,
        target: None,
        provenance: candidates.mark(if resolved {
            Provenance::PhpCall
        } else {
            Provenance::PhpAmbiguousImport
        }),
        candidates: candidates.definitions,
    });
    if let Some(source_definition) = owner(expression, catalog) {
        result.relationships.push(Relationship {
            source: byte_u32(source_definition),
            target: None,
            kind: RelationshipKind::Calls,
            evidence_start: byte_u32(node.start_byte()),
            evidence_end: byte_u32(node.end_byte()),
            provenance: Provenance::PhpCall,
        });
    }
}

fn observe_scoped_call(
    site: &SyntaxSite<'_, '_>,
    source: &[u8],
    catalog: &Catalog,
    result: &mut Extraction,
) {
    let node = site.node;
    if node.kind() == "scoped_call_expression"
        && let Some(scope) = node.child_by_field_name("scope")
        && is_parent_scope(scope, source)
    {
        if let Some(name) = node.child_by_field_name("name") {
            observe_parent_call(name, site, source, catalog, result);
        }
        return;
    }

    let Some(name) = node.child_by_field_name("name") else {
        return;
    };
    if matches!(name.kind(), "name" | "qualified_name" | "relative_name") {
        observe_call(name, "method", source, site, catalog, result);
    }
    if node.kind() == "scoped_call_expression"
        && let Some(scope) = node.child_by_field_name("scope")
        && is_name_node(scope)
    {
        observe_child_type(scope, site, source, catalog, result);
    }
}

fn observe_parent_call(
    name: Node<'_>,
    expression: &SyntaxSite<'_, '_>,
    source: &[u8],
    catalog: &Catalog,
    result: &mut Extraction,
) {
    if name.kind() == "name"
        && let Some(owner) = parent_call_owner(expression, catalog)
    {
        result.occurrences.push(Occurrence {
            name: text(name, source).into(),
            start: byte_u32(name.start_byte()),
            end: byte_u32(name.end_byte()),
            role: OccurrenceRole::Call,
            target: None,
            candidates: Box::default(),
            provenance: Provenance::PhpParentCall,
        });
        result.relationships.push(encode(
            owner.method,
            Some(owner.class),
            name.start_byte()..name.end_byte(),
            Marker::ParentCall,
        ));
        return;
    }

    result.occurrences.push(Occurrence {
        name: text(name, source).into(),
        start: byte_u32(name.start_byte()),
        end: byte_u32(name.end_byte()),
        role: OccurrenceRole::Call,
        target: None,
        candidates: Box::default(),
        provenance: Provenance::PhpParentCallUnresolved,
    });
}

/// Definitions enclosing a `parent::` call.
struct ParentCallOwner {
    method: usize,
    class: usize,
}

fn is_parent_scope(scope: Node<'_>, source: &[u8]) -> bool {
    (scope.kind() == "relative_scope" || is_name_node(scope))
        && text(scope, source).eq_ignore_ascii_case("parent")
}

fn parent_call_owner(
    expression: &SyntaxSite<'_, '_>,
    catalog: &Catalog,
) -> Option<ParentCallOwner> {
    let method = expression.nearest(&[
        "method_declaration",
        "function_definition",
        "anonymous_function",
        "arrow_function",
    ])?;
    if method.node.kind() != "method_declaration" {
        return None;
    }
    let class = class_site(&method)?.node;
    if class.kind() != "class_declaration" {
        return None;
    }
    Some(ParentCallOwner {
        method: *catalog.owners.get(&method.node.start_byte())?,
        class: *catalog.class_definitions.get(&class.start_byte())?,
    })
}

fn observe_object_creation(
    site: &SyntaxSite<'_, '_>,
    source: &[u8],
    catalog: &Catalog,
    result: &mut Extraction,
) {
    let node = site.node;
    let mut cursor = node.walk();
    if let Some(name) = node
        .named_children(&mut cursor)
        .find(|child| is_name_node(*child))
    {
        observe_child_type(name, site, source, catalog, result);
    }
}

fn observe_class_constant(
    site: &SyntaxSite<'_, '_>,
    source: &[u8],
    catalog: &Catalog,
    result: &mut Extraction,
) {
    let node = site.node;
    let mut cursor = node.walk();
    let children: Vec<_> = node.named_children(&mut cursor).collect();
    if let Some(scope) = children
        .first()
        .copied()
        .filter(|child| is_name_node(*child))
    {
        observe_child_type(scope, site, source, catalog, result);
    }
    if let Some(constant) = children.get(1).copied().and_then(terminal_name) {
        observe_constant(constant, source, catalog, result);
    }
}

fn observe_scoped_property(
    site: &SyntaxSite<'_, '_>,
    source: &[u8],
    catalog: &Catalog,
    result: &mut Extraction,
) {
    let node = site.node;
    if let Some(scope) = node.child_by_field_name("scope")
        && is_name_node(scope)
    {
        observe_child_type(scope, site, source, catalog, result);
    }
    if let Some(name) = node.child_by_field_name("name") {
        observe_member_name(name, source, catalog, result);
    }
}

fn observe_member_access(
    node: Node<'_>,
    source: &[u8],
    catalog: &Catalog,
    result: &mut Extraction,
) {
    if let Some(name) = node.child_by_field_name("name") {
        observe_member_name(name, source, catalog, result);
    }
}

fn observe_member_name(node: Node<'_>, source: &[u8], catalog: &Catalog, result: &mut Extraction) {
    if is_suppressed_name(node, catalog) {
        return;
    }
    let name = text(node, source).trim_start_matches('$');
    if name.is_empty() {
        return;
    }
    result.occurrences.push(Occurrence {
        name: name.into(),
        start: byte_u32(node.start_byte()),
        end: byte_u32(node.end_byte()),
        role: OccurrenceRole::Read,
        target: None,
        candidates: Box::default(),
        provenance: Provenance::PhpMemberName,
    });
}

fn observe_trait_use(
    site: &SyntaxSite<'_, '_>,
    source: &[u8],
    catalog: &Catalog,
    result: &mut Extraction,
) {
    let node = site.node;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if is_name_node(child) {
            observe_child_type(child, site, source, catalog, result);
        }
    }
}

fn observe_constant(node: Node<'_>, source: &[u8], catalog: &Catalog, result: &mut Extraction) {
    if is_suppressed_name(node, catalog) {
        return;
    }
    let raw = text(node, source);
    if matches!(raw.to_ascii_lowercase().as_str(), "true" | "false" | "null") {
        return;
    }
    let namespace = namespace_at(&catalog.regions, node.start_byte());
    let (name, resolved) = canonical(
        raw,
        namespace,
        &catalog.imports,
        "constant",
        node.start_byte(),
    );
    let candidates = if resolved {
        candidates_for_constant(&name, catalog)
    } else {
        CandidateList::default()
    };
    result.occurrences.push(Occurrence {
        name: name.into_boxed_str(),
        start: byte_u32(node.start_byte()),
        end: byte_u32(node.end_byte()),
        role: OccurrenceRole::Read,
        target: None,
        provenance: candidates.mark(if resolved {
            Provenance::PhpConstant
        } else {
            Provenance::PhpAmbiguousImport
        }),
        candidates: candidates.definitions,
    });
}

fn observe_variable(
    site: &SyntaxSite<'_, '_>,
    source: &[u8],
    catalog: &Catalog,
    result: &mut Extraction,
) {
    let node = site.node;
    if is_suppressed_name(node, catalog) || is_member_name(site) {
        return;
    }
    let name = text(node, source);
    let scope = super::php_scopes::function_scope(site);
    let matching: Vec<_> = catalog
        .symbols
        .iter()
        .filter(|symbol| {
            matches!(
                symbol.kind,
                DefinitionKind::Parameter | DefinitionKind::Variable
            ) && symbol.qualified_name == name
                && symbol.function_scope == scope
                && symbol.scope.contains(&node.start_byte())
        })
        .collect();
    let target = (result.status == ExtractionStatus::Complete
        && matching.len() == 1
        && matching[0].kind == DefinitionKind::Parameter
        && matching[0].resolvable)
        .then(|| matching[0].definition)
        .and_then(DefIndex::from_usize);
    let candidates: Box<[u32]> = if target.is_some() {
        Box::default()
    } else {
        matching
            .iter()
            .map(|symbol| byte_u32(symbol.definition))
            .collect()
    };
    result.occurrences.push(Occurrence {
        name: name.into(),
        start: byte_u32(node.start_byte()),
        end: byte_u32(node.end_byte()),
        role: OccurrenceRole::Read,
        target,
        candidates,
        provenance: if target.is_some() {
            Provenance::PhpLocalBinding
        } else {
            Provenance::CandidateName
        },
    });
}

fn is_type_context(site: &SyntaxSite<'_, '_>) -> bool {
    let node = site.node;
    let mut child = node;
    for parent in site.ancestors() {
        if parent.kind() == "attribute" {
            return parent.named_child(0) == Some(child);
        }
        if parent.kind() == "cast_expression" {
            return parent.child_by_field_name("type").is_some_and(|type_node| {
                type_node.start_byte() <= node.start_byte()
                    && node.end_byte() <= type_node.end_byte()
            });
        }
        if matches!(
            parent.kind(),
            "type"
                | "named_type"
                | "base_clause"
                | "class_interface_clause"
                | "type_list"
                | "instanceof_expression"
        ) {
            return true;
        }
        if matches!(
            parent.kind(),
            "function_call_expression"
                | "member_call_expression"
                | "scoped_call_expression"
                | "object_creation_expression"
                | "namespace_use_declaration"
                | "use_declaration"
                | "class_constant_access_expression"
        ) {
            return false;
        }
        child = parent;
    }
    false
}

fn is_constant_context(site: &SyntaxSite<'_, '_>) -> bool {
    let names_argument = site.parent().is_some_and(|parent| {
        parent.kind() == "argument" && parent.child_by_field_name("name") == Some(site.node)
    });
    !names_argument
        && !site.is_within(&[
            "named_label_statement",
            "function_call_expression",
            "member_call_expression",
            "nullsafe_member_call_expression",
            "scoped_call_expression",
            "object_creation_expression",
            "namespace_use_declaration",
            "use_declaration",
            "class_constant_access_expression",
            "member_access_expression",
            "nullsafe_member_access_expression",
            "scoped_property_access_expression",
            "variable_name",
        ])
}

fn is_suppressed_name(node: Node<'_>, catalog: &Catalog) -> bool {
    catalog
        .declarations
        .iter()
        .any(|range| range.start <= node.start_byte() && node.end_byte() <= range.end)
}

fn is_nested_name_component(site: &SyntaxSite<'_, '_>) -> bool {
    !matches!(
        site.node.kind(),
        "qualified_name" | "relative_name" | "namespace_name"
    ) && site.is_within(&["qualified_name", "relative_name", "namespace_name"])
}

fn in_import_or_trait_use(site: &SyntaxSite<'_, '_>) -> bool {
    site.is_within(&["namespace_use_declaration", "use_declaration"])
}

fn in_call_name(site: &SyntaxSite<'_, '_>) -> bool {
    let node = site.node;
    site.ancestors()
        .find(|ancestor| {
            matches!(
                ancestor.kind(),
                "function_call_expression"
                    | "member_call_expression"
                    | "nullsafe_member_call_expression"
                    | "scoped_call_expression"
            )
        })
        .and_then(|call| {
            call.child_by_field_name("function")
                .or_else(|| call.child_by_field_name("name"))
        })
        .is_some_and(|field| {
            field.start_byte() <= node.start_byte() && node.end_byte() <= field.end_byte()
        })
}

fn in_object_name(site: &SyntaxSite<'_, '_>) -> bool {
    site.is_within(&["object_creation_expression"])
}

fn is_member_name(site: &SyntaxSite<'_, '_>) -> bool {
    site.parent().is_some_and(|parent| {
        matches!(
            parent.kind(),
            "member_access_expression"
                | "nullsafe_member_access_expression"
                | "scoped_property_access_expression"
        ) && parent.child_by_field_name("name") == Some(site.node)
    })
}

fn is_name_node(node: Node<'_>) -> bool {
    matches!(node.kind(), "name" | "qualified_name" | "relative_name")
}

fn static_name(node: Node<'_>) -> Option<Node<'_>> {
    if is_name_node(node) {
        Some(node)
    } else if node.kind() == "parenthesized_expression" {
        node.named_child(0).and_then(static_name)
    } else {
        None
    }
}

fn candidates_for_type(name: &str, catalog: &Catalog) -> CandidateList {
    let name = name.trim_start_matches('\\');
    catalog
        .symbols
        .iter()
        .filter(|symbol| {
            matches!(
                symbol.kind,
                DefinitionKind::Class
                    | DefinitionKind::Interface
                    | DefinitionKind::Trait
                    | DefinitionKind::Enum
            ) && symbol
                .qualified_name
                .trim_start_matches('\\')
                .eq_ignore_ascii_case(name)
        })
        .map(|symbol| byte_u32(symbol.definition))
        .collect()
}

fn candidates_for_call(name: &str, container: Option<&str>, catalog: &Catalog) -> CandidateList {
    let name = name.trim_start_matches('\\');
    catalog
        .symbols
        .iter()
        .filter(|symbol| {
            if symbol.kind == DefinitionKind::Function {
                symbol
                    .qualified_name
                    .trim_start_matches('\\')
                    .eq_ignore_ascii_case(name)
            } else if symbol.kind == DefinitionKind::Method {
                let same_name = final_segment(&symbol.qualified_name).eq_ignore_ascii_case(name);
                same_name
                    && container.is_none_or(|container| {
                        symbol
                            .qualified_name
                            .rsplit_once('\\')
                            .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case(container))
                    })
            } else {
                false
            }
        })
        .map(|symbol| byte_u32(symbol.definition))
        .collect()
}

fn candidates_for_constant(name: &str, catalog: &Catalog) -> CandidateList {
    let name = name.trim_start_matches('\\');
    catalog
        .symbols
        .iter()
        .filter(|symbol| {
            symbol.kind == DefinitionKind::Constant
                && symbol.qualified_name.trim_start_matches('\\') == name
        })
        .map(|symbol| byte_u32(symbol.definition))
        .collect()
}

fn inheritance_owner(
    site: &SyntaxSite<'_, '_>,
    catalog: &Catalog,
) -> Option<(usize, RelationshipKind)> {
    let clause = site.nearest(&["base_clause", "class_interface_clause"])?;
    let class = class_site(&clause)?.node;
    let source = *catalog.class_definitions.get(&class.start_byte())?;
    let kind = if clause.node.kind() == "base_clause" {
        RelationshipKind::Extends
    } else {
        RelationshipKind::Implements
    };
    Some((source, kind))
}

fn trait_owner(site: &SyntaxSite<'_, '_>, catalog: &Catalog) -> Option<usize> {
    let trait_use = site.nearest(&["use_declaration"])?;
    if is_trait_adaptation(site, trait_use.node) {
        return None;
    }
    let class = class_site(&trait_use)?.node;
    catalog.class_definitions.get(&class.start_byte()).copied()
}

fn is_trait_adaptation(site: &SyntaxSite<'_, '_>, trait_use: Node<'_>) -> bool {
    site.ancestors()
        .take_while(|ancestor| ancestor.id() != trait_use.id())
        .any(|ancestor| {
            matches!(
                ancestor.kind(),
                "use_list" | "use_as_clause" | "use_instead_of_clause"
            )
        })
}

fn method_container(expression: Node<'_>, source: &[u8], catalog: &Catalog) -> Option<String> {
    let scope = expression.child_by_field_name("scope")?;
    if !is_name_node(scope) {
        return None;
    }
    let namespace = namespace_at(&catalog.regions, scope.start_byte());
    let (name, resolved) = canonical(
        text(scope, source),
        namespace,
        &catalog.imports,
        "class",
        scope.start_byte(),
    );
    resolved.then_some(name)
}

fn owner(site: &SyntaxSite<'_, '_>, catalog: &Catalog) -> Option<usize> {
    let function = site.nearest(&["method_declaration", "function_definition"])?;
    catalog.owners.get(&function.node.start_byte()).copied()
}
