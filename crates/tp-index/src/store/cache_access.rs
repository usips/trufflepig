//! Selected-cache errors retain their cause and carry an explicit refusal marker.
use crate::index_error::{IndexError, Result};
use rusqlite::ErrorCode as SqliteCode;
use std::{
    ffi::CString,
    fs::{self, OpenOptions},
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tp_kernel::coded_error::{CodeDetail, CodedFailure, ErrorCode};
use tp_runtime::query_deadline::QueryDeadline;

/// Whether an error carries an explicit refusal for the selected cache.
pub fn is_index_cache_unavailable<E: CodedFailure + ?Sized>(error: &E) -> bool {
    !has_deadline_precedence(error)
        && CodeDetail::SelectedCacheRefusal.is_anywhere_in_failure(error)
}

/// Adds the selected cache and recovery options only for a cache failure.
pub fn index_cache_unavailable(cache: &Path, error: IndexError) -> IndexError {
    if has_deadline_precedence(&error)
        || ErrorCode::IndexCacheUnavailable.is_anywhere_in_failure(&error)
    {
        return error;
    }
    if cache_refusal_cause(&error) {
        wrap_selected_cache_refusal(cache, error)
    } else {
        error
    }
}

fn wrap_selected_cache_refusal(cache: &Path, error: IndexError) -> IndexError {
    error
        .context("selected result cache is unusable")
        .wrap_coded(|| {
            coded!(
                IndexCacheUnavailable,
                "selected cache {} is unavailable; choose a writable path with `--cache` or set `XDG_CACHE_HOME` to a writable directory. For cache-free lookup, rerun `search`, `refs`, `map`, or `show sym:NAME` with `--no-cache`, or read `show path:FILE[:START-END]` with FILE relative to the selected repository or member root",
                cache.display()
            )
            .with_detail(CodeDetail::SelectedCacheRefusal)
        })
        .into()
}

/// Checks that the selected result directory and an existing database are writable.
pub fn preflight_results_cache(cache: &Path, deadline: Option<&QueryDeadline>) -> Result<()> {
    check_deadline(deadline)?;
    if let Err(error) = fs::create_dir_all(cache) {
        return cache_io_error(cache, error, deadline);
    }
    check_deadline(deadline)?;

    let database = cache.join("results.sqlite3");
    match fs::metadata(&database) {
        Ok(metadata) if !metadata.is_file() => {
            check_deadline(deadline)?;
            let error = IndexError::msg(format!(
                "selected results database has invalid shape: {}",
                database.display()
            ));
            return Err(wrap_selected_cache_refusal(cache, error));
        }
        Ok(_) => {
            if let Err(error) = probe_read_write(&database) {
                return cache_io_error(cache, error, deadline);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return cache_io_error(cache, error, deadline),
    }
    check_deadline(deadline)?;

    let probe = match create_probe(cache) {
        Ok(probe) => probe,
        Err(error) => return cache_io_error(cache, error, deadline),
    };
    let removal = fs::remove_file(probe);
    check_deadline(deadline)?;
    if let Err(error) = removal {
        return cache_io_error(cache, error, deadline);
    }
    check_deadline(deadline)
}

/// Checks read and write permission without opening `database`. Closing any
/// descriptor of a file drops every POSIX lock this process holds on it, and with
/// them the locks of `SQLite` connections serving other requests.
#[expect(unsafe_code, reason = "std has no permission check without an open")]
fn probe_read_write(database: &Path) -> io::Result<()> {
    let path = CString::new(database.as_os_str().as_bytes())?;
    // SAFETY: `path` is a NUL-terminated string that outlives the call.
    let answer = unsafe {
        libc::faccessat(
            libc::AT_FDCWD,
            path.as_ptr(),
            libc::R_OK | libc::W_OK,
            libc::AT_EACCESS,
        )
    };
    if answer == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn create_probe(cache: &Path) -> io::Result<PathBuf> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for attempt in 0..4 {
        let path = cache.join(format!(
            ".results-cache-probe-{}-{timestamp}-{attempt}",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => {
                drop(file);
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other(
        "could not choose a unique result-cache probe path",
    ))
}

fn cache_io_error<T>(
    cache: &Path,
    error: io::Error,
    deadline: Option<&QueryDeadline>,
) -> Result<T> {
    check_deadline(deadline)?;
    Err(index_cache_unavailable(cache, error.into()))
}

fn check_deadline(deadline: Option<&QueryDeadline>) -> Result<()> {
    if deadline.is_some_and(QueryDeadline::expired) {
        return Err(coded!(TimedOut, "query deadline expired").into());
    }
    Ok(())
}

fn has_deadline_precedence<E: CodedFailure + ?Sized>(error: &E) -> bool {
    ErrorCode::TimedOut.is_anywhere_in_failure(error)
}

fn cache_refusal_cause(error: &IndexError) -> bool {
    // Scoped by the caller: only `index_cache_unavailable` reaches here, with
    // the cache the failed open targeted.
    error.has_io_error(cache_refusal_io)
        || error
            .is_sqlite_code(|code| code == SqliteCode::ReadOnly || code == SqliteCode::CannotOpen)
}

fn cache_refusal_io(error: &io::Error) -> bool {
    let kinds_match = matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied
            | io::ErrorKind::ReadOnlyFilesystem
            | io::ErrorKind::NotADirectory
            | io::ErrorKind::AlreadyExists
    );
    error.raw_os_error().map_or(kinds_match, |code| {
        matches!(
            code,
            libc::EACCES | libc::EPERM | libc::EROFS | libc::ENOTDIR | libc::EEXIST
        )
    })
}

#[cfg(test)]
mod tests;
