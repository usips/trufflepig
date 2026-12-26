use super::{HomeIndexPolicy, WorktreeDivergence};
use crate::{
    cli,
    workspace::{
        WorkspaceConfig, cache_path, member_cache,
        member_root::MemberRoot,
        result_cache::WorkspaceResults,
        retrieval,
        test_fixture::{Fixture, git},
    },
};
use serde_json::Value;
use std::{fs, fs::OpenOptions, path::Path, path::PathBuf, time::Duration};
use tp_index::store::Store;
use tp_runtime::query_deadline::QueryDeadline;

mod map_currentness;
mod member_cache_reads;

/// A worktree of `engine` whose cache is only seeded: `lib.rs` edited so
/// `SharedThing` moves down, untracked `only.rs` defining `WorktreeOnlySymbol`,
/// and committed `other.rs` unchanged. Every member is published.
struct SeededWorktree {
    fixture: Fixture,
    _elsewhere: tempfile::TempDir,
    worktree: PathBuf,
}

impl SeededWorktree {
    fn new() -> Self {
        let fixture = Fixture::git_backed();
        let engine = fixture.root.path().join("engine");
        fs::write(engine.join("other.rs"), "pub fn untouched_helper() {}\n").unwrap();
        git(&engine, &["add", "."]);
        git(&engine, &["commit", "-q", "-m", "other"]);
        let engine_cache = fixture.member_cache("engine");
        let mut store = Store::open(&engine, &engine_cache).unwrap();
        store.index().unwrap();
        let elsewhere = tp_test_support::scratch_dir();
        let worktree = fixture.worktree("engine", &elsewhere.path().join("wt-l1"));
        fs::write(
            worktree.join("lib.rs"),
            "// worktree edit\n\npub struct SharedThing { pub worktree_marker: u8 }\n\npub fn added_in_worktree() {}\n",
        )
        .unwrap();
        fs::write(worktree.join("only.rs"), "pub struct WorktreeOnlySymbol;\n").unwrap();
        let seeded = Self {
            fixture,
            _elsewhere: elsewhere,
            worktree,
        };
        let cache = seeded.worktree_cache();
        assert!(
            cache.join("index.sqlite3").is_file(),
            "worktree cache is seeded"
        );
        seeded
    }

    fn worktree_cache(&self) -> PathBuf {
        let config = WorkspaceConfig::load(&self.fixture.config).unwrap();
        let engine = config.members.iter().find(|m| m.name == "engine").unwrap();
        let root = MemberRoot::linked(engine, self.worktree.clone()).unwrap();
        member_cache(&root, Some(self.fixture.cache.path())).unwrap()
    }

    fn hold_writer(&self) -> fs::File {
        let cache = self.worktree_cache();
        let writer = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(cache.join("index.lock"))
            .unwrap();
        writer.lock().unwrap();
        writer
    }

    /// Searches from the worktree as a daemon-backed query that does not wait.
    fn search(&self, words: &[&str]) -> String {
        search_without_waiting(&self.fixture, &self.worktree, words)
    }

    fn search_json(&self, words: &[&str]) -> Value {
        serde_json::from_str(&self.search(words)).unwrap()
    }

    fn show(&self, words: &[&str]) -> anyhow::Result<String> {
        self.fixture.run_at(&self.worktree, words)
    }
}

fn search_without_waiting(fixture: &Fixture, root: &Path, words: &[&str]) -> String {
    let mut args: Vec<String> = [
        "--workspace",
        fixture.config.to_str().unwrap(),
        "--root",
        root.to_str().unwrap(),
        "--cache",
        fixture.cache.path().to_str().unwrap(),
        "--no-daemon",
        "--diagnostics",
        "off",
    ]
    .map(str::to_owned)
    .into();
    args.extend(words.iter().map(|word| (*word).to_owned()));
    let options = cli::parse(&args).unwrap();
    let config = WorkspaceConfig::load(&fixture.config).unwrap();
    let cache = cache_path(&config, Some(fixture.cache.path())).unwrap();
    let deadline = QueryDeadline::start();
    WorkspaceResults::create(&cache, &deadline).unwrap();
    let results = WorkspaceResults::open(&cache, &deadline).unwrap();
    let request = retrieval::WorkspaceQuery {
        config: &config,
        cache: &cache,
        results: &results,
        options: &options,
        context: &cli::request_context(&options).unwrap(),
        deadline,
        policy: HomeIndexPolicy::AwaitDaemon(Duration::ZERO),
    };
    retrieval::search_with_policy(
        &request,
        &mut tp_index::semantic_runtime::SemanticSession::default(),
    )
    .unwrap()
}

fn coverage_line(text: &str) -> &str {
    text.lines()
        .find_map(|line| line.strip_prefix("coverage: "))
        .unwrap_or_else(|| panic!("no coverage line in {text}"))
}

