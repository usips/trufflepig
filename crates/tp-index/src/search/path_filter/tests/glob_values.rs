use super::{LAYOUT, paths};
use crate::search::{Query, search, tests::fixture};

#[test]
fn globs_match_whole_components_from_the_root_or_any_component() {
    let files: &[(&str, &[u8])] = &[
        ("ui/a.ts", b"needle\n"),
        ("ui/a.tsx", b"needle\n"),
        ("ui/deep/b.ts", b"needle\n"),
        ("crates/x/src/bench_one.rs", b"needle\n"),
        ("crates/x/src/bench/two.rs", b"needle\n"),
        ("odd[1].rs", b"needle\n"),
    ];
    for (query, expected) in [
        ("file:ui/*.ts", &["ui/a.ts", "ui/deep/b.ts"][..]),
        ("file:ui/?.ts", &["ui/a.ts"]),
        (
            "file:src/bench*",
            &["crates/x/src/bench/two.rs", "crates/x/src/bench_one.rs"],
        ),
        ("file:crates/*/src/bench", &["crates/x/src/bench/two.rs"]),
        ("file:crates/*/bench/", &["crates/x/src/bench/two.rs"]),
        ("file:odd[1]*", &["odd[1].rs"]),
        ("file:ui/ -file:*.tsx -file:deep", &["ui/a.ts"]),
    ] {
        assert_eq!(
            paths(&format!("re:needle {query}"), files),
            expected,
            "{query}"
        );
        assert_eq!(
            paths(&format!("needle {query}"), files),
            expected,
            "{query}"
        );
    }
}

#[test]
fn regex_with_kind_file_matches_paths() {
    let (_root, cache, store) = fixture(LAYOUT);
    let found = |text: &str| -> Vec<String> {
        search(&store, &Query::parse(text).unwrap(), false, cache.path())
            .unwrap()
            .hits
            .into_iter()
            .map(|hit| format!("{} {}", hit.kind, hit.path))
            .collect()
    };
    assert_eq!(
        found("re:/(host|boundary)\\.rs$ kind:file"),
        [
            "file crates/server/src/script/boundary.rs",
            "file crates/server/src/script/host.rs"
        ]
    );
    assert_eq!(
        found("re:needle kind:file lang:typescript file:web/"),
        ["file web/sdk/needle.ts"]
    );
}
