mod facts_damage;
mod incremental;
mod inheritance_cache;
mod occurrence_reads;
pub(super) mod occurrence_rows;
mod publication;
mod seed;

use super::*;
use occurrence_rows::materialize_occurrences;
use std::os::unix::ffi::OsStringExt;
use tp_kernel::path_codec::{decode_path, encode_path};

fn fixture() -> (tempfile::TempDir, Store) {
    let directory = tp_test_support::scratch_dir();
    let root = directory.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let store = Store::open(&root, &directory.path().join("cache")).unwrap();
    (directory, store)
}

#[test]
fn identical_index_preserves_generation_and_prunes_content() {
    let (_directory, mut store) = fixture();
    std::fs::write(store.root.join("README.md"), "first content").unwrap();
    store.index().unwrap();
    let generation = store.generation().unwrap();
    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), generation);
    std::fs::write(store.root.join("README.md"), "second content").unwrap();
    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), generation + 1);
    let retained: i64 = store
        .conn
        .query_row("SELECT count(*) FROM contents", [], |row| row.get(0))
        .unwrap();
    assert_eq!(retained, 1);
}

#[test]
fn extraction_contract_revision_rebuilds_unchanged_language_facts() {
    let (_directory, mut store) = fixture();
    let javascript = b"function refreshWallet(id) { return findWallet(id); }\nfunction findWallet(id) { return id; }\n";
    let csharp = b"namespace Shop;\npublic record Wallet(string Id);\npublic interface IWalletStore { Wallet Load(); }\n";
    let php = b"<?php\nnamespace XenForo\\AddOn\\Fixture;\nclass ForumBridge { public function refreshDelegation(): void {} }\n";
    let phtml =
        b"<?php namespace XenForo\\Template; class AccountPanel { public function render() {} }\n";
    std::fs::write(store.root.join("wallet.js"), javascript).unwrap();
    std::fs::write(store.root.join("Wallet.cs"), csharp).unwrap();
    std::fs::write(store.root.join("ForumBridge.php"), php).unwrap();
    std::fs::write(store.root.join("account.phtml"), phtml).unwrap();
    store.index().unwrap();

    // A prior release keyed facts by Cargo.lock alone. Poison those rows with
    // valid but stale facts so this scan must miss them using the new contract key.
    let lock = std::fs::read(tp_test_support::repo_root().join("Cargo.lock")).unwrap();
    let old_version = i64::from_le_bytes(blake3::hash(&lock).as_bytes()[..8].try_into().unwrap());
    let stale = tp_extract::Extraction {
        language: tp_extract::SourceLanguage::Text,
        status: tp_extract::ExtractionStatus::Complete,
        definitions: vec![tp_extract::Definition {
            name: "StaleFact".into(),
            kind: tp_extract::DefinitionKind::Class,
            start: 0,
            end: 1,
            container: None,
        }],
        ..tp_extract::Extraction::default()
    };
    let old_php_lexical_only = tp_extract::Extraction {
        language: tp_extract::SourceLanguage::Text,
        status: tp_extract::ExtractionStatus::LexicalOnly,
        ..tp_extract::Extraction::default()
    };
    for (path, bytes, facts) in [
        ("wallet.js", javascript.as_slice(), &stale),
        ("Wallet.cs", csharp.as_slice(), &stale),
        ("ForumBridge.php", php.as_slice(), &old_php_lexical_only),
        ("account.phtml", phtml.as_slice(), &old_php_lexical_only),
    ] {
        let revision = blake3::hash(bytes).to_hex().to_string();
        let grammar = path.rsplit('.').next().unwrap();
        store
            .conn
            .execute(
                "DELETE FROM extraction_cache WHERE revision=?1 AND grammar=?2",
                rusqlite::params![revision, grammar],
            )
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO extraction_cache(revision,grammar,version,facts) VALUES(?1,?2,?3,?4)",
                rusqlite::params![
                    revision,
                    grammar,
                    old_version,
                    super::facts::encode_extraction(facts)
                ],
            )
            .unwrap();
    }
    let old_generation = store.generation().unwrap();
    store
        .conn
        .execute(
            "UPDATE meta SET value='legacy-extraction-contract' WHERE key='fingerprint'",
            [],
        )
        .unwrap();

    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), old_generation + 1);

    assert_extraction_contract_restored(&store);
    let reextracted_generation = store.generation().unwrap();
    store.index().unwrap();
    assert_eq!(
        store.generation().unwrap(),
        reextracted_generation,
        "a second index of unchanged PHP sources should not publish a generation"
    );
}

