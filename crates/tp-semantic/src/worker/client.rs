use super::{WorkerStatus, lease, protocol};
use crate::{runtime_config::InferenceConfig, semantic_error::Result};
#[cfg(feature = "semantic")]
use std::time::{SystemTime, UNIX_EPOCH};
use std::{
    io::{self, ErrorKind},
    os::{
        fd::{FromRawFd, RawFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::Path,
    time::{Duration, Instant},
};
#[cfg(feature = "semantic")]
use tp_kernel::coded_error::CodedContext;

const IO_SLICE: Duration = Duration::from_millis(25);

/// End-to-end deadline for one rerank request through the shared worker.
pub const RERANK_DEADLINE: Duration = Duration::from_millis(1500);

/// Score (query, document) pairs through the shared worker within `budget`,
/// capped at [`RERANK_DEADLINE`]. Never loads a model in this process.
#[cfg(feature = "semantic")]
pub fn rerank_query(
    cache_identity: &Path,
    query: &str,
    documents: &[String],
    budget: Duration,
) -> Result<Vec<f32>> {
    let started = Instant::now();
    let deadline_instant = started + budget.min(RERANK_DEADLINE);
    protocol::validate_rerank_inputs(query, documents)?;
    let config = InferenceConfig::load()?;
    let cache = super::lease::worker_cache_dir()?;
    let remaining = deadline_instant.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(coded!(SemanticTimeout, "request exceeded its deadline before send").into());
    }
    let deadline_ms = SystemTime::now()
        .checked_add(remaining)
        .with_coded_context(|| coded!(SemanticWorker, "system clock overflow"))?
        .duration_since(UNIX_EPOCH)
        .with_coded_context(|| coded!(SemanticWorker, "system clock precedes unix epoch"))?
        .as_millis() as u64;
    let request = protocol::WorkerRequest::new(
        &config,
        protocol::WorkerCommand::Rerank {
            root_id: cache_identity.to_string_lossy().into_owned(),
            query: query.to_owned(),
            documents: documents.to_vec(),
            deadline_ms,
        },
    );
    let mut stream = match connect(&cache, deadline_instant) {
        Ok(stream) => stream,
        Err(error)
            if error.kind() == ErrorKind::NotFound
                || error.kind() == ErrorKind::ConnectionRefused =>
        {
            let _ = super::ensure_started_until(cache_identity, deadline_instant)?;
            return Err(coded!(SemanticLoading, "inference worker is starting").into());
        }
        Err(error) => return Err(error.into()),
    };
    configure_io(&stream, deadline_instant)?;
    protocol::write_request_with_deadline(&mut stream, &request, deadline_instant)?;
    match protocol::read_reply_with_deadline(&mut stream, deadline_instant)? {
        protocol::WorkerReply::Scores { values } => Ok(values),
        protocol::WorkerReply::Error { message } => Err(coded!(RerankWorker, "{message}").into()),
        protocol::WorkerReply::Status(_) | protocol::WorkerReply::Embeddings { .. } => {
            Err(coded!(RerankWorker, "invalid rerank response").into())
        }
    }
}

#[expect(
    unsafe_code,
    reason = "nonblocking AF_UNIX socket connect with deadline"
)]
pub(super) fn connect(cache: &Path, deadline: Instant) -> io::Result<UnixStream> {
    let path = cache.join(lease::SOCKET_NAME);
    let bytes = path.as_os_str().as_bytes();
    let address = unix_address(bytes)?;
    // SAFETY: socket takes no pointers and returns a fresh descriptor or -1.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = SocketFd(fd);
    let address_length = address_length(bytes.len());
    // SAFETY: fd is live and address is valid for address_length bytes.
    let result = unsafe {
        libc::connect(
            fd.0,
            (&address as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
            address_length,
        )
    };
    if result < 0 {
        let error = io::Error::last_os_error();
        let in_progress = matches!(
            error.raw_os_error(),
            Some(code) if code == libc::EINPROGRESS || code == libc::EALREADY
        );
        if !in_progress {
            return Err(error);
        }
        wait_for_connect(fd.0, deadline)?;
    }
    // SAFETY: fd is a connected AF_UNIX descriptor whose ownership transfers to UnixStream; forget(fd) prevents double-close.
    let stream = unsafe { UnixStream::from_raw_fd(fd.0) };
    std::mem::forget(fd);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

pub(super) fn configure_io(stream: &UnixStream, deadline: Instant) -> io::Result<()> {
    let remaining = remaining(deadline)?;
    let timeout = remaining.min(IO_SLICE);
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))
}

