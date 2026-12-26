use super::*;
use std::os::unix::net::UnixStream;

mod query_dispatch;
mod readiness;
mod warming;

fn queued_query(config: &InferenceConfig) -> (QueuedConnection, UnixStream) {
    let (stream, peer) = UnixStream::pair().unwrap();
    let request = WorkerRequest::new(
        config,
        WorkerCommand::Embed {
            class: RequestClass::Query,
            root_id: "test-root".into(),
            texts: vec!["query".into()],
            deadline_ms: now_ms() + 10_000,
        },
    );
    let ticket = AdmissionController::default().try_admit(1, 5).unwrap();
    (QueuedConnection::new(request, stream, ticket), peer)
}

fn loaded_runtime(config: InferenceConfig) -> (WorkerRuntime, Receiver<ExecutorCommand>) {
    let handshake = Handshake::for_config(&config);
    let mut runtime = WorkerRuntime::new(config, PathBuf::new(), handshake).unwrap();
    let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    runtime.executor_receive = receive;
    runtime.executor_send = send;
    runtime.embed_state = EmbedLaneState::Loading;
    events.send(ExecutorEvent::Loaded(Ok(()))).unwrap();
    runtime.poll_executor();
    (runtime, commands)
}

#[test]
fn loaded_model_stays_resident_without_idle_unload() {
    let (mut runtime, commands) = loaded_runtime(InferenceConfig::default());
    runtime.last_used = Some(Instant::now() - Duration::from_secs(24 * 60 * 60));
    runtime.unload_idle();
    assert_eq!(runtime.embed_state, EmbedLaneState::Idle);
    assert!(commands.try_recv().is_err());
}

#[test]
fn loaded_model_unloads_without_a_completed_query() {
    let (mut runtime, commands) = loaded_runtime(InferenceConfig {
        idle_unload_seconds: Some(600),
        ..InferenceConfig::default()
    });
    assert!(runtime.last_used.is_some());
    runtime.last_used = Some(Instant::now() - Duration::from_secs(600));
    runtime.unload_idle();
    assert_eq!(runtime.embed_state, EmbedLaneState::Unloaded);
    assert!(matches!(commands.try_recv(), Ok(ExecutorCommand::Unload)));
    assert!(!runtime.should_idle_exit(Instant::now()));
    runtime.last_activity = Instant::now() - Duration::from_secs(1200);
    assert!(runtime.should_idle_exit(Instant::now()));
}

#[test]
fn startup_loads_a_configured_embedder_once_without_a_request() {
    let unconfigured = InferenceConfig::default();
    let handshake = Handshake::for_config(&unconfigured);
    let mut runtime = WorkerRuntime::new(unconfigured, PathBuf::new(), handshake).unwrap();
    let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    runtime.executor_send = send;
    runtime.start_eager_load(Instant::now());
    assert_eq!(runtime.embed_state, EmbedLaneState::Unloaded);
    assert!(commands.try_recv().is_err());

    let config = InferenceConfig {
        model_dir: Some("/models/embedder".into()),
        ..InferenceConfig::default()
    };
    let handshake = Handshake::for_config(&config);
    let mut runtime = WorkerRuntime::new(config, PathBuf::new(), handshake).unwrap();
    let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    runtime.executor_send = send;
    runtime.start_eager_load(Instant::now());
    runtime.start_eager_load(Instant::now());
    assert_eq!(runtime.embed_state, EmbedLaneState::Loading);
    assert!(matches!(
        commands.try_recv(),
        Ok(ExecutorCommand::Load { .. })
    ));
    assert!(commands.try_recv().is_err());
    assert_eq!(runtime.status(true).state, WorkerState::Loading);
}

#[test]
fn failed_gpu_load_retries_after_cooldown_without_a_retry_storm() {
    let config = InferenceConfig::default();
    let handshake = Handshake::for_config(&config);
    let mut runtime = WorkerRuntime::new(config.clone(), PathBuf::new(), handshake).unwrap();
    let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    runtime.executor_receive = receive;
    runtime.executor_send = send;
    runtime.embed_state = EmbedLaneState::Loading;

    events
        .send(ExecutorEvent::Loaded(
            Err("cuda_unavailable: no GPU".into()),
        ))
        .unwrap();
    runtime.poll_executor();
    let status = runtime.status(true);
    assert_eq!(status.error.as_deref(), Some("cuda_unavailable: no GPU"));
    assert!(!status.loaded);
    let retry_at = runtime.load_retry.retry_at().unwrap();

    let (item, _peer) = queued_query(&config);
    runtime.process_at(item, retry_at - Duration::from_nanos(1));
    assert!(commands.try_recv().is_err());

    let (item, _peer) = queued_query(&config);
    runtime.process_at(item, retry_at);
    assert_eq!(runtime.embed_state, EmbedLaneState::Loading);
    assert!(matches!(
        commands.try_recv(),
        Ok(ExecutorCommand::Load { .. })
    ));
    assert!(commands.try_recv().is_err());

    let (item, _peer) = queued_query(&config);
    runtime.process_at(item, retry_at);
    assert!(commands.try_recv().is_err());

    events.send(ExecutorEvent::Loaded(Ok(()))).unwrap();
    runtime.poll_executor();
    let status = runtime.status(true);
    assert!(status.loaded);
    assert!(status.error.is_none());
}

