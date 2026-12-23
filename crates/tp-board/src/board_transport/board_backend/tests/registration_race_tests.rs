//! Registration skips its commit when nothing changed and survives two processes.
use super::*;
use std::path::Path;
use std::process::{Command, Stdio};

const DATABASE: &str = "TRUFFLEPIG_TEST_RACE_DATABASE";
const REPOSITORY: &str = "TRUFFLEPIG_TEST_RACE_REPOSITORY";
const LABEL: &str = "TRUFFLEPIG_TEST_RACE_LABEL";
const PLANS_PER_PROCESS: usize = 12;

fn run(host: &BoardHost, root: &Path, words: &[&str]) -> String {
    let mut args = vec!["--root".to_owned(), root.to_string_lossy().into_owned()];
    args.extend(words.iter().map(|word| (*word).to_owned()));
    host.run(
        &crate::board_test_support::parse_board_arguments(&args).unwrap(),
        &RequestContext::new(None, None),
        QueryDeadline::after(Duration::from_secs(30)),
    )
    .unwrap()
}

fn count(conn: &rusqlite::Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn an_unchanged_registration_commits_nothing_and_a_changed_one_is_stored() {
    let fixture = tp_test_support::GitFixture::new();
    fixture.commit("portable root");
    let database = fixture.directory.path().join("board.sqlite3");
    let host = BoardHost::with_config(BoardConfig::for_database(&database));
    run(&host, &fixture.root, &["board", "new", "First"]);
    let observer = rusqlite::Connection::open(&database).unwrap();
    let commits = || count(&observer, "PRAGMA data_version");

    let actor = host.config().unwrap().actor(None, None).unwrap();
    let mut registration = host
        .repositories(&actor, None, &QueryDeadline::start())
        .unwrap()
        .remove(0)
        .registration;
    registration.plan_id = Some(tp_board_domain::board_ids::PlanId::new(1).unwrap());
    let register = |registration: &tp_board_domain::board_protocol::RepoRegistration| {
        let op = BoardOp::RegisterRepo {
            registration: Box::new(registration.clone()),
        };
        let request = BoardRequest::new(actor.clone(), op);
        match host.handle_by(&request, &QueryDeadline::start()) {
            Ok(reply) => match reply.result {
                BoardResult::Registered(registered) => registered,
                other => panic!("unexpected {other:?}"),
            },
            Err(error) => panic!("{error}"),
        }
    };
    let before = commits();
    assert_eq!(*register(&registration), registration);
    assert_eq!(
        commits(),
        before,
        "nothing changed, so nothing is committed"
    );

    registration.origin_label = Some("https://example.test/moved".into());
    register(&registration);
    assert_ne!(commits(), before);
    assert_eq!(
        count(
            &observer,
            "SELECT count(*) FROM repos WHERE origin_label='https://example.test/moved'"
        ),
        1
    );
}

#[test]
fn two_processes_registering_one_repository_agree_on_its_identity() {
    let fixture = tp_test_support::GitFixture::new();
    fixture.commit("portable root");
    let database = fixture.directory.path().join("board.sqlite3");
    let children = ["left", "right"].map(|label| {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "board_transport::board_backend::tests::registration_race_tests::registering_child_entry",
                "--nocapture",
            ])
            .env(DATABASE, &database)
            .env(REPOSITORY, &fixture.root)
            .env(LABEL, label)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    for child in children {
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let conn = rusqlite::Connection::open(&database).unwrap();
    let plans = i64::try_from(2 * PLANS_PER_PROCESS).unwrap();
    assert_eq!(count(&conn, "SELECT count(*) FROM plans"), plans);
    assert_eq!(count(&conn, "SELECT count(*) FROM repos"), 1);
    assert_eq!(count(&conn, "SELECT count(*) FROM repo_paths"), 1);
    assert_eq!(
        count(
            &conn,
            "SELECT count(*) FROM plan_repos JOIN repo_paths USING(repo_key)"
        ),
        plans,
        "every plan is linked to the one identity"
    );
}

#[test]
fn registering_child_entry() {
    let (Some(database), Some(root), Some(label)) = (
        std::env::var_os(DATABASE),
        std::env::var_os(REPOSITORY),
        std::env::var(LABEL).ok(),
    ) else {
        return;
    };
    let host = BoardHost::with_config(BoardConfig::for_database(Path::new(&database)));
    // Both processes start on an absent database, then alternate first and
    // repeated registrations of the same repository.
    for number in 0..PLANS_PER_PROCESS {
        let title = format!("{label} {number}");
        let output = run(&host, Path::new(&root), &["board", "new", &title]);
        assert!(!output.contains("warning"), "{output}");
    }
}
