//! Bounded PHP extraction from Tree-sitter's syntax tree.
//! Namespaces and imports normalize names; dynamic dispatch stays unresolved.

mod candidate_list;
mod imports;
mod inheritance_facts;
mod names;
mod php_declarations;
mod php_references;
mod php_scopes;
#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use tree_sitter::{Language, Node, ParseOptions, Parser, Tree};

use super::ancestor_path::bounded_tree;
use super::{Definition, Extraction, ExtractionStatus, Occurrence, Relationship, SourceLanguage};

pub(super) fn extract(source: &[u8]) -> Extraction {
    extract_with_deadline(source, Duration::from_millis(500))
}

fn extract_with_deadline(source: &[u8], budget: Duration) -> Extraction {
    let mut result = Extraction {
        language: SourceLanguage::Php,
        status: ExtractionStatus::Complete,
        ..Extraction::default()
    };
    if std::str::from_utf8(source).is_err() {
        result.status = ExtractionStatus::InvalidEncoding;
        return result;
    }
    if budget.is_zero() {
        result.status = ExtractionStatus::Cancelled;
        return result;
    }
    let tree = match parse(source, budget) {
        Ok(tree) => tree,
        Err(status) => {
            result.status = status;
            return result;
        }
    };
    if tree.root_node().has_error() {
        result.status = ExtractionStatus::ParseError;
    }

    let catalog = php_declarations::collect(tree.root_node(), source, &mut result);
    inheritance_facts::collect(tree.root_node(), source, &catalog, &mut result);
    php_references::collect(tree.root_node(), source, &catalog, &mut result);
    result
        .occurrences
        .sort_by_key(|occurrence| (occurrence.start, occurrence.end));
    result.relationships.sort_by_key(|relationship| {
        (
            relationship.evidence_start,
            relationship.evidence_end,
            relationship.source,
        )
    });
    result
}

fn parse(source: &[u8], budget: Duration) -> Result<Tree, ExtractionStatus> {
    let language: Language = tree_sitter_php::LANGUAGE_PHP.into();
    let mut parser = Parser::new();
    parser
        .set_language(&language)
        .map_err(|_| ExtractionStatus::IncompatibleGrammar)?;
    let started = Instant::now();
    let mut parse_once = |input: &[u8]| {
        let mut cancelled = |_: &tree_sitter::ParseState| {
            if started.elapsed() >= budget {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let options = ParseOptions::new().progress_callback(&mut cancelled);
        let tree = parser
            .parse_with_options(&mut |offset, _| &input[offset..], None, Some(options))
            .ok_or(ExtractionStatus::Cancelled)?;
        if !bounded_tree(tree.root_node()) {
            return Err(ExtractionStatus::DepthLimit);
        }
        Ok(tree)
    };
    let tree = parse_once(source)?;
    if !tree.root_node().has_error() {
        return Ok(tree);
    }
    let mut input = Cow::Borrowed(source);
    distinguish_static_constants(tree.root_node(), &mut input);
    let Cow::Owned(bytes) = input else {
        return Ok(tree);
    };
    drop(tree);
    if started.elapsed() >= budget {
        return Err(ExtractionStatus::Cancelled);
    }
    parse_once(&bytes)
}

/// PHP permits a class constant named `static`. When the grammar reads it
/// as a type followed by a missing name, reparse with an equal-width identifier.
/// Extraction reads every spelling and span from the original source.
fn distinguish_static_constants(parent: Node<'_>, input: &mut Cow<'_, [u8]>) {
    let class_body = matches!(parent.kind(), "declaration_list" | "enum_declaration_list");
    let mut cursor = parent.walk();
    for child in parent.named_children(&mut cursor) {
        if !child.has_error() {
            continue;
        }
        if class_body
            && child.kind() == "const_declaration"
            && let Some(ty) = child.child_by_field_name("type")
            && input[ty.byte_range()].eq_ignore_ascii_case(b"static")
            && let Some(element) = child
                .named_children(&mut child.walk())
                .find(|node| node.kind() == "const_element")
            && let Some(name) = element.named_child(0)
            && name.kind() == "name"
            && name.byte_range().is_empty()
        {
            input.to_mut()[ty.start_byte()] = b'_';
        }
        distinguish_static_constants(child, input);
    }
}
