//! Candidate source locators for failed path reads. The CLI owns command scope.
use super::CurrentPathReader;
use crate::{
    index_error::{IndexError, Result},
    search::InvocationDirectory,
    source::{MAX_READ_BYTES, line_at, normalize_relative},
    store::Store,
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tp_kernel::{
    coded_error::{CodeDetail, CodedFailure, ErrorCode},
    identity::ResultSetId,
};

/// One-based, inclusive lines of an explicit read.
#[derive(Clone, Copy)]
pub(super) struct LineRange {
    pub first: usize,
    pub last: usize,
}

/// Splits `PATH:N` into its file and one-based line.
pub(super) fn single_line_target(path: &str) -> Option<(PathBuf, usize)> {
    let (file, line) = path.rsplit_once(':')?;
    let line = line.parse().ok().filter(|&line| line > 0)?;
    let file = tp_kernel::path_codec::decode_path(file).ok()?;
    Some((normalize_relative(&file)?, line))
}

/// Adds the file's length to a range that starts past its end, with a read of the
/// same size that ends at the last line.
pub(super) fn past_end_advice(
    error: IndexError,
    path: &str,
    bytes: &[u8],
    LineRange { first, last }: LineRange,
) -> IndexError {
    let total = match bytes.last() {
        None => 0,
        Some(_) => line_at(bytes, bytes.len() - 1),
    };
    let Some(range) = error
        .coded_error()
        .filter(|error| error.code() == ErrorCode::InvalidRange && first > total)
    else {
        return error;
    };
    if total == 0 {
        return range.appended(&format!("; `{path}` is empty")).into();
    }
    let from = total.saturating_sub(last.saturating_sub(first)).max(1);
    range
        .appended(&format!(
            "; `{path}` has {total} lines; last range `path:{path}:{from}-{total}`"
        ))
        .into()
}

/// Longest a missing path waits for index suggestions.
const SUGGESTION_WAIT: Duration = Duration::from_millis(500);

/// Possible targets for a path no file has: a symbol, a directory, or
/// reads of similar indexed paths. A missing or busy index only drops the last kind.
fn missing_path_advice(
    reader: &CurrentPathReader<'_>,
    path: &str,
    relative: &Path,
    range: Option<&str>,
    error: &IndexError,
) -> Option<String> {
    if path.contains("::") {
        return Some(format!("; `{path}` looks like a symbol (`sym:{path}`)"));
    }
    if error.error_detail() == Some(CodeDetail::NotRegularFile) {
        let directory = tp_kernel::path_codec::encode_path(relative);
        return Some(format!("; `{directory}` may be a directory"));
    }
    let hints = reader.hints.as_ref()?;
    let deadline = hints.deadline.capped(SUGGESTION_WAIT);
    if deadline.expired() {
        return None;
    }
    let index = Store::open_read(reader.root, hints.cache, deadline).ok()?;
    let name = relative.file_name()?.to_str()?;
    let nearest = crate::search::nearest_paths(&index, relative.to_str()?).ok()?;
    let range = range.map_or_else(String::new, |range| format!(":{range}"));
    let same_name = |candidate: &&String| candidate.rsplit('/').next() == Some(name);
    let mut reads: Vec<String> = nearest
        .iter()
        .filter(same_name)
        .map(|candidate| format!("`path:{candidate}{range}`"))
        .collect();
    if reads.is_empty() {
        reads.extend(nearest.iter().map(|candidate| {
            let prefix = if candidate.ends_with('/') {
                ""
            } else {
                "path:"
            };
            format!("`{prefix}{candidate}`")
        }));
    }
    (!reads.is_empty()).then(|| format!("; nearest indexed: {}", reads.join(", ")))
}

pub(super) fn diagnose_missing_path(
    reader: &CurrentPathReader<'_>,
    origin: &InvocationDirectory,
    has_path_prefix: bool,
    path: &str,
    relative: &Path,
    range: Option<&str>,
    error: IndexError,
) -> Result<IndexError> {
    if !has_path_prefix
        && range.is_none()
        && error.error_detail() == Some(CodeDetail::PathMissingOrUnsafe)
        && let Some(invalid_handle) = malformed_handle_error(path)
    {
        return Ok(invalid_handle);
    }
    if range.is_none()
        && let Some(hint) = result_set_hint(path)
        && let Some(unavailable) = error.coded_error()
    {
        return Ok(unavailable.appended(&hint).into());
    }
    let invocation_relative = origin.member_relative_path()?.join(relative);
    if invocation_relative != relative
        && reader.read(&invocation_relative, MAX_READ_BYTES).is_ok()
        && let Some(unavailable) = error.coded_error()
    {
        let suggested = tp_kernel::path_codec::encode_path(&invocation_relative);
        let range = range.map_or_else(String::new, |range| format!(":{range}"));
        return Ok(unavailable
            .appended(&format!(
                "; path values are relative to the selected member root; use `path:{suggested}{range}`"
            ))
            .into());
    }
    if let Some(advice) = missing_path_advice(reader, path, relative, range, &error)
        && let Some(unavailable) = error.coded_error()
    {
        return Ok(unavailable.appended(&advice).into());
    }
    Ok(error)
}

/// Diagnoses a missing bare `show` target that looks like a mistyped result handle
/// (`SET:N` with a wrong hex length or a 1-2 char non-hex typo) as `invalid_handle`.
fn malformed_handle_error(path: &str) -> Option<IndexError> {
    if path.contains('/') {
        return None;
    }
    let (id, ordinal) = path.rsplit_once(':')?;
    if ordinal.is_empty() || !ordinal.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let wrong_hex_len = (6..=64).contains(&id.len())
        && id.len() != ResultSetId::HEX_LEN
        && id.bytes().all(|byte| byte.is_ascii_hexdigit());
    let near_hex_typo = id.len() == ResultSetId::HEX_LEN
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && id.bytes().filter(|byte| byte.is_ascii_hexdigit()).count() >= ResultSetId::HEX_LEN - 2
        && !id.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !wrong_hex_len && !near_hex_typo {
        return None;
    }
    Some(
        coded!(
            InvalidHandle,
            "`{path}` looks like a mistyped result handle, not a path; result-set IDs are {} hex chars (`SET:N`, got {}); copy the handle verbatim from search output or search again",
            ResultSetId::HEX_LEN,
            if wrong_hex_len {
                format!("{} chars", id.len())
            } else {
                "non-hex characters".to_owned()
            }
        )
        .into(),
    )
}

/// Explains a missing path that is a bare result-set ID or a `more` cursor.
fn result_set_hint(path: &str) -> Option<String> {
    let (set, offset) = match path.split_once('@') {
        Some((set, offset)) => (set, offset.parse::<usize>().ok().map(Some)?),
        None => (path, None),
    };
    let set = ResultSetId::parse(set).ok()?;
    Some(match offset {
        Some(_) => format!(
            "; `{path}` is a result page cursor, not a path; continue the page with `more {path}`, or show one hit with `{set}:N`"
        ),
        None => format!(
            "; `{set}` is a result-set ID, not a path; show one hit with `{set}:N` (for example `{set}:1`)"
        ),
    })
}
