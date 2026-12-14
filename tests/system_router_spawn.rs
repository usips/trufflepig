//! Exercise the installed process boundary, including startup migration readiness.
#![cfg(target_os = "linux")]

use std::{
    os::{fd::AsRawFd, unix::net::UnixStream},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};
use tp_board_domain::BOARD_API;
use tp_board_store::SCHEMA_VERSION;
use tp_kernel::request_context::RequestContext;
use tp_runtime::daemon_transport::{PROXY_REPLY_WAIT, request_by, stop};
use tp_runtime::query_deadline::QueryDeadline;

struct EnsureProcess(Option<Child>);

impl EnsureProcess {
    fn child(&mut self) -> &mut Child {
        self.0.as_mut().unwrap()
    }

    fn finish(mut self, deadline: Instant) -> Output {
        while self.child().try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "system ensure did not finish");
            std::thread::sleep(Duration::from_millis(10));
        }
        self.0.take().unwrap().wait_with_output().unwrap()
    }
}

impl Drop for EnsureProcess {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct RouterProcess(Option<u32>);

impl RouterProcess {
    #[expect(
        unsafe_code,
        reason = "poll subreaped test router child via libc::waitpid"
    )]
    fn reap(&mut self, deadline: Instant) {
        let pid = self.0.unwrap();
        loop {
            let mut status = 0;
            // SAFETY: pid is a direct subreaped test router child owned by this process.
            let waited = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
            if waited == pid as libc::pid_t {
                self.0 = None;
                assert!(
                    libc::WIFEXITED(status),
                    "router did not exit normally: {status}"
                );
                assert_eq!(libc::WEXITSTATUS(status), 0);
                return;
            }
            if waited == -1 {
                let error = std::io::Error::last_os_error();
                assert_eq!(
                    error.kind(),
                    std::io::ErrorKind::Interrupted,
                    "reap router {pid}: {error}"
                );
            }
            assert!(
                Instant::now() < deadline,
                "spawned router {pid} did not stop"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for RouterProcess {
    #[expect(
        unsafe_code,
        reason = "terminate and reap subreaped test router child on drop"
    )]
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let mut status = 0;
            // SAFETY: pid is a direct subreaped test router child owned by this process.
            let waited = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
            if waited == 0 {
                // SAFETY: child has not exited yet and is owned by this subreaper process.
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
                loop {
                    // SAFETY: blocking wait for our own killed child pid.
                    let waited = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
                    if waited != -1
                        || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                    {
                        break;
                    }
                }
            }
        }
    }
}

struct RouterSubreaper(libc::c_int);

impl RouterSubreaper {
    #[expect(
        unsafe_code,
        reason = "install Linux PR_SET_CHILD_SUBREAPER for router spawn test"
    )]
    fn install() -> Self {
        let mut previous = 0;
        // SAFETY: PR_GET_CHILD_SUBREAPER writes a single c_int into `previous`.
        let get_rc = unsafe { libc::prctl(libc::PR_GET_CHILD_SUBREAPER, &mut previous) };
        assert_eq!(get_rc, 0);
        // SAFETY: PR_SET_CHILD_SUBREAPER takes a scalar flag with no pointer arguments.
        let set_rc = unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) };
        assert_eq!(set_rc, 0);
        Self(previous)
    }
}

impl Drop for RouterSubreaper {
    #[expect(unsafe_code, reason = "restore Linux PR_SET_CHILD_SUBREAPER on drop")]
    fn drop(&mut self) {
        // SAFETY: restores the previously saved c_int subreaper state.
        let rc = unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, self.0) };
        assert_eq!(rc, 0);
    }
}

#[expect(
    unsafe_code,
    reason = "read SO_PEERCRED from test UnixStream via libc::getsockopt"
)]
fn peer_pid(stream: &UnixStream) -> u32 {
    // SAFETY: libc::ucred is plain C POD valid when zero-initialized.
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: stream owns a live AF_UNIX descriptor and both output pointers match length.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    assert_eq!(result, 0, "read router peer credentials");
    credentials.pid.try_into().unwrap()
}

