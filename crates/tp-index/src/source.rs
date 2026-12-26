//! Reads are confined to the root and use one buffer for revision verification and output.
use crate::{index_error::Result, store::Store};
use serde_json::json;
use std::{
    ffi::CString,
    fs::File,
    io::Read,
    os::fd::{AsRawFd, FromRawFd},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};
use tp_kernel::coded_error::{CodeDetail, CodedContext};
use tp_runtime::output::OutputBudget;

pub const MAX_READ_BYTES: usize = 16 * 1024 * 1024;

pub fn read_contained(root: &Path, relative: &Path, limit: usize) -> Result<Vec<u8>> {
    let directory = File::open(root)
        .with_coded_context(|| coded!(SourceUnavailable, "cannot open repository root"))?;
    read_contained_at(&directory, relative, limit)
}

fn read_contained_at(directory: &File, relative: &Path, limit: usize) -> Result<Vec<u8>> {
    if relative.is_absolute() {
        return Err(coded!(
            InvalidPath,
            "absolute paths are unsupported; use a root-relative path for project files, or your harness file reader for external files"
        )
        .into());
    }
    let parts = relative.components().collect::<Vec<_>>();
    if parts.is_empty() || parts.iter().any(|p| !matches!(p, Component::Normal(_))) {
        return Err(coded!(
            InvalidPath,
            "use a root-relative path without parent components"
        )
        .into());
    }
    let mut opened = None;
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
        let parent = opened.as_ref().unwrap_or(directory);
        #[expect(
            unsafe_code,
            reason = "openat confines relative path traversal to the held root fd"
        )]
        // SAFETY: `parent` holds a live directory descriptor, `name` is a single NUL-terminated
        // normal path component, and `O_NOFOLLOW` prevents escaping via symlinks.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(coded!(SourceUnavailable, "path missing or unsafe")
                .with_detail(CodeDetail::PathMissingOrUnsafe)
                .caused_by(std::io::Error::last_os_error())
                .into());
        }
        #[expect(
            unsafe_code,
            reason = "take ownership of the file descriptor returned by openat"
        )]
        // SAFETY: `openat` succeeded (`fd >= 0`) and transferred ownership of a fresh descriptor.
        let child = unsafe { File::from_raw_fd(fd) };
        opened = Some(child);
    }
    let file = opened.with_coded_context(|| coded!(InvalidPath, "empty path"))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(coded!(SourceUnavailable, "source is not a regular file")
            .with_detail(CodeDetail::NotRegularFile)
            .into());
    }
    if metadata.len() > limit as u64 {
        return Err(coded!(SourceExcluded, "file exceeds read limit").into());
    }
    let mut bytes = Vec::with_capacity((metadata.len() as usize).min(limit));
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(coded!(SourceExcluded, "file grew beyond read limit").into());
    }
    Ok(bytes)
}

/// Resolves `.` and `..` in a root-relative path by its text alone. `None` when the
/// path is absolute, empty, or leaves the root; links stay unresolved, so
/// [`read_contained`] still refuses them.
pub fn normalize_relative(path: &Path) -> Option<PathBuf> {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => resolved.push(name),
            Component::CurDir => {}
            Component::ParentDir => {
                if !resolved.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!resolved.as_os_str().is_empty()).then_some(resolved)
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
        return Err(coded!(InvalidRange, "lines must be one-based and inclusive").into());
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
mod source_page;
pub use acquisition::AcquiredSource;
pub use acquisition::SourceSide;
pub use reextraction::{reextract_definition, usable_extraction};
pub use source_page::render_owned;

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

fn display_bytes(bytes: &[u8]) -> (String, &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_owned(), "utf8"),
        Err(_) => {
            let mut text = String::with_capacity(bytes.len() * 4);
            for &byte in bytes {
                if (0x20..=0x7e).contains(&byte) && byte != b'\\' {
                    text.push(byte as char);
                } else {
                    text.push_str("\\x");
                    text.push(HEX[(byte >> 4) as usize] as char);
                    text.push(HEX[(byte & 0x0f) as usize] as char);
                }
            }
            (text, "byte-escaped")
        }
    }
}

#[cfg(test)]
mod tests;
