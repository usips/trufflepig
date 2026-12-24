//! The exclusive lease every writer of one index cache holds while it works.
use crate::index_error::{IndexContext, Result};
use std::path::Path;

/// A locked `index.lock`. Closing the file is not enough to free it: a child this
/// process is spawning shares the lock until it execs, so release is explicit.
pub(super) struct WriterLease(std::fs::File);

impl WriterLease {
    /// Takes over a file whose exclusive lock the caller holds.
    pub(super) fn locked(file: std::fs::File) -> Self {
        Self(file)
    }
}

impl Drop for WriterLease {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

/// The writer lease (`index.lock`) when no other writer holds it.
pub(super) fn try_writer_lease(cache: &Path) -> Result<Option<WriterLease>> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(cache.join(super::index_checkpoint::WRITER_LEASE_FILE))
        .context("open index writer lease")?;
    match fs2::FileExt::try_lock_exclusive(&lock) {
        Ok(()) => Ok(Some(WriterLease::locked(lock))),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error).context("lock index writer lease"),
    }
}
