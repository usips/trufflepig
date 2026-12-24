//! Roots a worker serves. A daemon holds a shared lock on its root's registration
//! file for as long as it runs, so staying registered writes nothing and the kernel
//! ends the lease of a daemon that dies.
use super::{HistoryLock, private_directory, registration_lock};
use crate::{HistoryError, Result, history_error::HistoryContext};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

const MAX_REGISTRATIONS: usize = 256;
const MAX_REGISTRATION_BYTES: u64 = 16 * 1024;
// Named with the database schema. An older worker indexes only its own database, so
// daemons of this build must not keep it registered.
pub(super) const REGISTRATIONS: &str = "registrations-v2";

#[derive(Serialize, Deserialize)]
struct Registration {
    root: PathBuf,
}

/// Keeps a root registered until dropped. Several daemons may hold one root.
#[derive(Debug)]
pub struct RegistrationLease {
    file: HistoryLock,
    path: PathBuf,
}

impl RegistrationLease {
    pub(super) fn acquire(root: &Path, cache: &Path) -> Result<Self> {
        let root = root
            .canonicalize()
            .context("resolve history registration root")?;
        private_directory(cache)?;
        let directory = cache.join(REGISTRATIONS);
        private_directory(&directory)?;
        // Leases are taken and tested only under this lock, so a file is never
        // removed between being opened here and being locked.
        let _guard = registration_lock(cache)?;
        let name = blake3::hash(root.as_os_str().as_bytes()).to_hex();
        let path = directory.join(name.as_str());
        if !path.exists() && registered_roots(&directory)?.len() >= MAX_REGISTRATIONS {
            return Err(coded!(HistoryRegistrationLimit, "too many registered roots").into());
        }
        let record = serde_json::to_vec(&Registration { root })?;
        if record.len() as u64 > MAX_REGISTRATION_BYTES {
            return Err(coded!(
                HistoryRegistrationLimit,
                "root path exceeds registration bound"
            )
            .into());
        }
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        file.try_lock_shared()
            .map_err(std::io::Error::from)
            .context("lease history registration")?;
        let mut recorded = Vec::with_capacity(record.len() + 1);
        (&file)
            .take(MAX_REGISTRATION_BYTES + 1)
            .read_to_end(&mut recorded)?;
        if recorded != record {
            file.set_len(0)?;
            std::io::Seek::rewind(&mut file)?;
            file.write_all(&record)?;
        }
        Ok(Self {
            file: HistoryLock(file),
            path,
        })
    }

    /// Whether the registration file is still the leased one.
    pub(super) fn is_current(&self) -> bool {
        match (self.file.metadata(), fs::symlink_metadata(&self.path)) {
            (Ok(held), Ok(named)) => held.ino() == named.ino() && held.dev() == named.dev(),
            _ => false,
        }
    }
}

/// Roots with a live daemon; registrations nobody holds are removed.
pub(super) fn active_roots(cache: &Path) -> Result<Vec<PathBuf>> {
    let _guard = registration_lock(cache)?;
    registered_roots(&cache.join(REGISTRATIONS))
}

/// The caller holds the registration lock.
fn registered_roots(directory: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut roots = Vec::with_capacity(8);
    for entry in entries.take(MAX_REGISTRATIONS) {
        let path = entry?.path();
        match leased_root(&path) {
            Ok(Some(root)) => roots.push(root),
            // A live daemon rewrites a record it cannot have written.
            Err(_) | Ok(None) => {
                let _ = fs::remove_file(path);
            }
        }
    }
    roots.sort_unstable();
    Ok(roots)
}

/// The root registered at `path`, or `None` when no daemon holds it.
fn leased_root(path: &Path) -> Result<Option<PathBuf>> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() > MAX_REGISTRATION_BYTES {
        return Err(HistoryError::msg("invalid registration"));
    }
    let file = HistoryLock(File::open(path)?);
    match file.try_lock().map_err(std::io::Error::from) {
        Ok(()) => return Ok(None),
        Err(error) if error.kind() == ErrorKind::WouldBlock => {}
        Err(error) => return Err(error.into()),
    }
    let mut record = Vec::with_capacity(metadata.len() as usize);
    (&*file)
        .take(MAX_REGISTRATION_BYTES)
        .read_to_end(&mut record)?;
    Ok(Some(serde_json::from_slice::<Registration>(&record)?.root))
}
