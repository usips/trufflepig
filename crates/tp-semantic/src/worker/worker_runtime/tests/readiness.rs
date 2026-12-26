//! Exercise listener, channel, disconnect and deadline wakeups without loading models.
use super::*;
use crate::worker::lease::SOCKET_NAME;
use std::{iter, path::Path};

const LONG: Duration = Duration::from_secs(3);

fn with_socket(test: impl FnOnce(WorkerSocket, &Path)) {
    let cache = tp_test_support::scratch_dir();
    let socket = WorkerSocket::bind_with_device(cache.path(), cache.path()).unwrap();
    test(socket, cache.path());
}

fn wait(wake: &WorkerWake, socket: &WorkerSocket) {
    let started = Instant::now();
    wake.wait(socket, iter::empty(), Some(LONG)).unwrap();
    assert!(started.elapsed() < LONG / 2, "no channel wake");
}

#[test]
fn an_unfinished_frame_does_not_hold_up_other_clients() {
    with_socket(|socket, cache| {
        let config = InferenceConfig::default();
        let handshake = Handshake::for_config(&config);
        let mut runtime = WorkerRuntime::new(config.clone(), cache.into(), handshake).unwrap();
        let worker = thread::spawn(move || runtime.run(&socket));
        let path = cache.join(SOCKET_NAME);
        let mut stalled = UnixStream::connect(&path).unwrap();
        stalled.write_all(&[0]).unwrap();
        let control = |command| {
            let mut peer = UnixStream::connect(&path).unwrap();
            peer.set_read_timeout(Some(FRAME_READ_TIMEOUT)).unwrap();
            let deadline = Instant::now() + LONG;
            let request = WorkerRequest::new(&config, command);
            protocol::write_request_with_deadline(&mut peer, &request, deadline).unwrap();
            let reply = protocol::read_reply_with_deadline(&mut peer, deadline).unwrap();
            assert!(matches!(reply, WorkerReply::Status(_)));
        };
        control(WorkerCommand::Status);
        // A serial parser would already have closed the stalled request.
        stalled.write_all(&[0]).unwrap();
        drop(stalled);
        control(WorkerCommand::Stop);
        worker.join().unwrap().unwrap();
    });
}

#[test]
fn executor_events_and_both_disconnects_wake_an_idle_worker() {
    with_socket(|socket, cache| {
        let config = InferenceConfig::default();
        let handshake = Handshake::for_config(&config);
        let mut runtime = WorkerRuntime::new(config, cache.into(), handshake).unwrap();
        runtime.executor_send.send(ExecutorCommand::Unload).unwrap();
        wait(&runtime.wake, &socket);
        assert!(matches!(
            runtime.executor_receive.try_recv(),
            Ok(ExecutorEvent::Unloaded)
        ));

        runtime
            .executor_send
            .send(ExecutorCommand::Shutdown)
            .unwrap();
        wait(&runtime.wake, &socket);
        runtime.poll_executor();
        assert!(runtime.executor_lost.is_some());
        runtime.rerank_lane.shutdown();
        wait(&runtime.wake, &socket);
        runtime.rerank_lane.pump(Instant::now());
        assert!(runtime.rerank_lane.executor_lost().is_some());
    });
}

#[test]
fn a_queued_peer_wakes_on_expiry_or_disconnect_without_executor_progress() {
    with_socket(|socket, _| {
        let wake = WorkerWake::open().unwrap();
        let (mut item, peer) = queued_query(&InferenceConfig::default());
        item.dispatch_deadline_ms = now_ms() + 30;
        let started = Instant::now();
        wake.wait(&socket, iter::once(&item), Some(LONG)).unwrap();
        assert!(now_ms() >= item.dispatch_deadline_ms);
        assert!(started.elapsed() < LONG / 2);

        item.dispatch_deadline_ms = u64::MAX;
        drop(peer);
        let started = Instant::now();
        wake.wait(&socket, iter::once(&item), Some(LONG)).unwrap();
        assert!(started.elapsed() < LONG / 2);
        assert!(!item.still_waiting(now_ms()));
    });
}

#[test]
fn an_unread_reply_cannot_block_the_worker_on_a_full_socket() {
    let (mut writer, _peer) = UnixStream::pair().unwrap();
    writer.set_nonblocking(true).unwrap();
    while writer.write(&[0; 4096]).is_ok() {}
    writer.set_nonblocking(false).unwrap();
    writer.set_write_timeout(Some(LONG)).unwrap();
    let started = Instant::now();
    assert!(write_reply(&mut writer, &WorkerReply::Executing).is_err());
    assert!(started.elapsed() < LONG / 2);
}

#[test]
#[expect(
    unsafe_code,
    reason = "force partial writes by shrinking this test socket's send buffer"
)]
fn a_maximum_batch_crosses_a_small_socket_buffer() {
    use std::os::fd::AsRawFd;
    let (mut writer, mut peer) = UnixStream::pair().unwrap();
    let bytes: libc::c_int = 4096;
    // SAFETY: the fd is live and bytes is a readable integer of the supplied size.
    let result = unsafe {
        libc::setsockopt(
            writer.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&bytes as *const libc::c_int).cast(),
            size_of_val(&bytes) as libc::socklen_t,
        )
    };
    assert_eq!(result, 0);
    let (ready, reading) = mpsc::sync_channel(0);
    let reader = thread::spawn(move || {
        peer.set_read_timeout(Some(FRAME_READ_TIMEOUT)).unwrap();
        ready.send(()).unwrap();
        protocol::read_reply_with_deadline(&mut peer, Instant::now() + LONG).unwrap()
    });
    reading.recv().unwrap();
    let values = vec![vec![0.1234567; crate::DIMENSIONS]; protocol::MAX_INPUTS];
    write_reply(
        &mut writer,
        &WorkerReply::Embeddings {
            values: values.clone(),
        },
    )
    .unwrap();
    let WorkerReply::Embeddings { values: actual } = reader.join().unwrap() else {
        panic!("expected embeddings");
    };
    assert_eq!(actual, values);
}
