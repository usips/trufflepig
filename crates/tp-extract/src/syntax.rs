use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use tree_sitter::{Language, Node, ParseOptions, Parser};

use super::ancestor_path::{SyntaxSite, bounded_tree, walk_sites};
use super::binding_index::BindingIndex;
use super::bindings::{self, ancestor_kind, is_opaque, text};
use super::{
    DefIndex, Extraction, ExtractionStatus, Occurrence, OccurrenceRole, Provenance, Relationship,
    RelationshipKind, SourceLanguage, boxed_u32_slice, byte_u32,
};

pub(super) fn grammar(path: &str) -> Language {
    match super::source_language(path) {
        SourceLanguage::Rust => tree_sitter_rust::LANGUAGE.into(),
        SourceLanguage::TypeScript if path.ends_with(".tsx") => {
            tree_sitter_typescript::LANGUAGE_TSX.into()
        }
        SourceLanguage::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        SourceLanguage::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        SourceLanguage::Luau => tree_sitter_luau::LANGUAGE.into(),
        _ => unreachable!("language dispatch occurs before parsing"),
    }
}

/// Whether `node` names something: the identifier kinds of each grammar.
fn is_reference(node: Node<'_>, language: SourceLanguage) -> bool {
    node.is_named()
        && match node.kind() {
            "identifier" => true,
            "type_identifier" => {
                matches!(language, SourceLanguage::Rust | SourceLanguage::TypeScript)
            }
            "field_identifier" => language == SourceLanguage::Rust,
            "property_identifier" | "shorthand_property_identifier" => matches!(
                language,
                SourceLanguage::TypeScript | SourceLanguage::JavaScript
            ),
            _ => false,
        }
}

pub(super) fn extract(path: &str, source: &[u8]) -> Extraction {
    extract_with_deadline(path, source, Duration::from_millis(500))
}

pub(super) fn extract_with_deadline(path: &str, source: &[u8], budget: Duration) -> Extraction {
    let mut result = Extraction {
        language: super::source_language(path),
        status: ExtractionStatus::Complete,
        ..Extraction::default()
    };
    if std::str::from_utf8(source).is_err() {
        result.status = ExtractionStatus::InvalidEncoding;
        return result;
    }
    let language = grammar(path);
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
    let mut bindings = Vec::with_capacity(source.len() / 128);
    bindings::collect_root(tree.root_node(), source, &mut result, &mut bindings);
    let bindings = BindingIndex::new(bindings, &result);
    // Comments and strings declare and reference nothing, so the walk skips them.
    walk_sites(tree.root_node(), |site| {
        if is_reference(site.node, result.language) {
            observe(site, source, &bindings, &mut result);
        }
        !is_opaque(site.node)
    });
    super::syntax_modules::collect(tree.root_node(), source, &mut result);
    result
        .occurrences
        .sort_by_key(|occurrence| (occurrence.start, occurrence.end));
    result
}

fn observe(
    site: &SyntaxSite<'_, '_>,
    source: &[u8],
    bindings: &BindingIndex,
    result: &mut Extraction,
) {
    let node = site.node;
    let name = text(node, source);
    if name.is_empty() {
        return;
    }
    if let Some(definition) = bindings.declaration(node) {
        result.occurrences.push(Occurrence {
            name: name.into(),
            start: byte_u32(node.start_byte()),
            end: byte_u32(node.end_byte()),
            role: OccurrenceRole::Declaration,
            target: DefIndex::from_usize(definition),
            candidates: Box::default(),
            provenance: Provenance::SyntaxDeclaration,
        });
        return;
    }
    let qualified = site.parent().is_some_and(|parent| {
        matches!(
            parent.kind(),
            "scoped_identifier" | "scoped_type_identifier"
        ) || ["field", "property", "method", "key"].iter().any(|field| {
            parent
                .child_by_field_name(field)
                .is_some_and(|child| child.id() == node.id())
        })
    });
    let role = if ancestor_kind(site, "use_declaration") || ancestor_kind(site, "import_statement")
    {
        OccurrenceRole::Import
    } else if node.kind() == "type_identifier" {
        OccurrenceRole::Type
    } else if site.parent().is_some_and(|parent| {
        parent.kind() == "macro_invocation" && parent.child_by_field_name("macro") == Some(node)
    }) {
        OccurrenceRole::Macro
    } else if is_call(site) {
        OccurrenceRole::Call
    } else {
        OccurrenceRole::Read
    };
    let namespace = match role {
        OccurrenceRole::Type => 2,
        OccurrenceRole::Macro => 4,
        _ => 1,
    };
    let (mut target, candidates, limited) = bindings.resolve(name, site, namespace);
    if qualified || role == OccurrenceRole::Import || result.status != ExtractionStatus::Complete {
        target = None;
    }
    let target = target.and_then(DefIndex::from_usize);
    let provenance = if target.is_some() {
        if role == OccurrenceRole::Call {
            Provenance::DirectLexicalCall
        } else {
            Provenance::LexicalBinding
        }
    } else if limited {
        Provenance::CandidateNameTruncated
    } else if candidates.is_empty() {
        Provenance::ObservedSyntax
    } else {
        Provenance::CandidateName
    };
    if role == OccurrenceRole::Call
        && let Some(owner) = bindings.owner(site)
    {
        result.relationships.push(Relationship {
            source: byte_u32(owner),
            target,
            kind: RelationshipKind::Calls,
            evidence_start: byte_u32(node.start_byte()),
            evidence_end: byte_u32(node.end_byte()),
            provenance: provenance.clone(),
        });
    }
    result.occurrences.push(Occurrence {
        name: name.into(),
        start: byte_u32(node.start_byte()),
        end: byte_u32(node.end_byte()),
        role,
        target,
        candidates: if target.is_some() {
            Box::default()
        } else {
            boxed_u32_slice(&candidates)
        },
        provenance,
    });
}

fn is_call(site: &SyntaxSite<'_, '_>) -> bool {
    let mut current = site.node;
    for parent in site.ancestors() {
        if matches!(parent.kind(), "call_expression" | "function_call") {
            return parent
                .child_by_field_name("function")
                .or_else(|| parent.child_by_field_name("name"))
                .is_some_and(|name| name.id() == current.id());
        }
        if !matches!(
            parent.kind(),
            "field_expression"
                | "member_expression"
                | "dot_index_expression"
                | "method_index_expression"
                | "scoped_identifier"
                | "generic_function"
        ) {
            break;
        }
        // A receiver is a read, even when its member is being called.
        if parent
            .child_by_field_name("value")
            .or_else(|| parent.child_by_field_name("object"))
            .or_else(|| parent.child_by_field_name("table"))
            .is_some_and(|receiver| receiver.id() == current.id())
        {
            return false;
        }
        current = parent;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::grammar;

    #[test]
    fn pinned_grammars_define_every_reference_kind() {
        let script = "identifier property_identifier shorthand_property_identifier";
        for (path, kinds) in [
            ("a.rs", "identifier type_identifier field_identifier"),
            ("a.ts", &format!("{script} type_identifier")),
            ("a.tsx", &format!("{script} type_identifier")),
            ("a.js", script),
            ("a.luau", "identifier"),
        ] {
            let grammar = grammar(path);
            for kind in kinds.split(' ') {
                assert_ne!(grammar.id_for_node_kind(kind, true), 0, "{path} {kind}");
            }
        }
    }
}
