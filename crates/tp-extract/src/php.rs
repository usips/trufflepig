//! Bounded PHP extraction from Tree-sitter's syntax tree.
//! Namespaces and imports normalize names; dynamic dispatch stays unresolved.

mod imports;
mod inheritance_facts;
mod names;
mod php_declarations;
mod php_references;
mod php_scopes;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use tree_sitter::{Language, Node, ParseOptions, Parser};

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
    let language: Language = tree_sitter_php::LANGUAGE_PHP.into();
    let mut parser = Parser::new();
    if parser.set_language(&language).is_err() {
        result.status = ExtractionStatus::IncompatibleGrammar;
        return result;
    }
    let started = Instant::now();
    let mut cancelled = |_: &tree_sitter::ParseState| started.elapsed() >= budget;
    let options = ParseOptions::new().progress_callback(&mut cancelled);
    let tree = parser.parse_with_options(&mut |offset, _| &source[offset..], None, Some(options));
    let Some(tree) = tree else {
        parser.reset();
        result.status = ExtractionStatus::Cancelled;
        return result;
    };
    if tree.root_node().has_error() {
        result.status = ExtractionStatus::ParseError;
    }
    if !bounded_tree(tree.root_node()) {
        result.status = ExtractionStatus::DepthLimit;
        return result;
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

fn bounded_tree(root: Node<'_>) -> bool {
    let mut cursor = root.walk();
    let mut depth = 0;
    loop {
        if cursor.goto_first_child() {
            depth += 1;
            if depth > 256 {
                return false;
            }
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return true;
            }
            depth -= 1;
        }
    }
}
