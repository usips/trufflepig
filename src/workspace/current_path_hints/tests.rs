use super::*;
use crate::cli_errors::ErrorCodeExt as _;
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
};
use tp_runtime::workspace_config::{MemberIdentity, OutputConfig, SemanticConfig};

#[test]
fn owner_hints_check_the_invoking_worktree_for_both_path_spellings() {
    let fixture = crate::workspace::test_fixture::Fixture::git_backed();
    let linked = fixture.worktree("engine", &fixture.root.path().join("linked"));
    fs::write(fixture.root.path().join("engine/parent.rs"), "parent").unwrap();
    fs::write(linked.join("linked.rs"), "linked").unwrap();
    for prefix in ["", "engine/"] {
        for (name, present) in [("parent.rs", false), ("linked.rs", true)] {
            let target = format!("path:{prefix}{name}:1-1");
            let message = fixture
                .run_at(
                    &linked,
                    &["--no-cache", "--member", "pack", "show", &target],
                )
                .unwrap_err()
                .to_string();
            assert!(message.contains("selected member `pack`"), "{message}");
            let hint = format!("--member engine --no-cache --no-daemon show path:{name}:1-1");
            assert_eq!(message.contains(&hint), present, "{target}: {message}");
        }
    }
    let page = fixture
        .run_at(
            &linked,
            &[
                "--no-cache",
                "--member",
                "engine",
                "show",
                "path:linked.rs:1-1",
            ],
        )
        .unwrap();
    let page: serde_json::Value = serde_json::from_str(&page).unwrap();
    assert_eq!(page["lines"][0]["text"], "linked");
}

fn configured(name: &str, root: &Path) -> Member {
    let root = root.canonicalize().unwrap();
    let metadata = fs::metadata(&root).unwrap();
    Member {
        name: name.to_owned(),
        root,
        identity: Some(MemberIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        }),
    }
}

fn config(members: Vec<Member>) -> WorkspaceConfig {
    WorkspaceConfig {
        name: "test-workspace".to_owned(),
        id: "test-workspace".to_owned(),
        path: PathBuf::new(),
        members,
        semantic: SemanticConfig::default(),
        output: OutputConfig::default(),
    }
}

fn missing() -> Error {
    anyhow::anyhow!(coded!(SourceUnavailable, "path missing or unsafe"))
}

fn decorate(config: &WorkspaceConfig, member: &MemberRoot, target: &str, error: Error) -> Error {
    decorate_source_unavailable(
        config,
        member,
        target,
        error,
        &Arguments::default(),
        &QueryDeadline::start(),
    )
}

#[test]
fn suggests_verified_owner_and_excludes_same_named_main_checkout() {
    let directory = tp_test_support::scratch_dir();
    let main_root = directory.path().join("main");
    let worktree_root = directory.path().join("worktree");
    let owner_root = directory.path().join("owner");
    for root in [&main_root, &worktree_root, &owner_root] {
        fs::create_dir_all(root).unwrap();
    }
    fs::write(main_root.join("entity_completions.rs"), "main checkout\n").unwrap();
    fs::write(owner_root.join("entity_completions.rs"), "").unwrap();
    let configured_main = configured("project", &main_root);
    let mut selected = MemberRoot::configured(&configured_main);
    selected.root = worktree_root.canonicalize().unwrap();
    let metadata = fs::metadata(&selected.root).unwrap();
    selected.identity = Some(MemberIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    });
    selected.worktree = Some("feature".to_owned());
    let config = config(vec![configured_main, configured("owner", &owner_root)]);
    let original = missing();
    let result = decorate(&config, &selected, "entity_completions.rs", original);
    let message = result.to_string();

    assert!(message.starts_with("source_unavailable:"));
    assert!(message.contains("selected member `project@feature` root"));
    assert!(message.contains("`--member owner show path:entity_completions.rs`"));
    assert!(!message.contains("--member project"));
    assert!(!message.contains("ws:all"));
    assert!(tp_kernel::coded_error::ErrorCode::SourceUnavailable.is_code_of(&result));
    assert_eq!(
        format!("{result:#}")
            .matches("path missing or unsafe")
            .count(),
        1,
        "the cause is not repeated: {result:#}"
    );
}

#[test]
fn ignores_traversal_handles_symlink_escapes_and_unrelated_errors() {
    let directory = tp_test_support::scratch_dir();
    let selected_root = directory.path().join("selected");
    let other_root = directory.path().join("other");
    let outside_root = directory.path().join("outside");
    fs::create_dir_all(&selected_root).unwrap();
    fs::create_dir_all(other_root.join("nested")).unwrap();
    fs::create_dir_all(&outside_root).unwrap();
    fs::write(outside_root.join("x"), "outside\n").unwrap();
    symlink(outside_root.join("x"), selected_root.join("link")).unwrap();
    symlink(outside_root.join("x"), other_root.join("nested/link")).unwrap();
    let selected_config = configured("selected", &selected_root);
    let config = config(vec![
        selected_config.clone(),
        configured("other", &other_root),
    ]);
    let member = MemberRoot::configured(&selected_config);

    for target in [
        "../outside.rs",
        "path:src/%2e%2e/%2e%2e/outside.rs",
        "resultset:1",
        "read:path:root-digest:file.rs:0-20@revision",
        "cursor:opaque",
        "link",
    ] {
        let original = missing();
        let expected = original.to_string();
        assert_eq!(
            decorate(&config, &member, target, original).to_string(),
            expected,
            "target: {target}"
        );
    }
    let unrelated = anyhow::anyhow!(coded!(InvalidPath, "traversal is unsupported"));
    let expected = unrelated.to_string();
    assert_eq!(
        decorate(&config, &member, "valid.rs", unrelated).to_string(),
        expected
    );
    let expired = QueryDeadline::after(std::time::Duration::ZERO);
    let original = missing();
    let expected = original.to_string();
    assert_eq!(
        decorate_source_unavailable(
            &config,
            &member,
            "valid.rs",
            original,
            &Arguments::default(),
            &expired
        )
        .to_string(),
        expected
    );
    let message = decorate(&config, &member, "nested/link", missing()).to_string();
    assert!(!message.contains("--member other"));
}

#[test]
fn a_leading_member_name_becomes_a_member_read() {
    let directory = tp_test_support::scratch_dir();
    let selected_root = directory.path().join("selected");
    let zed_root = directory.path().join("zed-checkout");
    fs::create_dir_all(&selected_root).unwrap();
    fs::create_dir_all(zed_root.join("crates")).unwrap();
    fs::write(zed_root.join("crates/window.rs"), "fn w() {}\n").unwrap();
    let selected = configured("selected", &selected_root);
    let config = config(vec![selected.clone(), configured("zed", &zed_root)]);
    let member = MemberRoot::configured(&selected);

    let message =
        decorate(&config, &member, "path:zed/crates/window.rs:3-9", missing()).to_string();
    assert!(
        message.contains("use `--member zed show path:crates/window.rs:3-9`"),
        "{message}"
    );
    let absent = decorate(&config, &member, "path:zed/crates/nope.rs", missing()).to_string();
    assert!(!absent.contains("--member zed"), "{absent}");
}
