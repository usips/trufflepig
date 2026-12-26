mod collecting;
mod moving;

use super::*;
use crate::{
    semantic_preparation::{
        self, ClosureWorker, EmbeddingInput, PreparationState, PreparationStatus,
    },
    store::Store,
};
use rusqlite::{Connection, params};
use std::fs;
use tp_semantic::{
    DIMENSIONS, Embedding, INPUT_VERSION, MODEL_REVISION, content_key,
    embedding_store::{COLLECTION_INTERVAL_SECONDS, EmbeddingSnapshot},
};

const DAY: i64 = COLLECTION_INTERVAL_SECONDS;

/// A repository with a linked worktree and their default caches below one base.
struct Checkouts {
    scratch: tempfile::TempDir,
}

impl Checkouts {
    fn new() -> Self {
        let checkouts = Self {
            scratch: tp_test_support::scratch_dir(),
        };
        let main = checkouts.root("main");
        fs::create_dir(&main).unwrap();
        fs::write(main.join("shared.rs"), "fn shared() {}\n").unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "."],
            &["commit", "-q", "-m", "root"],
            &["worktree", "add", "-q", "--detach", "../lane"],
        ] {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&main)
                .args(["-c", "user.name=Test", "-c", "user.email=t@example.invalid"])
                .args(["-c", "commit.gpgSign=false"])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        }
        checkouts
    }

    fn base(&self) -> PathBuf {
        self.scratch.path().join("base")
    }

    fn root(&self, name: &str) -> PathBuf {
        self.scratch.path().canonicalize().unwrap().join(name)
    }

    fn cache(&self, name: &str) -> PathBuf {
        let root = self.root(name);
        self.base().join(
            blake3::hash(root.as_os_str().as_encoded_bytes())
                .to_hex()
                .as_str(),
        )
    }

    fn write(&self, name: &str, file: &str, source: &str) {
        fs::write(self.root(name).join(file), source).unwrap();
    }

    fn index(&self, name: &str) {
        let cache = self.cache(name);
        Store::open(&self.root(name), &cache)
            .unwrap()
            .index()
            .unwrap();
        fs::write(
            cache.join("cache-root"),
            tp_kernel::path_codec::encode_path(&self.root(name)),
        )
        .unwrap();
    }

    fn prepare(&self, name: &str) -> PreparationStatus {
        let worker = ClosureWorker(|batch: &[EmbeddingInput]| {
            Ok(batch.iter().map(|_| Ok(vector())).collect())
        });
        semantic_preparation::run_foreground(&self.root(name), &self.cache(name), worker).unwrap()
    }

    /// Prepares with a worker that fails the test when asked for a vector.
    fn prepare_without_inference(&self, name: &str) -> PreparationStatus {
        let worker = ClosureWorker(|batch: &[EmbeddingInput]| {
            panic!("computed {} known vectors again", batch.len())
        });
        semantic_preparation::run_foreground(&self.root(name), &self.cache(name), worker).unwrap()
    }

    fn location(&self) -> StoreLocation {
        StoreLocation::resolve(&self.root("main"), &self.cache("main")).unwrap()
    }

    fn has(&self, text: &str) -> bool {
        EmbeddingSnapshot::open(&self.location())
            .unwrap()
            .get(&tp_semantic::ContentKey::of(text))
            .unwrap()
            .is_some()
    }

    fn upkeep(&self, now: i64) -> VectorUpkeep {
        maintain(&self.base(), now, |_| false)
    }

    fn recorded_unused(&self) -> i64 {
        Connection::open(self.location().directory().join("vectors-00000001.sqlite3"))
            .unwrap()
            .query_row("SELECT count(*) FROM unused", [], |row| row.get(0))
            .unwrap()
    }
}

fn vector() -> Embedding {
    Embedding::from_values(&[1.0; DIMENSIONS]).unwrap()
}