fn assert_extraction_contract_restored(store: &Store) {
    let exists = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> bool {
        store.conn.query_row(sql, params, |row| row.get(0)).unwrap()
    };
    for (path, expected_name) in [
        ("wallet.js", "refreshWallet"),
        ("Wallet.cs", "Wallet"),
        ("ForumBridge.php", "XenForo\\AddOn\\Fixture"),
        ("ForumBridge.php", "ForumBridge"),
        ("ForumBridge.php", "refreshDelegation"),
        ("account.phtml", "XenForo\\Template"),
        ("account.phtml", "AccountPanel"),
        ("account.phtml", "render"),
    ] {
        assert!(
            exists(
                "SELECT EXISTS(SELECT 1 FROM definitions d JOIN files f ON f.id=d.file_id WHERE f.path=?1 AND d.name=?2)",
                &[&path, &expected_name],
            ),
            "{path} did not reextract {expected_name}"
        );
    }
    for path in ["ForumBridge.php", "account.phtml"] {
        assert!(
            exists(
                "SELECT EXISTS(SELECT 1 FROM files WHERE path=?1 AND language='php')",
                &[&path],
            ),
            "{path} was not indexed as PHP"
        );
    }
    for (path, namespace) in [
        ("ForumBridge.php", "XenForo\\AddOn\\Fixture"),
        ("account.phtml", "XenForo\\Template"),
    ] {
        assert!(
            exists(
                "SELECT EXISTS(SELECT 1 FROM definitions d JOIN files f ON f.id=d.file_id WHERE f.path=?1 AND d.name=?2 AND d.kind='namespace')",
                &[&path, &namespace],
            ),
            "{path} did not reextract namespace {namespace}"
        );
    }
    for (path, name, container) in [
        ("ForumBridge.php", "ForumBridge", "XenForo\\AddOn\\Fixture"),
        (
            "ForumBridge.php",
            "refreshDelegation",
            "XenForo\\AddOn\\Fixture\\ForumBridge",
        ),
        ("account.phtml", "AccountPanel", "XenForo\\Template"),
        ("account.phtml", "render", "XenForo\\Template\\AccountPanel"),
    ] {
        assert!(
            exists(
                "SELECT EXISTS(SELECT 1 FROM definitions d JOIN files f ON f.id=d.file_id WHERE f.path=?1 AND d.name=?2 AND d.container=?3)",
                &[&path, &name, &container],
            ),
            "{path} did not restore {name} under {container}"
        );
    }
    let stale_count: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM definitions WHERE name='StaleFact'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stale_count, 0);
}

#[test]
fn failed_publication_keeps_complete_previous_snapshot() {
    let (_directory, mut store) = fixture();
    std::fs::write(store.root.join("README.md"), "original").unwrap();
    store.index().unwrap();
    let generation = store.generation().unwrap();
    store.conn.execute_batch("CREATE TRIGGER fail_publish BEFORE INSERT ON files BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap();
    std::fs::write(store.root.join("README.md"), "replacement").unwrap();
    assert!(store.index().is_err());
    assert_eq!(store.generation().unwrap(), generation);
    let revision = ContentRevision::of(b"original").to_string();
    assert_eq!(
        read_content(&store.conn, &revision).unwrap().unwrap(),
        b"original"
    );
    let hits: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM documents WHERE documents MATCH 'original'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(hits, 1);
    store
        .conn
        .execute_batch("DROP TRIGGER fail_publish")
        .unwrap();
    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), generation + 1);
}

#[test]
fn lexical_regions_cover_bom_crlf_invalid_utf8_and_gaps() {
    let (_directory, mut store) = fixture();
    let mut source = Vec::with_capacity(12_000);
    source.extend_from_slice(b"\xef\xbb\xbfintro\r\n");
    source.extend(std::iter::repeat_n(b'x', 9000));
    source.extend_from_slice(b"\xff tail\r\n");
    std::fs::write(store.root.join("text.md"), &source).unwrap();
    store.index().unwrap();
    let mut statement = store
        .conn
        .prepare("SELECT start,end FROM regions ORDER BY start")
        .unwrap();
    let spans: Vec<(usize, usize)> = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)? as usize,
                row.get::<_, i64>(1)? as usize,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(spans[0].0, 0);
    assert_eq!(spans.last().unwrap().1, source.len());
    assert!(spans.iter().all(|&(start, end)| end - start <= 4096));
    assert!(spans.windows(2).all(|pair| pair[0].1 == pair[1].0));
}

