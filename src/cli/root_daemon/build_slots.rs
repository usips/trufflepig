//! Bounds how many daemons build a whole index at once. Every slot is a kernel
//! lock on a file in the cache base, so a killed daemon frees its slot and
//! nothing needs cleaning up. Incremental passes and `trufflepig index` take none.
use std::{
    fs::{self, File, OpenOptions},
    io::{Error, ErrorKind},
    path::{Path, PathBuf},
};

/// Whole-index builds running at once across the daemons of one cache base.
const SLOTS: usize = 2;
const DIRECTORY: &str = "build-slots";
/// Daemons with a waiting reader share this lock; the others stand back while
/// anyone holds it.
const URGENT_LOCK: &str = "urgent.lock";

pub(super) struct BuildSlots {
    directory: PathBuf,
    urgent: Option<File>,
}

/// Permission to build, held until dropped. Without a file the locks were
/// unusable, and building anyway beats never building.
pub(super) struct BuildSlot {
    _lock: Option<File>,
}

impl BuildSlots {
    pub(super) fn new(cache_base: &Path) -> Self {
        Self {
            directory: cache_base.join(DIRECTORY),
            urgent: None,
        }
    }

    /// A free slot, or `None` while others build or, unless `urgent`, while a
    /// daemon with a waiting reader is in line. Never blocks.
    pub(super) fn try_take(&mut self, urgent: bool) -> Option<BuildSlot> {
        match self.try_lock(urgent) {
            Ok(lock) => {
                let lock = lock?;
                self.urgent = None;
                Some(BuildSlot { _lock: Some(lock) })
            }
            Err(_) => Some(BuildSlot { _lock: None }),
        }
    }

    /// Lets daemons without a waiting reader build again.
    pub(super) fn leave_line(&mut self) {
        self.urgent = None;
    }

    fn try_lock(&mut self, urgent: bool) -> Result<Option<File>, Error> {
        fs::create_dir_all(&self.directory)?;
        if urgent && self.urgent.is_none() {
            // Another daemon may be testing the lock; the next attempt gets it.
            let line = self.open(URGENT_LOCK)?;
            self.urgent =
                acquired(line.try_lock_shared().map_err(std::io::Error::from))?.then_some(line);
        } else if !urgent
            && !acquired(
                self.open(URGENT_LOCK)?
                    .try_lock()
                    .map_err(std::io::Error::from),
            )?
        {
            return Ok(None);
        }
        for slot in 0..SLOTS {
            let lock = self.open(&format!("slot-{slot}.lock"))?;
            if acquired(lock.try_lock().map_err(std::io::Error::from))? {
                return Ok(Some(lock));
            }
        }
        Ok(None)
    }

    fn open(&self, name: &str) -> Result<File, Error> {
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.directory.join(name))
    }
}

fn acquired(locked: Result<(), Error>) -> Result<bool, Error> {
    match locked {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
pub(super) mod tests;
