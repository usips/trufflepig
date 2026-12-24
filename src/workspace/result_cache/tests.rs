mod damaged_store;
mod deadline;
mod eviction;
mod progress_refresh;

use super::*;
use tp_runtime::query_deadline::QueryDeadline;

fn open_results(cache: &std::path::Path) -> Result<WorkspaceResults> {
    let deadline = QueryDeadline::start();
    WorkspaceResults::create(cache, &deadline)?;
    WorkspaceResults::open(cache, &deadline)
}

fn empty_set() -> WorkspaceSet {
    WorkspaceSet {
        workspace: "test".into(),
        home: None,
        owners: vec![],
        coverage: vec![],
        hits: vec![],
        truncated: false,
        scope: None,
    }
}
#[test]
fn workspace_result_retention_expiry_and_corrupt_ownership_are_explicit() -> Result<()> {
    let dir = tp_test_support::try_scratch_dir()?;
    let results = open_results(dir.path())?;
    let first = results.save(empty_set())?;
    results.conn.execute(
        "UPDATE workspace_results SET expires=?1 WHERE id=?2",
        params![results::now() + 1, first],
    )?;
    for _ in 0..results::MAX_SETS {
        results.save(empty_set())?;
    }
    assert!(
        results
            .load(&first)
            .unwrap_err()
            .to_string()
            .starts_with("expired_result:")
    );
    let count: i64 = results
        .conn
        .query_row("SELECT count(*) FROM workspace_results", [], |r| r.get(0))?;
    assert_eq!(count, results::MAX_SETS as i64);
    let expired = results.save(empty_set())?;
    results.conn.execute(
        "UPDATE workspace_results SET expires=0 WHERE id=?1",
        [&expired],
    )?;
    assert!(
        results
            .load(&expired)
            .unwrap_err()
            .to_string()
            .starts_with("expired_result:")
    );
    let invalid = results.save(empty_set())?;
    let commit = json!({"entry":"commit","repository":"root","commit":"a".repeat(40),"parent":null,"summary":"commit","committer_time":0});
    let mut unowned = empty_set();
    unowned.hits.push(OwnedEntry {
        owner: 4,
        member_rank: 1,
        entry: serde_json::from_value(commit)?,
        worktree_differs: false,
    });
    let (payload, _) =
        results::encode_bounded(1, |keep| Ok(PackedWorkspaceSet::pack(&unowned, keep)))?;
    results.conn.execute(
        "UPDATE workspace_results SET payload=?1 WHERE id=?2",
        params![payload, invalid],
    )?;
    assert!(
        results
            .load(&invalid)
            .unwrap_err()
            .to_string()
            .starts_with("result_unavailable:")
    );
    Ok(())
}
#[test]
fn workspace_result_metadata_never_exceeds_retention_capacity() -> Result<()> {
    let dir = tp_test_support::try_scratch_dir()?;
    let results = open_results(dir.path())?;
    let mut oversized = empty_set();
    oversized.coverage = vec![json!({"detail":"x".repeat(results::MAX_BYTES)})];
    assert!(
        results
            .save(oversized)
            .unwrap_err()
            .to_string()
            .starts_with("result_cache_unavailable:")
    );
    let bytes: i64 = results.conn.query_row(
        "SELECT coalesce(sum(length(CAST(payload AS BLOB))),0) FROM workspace_results",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(bytes, 0);
    Ok(())
}

#[test]
fn a_large_answer_counts_omissions_per_member_and_keeps_other_sets() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let results = open_results(directory.path())?;
    let other = results.save(empty_set())?;
    let owner = |name: &str| MemberSnapshot {
        name: name.into(),
        root: encode_path(directory.path()),
        cache: encode_path(directory.path()),
        device: 0,
        inode: 0,
        index_identity: "epoch".into(),
        generation: 1,
        coverage: json!({}),
        worktree: None,
        parent_index: None,
    };
    let mut set = empty_set();
    set.owners = vec![owner("home"), owner("engine")];
    set.coverage = vec![
        json!({"member":"home","state":"searched"}),
        json!({"member":"engine","state":"searched"}),
    ];
    let total = results::MAX_HITS + 9;
    set.hits = (0..total)
        .map(|index| OwnedEntry {
            owner: usize::from(index >= results::MAX_HITS - 1),
            member_rank: index + 1,
            entry: ResultEntry::LiveSource(tp_index::results::Hit::new(
                "a.rs", index, index, 1, 1, "x", "call",
            )),
            worktree_differs: index == 0,
        })
        .collect();

    let id = results.save(set)?;

    let loaded = results.load(&id)?;
    assert_eq!(loaded.hits.len(), results::MAX_HITS);
    assert!(loaded.truncated && loaded.hits[0].worktree_differs);
    assert_eq!(results::omitted_hits(&loaded.coverage[0]), 0);
    assert_eq!(results::omitted_hits(&loaded.coverage[1]), 9);
    assert_eq!(loaded.coverage[1]["retained"], 1);
    let page: Value =
        serde_json::from_str(&results.page(&id, 0, 5, &OutputBudget::new(4_000)?)?)?;
    assert_eq!(page["coverage"][1]["omitted_hits"]["count"], 9);
    let last = format!("{id}:{}", results::MAX_HITS);
    let (single, index) = results.entry(&last)?;
    assert_eq!(single.hits[index].member_rank, results::MAX_HITS);
    assert!(results.load(&other).is_ok());
    Ok(())
}

