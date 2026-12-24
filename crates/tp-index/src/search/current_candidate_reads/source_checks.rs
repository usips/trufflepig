//! Compares the files of a hit list with the revisions their hits were indexed
//! from, by hashing current bytes on the shared read threads.
use super::UnverifiedPaths;
use crate::{
    index_error::Result,
    results::Hit,
    search::bounded_reads::{SharedReader, on_workers},
    store::Store,
};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};
use tp_kernel::{
    coded_error::{CodeDetail, ErrorCode},
    identity::ContentRevision,
};
use tp_runtime::query_deadline::QueryDeadline;

/// What a file's current bytes say about its indexed hits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SourceState {
    Current,
    Changed,
    Missing,
    /// Not comparable, with the reason coverage reports.
    Unverified(&'static str),
}

/// One file and the revision its hits carry.
struct IndexedSource<'h> {
    path: &'h str,
    revision: &'h str,
}

/// The state of every file whose hits carry a revision.
pub(super) struct SourceChecks {
    states: HashMap<Box<str>, SourceState>,
    reader: SharedReader,
}

impl SourceChecks {
    /// Checks files in hit order. Time running out leaves the rest unverified,
    /// unless nothing was checked; a cancelled request fails.
    pub(super) fn run(store: &Store, hits: &[Hit], deadline: &QueryDeadline) -> Result<Self> {
        let mut seen = HashSet::with_capacity(hits.len());
        let files: Vec<IndexedSource<'_>> = hits
            .iter()
            .filter_map(|hit| {
                Some(IndexedSource {
                    path: hit.path.as_ref(),
                    revision: hit.revision()?,
                })
            })
            .filter(|file| seen.insert(file.path))
            .collect();
        let reader = SharedReader::default();
        // The rest of the budget re-extracts changed files and renders the page.
        let reading = deadline.capped(deadline.remaining().mul_f32(0.75));
        let root = store.root.as_path();
        let parts = on_workers(files.len(), |queue| {
            let mut states = Vec::with_capacity(files.len().min(256));
            while let Some(file) = files.get(queue.claim()) {
                if reading.expired() {
                    break;
                }
                states.push((Box::<str>::from(file.path), state_of(&reader, root, file)));
            }
            states
        });
        let mut states: HashMap<_, _> = parts.into_iter().flatten().collect();
        if deadline.cancelled() || (states.is_empty() && !files.is_empty()) {
            return Err(coded!(TimedOut, "current-source recheck deadline expired")
                .with_detail(CodeDetail::CurrentSourceRecheck)
                .into());
        }
        for file in &files {
            states
                .entry(file.path.into())
                .or_insert(SourceState::Unverified("deadline"));
        }
        Ok(Self { states, reader })
    }

    /// Current bytes of a file that changed since it was indexed. Removed files
    /// get an empty replacement and incomparable ones are recorded.
    pub(super) fn changed_source(
        &self,
        store: &Store,
        path: &str,
        replacements: &mut HashMap<String, Vec<Hit>>,
        unverified: &mut UnverifiedPaths,
    ) -> Option<Vec<u8>> {
        match self.states.get(path)? {
            SourceState::Current => None,
            SourceState::Missing => {
                replacements.insert(path.to_owned(), Vec::new());
                None
            }
            SourceState::Unverified(reason) => {
                unverified.record(path, reason);
                None
            }
            SourceState::Changed => match self.reader.read(&store.root, path) {
                Ok(bytes) => Some(bytes),
                Err(_) => {
                    unverified.record(path, "read_error");
                    None
                }
            },
        }
    }
}

fn state_of(reader: &SharedReader, root: &Path, file: &IndexedSource<'_>) -> SourceState {
    match reader.read(root, file.path) {
        Ok(bytes) if ContentRevision::of(&bytes).to_string() == file.revision => {
            SourceState::Current
        }
        Ok(bytes) if bytes.contains(&0) => SourceState::Unverified("binary"),
        Ok(_) => SourceState::Changed,
        Err(error) if super::missing(&error) => SourceState::Missing,
        Err(error) if ErrorCode::SourceExcluded.matches(&error) => {
            SourceState::Unverified("oversized")
        }
        Err(_) => SourceState::Unverified("read_error"),
    }
}
