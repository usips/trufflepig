//! Source-byte extraction with file-local definition indices and explicit provenance.
//! Parsing failure leaves lexical indexing available to the caller.
#![warn(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::print_stdout,
    clippy::iter_over_hash_type
)]

mod ancestor_path;
mod binding_index;
mod bindings;
mod csharp;
mod dreammaker;
mod extraction_types;
mod php;
pub mod php_markers;
mod syntax;
mod syntax_modules;
mod syntax_names;
#[cfg(test)]
mod tests;

pub use extraction_types::{
    DefIndex, DefinitionKind, ExtractionStatus, OccurrenceRole, Provenance, RelationshipKind,
    SourceLanguage,
};
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Container of every item declared in a Rust `extern` block; no identifier
/// or impl header can spell it, so filters can match it exactly.
pub const FOREIGN_ITEM_CONTAINER: &str = "extern block";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Extraction {
    pub language: SourceLanguage,
    pub status: ExtractionStatus,
    pub definitions: Vec<Definition>,
    pub occurrences: Vec<Occurrence>,
    pub relationships: Vec<Relationship>,
}

const _: () = assert!(size_of::<Extraction>() <= 80);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Definition {
    pub name: Box<str>,
    pub container: Option<Box<str>>,
    pub start: u32,
    pub end: u32,
    pub kind: DefinitionKind,
}

const _: () = assert!(size_of::<Definition>() <= 48);

impl Definition {
    pub const fn start_usize(&self) -> usize {
        self.start as usize
    }

    pub const fn end_usize(&self) -> usize {
        self.end as usize
    }

    pub const fn range(&self) -> Range<usize> {
        self.start as usize..self.end as usize
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Occurrence {
    pub name: Box<str>,
    pub candidates: Box<[u32]>,
    pub provenance: Provenance,
    pub target: Option<DefIndex>,
    pub start: u32,
    pub end: u32,
    pub role: OccurrenceRole,
}

const _: () = assert!(size_of::<Occurrence>() <= 64);

impl Occurrence {
    pub const fn start_usize(&self) -> usize {
        self.start as usize
    }

    pub const fn end_usize(&self) -> usize {
        self.end as usize
    }

    pub const fn range(&self) -> Range<usize> {
        self.start as usize..self.end as usize
    }

    pub const fn target_usize(&self) -> Option<usize> {
        match self.target {
            Some(index) => Some(index.index()),
            None => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Relationship {
    pub provenance: Provenance,
    pub source: u32,
    pub target: Option<DefIndex>,
    pub evidence_start: u32,
    pub evidence_end: u32,
    pub kind: RelationshipKind,
}

const _: () = assert!(size_of::<Relationship>() <= 40);

impl Relationship {
    pub const fn source_usize(&self) -> usize {
        self.source as usize
    }

    pub const fn target_usize(&self) -> Option<usize> {
        match self.target {
            Some(index) => Some(index.index()),
            None => None,
        }
    }

    pub const fn evidence_start_usize(&self) -> usize {
        self.evidence_start as usize
    }

    pub const fn evidence_end_usize(&self) -> usize {
        self.evidence_end as usize
    }
}

pub(crate) fn byte_u32(offset: usize) -> u32 {
    u32::try_from(offset).unwrap_or(u32::MAX)
}

pub(crate) fn boxed_u32_slice(indices: &[usize]) -> Box<[u32]> {
    indices.iter().map(|&index| byte_u32(index)).collect()
}

pub fn source_language(path: &str) -> SourceLanguage {
    match path.rsplit('.').next().unwrap_or("") {
        "rs" => SourceLanguage::Rust,
        "ts" | "tsx" | "mts" | "cts" => SourceLanguage::TypeScript,
        "js" | "jsx" | "mjs" | "cjs" => SourceLanguage::JavaScript,
        "cs" => SourceLanguage::CSharp,
        "php" | "phtml" => SourceLanguage::Php,
        "luau" | "lua" => SourceLanguage::Luau,
        "dm" | "dme" | "dmf" => SourceLanguage::DreamMaker,
        _ => SourceLanguage::Text,
    }
}

pub fn language(path: &str) -> &'static str {
    source_language(path).as_str()
}

pub fn extract(path: &str, source: &[u8]) -> Extraction {
    match source_language(path) {
        SourceLanguage::CSharp => csharp::extract(source),
        SourceLanguage::Php => php::extract(source),
        SourceLanguage::DreamMaker => dreammaker::extract(source),
        SourceLanguage::Text => Extraction {
            language: SourceLanguage::Text,
            status: ExtractionStatus::LexicalOnly,
            ..Extraction::default()
        },
        _ => syntax::extract(path, source),
    }
}
