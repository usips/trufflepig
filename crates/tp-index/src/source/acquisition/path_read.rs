//! Current-file reads use result handles when available and stateless cursors otherwise.

use super::super::{current_span, normalize_relative};
use super::{AcquiredSource, MAX_READ_BYTES};
use crate::{
    index_error::Result,
    results::{self, Hit, ResultEntry},
    search::InvocationDirectory,
    store::Store,
};
use std::{
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};
use tp_kernel::{
    coded_error::{CodedContext, ErrorCode},
    identity::{ByteSpan, ContentRevision},
};

mod current_path_reader;
mod missing_path;
mod stateless_path_read;
#[cfg(test)]
mod tests;
pub use current_path_reader::CurrentPathReader;
use missing_path::{LineRange, diagnose_missing_path, past_end_advice, single_line_target};
pub use stateless_path_read::{cursor_matches_root, stateless_hit_handle};

#[derive(Clone, Copy)]
enum PathResultStorage<'a> {
    BestEffort(&'a Store),
    Disabled,
}

pub(super) fn acquire_path(
    store: &Store,
    target: &str,
    origin: &InvocationDirectory,
) -> Result<AcquiredSource> {
    let deadline = store
        .query_deadline()
        .cloned()
        .unwrap_or_else(tp_runtime::query_deadline::QueryDeadline::start);
    let reader = CurrentPathReader::open(&store.root, None)?
        .with_index_hints(store.index_cache(), &deadline);
    acquire_path_with_storage(
        &reader,
        target,
        origin,
        PathResultStorage::BestEffort(store),
    )
}

/// An explicit path read's file and the whole lines it asked for.
struct RequestedLines {
    relative: PathBuf,
    encoded: String,
    bytes: Vec<u8>,
    start: usize,
    end: usize,
}

fn read_requested(
    reader: &CurrentPathReader<'_>,
    target: &str,
    origin: &InvocationDirectory,
) -> Result<RequestedLines> {
    let has_path_prefix = target.starts_with("path:");
    let target = target.strip_prefix("path:").unwrap_or(target);
    let (path, lines, range) = match target.rsplit_once(':').and_then(|(path, range)| {
        range
            .split_once('-')
            .map(|(first, last)| (path, first, last, range))
    }) {
        Some((path, first, last, range)) => (
            path,
            LineRange {
                first: first.parse()?,
                last: last.parse()?,
            },
            Some(range),
        ),
        None => (
            target,
            LineRange {
                first: 1,
                last: usize::MAX,
            },
            None,
        ),
    };
    let requested = tp_kernel::path_codec::decode_path(path)?;
    let mut relative = match normalize_relative(&requested) {
        Some(relative) => relative,
        None if requested.is_absolute() => requested,
        None => {
            return Err(coded!(
                InvalidPath,
                "`{path}` leaves the selected root; use a root-relative path, or `--member NAME` for another member"
            )
            .into());
        }
    };
    let mut lines = lines;
    let read = |relative: &Path| reader.read(relative, MAX_READ_BYTES);
    let bytes = match read(&relative) {
        Ok(bytes) => bytes,
        // `PATH:N` names one line unless a file really has that name.
        Err(error)
            if ErrorCode::SourceUnavailable.matches(&error)
                && range.is_none()
                && let Some((file, line)) = single_line_target(path)
                && let Ok(bytes) = read(&file) =>
        {
            relative = file;
            lines = LineRange {
                first: line,
                last: line,
            };
            bytes
        }
        Err(error) if ErrorCode::SourceUnavailable.matches(&error) => {
            return Err(diagnose_missing_path(
                reader,
                origin,
                has_path_prefix,
                path,
                &relative,
                range,
                error,
            )?);
        }
        Err(error) => return Err(error),
    };
    let encoded = tp_kernel::path_codec::encode_path(&relative);
    let (start, end) = current_span(&bytes, lines.first, lines.last)
        .map_err(|error| past_end_advice(error, &encoded, &bytes, lines))?;
    Ok(RequestedLines {
        relative,
        encoded,
        bytes,
        start,
        end,
    })
}

fn acquire_path_with_storage(
    reader: &CurrentPathReader<'_>,
    target: &str,
    origin: &InvocationDirectory,
    result_storage: PathResultStorage<'_>,
) -> Result<AcquiredSource> {
    let RequestedLines {
        relative,
        encoded: encoded_path,
        bytes,
        start,
        end,
    } = read_requested(reader, target, origin)?;
    let revision = ContentRevision::of(&bytes);
    let revision_text = revision.to_string();
    let handle = match result_storage {
        PathResultStorage::Disabled => {
            stateless_handle(reader.root, &relative, start, end, &revision_text)
        }
        PathResultStorage::BestEffort(store) => {
            let (start_line, end_line) = super::super::line_span(&bytes, start, end);
            let hit = Hit::new(
                encoded_path.as_str(),
                start,
                end,
                start_line,
                end_line,
                encoded_path.as_str(),
                "source_read",
            )
            .with_revision(Some(revision_text.as_str()))
            .with_provenance(Some("explicit_path_read"));
            let generation = store.generation()?;
            match results::save_entries(
                store,
                generation,
                serde_json::json!({}),
                vec![ResultEntry::LiveSource(hit)],
                false,
            ) {
                Ok(set) => format!("{set}:1"),
                Err(error)
                    if !ErrorCode::TimedOut.matches(&error)
                        && crate::store::is_index_cache_unavailable(&error) =>
                {
                    stateless_handle(&store.root, &relative, start, end, &revision_text)
                }
                Err(error) => return Err(error),
            }
        }
    };
    Ok(AcquiredSource {
        bytes,
        path: encoded_path,
        revision,
        span: ByteSpan::new(start, end)?,
        verified: false,
        handle,
        side: None,
        historical: None,
        definitions: None,
        freshness: None,
    })
}

