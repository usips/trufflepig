//! Replaces a stale index owner through its connected socket before dispatching.

use super::{
    DaemonRequest, QueryDeadline, RUNNING_PROBE_WAIT, RequestContext, arguments, connect,
    connect_timed_out, exchange_connected, running_by,
};
use crate::background_process::BackgroundChild;
#[cfg(target_os = "linux")]
use crate::background_process::replaced_executable_path;
use anyhow::Result;
#[cfg(target_os = "linux")]
use std::{fs, os::fd::AsRawFd, os::unix::fs::MetadataExt};
use std::{io, os::unix::net::UnixStream, path::Path, time::Duration};

const START_WAIT: Duration = Duration::from_secs(3);
const OWNER_POLL: Duration = Duration::from_millis(25);

enum IndexOwnerConnection {
    Listening(UnixStream),
    Absent,
    Retired,
}

pub(super) fn connect_index_owner(
    cache: &Path,
    deadline: &QueryDeadline,
) -> Result<Option<UnixStream>> {
    match dial_index_owner(cache, deadline)? {
        IndexOwnerConnection::Listening(stream) => Ok(Some(stream)),
        IndexOwnerConnection::Absent | IndexOwnerConnection::Retired => Ok(None),
    }
}

/// Checks for an index owner, retiring a replaced owner before reporting absence.
pub fn index_owner_running_by(cache: &Path, deadline: &QueryDeadline) -> Result<bool> {
    Ok(connect_index_owner(cache, deadline)?.is_some())
}

/// Checks a contended startup lock. A saturated listener keeps ownership;
/// a verified replaced owner can release its socket under the longer deadline.
pub fn startup_index_owner_running_by(cache: &Path, deadline: &QueryDeadline) -> Result<bool> {
    let stream = match connect(cache, &deadline.capped(RUNNING_PROBE_WAIT)) {
        Ok(Some(stream)) => stream,
        Ok(None) => return Ok(false),
        Err(error) if connect_timed_out(&error) => return Ok(true),
        Err(error) => return Err(error),
    };
    Ok(matches!(
        retire_replaced_owner(cache, stream, deadline)?,
        IndexOwnerConnection::Listening(_)
    ))
}

/// Waits for a spawned successor and forwards the request at most once.
/// A stale listener that took the socket during startup permits one fresh wait.
pub fn wait_for_index_owner_by(
    cache: &Path,
    args: &[String],
    context: &RequestContext,
    child: &BackgroundChild,
    deadline: &QueryDeadline,
) -> Result<Option<String>> {
    let request = arguments(args, context);
    request.validate()?;
    let mut startup = deadline.capped(START_WAIT);
    let mut retired_owner = false;
    while !startup.expired() {
        let wait_budget = deadline.remaining();
        match dial_index_owner(cache, deadline)? {
            IndexOwnerConnection::Listening(stream) => {
                return exchange_connected(stream, &request, deadline, wait_budget).map(Some);
            }
            IndexOwnerConnection::Retired if !retired_owner => {
                retired_owner = true;
                startup = deadline.capped(START_WAIT);
            }
            IndexOwnerConnection::Absent | IndexOwnerConnection::Retired => {}
        }
        if !retired_owner && child.exited() && !running_by(cache, deadline)? {
            break;
        }
        std::thread::sleep(startup.cap(OWNER_POLL));
    }
    Ok(None)
}

fn dial_index_owner(cache: &Path, deadline: &QueryDeadline) -> Result<IndexOwnerConnection> {
    match connect(cache, deadline)? {
        Some(stream) => retire_replaced_owner(cache, stream, deadline),
        None => Ok(IndexOwnerConnection::Absent),
    }
}

