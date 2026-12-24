use super::*;
use tp_kernel::path_codec::{decode_path, encode_path};
use tp_runtime::query_deadline::QueryDeadline;

fn fixture() -> (tempfile::TempDir, Store) {
    let directory = tp_test_support::scratch_dir();
    let root = directory.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let store = Store::open(&root, &directory.path().join("cache")).unwrap();
    (directory, store)
}

#[test]
fn publication_interval_survives_restart_and_failed_publication() {
    let (_directory, mut store) = fixture();
    assert!(store.publication().unwrap().is_none());
    std::fs::write(store.root.join("file.txt"), "before").unwrap();
    store.index().unwrap();
    let first = store.publication().unwrap().unwrap();
    assert_eq!(first.generation, store.generation().unwrap());
    assert!(first.capture_started_ms <= first.capture_completed_ms);
    assert_eq!(decode_path(&first.root).unwrap(), store.root);
    let reopened = Store::open(&store.root, &store.cache).unwrap();
    assert_eq!(reopened.publication().unwrap().unwrap(), first);
    store.index().unwrap();
    assert_eq!(store.publication().unwrap().unwrap(), first);
    store.conn.execute_batch("CREATE TRIGGER fail_publish BEFORE INSERT ON files BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap();
    std::fs::write(store.root.join("file.txt"), "after").unwrap();
    assert!(store.index().is_err());
    assert_eq!(store.publication().unwrap().unwrap(), first);
    assert!(
        store
            .observations_since(first.generation)
            .unwrap()
            .changes
            .is_empty()
    );
}

#[test]
fn publication_reads_hold_one_generation_across_another_writer() {
    let (_directory, mut store) = fixture();
    std::fs::write(store.root.join("file.txt"), "before").unwrap();
    store.index().unwrap();
    let mut writer = Store::open(&store.root, &store.cache).unwrap();
    let first = store.publication().unwrap().unwrap();
    store
        .with_publication(|conn, publication| -> crate::index_error::Result<()> {
            std::fs::write(writer.root.join("file.txt"), "after").unwrap();
            writer.index()?;
            let revision: String =
                conn.query_row("SELECT revision FROM files", [], |row| row.get(0))?;
            assert_eq!(read_content(conn, &revision)?.unwrap(), b"before");
            assert_eq!(publication, &first);
            Ok(())
        })
        .unwrap();
    let snapshot = store.published_files().unwrap();
    assert_eq!(snapshot.publication.generation, first.generation + 1);
    assert_eq!(
        snapshot.files[0].revision,
        Some(ContentRevision::of(b"after"))
    );
}

#[test]
fn publication_epoch_changes_only_when_index_database_is_recreated() {
    let (_directory, mut store) = fixture();
    std::fs::write(store.root.join("file.txt"), "before").unwrap();
    store.index().unwrap();
    let first = store.publication().unwrap().unwrap();
    let root = store.root.clone();
    let cache = store.cache.clone();
    drop(store);
    let mut store = Store::open(&root, &cache).unwrap();
    std::fs::write(root.join("file.txt"), "after").unwrap();
    store.index().unwrap();
    assert_eq!(
        store.publication().unwrap().unwrap().index_epoch,
        first.index_epoch
    );
    drop(store);
    std::fs::remove_file(cache.join("index.sqlite3")).unwrap();
    let mut store = Store::open(&root, &cache).unwrap();
    store.index().unwrap();
    let recreated = store.publication().unwrap().unwrap();
    assert_eq!(recreated.generation, first.generation);
    assert_ne!(recreated.index_epoch, first.index_epoch);
}

#[test]
fn publication_observations_distinguish_ignore_delete_and_net_revert() {
    let (_directory, mut store) = fixture();
    for path in ["ignored.txt", "deleted.txt", "reverted.txt"] {
        std::fs::write(store.root.join(path), "before").unwrap();
    }
    store.index().unwrap();
    let baseline = store.generation().unwrap();
    std::fs::write(store.root.join(".ignore"), "ignored.txt\n").unwrap();
    std::fs::remove_file(store.root.join("deleted.txt")).unwrap();
    std::fs::write(store.root.join("reverted.txt"), "intermediate").unwrap();
    store.index().unwrap();
    std::fs::write(store.root.join("reverted.txt"), "before").unwrap();
    store.index().unwrap();
    let observations = store.observations_since(baseline).unwrap();
    assert!(observations.complete);
    let ignored = observations
        .changes
        .iter()
        .find(|change| change.path == "ignored.txt")
        .unwrap();
    assert_eq!(ignored.kind, "ignored_or_excluded");
    let deleted = observations
        .changes
        .iter()
        .find(|change| change.path == "deleted.txt")
        .unwrap();
    assert_eq!(deleted.kind, "deleted");
    let reverted: Vec<_> = observations
        .changes
        .iter()
        .filter(|change| change.path == "reverted.txt")
        .collect();
    assert_eq!(reverted.len(), 2);
    assert_eq!(reverted[0].before_revision, reverted[1].after_revision);
    store
        .conn
        .execute(
            "DELETE FROM publication_windows WHERE generation=?1",
            [baseline + 1],
        )
        .unwrap();
    assert!(!store.observations_since(baseline).unwrap().complete);
}

fn published_fixture() -> (tempfile::TempDir, Store) {
    let (directory, mut store) = fixture();
    std::fs::write(store.root.join("lib.rs"), "fn alpha() {}\n").unwrap();
    store.index().unwrap();
    (directory, store)
}

#[test]
fn open_read_rejects_writes() {
    let (_directory, store) = published_fixture();
    let mut reader = Store::open_read(&store.root, &store.cache, QueryDeadline::start()).unwrap();
    assert!(
        reader
            .index()
            .unwrap_err()
            .to_string()
            .contains("read_only_store")
    );
    assert!(
        reader
            .conn
            .execute("INSERT INTO meta VALUES('extra','x')", [])
            .is_err()
    );
    assert!(reader.conn.execute_batch("CREATE TABLE extra(x)").is_err());
    let id =
        crate::results::save_entries(&reader, 1, serde_json::json!({}), vec![], false).unwrap();
    assert!(crate::results::load_entries(&store, &id).is_ok());
    assert!(store.cache.join(crate::results::RESULTS_DATABASE).is_file());
}

#[test]
fn open_read_reports_unpublished_or_foreign_index() {
    let directory = tp_test_support::scratch_dir();
    let root = directory.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let cache = directory.path().join("cache");
    let missing = Store::open_read(&root, &cache, QueryDeadline::start())
        .err()
        .unwrap();
    assert!(
        is_index_warming(&missing),
        "{}",
        tp_kernel::coded_error::ErrorChain(&missing)
    );
    let mut writer = Store::open(&root, &cache).unwrap();
    let unpublished = Store::open_read(&root, &cache, QueryDeadline::start())
        .err()
        .unwrap();
    assert!(
        is_index_warming(&unpublished),
        "{}",
        tp_kernel::coded_error::ErrorChain(&unpublished)
    );
    std::fs::write(root.join("lib.rs"), "fn alpha() {}\n").unwrap();
    writer.index().unwrap();
    let foreign = Store::open_read(directory.path(), &cache, QueryDeadline::start())
        .err()
        .unwrap();
    assert!(foreign.to_string().contains("another repository root"));
}

#[test]
fn open_read_interrupts_statements_after_its_deadline() {
    let (_directory, store) = published_fixture();
    let deadline = QueryDeadline::after(std::time::Duration::from_millis(200));
    let reader = Store::open_read(&store.root, &store.cache, deadline.clone()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(250));
    let error = reader
        .conn
        .query_row(
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c LIMIT 10000000) SELECT count(*) FROM c",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(crate::IndexError::from)
        .unwrap_err();
    assert!(
        tp_kernel::coded_error::ErrorCode::TimedOut.matches(&error.classify_deadline(&deadline))
    );
}

#[test]
fn parent_view_reads_worktree_bytes() {
    let directory = tp_test_support::scratch_dir();
    let parent = directory.path().join("parent");
    let worktree = directory.path().join("worktree");
    let (parent_cache, worktree_cache) = (directory.path().join("pc"), directory.path().join("wc"));
    for root in [&parent, &worktree] {
        std::fs::create_dir(root).unwrap();
    }
    std::fs::write(parent.join("lib.rs"), "fn alpha() {}\n").unwrap();
    std::fs::write(
        worktree.join("lib.rs"),
        "// edited in worktree\nfn alpha() {}\n",
    )
    .unwrap();
    Store::open(&parent, &parent_cache)
        .unwrap()
        .index()
        .unwrap();
    let view = Store::open_read(&parent, &parent_cache, QueryDeadline::start())
        .unwrap()
        .reading_from(&worktree, &worktree_cache)
        .unwrap();
    assert_eq!(view.index_root(), parent.canonicalize().unwrap());
    assert_eq!(view.root, worktree.canonicalize().unwrap());
    let query = crate::search::Query::parse("re:edited in worktree").unwrap();
    let live = crate::search::search(&view, &query, false, &parent_cache).unwrap();
    assert_eq!(live.hits.len(), 1);
    assert_eq!(live.hits[0].path.as_ref(), "lib.rs");
    let budget = tp_runtime::output::OutputBudget::new(600).unwrap();
    let read = crate::source::show(&view, "path:lib.rs:1-1", &budget).unwrap();
    assert!(read.contains("edited in worktree"), "{read}");
    let indexed = crate::search::definitions(
        &view,
        &crate::search::Query::parse("sym:alpha").unwrap(),
        &crate::search::InvocationDirectory::root(),
    )
    .unwrap();
    let id = crate::results::save(&view, indexed).unwrap();
    let stale = crate::source::show(&view, &format!("{id}:1"), &budget).unwrap_err();
    assert!(
        stale.to_string().contains("stale_source"),
        "{}",
        tp_kernel::coded_error::ErrorChain(&stale)
    );
    assert!(
        worktree_cache
            .join(crate::results::RESULTS_DATABASE)
            .is_file()
    );
    assert!(!parent_cache.join(crate::results::RESULTS_DATABASE).exists());
}

#[test]
fn publish_while_query_never_locks() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (_directory, mut writer) = published_fixture();
    let (root, cache) = (writer.root.clone(), writer.cache.clone());
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let publishing = std::thread::spawn({
        let stop = stop.clone();
        move || {
            let mut publications = 0;
            while !stop.load(Ordering::Relaxed) {
                publications += 1;
                let body = format!("fn alpha() {{}}\nfn beta_{publications}() {{}}\n");
                let source = writer.root.join("lib.rs");
                let mut staged = tempfile::NamedTempFile::new_in(&writer.root).unwrap();
                std::io::Write::write_all(staged.as_file_mut(), body.as_bytes()).unwrap();
                staged.persist(&source).unwrap();
                writer.index().unwrap();
            }
            publications
        }
    });
    let read_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let query = crate::search::Query::parse("sym:alpha").unwrap();
        for _ in 0..60 {
            let reader = Store::open_read(&root, &cache, QueryDeadline::start()).unwrap();
            let found = crate::search::search(&reader, &query, false, &cache).unwrap();
            assert!(!found.hits.is_empty());
            assert!(
                found.hits.iter().all(|hit| hit.path.as_ref() == "lib.rs"),
                "alpha matched an unexpected source path: {:?}",
                found.hits
            );
            crate::results::save(&reader, found).unwrap();
        }
    }));
    stop.store(true, Ordering::Relaxed);
    let publication_result = publishing.join();
    if let Err(reader_panic) = read_result {
        std::panic::resume_unwind(reader_panic);
    }
    assert!(publication_result.unwrap() > 1);
}