/// Writes a vector cache as older builds laid it out, one row per text.
fn write_legacy(cache: &Path, texts: &[&str]) {
    fs::create_dir_all(cache).unwrap();
    let conn = Connection::open(cache.join(LEGACY_DATABASE)).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA user_version=2;
         CREATE TABLE embeddings(key TEXT PRIMARY KEY,vector BLOB NOT NULL,touched INTEGER NOT NULL);
         CREATE TABLE embedding_provenance(key TEXT PRIMARY KEY,model_revision TEXT NOT NULL,
             input_version TEXT NOT NULL,dimensions INTEGER NOT NULL,normalization TEXT NOT NULL,
             manifest_digest TEXT NOT NULL);",
    )
    .unwrap();
    let bytes: Vec<u8> = vector()
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let manifest = tp_test_support::repo_root().join("evaluation/semantic_gate/model.json");
    let manifest = fs::read(manifest).unwrap();
    for (touched, text) in texts.iter().enumerate() {
        let key = content_key(text);
        conn.execute(
            "INSERT INTO embeddings VALUES(?1,?2,?3)",
            params![key, bytes, touched as i64],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO embedding_provenance VALUES(?1,?2,?3,768,'l2',?4)",
            params![
                key,
                MODEL_REVISION,
                INPUT_VERSION,
                tp_semantic::sha256_hex(&manifest)
            ],
        )
        .unwrap();
    }
}

fn legacy_rows(cache: &Path) -> i64 {
    Connection::open(cache.join(LEGACY_DATABASE))
        .unwrap()
        .query_row("SELECT count(*) FROM embeddings", [], |row| row.get(0))
        .unwrap_or(0)
}

#[test]
fn a_worktree_reads_the_vectors_of_its_main_checkout() {
    let checkouts = Checkouts::new();
    checkouts.index("main");
    checkouts.write("lane", "own.rs", "fn own() {}\n");
    checkouts.index("lane");
    assert_eq!(checkouts.prepare("main").state, PreparationState::Completed);
    let lane =
        semantic_preparation::status(&checkouts.root("lane"), &checkouts.cache("lane")).unwrap();
    assert_eq!((lane.cached, lane.missing), (1, 1));
}

#[test]
fn a_damaged_store_is_refilled_by_the_next_preparation() {
    let checkouts = Checkouts::new();
    checkouts.index("main");
    checkouts.prepare("main");
    let (root, cache) = (checkouts.root("main"), checkouts.cache("main"));
    semantic_preparation::schedule(&root, &cache).unwrap();
    assert!(!semantic_preparation::has_pending_request(&root, &cache).unwrap());
    let file = checkouts
        .location()
        .directory()
        .join("vectors-00000001.sqlite3");
    fs::write(&file, vec![0x5A; 40_000]).unwrap();
    assert!(EmbeddingSnapshot::open(&checkouts.location()).is_err());
    let _ = checkouts.upkeep(0);
    assert!(!checkouts.has("fn shared() {}\n"));
    assert!(semantic_preparation::has_pending_request(&root, &cache).unwrap());
    let refilled = checkouts.prepare("main");
    assert_eq!(refilled.state, PreparationState::Completed);
    assert!(checkouts.has("fn shared() {}\n"));
    assert!(file.is_file(), "the damaged file is kept");
}

#[test]
fn a_store_goes_with_its_repository() {
    let checkouts = Checkouts::new();
    checkouts.index("main");
    checkouts.prepare("main");
    let store = checkouts.location();
    let kept = maintain(&checkouts.base(), 0, |_| false);
    assert!(kept.removed_stores.is_empty());
    let removed = maintain(&checkouts.base(), 1, |common| {
        Some(common) == store.repository()
    });
    assert_eq!(removed.removed_stores, [store.directory()]);
    assert!(!store.directory().exists());
}

#[test]
fn workspace_caches_keep_their_queries() {
    let checkouts = Checkouts::new();
    let workspace = checkouts.base().join("workspaces/one");
    write_legacy(&workspace, &["how is it stored"]);
    assert!(checkouts.upkeep(0).kept.is_empty());
    assert_eq!(legacy_rows(&workspace), 0);
    let mut session = tp_semantic::SemanticSession::new();
    session.set_no_daemon(true);
    let known = session.prepare(
        true,
        &workspace,
        "how is it stored",
        &tp_runtime::query_deadline::QueryDeadline::start(),
        &mut None,
    );
    assert!(known.unwrap().is_some());
}
