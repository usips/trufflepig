use super::*;

/// Scratch lives under `target/`, so no scratch directory has an enclosing repository.
fn scratch() -> tempfile::TempDir {
    tp_test_support::scratch("tp-implicit-root-")
}

fn repository(path: &Path) -> PathBuf {
    fs::create_dir_all(path.join(".git")).unwrap();
    fs::write(path.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    path.canonicalize().unwrap()
}

fn directory(path: &Path) -> PathBuf {
    fs::create_dir_all(path).unwrap();
    path.canonicalize().unwrap()
}

fn options(words: &[&str]) -> Arguments {
    super::super::parse(
        &words
            .iter()
            .map(|&word| word.to_owned())
            .collect::<Vec<_>>(),
    )
    .unwrap()
}

#[test]
fn a_subdirectory_selects_its_repository() {
    let scratch = scratch();
    let root = repository(&scratch.path().join("repo"));
    let nested = directory(&root.join("crates/one"));
    let selected = select(&mut options(&["search", "x"]), nested.clone()).unwrap();
    assert_eq!(selected, root);
    let explicit = nested.to_str().unwrap();
    let mut explicit = options(&["--root", explicit, "search", "x"]);
    assert_eq!(select(&mut explicit, nested.clone()).unwrap(), nested);
}

#[test]
fn a_linked_worktree_selects_itself_and_a_build_tree_stays_put() {
    let scratch = scratch();
    let root = repository(&scratch.path().join("repo"));
    let worktree = directory(&root.join(".worktrees/lane"));
    fs::write(worktree.join(".git"), "gitdir: elsewhere\n").unwrap();
    let inside = directory(&worktree.join("src"));
    assert_eq!(enclosing_repository(&inside, None), Some(worktree));
    let build = directory(&root.join("target/debug"));
    assert_eq!(enclosing_repository(&build, None), None);
}

#[test]
fn a_home_repository_does_not_claim_directories_below_it() {
    let scratch = scratch();
    let home = repository(&scratch.path().join("home"));
    let notes = directory(&home.join("notes"));
    assert_eq!(enclosing_repository(&notes, Some(&home)), None);
    assert_eq!(enclosing_repository(&home, Some(&home)), Some(home.clone()));
}

#[test]
fn a_directory_of_repositories_is_refused_unless_explicit() {
    let scratch = scratch();
    let umbrella = directory(&scratch.path().join("umbrella"));
    // An empty `.git` directory does not make a repository.
    fs::create_dir(umbrella.join(".git")).unwrap();
    repository(&umbrella.join("one"));
    let search = ["search", "x"];
    assert_eq!(
        select(&mut options(&search), umbrella.clone()).unwrap(),
        umbrella
    );
    repository(&umbrella.join("worktrees/two"));
    let error = select(&mut options(&search), umbrella.clone()).unwrap_err();
    assert!(error.to_string().contains("--root"), "{error:#}");
    let mut show = options(&["show", "path:notes.md"]);
    assert_eq!(select(&mut show, umbrella.clone()).unwrap(), umbrella);
    let mut explicit = options(&["--root", umbrella.to_str().unwrap(), "search", "x"]);
    assert_eq!(select(&mut explicit, umbrella.clone()).unwrap(), umbrella);
}

#[test]
fn a_shown_path_below_the_invocation_directory_is_rebased() {
    let scratch = scratch();
    let root = repository(&scratch.path().join("repo"));
    let nested = directory(&root.join("crates/one"));
    fs::write(root.join("README.md"), "root").unwrap();
    fs::write(nested.join("README.md"), "nested").unwrap();
    fs::write(nested.join("lib.rs"), "fn one() {}").unwrap();
    for (target, expected) in [
        ("path:lib.rs:1-2", "path:crates/one/lib.rs:1-2"),
        ("path:README.md", "path:README.md"),
        ("path:missing.rs", "path:missing.rs"),
    ] {
        let mut options = options(&["show", target]);
        assert_eq!(select(&mut options, nested.clone()).unwrap(), root);
        assert_eq!(options.words[1], expected);
    }
}

#[test]
fn rebasing_probes_decoded_paths_and_encodes_the_joined_name_once() {
    let scratch = scratch();
    let root = repository(&scratch.path().join("repo"));
    let nested = directory(&root.join("dir%20:one"));
    fs::write(root.join("a b"), "root").unwrap();
    fs::write(nested.join("a%20b"), "literal percent").unwrap();
    fs::write(nested.join("a b"), "nested").unwrap();
    fs::write(nested.join("b c"), "encoded space").unwrap();
    let mut paths = options(&["show", "path:a%20b:1-2", "path:a%2520b:2", "path:b%20c:3-4"]);
    assert_eq!(select(&mut paths, nested).unwrap(), root);
    assert_eq!(paths.words[1], "path:a%20b:1-2");
    assert_eq!(paths.words[2], "path:dir%2520%3Aone/a%2520b:2");
    assert_eq!(paths.words[3], "path:dir%2520%3Aone/b%20c:3-4");
}

#[test]
fn a_command_from_a_subdirectory_answers_from_the_repository_index() {
    let scratch = scratch();
    let root = repository(&scratch.path().join("repo"));
    let nested = directory(&root.join("crates/one"));
    fs::write(root.join("lib.rs"), "fn outside_the_subdirectory() {}\n").unwrap();
    fs::write(nested.join("inner.rs"), "fn inside() {}\n").unwrap();
    let cache = scratch.path().join("cache");
    let run = |words: &[&str]| {
        let mut args: Vec<String> = ["--no-workspace", "--no-daemon", "--implicit-root"]
            .map(str::to_owned)
            .into();
        args.extend(["--root".into(), nested.to_str().unwrap().into()]);
        args.extend(["--cache".into(), cache.to_str().unwrap().into()]);
        args.extend(words.iter().map(|&word| word.to_owned()));
        super::super::run(&args).unwrap()
    };
    assert!(run(&["search", "sym:outside_the_subdirectory"]).contains("lib.rs"));
    assert!(run(&["show", "path:inner.rs"]).contains("fn inside"));
    let shown = run(&["show", "path:lib.rs", "path:inner.rs:1-1"]);
    assert!(shown.contains("fn outside_the_subdirectory"));
    assert!(shown.contains("fn inside"));
}
