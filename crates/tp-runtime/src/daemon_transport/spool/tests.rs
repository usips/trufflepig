use super::spool_leftovers::{ORPHAN_AGE, QUARANTINE_AGE};
use super::*;
use crate::daemon_transport::CLIENT_REPLY_WAIT;
use std::fs::File;

#[test]
fn request_publication_does_not_rename_after_temp_write_expires_deadline() {
    let dir = tp_test_support::scratch_dir();
    let request_path = dir.path().join("request.request");
    let temporary = temporary_path(&request_path);
    let deadline = QueryDeadline::after(Duration::from_millis(250));
    let mut wrote_temporary = false;

    let error = write_request_atomic(&request_path, b"request", &deadline, |temporary, bytes| {
        fs::write(temporary, bytes)?;
        wrote_temporary = true;
        while !deadline.expired() {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    })
    .unwrap_err();

    assert!(wrote_temporary, "test did not reach the temporary write");
    assert!(
        tp_kernel::coded_error::ErrorCode::TimedOut.matches(&error),
        "{}",
        tp_kernel::coded_error::ErrorChain(&error)
    );
    assert!(!request_path.exists(), "expired request was published");
    assert!(
        !temporary.exists(),
        "expired temporary request was retained"
    );
}

#[test]
fn claimed_spool_age_is_subtracted_from_each_tier_budget() {
    let request_bytes = serde_json::to_vec(&DaemonRequest::Arguments {
        context: Box::new(tp_kernel::request_context::RequestContext::new(None, None)),
        args: vec!["status".to_owned()],
    })
    .unwrap();
    let publication_age = Duration::from_secs(22);

    let router_dir = tp_test_support::scratch_dir();
    let mut router_spool = SpoolServer::open(router_dir.path()).unwrap();
    let router_request = router_dir
        .path()
        .join(format!("{}.request", uuid::Uuid::new_v4()));
    fs::write(&router_request, &request_bytes).unwrap();
    File::open(&router_request)
        .unwrap()
        .set_modified(SystemTime::now() - publication_age)
        .unwrap();
    let router_claim = router_spool.claim().pop().unwrap();
    let router_deadline = router_claim.deadline(Duration::from_secs(28));
    assert!(
        router_deadline.remaining() > Duration::from_secs(5),
        "22-second-old publication still fits the 28-second router budget"
    );
    assert!(
        router_deadline.remaining() <= Duration::from_secs(6),
        "the 22-second publication age must be subtracted from the 28-second router budget"
    );

    let root_dir = tp_test_support::scratch_dir();
    let mut root_spool = SpoolServer::open(root_dir.path()).unwrap();
    let root_request = root_dir
        .path()
        .join(format!("{}.request", uuid::Uuid::new_v4()));
    fs::write(&root_request, request_bytes).unwrap();
    File::open(&root_request)
        .unwrap()
        .set_modified(SystemTime::now() - publication_age)
        .unwrap();
    let root_claim = root_spool.claim().pop().unwrap();
    let root_deadline = root_claim.deadline(Duration::from_secs(20));
    assert!(
        root_deadline.time_expired(),
        "22-second-old publication is beyond the 20-second root budget"
    );
    assert!(
        root_claim.is_claimed(),
        "expiry does not discard claim ownership"
    );
}

#[test]
fn router_restart_and_orphan_sweep_preserve_durable_feedback() {
    let dir = tp_test_support::scratch_dir();
    let id = uuid::Uuid::new_v4();
    let durable = ["feedback", "feedback.quarantine"];
    let modified = SystemTime::now() - ORPHAN_AGE - Duration::from_secs(1);
    for extension in durable {
        let path = dir.path().join(format!("{id}.{extension}"));
        fs::write(&path, b"durable report").unwrap();
        File::open(&path).unwrap().set_modified(modified).unwrap();
    }
    let transient = dir.path().join(format!("{id}.reply"));
    fs::write(&transient, b"reply").unwrap();
    File::open(&transient)
        .unwrap()
        .set_modified(SystemTime::now() - CLIENT_REPLY_WAIT - Duration::from_secs(1))
        .unwrap();
    let mut server = SpoolServer::open(dir.path()).unwrap();
    assert!(!transient.exists());
    assert!(server.claim().is_empty());
    for extension in durable {
        assert!(dir.path().join(format!("{id}.{extension}")).exists());
    }
}

#[test]
fn restart_reaps_abandoned_pending_and_expires_quarantine_after_thirty_days() {
    let dir = tp_test_support::scratch_dir();
    let id = uuid::Uuid::new_v4();
    let cases = [
        (
            format!("{id}.feedback"),
            QUARANTINE_AGE + Duration::from_secs(1),
            true,
        ),
        (
            format!("{id}.feedback.pending"),
            ORPHAN_AGE + Duration::from_secs(1),
            false,
        ),
        (
            format!("{id}.feedback.quarantine"),
            ORPHAN_AGE + Duration::from_secs(1),
            true,
        ),
        (
            format!("{id}.feedback.old.quarantine"),
            QUARANTINE_AGE + Duration::from_secs(1),
            false,
        ),
        (
            "unknown.old".to_owned(),
            ORPHAN_AGE + Duration::from_secs(1),
            false,
        ),
        ("unknown.fresh".to_owned(), Duration::ZERO, true),
        (format!("{id}.feedback.fresh.pending"), Duration::ZERO, true),
    ];
    for (name, age, _) in &cases {
        let path = dir.path().join(name);
        fs::write(&path, b"fixture").unwrap();
        File::open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - *age)
            .unwrap();
    }
    let mut server = SpoolServer::open(dir.path()).unwrap();
    assert!(server.claim().is_empty());
    for (name, _, retained) in cases {
        assert_eq!(dir.path().join(&name).exists(), retained, "{name}");
    }
}

#[test]
fn orphan_sweep_removes_only_expired_transport_files() {
    let dir = tp_test_support::scratch_dir();
    let id = uuid::Uuid::new_v4();
    let old = dir.path().join(format!("{id}.reply.tmp"));
    let fresh = dir.path().join(format!("{id}.reply"));
    fs::write(&old, b"old reply").unwrap();
    fs::write(&fresh, b"fresh reply").unwrap();
    File::open(&old)
        .unwrap()
        .set_modified(SystemTime::now() - ORPHAN_AGE - Duration::from_secs(1))
        .unwrap();
    remove_orphan(&old);
    remove_orphan(&fresh);
    assert!(!old.exists());
    assert!(fresh.exists());
}

#[test]
fn a_stopped_server_removes_only_its_own_heartbeat() {
    let dir = tp_test_support::scratch_dir();
    let heartbeat = dir.path().join(HEARTBEAT);
    drop(SpoolServer::open(dir.path()).unwrap());
    assert!(!heartbeat.exists(), "a clean stop leaves no heartbeat");
    let stopped = SpoolServer::open(dir.path()).unwrap();
    let _successor = SpoolServer::open(dir.path()).unwrap();
    drop(stopped);
    assert!(heartbeat.exists(), "the successor still serves");
}
