use super::DefinitionKind;
use super::ancestor_path::SyntaxSite;
use tree_sitter::Node;

pub(super) fn declaration<'tree>(
    site: &SyntaxSite<'_, 'tree>,
) -> Option<(DefinitionKind, Node<'tree>)> {
    let node = site.node;
    let mut kind = match node.kind() {
        "function_item"
        | "function_declaration"
        | "generator_function_declaration"
        | "function_signature"
        | "function_signature_item" => DefinitionKind::Function,
        "method_definition" | "method_signature" | "abstract_method_signature" => {
            DefinitionKind::Method
        }
        "struct_item" => DefinitionKind::Struct,
        "enum_item" => DefinitionKind::Enum,
        "trait_item" => DefinitionKind::Trait,
        "mod_item" => DefinitionKind::Module,
        "class_declaration" | "abstract_class_declaration" => DefinitionKind::Class,
        "interface_declaration" => DefinitionKind::Interface,
        "type_item" | "type_alias_declaration" | "type_definition" => DefinitionKind::Type,
        "const_item" | "static_item" => DefinitionKind::Constant,
        "field_declaration" | "public_field_definition" | "property_signature" => {
            DefinitionKind::Field
        }
        "enum_variant" => DefinitionKind::Variant,
        "macro_definition" => DefinitionKind::Macro,
        "import_specifier" | "namespace_import" => DefinitionKind::Import,
        "variable_declarator" => {
            let value = node.child_by_field_name("value");
            if value.is_some_and(|v| matches!(v.kind(), "arrow_function" | "function_expression")) {
                DefinitionKind::Function
            } else {
                DefinitionKind::Variable
            }
        }
        "let_declaration" => DefinitionKind::Variable,
        "parameter" | "required_parameter" | "optional_parameter" => DefinitionKind::Parameter,
        "assignment_expression" => {
            let left = node.child_by_field_name("left")?;
            let value = node.child_by_field_name("right")?;
            if left.kind() != "member_expression"
                || !matches!(value.kind(), "arrow_function" | "function_expression")
            {
                return None;
            }
            let property = left.child_by_field_name("property")?;
            return (property.kind() == "property_identifier")
                .then_some((DefinitionKind::Function, property));
        }
        _ => return None,
    };
    if kind == DefinitionKind::Function
        && site
            .parent()
            .is_some_and(|parent| parent.kind() == "declaration_list")
        && site
            .ancestors()
            .nth(1)
            .is_some_and(|owner| matches!(owner.kind(), "impl_item" | "trait_item"))
    {
        kind = DefinitionKind::Method;
    }
    let name = node
        .child_by_field_name("alias")
        .or_else(|| node.child_by_field_name("name"))
        .or_else(|| node.child_by_field_name("pattern"))
        .or_else(|| {
            (node.kind() == "parameter")
                .then(|| node.named_child(0))
                .flatten()
        })?;
    Some((kind, name))
}

pub(super) fn name_tokens<'a>(node: Node<'a>, result: &mut Vec<Node<'a>>) {
    if matches!(
        node.kind(),
        "identifier"
            | "type_identifier"
            | "field_identifier"
            | "property_identifier"
            | "shorthand_property_identifier_pattern"
    ) {
        result.push(node);
    } else if matches!(
        node.kind(),
        "tuple_pattern"
            | "tuple_struct_pattern"
            | "slice_pattern"
            | "array_pattern"
            | "object_pattern"
            | "mut_pattern"
            | "ref_pattern"
            | "reference_pattern"
            | "rest_pattern"
            | "required_parameter"
            | "optional_parameter"
    ) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            name_tokens(child, result);
        }
    } else if matches!(
        node.kind(),
        "pair_pattern" | "object_assignment_pattern" | "assignment_pattern"
    ) {
        if let Some(binding) = node
            .child_by_field_name("value")
            .or_else(|| node.child_by_field_name("left"))
        {
            name_tokens(binding, result);
        }
    } else if matches!(
        node.kind(),
        "dot_index_expression" | "method_index_expression"
    ) && let Some(field) = node
        .child_by_field_name("field")
        .or_else(|| node.child_by_field_name("method"))
    {
        result.push(field);
    }
}
