use super::*;
use std::{
    process::Command,
    time::{Duration, Instant},
};

const HOLDER_BASE: &str = "TRUFFLEPIG_TEST_SLOT_HOLDER";

/// Retries for a moment: a process another test thread is starting briefly
/// shares every open lock of this one, until it executes its program.
pub(in crate::cli::root_daemon) fn eventually<T>(mut attempt: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(value) = attempt() {
            return value;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "never free");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_third_build_waits_for_a_free_slot() {
    let base = tp_test_support::scratch_dir();
    let slots = || BuildSlots::new(base.path());
    let first = eventually(|| slots().try_take(false));
    let second = eventually(|| slots().try_take(true));
    let mut waiter = slots();
    assert!(waiter.try_take(false).is_none());
    drop(first);
    let third = eventually(|| waiter.try_take(false));
    assert!(slots().try_take(false).is_none());
    drop((second, third));
    eventually(|| slots().try_take(false));
}

#[test]
fn a_waiting_reader_goes_first() {
    let base = tp_test_support::scratch_dir();
    let slots = || BuildSlots::new(base.path());
    let first = eventually(|| slots().try_take(false));
    let second = eventually(|| slots().try_take(false));
    let (mut background, mut asked) = (slots(), slots());
    assert!(asked.try_take(true).is_none());
    drop(first);
    assert!(background.try_take(false).is_none(), "a reader is in line");
    let _built = eventually(|| asked.try_take(true));
    drop(second);
    eventually(|| background.try_take(false));
}

#[test]
fn a_killed_builder_frees_its_slot() {
    if let Some(base) = std::env::var_os(HOLDER_BASE) {
        let base = PathBuf::from(base);
        let _slot = BuildSlots::new(&base).try_take(false).unwrap();
        fs::write(base.join("held"), "").unwrap();
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    let base = tp_test_support::scratch_dir();
    let mut holder = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "cli::root_daemon::build_slots::tests::a_killed_builder_frees_its_slot",
        ])
        .env(HOLDER_BASE, base.path())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while !base.path().join("held").exists() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "holder never started"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let _other = eventually(|| BuildSlots::new(base.path()).try_take(false));
    let mut waiter = BuildSlots::new(base.path());
    let busy = waiter.try_take(false).is_none();
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert!(busy, "the holder process has the other slot");
    eventually(|| waiter.try_take(false));
}

#[test]
fn an_unusable_lock_directory_does_not_stop_builds() {
    let base = tp_test_support::scratch_dir();
    fs::write(base.path().join(DIRECTORY), "a file").unwrap();
    let slots: Vec<_> = (0..SLOTS + 1)
        .map(|_| BuildSlots::new(base.path()).try_take(false))
        .collect();
    assert!(slots.iter().all(Option::is_some));
}
