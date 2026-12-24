//! Random edit sequences, each published incrementally and compared with a
//! rebuild. `TRUFFLEPIG_EDIT_SEEDS=FIRST..LAST` and `TRUFFLEPIG_EDITS=N` widen
//! a run; a failure prints its smallest sequence.
use super::Tree;
use super::canonical_index::index_difference;
use super::edit_model::{Edit, EditGenerator, PathSlot, apply, fitting_tree, simpler};
use super::edit_shrink::shrink;
use crate::store::Store;
use crate::store::scan::{ResolverInput, ScopeRule, TEST_DISABLED_RULE, TEST_UNSTAGED_INPUT};
use rusqlite::Connection;
use std::collections::BTreeSet;
use std::ops::Range;

const DEFAULT_SEEDS: Range<u64> = 0..6;
const DEFAULT_EDITS: usize = 24;

/// Cross-file facts the default seeds must produce; without them the
/// comparison would pass while proving nothing about their resolvers.
const EXPECTED_FACTS: [&str; 12] = [
    "framework_parent_candidate",
    "full candidate list",
    "import",
    "import_candidate",
    "include_candidate",
    "inheritance_issue",
    "php_extends_candidate",
    "php_parent_call_candidate",
    "php_type_candidate",
    "xenforo_addon_requirement_candidate",
    "xenforo_class_extension_candidate",
    "xenforo_class_extension_implementation_candidate",
];

fn record_facts(conn: &Connection, facts: &mut BTreeSet<String>) {
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT kind FROM relationships UNION
             SELECT 'full candidate list' FROM occurrence_facts WHERE json_array_length(candidates)=64",
        )
        .unwrap();
    let rows = statement.query_map([], |row| row.get(0)).unwrap();
    facts.extend(rows.map(Result::unwrap));
}

/// The first difference from a rebuild after any publication of `edits`;
/// `facts` collects what the compared indexes held.
fn first_difference(
    edits: &[Edit],
    trusted_stats: bool,
    facts: &mut BTreeSet<String>,
) -> Option<String> {
    let mut tree = Tree::new(trusted_stats);
    for (step, edit) in edits.iter().chain([&Edit::Publish]).enumerate() {
        if *edit != Edit::Publish {
            apply(&mut tree, *edit);
            continue;
        }
        if let Err(error) = tree.store.index() {
            return Some(format!("step {step}: incremental pass failed: {error:?}"));
        }
        let rebuilt_cache = tree.directory.path().join("rebuilt");
        let mut rebuilt = Store::open(&tree.store.root, &rebuilt_cache).unwrap();
        rebuilt.index().unwrap();
        let difference = index_difference(&tree.store.conn, &rebuilt.conn);
        record_facts(&rebuilt.conn, facts);
        drop(rebuilt);
        std::fs::remove_dir_all(&rebuilt_cache).unwrap();
        if let Some(difference) = difference {
            return Some(format!("step {step}: {difference}"));
        }
    }
    None
}

fn seeds() -> Range<u64> {
    let Ok(range) = std::env::var("TRUFFLEPIG_EDIT_SEEDS") else {
        return DEFAULT_SEEDS;
    };
    let (first, last) = range.split_once("..").expect("FIRST..LAST");
    first.parse().unwrap()..last.parse().unwrap()
}

#[test]
fn random_edits_match_full_rebuilds() {
    let edits =
        std::env::var("TRUFFLEPIG_EDITS").map_or(DEFAULT_EDITS, |edits| edits.parse().unwrap());
    let mut facts = BTreeSet::new();
    for seed in seeds() {
        let trusted_stats = seed % 2 == 0;
        let mut sequence = EditGenerator::new(seed).sequence(edits);
        if seed % 3 == 0 {
            sequence.extend(overfull_name());
        }
        if first_difference(&sequence, trusted_stats, &mut facts).is_none() {
            continue;
        }
        let smallest = shrink(
            sequence,
            |edit| simpler(*edit),
            |edits| first_difference(edits, trusted_stats, &mut facts).is_some(),
        );
        let difference = first_difference(&smallest, trusted_stats, &mut facts);
        panic!(
            "seed {seed} (trusted_stats {trusted_stats}): smallest failing edits: {smallest:#?}\n{}",
            difference.unwrap_or_else(|| "did not fail again".into())
        );
    }
    let missing: Vec<_> = EXPECTED_FACTS
        .iter()
        .filter(|fact| !facts.contains(**fact))
        .collect();
    assert!(missing.is_empty(), "no edit produced {missing:?}");
}

