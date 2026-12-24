mod call_receivers;
mod luau_members;
mod owner_reach;
mod paging_tests;
mod php_owners;

use super::*;
use crate::search::tests::fixture;

mod qualified_owners;

fn sites(store: &Store, text: &str) -> Vec<String> {
    references(store, &reference_query(text).unwrap())
        .unwrap()
        .hits
        .into_iter()
        .map(|hit| {
            let repeats = hit.repeats.map(|n| format!(" x{n}")).unwrap_or_default();
            format!(
                "{}:{} {} {}{repeats}",
                hit.path,
                hit.start_line,
                hit.kind,
                hit.resolution().unwrap_or_default()
            )
        })
        .collect()
}

#[test]
fn refs_lead_with_the_declaration_then_code_imports_and_tests() {
    let (_root, _cache, store) = fixture(&[
        (
            "src/b.rs",
            b"use crate::z::alpha;\nfn b() {\n    alpha(); alpha();\n}\n",
        ),
        (
            "src/z.rs",
            b"pub fn alpha() {}\n#[cfg(test)]\nmod tests {\n    fn t() { super::alpha(); }\n}\n",
        ),
        ("tests/it.rs", b"fn alpha() {}\nfn t() { alpha(); }\n"),
    ]);
    let found = sites(&store, "alpha");
    assert_eq!(found[0], "src/z.rs:1 declaration resolved", "{found:?}");
    assert!(found[1] == "src/b.rs:3 call resolved x2", "{found:?}");
    assert!(found[2].starts_with("src/b.rs:1 declaration"), "{found:?}");
    assert_eq!(
        found[3..]
            .iter()
            .map(|site| site.split(' ').next().unwrap())
            .collect::<Vec<_>>(),
        ["src/z.rs:4", "tests/it.rs:1", "tests/it.rs:2"],
        "{found:?}"
    );
    let set = references(&store, &reference_query("alpha").unwrap()).unwrap();
    assert_eq!(set.coverage["reference_sites"], 7);
    assert_eq!(set.coverage["reference_files"], 3);
    assert_eq!(
        crate::results::result_lines::single_repo_coverage(&set.coverage),
        "indexed 3/3; refs 7 sites in 3 files"
    );
}

#[test]
fn refs_honor_path_language_and_kind_words() {
    let (_root, _cache, store) = fixture(&[
        ("src/b.rs", b"fn b() { alpha(); }\n"),
        ("src/z.rs", b"pub fn alpha() {}\n"),
        ("web/a.ts", b"function alpha() {}\nalpha();\n"),
    ]);
    let paths = |text: &str| -> Vec<String> {
        sites(&store, text)
            .into_iter()
            .map(|site| site.split(' ').next().unwrap().to_owned())
            .collect()
    };
    assert_eq!(paths("alpha file:src/b"), ["src/b.rs:1"]);
    assert_eq!(paths("alpha lang:typescript"), ["web/a.ts:1", "web/a.ts:2"]);
    assert_eq!(
        paths("alpha kind:declaration"),
        ["src/z.rs:1", "web/a.ts:1"]
    );
    assert_eq!(paths("refs:alpha lang:rust kind:call"), ["src/b.rs:1"]);
}

#[test]
fn qualified_refs_keep_sites_owned_by_the_named_type() {
    let (_root, _cache, store) = fixture(&[(
        "src/a.rs",
        b"struct A;\nimpl A {\n    fn go() {}\n}\nstruct B;\nimpl B {\n    fn go() {}\n}\n",
    )]);
    assert_eq!(sites(&store, "A::go"), ["src/a.rs:3 declaration resolved"]);
}

#[test]
fn qualified_refs_apply_the_owner_filter_before_the_result_cap() {
    let (_root, _cache, store) = fixture(&[(
        "src/a.rs",
        b"impl A0 { fn open() {} }\nimpl A1 { fn open() {} }\nimpl A { fn open() {} }\n",
    )]);
    let found = references_with_limit(&store, &reference_query("A::open").unwrap(), 1).unwrap();
    assert_eq!(found.hits.len(), 1, "{found:?}");
    assert_eq!(found.hits[0].start_line, 3);
    assert_eq!(found.coverage["reference_sites"], 1);
    assert!(!found.truncated);
}

