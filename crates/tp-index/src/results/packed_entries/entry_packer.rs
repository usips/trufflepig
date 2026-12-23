//! Interns the repeated parts of result entries into [`PackedEntries`] tables.

use super::{HitFacet, HitLocator, PackedEntries, PackedEntry, SourceVersion, TargetSpan};
use crate::results::{DefinitionTarget, Hit, ResultEntry};
use std::{collections::HashMap, hash::Hash, num::NonZeroU32};

/// Assigns dense positions to distinct values in first-seen order.
struct Interner<T>(HashMap<T, u32>);

impl<T: Eq + Hash> Interner<T> {
    fn position(&mut self, value: T) -> u32 {
        let next = self.0.len() as u32;
        *self.0.entry(value).or_insert(next)
    }

    fn into_rows(self) -> Vec<T> {
        let mut rows: Vec<(T, u32)> = self.0.into_iter().collect();
        rows.sort_unstable_by_key(|(_, position)| *position);
        rows.into_iter().map(|(value, _)| value).collect()
    }
}

#[derive(Eq, Hash, PartialEq)]
struct SourceKey<'a> {
    path: &'a str,
    revision: Option<&'a str>,
}

struct Packer<'a> {
    strings: Interner<&'a str>,
    sources: Interner<SourceKey<'a>>,
    facets: Interner<HitFacet>,
    targets: Interner<TargetSpan>,
    candidate_lists: Interner<Box<[u32]>>,
    /// Lists already packed, by address: `refs` rows share one allocation.
    shared_lists: HashMap<*const DefinitionTarget, NonZeroU32>,
}

fn one_based(position: u32) -> Option<NonZeroU32> {
    NonZeroU32::new(position + 1)
}

impl<'a> Packer<'a> {
    fn target(&mut self, target: &'a DefinitionTarget) -> u32 {
        let span = TargetSpan {
            source: self.sources.position(SourceKey {
                path: &target.path,
                revision: Some(&target.revision),
            }),
            name: self.strings.position(&target.name),
            start: target.start,
            end: target.end,
        };
        self.targets.position(span)
    }

    fn candidates(&mut self, candidates: &'a [DefinitionTarget]) -> Option<NonZeroU32> {
        if candidates.is_empty() {
            return None;
        }
        if let Some(known) = self.shared_lists.get(&candidates.as_ptr()) {
            return Some(*known);
        }
        let list = candidates
            .iter()
            .map(|target| self.target(target))
            .collect();
        let position = one_based(self.candidate_lists.position(list))?;
        self.shared_lists.insert(candidates.as_ptr(), position);
        Some(position)
    }

    fn hit(&mut self, hit: &'a Hit) -> HitLocator {
        let facet = HitFacet {
            kind: hit.kind.clone(),
            container: hit.container().map(Into::into),
            provenance: hit.provenance().map(Into::into),
            resolution: hit.resolution().map(Into::into),
            differs: hit.differs,
        };
        let snippet = hit.snippet();
        HitLocator {
            source: self.sources.position(SourceKey {
                path: &hit.path,
                revision: hit.revision(),
            }),
            name: self.strings.position(&hit.name),
            facet: self.facets.position(facet),
            start: hit.start,
            end: hit.end,
            start_line: hit.start_line,
            end_line: hit.end_line,
            snippet_line: snippet.map_or(0, |snippet| snippet.line),
            snippet: snippet.and_then(|snippet| one_based(self.strings.position(&snippet.text))),
            target: hit
                .target()
                .and_then(|target| one_based(self.target(target))),
            candidates: self.candidates(hit.candidates()),
            repeats: hit.repeats,
        }
    }
}

impl PackedEntries {
    /// Packs `entries` without their handles, which [`Self::window`] derives.
    pub fn pack<'a>(entries: impl ExactSizeIterator<Item = &'a ResultEntry>) -> Self {
        let mut packer = Packer {
            strings: Interner(HashMap::with_capacity(entries.len())),
            sources: Interner(HashMap::with_capacity(entries.len() / 4)),
            facets: Interner(HashMap::new()),
            targets: Interner(HashMap::new()),
            candidate_lists: Interner(HashMap::new()),
            shared_lists: HashMap::new(),
        };
        let entries = entries
            .map(|entry| match entry {
                ResultEntry::LiveSource(hit) => PackedEntry::Hit(packer.hit(hit)),
                ResultEntry::Commit(commit) => PackedEntry::Commit(commit.clone()),
                ResultEntry::Change(change) => PackedEntry::Change(change.clone()),
            })
            .collect();
        Self {
            strings: packer
                .strings
                .into_rows()
                .into_iter()
                .map(Into::into)
                .collect(),
            sources: packer
                .sources
                .into_rows()
                .into_iter()
                .map(|source| SourceVersion {
                    path: source.path.into(),
                    revision: source.revision.map(Into::into),
                })
                .collect(),
            facets: packer.facets.into_rows(),
            targets: packer.targets.into_rows(),
            candidate_lists: packer.candidate_lists.into_rows(),
            entries,
        }
    }
}
