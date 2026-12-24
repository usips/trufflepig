//! Global candidates, id stability, and the plans that keep reads cheap.
use super::*;

fn candidates(store: &Store, name: &str, path: &str) -> Vec<(String, i64)> {
    let mut lookup = OccurrenceLookup::new(&store.conn, name).unwrap();
    let files = lookup.files("", "").unwrap();
    let file = files
        .iter()
        .find(|file| file.path.as_ref() == path)
        .unwrap();
    let sites = lookup.sites(file).unwrap();
    let call = sites.iter().find(|site| site.role == "call").unwrap();
    assert_eq!(call.candidates_cut, path == "cut.rs", "{path}");
    call.candidates
        .iter()
        .map(|id| {
            store
                .conn
                .query_row(
                    "SELECT f.path,d.start FROM definitions d JOIN files f ON f.id=d.file_id WHERE d.id=?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap()
        })
        .collect()
}

#[test]
fn global_candidates_follow_path_and_span_whatever_order_files_arrived_in() {
    let (_directory, mut store) = fixture();
    std::fs::write(store.root.join("z.rs"), "fn caller() { shared(); }\n").unwrap();
    std::fs::write(store.root.join("m.rs"), "fn shared() {}\n").unwrap();
    store.index().unwrap();
    // Added last, so its file id is the highest although its path sorts first.
    std::fs::write(
        store.root.join("a.rs"),
        "mod x { fn shared() {} }\nfn shared() {}\n",
    )
    .unwrap();
    std::fs::write(store.root.join("b.py"), "shared()\n").unwrap();
    store.index().unwrap();
    assert_eq!(
        candidates(&store, "shared", "z.rs"),
        [
            ("a.rs".to_owned(), 8),
            ("a.rs".to_owned(), 25),
            ("m.rs".to_owned(), 0)
        ]
    );
}

#[test]
fn the_first_64_candidates_match_a_full_build() {
    let (_directory, mut store) = fixture();
    std::fs::write(store.root.join("cut.rs"), "fn caller() { shared(); }\n").unwrap();
    // Descending paths over several passes give ids the opposite order.
    for file in (0..70).rev() {
        std::fs::write(
            store.root.join(format!("f{file:02}.rs")),
            "fn shared() {}\n",
        )
        .unwrap();
        if file % 23 == 0 {
            store.index().unwrap();
        }
    }
    let incremental = candidates(&store, "shared", "cut.rs");
    let rebuilt_cache = tp_test_support::scratch_dir();
    let mut rebuilt = Store::open(&store.root, rebuilt_cache.path()).unwrap();
    rebuilt.index().unwrap();
    assert_eq!(incremental.len(), 64);
    assert_eq!(incremental[63].0, "f63.rs");
    assert_eq!(incremental, candidates(&rebuilt, "shared", "cut.rs"));
}

#[test]
fn imports_keep_their_target_when_the_module_is_edited() {
    let (_directory, mut store) = fixture();
    std::fs::write(store.root.join("util.ts"), "export function util() {}\n").unwrap();
    std::fs::write(
        store.root.join("caller.ts"),
        "import { util } from './util.ts';\n",
    )
    .unwrap();
    store.index().unwrap();
    let target = |store: &Store| -> (i64, String) {
        store
            .conn
            .query_row(
                "SELECT r.target,d.name FROM relationships r JOIN definitions d ON d.id=r.target WHERE r.kind='import'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    };
    let before = target(&store);
    assert_eq!(before.1, "util.ts");
    let referring: String = store
        .conn
        .query_row(
            "SELECT group_concat(path) FROM files WHERE module_references",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(referring, "caller.ts");
    std::fs::write(
        store.root.join("util.ts"),
        "const a = 1;\nconst b = 2;\nexport function util() {}\n",
    )
    .unwrap();
    store.index().unwrap();
    assert_eq!(target(&store), before);
}

/// Statements that pick definitions by file must use the id range: the view's
/// `file_id` is computed, so filtering on it reads every definition.
#[test]
fn definition_reads_by_name_and_by_file_never_scan() {
    let (_directory, store) = fixture();
    for query in [
        "SELECT d.id FROM definitions d JOIN files f ON d.id BETWEEN f.first_definition AND f.last_definition WHERE f.path='a'",
        "SELECT d.id,f.path FROM definitions d JOIN files f ON f.id=d.file_id WHERE d.name='a'",
        "SELECT d.id,f.path FROM definitions d JOIN files f ON f.id=d.file_id WHERE d.id=5",
        "SELECT owner.id FROM definitions member JOIN files f ON f.id=member.file_id JOIN definitions owner ON owner.id BETWEEN f.first_definition AND f.last_definition WHERE member.id=5",
    ] {
        let plan: Vec<String> = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
            .unwrap()
            .query_map([], |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            !plan.iter().any(|step| step.starts_with("SCAN")),
            "{query}: {plan:#?}"
        );
    }
}