/// One file calls a name that another defines more often than a list keeps; the
/// default seeds seldom make both by chance.
fn overfull_name() -> [Edit; 3] {
    [
        Edit::Write {
            slot: PathSlot::of("src/a.rs"),
            variant: 0,
        },
        Edit::Flood {
            slot: PathSlot::of("src/b.rs"),
            name: 1,
        },
        Edit::Publish,
    ]
}

/// A single edit whose effect on unchanged files only `rule` announces.
fn edit_needing(rule: ScopeRule) -> Edit {
    match rule {
        ScopeRule::PhpSet => Edit::Delete(PathSlot::of("php/Base.php")),
        ScopeRule::ModulePaths => Edit::Delete(PathSlot::of("web/a.ts")),
        ScopeRule::ModuleConfigs => Edit::Delete(PathSlot::of("lua/.luaurc")),
        ScopeRule::RojoProject => Edit::Write {
            slot: PathSlot::of("default.project.json"),
            variant: 2,
        },
    }
}

#[test]
fn every_scope_rule_is_needed() {
    for rule in [
        ScopeRule::PhpSet,
        ScopeRule::ModulePaths,
        ScopeRule::ModuleConfigs,
        ScopeRule::RojoProject,
    ] {
        let mut edits = fitting_tree();
        edits.extend([Edit::Publish, edit_needing(rule)]);
        let difference = || first_difference(&edits, true, &mut BTreeSet::new());
        assert_eq!(difference(), None, "{rule:?} enabled");
        TEST_DISABLED_RULE.set(Some(rule));
        let missed = difference();
        TEST_DISABLED_RULE.set(None);
        assert!(missed.is_some(), "nothing notices the loss of {rule:?}");
    }
}

/// The rebuild stages everything; only the compared index lacks one input.
#[test]
fn every_staged_occurrence_kind_is_needed() {
    for input in [
        ResolverInput::ModulePath,
        ResolverInput::PhpType,
        ResolverInput::PhpImport,
        ResolverInput::PhpParentCall,
    ] {
        let mut tree = Tree::new(true);
        for edit in fitting_tree() {
            apply(&mut tree, edit);
        }
        // The fitting tree has no `use` line that names a class of another file.
        apply(
            &mut tree,
            Edit::Write {
                slot: PathSlot::of("php/Child.php"),
                variant: 1,
            },
        );
        let mut rebuilt =
            Store::open(&tree.store.root, &tree.directory.path().join("full")).unwrap();
        rebuilt.index().unwrap();
        TEST_UNSTAGED_INPUT.set(Some(input));
        let indexed = tree.store.index();
        TEST_UNSTAGED_INPUT.set(None);
        let noticed =
            indexed.is_err() || index_difference(&tree.store.conn, &rebuilt.conn).is_some();
        assert!(noticed, "nothing notices the loss of {input:?}");
        // The next complete pass must not depend on what that one missed.
        tree.store
            .conn
            .execute(
                "UPDATE meta SET value='stale' WHERE key='rows_contract'",
                [],
            )
            .unwrap();
        tree.write("extra.rs", "pub fn extra() {}\n");
        tree.store.index().unwrap();
        rebuilt.index().unwrap();
        assert_eq!(index_difference(&tree.store.conn, &rebuilt.conn), None);
    }
}