const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[test]
fn publication_copies_staged_columns_by_name() {
    let (directory, mut store) = fixture();
    let staged_path = directory.path().join("permuted.sqlite3");
    let staged = rusqlite::Connection::open(&staged_path).unwrap();
    let extraction = tp_extract::extract("lib.rs", b"fn a(){a()}");
    let alpha = extraction.definitions.first().unwrap();
    assert_eq!(alpha.name.as_ref(), "a");
    let occurrences = extraction.occurrences.len();
    staged
        .execute_batch(
            "CREATE TABLE contents(bytes BLOB NOT NULL,last_line INTEGER,length INTEGER,revision TEXT PRIMARY KEY);
             CREATE TABLE files(stat_device INTEGER,stat_inode INTEGER,stat_ctime_ns INTEGER,stat_mtime_ns INTEGER,stat_size INTEGER,bytes INTEGER,status TEXT,language TEXT,revision TEXT,path TEXT,id INTEGER PRIMARY KEY);
             CREATE TABLE definitions(container TEXT,end INTEGER,start INTEGER,kind TEXT,name TEXT,file_id INTEGER,id INTEGER PRIMARY KEY);
             CREATE TABLE occurrences(provenance TEXT,candidates TEXT,target INTEGER,role TEXT,end INTEGER,start INTEGER,name TEXT,ordinal INTEGER,file_id INTEGER,id INTEGER PRIMARY KEY);
             CREATE TABLE relationships(provenance TEXT,end INTEGER,start INTEGER,file_id INTEGER,kind TEXT,target INTEGER,source INTEGER);
             CREATE TABLE regions(content_key BLOB,kind TEXT,name TEXT,end INTEGER,start INTEGER,file_id INTEGER,id INTEGER PRIMARY KEY);
             CREATE TABLE documents(path TEXT,body TEXT,expanded TEXT,name TEXT,id INTEGER PRIMARY KEY);
             CREATE TABLE extraction_cache(facts BLOB,version INTEGER,grammar TEXT,revision TEXT);
             CREATE TABLE restaged(file_id INTEGER PRIMARY KEY);
             CREATE TABLE standing(file_id INTEGER PRIMARY KEY);
             INSERT INTO contents VALUES(x'6162',4,3,'REVISION');
             INSERT INTO files VALUES(9,8,7,6,2,2,'read','rust','REVISION','lib.rs',1);
             INSERT INTO definitions VALUES(NULL,2,0,'function','a',1,131072);
             INSERT INTO occurrences VALUES('derived','[131072]',NULL,'added',7,3,'made',NULL,1,11);
             INSERT INTO relationships VALUES('syntax',2,0,1,'overrides',131072,131072);
             INSERT INTO regions VALUES(x'0a','file','lib.rs',2,0,1,13);
             INSERT INTO documents VALUES('lib.rs','ab','lib rs ab','lib.rs',13);
             INSERT INTO restaged VALUES(1);"
                .replace("REVISION", REVISION)
                .as_str(),
        )
        .unwrap();
    staged
        .execute(
            "INSERT INTO extraction_cache VALUES(?1,?2,'rs',?3)",
            rusqlite::params![
                facts::encode_extraction(&extraction),
                extraction_cache_version(),
                REVISION
            ],
        )
        .unwrap();
    drop(staged);
    let publication = Publication {
        index_epoch: "epoch".into(),
        generation: 1,
        root: encode_path(&store.root),
        capture_started_ms: 1,
        capture_completed_ms: 1,
    };
    publish::publish(
        &mut store.conn,
        &staged_path,
        &Coverage::default(),
        "fingerprint",
        &publication,
    )
    .unwrap();

    let file: (i64, String, String, String, String, i64) = store
        .conn
        .query_row(
            "SELECT id,path,revision,language,status,bytes FROM files",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        file,
        (
            1,
            "lib.rs".into(),
            REVISION.into(),
            "rust".into(),
            "read".into(),
            2
        )
    );
    let stat: (i64, i64, i64, i64, i64) = store
        .conn
        .query_row(
            "SELECT stat_size,stat_mtime_ns,stat_ctime_ns,stat_inode,stat_device FROM files",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(stat, (2, 6, 7, 8, 9));
    assert_permuted_publication_rows(&store, occurrences);
}

fn assert_permuted_publication_rows(store: &Store, extracted: usize) {
    let row = |sql: &str| -> String {
        store
            .conn
            .query_row(sql, [], |row| row.get(0))
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    };
    let first = 1_i64 << 17;
    assert_eq!(
        row("SELECT id||name||kind||start||\"end\"||coalesce(container,'-') FROM definitions"),
        format!("{first}afunction02-")
    );
    assert_eq!(
        row("SELECT source||kind||target||file_id||start||\"end\"||provenance FROM relationships"),
        format!("{first}overrides{first}102syntax")
    );
    assert_eq!(
        row(
            "SELECT s.ordinal||n.name||s.start||s.length||s.role FROM synthetic_occurrences s JOIN names n ON n.id=s.name_id"
        ),
        format!("{extracted}made34added")
    );
    assert_eq!(
        row(
            "SELECT r.ordinal||r.candidates||p.value FROM occurrence_resolutions r JOIN provenances p ON p.id=r.provenance_id"
        ),
        format!("{extracted}[{first}]derived")
    );
    assert_eq!(
        row(
            "SELECT r.file_id||r.start||r.\"end\"||r.name||r.kind||hex(r.content_key) FROM regions r JOIN documents d ON d.rowid=r.id WHERE documents MATCH 'expanded:rs'"
        ),
        "102lib.rsfile0A"
    );
    assert_eq!(
        row("SELECT length||','||last_line||','||hex(bytes) FROM contents"),
        "3,4,6162"
    );
    assert_eq!(
        row("SELECT CAST(f.facts_id=c.id AS TEXT) FROM files f,extraction_cache c"),
        "1"
    );
}