fn acquire_path_continuation(
    reader: &CurrentPathReader<'_>,
    identity: &str,
    offset: usize,
) -> Result<AcquiredSource> {
    let cursor_err = || {
        coded!(
            InvalidCursor,
            "expected path:ROOT_DIGEST:ENCODED_PATH:START-END@BLAKE3"
        )
    };
    let encoded_identity = identity
        .strip_prefix("path:")
        .with_coded_context(cursor_err)?;
    let (expected_root, encoded_identity) = encoded_identity
        .split_once(':')
        .with_coded_context(cursor_err)?;
    let expected_root = PathCursorRootIdentity::parse(expected_root)?;
    if expected_root != PathCursorRootIdentity::for_root(reader.root) {
        return Err(coded!(
            InvalidCursor,
            "cursor belongs to a different repository root"
        )
        .into());
    }
    let (path_and_span, expected_revision) = encoded_identity
        .rsplit_once('@')
        .with_coded_context(cursor_err)?;
    let (encoded_path, requested_span) = path_and_span
        .rsplit_once(':')
        .with_coded_context(cursor_err)?;
    let (start, end) = requested_span
        .split_once('-')
        .with_coded_context(|| coded!(InvalidCursor, "expected original byte bounds"))?;
    let start = start
        .parse::<usize>()
        .with_coded_context(|| coded!(InvalidCursor, "invalid original start byte"))?;
    let end = end
        .parse::<usize>()
        .with_coded_context(|| coded!(InvalidCursor, "invalid original end byte"))?;
    let revision = ContentRevision::parse(expected_revision)
        .with_coded_context(|| coded!(InvalidCursor, "invalid source revision"))?;
    let relative = tp_kernel::path_codec::decode_path(encoded_path)
        .with_coded_context(|| coded!(InvalidCursor, "invalid encoded path"))?;
    if tp_kernel::path_codec::encode_path(&relative) != encoded_path {
        return Err(coded!(InvalidCursor, "path is not canonically encoded").into());
    }
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(coded!(InvalidCursor, "path is outside the configured root").into());
    }
    let bytes = reader.read(&relative, MAX_READ_BYTES)?;
    if ContentRevision::of(&bytes) != revision {
        return Err(coded!(
            StaleSource,
            "current path changed; start a new explicit path read"
        )
        .into());
    }
    let original_span = ByteSpan::new(start, end)
        .with_coded_context(|| coded!(InvalidCursor, "invalid original byte bounds"))?
        .validate(bytes.len())
        .with_coded_context(|| {
            coded!(InvalidCursor, "original byte bounds outside current source")
        })?;
    if !is_line_boundary(&bytes, original_span.start_usize())
        || !is_line_boundary(&bytes, original_span.end_usize())
    {
        return Err(coded!(
            InvalidCursor,
            "original byte bounds must be whole-line boundaries"
        )
        .into());
    }
    if offset < original_span.start_usize() || offset > original_span.end_usize() {
        return Err(coded!(InvalidCursor, "offset outside original source range").into());
    }
    if !is_line_boundary(&bytes, offset) {
        return Err(coded!(InvalidCursor, "offset must be a whole-line boundary").into());
    }
    Ok(AcquiredSource {
        bytes,
        path: tp_kernel::path_codec::encode_path(&relative),
        revision,
        span: ByteSpan::new(offset, original_span.end_usize())?,
        verified: false,
        handle: identity.into(),
        side: None,
        historical: None,
        definitions: None,
        freshness: None,
    })
}

fn stateless_handle(
    root: &Path,
    relative: &Path,
    start: usize,
    end: usize,
    revision: &str,
) -> String {
    let root_identity = PathCursorRootIdentity::for_root(root);
    format!(
        "path:{root_identity}:{}:{start}-{end}@{revision}",
        tp_kernel::path_codec::encode_path(relative),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PathCursorRootIdentity(blake3::Hash);

impl PathCursorRootIdentity {
    /// Hashes the bytes of the canonical `Store::root` path.
    fn for_root(root: &Path) -> Self {
        Self(blake3::hash(root.as_os_str().as_bytes()))
    }

    fn parse(value: &str) -> Result<Self> {
        let identity = blake3::Hash::from_hex(value)
            .with_coded_context(|| coded!(InvalidCursor, "invalid canonical root digest"))?;
        if identity.to_hex().as_str() != value {
            return Err(coded!(InvalidCursor, "root digest is not canonically encoded").into());
        }
        Ok(Self(identity))
    }
}

impl std::fmt::Display for PathCursorRootIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0.to_hex())
    }
}

fn is_line_boundary(bytes: &[u8], offset: usize) -> bool {
    offset == 0 || offset == bytes.len() || bytes.get(offset.saturating_sub(1)) == Some(&b'\n')
}