fn retire_replaced_owner(
    cache: &Path,
    mut stream: UnixStream,
    deadline: &QueryDeadline,
) -> Result<IndexOwnerConnection> {
    loop {
        let Some(pid) = replaced_index_peer(&stream) else {
            return Ok(IndexOwnerConnection::Listening(stream));
        };
        // Use the verified connection itself so a racing successor cannot get the stop.
        match exchange_connected(stream, &DaemonRequest::Stop, deadline, deadline.remaining()) {
            Ok(_) => {}
            Err(error) if peer_closed(&error) => {}
            Err(error) => return Err(error),
        }
        stream = loop {
            std::thread::sleep(deadline.cap(OWNER_POLL));
            let Some(next) = connect(cache, deadline)? else {
                return Ok(IndexOwnerConnection::Retired);
            };
            if peer_pid(&next) != Some(pid) {
                break next;
            }
        };
    }
}

#[cfg(target_os = "linux")]
fn replaced_index_peer(stream: &UnixStream) -> Option<libc::pid_t> {
    let pid = peer_pid(stream)?;
    let process = format!("/proc/{pid}");
    let process = Path::new(&process);
    let process_exe = process.join("exe");
    let image = fs::read_link(&process_exe).ok()?;
    let installed = replaced_executable_path(&image)?;
    let current_exe = std::env::current_exe().ok()?;
    if installed != current_exe.as_path() {
        return None;
    }
    let old = fs::metadata(&process_exe).ok()?;
    let current = fs::metadata("/proc/self/exe").ok()?;
    if same_inode(&old, &current)
        || !same_inode(&current, &fs::metadata(installed).ok()?)
        || fs::metadata(&image).is_ok_and(|literal| same_inode(&old, &literal))
    {
        return None;
    }
    // An explicit cache can point at another daemon role's socket. Its owner
    // still needs to be a root daemon or workspace coordinator to retire it.
    let command_line = fs::read(process.join("cmdline")).ok()?;
    is_index_owner_command(&command_line).then_some(pid)
}

#[cfg(not(target_os = "linux"))]
fn replaced_index_peer(_stream: &UnixStream) -> Option<libc::pid_t> {
    None
}

#[cfg(target_os = "linux")]
fn same_inode(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

#[cfg(target_os = "linux")]
fn is_index_owner_command(command_line: &[u8]) -> bool {
    let mut index_owner = false;
    for arg in command_line.split(|&byte| byte == 0).skip(1) {
        match arg {
            b"serve" | b"workspace-serve" => index_owner = true,
            b"system-serve" | b"history-serve" | b"semantic-worker-serve" | b"board-serve" => {
                return false;
            }
            _ => {}
        }
    }
    index_owner
}

#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "read SO_PEERCRED and geteuid via libc on Linux")]
fn peer_pid(stream: &UnixStream) -> Option<libc::pid_t> {
    // SAFETY: ucred contains only integer fields, so zero is a valid value.
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let mut length = size;
    // SAFETY: the stream's descriptor is live and both output buffers are valid.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    // SAFETY: geteuid takes no arguments and cannot fail.
    let uid = unsafe { libc::geteuid() };
    (result == 0 && length == size && credentials.pid > 0 && credentials.uid == uid)
        .then_some(credentials.pid)
}

#[cfg(not(target_os = "linux"))]
fn peer_pid(_stream: &UnixStream) -> Option<libc::pid_t> {
    None
}

fn peer_closed(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::UnexpectedEof
            )
        })
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::is_index_owner_command;

    #[test]
    fn only_index_owner_commands_allow_retirement() {
        assert!(is_index_owner_command(
            b"trufflepig\0--root\0/repo\0serve\0"
        ));
        assert!(is_index_owner_command(b"trufflepig\0workspace-serve\0"));
        assert!(!is_index_owner_command(b"trufflepig\0system-serve\0"));
        assert!(!is_index_owner_command(
            b"trufflepig\0--root\0serve\0system-serve\0"
        ));
        assert!(!is_index_owner_command(
            b"trufflepig\0history-serve\0--history-cache\0serve\0"
        ));
        assert!(!is_index_owner_command(b"serve\0history-serve\0"));
    }
}