#[test]
fn workspace_pages_use_absolute_file_locators_and_compact_coverage() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let root = directory.path().join("member");
    std::fs::create_dir(&root)?;
    let results = open_results(&directory.path().join("cache"))?;
    let hit = tp_index::results::Hit::new("src%20file.rs", 2, 8, 2, 3, "AName", "definition")
        .with_revision(Some("revision"))
        .with_container(Some("Container"))
        .with_provenance(Some("exact_identifier"));
    let set = WorkspaceSet {
        workspace: "test".into(),
        home: Some("member".into()),
        owners: vec![MemberSnapshot {
            name: "member".into(),
            root: encode_path(&root),
            cache: encode_path(directory.path()),
            device: 0,
            inode: 0,
            index_identity: "epoch".into(),
            generation: 4,
            coverage: json!({}),
            worktree: None,
            parent_index: None,
        }],
        coverage: vec![json!({
            "member":"member",
            "state":"pending",
            "reason":"index warming",
            "issues":{"semantic_status":"unavailable", "semantic_reason":"failure ".repeat(1000)},
            "detail":{"large":"payload"}
        })],
        hits: vec![OwnedEntry {
            owner: 0,
            member_rank: 1,
            entry: ResultEntry::LiveSource(hit),
            worktree_differs: false,
        }],
        truncated: false,
        scope: None,
    };
    let id = results.save(set)?;
    let value: Value = serde_json::from_str(&results.page(&id, 0, 1, &OutputBudget::new(600)?)?)?;
    assert_eq!(
        value["hits"][0]["file"],
        format!("file://{}", encode_path(&root.join("src file.rs")))
    );
    assert_eq!(value["hits"][0]["member"], "member");
    assert!(value["hits"][0].get("revision").is_none());
    assert!(value.get("members").is_none());
    assert_eq!(value["coverage"][0]["state"], "pending");
    assert_eq!(value["coverage"][0]["reason"], "index warming");
    assert!(value["coverage"][0].get("detail").is_none());
    assert_eq!(
        value["coverage"][0]["issues"]["semantic_status"],
        "unavailable"
    );
    assert!(
        value["coverage"][0]["issues"]["semantic_reason"]
            .as_str()
            .unwrap()
            .chars()
            .count()
            <= 201
    );
    Ok(())
}

#[test]
fn empty_workspace_lines_page_groups_member_filter_diagnoses() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let results = open_results(&directory.path().join("cache"))?;
    let owner = |name: &str, diagnosis: &str| MemberSnapshot {
        name: name.into(),
        root: encode_path(directory.path()),
        cache: encode_path(directory.path()),
        device: 0,
        inode: 0,
        index_identity: "epoch".into(),
        generation: 1,
        coverage: json!({"filter_diagnosis": diagnosis}),
        worktree: None,
        parent_index: None,
    };
    let mut set = empty_set();
    set.owners = vec![
        owner("lunatic", "lang:php matched 0 files"),
        owner("tgstation", "file:web/ matched 0 indexed paths"),
        owner("tales", "lang:php matched 0 files"),
    ];
    let id = results.save(set)?;
    let budget = OutputBudget::new(600)?.with_format(OutputFormat::Lines);
    let text = results.page(&id, 0, 20, &budget)?;
    assert!(
        text.contains(
            "; lunatic, tales: lang:php matched 0 files; tgstation: file:web/ matched 0 indexed paths\n"
        ),
        "{text}"
    );
    Ok(())
}

#[test]
fn stale_workspace_result_schema_rebuilds_and_issues_12_hex_ids() -> Result<()> {
    let directory = tp_test_support::try_scratch_dir()?;
    let db = directory.path().join("workspace.sqlite3");
    let legacy = Connection::open(&db)?;
    legacy.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE workspace_results(id TEXT PRIMARY KEY, expires INTEGER NOT NULL, payload TEXT NOT NULL);
         INSERT INTO workspace_results VALUES('00000000000000000000000000000000', 9999999999, '{}');",
    )?;
    drop(legacy);

    let results = WorkspaceResults::open(directory.path(), &QueryDeadline::start())?;
    let version: i64 = results
        .conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))?;
    assert_eq!(version, WORKSPACE_RESULT_SCHEMA_VERSION);
    let count: i64 =
        results
            .conn
            .query_row("SELECT count(*) FROM workspace_results", [], |row| {
                row.get(0)
            })?;
    assert_eq!(count, 0);

    let id = results.save(empty_set())?;
    assert_eq!(id.len(), ResultSetId::HEX_LEN);
    assert!(ResultSetId::parse(&id).is_ok());
    Ok(())
}
