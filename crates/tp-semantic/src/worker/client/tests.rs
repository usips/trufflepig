use super::*;
use std::{os::unix::io::AsRawFd, os::unix::net::UnixListener, thread};

#[test]
#[expect(
    unsafe_code,
    reason = "shrink UnixListener backlog to 1 for timeout test"
)]
fn connect_to_full_backlog_returns_by_deadline() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let path = directory.path().join(lease::SOCKET_NAME);
    let listener = UnixListener::bind(&path)?;
    // SAFETY: listener owns a live bound AF_UNIX descriptor.
    let result = unsafe { libc::listen(listener.as_raw_fd(), 1) };
    assert_eq!(result, 0);
    let mut clients = Vec::new();
    for _ in 0..8 {
        match connect(directory.path(), Instant::now() + Duration::from_millis(20)) {
            Ok(stream) => clients.push(stream),
            Err(_) => break,
        }
    }
    assert!(!clients.is_empty());

    let started = Instant::now();
    let result = connect(directory.path(), started + Duration::from_millis(40));
    assert!(result.is_err());
    assert!(started.elapsed() < Duration::from_millis(500));
    drop(clients);
    Ok(())
}

#[test]
fn nonresponding_peer_is_bounded_by_absolute_deadline() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let path = directory.path().join(lease::SOCKET_NAME);
    let listener = UnixListener::bind(&path)?;
    let acceptor = thread::spawn(move || {
        let (_stream, _) = listener.accept().expect("accept client");
        thread::sleep(Duration::from_millis(100));
    });
    let deadline = Instant::now() + Duration::from_millis(35);
    let mut stream = connect(directory.path(), deadline)?;
    configure_io(&stream, deadline)?;
    let error = protocol::read_reply_with_deadline(&mut stream, deadline)
        .expect_err("silent peer must hit deadline");
    let message = tp_kernel::coded_error::format_chain(&error);
    assert!(message.contains("deadline") || message.contains("timed out"));
    acceptor.join().expect("acceptor thread");
    Ok(())
}
