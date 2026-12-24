//! Shared test harness: runtime repo root, target-backed scratch dirs, Git
//! fixtures, copied- and unlinked-executable runners, and zero-backlog socket helper.
//! Never listed as a normal dependency of any production crate.
#[cfg(target_os = "linux")]
pub mod copied_executable;
pub mod git_fixture;
pub mod git_version;
#[cfg(target_os = "linux")]
pub mod unlinked_executable;

pub use git_fixture::GitFixture;

use std::ffi::OsString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Resolves the workspace root at runtime without baking `CARGO_MANIFEST_DIR`
/// into compiled test artifacts (preserving cross-worktree sccache sharing).
pub fn repo_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        if let Some(root) = std::env::current_exe()
            .ok()
            .and_then(|path| find_workspace_root(&path))
        {
            return root;
        }
        if let Some(root) = std::env::current_dir()
            .ok()
            .and_then(|path| find_workspace_root(&path))
        {
            return root;
        }
        panic!("could not locate workspace root containing Cargo.toml and crates/");
    })
}

fn find_workspace_root(start: &Path) -> Option<PathBuf> {
    for ancestor in start.ancestors() {
        if ancestor.join("Cargo.toml").is_file() && ancestor.join("crates").is_dir() {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

/// Disk-backed parent directory for all workspace test scratch (`<repo_root>/target/t`).
/// Short path keeps Unix domain socket tests safely under Linux's 108-byte `SUN_LEN`.
pub fn scratch_parent() -> PathBuf {
    let parent = std::env::var_os("TRUFFLEPIG_TEST_SCRATCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target/t"));
    assert!(parent.is_absolute(), "test scratch dir must be absolute");
    assert!(
        !parent.starts_with("/tmp"),
        "test scratch must not use tmpfs"
    );
    std::fs::create_dir_all(&parent).expect("create target/t scratch dir");
    parent.canonicalize().unwrap_or(parent)
}

/// Runs `scenario` inside a subprocess whose `GIT_CEILING_DIRECTORIES` stops
/// Git discovery at [`scratch_parent`], so non-Git fixtures under `target/t/`
/// do not climb into the enclosing workspace repository.
pub fn with_git_ceiling(exact_test: &str, scenario: impl FnOnce()) {
    const GUARD: &str = "TRUFFLEPIG_GIT_CEILING_ISOLATED";
    if std::env::var_os(GUARD).is_some() {
        scenario();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", exact_test, "--nocapture"])
        .env(GUARD, "1")
        .env("GIT_CEILING_DIRECTORIES", scratch_parent())
        .output()
        .expect("spawn git-ceiling isolated test");
    assert!(
        output.status.success(),
        "isolated {exact_test} failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Disk-backed, owner-only scratch directory under `<repo_root>/target/test-scratch`.
/// Rejects RAM-backed `/tmp` even when `TMPDIR` points there.
pub fn scratch(prefix: &str) -> tempfile::TempDir {
    try_scratch(prefix).expect("create owner-only test scratch dir")
}

/// Fallible variant of [`scratch`] for tests returning `Result`.
pub fn try_scratch(prefix: &str) -> io::Result<tempfile::TempDir> {
    let parent = scratch_parent();
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(&parent)
}

/// Convenience wrapper over [`scratch`] with a short default prefix.
pub fn scratch_dir() -> tempfile::TempDir {
    scratch("tp-")
}

/// Fallible convenience wrapper over [`try_scratch`] with a short default prefix.
pub fn try_scratch_dir() -> io::Result<tempfile::TempDir> {
    try_scratch("tp-")
}

/// An environment lookup over fixed `(name, value)` pairs.
pub fn env_lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
    move |name| {
        pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| OsString::from(value))
    }
}

/// Writes enough Rust sources under `root` that reconciling them outlasts a
/// 100 ms query budget, plus one file defining `pub fn NAME`.
pub fn write_slow_reconcile_fixture(root: &Path, name: &str) {
    let mut body = String::with_capacity(64 * 48);
    for item in 0..64 {
        body.push_str(&format!(
            "pub fn filler_{item}(value: u8) -> u8 {{ value + {item} }}\n"
        ));
    }
    for file in 0..48 {
        std::fs::write(root.join(format!("filler_{file}.rs")), &body).unwrap();
    }
    std::fs::write(root.join("target.rs"), format!("pub fn {name}() {{}}\n")).unwrap();
}

/// A listening Unix socket with a zero backlog so a second connect stalls.
#[expect(
    unsafe_code,
    reason = "raw AF_UNIX bind and listen(0) syscall not exposed by std"
)]
pub fn backlog_zero_listener(path: &Path) -> UnixListener {
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: sockaddr_un is a plain C POD struct valid when zero-initialized.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    assert!(
        bytes.len() < address.sun_path.len(),
        "unix socket path too long: {}",
        path.display()
    );
    for (slot, &byte) in address.sun_path.iter_mut().zip(bytes) {
        *slot = byte as libc::c_char;
    }
    let length =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    // SAFETY: socket has no pointer arguments and returns a fresh descriptor on success.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    assert!(raw >= 0, "{}", io::Error::last_os_error());
    // SAFETY: raw is a fresh descriptor owned exclusively by OwnedFd.
    let descriptor = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: descriptor is live and address is valid for length bytes.
    let bound = unsafe {
        libc::bind(
            descriptor.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
            length,
        )
    };
    assert_eq!(bound, 0, "{}", io::Error::last_os_error());
    // SAFETY: descriptor is a bound AF_UNIX stream socket.
    let listening = unsafe { libc::listen(descriptor.as_raw_fd(), 0) };
    assert_eq!(listening, 0, "{}", io::Error::last_os_error());
    UnixListener::from(descriptor)
}

/// Closes a listener as its process's death would, leaving any socket path.
/// Dropping it is not enough in a test binary: a child another test is
/// spawning holds a copy of every descriptor until it execs, close-on-exec or
/// not, and that copy keeps accepting. Shutdown reaches the shared socket.
#[expect(unsafe_code, reason = "std exposes no shutdown for listeners")]
pub fn abandon_listener(listener: impl Into<OwnedFd>) {
    let descriptor = listener.into();
    // SAFETY: descriptor is a live socket and shutdown takes no pointers.
    let result = unsafe { libc::shutdown(descriptor.as_raw_fd(), libc::SHUT_RDWR) };
    assert_eq!(result, 0, "{}", io::Error::last_os_error());
}
