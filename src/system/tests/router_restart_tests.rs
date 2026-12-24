//! `system ensure` right after a router stopped or was killed.
use super::router_spawn_tests::isolated_test;
use super::*;
use tp_runtime::background_process::{BackgroundChild, spawn_background};

const SERVER: &str = "TRUFFLEPIG_SYSTEM_TEST_RESTART_SERVER";
const STOPPED: &str = "system::tests::router_restart_tests::ensure_right_after_a_stop_is_answered";
const KILLED: &str = "system::tests::router_restart_tests::ensure_right_after_a_kill_is_answered";

/// Runs this test binary again as a router process.
fn spawn_server(test: &str) -> Result<BackgroundChild> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .env(SERVER, "1")
        .args([test, "--exact", "--nocapture"]);
    Ok(spawn_background(&mut command)?)
}

/// Ends a serving router with `end`, then ensures one at once.
fn ensure_after(test: &str, end: impl FnOnce(&BackgroundChild, &Path)) {
    if std::env::var_os(SERVER).is_some() {
        serve().unwrap();
        return;
    }
    if isolated_test(test) {
        return;
    }
    let runtime = system_dir().unwrap();
    let wait = Duration::from_secs(10);
    let router = spawn_server(test).unwrap();
    let answered = QueryDeadline::after(wait);
    while !tp_runtime::daemon_transport::running(&runtime) {
        assert!(!answered.expired(), "the first router did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
    super::ensure_with(wait, |_| panic!("the first router listens")).unwrap();
    end(&router, &runtime);
    let started = Instant::now();
    let ensured = super::ensure_with(wait, |_| {
        Ok(managed_unit::RouterStart::Child(spawn_server(test)?))
    });
    let elapsed = started.elapsed();
    let stopped = tp_runtime::daemon_transport::stop(&runtime);
    ensured.unwrap();
    stopped.unwrap();
    assert!(
        elapsed < Duration::from_secs(4),
        "ensure took {elapsed:?} after the router went away"
    );
}

#[test]
fn ensure_right_after_a_stop_is_answered() {
    ensure_after(STOPPED, |_, runtime| {
        tp_runtime::daemon_transport::stop(runtime).unwrap();
    });
}

#[test]
#[expect(unsafe_code, reason = "kill the test's own router with libc::kill")]
fn ensure_right_after_a_kill_is_answered() {
    ensure_after(KILLED, |router, _| {
        // SAFETY: the pid is this test's child, which its waiter reaps only after exit.
        unsafe { libc::kill(router.id() as libc::pid_t, libc::SIGKILL) };
        while !router.exited() {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            spool_dir().join("heartbeat").exists(),
            "a killed router leaves its heartbeat"
        );
    });
}
