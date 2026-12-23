//! Matches candidate files on a bounded set of threads. Workers claim files in
//! reading order and finish what they claim, so the finished files always form
//! a prefix and a capped scan returns the same hits on every run.
use super::{
    ScanPoll, ScanStop,
    candidate_files::FAILED_PATH_SAMPLE,
    declared_name,
    scanned_files::{FileMatches, LineMatch, ScannedFiles, WorkerPart, merge},
};
use crate::{
    index_error::Result,
    results::Hit,
    search::snippets,
    source::{self, MAX_READ_BYTES},
};
use std::{
    path::Path,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};
use tp_kernel::{coded_error::ErrorCode, path_codec::decode_path};

/// Most threads one scan uses.
const MAX_WORKERS: usize = 8;
/// Files that justify one more thread.
const FILES_PER_WORKER: usize = 32;
/// Files above this size are read one at a time across all workers, so a scan
/// holds at most `MAX_WORKERS` of these plus one file of `MAX_READ_BYTES`.
const SHARED_READ_BYTES: usize = 1024 * 1024;
const MATCHES_PER_POLL: usize = 64;

/// Lines after which workers claim no more files, and lines kept per file.
#[derive(Clone, Copy)]
struct ScanLimits {
    total: usize,
    per_file: usize,
}

struct Scan<'a> {
    root: &'a Path,
    paths: &'a [String],
    regex: &'a regex::bytes::Regex,
    kind: &'a str,
    limits: ScanLimits,
    poll: &'a ScanPoll<'a>,
    next: AtomicUsize,
    matched: AtomicUsize,
    large_read: Mutex<()>,
}

/// Every matching line, up to `limit` in reading order.
pub(super) fn scan(
    root: &Path,
    paths: &[String],
    regex: &regex::bytes::Regex,
    kind: &str,
    limit: usize,
    poll: &ScanPoll<'_>,
) -> ScannedFiles {
    run(
        root,
        paths,
        regex,
        kind,
        ScanLimits {
            total: limit + 1,
            per_file: limit + 1,
        },
        poll,
    )
    .capped_at(limit)
}

/// The first matching line of each of the first `files` matching files.
pub(super) fn scan_first_matches(
    root: &Path,
    paths: &[String],
    regex: &regex::bytes::Regex,
    files: usize,
    poll: &ScanPoll<'_>,
) -> ScannedFiles {
    run(
        root,
        paths,
        regex,
        "",
        ScanLimits {
            total: files,
            per_file: 1,
        },
        poll,
    )
}

