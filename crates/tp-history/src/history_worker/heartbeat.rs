//! Keeps a root registered and its worker running, independently of requests.

use super::RegistrationLease;
use crate::Result;
use std::path::Path;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;
use tp_kernel::coded_error::ErrorChain;

/// Holds a root's registration until daemon shutdown and restarts a lost worker.
pub struct Heartbeat {
    stop: SyncSender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Heartbeat {
    #[expect(
        clippy::print_stderr,
        reason = "background history heartbeat failure diagnostic"
    )]
    pub fn start(root: &Path, cache: &Path) -> Result<Self> {
        let mut lease = Some(super::start(root, cache)?);
        let root = root.canonicalize()?;
        let cache = cache.canonicalize()?;
        Self::spawn(super::POLL_INTERVAL, move || {
            let renewed = if lease.as_ref().is_some_and(RegistrationLease::is_current) {
                super::ensure_worker(&root, &cache)
            } else {
                super::start(&root, &cache).map(|renewed| lease = Some(renewed))
            };
            if let Err(error) = renewed {
                eprintln!(
                    "trufflepig: history heartbeat failed: {}",
                    ErrorChain(&error)
                );
            }
        })
    }

    fn spawn(interval: Duration, mut renew: impl FnMut() + Send + 'static) -> Result<Self> {
        let (stop, receive) = sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("history-heartbeat".into())
            .spawn(move || {
                while matches!(
                    receive.recv_timeout(interval),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    renew();
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

/// Longest wait for a renewal in flight before the thread is detached.
const STOP_GRACE: Duration = Duration::from_secs(3);

impl Drop for Heartbeat {
    fn drop(&mut self) {
        let _ = self.stop.try_send(());
        let Some(thread) = self.thread.take() else {
            return;
        };
        // A renewal blocked on a contended lease lock must not pin a daemon
        // whose root is gone; the thread dies with the process either way.
        let deadline = std::time::Instant::now() + STOP_GRACE;
        while !thread.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn heartbeat_runs_while_caller_is_busy_and_drop_stops_it() -> Result<()> {
        let calls = Arc::new(AtomicUsize::new(0));
        let background_calls = calls.clone();
        let (tick, receive) = sync_channel(1);
        let heartbeat = Heartbeat::spawn(Duration::from_millis(5), move || {
            background_calls.fetch_add(1, Ordering::SeqCst);
            let _ = tick.try_send(());
        })?;
        receive.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(heartbeat);
        let stopped = calls.load(Ordering::SeqCst);
        assert!(stopped > 0);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(calls.load(Ordering::SeqCst), stopped);
        Ok(())
    }

    #[test]
    fn drop_detaches_a_renewal_that_never_returns() -> Result<()> {
        let (started, wait_started) = sync_channel(1);
        let heartbeat = Heartbeat::spawn(Duration::from_millis(5), move || {
            let _ = started.try_send(());
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        })?;
        wait_started.recv_timeout(Duration::from_secs(1)).unwrap();
        let start = std::time::Instant::now();
        drop(heartbeat);
        let elapsed = start.elapsed();
        assert!(elapsed >= STOP_GRACE && elapsed < STOP_GRACE + Duration::from_secs(1));
        Ok(())
    }

    #[test]
    fn drop_wakes_a_long_heartbeat_wait() -> Result<()> {
        let heartbeat = Heartbeat::spawn(Duration::from_secs(60), || {})?;
        let start = std::time::Instant::now();
        drop(heartbeat);
        assert!(start.elapsed() < Duration::from_secs(1));
        Ok(())
    }
}