pub(super) fn request_status(
    cache: &Path,
    config: &InferenceConfig,
    deadline: Instant,
) -> Result<WorkerStatus> {
    let mut stream = connect(cache, deadline)?;
    configure_io(&stream, deadline)?;
    let request = protocol::WorkerRequest::new(config, protocol::WorkerCommand::Status);
    protocol::write_request_with_deadline(&mut stream, &request, deadline)?;
    match protocol::read_reply_with_deadline(&mut stream, deadline)? {
        protocol::WorkerReply::Status(status) => Ok(*status),
        protocol::WorkerReply::Error { message } => {
            Err(tp_kernel::coded_error::relayed_error(message).into())
        }
        protocol::WorkerReply::Embeddings { .. } | protocol::WorkerReply::Scores { .. } => {
            Err(coded!(SemanticWorker, "invalid status response").into())
        }
    }
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        Err(io::Error::new(
            ErrorKind::TimedOut,
            "worker IPC deadline exceeded",
        ))
    } else {
        Ok(remaining)
    }
}

#[expect(unsafe_code, reason = "zero-initialize and populate libc::sockaddr_un")]
fn unix_address(bytes: &[u8]) -> io::Result<libc::sockaddr_un> {
    let path_capacity =
        std::mem::size_of::<libc::sockaddr_un>() - std::mem::size_of::<libc::sa_family_t>();
    if bytes.is_empty() || bytes.len() >= path_capacity {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "worker socket path is too long",
        ));
    }
    // SAFETY: sockaddr_un is plain C POD valid when zero-initialized.
    let mut address = unsafe { std::mem::zeroed::<libc::sockaddr_un>() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    // SAFETY: bytes.len() < path_capacity leaves room for the trailing NUL and does not overlap address.
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            address.sun_path.as_mut_ptr().cast::<u8>(),
            bytes.len(),
        );
    }
    Ok(address)
}

fn address_length(path_length: usize) -> libc::socklen_t {
    (std::mem::size_of::<libc::sa_family_t>() + path_length + 1) as libc::socklen_t
}

#[expect(
    unsafe_code,
    reason = "poll and SO_ERROR getsockopt for bounded nonblocking connect"
)]
fn wait_for_connect(fd: RawFd, deadline: Instant) -> io::Result<()> {
    loop {
        let remaining = remaining(deadline)?;
        let millis = remaining.as_millis().min(i32::MAX as u128).max(1) as i32;
        let mut poll_fd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: poll_fd points to one initialized libc::pollfd for this call.
        let result = unsafe { libc::poll(&mut poll_fd, 1, millis) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if result == 0 {
            continue;
        }
        if poll_fd.revents & libc::POLLNVAL != 0 {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        }
        if poll_fd.revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP) == 0 {
            continue;
        }
        let mut socket_error = 0_i32;
        let mut length = std::mem::size_of::<i32>() as libc::socklen_t;
        // SAFETY: socket_error and length point to initialized writable storage of matching size.
        let result = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&mut socket_error as *mut i32).cast(),
                &mut length,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        if socket_error != 0 {
            return Err(io::Error::from_raw_os_error(socket_error));
        }
        return Ok(());
    }
}

struct SocketFd(RawFd);

impl Drop for SocketFd {
    #[expect(unsafe_code, reason = "close owned socket descriptor on drop")]
    fn drop(&mut self) {
        // SAFETY: SocketFd uniquely owns self.0 until forgotten after UnixStream transfer.
        unsafe {
            libc::close(self.0);
        }
    }
}

#[cfg(test)]
mod tests;
