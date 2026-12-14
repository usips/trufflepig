//! The running binary's version and runtime executable digest.
//! Installed once at process startup by hashing `current_exe()` so workspace
//! edits never require a root `build.rs` or invalidate cross-worktree sccache.
use std::sync::OnceLock;

/// The package version and BLAKE3 digest of the running executable.
/// Semantic worker handshakes compare it; feedback metadata records it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BuildIdentity {
    version: &'static str,
    build_id: Box<str>,
}

/// Set once per process by the binary entry point. Holds the static package
/// version and the process's immutable executable digest.
static INSTALLED: OnceLock<BuildIdentity> = OnceLock::new();

impl BuildIdentity {
    pub fn new(version: &'static str, build_id: impl Into<Box<str>>) -> Self {
        Self {
            version,
            build_id: build_id.into(),
        }
    }

    /// Installs this identity for the process; the first installation wins.
    pub fn install(self) {
        let _ = INSTALLED.set(self);
    }

    /// Computes and installs the running binary's identity once per process.
    /// Uses `TRUFFLEPIG_BUILD_ID` when non-empty, else BLAKE3 of `current_exe()`.
    pub fn install_current_exe(version: &'static str) {
        let _ = INSTALLED.get_or_init(|| Self::new(version, runtime_build_id()));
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
        &self.build_id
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

fn hash_current_exe() -> Option<Box<str>> {
    let path = std::env::current_exe().ok()?;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut file, &mut hasher).ok()?;
    Some(hasher.finalize().to_hex().as_str().into())
}
