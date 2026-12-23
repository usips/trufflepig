//! What a live scan read and matched, merged from its workers.
use super::ScanStop;
use crate::results::Hit;

/// One matching line and whether it declares the whole matched name.
#[derive(Debug)]
pub(super) struct LineMatch {
    pub hit: Hit,
    pub declares: bool,
}

#[derive(Debug, Default)]
pub(super) struct ScannedFiles {
    /// Matching lines in the order of the scanned paths, then by line.
    pub matches: Vec<LineMatch>,
    pub checked: usize,
    pub excluded: usize,
    pub failures: usize,
    pub failed_paths: Vec<String>,
    /// Listed files not read to the end because the scan stopped.
    pub unscanned: usize,
    /// More than the hit limit matched.
    pub capped: bool,
    pub stop: Option<ScanStop>,
}

/// Matching lines of the file at `index` in the scanned paths.
pub(super) struct FileMatches {
    pub index: usize,
    pub lines: Vec<LineMatch>,
}

/// The files one worker claimed.
#[derive(Default)]
pub(super) struct WorkerPart {
    pub files: Vec<FileMatches>,
    pub totals: ScannedFiles,
}

/// Joins worker parts in reading order, whatever order they finished in.
pub(super) fn merge(parts: Vec<WorkerPart>, listed: usize) -> ScannedFiles {
    let mut files = Vec::with_capacity(parts.iter().map(|part| part.files.len()).sum());
    let mut merged = ScannedFiles::default();
    for part in parts {
        files.extend(part.files);
        merged.checked += part.totals.checked;
        merged.excluded += part.totals.excluded;
        merged.failures += part.totals.failures;
        merged.failed_paths.extend(part.totals.failed_paths);
        merged.stop = match (merged.stop, part.totals.stop) {
            (Some(ScanStop::Cancelled), _) | (_, Some(ScanStop::Cancelled)) => {
                Some(ScanStop::Cancelled)
            }
            (old, new) => old.or(new),
        };
    }
    if merged.stop.is_some() {
        merged.unscanned = listed - merged.checked - merged.excluded - merged.failures;
    }
    files.sort_unstable_by_key(|file: &FileMatches| file.index);
    merged.matches = files.into_iter().flat_map(|file| file.lines).collect();
    merged.failed_paths.sort_unstable();
    merged
}

impl ScannedFiles {
    pub(super) fn capped_at(mut self, limit: usize) -> Self {
        self.capped = self.matches.len() > limit;
        self.matches.truncate(limit);
        self
    }
}
