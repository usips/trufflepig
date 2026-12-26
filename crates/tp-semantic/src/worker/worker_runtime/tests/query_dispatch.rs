//! Query admission and executor replies over real worker sockets.
use super::*;

fn submit(runtime: &mut WorkerRuntime, class: RequestClass, deadline_ms: u64) -> UnixStream {
    let (stream, peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(FRAME_READ_TIMEOUT)).unwrap();
    let command = WorkerCommand::Embed {
        class,
        root_id: "test-root".into(),
        texts: vec!["query".into()],
        deadline_ms,
    };
    let request = WorkerRequest::new(&runtime.config, command);
    runtime.handle_request(stream, Ok(request));
    peer
}

fn reply(peer: &mut UnixStream) -> WorkerReply {
    protocol::read_reply_with_deadline(peer, Instant::now() + FRAME_READ_DEADLINE).unwrap()
}

#[test]
fn cold_queries_start_one_load_and_leave_room_for_background_work() {
    let (mut runtime, commands) = loaded_runtime(InferenceConfig::default());
    runtime.embed_state = EmbedLaneState::Unloaded;
    for _ in 0..2 {
        let mut peer = submit(&mut runtime, RequestClass::Query, u64::MAX);
        assert!(matches!(
            reply(&mut peer),
            WorkerReply::Error { message } if message.starts_with("semantic_loading:")
        ));
        assert_eq!(runtime.status(true).pending, 0);
        assert_eq!(runtime.admission.counts(), (0, 0, 0));
    }
    assert!(matches!(
        commands.try_recv(),
        Ok(ExecutorCommand::Load { .. })
    ));
    assert!(commands.try_recv().is_err());
    let _peer = submit(&mut runtime, RequestClass::Background, u64::MAX);
    assert_eq!(runtime.status(true).pending, 1);
    assert_eq!(runtime.admission.counts(), (1, 0, 5));
    assert!(runtime.background_roots.contains("test-root"));
}

#[test]
fn blocked_embedder_prunes_abandoned_queries_and_releases_background_roots() {
    let (mut runtime, _blocked) = loaded_runtime(InferenceConfig::default());
    runtime.admission = AdmissionController::new(admission::AdmissionLimits {
        max_admitted: 3,
        ..admission::AdmissionLimits::default()
    });
    let _active = submit(&mut runtime, RequestClass::Query, u64::MAX);
    let active = runtime.scheduler.pop().unwrap();
    runtime.process(active);
    let abandoned = submit(&mut runtime, RequestClass::Query, u64::MAX);
    let mut expired = submit(&mut runtime, RequestClass::Query, u64::MAX);
    assert_eq!(runtime.admission.counts(), (2, 1, 15));
    drop(abandoned);
    runtime.prune_queued(0);
    assert_eq!(runtime.admission.counts(), (1, 1, 10));
    let background = submit(&mut runtime, RequestClass::Background, u64::MAX);
    runtime.prune_queued(now_ms() + 100);
    assert!(matches!(
        reply(&mut expired),
        WorkerReply::Error { message } if message.starts_with("semantic_timeout:")
    ));
    assert_eq!(runtime.admission.counts(), (1, 1, 10));
    assert!(runtime.background_roots.contains("test-root"));
    drop(background);
    runtime.prune_queued(now_ms() + 100);
    assert!(runtime.background_roots.is_empty());
    assert_eq!(runtime.admission.counts(), (0, 1, 5));
    assert!(runtime.embed_state.is_executing());
}

#[test]
fn embedder_retry_preserves_failure_for_queries_until_success() {
    let (mut runtime, commands) = loaded_runtime(InferenceConfig::default());
    let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    runtime.executor_receive = receive;
    let cause = "semantic_unavailable: model missing";
    runtime.record_load_failure(cause.into(), Instant::now() - Duration::from_secs(60));
    for _ in 0..2 {
        let mut peer = submit(&mut runtime, RequestClass::Query, u64::MAX);
        assert!(matches!(reply(&mut peer), WorkerReply::Error { message } if message == cause));
        assert_eq!(runtime.status(true).state, WorkerState::Failed);
        assert_eq!(runtime.admission.counts(), (0, 0, 0));
    }
    assert!(matches!(
        commands.try_recv(),
        Ok(ExecutorCommand::Load { .. })
    ));
    assert!(commands.try_recv().is_err());
    events.send(ExecutorEvent::Loaded(Ok(()))).unwrap();
    runtime.poll_executor();
    assert!(runtime.status(true).error.is_none());
    let _peer = submit(&mut runtime, RequestClass::Query, u64::MAX);
    assert_eq!(runtime.status(true).pending, 1);
}

#[test]
fn expired_embedding_query_does_not_trigger_an_idle_reload() {
    let (mut runtime, commands) = loaded_runtime(InferenceConfig::default());
    runtime.embed_state = EmbedLaneState::Unloaded;
    let mut peer = submit(&mut runtime, RequestClass::Query, 1);
    assert!(matches!(
        reply(&mut peer),
        WorkerReply::Error { message } if message.starts_with("semantic_timeout:")
    ));
    assert!(commands.try_recv().is_err());
    assert_eq!(runtime.admission.counts(), (0, 0, 0));
}

/// Drive the real executor synchronously without a model. A dispatched request
/// reaches the engine-unavailable error, a cancelled query never does.
fn run_executor(runtime: &mut WorkerRuntime, commands: Receiver<ExecutorCommand>) {
    let item = runtime.scheduler.pop().unwrap();
    runtime.process(item);
    runtime
        .executor_send
        .try_send(ExecutorCommand::Shutdown)
        .unwrap();
    let (events, receive) = runtime.wake.channel(EXECUTOR_CHANNEL_CAPACITY);
    runtime.executor_receive = receive;
    inference_loop(commands, &events);
    runtime.poll_executor();
    assert_eq!(runtime.embed_state, EmbedLaneState::Idle);
    assert_eq!(runtime.admission.counts(), (0, 0, 0));
    assert!(runtime.background_roots.is_empty());
}

#[test]
fn only_interactive_embeddings_get_an_execution_marker_before_the_result() {
    for class in [RequestClass::Query, RequestClass::Background] {
        let (mut runtime, commands) = loaded_runtime(InferenceConfig::default());
        let mut peer = submit(&mut runtime, class, u64::MAX);
        run_executor(&mut runtime, commands);
        if class == RequestClass::Query {
            assert!(matches!(reply(&mut peer), WorkerReply::Executing));
        }
        assert!(matches!(
            reply(&mut peer),
            WorkerReply::Error { message } if message.contains("engine unavailable")
        ));
    }
}

#[test]
fn a_disconnected_query_releases_the_executor_without_using_the_model() {
    let (mut runtime, commands) = loaded_runtime(InferenceConfig::default());
    let peer = submit(&mut runtime, RequestClass::Query, u64::MAX);
    drop(peer);
    runtime.last_used = None;
    run_executor(&mut runtime, commands);
    assert!(runtime.last_used.is_none());
}
