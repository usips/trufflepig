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