fn scratch() -> tempfile::TempDir {
    tp_test_support::scratch("router-process-")
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end subprocess test verifies real system router spawn, migration, and readiness"
)]
fn ensure_spawns_and_waits_for_a_real_router() {
    use std::os::unix::fs::PermissionsExt;
    let _subreaper = RouterSubreaper::install();
    let directory = scratch();
    let runtime = directory.path().join("runtime");
    let spool = directory.path().join("spool");
    let database = directory.path().join("board.sqlite3");
    let lock = rusqlite::Connection::open(&database).unwrap();
    std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o600)).unwrap();
    lock.execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE")
        .unwrap();
    assert_eq!(
        lock.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        0,
        "the router initializes an unmigrated database"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut router = RouterProcess(None);
    let mut ensuring = EnsureProcess(Some(
        Command::new(env!("CARGO_BIN_EXE_trufflepig"))
            .env("TRUFFLEPIG_SYSTEM_DIR", &runtime)
            .env("TRUFFLEPIG_SPOOL_DIR", &spool)
            .env("TRUFFLEPIG_BOARD_DB", &database)
            .env("XDG_CONFIG_HOME", directory.path().join("config"))
            .env("XDG_DATA_HOME", directory.path().join("data"))
            .env("XDG_CACHE_HOME", directory.path().join("cache"))
            .args(["system", "ensure"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let stream = loop {
        if router.0.is_none() {
            let ensure_pid = ensuring.child().id();
            router.0 =
                std::fs::read_to_string(format!("/proc/{ensure_pid}/task/{ensure_pid}/children"))
                    .ok()
                    .and_then(|children| children.split_whitespace().next()?.parse().ok());
        }
        if let Ok(stream) = UnixStream::connect(runtime.join("daemon.sock")) {
            break stream;
        }
        assert!(Instant::now() < deadline, "spawned router did not bind");
        assert!(
            ensuring.child().try_wait().unwrap().is_none(),
            "ensure exited before bind"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    let pid = peer_pid(&stream);
    if let Some(tracked) = router.0 {
        assert_eq!(tracked, pid, "socket peer is the tracked ensure child");
    }
    router.0 = Some(pid);
    println!(
        "ensure pid={} spawned router pid={pid}",
        ensuring.child().id()
    );
    assert_ne!(pid, std::process::id(), "router is a separate process");
    assert_ne!(
        pid,
        ensuring.child().id(),
        "ensure spawned the router child"
    );
    let error = request_by(
        &runtime,
        &["system".into(), "status".into()],
        &RequestContext::new(None, None),
        QueryDeadline::after(Duration::from_millis(100)),
    )
    .expect_err("the spawned router cannot answer status while migration is blocked");
    let rendered = error.to_string();
    assert!(rendered.starts_with("daemon_reply_timeout: "), "{rendered}");
    let wait_ms = rendered
        .split_whitespace()
        .find_map(|field| field.strip_prefix("wait_ms=")?.parse::<u64>().ok())
        .expect("reply timeout renders wait_ms");
    let deadline_ms = rendered
        .split_whitespace()
        .find_map(|field| field.strip_prefix("deadline_ms=")?.parse::<u64>().ok())
        .expect("reply timeout renders deadline_ms");
    let retry_after_ms = rendered
        .split_whitespace()
        .find_map(|field| field.strip_prefix("retry_after_ms=")?.parse::<u64>().ok())
        .expect("reply timeout renders retry_after_ms");
    assert!(
        rendered
            .split_whitespace()
            .any(|field| field == "phase=awaiting_reply"),
        "{rendered}"
    );
    assert!(
        rendered
            .split_whitespace()
            .any(|field| field == "replay=read_only"),
        "{rendered}"
    );
    assert_eq!(retry_after_ms, 250, "{rendered}");
    assert!(deadline_ms <= 100, "{rendered}");
    assert!(wait_ms >= deadline_ms, "{rendered}");
    assert!(
        ensuring.child().try_wait().unwrap().is_none(),
        "ensure waits while migration is blocked"
    );
    drop(stream);
    lock.execute_batch("COMMIT").unwrap();
    let output = ensuring.finish(deadline);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply = request_by(
        &runtime,
        &["system".into(), "status".into()],
        &RequestContext::new(None, None),
        QueryDeadline::after(Duration::from_secs(2)),
    )
    .unwrap()
    .expect("spawned router answers after ensure succeeds");
    let status: serde_json::Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(status["status"], "ok");
    assert_eq!(status["process_id"], serde_json::json!(pid));
    assert_eq!(status["board_api"], BOARD_API);
    assert_eq!(status["schema_file"], SCHEMA_VERSION);
    assert_eq!(status["board_db"], serde_json::json!(database));
    stop(&runtime).unwrap();
    router.reap(Instant::now() + PROXY_REPLY_WAIT + Duration::from_secs(2));
    assert!(!runtime.join("daemon.sock").exists());
}