#[test]
fn unpublished_workspace_path_cursor_survives_index_publication() {
    let fixture = Fixture::new();
    let root = fixture.root.path().join("engine");
    let body = (1..=240)
        .map(|line| format!("current_line_{line:03}\n"))
        .collect::<String>();
    fs::write(root.join("long.txt"), body).unwrap();
    let first = fixture.json(
        "engine",
        &["--budget", "350", "show", "path:long.txt:1-240"],
    );
    assert_eq!(first["source"], "current_file", "{first}");
    let cursor = first["next"].as_str().expect("long read must paginate");
    let cache = fixture.member_cache("engine");
    assert!(!cache.join("index.sqlite3").exists());

    let mut store = Store::open(&root, &cache).unwrap();
    store.index().unwrap();
    assert!(store.generation().unwrap() > 0);
    drop(store);
    let continued = fixture.json("engine", &["show", cursor]);
    let offset = cursor.rsplit_once('@').unwrap().1.parse::<u64>().unwrap();
    assert_eq!(continued["source"], "current_file", "{continued}");
    assert_eq!(continued["path"], "long.txt", "{continued}");
    assert_eq!(continued["verified"], false, "{continued}");
    assert_eq!(continued["revision"], first["revision"], "{continued}");
    assert_eq!(continued["start"], offset, "{continued}");
    assert_eq!(continued["end"], first["end"], "{continued}");
    assert!(
        continued["lines"][0]["text"]
            .as_str()
            .unwrap()
            .contains("current_line_")
    );
    let handle = cursor
        .strip_prefix("read:")
        .unwrap()
        .rsplit_once('@')
        .unwrap()
        .0;
    let error = fixture
        .run("engine", &["ctx", handle])
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with("invalid_handle: context requires a live result handle"),
        "{error}"
    );
}

