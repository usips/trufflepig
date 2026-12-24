//! Starts an executable that this test process has just copied.
use std::{
    io::ErrorKind,
    process::{Child, Command},
    time::{Duration, Instant},
};

const BUSY_LIMIT: Duration = Duration::from_secs(5);

/// Spawns `command`, retrying while its executable is still open for writing.
///
/// A child that a parallel test forks during the copy holds the copy's write
/// descriptor until it execs, and Linux refuses to run a file open for writing.
#[track_caller]
pub fn spawn_copied(command: &mut Command) -> Child {
    let deadline = Instant::now() + BUSY_LIMIT;
    loop {
        match command.spawn() {
            Ok(child) => return child,
            Err(error)
                if error.kind() == ErrorKind::ExecutableFileBusy && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("failed to start {:?}: {error}", command.get_program()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_still_open_for_writing_starts_once_it_is_closed() {
        let directory = crate::scratch("copied-exe-");
        let copy = directory.path().join("true");
        std::fs::copy("/bin/true", &copy).unwrap();
        let writer = std::fs::OpenOptions::new().write(true).open(&copy).unwrap();
        let busy = Command::new(&copy).spawn().unwrap_err();
        assert_eq!(busy.kind(), ErrorKind::ExecutableFileBusy);
        let closing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(writer);
        });
        let status = spawn_copied(&mut Command::new(&copy)).wait().unwrap();
        assert!(status.success());
        closing.join().unwrap();
    }
}
