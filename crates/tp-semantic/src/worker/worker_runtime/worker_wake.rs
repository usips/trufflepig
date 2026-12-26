//! One nonblocking wake socket for parsed frames and both executor channels.
//! Bytes only latch readiness. Each pass drains the channels themselves.
use super::{QueuedConnection, WorkerSocket, admission::MAX_ADMITTED, now_ms};
use std::{
    io::{self, ErrorKind, Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    sync::{
        Arc,
        mpsc::{self, Receiver, SendError, SyncSender, TrySendError},
    },
    time::Duration,
};

pub(in crate::worker) struct WorkerWake {
    reader: UnixStream,
    writer: Arc<UnixStream>,
}

/// Field order matters. The receiver must observe disconnection before
/// the final wake, including when an executor unwinds.
pub(in crate::worker) struct EventSender<T> {
    sender: SyncSender<T>,
    wake: WakeOnDrop,
}

struct WakeOnDrop(Arc<UnixStream>);

impl WakeOnDrop {
    fn notify(&self) {
        // A full socket already holds a wake. No sender waits for the loop.
        let _ = (&*self.0).write_all(&[1]);
    }
}

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        self.notify();
    }
}

impl<T> EventSender<T> {
    pub(in crate::worker) fn send(&self, event: T) -> Result<(), SendError<T>> {
        self.sender.send(event)?;
        self.wake.notify();
        Ok(())
    }

    pub(super) fn try_send(&self, event: T) -> Result<(), TrySendError<T>> {
        self.sender.try_send(event)?;
        self.wake.notify();
        Ok(())
    }
}

impl WorkerWake {
    pub(in crate::worker) fn open() -> io::Result<Self> {
        let (reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        writer.set_nonblocking(true)?;
        Ok(Self {
            reader,
            writer: Arc::new(writer),
        })
    }

    pub(in crate::worker) fn channel<T>(&self, capacity: usize) -> (EventSender<T>, Receiver<T>) {
        let (sender, receiver) = mpsc::sync_channel(capacity);
        let wake = WakeOnDrop(Arc::clone(&self.writer));
        (EventSender { sender, wake }, receiver)
    }

    /// Queued peers need only hangup/error events. POLLIN would spin on
    /// unconsumed bytes or a write half-close while an executor is busy.
    #[expect(
        unsafe_code,
        reason = "poll a bounded set of borrowed Unix descriptors"
    )]
    pub(super) fn wait<'a>(
        &self,
        socket: &WorkerSocket,
        queued: impl Iterator<Item = &'a QueuedConnection>,
        maintenance: Option<Duration>,
    ) -> io::Result<()> {
        let mut fds = [libc::pollfd {
            fd: -1,
            events: 0,
            revents: 0,
        }; MAX_ADMITTED + 2];
        fds[0].fd = socket.as_raw_fd();
        fds[0].events = libc::POLLIN;
        fds[1].fd = self.reader.as_raw_fd();
        fds[1].events = libc::POLLIN;
        let mut count = 2;
        let now = now_ms();
        let mut limit = maintenance;
        for peer in queued {
            fds[count].fd = peer.stream.as_raw_fd();
            count += 1;
            let remaining = Duration::from_millis(peer.dispatch_deadline_ms.saturating_sub(now));
            limit = Some(limit.map_or(remaining, |left| left.min(remaining)));
        }
        let timeout = limit.map_or(-1, |left| left.as_millis().min(i32::MAX as u128) as i32);
        // SAFETY: the array covers count initialized descriptors, kept live for this call.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), count as libc::nfds_t, timeout) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != ErrorKind::Interrupted {
                return Err(error);
            }
        }
        if fds[..2]
            .iter()
            .any(|fd| fd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0)
        {
            return Err(io::Error::other("worker listener or wake socket failed"));
        }
        if fds[1].revents & libc::POLLIN != 0 {
            // A bounded drain yields to requests even during a burst of completions.
            let _ = (&self.reader).read(&mut [0; 128]);
        }
        Ok(())
    }
}
