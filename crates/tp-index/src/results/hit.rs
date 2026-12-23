//! Compact hit and target records; cold optional metadata is boxed off [`Hit`]
//! so hot hit lists stay within 96 bytes per entry.

mod hit_serde;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use std::{num::NonZeroU32, sync::Arc};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DefinitionTarget {
    pub path: Box<str>,
    pub revision: Box<str>,
    pub name: Box<str>,
    pub start: u32,
    pub end: u32,
}

const _: () = assert!(size_of::<DefinitionTarget>() <= 56);

impl DefinitionTarget {
    pub fn new(
        path: impl Into<Box<str>>,
        revision: impl Into<Box<str>>,
        start: usize,
        end: usize,
        name: impl Into<Box<str>>,
    ) -> Self {
        Self {
            path: path.into(),
            revision: revision.into(),
            name: name.into(),
            start: clamp_u32(start),
            end: clamp_u32(end),
        }
    }

    pub const fn start_usize(&self) -> usize {
        self.start as usize
    }

    pub const fn end_usize(&self) -> usize {
        self.end as usize
    }
}

/// One trimmed source line (at most 120 characters) previewing a hit. It locates
/// evidence; it is not a verified read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub text: Box<str>,
    pub line: u32,
}

const _: () = assert!(size_of::<Snippet>() <= 24);

impl Snippet {
    pub fn new(line: usize, text: impl Into<Box<str>>) -> Self {
        Self {
            text: text.into(),
            line: clamp_u32(line),
        }
    }

    pub const fn line_usize(&self) -> usize {
        self.line as usize
    }
}

/// Cold/optional hit metadata boxed off [`Hit`] when present.
#[derive(Clone, Debug, Default)]
pub struct HitExtras {
    pub revision: Option<Box<str>>,
    pub container: Option<Box<str>>,
    pub provenance: Option<Box<str>>,
    pub resolution: Option<Box<str>>,
    /// Shared by every `refs` row that resolves to the same definitions.
    pub candidates: Arc<[DefinitionTarget]>,
    pub target: Option<DefinitionTarget>,
    pub snippet: Option<Snippet>,
}

impl HitExtras {
    pub fn is_empty(&self) -> bool {
        self.revision.is_none()
            && self.container.is_none()
            && self.provenance.is_none()
            && self.resolution.is_none()
            && self.candidates.is_empty()
            && self.target.is_none()
            && self.snippet.is_none()
    }
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub handle: Box<str>,
    pub path: Box<str>,
    pub name: Box<str>,
    pub kind: Box<str>,
    pub start: u32,
    pub end: u32,
    pub start_line: u32,
    pub end_line: u32,
    /// Sites collapsed into this row (at least 2) when `refs` merges one line's
    /// identical occurrences; absent otherwise.
    pub repeats: Option<NonZeroU32>,
    /// The hit is from a parent index whose worktree file has changed.
    pub differs: bool,
    pub extras: Option<Box<HitExtras>>,
}

const _: () = assert!(size_of::<Hit>() <= 96);

impl Hit {
    pub fn new(
        path: impl Into<Box<str>>,
        start: usize,
        end: usize,
        start_line: usize,
        end_line: usize,
        name: impl Into<Box<str>>,
        kind: impl Into<Box<str>>,
    ) -> Self {
        Self {
            handle: Box::default(),
            path: path.into(),
            name: name.into(),
            kind: kind.into(),
            start: clamp_u32(start),
            end: clamp_u32(end),
            start_line: clamp_u32(start_line),
            end_line: clamp_u32(end_line),
            repeats: None,
            differs: false,
            extras: None,
        }
    }

    pub const fn start_usize(&self) -> usize {
        self.start as usize
    }

    pub const fn end_usize(&self) -> usize {
        self.end as usize
    }

    pub const fn start_line_usize(&self) -> usize {
        self.start_line as usize
    }

    pub const fn end_line_usize(&self) -> usize {
        self.end_line as usize
    }

    pub const fn repeats_usize(&self) -> Option<usize> {
        match self.repeats {
            Some(value) => Some(value.get() as usize),
            None => None,
        }
    }

