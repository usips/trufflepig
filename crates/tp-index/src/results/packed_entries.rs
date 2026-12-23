//! Compact, lossless stored form of a result set. Each live hit becomes one
//! [`HitLocator`] of table indices, so a candidate list shared by thousands of
//! `refs` rows is stored once and expanded only for the rows a page shows.

use super::{ChangeEntry, CommitEntry, DefinitionTarget, Hit, HitExtras, ResultEntry, Snippet};
use crate::index_error::Result;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, num::NonZeroU32, ops::Range, sync::Arc};

mod entry_packer;

/// One stored live hit: `u32` indices into the tables of its [`PackedEntries`].
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(into = "[u32; 12]", from = "[u32; 12]")]
struct HitLocator {
    source: u32,
    name: u32,
    facet: u32,
    start: u32,
    end: u32,
    start_line: u32,
    end_line: u32,
    snippet_line: u32,
    snippet: Option<NonZeroU32>,
    target: Option<NonZeroU32>,
    candidates: Option<NonZeroU32>,
    repeats: Option<NonZeroU32>,
}

const _: () = assert!(size_of::<HitLocator>() <= 48);

impl From<HitLocator> for [u32; 12] {
    fn from(hit: HitLocator) -> Self {
        let optional = |index: Option<NonZeroU32>| index.map_or(0, NonZeroU32::get);
        [
            hit.source,
            hit.name,
            hit.facet,
            hit.start,
            hit.end,
            hit.start_line,
            hit.end_line,
            hit.snippet_line,
            optional(hit.snippet),
            optional(hit.target),
            optional(hit.candidates),
            optional(hit.repeats),
        ]
    }
}

impl From<[u32; 12]> for HitLocator {
    fn from(fields: [u32; 12]) -> Self {
        let [
            source,
            name,
            facet,
            start,
            end,
            start_line,
            end_line,
            snippet_line,
            rest @ ..,
        ] = fields;
        let [snippet, target, candidates, repeats] = rest.map(NonZeroU32::new);
        Self {
            source,
            name,
            facet,
            start,
            end,
            start_line,
            end_line,
            snippet_line,
            snippet,
            target,
            candidates,
            repeats,
        }
    }
}

/// The attributes that repeat across the hits of one query lane.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
struct HitFacet {
    kind: Box<str>,
    container: Option<Box<str>>,
    provenance: Option<Box<str>>,
    resolution: Option<Box<str>>,
    differs: bool,
}

/// A file and the content revision its spans address.
#[derive(Debug, Deserialize, Serialize)]
struct SourceVersion {
    path: Box<str>,
    revision: Option<Box<str>>,
}

/// A definition's name and span within one source.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
struct TargetSpan {
    source: u32,
    name: u32,
    start: u32,
    end: u32,
}

const _: () = assert!(size_of::<TargetSpan>() <= 16);

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum PackedEntry {
    Hit(HitLocator),
    Commit(Box<CommitEntry>),
    Change(Box<ChangeEntry>),
}

/// Table positions are one-based only where a locator field is optional.
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct PackedEntries {
    strings: Vec<Box<str>>,
    sources: Vec<SourceVersion>,
    facets: Vec<HitFacet>,
    targets: Vec<TargetSpan>,
    candidate_lists: Vec<Box<[u32]>>,
    entries: Vec<PackedEntry>,
}

fn corrupt() -> crate::index_error::IndexError {
    coded!(
        ResultUnavailable,
        "stored result entry is invalid; search again"
    )
    .into()
}

fn row<T>(rows: &[T], position: u32) -> Result<&T> {
    rows.get(position as usize).ok_or_else(corrupt)
}

impl PackedEntries {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Expands the entries in `range` with the handles they have in set `id`.
    pub fn window(&self, id: &str, range: Range<usize>) -> Result<Vec<ResultEntry>> {
        let mut lists: HashMap<NonZeroU32, Arc<[DefinitionTarget]>> = HashMap::new();
        let first = range.start;
        let entries = self.entries.get(range).ok_or_else(corrupt)?;
        entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let mut entry = match entry {
                    PackedEntry::Hit(hit) => ResultEntry::LiveSource(self.hit(hit, &mut lists)?),
                    PackedEntry::Commit(commit) => ResultEntry::Commit(commit.clone()),
                    PackedEntry::Change(change) => ResultEntry::Change(change.clone()),
                };
                entry.set_handle(format!("{id}:{}", first + index + 1));
                Ok(entry)
            })
            .collect()
    }

    fn string(&self, position: u32) -> Result<Box<str>> {
        row(&self.strings, position).cloned()
    }

    fn target(&self, position: u32) -> Result<DefinitionTarget> {
        let span = row(&self.targets, position)?;
        let source = row(&self.sources, span.source)?;
        Ok(DefinitionTarget {
            path: source.path.clone(),
            revision: source.revision.clone().ok_or_else(corrupt)?,
            name: self.string(span.name)?,
            start: span.start,
            end: span.end,
        })
    }

    fn hit(
        &self,
        hit: &HitLocator,
        lists: &mut HashMap<NonZeroU32, Arc<[DefinitionTarget]>>,
    ) -> Result<Hit> {
        let source = row(&self.sources, hit.source)?;
        let facet = row(&self.facets, hit.facet)?.clone();
        let candidates = match hit.candidates {
            None => Arc::default(),
            Some(list) => match lists.get(&list) {
                Some(shared) => Arc::clone(shared),
                None => {
                    let targets = row(&self.candidate_lists, list.get() - 1)?;
                    let shared: Arc<[DefinitionTarget]> = targets
                        .iter()
                        .map(|target| self.target(*target))
                        .collect::<Result<_>>()?;
                    lists.insert(list, Arc::clone(&shared));
                    shared
                }
            },
        };
        let snippet = hit
            .snippet
            .map(|text| -> Result<Snippet> {
                Ok(Snippet {
                    text: self.string(text.get() - 1)?,
                    line: hit.snippet_line,
                })
            })
            .transpose()?;
        let target = hit
            .target
            .map(|target| self.target(target.get() - 1))
            .transpose()?;
        let extras = HitExtras {
            revision: source.revision.clone(),
            container: facet.container,
            provenance: facet.provenance,
            resolution: facet.resolution,
            candidates,
            target,
            snippet,
        };
        Ok(Hit {
            handle: Box::default(),
            path: source.path.clone(),
            name: self.string(hit.name)?,
            kind: facet.kind,
            start: hit.start,
            end: hit.end,
            start_line: hit.start_line,
            end_line: hit.end_line,
            repeats: hit.repeats,
            differs: facet.differs,
            extras: (!extras.is_empty()).then(|| Box::new(extras)),
        })
    }
}

#[cfg(test)]
mod tests;
