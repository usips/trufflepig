//! Admission capacity and load failure visibility during a stalled rerank.
use super::*;
use std::time::Duration;

fn submit(lane: &mut RerankLane, admission: &AdmissionController) -> UnixStream {
    let (stream, peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_millis(25)))
        .unwrap();
    let handshake = protocol::Handshake::for_config(&lane.config);
    lane.admit(
        &handshake,
        admission,
        true,
        rerank_command(u64::MAX),
        stream,
    );
    peer
}

fn error(peer: &mut UnixStream) -> String {
    let deadline = Instant::now() + Duration::from_millis(500);
    match protocol::read_reply_with_deadline(peer, deadline).unwrap() {
        WorkerReply::Error { message } => message,
        other => panic!("expected rejection, got {other:?}"),
    }
}

#[test]
fn blocked_reranker_releases_disconnected_and_expired_waiters_for_other_work() {
    let mut lane = RerankLane::new(InferenceConfig::default()).unwrap();
    let (send, _blocked) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    lane.executor_send = send;
    lane.loaded = true;
    let admission = AdmissionController::new(AdmissionLimits {
        max_admitted: 3,
        ..AdmissionLimits::default()
    });
    let _active = submit(&mut lane, &admission);
    assert!(lane.poll());
    let abandoned = submit(&mut lane, &admission);
    let mut expired = submit(&mut lane, &admission);
    assert!(admission.try_admit(1, 1).is_err());
    drop(abandoned);
    lane.prune_queued(0);
    assert_eq!(lane.pending(), 2);
    let _background = admission.try_admit(1, 1).unwrap();
    lane.prune_queued(now_ms() + 100);
    assert_eq!(lane.pending(), 1);
    assert!(lane.active);
    assert!(error(&mut expired).starts_with("semantic_timeout:"));
    assert!(admission.try_admit(1, 1).is_ok());
}

#[test]
fn rerank_retry_preserves_failure_for_queries_until_success() {
    let mut lane = RerankLane::new(InferenceConfig::default()).unwrap();
    let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    lane.executor_send = send;
    lane.executor_receive = receive;
    let admission = AdmissionController::default();
    let cause = "rerank_unavailable: model missing";
    lane.record_load_failure(cause.into(), Instant::now() - Duration::from_secs(60));
    for _ in 0..2 {
        let mut peer = submit(&mut lane, &admission);
        assert_eq!(error(&mut peer), cause);
        assert_eq!(lane.pending(), 0);
    }
    assert!(matches!(
        commands.try_recv(),
        Ok(RerankExecutorCommand::Load(_))
    ));
    assert!(commands.try_recv().is_err());
    events.send(RerankExecutorEvent::Loaded(Ok(()))).unwrap();
    lane.pump(Instant::now());
    assert!(lane.load_error.is_none());
    let _peer = submit(&mut lane, &admission);
    assert_eq!(lane.pending(), 1);
}
