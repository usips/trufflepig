//! Warm requests: what they load, what they refresh, and what they leave alone.
use super::*;

/// A runtime whose embedding executor is this test, with an idle limit.
struct IdleRuntime {
    runtime: WorkerRuntime,
    commands: Receiver<ExecutorCommand>,
    idle: Duration,
}

fn idle_runtime() -> IdleRuntime {
    let idle = Duration::from_secs(300);
    let config = InferenceConfig {
        model_dir: Some("/models/embedder".into()),
        idle_unload_seconds: Some(idle.as_secs()),
        ..InferenceConfig::default()
    };
    let handshake = Handshake::for_config(&config);
    let mut runtime = WorkerRuntime::new(config, PathBuf::new(), handshake).unwrap();
    let (send, commands) = mpsc::sync_channel(EXECUTOR_CHANNEL_CAPACITY);
    runtime.executor_send = send;
    IdleRuntime {
        runtime,
        commands,
        idle,
    }
}

fn warm_request(runtime: &mut WorkerRuntime) {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let request = WorkerRequest {
        handshake: runtime.handshake.clone(),
        command: WorkerCommand::Warm,
    };
    runtime.handle_request(stream, Ok(request));
}

#[test]
fn a_warm_request_loads_an_unloaded_model_once() {
    let IdleRuntime {
        mut runtime,
        commands,
        ..
    } = idle_runtime();
    warm_request(&mut runtime);
    warm_request(&mut runtime);
    assert_eq!(runtime.embed_state, EmbedLaneState::Loading);
    assert!(matches!(
        commands.try_recv(),
        Ok(ExecutorCommand::Load { .. })
    ));
    assert!(commands.try_recv().is_err());
}

#[test]
fn a_warm_request_restarts_the_idle_timer_and_silence_still_unloads() {
    let IdleRuntime {
        mut runtime,
        commands,
        idle,
    } = idle_runtime();
    runtime.embed_state = EmbedLaneState::Idle;
    let long_ago = Instant::now().checked_sub(idle * 2).unwrap();
    runtime.last_used = Some(long_ago);
    warm_request(&mut runtime);
    runtime.unload_idle();
    assert_eq!(runtime.embed_state, EmbedLaneState::Idle);
    assert!(commands.try_recv().is_err());

    runtime.last_used = Some(long_ago);
    runtime.unload_idle();
    assert!(matches!(commands.try_recv(), Ok(ExecutorCommand::Unload)));
}

#[test]
fn a_warm_request_never_retries_a_failed_load() {
    let IdleRuntime {
        mut runtime,
        commands,
        idle,
    } = idle_runtime();
    let failed = Instant::now().checked_sub(idle).unwrap();
    runtime.record_load_failure("cuda_unavailable: out of memory".into(), failed);
    // The retry cooldown is long over, so a query would load again.
    assert!(runtime.load_retry.is_ready(Instant::now()));
    warm_request(&mut runtime);
    assert!(commands.try_recv().is_err());
    assert_eq!(runtime.status(true).state, WorkerState::Failed);
}

#[test]
fn a_warm_request_from_another_build_is_ignored() {
    let IdleRuntime {
        mut runtime,
        commands,
        ..
    } = idle_runtime();
    let (stream, _peer) = UnixStream::pair().unwrap();
    let mut handshake = runtime.handshake.clone();
    handshake.build = "another build".into();
    let request = WorkerRequest {
        handshake,
        command: WorkerCommand::Warm,
    };
    runtime.handle_request(stream, Ok(request));
    assert!(commands.try_recv().is_err());
}
