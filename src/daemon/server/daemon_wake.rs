//! Wakes a daemon's two sleeping loops, so idle daemons block instead of polling.
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

/// One latch per loop: a wake sent while its loop is busy ends the next wait.
#[derive(Default)]
pub(in crate::daemon) struct DaemonWake {
    maintenance: Mutex<bool>,
    maintenance_signal: Condvar,
    ingress: Option<IngressWake>,
}

/// A socket pair whose readable end joins the accept loop's descriptor wait.
struct IngressWake {
    sender: UnixStream,
    receiver: UnixStream,
}

impl DaemonWake {
    /// Without descriptors to spare the accept loop falls back to polling.
    pub(super) fn open() -> Self {
        let ingress = UnixStream::pair().and_then(|(sender, receiver)| {
            sender.set_nonblocking(true)?;
            receiver.set_nonblocking(true)?;
            Ok(IngressWake { sender, receiver })
        });
        Self {
            ingress: ingress.ok(),
            ..Self::default()
        }
    }

    pub(in crate::daemon) fn wake_maintenance(&self) {
        *self
            .maintenance
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
        self.maintenance_signal.notify_one();
    }

    /// Blocks the maintenance thread until a wake or for at most `limit`.
    pub(in crate::daemon) fn wait_maintenance(&self, limit: Duration) {
        let woken = self
            .maintenance
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (mut woken, _) = self
            .maintenance_signal
            .wait_timeout_while(woken, limit, |woken| !*woken)
            .unwrap_or_else(PoisonError::into_inner);
        *woken = false;
    }

    /// Blocks for `limit` or until `stopped`; other wakes stay latched for the next
    /// [`Self::wait_maintenance`].
    pub(in crate::daemon) fn wait_until_stopped(
        &self,
        limit: Duration,
        stopped: impl Fn() -> bool,
    ) {
        let guard = self
            .maintenance
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let _ = self
            .maintenance_signal
            .wait_timeout_while(guard, limit, |_| !stopped());
    }

    pub(super) fn wake_ingress(&self) {
        if let Some(ingress) = &self.ingress {
            // A full buffer already holds a wake.
            let _ = (&ingress.sender).write(&[1]);
        }
    }

    /// The descriptor that turns readable on a wake, if one could be opened.
    pub(super) fn ingress_fd(&self) -> Option<RawFd> {
        self.ingress
            .as_ref()
            .map(|ingress| ingress.receiver.as_raw_fd())
    }

    pub(super) fn drain_ingress(&self) {
        if let Some(ingress) = &self.ingress {
            let mut wakes = [0; 64];
            while matches!((&ingress.receiver).read(&mut wakes), Ok(count) if count > 0) {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Instant;

    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn a_wake_ends_the_current_or_the_next_maintenance_wait() {
        let wake = Arc::new(DaemonWake::open());
        let started = Instant::now();
        wake.wake_maintenance();
        wake.wait_maintenance(LONG);
        let waker = Arc::clone(&wake);
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            waker.wake_maintenance();
        });
        wake.wait_maintenance(LONG);
        sender.join().unwrap();
        assert!(started.elapsed() < LONG / 2);

        let quiet = Instant::now();
        wake.wait_maintenance(Duration::from_millis(40));
        assert!(
            quiet.elapsed() >= Duration::from_millis(40),
            "wakes are consumed"
        );
    }
}
