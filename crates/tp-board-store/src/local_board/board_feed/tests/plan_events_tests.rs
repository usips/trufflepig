//! The indexed plan feed against the full event scan it replaced.
use super::*;
use std::collections::BTreeSet;

/// The defining query: every event in the window, tested row by row.
fn scan_events(
    conn: &Connection,
    after: EventSeq,
    through: EventSeq,
    plan: Option<PlanId>,
    scope: &ReadScope,
    limit: usize,
) -> Vec<EventRecord> {
    let scope_sql = ScopeSql::new(scope).unwrap();
    let mut statement = conn
        .prepare(&format!(
            concat!(
                "{EVENT_SELECT} WHERE e.seq>?1 AND e.seq<=?2 ",
                "AND (?3 IS NULL OR e.plan_id=?3 OR EXISTS(SELECT 1 FROM entries evidence ",
                "WHERE evidence.seq=e.seq AND evidence.plan_id=?3)) ",
                "AND (?3 IS NULL OR {requested_plan}) AND {membership} ORDER BY e.seq LIMIT ?4"
            ),
            EVENT_SELECT = EVENT_SELECT,
            membership = ScopeSql::event_predicate(5, 6),
            requested_plan = ScopeSql::plan_predicate("?3", 5, 6),
        ))
        .unwrap();
    let mut rows = statement
        .query(params![
            sql_number(after.get()),
            sql_number(through.get()),
            plan.map(|id| sql_number(id.get())),
            limit as i64,
            scope_sql.kind,
            scope_sql.keys_json
        ])
        .unwrap();
    let mut events = Vec::new();
    while let Some(row) = rows.next().unwrap() {
        events.push(event_row(row).unwrap());
    }
    events
}

/// Every scope shape over the stored repositories, plus an unknown one.
fn scopes(conn: &Connection) -> Vec<ReadScope> {
    let mut statement = conn.prepare("SELECT repo_key FROM repos").unwrap();
    let keys: Vec<RepoKey> = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|key| key.unwrap().parse().unwrap())
        .collect();
    let unknown =
        RepoKey::from_roots([tp_kernel::identity::GitOid::parse(&"9".repeat(40)).unwrap()])
            .unwrap();
    let mut scopes = vec![
        ReadScope::All,
        ReadScope::Unscoped,
        ReadScope::Repo(unknown),
    ];
    scopes.push(ReadScope::Keys(keys.iter().cloned().collect()));
    scopes.push(ReadScope::Keys(keys.iter().take(2).cloned().collect()));
    for key in keys {
        scopes.push(ReadScope::Keys(BTreeSet::from([key.clone()])));
        scopes.push(ReadScope::Repo(key));
    }
    scopes
}

#[derive(Debug, Default)]
struct ComparedReads {
    reads: u64,
    returned: u64,
}

/// Compares both readers for all plans, scopes, and windows.
fn assert_feed_equals_scan(conn: &Connection, limits: &[usize]) -> ComparedReads {
    let latest = max_seq(conn).unwrap().get();
    let mut plans: Vec<Option<PlanId>> = vec![None];
    let mut statement = conn.prepare("SELECT id FROM plans").unwrap();
    plans.extend(
        statement
            .query_map([], |row| row_number(row, 0))
            .unwrap()
            .map(|id| Some(PlanId::new(id.unwrap()).unwrap())),
    );
    let windows = [
        [0, latest],
        [latest / 2, latest],
        [latest / 3, latest / 2],
        [latest.saturating_sub(200), latest],
        [latest, latest],
    ];
    let mut compared = ComparedReads::default();
    for scope in scopes(conn) {
        for plan in &plans {
            for [after, through] in windows.map(|window| window.map(EventSeq::new)) {
                for &limit in limits {
                    let events = read_events(conn, after, through, *plan, &scope, limit).unwrap();
                    let expected = scan_events(conn, after, through, *plan, &scope, limit);
                    assert_eq!(
                        events, expected,
                        "{plan:?} {scope:?} {after}..{through} limit {limit}"
                    );
                    compared.reads += 1;
                    compared.returned += events.len() as u64;
                }
            }
        }
    }
    compared
}

#[test]
fn plan_feed_equals_the_full_scan_across_scopes_and_cursors() {
    let (_directory, board) = database();
    let conn = &board.conn;
    conn.execute_batch(
        "INSERT INTO actors VALUES(1,'josh','laptop','codex','s1');
         INSERT INTO plans(id,title,owner_user,head_revision,created_at)
 VALUES(1,'Linked','josh',1,1),(2,'Unlinked','josh',1,1),(3,'Shared','josh',1,1),(4,'Empty','josh',1,1);",
    )
    .unwrap();
    for digit in ["1", "3"] {
        let root = tp_kernel::identity::GitOid::parse(&digit.repeat(40)).unwrap();
        let key = RepoKey::from_roots([root]).unwrap();
        conn.execute("INSERT INTO repos(repo_key) VALUES(?1)", [key.as_str()])
            .unwrap();
        conn.execute("INSERT INTO plan_repos VALUES(3,?1)", [key.as_str()])
            .unwrap();
        if digit == "1" {
            conn.execute("INSERT INTO plan_repos VALUES(1,?1)", [key.as_str()])
                .unwrap();
        }
    }
    // Event and evidence plans agree, differ, or are absent on either side.
    let cases: [[Option<i64>; 2]; 8] = [
        [Some(1), Some(1)],
        [None, Some(1)],
        [Some(2), Some(1)],
        [Some(1), Some(3)],
        [Some(2), Some(2)],
        [None, None],
        [Some(3), None],
        [None, Some(2)],
    ];
    for seq in 1..=64_i64 {
        let [event_plan, entry_plan] = cases[(seq % 8) as usize];
        conn.execute(
            "INSERT INTO events(seq,plan_id,kind,subject,actor_id,summary,created_at) VALUES(?1,?2,'note',?3,1,'note',1)",
            params![seq, event_plan, format!("E{seq}")],
        )
        .unwrap();
        // Some sequences carry a second entry, and some no entry at all.
        for _ in 0..seq % 3 {
            conn.execute(
                "INSERT INTO entries(plan_id,kind,body,actor_id,seq,created_at) VALUES(?1,'note','note',1,?2,1)",
                params![entry_plan, seq],
            )
            .unwrap();
        }
    }
    let compared = assert_feed_equals_scan(conn, &[1, 5, 501]);
    assert!(
        compared.reads > 500 && compared.returned > 1_000,
        "{compared:?}"
    );
}

/// Run against a copy: `TRUFFLEPIG_BOARD_COPY=copy.sqlite3 cargo test ... -- --ignored`.
#[test]
#[ignore = "needs TRUFFLEPIG_BOARD_COPY, a copy of a real board database"]
fn plan_feed_equals_the_full_scan_on_a_board_copy() {
    let path = std::env::var_os("TRUFFLEPIG_BOARD_COPY").expect("path of a board copy");
    let conn =
        Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let compared = assert_feed_equals_scan(&conn, &[101]);
    assert!(compared.returned > 0, "{compared:?}");
    println!("{compared:?}");
}
