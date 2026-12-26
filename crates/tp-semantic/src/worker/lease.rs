use crate::semantic_error::{Result, SemanticContext};
use std::os::fd::{AsRawFd, RawFd};
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
};
use tp_kernel::coded_error::CodedContext;

pub const SOCKET_NAME: &str = "worker.sock";
const WORKER_LOCK: &str = "worker.lock";
const DEVICE_LOCK: &str = "device-model.lock";

pub fn worker_cache_dir() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .with_coded_context(|| coded!(SemanticWorkerUnavailable, "set HOME or XDG_CACHE_HOME"))?;
    Ok(base.join("trufflepig").join("inference-worker"))
}

fn private_directory(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

pub struct WorkerLease {
    worker: File,
    device: File,
}

impl WorkerLease {
    pub fn acquire(cache: &Path) -> Result<Self> {
        Self::acquire_with_device(cache, cache)
    }

    /// Acquire a socket lease while always taking the per-user device lease.
    pub fn acquire_with_device(cache: &Path, device_cache: &Path) -> Result<Self> {
        private_directory(cache)?;
        private_directory(device_cache)?;
        let worker = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(cache.join(WORKER_LOCK))?;
        let device = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(device_cache.join(DEVICE_LOCK))?;
        let lease = Self { worker, device };
        if let Err(error) = lease.worker.try_lock().map_err(std::io::Error::from) {
            if error.kind() == ErrorKind::WouldBlock {
                return Err(
                    coded!(SemanticBusy, "inference worker owns the device/model lease").into(),
                );
            }
            return Err(coded!(SemanticWorker, "acquire worker lease")
                .caused_by(error)
                .into());
        }
        if let Err(error) = lease.device.try_lock().map_err(std::io::Error::from) {
            let _ = lease.worker.unlock();
            if error.kind() == ErrorKind::WouldBlock {
                return Err(
                    coded!(SemanticBusy, "another process owns the device/model lease").into(),
                );
            }
            return Err(coded!(SemanticWorker, "acquire device/model lease")
                .caused_by(error)
                .into());
        }
        Ok(lease)
    }
}

impl Drop for WorkerLease {
    fn drop(&mut self) {
        let _ = self.device.unlock();
        let _ = self.worker.unlock();
    }
}

pub struct WorkerSocket {
    listener: UnixListener,
    path: PathBuf,
    inode: u64,
    _lease: WorkerLease,
}

impl AsRawFd for WorkerSocket {
    fn as_raw_fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }
}

impl WorkerSocket {
    pub fn bind(cache: &Path) -> Result<Self> {
        let device_cache = worker_cache_dir()?;
        Self::bind_with_device(cache, &device_cache)
    }

    pub(super) fn bind_with_device(cache: &Path, device_cache: &Path) -> Result<Self> {
        private_directory(cache)?;
        let lease = WorkerLease::acquire_with_device(cache, device_cache)?;
        let path = cache.join(SOCKET_NAME);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => match UnixStream::connect(&path) {
                Ok(_) => {
                    return Err(coded!(SemanticWorkerBusy, "worker socket already active").into());
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::NotFound | ErrorKind::ConnectionRefused
                    ) =>
                {
                    fs::remove_file(&path)?
                }
                Err(error) => return Err(error).context("inspect semantic worker socket"),
            },
            Ok(_) => {
                return Err(coded!(
                    SemanticWorker,
                    "refusing to remove non-socket at {}",
                    path.display()
                )
                .into());
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let listener = UnixListener::bind(&path).context("bind semantic worker socket")?;
        let inode = std::os::unix::fs::MetadataExt::ino(&fs::symlink_metadata(&path)?);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path,
            inode,
            _lease: lease,
        })
    }

    pub fn accept(&self) -> std::io::Result<(UnixStream, std::os::unix::net::SocketAddr)> {
        self.listener.accept()
    }
}

impl Drop for WorkerSocket {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|metadata| {
            metadata.file_type().is_socket()
                && std::os::unix::fs::MetadataExt::ino(&metadata) == self.inode
        }) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_user_directory_is_private_and_socket_is_removed() -> Result<()> {
        let directory = tp_test_support::try_scratch_dir()?;
        let device = tp_test_support::try_scratch_dir()?;
        let socket = WorkerSocket::bind_with_device(directory.path(), device.path())?;
        assert_eq!(
            fs::metadata(directory.path())?.permissions().mode() & 0o777,
            0o700
        );
        drop(socket);
        assert!(!directory.path().join(SOCKET_NAME).exists());
        Ok(())
    }

    #[test]
    fn duplicate_device_lease_is_rejected() -> Result<()> {
        let directory = tp_test_support::try_scratch_dir()?;
        let first = WorkerLease::acquire(directory.path())?;
        assert!(WorkerLease::acquire(directory.path()).is_err());
        drop(first);
        assert!(WorkerLease::acquire(directory.path()).is_ok());
        Ok(())
    }
}