fn run(
    root: &Path,
    paths: &[String],
    regex: &regex::bytes::Regex,
    kind: &str,
    limits: ScanLimits,
    poll: &ScanPoll<'_>,
) -> ScannedFiles {
    let scan = Scan {
        root,
        paths,
        regex,
        kind,
        limits,
        poll,
        next: AtomicUsize::new(0),
        matched: AtomicUsize::new(0),
        large_read: Mutex::new(()),
    };
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_WORKERS)
        .min(paths.len().div_ceil(FILES_PER_WORKER))
        .max(1);
    let mut parts: Vec<WorkerPart> = Vec::with_capacity(workers);
    std::thread::scope(|scope| {
        let spawned: Vec<_> = (1..workers).map(|_| scope.spawn(|| scan.work())).collect();
        parts.push(scan.work());
        for worker in spawned {
            match worker.join() {
                Ok(part) => parts.push(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });
    merge(parts, paths.len())
}

impl Scan<'_> {
    fn work(&self) -> WorkerPart {
        let mut part = WorkerPart::default();
        while self.matched.load(Ordering::Relaxed) < self.limits.total {
            let index = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(path) = self.paths.get(index) else {
                break;
            };
            if let Some(stop) = (self.poll)(Some(path)) {
                part.totals.stop = Some(stop);
                break;
            }
            let mut lines = Vec::new();
            match self.scan_file(path, &mut lines) {
                Ok(FileOutcome::Read) => part.totals.checked += 1,
                Ok(FileOutcome::Excluded) => part.totals.excluded += 1,
                Ok(FileOutcome::Stopped(stop)) => part.totals.stop = Some(stop),
                Err(_) => {
                    part.totals.failures += 1;
                    if part.totals.failed_paths.len() < FAILED_PATH_SAMPLE {
                        part.totals
                            .failed_paths
                            .push(format!("{path} (read_error)"));
                    }
                }
            }
            if !lines.is_empty() {
                self.matched.fetch_add(lines.len(), Ordering::Relaxed);
                part.files.push(FileMatches { index, lines });
            }
            if part.totals.stop.is_some() {
                break;
            }
        }
        part
    }

    /// Oversized and binary files are excluded by contract, not unsearched.
    fn read(&self, path: &str) -> Result<Option<Vec<u8>>> {
        let relative = decode_path(path)?;
        let read = match source::read_contained(self.root, &relative, SHARED_READ_BYTES) {
            Err(error) if ErrorCode::SourceExcluded.matches(&error) => {
                let _one_at_a_time = self
                    .large_read
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                source::read_contained(self.root, &relative, MAX_READ_BYTES)
            }
            read => read,
        };
        match read {
            Ok(bytes) => Ok((!bytes.contains(&0)).then_some(bytes)),
            Err(error) if ErrorCode::SourceExcluded.matches(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn scan_file(&self, path: &str, lines: &mut Vec<LineMatch>) -> Result<FileOutcome> {
        let Some(bytes) = self.read(path)? else {
            return Ok(FileOutcome::Excluded);
        };
        let mut matches = self.regex.find_iter(&bytes).peekable();
        if matches.peek().is_none() {
            return Ok(FileOutcome::Read);
        }
        let revision = blake3::hash(&bytes).to_hex().to_string();
        let extraction = (!self.kind.is_empty()).then(|| tp_extract::extract(path, &bytes));
        // One hit per matching line: later matches on the same line add nothing.
        let mut previous_line = None;
        for (index, matched) in matches.enumerate() {
            if index % MATCHES_PER_POLL == MATCHES_PER_POLL - 1
                && let Some(stop) = (self.poll)(None)
            {
                return Ok(FileOutcome::Stopped(stop));
            }
            let (start_line, end_line) = source::line_span(&bytes, matched.start(), matched.end());
            if previous_line == Some(start_line) {
                continue;
            }
            let definition = extraction.as_ref().and_then(|extraction| {
                extraction
                    .definitions
                    .iter()
                    .filter(|definition| {
                        definition.start_usize() <= matched.start()
                            && definition.end_usize() >= matched.end()
                            && definition.kind == self.kind
                    })
                    .min_by_key(|definition| definition.end - definition.start)
            });
            if extraction.is_some() && definition.is_none() {
                continue;
            }
            previous_line = Some(start_line);
            let name: String = String::from_utf8_lossy(matched.as_bytes())
                .chars()
                .take(96)
                .collect();
            let hit = Hit::new(
                path,
                matched.start(),
                matched.end(),
                start_line,
                end_line,
                name,
                definition.map_or("region", |definition| definition.kind.as_str()),
            )
            .with_revision(Some(revision.as_str()))
            .with_container(definition.map(|definition| definition.name.as_ref()))
            .with_provenance(Some("live_regex"))
            .with_snippet(snippets::preview(
                &bytes,
                matched.start(),
                matched.end(),
                start_line,
                &[],
                "",
            ));
            lines.push(LineMatch {
                hit,
                declares: declared_name::covered_by(&bytes, matched.range()),
            });
            if lines.len() >= self.limits.per_file {
                break;
            }
        }
        Ok(FileOutcome::Read)
    }
}

enum FileOutcome {
    Read,
    Excluded,
    /// Lines found before the stop are kept; the file still counts as unread.
    Stopped(ScanStop),
}
