use super::*;

#[test]
fn a_build_id_read_after_replacement_describes_the_running_image() {
    tp_test_support::unlinked_executable::run_unlinked(
        "build_identity::tests::replaced_image_child_entry",
    );
}

#[test]
fn replaced_image_child_entry() {
    let Some(child) = tp_test_support::unlinked_executable::unlinked_child() else {
        return;
    };
    // The parent runs the binary this child was copied from.
    let parent = format!("/proc/{}/exe", std::os::unix::process::parent_id());
    let original = blake3::hash(&std::fs::read(parent).unwrap()).to_hex();
    let installed_path = child.root.with_file_name("copied-test-binary");
    assert!(!installed_path.exists());
    std::fs::write(&installed_path, b"a newer binary").unwrap();

    BuildIdentity::install_current_exe("1.2.3");
    let identity = BuildIdentity::current();
    assert!(
        identity.digest.value.get().is_none(),
        "nothing read the id yet"
    );
    assert_eq!(
        identity.build_id_until(&QueryDeadline::start()).unwrap(),
        Some(original.as_str())
    );
    assert_eq!(identity.build_id(), original.as_str());
    assert_eq!(identity.version(), "1.2.3");
}

#[test]
fn an_explicit_build_id_is_kept() {
    assert_eq!(BuildIdentity::new("0", "fixture").build_id(), "fixture");
}

#[test]
fn cold_and_concurrent_queries_stop_waiting_for_a_slow_executable_digest() {
    use std::{sync::mpsc, time::Instant};

    let identity = BuildIdentity {
        version: "test",
        digest: Arc::default(),
    };
    let (started, hashing) = mpsc::channel();
    let (release, held) = mpsc::channel();
    let short = || QueryDeadline::after(Duration::from_millis(40));
    let started_at = Instant::now();
    let cold = identity.digest_until(&short(), move || {
        started.send(()).unwrap();
        held.recv_timeout(Duration::from_secs(5)).unwrap();
        "verified-digest".into()
    });
    assert_eq!(cold.unwrap(), None);
    assert!(started_at.elapsed() < Duration::from_secs(2));
    hashing.recv_timeout(Duration::from_secs(2)).unwrap();

    // The initializer now owns the OnceLock. Waiting on get_or_init here would
    // block the second query behind the same hash.
    let started_at = Instant::now();
    assert_eq!(identity.build_id_until(&short()).unwrap(), None);
    assert!(started_at.elapsed() < Duration::from_secs(2));
    release.send(()).unwrap();

    let warm = identity.build_id_until(&QueryDeadline::start()).unwrap();
    assert_eq!(warm, Some("verified-digest"));
    assert_eq!(identity.build_id(), "verified-digest");
}
