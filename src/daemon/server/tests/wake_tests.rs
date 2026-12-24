//! Idle daemons block, so each kind of arriving work must end the wait.
use super::*;
use tp_runtime::daemon_transport::spool;

#[test]
fn spooled_requests_wake_an_idle_router() {
    let scratch = scratch();
    let root = scratch.path().join("repo");
    let cache = scratch.path().join("cache");
    let spool_dir = scratch.path().join("spool");
    std::fs::create_dir(&root).unwrap();
    let (serve_cache, serve_spool) = (cache.clone(), spool_dir.clone());
    let thread = std::thread::spawn(move || {
        let profile = ServeProfile {
            name: "test",
            watching: false,
            pool: PoolSize {
                workers: 1,
                queue: 4,
            },
            tier: AdmissionTier::Router,
            spool: Some(&serve_spool),
            idle_timeout: None,
        };
        let handler = TestDaemon {
            reply: echo(),
            reconcile: quiet(),
        };
        serve(&root, &serve_cache, &profile, handler)
    });
    let started = Instant::now();
    while !cache.join(SOCKET_NAME).exists() {
        assert!(started.elapsed() < Duration::from_secs(5), "never bound");
        std::thread::sleep(Duration::from_millis(2));
    }

    // Each request follows an answered one, so without a wake it would wait out
    // most of the router's one-second idle interval.
    let started = Instant::now();
    for index in 0..8 {
        let reply = spool::request(
            &spool_dir,
            &[format!("status{index}")],
            &RequestContext::new(None, None),
            QueryDeadline::after(Duration::from_secs(10)),
        )
        .unwrap();
        assert_eq!(reply.as_deref(), Some(format!("status{index}").as_str()));
    }
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(4), "elapsed: {elapsed:?}");

    stop(&cache).unwrap();
    thread.join().unwrap().unwrap();
}

#[test]
fn a_connection_after_a_quiet_period_is_answered_at_once() {
    let served = Served::start(
        false,
        PoolSize {
            workers: 1,
            queue: 4,
        },
        TestDaemon {
            reply: echo(),
            reconcile: quiet(),
        },
    );
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    assert_eq!(served.ask(&["status"]).unwrap().as_deref(), Some("status"));
    assert!(started.elapsed() < Duration::from_secs(5));
    let stopping = Instant::now();
    served.stop().unwrap();
    assert!(stopping.elapsed() < Duration::from_secs(5));
}

/// Runs a watched daemon whose passes take [`PASS`] and reports each pass's start.
fn paced_daemon() -> (Served, mpsc::Receiver<Instant>) {
    let (started, passes) = mpsc::channel();
    let started = Mutex::new(started);
    let served = Served::start(
        true,
        PoolSize {
            workers: 1,
            queue: 4,
        },
        TestDaemon {
            reply: echo(),
            reconcile: Box::new(move || {
                let _ = started.lock().unwrap().send(Instant::now());
                std::thread::sleep(PASS);
                Ok(())
            }),
        },
    );
    (served, passes)
}

const PASS: Duration = Duration::from_millis(400);
/// The gap a pass of [`PASS`] leaves before a watch event may start the next one.
const GAP: Duration = Duration::from_millis(1_200);
const SOON: Duration = Duration::from_secs(20);

#[test]
fn an_edit_wakes_a_quiet_daemon_and_the_end_of_the_gap_starts_the_next_pass() {
    let (served, passes) = paced_daemon();
    let initial = passes.recv_timeout(SOON).unwrap();
    std::thread::sleep(PASS + Duration::from_millis(300));

    let edited = Instant::now();
    std::fs::write(served.root.join("a.rs"), "fn a() {}\n").unwrap();
    let first = passes.recv_timeout(SOON).unwrap();
    assert!(first > initial);
    assert!(
        first - edited < Duration::from_secs(1),
        "{:?}",
        first - edited
    );

    std::thread::sleep(PASS + Duration::from_millis(50));
    std::fs::write(served.root.join("a.rs"), "fn b() {}\n").unwrap();
    let second = passes.recv_timeout(SOON).unwrap();
    let between = second - first;
    assert!(between >= PASS + GAP, "ran inside the gap: {between:?}");
    assert!(
        between < PASS + GAP + Duration::from_secs(1),
        "slept past the gap: {between:?}"
    );
    served.stop().unwrap();
}

#[test]
fn requests_and_a_stop_do_not_wait_for_the_gap() {
    let (served, passes) = paced_daemon();
    passes.recv_timeout(SOON).unwrap();
    std::thread::sleep(PASS + Duration::from_millis(100));
    std::fs::write(served.root.join("a.rs"), "fn a() {}\n").unwrap();
    passes.recv_timeout(SOON).unwrap();
    std::thread::sleep(PASS + Duration::from_millis(50));
    // This change now waits out the gap.
    std::fs::write(served.root.join("a.rs"), "fn b() {}\n").unwrap();
    std::thread::sleep(Duration::from_millis(100));

    let asked = Instant::now();
    assert_eq!(served.ask(&["status"]).unwrap().as_deref(), Some("status"));
    served.stop().unwrap();
    assert!(asked.elapsed() < GAP / 2, "{:?}", asked.elapsed());
    assert!(passes.try_recv().is_err(), "the paced pass never started");
}
