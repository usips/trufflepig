//! The running binary's version and runtime executable digest.
//! The digest is computed on first use by hashing the running image, so most
//! commands never read their executable, and workspace edits never require a
//! root `build.rs` or invalidate cross-worktree sccache.
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::sync::OnceLock;

/// Large enough for BLAKE3 to hash many chunks at once.
const HASH_BUFFER_BYTES: usize = 128 * 1024;

/// The package version and BLAKE3 digest of the running executable.
/// Semantic worker handshakes compare it; feedback metadata records it.
#[derive(Clone, Debug)]
pub struct BuildIdentity {
    version: &'static str,
    /// Empty until first read; see [`runtime_build_id`].
    build_id: OnceLock<Box<str>>,
}

/// Set once per process by the binary entry point. Holds the static package
/// version and the process's immutable executable digest once it is read.
static INSTALLED: OnceLock<BuildIdentity> = OnceLock::new();

impl BuildIdentity {
    pub fn new(version: &'static str, build_id: impl Into<Box<str>>) -> Self {
        Self {
            version,
            build_id: OnceLock::from(build_id.into()),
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
            build_id: OnceLock::new(),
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
        self.build_id.get_or_init(runtime_build_id)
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
