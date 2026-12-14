//! Termination-signal cleanup for the foreground board web service.
//! SIGTERM/SIGINT/SIGHUP/SIGQUIT stay blocked in every thread; a dedicated
//! waiter consumes them with sigwait and runs the shutdown action, so systemd
//! stops, Ctrl-C, hangups, and quits all remove the published endpoint
//! before the process exits.

use super::{
    board_web_error::Result,
    published_endpoint::{PublishedEndpoint, remove_published_endpoint},
};
use std::{
    sync::Arc,
    thread::{self, JoinHandle},
};

const TERMINATION: [i32; 4] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT];

/// Block termination signals in the calling thread; threads spawned later
/// inherit the mask, keeping the signals pending for the waiter instead of
/// killing the process outright. Call before spawning any thread.
pub(crate) fn block_termination() -> Result<()> {
    block(&TERMINATION)
}

/// Remove the descriptor on a blocked termination signal, holding the
/// publication lock through successful process exit.
pub(crate) fn spawn_exit_waiter(published: Arc<PublishedEndpoint>) -> Result<JoinHandle<()>> {
    spawn_waiter(&TERMINATION, move || {
        let _publication_guard = remove_published_endpoint(&published);
        #[cfg(test)]
        published.check_exit_lock_for_test();
        std::process::exit(0);
    })
}

#[expect(
    unsafe_code,
    reason = "block termination signals via POSIX pthread_sigmask"
)]
fn block(signals: &[i32]) -> Result<()> {
    let set = signal_set(signals)?;
    // SAFETY: set is fully initialized; pthread_sigmask changes only the
    // calling thread's signal mask.
    let result = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) };
    if result != 0 {
        return Err(coded!(BoardWebShutdown, "block termination signals")
            .caused_by(std::io::Error::from_raw_os_error(result))
            .into());
    }
    Ok(())
}

fn spawn_waiter(
    signals: &[i32],
    cleanup: impl FnOnce() + Send + 'static,
) -> Result<JoinHandle<()>> {
    let set = signal_set(signals)?;
    Ok(thread::spawn(move || {
        if wait_for_signal(&set) {
            cleanup();
        }
    }))
}

#[expect(
    unsafe_code,
    reason = "await blocked termination signals via POSIX sigwait"
)]
fn wait_for_signal(set: &libc::sigset_t) -> bool {
    let mut received = 0;
    // SAFETY: set is fully initialized and its signals are blocked in this
    // thread, which sigwait requires.
    unsafe { libc::sigwait(set, &mut received) == 0 }
}

#[expect(
    unsafe_code,
    reason = "construct POSIX sigset_t via sigemptyset and sigaddset"
)]
fn signal_set(signals: &[i32]) -> Result<libc::sigset_t> {
    // SAFETY: set is zero-initialized, then filled by sigemptyset/sigaddset;
    // every signal number is a libc constant.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        if libc::sigemptyset(&mut set) != 0 {
            return Err(coded!(BoardWebShutdown, "build signal set")
                .caused_by(std::io::Error::last_os_error())
                .into());
        }
        for &signal in signals {
            if libc::sigaddset(&mut set, signal) != 0 {
                return Err(coded!(BoardWebShutdown, "build signal set")
                    .caused_by(std::io::Error::last_os_error())
                    .into());
            }
        }
        Ok(set)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn blocked_termination_signal_reaches_the_waiter_and_runs_cleanup() {
        let directory = tp_test_support::scratch("web-signal-");
        let descriptor = directory.path().join("board-web.json");
        std::fs::write(&descriptor, "{}").unwrap();
        block(&[libc::SIGUSR1]).unwrap();
        let (sender, receiver) = mpsc::channel();
        let cleanup_path = descriptor.clone();
        let waiter = thread::spawn(move || {
            #[expect(
                unsafe_code,
                reason = "query waiter thread id in test via POSIX pthread_self"
            )]
            let self_tid =
                // SAFETY: pthread_self has no preconditions and cannot fail.
                unsafe { libc::pthread_self() };
            sender.send(self_tid).unwrap();
            let set = signal_set(&[libc::SIGUSR1]).unwrap();
            assert!(wait_for_signal(&set));
            std::fs::remove_file(&cleanup_path).unwrap();
        });
        let target = receiver.recv().unwrap();
        #[expect(
            unsafe_code,
            reason = "send thread-directed test signal via POSIX pthread_kill"
        )]
        let killed =
            // SAFETY: target is the live pthread handle of our own waiter thread;
            // the signal is thread-directed, so no other thread can receive it.
            unsafe { libc::pthread_kill(target, libc::SIGUSR1) };
        assert_eq!(killed, 0);
        waiter.join().unwrap();
        assert!(!descriptor.exists(), "cleanup removed the descriptor");
        let set = signal_set(&[libc::SIGUSR1]).unwrap();
        #[expect(
            unsafe_code,
            reason = "restore thread signal mask in test via POSIX pthread_sigmask"
        )]
        let unblocked =
            // SAFETY: set is fully initialized; restoring the mask after the
            // consumed signal cannot deliver anything.
            unsafe { libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut()) };
        assert_eq!(unblocked, 0);
    }
}