#[test]
fn global_candidates_refresh_for_unchanged_callers() {
    let (_directory, mut store) = fixture();
    std::fs::write(store.root.join("caller.rs"), "fn caller() { target(); }").unwrap();
    std::fs::write(store.root.join("target.rs"), "pub fn target() {}\n").unwrap();
    store.index().unwrap();
    materialize_occurrences(&store.conn);
    let (resolved, candidates): (Option<i64>, String) = store
        .conn
        .query_row(
            "SELECT target,candidates FROM occurrence_facts WHERE name='target' AND role='call'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(resolved.is_none());
    assert_ne!(candidates, "[]");
    std::fs::write(store.root.join("target.rs"), "pub fn replacement() {}\n").unwrap();
    store.index().unwrap();
    materialize_occurrences(&store.conn);
    let candidates: String = store
        .conn
        .query_row(
            "SELECT candidates FROM occurrence_facts WHERE name='target' AND role='call'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(candidates, "[]");
}

#[test]
fn configuration_changes_and_resource_exclusions_are_visible() {
    let (_directory, mut store) = fixture();
    std::fs::write(store.root.join(".luaurc"), "{}").unwrap();
    let file = std::fs::File::create(store.root.join("huge.rs")).unwrap();
    file.set_len(3 * 1024 * 1024).unwrap();
    let coverage = store.index().unwrap();
    assert_eq!(coverage.indexed_files, 1);
    assert_eq!(coverage.excluded_files, 1);
    let generation = store.generation().unwrap();
    std::fs::write(store.root.join(".luaurc"), "{\"aliases\":{}}").unwrap();
    store.index().unwrap();
    assert_eq!(store.generation().unwrap(), generation + 1);
    let excluded: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM files WHERE status='resource_excluded'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(excluded, 1);
    let empty_regions: i64 = store
        .conn
        .query_row("SELECT count(*) FROM regions WHERE start=end", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(empty_regions, 0);
}

#[test]
fn paths_round_trip_literal_percent_control_and_non_utf8() {
    let path = PathBuf::from(std::ffi::OsString::from_vec(
        b"space name/%0A\n\xff.rs".to_vec(),
    ));
    let encoded = encode_path(&path);
    assert!(!encoded.contains('\n'));
    assert_eq!(decode_path(&encoded).unwrap(), path);
    assert!(decode_path("bad%XX").is_err());
    assert!(decode_path("nul%00").is_err());
    assert_eq!(encode_path(Path::new("a:1-2@3")), "a%3A1-2%403");
}

#[test]
fn modules_preserve_require_uncertainty_and_resolve_static_relative_imports() {
    let (_directory, mut store) = fixture();
    std::fs::write(store.root.join("util.ts"), "export function util() {}\n").unwrap();
    std::fs::write(
        store.root.join("caller.ts"),
        "import { util } from './util.ts';\nfunction f(require) { require('./util'); }\n",
    )
    .unwrap();
    let coverage = store.index().unwrap();
    assert_eq!(coverage.parse_failures, 0);
    materialize_occurrences(&store.conn);
    let import_target: Option<i64> = store
        .conn
        .query_row(
            "SELECT target FROM occurrence_facts WHERE role='import_path'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let (require_target, candidates): (Option<i64>, String) = store
        .conn
        .query_row(
            "SELECT target,candidates FROM occurrence_facts WHERE role='require'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(import_target.is_some());
    assert!(require_target.is_none());
    assert_ne!(candidates, "[]");
    let kinds: String = store
        .conn
        .query_row(
            "SELECT group_concat(kind, ',') FROM relationships WHERE kind LIKE 'import%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(kinds.contains("import_candidate"));
}

#[test]
fn configuration_alias_changes_refresh_module_candidates() {
    let (_directory, mut store) = fixture();
    std::fs::create_dir(store.root.join("first")).unwrap();
    std::fs::create_dir(store.root.join("second")).unwrap();
    std::fs::write(store.root.join("first/util.ts"), "export const util = 1;").unwrap();
    std::fs::write(store.root.join("second/util.ts"), "export const util = 2;").unwrap();
    std::fs::write(
        store.root.join("caller.ts"),
        "import { util } from '@lib/util';",
    )
    .unwrap();
    std::fs::write(
        store.root.join("tsconfig.json"),
        "{\"compilerOptions\": {\"paths\": {\"@lib/*\": [\"first/*\"], // comment\n},},}",
    )
    .unwrap();
    store.index().unwrap();
    let query = "SELECT files.path FROM occurrence_facts AS occurrences JOIN definitions ON definitions.id=json_extract(occurrences.candidates,'$[0]') JOIN files ON files.id=definitions.file_id WHERE occurrences.role='import_path'";
    materialize_occurrences(&store.conn);
    let first: String = store.conn.query_row(query, [], |row| row.get(0)).unwrap();
    assert_eq!(first, "first/util.ts");
    std::fs::write(
        store.root.join("tsconfig.json"),
        "{\"compilerOptions\":{\"paths\":{\"@lib/*\":[\"second/*\"]}}}",
    )
    .unwrap();
    store.index().unwrap();
    materialize_occurrences(&store.conn);
    let second: String = store.conn.query_row(query, [], |row| row.get(0)).unwrap();
    assert_eq!(second, "second/util.ts");
}

#[test]
fn luau_alias_rojo_and_conditional_dm_include_have_candidate_edges() {
    let (_directory, mut store) = fixture();
    std::fs::create_dir(store.root.join("shared")).unwrap();
    std::fs::write(store.root.join("shared/module.luau"), "return {}\n").unwrap();
    std::fs::write(
        store.root.join(".luaurc"),
        "{\"aliases\":{\"shared\":\"shared\"}}",
    )
    .unwrap();
    std::fs::write(
        store.root.join("trufflepig.json"),
        "{\"rojo_project\":\"default.project.json\"}",
    )
    .unwrap();
    std::fs::write(
        store.root.join("default.project.json"),
        "{\"tree\":{\"ReplicatedStorage\":{\"$path\":\"shared\"}}}",
    )
    .unwrap();
    std::fs::write(
        store.root.join("caller.luau"),
        "local a = require('@shared/module')\nlocal b = require(game.ReplicatedStorage.module)\n",
    )
    .unwrap();
    std::fs::write(
        store.root.join("world.dme"),
        "#ifdef FEATURE\n#include \"feature.dm\"\n#endif\n",
    )
    .unwrap();
    std::fs::write(store.root.join("feature.dm"), "/obj/feature\n").unwrap();
    store.index().unwrap();
    materialize_occurrences(&store.conn);
    let count: i64 = store.conn.query_row("SELECT count(*) FROM occurrence_facts WHERE role IN ('require','include') AND target IS NULL AND candidates<>'[]'", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 3);
    let edges: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM relationships WHERE kind='include_candidate'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(edges, 1);
}
#[test]
fn interrupted_staging_is_discarded_without_replacing_snapshot() {
    let root = tp_test_support::scratch_dir();
    let cache = tp_test_support::scratch_dir();
    std::fs::write(root.path().join("lib.rs"), "fn intact() {}\n").unwrap();
    let mut store = super::Store::open(root.path(), cache.path()).unwrap();
    store.index().unwrap();
    let generation = store.generation().unwrap();
    let abandoned = tempfile::Builder::new()
        .prefix("stage-")
        .tempdir_in(cache.path())
        .unwrap()
        .keep();
    std::fs::write(abandoned.join("index.sqlite3"), b"interrupted extraction").unwrap();
    store.index().unwrap();
    assert!(!abandoned.exists());
    assert_eq!(store.generation().unwrap(), generation);
    assert!(super::Store::open(root.path(), root.path()).is_err());
}

#[test]
fn linked_worktree_git_file_is_not_indexed() {
    let (_directory, mut store) = fixture();
    std::fs::write(
        store.root.join(".git"),
        "gitdir: /nowhere/.git/worktrees/x\n",
    )
    .unwrap();
    std::fs::write(store.root.join("lib.rs"), "fn indexed() {}\n").unwrap();
    store.index().unwrap();
    let paths: Vec<String> = store
        .conn
        .prepare("SELECT path FROM files ORDER BY path")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    assert_eq!(paths, ["lib.rs"]);
    assert_eq!(store.coverage().unwrap().total_files, 1);
}

/// `mod inner` starts where the file does, so only its name tells it apart.
#[test]
fn a_file_module_is_not_confused_with_its_inline_modules() {
    let (_directory, mut store) = fixture();
    std::fs::write(store.root.join("lib.rs"), "mod inner {}\nfn rest() {}\n").unwrap();
    std::fs::write(store.root.join("caller.ts"), "import './lib.rs';\n").unwrap();
    store.index().unwrap();
    let edges: Vec<(String, String)> = store
        .conn
        .prepare(
            "SELECT s.name,t.name FROM relationships r JOIN definitions s ON s.id=r.source
             JOIN definitions t ON t.id=r.target WHERE r.kind='import'",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(edges, [("caller.ts".into(), "lib.rs".into())]);
}
