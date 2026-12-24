//! The writer lease, and moving a corrupt index aside under it.
use super::{INDEX_NAME, QUARANTINE_NAME};
use crate::index_error::{IndexContext, Result};
use std::path::Path;

/// Quarantines the index when the writer lease is free; false when another writer holds it.
pub(super) fn quarantine_unless_leased(cache: &Path) -> Result<bool> {
    match try_writer_lease(cache)? {
        Some(_lease) => quarantine(cache).map(|()| true),
        None => Ok(false),
    }
}

/// A locked `index.lock`. Closing the file is not enough to free it: a child this
/// process is spawning shares the lock until it execs, so release is explicit.
pub(in crate::store) struct WriterLease(std::fs::File);

impl WriterLease {
    /// Takes over a file whose exclusive lock the caller holds.
    pub(in crate::store) fn locked(file: std::fs::File) -> Self {
        Self(file)
    }
}

impl Drop for WriterLease {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

/// The writer lease (`index.lock`) when no other writer holds it.
pub(in crate::store) fn try_writer_lease(cache: &Path) -> Result<Option<WriterLease>> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(cache.join(crate::store::index_checkpoint::WRITER_LEASE_FILE))
        .context("open index writer lease")?;
    match fs2::FileExt::try_lock_exclusive(&lock) {
        Ok(()) => Ok(Some(WriterLease::locked(lock))),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error).context("lock index writer lease"),
    }
}

/// Moves the index and its WAL aside as the single retained quarantine and
/// removes the shared-memory file. The caller holds the writer lease.
pub(in crate::store) fn quarantine(cache: &Path) -> Result<()> {
    for suffix in ["", "-wal"] {
        let from = cache.join(format!("{INDEX_NAME}{suffix}"));
        let to = cache.join(format!("{QUARANTINE_NAME}{suffix}"));
        match std::fs::rename(&from, &to) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                remove_if_present(&to)?;
            }
            Err(error) => return Err(error).context("quarantine corrupt index"),
        }
    }
    remove_if_present(&cache.join(format!("{INDEX_NAME}-shm")))
}

pub(in crate::store) fn remove_if_present(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
    }
}
