use super::*;
use tp_board_domain::board_protocol::ReadScope;

#[test]
fn unchanged_waiting_inbox_uses_sequence_gate_and_returns_empty_under_writer_lock() {
    let directory = tp_test_support::scratch("board-transport-");
    let config = BoardConfig::for_database(directory.path().join("board.sqlite3"));
    drop(LocalBoard::open(&config).unwrap());
    let host = BoardHost::with_config(config.clone());
    let mut external = rusqlite::Connection::open(&config.db_path).unwrap();
    let _writer = external
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let request = BoardRequest::new(
        config.actor(None, Some("waiting-reader")).unwrap(),
        BoardOp::Inbox {
            scope: ReadScope::All,
            after: Some(EventSeq::new(0)),
            limit: 20,
        },
    );
    let reply = host
        .wait_inbox(&request, &QueryDeadline::after(Duration::from_millis(2200)))
        .unwrap();
    let BoardResult::Inbox(inbox) = reply.result else {
        panic!("expected inbox");
    };
    assert!(inbox.events.is_empty());
    assert_eq!(inbox.wait, InboxWait::Timeout);
    assert_eq!(host.inner.inbox_queries.load(Ordering::Relaxed), 1);
    assert!(host.inner.backend.lock().unwrap().is_none());
    assert!(waiter_transient(&crate::BoardTransportError::from(coded!(
        TimedOut,
        "no deadline remains"
    ))));
    assert!(waiter_transient(&crate::BoardTransportError::from(
        BoardError::new(
            tp_board_domain::board_protocol::BoardErrorCode::DatabaseLocked,
            "writer held"
        )
    )));
    assert!(!waiter_transient(&crate::BoardTransportError::from(
        coded!(InvalidBody, "text mentions timed_out")
    )));
    for scope in [
        ReadScope::Repo(RepoKey::parse(&"a".repeat(40)).unwrap()),
        ReadScope::Keys(BTreeSet::new()),
        ReadScope::Unscoped,
    ] {
        let request = BoardRequest::new(
            config.actor(None, Some("waiting-advancer")).unwrap(),
            BoardOp::Inbox {
                scope: scope.clone(),
                after: None,
                limit: 20,
            },
        );
        let reply = host
            .wait_inbox(&request, &QueryDeadline::after(Duration::from_millis(50)))
            .unwrap();
        let BoardResult::Inbox(inbox) = reply.result else {
            panic!("expected empty inbox");
        };
        assert_eq!(inbox.wait, InboxWait::Timeout);
        assert_eq!(inbox.scope, scope);
        assert!(inbox.events.is_empty());
        assert!(!inbox.advancing);
        assert_eq!(inbox.cursor, EventSeq::new(0));
    }
}

#[test]
fn board_waiter_capacity_releases_permits_on_drop() {
    let waiters = AtomicUsize::new(0);
    let mut admitted: Vec<_> = (0..BOARD_INBOX_WAITER_LIMIT)
        .map(|_| BoardInboxWaiterPermit::acquire(&waiters).unwrap())
        .collect();
    assert!(BoardInboxWaiterPermit::acquire(&waiters).is_none());
    admitted.pop();
    assert!(BoardInboxWaiterPermit::acquire(&waiters).is_some());
    drop(admitted);
    assert_eq!(waiters.load(Ordering::Acquire), 0);
}
