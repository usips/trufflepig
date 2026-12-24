//! Bounded C# extraction from Tree-sitter's syntax tree.
//! Names that need overload, receiver, or inheritance analysis stay candidates.

mod csharp_declarations;
mod csharp_references;
mod csharp_scopes;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use tree_sitter::{Language, ParseOptions, Parser};

use super::ancestor_path::{bounded_tree, walk_sites};
use super::{Extraction, ExtractionStatus, SourceLanguage};

pub(super) fn extract(source: &[u8]) -> Extraction {
    extract_with_deadline(source, Duration::from_millis(500))
}

fn extract_with_deadline(source: &[u8], budget: Duration) -> Extraction {
    let mut result = Extraction {
        language: SourceLanguage::CSharp,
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
    let language: Language = tree_sitter_c_sharp::LANGUAGE.into();
    let mut parser = Parser::new();
    if parser.set_language(&language).is_err() {
        result.status = ExtractionStatus::IncompatibleGrammar;
        return result;
    }
    let started = Instant::now();
    let mut cancelled = |_: &tree_sitter::ParseState| {
        if started.elapsed() >= budget {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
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

    let mut bindings = Vec::with_capacity(source.len() / 96);
    let mut declarations = Vec::with_capacity(source.len() / 128);
    let mut owners = HashMap::new();
    csharp_declarations::collect(
        tree.root_node(),
        &mut Vec::with_capacity(64),
        source,
        None,
        &mut result,
        &mut bindings,
        &mut declarations,
        &mut owners,
    );
    let conditional = csharp_scopes::conditional_spans(tree.root_node(), source);
    for binding in &mut bindings {
        binding.resolvable &= !csharp_scopes::is_conditional(&conditional, binding.token.start);
    }
    declarations.sort_by_key(|range| (range.start, range.end));
    let index = super::binding_index::BindingIndex::new(bindings, &result);
    let mut fields = csharp_references::TypeFields::default();
    walk_sites(tree.root_node(), |site| {
        if site.node.is_named() && matches!(site.node.kind(), "identifier" | "implicit_parameter") {
            csharp_references::observe(
                site,
                source,
                &index,
                &declarations,
                &owners,
                &mut fields,
                &mut result,
            );
        }
        true
    });
    result
        .occurrences
        .sort_by_key(|occurrence| (occurrence.start, occurrence.end));
    result
}