#[test]
fn requests_after_a_failed_load_get_its_cause_without_filling_the_queue() {
    let config = InferenceConfig::default();
    let handshake = Handshake::for_config(&config);
    let mut runtime = WorkerRuntime::new(config.clone(), PathBuf::new(), handshake).unwrap();
    // Repeated failures reach the longest cooldown, so a slow machine cannot outlast it.
    for _ in 0..8 {
        runtime.record_load_failure("semantic_unavailable: no library".into(), Instant::now());
    }
    assert_eq!(runtime.status(true).state, WorkerState::Failed);
    for _ in 0..admission::MAX_ADMITTED + 1 {
        let (item, mut peer) = queued_query(&config);
        runtime.handle_request(item.stream, Ok(item.request));
        let reply =
            protocol::read_reply_with_deadline(&mut peer, Instant::now() + FRAME_READ_DEADLINE)
                .unwrap();
        assert!(matches!(
            reply,
            WorkerReply::Error { message } if message == "semantic_unavailable: no library"
        ));
    }
    assert_eq!(runtime.status(true).pending, 0);
}

#[test]
fn a_dead_executor_ends_the_loading_state() {
    let config = InferenceConfig::default();
    let handshake = Handshake::for_config(&config);
    let mut runtime = WorkerRuntime::new(config, PathBuf::new(), handshake).unwrap();
    let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    runtime.executor_receive = receive;
    runtime.embed_state = EmbedLaneState::Loading;
    drop(events);
    runtime.poll_executor();
    let status = runtime.status(true);
    assert_eq!(status.state, WorkerState::Failed);
    assert_eq!(
        status.error.as_deref(),
        Some("semantic_worker: inference executor exited")
    );
    // It reports the loss for a while, then gives way to a new process.
    let lost = runtime.executor_lost.unwrap();
    runtime.poll_executor();
    assert_eq!(runtime.executor_lost, Some(lost));
    assert!(!runtime.should_replace_process(lost));
    assert!(runtime.should_replace_process(lost + REPLACE_PROCESS_DELAY));
}

#[test]
fn a_failed_load_answers_every_waiting_batch_and_frees_its_root() {
    let config = InferenceConfig::default();
    let handshake = Handshake::for_config(&config);
    let mut runtime = WorkerRuntime::new(config.clone(), PathBuf::new(), handshake).unwrap();
    runtime.embed_state = EmbedLaneState::Loading;
    let mut peers = Vec::new();
    for root in 0..admission::MAX_ADMITTED {
        let (stream, peer) = UnixStream::pair().unwrap();
        let command = WorkerCommand::Embed {
            class: RequestClass::Background,
            root_id: format!("root-{root}"),
            texts: vec!["text".into()],
            deadline_ms: now_ms() + 60_000,
        };
        runtime.handle_request(stream, Ok(WorkerRequest::new(&config, command)));
        peers.push(peer);
    }
    assert_eq!(runtime.status(true).pending, admission::MAX_ADMITTED);
    runtime.record_load_failure("semantic_unavailable: no library".into(), Instant::now());
    for mut peer in peers {
        let deadline = Instant::now() + FRAME_READ_DEADLINE;
        let reply = protocol::read_reply_with_deadline(&mut peer, deadline).unwrap();
        assert!(matches!(
            reply,
            WorkerReply::Error { message } if message == "semantic_unavailable: no library"
        ));
    }
    assert_eq!(runtime.status(true).pending, 0);
    assert!(runtime.background_roots.is_empty());
    assert_eq!(runtime.admission.counts(), (0, 0, 0));
}

#[test]
fn embed_lane_state_tracks_execution_and_ignores_stale_unload_while_loading() {
    let config = InferenceConfig::default();
    let (mut runtime, commands) = loaded_runtime(config.clone());
    let (events, receive) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    runtime.executor_receive = receive;

    let (item, _peer) = queued_query(&config);
    runtime.process_at(item, Instant::now());
    assert_eq!(runtime.embed_state, EmbedLaneState::Executing);
    assert_eq!(runtime.status(true).pending, 1);
    assert!(!runtime.embed_state.can_dispatch());

    let Ok(ExecutorCommand::Execute(running)) = commands.try_recv() else {
        panic!("expected Execute command");
    };
    let mut raw = vec![0.0_f32; crate::DIMENSIONS];
    raw[0] = 1.0;
    let embedding = Embedding::from_values(&raw).unwrap();
    events
        .send(ExecutorEvent::Completed(Box::new(CompletedEmbed {
            request: running.request,
            stream: running.stream,
            inflight: running.inflight,
            result: Ok(vec![embedding]),
        })))
        .unwrap();
    runtime.poll_executor();
    assert_eq!(runtime.embed_state, EmbedLaneState::Idle);
    assert_eq!(runtime.status(true).pending, 0);

    runtime.embed_state = EmbedLaneState::Loading;
    events.send(ExecutorEvent::Unloaded).unwrap();
    runtime.poll_executor();
    assert_eq!(runtime.embed_state, EmbedLaneState::Loading);
}

#[test]
fn full_executor_channel_sheds_embed_and_counts_drop() {
    let config = InferenceConfig::default();
    let (mut runtime, _commands) = loaded_runtime(config.clone());
    let (send, _blocked) = mpsc::sync_channel(0);
    runtime.executor_send = send;

    let (item, mut peer) = queued_query(&config);
    runtime.process_at(item, Instant::now());

    assert_eq!(runtime.embed_state, EmbedLaneState::Idle);
    assert_eq!(runtime.dropped_commands, 1);
    let deadline = Instant::now() + Duration::from_millis(500);
    match protocol::read_reply_with_deadline(&mut peer, deadline).unwrap() {
        WorkerReply::Error { message } => {
            use tp_kernel::coded_error::{ErrorCode, relayed_error};
            assert!(ErrorCode::SemanticBusy.matches(&relayed_error(message)));
        }
        other => panic!("expected Error reply, got {other:?}"),
    }
}
