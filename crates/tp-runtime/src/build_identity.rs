//! The running binary's version and runtime executable digest.
//! The digest is computed on first use by hashing the running image, so most
//! commands never read their executable, and workspace edits never require a
//! root `build.rs` or invalidate cross-worktree sccache.
use crate::query_deadline::QueryDeadline;
use crossbeam_utils::CachePadded;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

/// Large enough for BLAKE3 to hash many chunks at once.
const HASH_BUFFER_BYTES: usize = 128 * 1024;

/// The package version and BLAKE3 digest of the running executable.
/// Semantic worker handshakes compare it; feedback metadata records it.
#[derive(Clone, Debug)]
pub struct BuildIdentity {
    version: &'static str,
    digest: Arc<ExecutableDigest>,
}

#[derive(Debug, Default)]
struct ExecutableDigest {
    value: OnceLock<Box<str>>,
    /// Claim only the launch here. Readers never wait on a lock held across hashing.
    started: CachePadded<AtomicBool>,
}

/// Set once per process by the binary entry point. Holds the static package
/// version and the process's immutable executable digest once it is read.
static INSTALLED: OnceLock<BuildIdentity> = OnceLock::new();

impl BuildIdentity {
    pub fn new(version: &'static str, build_id: impl Into<Box<str>>) -> Self {
        Self {
            version,
            digest: Arc::new(ExecutableDigest {
                value: OnceLock::from(build_id.into()),
                started: CachePadded::new(AtomicBool::new(true)),
            }),
        }
    }

    /// Installs this identity for the process; the first installation wins.
    pub fn install(self) {
        let _ = INSTALLED.set(self);
    }

    /// Installs the running binary's identity once per process. Its build id is
    /// `TRUFFLEPIG_BUILD_ID` when non-empty, else BLAKE3 of the running image.
    pub fn install_current_exe(version: &'static str) {
        let _ = INSTALLED.get_or_init(|| Self {
            version,
            digest: Arc::default(),
        });
    }

    /// The installed identity, if the binary entry point ran.
    pub fn installed() -> Option<&'static Self> {
        INSTALLED.get()
    }

    /// The installed identity, or an uninstalled sentinel for unit tests.
    pub fn current() -> &'static Self {
        static UNINSTALLED: OnceLock<BuildIdentity> = OnceLock::new();
        Self::installed().unwrap_or_else(|| {
            UNINSTALLED.get_or_init(|| Self::new(env!("CARGO_PKG_VERSION"), "uninstalled"))
        })
    }

    pub fn version(&self) -> &'static str {
        self.version
    }

    pub fn build_id(&self) -> &str {
        self.digest.value.get_or_init(|| {
            self.digest.started.store(true, Ordering::Relaxed);
            runtime_build_id()
        })
    }

    /// Shares the process digest with blocking callers. A cold query can start
    /// one background hash, but never runs it or joins its initializer.
    pub fn build_id_until(&self, deadline: &QueryDeadline) -> std::io::Result<Option<&str>> {
        self.digest_until(deadline, runtime_build_id)
    }

    fn digest_until(
        &self,
        deadline: &QueryDeadline,
        compute: impl FnOnce() -> Box<str> + Send + 'static,
    ) -> std::io::Result<Option<&str>> {
        if deadline.expired() {
            return Ok(None);
        }
        if let Some(value) = self.digest.value.get() {
            return Ok(Some(value));
        }
        if !self.digest.started.swap(true, Ordering::Relaxed) {
            let digest = Arc::clone(&self.digest);
            if let Err(error) =
                thread::Builder::new()
                    .name("build-digest".into())
                    .spawn(move || {
                        digest.value.get_or_init(compute);
                    })
            {
                self.digest.started.store(false, Ordering::Relaxed);
                return Err(error);
            }
        }
        // OnceLock::wait and get_or_init can both block for the entire hash.
        // Poll only during first use, preserving peer cancellation and expiry.
        loop {
            let remaining = deadline.cap(Duration::from_millis(2));
            if remaining.is_zero() {
                return Ok(None);
            }
            if let Some(value) = self.digest.value.get() {
                return Ok(Some(value));
            }
            thread::sleep(remaining);
        }
    }
}

fn runtime_build_id() -> Box<str> {
    if let Ok(value) = std::env::var("TRUFFLEPIG_BUILD_ID")
        && !value.is_empty()
    {
        return value.into_boxed_str();
    }
    hash_current_exe().unwrap_or_else(|| "unknown".into())
}

/// Opens the image this process runs. On Linux `/proc/self/exe` opens that inode
/// even after an install unlinked or replaced its path, so a late digest still
/// describes this process and never the binary now at the path.
fn open_running_image() -> std::io::Result<File> {
    if cfg!(target_os = "linux") {
        File::open("/proc/self/exe")
    } else {
        File::open(std::env::current_exe()?)
    }
}

fn hash_current_exe() -> Option<Box<str>> {
    let mut image = open_running_image().ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; HASH_BUFFER_BYTES];
    loop {
        match image.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                hasher.update(&buffer[..read]);
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    Some(hasher.finalize().to_hex().as_str().into())
}

#[cfg(test)]
mod tests;
