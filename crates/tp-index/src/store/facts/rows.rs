//! Decoded rows of one facts blob.
use tp_extract::{DefIndex, DefinitionKind, RelationshipKind};

/// One definition; `name` and `container` are string positions.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FactDefinition {
    pub(crate) name: u32,
    pub(crate) container: Option<u32>,
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) kind: DefinitionKind,
}

const _: () = assert!(size_of::<FactDefinition>() <= 24);

/// One occurrence of a looked-up name. `ordinal` is its extraction position.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FactOccurrence {
    pub(crate) ordinal: u32,
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) target: Option<DefIndex>,
    /// Position in [`FactsView::tag`].
    pub(crate) tag: u32,
    pub(super) candidates_start: u32,
    pub(super) candidates_len: u32,
}

const _: () = assert!(size_of::<FactOccurrence>() <= 32);

/// One relationship; `source` and `target` are definition positions.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FactRelationship {
    pub(crate) source: u32,
    pub(crate) target: Option<DefIndex>,
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) kind: RelationshipKind,
    pub(super) provenance: FactProvenance,
}

const _: () = assert!(size_of::<FactRelationship>() <= 32);

/// A provenance tag: a static code, or a string position.
#[derive(Clone, Copy, Debug)]
pub(super) enum FactProvenance {
    Static(u8),
    Dynamic(u32),
}

/// A name's occurrences in one file; candidate lists share one buffer.
#[derive(Debug, Default)]
pub(crate) struct FactOccurrences {
    pub(crate) rows: Vec<FactOccurrence>,
    pub(super) candidates: Vec<u32>,
}

impl FactOccurrences {
    /// Definition positions `occurrence` may refer to.
    pub(crate) fn candidates(&self, occurrence: &FactOccurrence) -> &[u32] {
        let start = occurrence.candidates_start as usize;
        self.candidates
            .get(start..start + occurrence.candidates_len as usize)
            .unwrap_or_default()
    }
}