#[test]
fn refs_prioritize_declarations_before_the_site_cap() {
    let (_root, _cache, store) =
        fixture(&[("src/a.rs", b"fn caller() { open(); }\nfn open() {}\n")]);
    let found = references_with_limit(&store, &reference_query("open").unwrap(), 1).unwrap();
    assert_eq!(found.hits.len(), 1);
    assert_eq!(found.hits[0].kind.as_ref(), "declaration");
    assert_eq!(found.hits[0].start_line, 2);
    assert!(found.truncated);
    assert_eq!(found.coverage["reference_sites"], 2);
    assert_eq!(found.coverage["reference_files"], 1);
    assert_eq!(
        crate::results::result_lines::single_repo_coverage(&found.coverage),
        "indexed 1/1; refs 2 sites in 1 file; 1 hit omitted, narrow with file:PREFIX, lang:LANG or kind:KIND"
    );
}

#[test]
fn same_line_sites_collapse_only_with_equal_role_and_resolution() {
    let (_root, _cache, store) = fixture(&[(
        "src/a.rs",
        b"fn go() { go(); }\nfn twice() { other::go(); other::go(); }\n",
    )]);
    let found = sites(&store, "go");
    assert_eq!(found[0], "src/a.rs:1 declaration resolved", "{found:?}");
    assert!(found[1].starts_with("src/a.rs:1 call "), "{found:?}");
    assert!(
        found[2].starts_with("src/a.rs:2 call ") && found[2].ends_with(" x2"),
        "{found:?}"
    );
    assert_eq!(found.len(), 3, "{found:?}");
    let set = references(&store, &reference_query("go").unwrap()).unwrap();
    let page = crate::results::compact_hit(
        &set.hits[2],
        std::path::Path::new("/r"),
        None,
        crate::results::HitDetail {
            names: true,
            snippets: false,
        },
    )
    .unwrap();
    assert_eq!(page["repeats"], 2);
    assert!(!page["resolution"].as_str().unwrap().contains('×'));
    let line = crate::results::result_lines::entry_line(
        &crate::results::ResultEntry::LiveSource(set.hits[2].clone()),
        None,
        crate::results::HitDetail {
            names: true,
            snippets: false,
        },
    );
    assert!(line.ends_with("\t×2"), "{line}");
}

#[test]
fn own_index_refs_drops_removed_and_deleted_sites_and_updates_counts() {
    let (root, _cache, store) = fixture(&[
        ("src/def.rs", b"pub struct BuildSupport;\n"),
        (
            "src/keep.rs",
            b"use crate::def::BuildSupport;\nfn a() { let _ = BuildSupport; }\n",
        ),
        (
            "src/remove.rs",
            b"use crate::def::BuildSupport;\npub fn b() { let _ = BuildSupport; }\n",
        ),
        ("src/delete.rs", b"fn c() { let _ = BuildSupport; }\n"),
    ]);
    let initial = references(&store, &reference_query("BuildSupport").unwrap()).unwrap();
    assert_eq!(initial.coverage["reference_files"], 4);

    // Edit and delete files on disk without re-indexing.
    std::fs::write(root.path().join("src/remove.rs"), b"pub fn b() {}\n").unwrap();
    std::fs::remove_file(root.path().join("src/delete.rs")).unwrap();
    let updated_keep =
        b"// shifted\nuse crate::def::BuildSupport;\nfn a() { let _ = BuildSupport; }\n";
    std::fs::write(root.path().join("src/keep.rs"), updated_keep).unwrap();

    let fresh = references(&store, &reference_query("BuildSupport").unwrap()).unwrap();
    assert!(!fresh.truncated, "{:?}", fresh.coverage);
    assert!(fresh.coverage.get("current_source_unsearched").is_none());
    let paths: Vec<&str> = fresh.hits.iter().map(|hit| hit.path.as_ref()).collect();
    assert!(!paths.contains(&"src/remove.rs"), "{paths:?}");
    assert!(!paths.contains(&"src/delete.rs"), "{paths:?}");
    assert_eq!(fresh.coverage["reference_files"], 2, "{:?}", fresh.coverage);
    assert_eq!(fresh.coverage["reference_sites"], 3, "{:?}", fresh.coverage);
    let keep_lines: Vec<usize> = fresh
        .hits
        .iter()
        .filter(|hit| hit.path.as_ref() == "src/keep.rs")
        .map(crate::results::Hit::start_line_usize)
        .collect();
    assert_eq!(keep_lines, [3, 2], "{:?}", fresh.hits);
    let keep_rev = tp_kernel::identity::ContentRevision::of(updated_keep).to_string();
    assert!(
        fresh
            .hits
            .iter()
            .filter(|hit| hit.path.as_ref() == "src/keep.rs")
            .all(|hit| hit.revision() == Some(keep_rev.as_str()) && !hit.differs)
    );
    let id = results::save(&store, fresh).unwrap();
    let shown = crate::source::show(
        &store,
        &format!("{id}:2"),
        &tp_runtime::output::OutputBudget::new(4_000).unwrap(),
    )
    .unwrap();
    let page: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(page["verified"], true, "{page}");
}