#[test]
fn warming_worktree_answers_from_parent_index_with_exact_footer() {
    let seeded = SeededWorktree::new();
    let text = seeded.search(&["--format", "lines", "search", "SharedThing"]);
    assert_eq!(
        coverage_line(&text),
        "engine@wt-l1 warming → served from engine index (2 files differ); scope home (ws:all adds 2 members)"
    );
    let hit = text.lines().next().unwrap();
    assert!(hit.contains("\tengine/lib.rs:3-3"), "{text}");
    assert!(!hit.ends_with("\tdiffers"), "{text}");
    let page = seeded.search_json(&["search", "SharedThing"]);
    let hits = page["hits"].as_array().unwrap();
    assert!(
        hits.iter().all(|hit| hit["member"] == "engine"),
        "no sibling-member hits: {page}"
    );
    assert_ne!(hits[0]["differs"], true);
    let coverage = &page["coverage"][0];
    assert_eq!(coverage["state"], "parent_fallback");
    assert_eq!(coverage["home_state"], "warming");
    assert_eq!(coverage["served_from"], "engine index");
    assert_eq!(coverage["differs"], 2);
    assert_eq!(coverage["differing_hits"], 0);
    // Exact and plain searches re-evaluate changed files from current bytes.
    let current = seeded.search(&["--format", "lines", "search", "sym:SharedThing"]);
    let hit = current.lines().next().unwrap();
    assert!(hit.contains("\tengine/lib.rs:3-3"), "{current}");
    assert!(!hit.ends_with("\tdiffers"), "{current}");
    let unchanged = seeded.search_json(&["search", "sym:untouched_helper"]);
    assert!(unchanged["hits"][0].get("differs").is_none(), "{unchanged}");
    let status: Value = serde_json::from_str(&seeded.show(&["ws", "status"]).unwrap()).unwrap();
    let engine = status["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|member| member["member"] == "engine")
        .unwrap();
    assert_eq!(engine["seed"]["outcome"], "seeded", "{status}");
}

#[test]
fn parent_answer_reads_worktree_bytes_and_worktree_only_symbols() {
    let seeded = SeededWorktree::new();
    let _writer_lease = seeded.hold_writer();
    let live = seeded.search_json(&["search", "re:worktree_marker"]);
    assert_eq!(live["hits"][0]["member"], "engine", "{live}");
    let only = seeded.search_json(&["search", "sym:WorktreeOnlySymbol"]);
    let hits = only["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{only}");
    assert!(hits[0]["file"].as_str().unwrap().ends_with("/only.rs"));
    let shown: Value =
        serde_json::from_str(&seeded.show(&["show", "sym:WorktreeOnlySymbol"]).unwrap()).unwrap();
    assert_eq!(
        shown["served_from"],
        "engine index; re-extracted in worktree"
    );
    assert_eq!(shown["lines"][0]["text"], "pub struct WorktreeOnlySymbol;");
    let map = seeded.search(&["--format", "lines", "map", "lib.rs"]);
    let added = map.lines().find(|line| line.contains("added_in_worktree"));
    assert!(
        added.is_some_and(|line| !line.ends_with("\tdiffers")),
        "{map}"
    );
    let untracked = seeded.search(&["--format", "lines", "map", "only.rs"]);
    assert!(untracked.contains("\tWorktreeOnlySymbol"), "{untracked}");
    let excluded = seeded.search_json(&["search", "sym:WorktreeOnlySymbol -file:only.rs"]);
    assert!(
        excluded["hits"].as_array().unwrap().is_empty(),
        "worktree re-extraction honors file filters: {excluded}"
    );
    let live = seeded.search(&["--format", "lines", "search", "re:worktree_marker"]);
    assert!(!live.contains("\tdiffers"), "{live}");
    // A worktree-only redefinition joins the parent's definition of the name.
    fs::write(
        seeded.worktree.join("only.rs"),
        "pub struct WorktreeOnlySymbol;\npub fn untouched_helper() {}\n",
    )
    .unwrap();
    let both = seeded.search_json(&["search", "sym:untouched_helper"]);
    let files: Vec<_> = both["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| {
            hit["file"]
                .as_str()
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(files, ["only.rs", "other.rs"], "{both}");
    // `show` agrees with search even though the parent's definition verifies.
    let shown: Value =
        serde_json::from_str(&seeded.show(&["show", "sym:untouched_helper"]).unwrap()).unwrap();
    assert_eq!(shown["path"], "only.rs", "{shown}");
    assert_eq!(shown["definitions"], 2);
}

#[test]
fn plain_identifier_search_reextracts_changed_worktree_definitions() {
    let seeded = SeededWorktree::new();

    let unchanged = seeded.search_json(&["search", "untouched_helper", "in:engine"]);
    let unchanged_hits = unchanged["hits"].as_array().unwrap();
    assert_eq!(unchanged_hits.len(), 1, "{unchanged}");
    assert!(
        unchanged_hits[0]["file"]
            .as_str()
            .unwrap()
            .ends_with("/other.rs"),
        "{unchanged}"
    );
    assert_ne!(unchanged_hits[0]["differs"], true, "{unchanged}");

    let existing = seeded.search_json(&["search", "SharedThing", "in:engine"]);
    let existing_hits = existing["hits"].as_array().unwrap();
    assert_eq!(existing_hits.len(), 1, "{existing}");
    assert_eq!(existing_hits[0]["name"], "SharedThing", "{existing}");

    let concept = seeded.search_json(&["search", "SharedThing struct file:lib.rs", "in:engine"]);
    assert!(!concept["hits"].as_array().unwrap().is_empty(), "{concept}");

    fs::write(
        seeded.worktree.join("lib.rs"),
        "// lexicalneedlemarker\npub struct ReplacementThing;\npub fn added_in_worktree() { let _ = WorktreeOnlySymbol; }\n",
    )
    .unwrap();

    let removed = seeded.search_json(&["search", "SharedThing", "in:engine"]);
    assert!(removed["hits"].as_array().unwrap().is_empty(), "{removed}");

    let added = seeded.search_json(&["search", "ReplacementThing", "in:engine"]);
    let added_hits = added["hits"].as_array().unwrap();
    assert!(
        added_hits
            .iter()
            .any(|hit| hit["name"] == "ReplacementThing"),
        "{added}"
    );
    assert!(
        added_hits
            .iter()
            .all(|hit| hit["file"].as_str().unwrap().ends_with("/lib.rs"))
    );

    let reference = seeded.search_json(&["search", "WorktreeOnlySymbol file:lib.rs", "in:engine"]);
    assert_eq!(
        reference["hits"].as_array().unwrap().len(),
        1,
        "{reference}"
    );
    assert!(
        reference["hits"][0]["file"]
            .as_str()
            .unwrap()
            .ends_with("/lib.rs"),
        "{reference}"
    );
    assert_ne!(reference["hits"][0]["differs"], true, "{reference}");

    let lexical = seeded.search_json(&["search", "lexicalneedlemarker", "in:engine"]);
    let lexical_hits = lexical["hits"].as_array().unwrap();
    assert_eq!(lexical_hits.len(), 1, "{lexical}");
    assert_ne!(lexical_hits[0]["differs"], true, "{lexical}");
    assert!(
        lexical_hits[0]["file"]
            .as_str()
            .unwrap()
            .ends_with("/lib.rs")
    );

    let filename = seeded.search_json(&["search", "lib lang:rust file:lib.rs", "in:engine"]);
    assert!(
        filename["hits"].as_array().is_some_and(|hits| {
            hits.iter().any(|hit| {
                hit["file"].as_str().unwrap().ends_with("/lib.rs") && hit["name"] != "SharedThing"
            })
        }),
        "{filename}"
    );
}

#[test]
fn exact_parent_miss_refreshes_cached_worktree_discovery() {
    let seeded = SeededWorktree::new();
    let _writer_lease = seeded.hold_writer();
    let warm = seeded.search_json(&["search", "sym:SharedThing"]);
    assert_eq!(warm["coverage"][0]["state"], "parent_fallback");
    assert!(seeded.worktree_cache().join("divergence.json").is_file());

    fs::write(
        seeded.worktree.join("fresh.rs"),
        "pub struct FreshWorktreeOnly;\n",
    )
    .unwrap();
    let shown: Value =
        serde_json::from_str(&seeded.show(&["show", "sym:FreshWorktreeOnly"]).unwrap()).unwrap();
    assert_eq!(shown["path"], "fresh.rs", "{shown}");
    assert_eq!(
        shown["served_from"],
        "engine index; re-extracted in worktree"
    );

    let page = seeded.search_json(&["search", "sym:FreshWorktreeOnly", "in:engine"]);
    let hits = page["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{page}");
    assert!(hits[0]["file"].as_str().unwrap().ends_with("/fresh.rs"));
    assert_eq!(page["coverage"][0]["state"], "parent_fallback");
    assert_eq!(page["coverage"][0]["partial"], false);
}

#[test]
fn exact_symbol_reextraction_cap_reports_incomplete_coverage() {
    let seeded = SeededWorktree::new();
    for index in 0..64 {
        fs::write(
            seeded.worktree.join(format!("a{index:03}.rs")),
            "// OnlyAtEnd\n",
        )
        .unwrap();
    }
    fs::write(
        seeded.worktree.join("z-target.rs"),
        "pub struct OnlyAtEnd;\n",
    )
    .unwrap();

    let page = seeded.search_json(&["search", "sym:OnlyAtEnd", "in:engine"]);
    assert!(page["hits"].as_array().unwrap().is_empty(), "{page}");
    assert_eq!(page["truncated"], true, "{page}");
    let coverage = &page["coverage"][0];
    assert_eq!(coverage["state"], "parent_fallback");
    assert_eq!(coverage["partial"], true);
    assert_eq!(coverage["truncated"], true);
    assert_eq!(coverage["unsearched"], 1);
    assert_eq!(
        coverage["issues"]["worktree_reextraction"]["status"],
        "incomplete"
    );
    assert_eq!(
        coverage["issues"]["worktree_reextraction"]["unsearched_paths_exact"],
        true
    );
    assert_eq!(
        coverage["issues"]["unsearched_paths"],
        serde_json::json!(["z-target.rs (recheck_cap)"])
    );
    fs::write(
        seeded.fixture.root.path().join("pack/lib.rs"),
        "pub struct OnlyAtEnd;\n",
    )
    .unwrap();
    let sibling = seeded
        .fixture
        .json("engine", &["search", "sym:OnlyAtEnd", "in:pack"]);
    assert_eq!(sibling["hits"][0]["member"], "pack", "{sibling}");
    let unselected = seeded.search_json(&["search", "sym:OnlyAtEnd"]);
    assert!(
        unselected["hits"].as_array().unwrap().is_empty(),
        "{unselected}"
    );
    assert_eq!(
        unselected["scope"], "home (incomplete; 2 other members outside scope)",
        "an incomplete home fallback must not widen into a sibling result: {unselected}"
    );
    assert_eq!(unselected["absence"], "not_proven");
    let retry = unselected["retry"].as_str().unwrap();
    assert!(retry.contains(seeded.worktree.to_str().unwrap()), "{retry}");
    assert!(retry.ends_with("search 'ws:home sym:OnlyAtEnd'"), "{retry}");
    let lines = seeded.search(&["--format", "lines", "search", "sym:OnlyAtEnd", "in:engine"]);
    assert!(lines.contains("absence=not_proven"), "{lines}");
    assert!(
        lines.contains("search 'sym:OnlyAtEnd in:engine'"),
        "{lines}"
    );
    assert!(
        coverage_line(&lines).contains("partial (1 unsearched: worktree_reextraction) truncated"),
        "{lines}"
    );
}

#[test]
fn worktree_prefilter_skips_unrelated_divergent_files_before_extraction_cap() {
    let seeded = SeededWorktree::new();
    for index in 0..100 {
        fs::write(
            seeded.worktree.join(format!("a{index:03}.rs")),
            "// unrelated branch edit\n",
        )
        .unwrap();
    }
    for index in 0..10 {
        fs::write(
            seeded.worktree.join(format!("b{index:03}.bin")),
            b"\0binary asset",
        )
        .unwrap();
    }
    fs::write(
        seeded.worktree.join("z-target.rs"),
        "pub struct DeepBranchSymbol;\n",
    )
    .unwrap();

    for query in ["sym:DeepBranchSymbol", "DeepBranchSymbol"] {
        let page = seeded.search_json(&["search", query, "in:engine"]);
        let hits = page["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{query}: {page}");
        assert!(hits[0]["file"].as_str().unwrap().ends_with("/z-target.rs"));
        let coverage = &page["coverage"][0];
        assert_eq!(coverage["state"], "parent_fallback", "{query}: {coverage}");
        assert_eq!(coverage["partial"], false, "{query}: {coverage}");
        assert_eq!(coverage["truncated"], false, "{query}: {coverage}");
        assert_eq!(coverage["unsearched"], 0, "{query}: {coverage}");
    }
}

#[test]
fn show_symbol_in_changed_file_returns_worktree_span() {
    let seeded = SeededWorktree::new();
    let _writer_lease = seeded.hold_writer();
    let text = seeded
        .show(&["--format", "lines", "show", "sym:SharedThing"])
        .unwrap();
    assert!(
        text.starts_with(
            "lib.rs (engine) lines 3-3\n3\tpub struct SharedThing { pub worktree_marker: u8 }\n"
        ),
        "{text}"
    );
    assert!(text.contains("verified: true\n"), "{text}");
    assert!(
        text.contains("served_from: engine index; re-extracted in worktree\n"),
        "{text}"
    );
    let unchanged: Value =
        serde_json::from_str(&seeded.show(&["show", "sym:untouched_helper"]).unwrap()).unwrap();
    assert_eq!(unchanged["served_from"], "engine index");
    assert_eq!(unchanged["verified"], true);
}

#[test]
fn show_whole_file_hits_in_changed_file_read_worktree_bytes() {
    let seeded = SeededWorktree::new();
    let _writer_lease = seeded.hold_writer();
    // The index names a file's whole-file module definition by its path.
    for kind in ["kind:file", "kind:module"] {
        let page = seeded.search_json(&["search", "file:lib.rs", kind]);
        let hit = page["hits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|hit| hit["name"] == "lib.rs")
            .unwrap_or_else(|| panic!("no whole-file hit: {page}"));
        assert_eq!(hit["differs"], true, "{page}");
        let handle = hit["handle"].as_str().unwrap();
        let shown: Value = serde_json::from_str(&seeded.show(&["show", handle]).unwrap()).unwrap();
        assert_eq!(
            shown["served_from"],
            "engine index; re-extracted in worktree"
        );
        assert_eq!(shown["verified"], true, "{shown}");
        assert_eq!(shown["lines"][0]["text"], "// worktree edit\n", "{shown}");
    }
}

#[test]
fn parent_view_handles_survive_worktree_publication() {
    let seeded = SeededWorktree::new();
    let handle = |query: &str| -> String {
        seeded.search_json(&["search", query])["hits"][0]["handle"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let changed = handle("SharedThing");
    let unchanged = handle("sym:untouched_helper");
    Store::open(&seeded.worktree, &seeded.worktree_cache())
        .unwrap()
        .index()
        .unwrap();
    let own = seeded.search_json(&["search", "sym:SharedThing"]);
    assert_eq!(own["coverage"][0]["state"], "searched", "{own}");
    let shown: Value = serde_json::from_str(&seeded.show(&["show", &unchanged]).unwrap()).unwrap();
    assert_eq!(shown["served_from"], "engine index");
    assert_eq!(shown["lines"][0]["text"], "pub fn untouched_helper() {}");
    let shown: Value = serde_json::from_str(&seeded.show(&["show", &changed]).unwrap()).unwrap();
    assert_eq!(
        shown["served_from"],
        "engine index; re-extracted in worktree"
    );
    let text = shown["lines"][0]["text"].as_str().unwrap();
    assert!(text.contains("worktree_marker"), "{shown}");
}

#[test]
fn warming_or_unavailable_home_never_widens() {
    let fixture = Fixture::git_backed();
    fixture.publish(&["pack", "upstream"]);
    let elsewhere = tp_test_support::scratch_dir();
    let worktree = fixture.worktree("engine", &elsewhere.path().join("wt-l2"));
    let text = search_without_waiting(
        &fixture,
        &worktree,
        &["--format", "lines", "search", "sym:SharedThing"],
    );
    assert_eq!(
        coverage_line(&text),
        "engine@wt-l2 warming (no parent index); scope home (warming; 2 other members outside scope); absence=not_proven"
    );
    assert!(text.contains("search 'ws:home sym:SharedThing'"), "{text}");
    assert!(text.contains("--no-cache"), "{text}");
    let seeded = SeededWorktree::new();
    fs::write(
        seeded.worktree_cache().join("index.sqlite3"),
        "not a database",
    )
    .unwrap();
    let page = seeded.search_json(&["search", "sym:SharedThing"]);
    assert!(page["hits"].as_array().unwrap().is_empty(), "{page}");
    assert_eq!(
        page["scope"],
        "home (unavailable; 2 other members outside scope)"
    );
    let reason = page["coverage"][0]["reason"].as_str().unwrap();
    assert!(
        !reason.is_empty() && reason.chars().count() <= 121,
        "{reason}"
    );
    let lines = seeded.search(&["--format", "lines", "search", "sym:SharedThing"]);
    assert!(
        coverage_line(&lines).starts_with(&format!("engine@wt-l1 unavailable ({reason}")),
        "{lines}"
    );
}

#[test]
fn divergence_covers_edited_untracked_parent_advanced_and_parent_dirty() {
    let directory = tp_test_support::scratch_dir();
    let parent = directory.path().join("parent");
    fs::create_dir(&parent).unwrap();
    for name in ["edited.rs", "same.rs", "dirty.rs"] {
        fs::write(parent.join(name), format!("// {name}\n")).unwrap();
    }
    git(&parent, &["init", "-q", "-b", "main"]);
    git(&parent, &["add", "."]);
    git(&parent, &["commit", "-q", "-m", "init"]);
    let worktree = directory.path().join("wt");
    let worktree_arg = worktree.to_str().unwrap();
    git(
        &parent,
        &["worktree", "add", "-q", "--detach", worktree_arg],
    );
    fs::write(worktree.join("edited.rs"), "// changed\n").unwrap();
    fs::write(worktree.join("untracked.rs"), "// new\n").unwrap();
    fs::write(parent.join("advanced.rs"), "// parent only\n").unwrap();
    git(&parent, &["add", "advanced.rs"]);
    git(&parent, &["commit", "-q", "-m", "advance"]);
    fs::write(parent.join("dirty.rs"), "// uncommitted\n").unwrap();
    let cache = directory.path().join("cache");
    fs::create_dir(&cache).unwrap();
    let divergence = WorktreeDivergence::load_or_compute(&parent, &worktree, &cache, 1);
    assert!(divergence.complete);
    assert_eq!(
        divergence
            .paths
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["advanced.rs", "dirty.rs", "edited.rs", "untracked.rs"]
    );
    assert!(cache.join("divergence.json").is_file());
    let reused = WorktreeDivergence::load_or_compute(&parent, &worktree, &cache, 1);
    assert_eq!(reused, divergence);
    let not_git = directory.path().join("plain");
    fs::create_dir(&not_git).unwrap();
    assert!(!WorktreeDivergence::load_or_compute(&parent, &not_git, &cache, 1).complete);
}

#[test]
fn parent_view_requires_a_linked_worktree_of_the_member() {
    let seeded = SeededWorktree::new();
    let config = WorkspaceConfig::load(&seeded.fixture.config).unwrap();
    let engine = config.members.iter().find(|m| m.name == "engine").unwrap();
    let unrelated = tp_test_support::scratch_dir();
    git(unrelated.path(), &["init", "-q", "-b", "main"]);
    let mut impostor =
        MemberRoot::linked(engine, unrelated.path().canonicalize().unwrap()).unwrap();
    impostor.is_home = true;
    let cache = member_cache(&impostor, Some(seeded.fixture.cache.path())).unwrap();
    let resolved = super::resolve_home_index(
        &impostor,
        &cache,
        Some(seeded.fixture.cache.path()),
        HomeIndexPolicy::AwaitDaemon(Duration::ZERO),
        &QueryDeadline::start(),
    );
    assert!(
        matches!(resolved, super::HomeIndexSource::Warming { .. }),
        "an unrelated checkout must not read through the member's index"
    );
}

#[test]
fn unextractable_worktree_file_falls_back_to_unverified_parent_bytes() {
    let seeded = SeededWorktree::new();
    let handle = seeded.search_json(&["search", "SharedThing"])["hits"][0]["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::write(
        seeded.worktree.join("lib.rs"),
        b"pub struct SharedThing;\0binary",
    )
    .unwrap();
    for target in [handle.as_str(), "sym:SharedThing"] {
        let shown: Value = serde_json::from_str(&seeded.show(&["show", target]).unwrap()).unwrap();
        assert_eq!(shown["verified"], false, "{shown}");
        assert_eq!(shown["source"], "parent_index");
        assert_eq!(
            shown["served_from"],
            "engine index; worktree file not extractable"
        );
        let text = shown["lines"][0]["text"].as_str().unwrap();
        assert!(text.contains("engine_marker"), "{shown}");
    }
}

#[test]
fn hash_check_catches_changes_git_divergence_misses() {
    let fixture = Fixture::git_backed();
    fixture.publish(&["engine", "pack", "upstream"]);
    // The parent index lags its HEAD: lines move in a commit it has not indexed.
    let engine = fixture.root.path().join("engine");
    fs::write(
        engine.join("lib.rs"),
        "// moved\n\n\npub struct SharedThing { pub engine_marker: u8 }\n",
    )
    .unwrap();
    git(&engine, &["commit", "-q", "-am", "move"]);
    let elsewhere = tp_test_support::scratch_dir();
    let worktree = fixture.worktree("engine", &elsewhere.path().join("wt-l3"));
    let result_cache =
        crate::workspace::hashed_member_cache(&worktree, Some(fixture.cache.path())).unwrap();
    assert!(!result_cache.exists(), "worktree result cache starts cold");
    let text = search_without_waiting(
        &fixture,
        &worktree,
        &["--format", "lines", "search", "SharedThing"],
    );
    assert!(result_cache.is_dir(), "{result_cache:?}");
    let seed =
        tp_index::store::read_seed_outcome(&result_cache).expect("worktree seed is recorded");
    assert_eq!(seed["outcome"], "seeded", "{seed}");
    assert!(
        seed["extraction_rows"]
            .as_u64()
            .is_some_and(|rows| rows > 0),
        "parent extraction facts were copied: {seed}"
    );
    let worktree_store = Store::open(&worktree, &result_cache).unwrap();
    assert_eq!(worktree_store.generation().unwrap(), 0);
    assert!(worktree_store.publication().unwrap().is_none());
    assert!(
        coverage_line(&text)
            .starts_with("engine@wt-l3 warming → served from engine index (1 file differs)"),
        "{text}"
    );
    let hit = text.lines().next().unwrap();
    assert!(hit.contains("\tengine/lib.rs:4-4"), "{text}");
    assert!(!hit.ends_with("\tdiffers"), "{text}");
    let symbol = search_without_waiting(
        &fixture,
        &worktree,
        &["--format", "lines", "search", "sym:SharedThing"],
    );
    assert!(symbol.contains("\tengine/lib.rs:4-4"), "{symbol}");
    assert!(
        coverage_line(&symbol).contains("(1 file differs)"),
        "re-extracted files count as differing: {symbol}"
    );
    let shown: Value = serde_json::from_str(
        &fixture
            .run_at(&worktree, &["show", "sym:SharedThing"])
            .unwrap(),
    )
    .unwrap();
    assert_eq!(shown["lines"][0]["line"], 4, "{shown}");
    // An unstaged edit inside the divergence reuse window is caught by hash too.
    fs::write(worktree.join("lib.rs"), "\npub struct SharedThing;\n").unwrap();
    let edited = search_without_waiting(&fixture, &worktree, &["search", "sym:SharedThing"]);
    let edited: Value = serde_json::from_str(&edited).unwrap();
    assert_eq!(edited["hits"][0]["start_line"], 2, "{edited}");
}

#[test]
fn worktree_hashes_are_bounded_and_cached_per_query() {
    let root = tp_test_support::scratch_dir();
    fs::write(root.path().join("a.rs"), "fn a() {}\n").unwrap();
    let revision = tp_kernel::identity::ContentRevision::of(b"fn a() {}\n").to_string();
    let mut hashes = super::WorktreeHashes::default();
    assert_eq!(
        hashes.check(root.path(), "a.rs", Some(&revision)),
        Some(true)
    );
    let mut hashed = 1;
    while hashes
        .check(root.path(), &format!("missing{hashed}.rs"), None)
        .is_some()
    {
        hashed += 1;
    }
    assert_eq!(hashed, 128, "the budget caps distinct files hashed");
    fs::write(root.path().join("a.rs"), "changed\n").unwrap();
    assert_eq!(
        hashes.check(root.path(), "a.rs", Some(&revision)),
        Some(true),
        "a file is hashed once per query"
    );
}

#[test]
fn linked_worktree_empty_home_does_not_widen_to_sibling_main_checkouts() {
    let seeded = SeededWorktree::new();
    let cache = seeded.worktree_cache();
    let mut store = Store::open(&seeded.worktree, &cache).unwrap();
    store.index().unwrap();
    let mut pack = Store::open(
        &seeded.fixture.root.path().join("pack"),
        &seeded.fixture.member_cache("pack"),
    )
    .unwrap();
    pack.index().unwrap();

    // `pack` defines `pack_marker`; an unscoped worktree query in `engine@wt-l1`
    // must keep 0 home hits instead of silently reading `pack`'s main checkout.
    let regex_page = seeded.search_json(&["search", "re:pack_marker"]);
    assert!(
        regex_page["hits"].as_array().unwrap().is_empty(),
        "{regex_page}"
    );
    assert_eq!(
        regex_page["coverage"].as_array().unwrap().len(),
        1,
        "{regex_page}"
    );
    assert_eq!(regex_page["coverage"][0]["member"], "engine");
    let scope = regex_page["scope"].as_str().unwrap();
    assert!(scope.contains(seeded.worktree.to_str().unwrap()), "{scope}");
    assert!(
        scope.ends_with("search 'ws:all re:pack_marker'`"),
        "{scope}"
    );
    let lines = seeded.search(&["--format", "lines", "search", "re:pack_marker"]);
    assert!(
        coverage_line(&lines).contains("scope home (linked worktree; ws:all searches 2 members)"),
        "{lines}"
    );

    let refs_page = seeded.search_json(&["refs", "pack_marker"]);
    assert!(
        refs_page["hits"].as_array().unwrap().is_empty(),
        "{refs_page}"
    );
    assert_eq!(
        refs_page["coverage"].as_array().unwrap().len(),
        1,
        "{refs_page}"
    );
    assert_eq!(
        refs_page["scope"],
        "home (linked worktree; ws:all searches 2 members): `refs 'ws:all pack_marker'`"
    );

    let explicit = seeded.search_json(&["search", "re:pack_marker ws:all"]);
    assert_eq!(explicit["hits"][0]["member"], "pack", "{explicit}");
    assert!(explicit["scope"].is_null(), "{explicit}");
}

#[test]
fn workspace_refs_parent_fallback_discovers_added_and_drops_removed_sites() {
    let seeded = SeededWorktree::new();
    fs::write(
        seeded.worktree.join("new_use.rs"),
        "fn use_it() { WorktreeRefTarget(); }\n",
    )
    .unwrap();
    fs::write(
        seeded.worktree.join("new_def.rs"),
        "pub fn WorktreeRefTarget() {}\n",
    )
    .unwrap();

    let page = seeded.search_json(&["refs", "WorktreeRefTarget", "in:engine"]);
    let hits = page["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2, "{page}");
    assert!(
        hits[0]["file"].as_str().unwrap().ends_with("/new_def.rs"),
        "declaration leads newly discovered worktree refs: {page}"
    );
    assert!(hits[1]["file"].as_str().unwrap().ends_with("/new_use.rs"));
    assert_eq!(hits[0].get("differs"), None, "{page}");
    let coverage = &page["coverage"][0];
    assert_eq!(coverage["state"], "parent_fallback", "{coverage}");
    assert_eq!(coverage["partial"], false, "{coverage}");
    assert_eq!(coverage["reference_sites"], 2, "{coverage}");
    assert_eq!(coverage["reference_files"], 2, "{coverage}");

    let handle = hits[0]["handle"].as_str().unwrap();
    let shown: Value = serde_json::from_str(&seeded.show(&["show", handle]).unwrap()).unwrap();
    assert_eq!(shown["verified"], true, "{shown}");
    assert!(shown.to_string().contains("WorktreeRefTarget"), "{shown}");

    // Removing the only parent reference drops stale sites cleanly.
    fs::write(seeded.worktree.join("lib.rs"), "pub struct RenamedThing;\n").unwrap();
    let cleared = seeded.search_json(&["refs", "SharedThing", "in:engine"]);
    assert!(cleared["hits"].as_array().unwrap().is_empty(), "{cleared}");
    assert_eq!(cleared["coverage"][0]["reference_sites"], 0, "{cleared}");
    assert_eq!(cleared["coverage"][0]["reference_files"], 0, "{cleared}");
}

#[test]
fn workspace_own_index_refs_preserves_differs_without_double_suffix() {
    let seeded = SeededWorktree::new();
    fs::write(
        seeded.worktree.join("qual.rs"),
        "struct A;\nimpl A {\n    fn go() {}\n}\n",
    )
    .unwrap();
    let cache = seeded.worktree_cache();
    let mut store = Store::open(&seeded.worktree, &cache).unwrap();
    store.index().unwrap();
    drop(store);

    // Edit the qualified target file without re-indexing so own-index recheck flags `differs`.
    fs::write(
        seeded.worktree.join("qual.rs"),
        "// edited\nstruct A;\nimpl A {\n    fn go() {}\n}\n",
    )
    .unwrap();

    let page = seeded.search_json(&["refs", "A::go", "in:engine"]);
    assert_eq!(page["hits"].as_array().unwrap().len(), 1, "{page}");
    assert_eq!(page["hits"][0]["differs"], true, "{page}");
    let coverage = &page["coverage"][0];
    assert_eq!(coverage["state"], "searched", "{coverage}");
    assert_eq!(coverage["partial"], true, "{coverage}");
    assert_eq!(
        coverage["issues"]["unsearched_paths"],
        serde_json::json!(["qual.rs (cross_file_refs)"])
    );

    let lines = seeded.search(&["--format", "lines", "refs", "A::go", "in:engine"]);
    let hit_line = lines.lines().next().unwrap();
    assert!(hit_line.ends_with("\tdiffers"), "{lines}");
    assert!(!hit_line.ends_with("\tdiffers\tdiffers"), "{lines}");
}
