//! Reads are confined to the root and use one buffer for revision verification and output.
use crate::store::Store;
use anyhow::{Result, bail, ensure};
use serde_json::json;
use std::{
    ffi::CString,
    fs::File,
    io::Read,
    os::fd::{AsRawFd, FromRawFd},
    os::unix::ffi::OsStrExt,
    path::{Component, Path},
};
use tp_kernel::coded_error::CodeDetail;
use tp_kernel::coded_error::CodedContext;
use tp_runtime::output::OutputBudget;

pub const MAX_READ_BYTES: usize = 16 * 1024 * 1024;

pub fn read_contained(root: &Path, relative: &Path, limit: usize) -> Result<Vec<u8>> {
    if relative.is_absolute() {
        bail!(coded!(
            InvalidPath,
            "absolute paths are unsupported; use a root-relative path for project files, or your harness file reader for external files"
        ));
    }
    let parts = relative.components().collect::<Vec<_>>();
    if parts.is_empty() || parts.iter().any(|p| !matches!(p, Component::Normal(_))) {
        bail!(coded!(
            InvalidPath,
            "use a root-relative path without parent components"
        ));
    }
    let mut file = File::open(root)
        .with_coded_context(|| coded!(SourceUnavailable, "cannot open repository root"))?;
    for (i, part) in parts.iter().enumerate() {
        let name = CString::new(part.as_os_str().as_bytes())
            .with_coded_context(|| coded!(InvalidPath, "NUL byte"))?;
        let flags = libc::O_RDONLY
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | if i + 1 < parts.len() {
                libc::O_DIRECTORY
            } else {
                0
            };
        #[expect(
            unsafe_code,
            reason = "openat confines relative path traversal to the held root fd"
        )]
        // SAFETY: `file` holds a live directory descriptor, `name` is a single NUL-terminated
        // normal path component, and `O_NOFOLLOW` prevents escaping via symlinks.
        let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).with_coded_context(|| {
                coded!(SourceUnavailable, "path missing or unsafe")
                    .with_detail(CodeDetail::PathMissingOrUnsafe)
            });
        }
        #[expect(
            unsafe_code,
            reason = "take ownership of the file descriptor returned by openat"
        )]
        // SAFETY: `openat` succeeded (`fd >= 0`) and transferred ownership of a fresh descriptor.
        let opened = unsafe { File::from_raw_fd(fd) };
        file = opened;
    }
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!(
            coded!(SourceUnavailable, "source is not a regular file")
                .with_detail(CodeDetail::NotRegularFile)
        );
    }
    if metadata.len() > limit as u64 {
        bail!(coded!(SourceExcluded, "file exceeds read limit"));
    }
    let mut bytes = Vec::with_capacity((metadata.len() as usize).min(limit));
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        bail!(coded!(SourceExcluded, "file grew beyond read limit"));
    }
    Ok(bytes)
}

pub fn line_at(bytes: &[u8], offset: usize) -> usize {
    1 + bytes[..offset.min(bytes.len())]
        .iter()
        .filter(|&&c| c == b'\n')
        .count()
}

pub fn line_span(bytes: &[u8], start: usize, end: usize) -> (usize, usize) {
    (
        line_at(bytes, start),
        line_at(bytes, if end > start { end - 1 } else { start }),
    )
}

fn current_span(bytes: &[u8], first: usize, last: usize) -> Result<(usize, usize)> {
    if first == 0 || last < first {
        bail!(coded!(
            InvalidRange,
            "lines must be one-based and inclusive"
        ));
    }
    let mut line = 1;
    let mut start = if first == 1 { Some(0) } else { None };
    let mut end = bytes.len();
    for (i, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' {
            if line == last {
                end = i + 1;
                break;
            }
            line += 1;
            if line == first {
                start = Some(i + 1);
            }
        }
    }
    Ok((
        start.with_coded_context(|| coded!(InvalidRange, "first line is beyond end of file"))?,
        end,
    ))
}

pub mod acquisition;
mod reextraction;
mod show_lines;
pub use acquisition::AcquiredSource;
pub use acquisition::SourceSide;
pub use reextraction::{reextract_definition, usable_extraction};

pub fn show(store: &Store, target: &str, budget: &OutputBudget) -> Result<String> {
    show_with_side(store, target, None, budget)
}