#[test]
fn own_index_qualified_refs_flags_changed_files_partial_unless_identifier_removed() {
    let (root, _cache, store) = fixture(&[(
        "src/a.rs",
        b"struct A;\nimpl A {\n    fn go() {}\n}\nstruct B;\nimpl B {\n    fn go() {}\n}\n",
    )]);
    std::fs::write(
        root.path().join("src/a.rs"),
        b"// edited\nstruct A;\nimpl A {\n    fn go() {}\n}\nstruct B;\nimpl B {\n    fn go() {}\n}\n",
    )
    .unwrap();
    let flagged = references(&store, &reference_query("A::go").unwrap()).unwrap();
    assert_eq!(flagged.hits.len(), 1);
    assert!(flagged.hits[0].differs);
    assert!(flagged.truncated);
    assert_eq!(flagged.coverage["current_source_unsearched"], 1);
    assert_eq!(
        flagged.coverage["unsearched_paths"],
        serde_json::json!(["src/a.rs (cross_file_refs)"])
    );

    // Once the identifier itself is removed, stale qualified hits drop cleanly.
    std::fs::write(root.path().join("src/a.rs"), b"struct A;\n").unwrap();
    let cleared = references(&store, &reference_query("A::go").unwrap()).unwrap();
    assert!(cleared.hits.is_empty(), "{:?}", cleared.hits);
    assert!(!cleared.truncated);
    assert_eq!(cleared.coverage["reference_sites"], 0);
    assert_eq!(cleared.coverage["reference_files"], 0);
}

#[test]
fn own_index_refs_reextraction_is_bounded_and_flags_overflow_differs() {
    let files: Vec<(String, &[u8])> = (0..65)
        .map(|index| {
            (
                format!("src/f{index:02}.rs"),
                b"fn use_it() { OldRef(); }\n".as_slice(),
            )
        })
        .collect();
    let borrowed: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(path, bytes)| (path.as_str(), *bytes))
        .collect();
    let (root, _cache, store) = fixture(&borrowed);
    for (path, _) in &files {
        std::fs::write(
            root.path().join(path),
            b"// shifted\nfn use_it() { OldRef(); }\n",
        )
        .unwrap();
    }
    let result = references(&store, &reference_query("OldRef").unwrap()).unwrap();
    assert_eq!(result.hits.len(), 65);
    assert_eq!(result.hits.iter().filter(|hit| hit.differs).count(), 1);
    assert!(result.truncated);
    assert_eq!(
        result.coverage["current_source_recheck"]["unsearched_paths"],
        1
    );
    let sample = result.coverage["unsearched_paths"].as_array().unwrap();
    assert_eq!(sample.len(), 1);
    assert!(
        sample[0].as_str().unwrap().ends_with(" (recheck_cap)"),
        "{sample:?}"
    );
}
