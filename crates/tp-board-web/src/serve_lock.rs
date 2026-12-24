//! Single-instance guard for the foreground board web service.
#[cfg(test)]
mod tests;

use super::board_web_error::{BoardWebError, Result};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};
use tp_kernel::coded_error::CodedContext;

const LOCK_FILE: &str = "board-web.lock";

/// Held for the process lifetime; dropping releases the single-instance lock.
pub(super) struct ServeLock {
    _file: File,
}

/// Take the per-user board-serve lock before rotating the token or binding; a
/// second instance fails with the live listener's origin and touches nothing.
pub(super) fn acquire_at(runtime: &Path) -> Result<ServeLock> {
    fs::create_dir_all(runtime)
        .with_coded_context(|| coded!(BoardServeLock, "create runtime directory"))?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(runtime.join(LOCK_FILE))
        .with_coded_context(|| coded!(BoardServeLock, "open lock file"))?;
    match file.try_lock().map_err(std::io::Error::from) {
        Ok(()) => Ok(ServeLock { _file: file }),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            Err(already_running(runtime))
        }
        Err(error) => Err(coded!(BoardServeLock, "take lock").caused_by(error).into()),
    }
}

fn already_running(runtime: &Path) -> BoardWebError {
    match super::web_endpoint::published_origin(runtime) {
        Some(origin) => BoardWebError::msg(format!("board-serve already running at {origin}")),
        None => BoardWebError::msg("board-serve already running"),
    }
}