pub fn show_with_side(
    store: &Store,
    target: &str,
    side: Option<SourceSide>,
    budget: &OutputBudget,
) -> Result<String> {
    let origin = crate::search::InvocationDirectory::root();
    render(acquisition::acquire(store, target, side, &origin)?, budget)
}

fn render(source: AcquiredSource, budget: &OutputBudget) -> Result<String> {
    render_owned(source, budget, &json!({}))
}

pub fn render_owned(
    source: AcquiredSource,
    budget: &OutputBudget,
    metadata: &serde_json::Value,
) -> Result<String> {
    let metadata = metadata
        .as_object()
        .with_coded_context(|| coded!(InvalidMetadata, "source metadata must be an object"))?;
    let AcquiredSource {
        bytes,
        path,
        revision,
        span,
        verified,
        handle,
        side,
        historical,
        definitions,
        freshness,
    } = source;
    let (start, end) = (span.start_usize(), span.end_usize());
    let (first, last) = line_span(&bytes, start, end);
    let mut offset = start;
    let mut rows = Vec::with_capacity((last - first + 1).min(200));
    for (index, line) in bytes[start..end]
        .split_inclusive(|&b| b == b'\n')
        .take(200)
        .enumerate()
    {
        let (text, encoding) = display_bytes(line);
        rows.push(json!({"line":first+index,"start":offset,"end":offset+line.len(),"text":text,"encoding":encoding}));
        offset += line.len();
    }
    loop {
        let shown_end = rows
            .last()
            .and_then(|r| r["end"].as_u64())
            .unwrap_or(start as u64) as usize;
        let truncated = shown_end < end;
        let suffix = side
            .map(|side| format!(":{}", side.as_str()))
            .unwrap_or_default();
        let next = truncated.then(|| format!("read:{handle}{suffix}@{shown_end}"));
        let mut value = json!({"path":path,"revision":revision,"verified":verified,"start":start,"end":end,"lines":rows,"truncated":truncated,"next":next,"tokenizer":"o200k_base"});
        if let Some(identity) = &historical {
            value["historical"] = serde_json::to_value(identity)?;
        }
        if !verified && historical.is_none() && !metadata.contains_key("source") {
            // An explicit path read returns the current file, not an indexed revision;
            // a caller serving other unverified bytes names them in metadata.
            value["source"] = "current_file".into();
        }
        if let Some(freshness) = freshness {
            value["freshness"] = freshness.into();
        }
        if let Some(selection) = &definitions {
            value["definitions"] = selection.declarations.into();
            if selection.imports > 0 {
                value["imports"] = selection.imports.into();
            }
            value["also"] = selection.also.clone().into();
            if let Some(import) = &selection.import {
                let via: Vec<_> = import
                    .hops
                    .iter()
                    .map(|hop| json!({"site":hop.site,"path":hop.path,"reexport":hop.reexport}))
                    .collect();
                value["import"] = json!({"via":via,"followed":import.followed,
                    "candidates":import.candidates});
            }
        }
        let object = value.as_object_mut().expect("source response object");
        ensure!(
            metadata.keys().all(|key| !object.contains_key(key)),
            coded!(
                InvalidMetadata,
                "source metadata collides with response identity"
            )
        );
        object.extend(metadata.clone());
        let text = match budget.format {
            tp_kernel::output_format::OutputFormat::Json => budget.encode(&value)?,
            tp_kernel::output_format::OutputFormat::Lines => show_lines::show_text(&value),
        };
        if budget.fits(&text) && (!rows.is_empty() || start == end) {
            return Ok(text);
        }
        if rows.pop().is_none() {
            bail!(coded!(
                BudgetTooSmall,
                "source line and response envelope do not fit"
            ));
        }
    }
}

fn display_bytes(bytes: &[u8]) -> (String, &str) {
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_owned(), "utf8"),
        Err(_) => {
            let mut text = String::with_capacity(bytes.len() * 4);
            for &byte in bytes {
                if (0x20..=0x7e).contains(&byte) && byte != b'\\' {
                    text.push(byte as char);
                } else {
                    use std::fmt::Write;
                    write!(text, "\\x{byte:02x}").expect("string write");
                }
            }
            (text, "byte-escaped")
        }
    }
}

#[cfg(test)]
mod tests;