    pub fn set_repeats(&mut self, repeats: Option<usize>) {
        self.repeats = repeats.and_then(|value| NonZeroU32::new(clamp_u32(value)));
    }

    pub fn revision(&self) -> Option<&str> {
        self.extras.as_deref().and_then(|e| e.revision.as_deref())
    }

    pub fn container(&self) -> Option<&str> {
        self.extras.as_deref().and_then(|e| e.container.as_deref())
    }

    pub fn provenance(&self) -> Option<&str> {
        self.extras.as_deref().and_then(|e| e.provenance.as_deref())
    }

    pub fn resolution(&self) -> Option<&str> {
        self.extras.as_deref().and_then(|e| e.resolution.as_deref())
    }

    pub fn candidates(&self) -> &[DefinitionTarget] {
        self.extras.as_deref().map_or(&[], |e| &e.candidates)
    }

    pub fn target(&self) -> Option<&DefinitionTarget> {
        self.extras.as_deref().and_then(|e| e.target.as_ref())
    }

    pub fn snippet(&self) -> Option<&Snippet> {
        self.extras.as_deref().and_then(|e| e.snippet.as_ref())
    }

    pub fn extras_mut(&mut self) -> &mut HitExtras {
        self.extras
            .get_or_insert_with(|| Box::new(HitExtras::default()))
    }

    pub fn with_revision(mut self, revision: Option<impl Into<Box<str>>>) -> Self {
        if let Some(revision) = revision {
            self.extras_mut().revision = Some(revision.into());
        }
        self
    }

    pub fn with_container(mut self, container: Option<impl Into<Box<str>>>) -> Self {
        if let Some(container) = container {
            self.extras_mut().container = Some(container.into());
        }
        self
    }

    pub fn with_provenance(mut self, provenance: Option<impl Into<Box<str>>>) -> Self {
        if let Some(provenance) = provenance {
            self.extras_mut().provenance = Some(provenance.into());
        }
        self
    }

    pub fn with_resolution(mut self, resolution: Option<impl Into<Box<str>>>) -> Self {
        if let Some(resolution) = resolution {
            self.extras_mut().resolution = Some(resolution.into());
        }
        self
    }

    pub fn with_candidates(mut self, candidates: Vec<DefinitionTarget>) -> Self {
        if !candidates.is_empty() {
            self.extras_mut().candidates = candidates.into();
        }
        self
    }

    pub fn with_target(mut self, target: Option<DefinitionTarget>) -> Self {
        if let Some(target) = target {
            self.extras_mut().target = Some(target);
        }
        self
    }

    pub fn with_snippet(mut self, snippet: Option<Snippet>) -> Self {
        if let Some(snippet) = snippet {
            self.extras_mut().snippet = Some(snippet);
        }
        self
    }

    pub fn set_revision(&mut self, revision: Option<impl Into<Box<str>>>) {
        self.set_extra_option(revision.map(Into::into), |e| &mut e.revision);
    }

    pub fn set_provenance(&mut self, provenance: Option<impl Into<Box<str>>>) {
        self.set_extra_option(provenance.map(Into::into), |e| &mut e.provenance);
    }

    pub fn set_snippet(&mut self, snippet: Option<Snippet>) {
        self.set_extra_option(snippet, |e| &mut e.snippet);
    }

    pub fn set_candidates(&mut self, candidates: Vec<DefinitionTarget>) {
        if candidates.is_empty() {
            if let Some(extras) = self.extras.as_deref_mut() {
                extras.candidates = Arc::default();
            }
        } else {
            self.extras_mut().candidates = candidates.into();
        }
    }

    pub fn set_target(&mut self, target: Option<DefinitionTarget>) {
        self.set_extra_option(target, |e| &mut e.target);
    }

    fn set_extra_option<T>(
        &mut self,
        value: Option<T>,
        slot: impl FnOnce(&mut HitExtras) -> &mut Option<T>,
    ) {
        match value {
            Some(value) => *slot(self.extras_mut()) = Some(value),
            None => {
                if let Some(extras) = self.extras.as_deref_mut() {
                    *slot(extras) = None;
                }
            }
        }
    }
}

pub(crate) fn clamp_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}
