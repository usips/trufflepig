//! Journal segment files: `events-<start>-<id>.jsonl`, and `.jsonl.zst` once closed.
//! Only the newest segment is appended to; every other one is immutable.
use super::journal::lock_directory;
use anyhow::Result;
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, ErrorKind},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

/// A segment this large is never appended to again. Closed segments compress about
/// twentyfold, so the open one bounds what stays uncompressed.
pub(super) const SEGMENT_BYTES: u64 = 8 * 1024 * 1024;
const PREFIX: &str = "events-";
const OPEN: &str = ".jsonl";
const COMPRESSED: &str = ".jsonl.zst";
const PARTIAL: &str = ".jsonl.zst.partial";
const LEVEL: i32 = 3;

/// Segments oldest first. While a compressed copy replaces its source both may
/// exist; the copy, which is complete, stands for both.
pub(super) fn list(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut segments = files(directory)?;
    segments.retain(|path| {
        let path = path.as_os_str().as_encoded_bytes();
        path.ends_with(OPEN.as_bytes()) || path.ends_with(COMPRESSED.as_bytes())
    });
    // A copy sorts directly after its source.
    let copies: Vec<_> = segments
        .iter()
        .map(|path| segments.binary_search(&compressed(path)).is_ok())
        .collect();
    let mut copies = copies.into_iter();
    segments.retain(|_| !copies.next().unwrap_or(false));
    Ok(segments)
}

/// Every journal file, unfinished copies included, sorted by name.
fn files(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::with_capacity(8);
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(PREFIX))
        {
            paths.push(entry.path());
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

fn compressed(segment: &Path) -> PathBuf {
    segment.with_extension("jsonl.zst")
}

/// The segment new records go to, if `segments` ends with one that has room.
pub(super) fn open_segment(segments: &[PathBuf], incoming: u64) -> Option<&PathBuf> {
    segments.last().filter(|path| {
        path.extension()
            .is_some_and(|extension| extension == "jsonl")
            && path
                .metadata()
                .is_ok_and(|file| file.len() + incoming <= SEGMENT_BYTES)
    })
}

pub(super) fn read(segment: &Path) -> Result<Box<dyn BufRead>> {
    let file = File::open(segment)?;
    Ok(
        if segment
            .extension()
            .is_some_and(|extension| extension == "zst")
        {
            Box::new(BufReader::new(zstd::stream::read::Decoder::new(file)?))
        } else {
            Box::new(BufReader::new(file))
        },
    )
}

/// Removes every journal file. The caller holds the directory lock, so a compression
/// in progress finds its source gone and discards its copy.
pub(super) fn remove_all(directory: &Path) -> Result<()> {
    for path in files(directory)? {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Compresses the closed segments of `directory` and returns how many. Compression
/// runs without the directory lock, which is taken only to swap a finished copy in;
/// a busy directory leaves the rest for a later pass.
pub(crate) fn compress_closed(directory: &Path) -> Result<usize> {
    if !directory.is_dir() {
        return Ok(0);
    }
    let segments = list(directory)?;
    let mut swapped = 0;
    for (index, segment) in segments.iter().enumerate() {
        let open = segment
            .extension()
            .is_some_and(|extension| extension == "jsonl");
        let closed = index + 1 < segments.len()
            || fs::metadata(segment).is_ok_and(|file| file.len() >= SEGMENT_BYTES);
        if open && closed {
            if !compress(directory, segment)? {
                break;
            }
            swapped += 1;
        }
    }
    discard_leftovers(directory)?;
    Ok(swapped)
}

fn compress(directory: &Path, segment: &Path) -> Result<bool> {
    let partial = segment.with_extension(&PARTIAL[1..]);
    let source = match File::open(segment) {
        Ok(source) => source,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error.into()),
    };
    let modified = source.metadata()?.modified()?;
    let copy = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&partial)?;
    zstd::stream::copy_encode(source, &copy, LEVEL)?;
    // A cache's last use may be read from its newest segment.
    copy.set_modified(modified)?;
    copy.sync_all()?;
    let Some(_guard) = lock_directory(directory)? else {
        fs::remove_file(&partial)?;
        return Ok(false);
    };
    if segment.exists() && partial.exists() {
        fs::rename(&partial, compressed(segment))?;
        fs::remove_file(segment)?;
    } else {
        let _ = fs::remove_file(&partial);
    }
    Ok(true)
}

/// Removes what an interrupted compression left: sources that have a complete copy,
/// and partial copies.
fn discard_leftovers(directory: &Path) -> Result<()> {
    let files = files(directory)?;
    let leftover = |path: &PathBuf| {
        let name = path.as_os_str().as_encoded_bytes();
        name.ends_with(PARTIAL.as_bytes())
            || (name.ends_with(OPEN.as_bytes()) && files.binary_search(&compressed(path)).is_ok())
    };
    if !files.iter().any(leftover) {
        return Ok(());
    }
    let Some(_guard) = lock_directory(directory)? else {
        return Ok(());
    };
    for path in files.iter().filter(|path| leftover(path)) {
        // Another process may still be writing a fresh partial copy.
        let fresh = path
            .metadata()
            .and_then(|file| file.modified())
            .is_ok_and(|time| time.elapsed().is_ok_and(|age| age.as_secs() < 3600));
        if !(fresh
            && path
                .as_os_str()
                .as_encoded_bytes()
                .ends_with(PARTIAL.as_bytes()))
        {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
