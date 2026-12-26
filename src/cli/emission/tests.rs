use super::{execute, fallback_options};
use std::{fs, path::Path};

#[test]
fn rejected_path_read_leaves_the_selected_cache_empty() {
    let scratch = tp_test_support::scratch_dir();
    let root = scratch.path().join("root");
    let cache = scratch.path().join("cache");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&cache).unwrap();
    let args = [
        "--root",
        root.to_str().unwrap(),
        "--cache",
        cache.to_str().unwrap(),
        "--no-workspace",
        "--no-cache",
        "show",
        "--path",
        "file.rs",
    ]
    .map(str::to_owned);
    let mut stderr = Vec::new();
    assert_eq!(execute(&args, &mut Vec::new(), &mut stderr), 2);
    let message = String::from_utf8(stderr).unwrap();
    assert!(message.contains("--no-workspace --no-cache show path:file.rs"));
    assert_eq!(fs::read_dir(cache).unwrap().count(), 0);
}

#[test]
fn rejected_commands_keep_their_workspace_selection_until_the_separator() {
    for args in [
        &["--workspace", "config.toml", "--member=engine"][..],
        &["--workspace=config.toml", "--member", "engine"],
    ] {
        let mut words: Vec<_> = args.iter().copied().map(str::to_owned).collect();
        words.extend(["--unknown", "--", "--no-workspace", "--no-cache"].map(str::to_owned));
        let options = fallback_options(&words);
        assert_eq!(options.workspace.as_deref(), Some(Path::new("config.toml")));
        assert_eq!(options.member.as_deref(), Some("engine"));
        assert!(!options.no_workspace);
        assert!(!options.no_cache);
    }
    let standalone = fallback_options(&["--no-workspace", "--unknown"].map(str::to_owned));
    assert!(standalone.no_workspace);
    let incomplete = fallback_options(&["--workspace", "--", "config.toml"].map(str::to_owned));
    assert!(incomplete.no_cache);
    assert!(incomplete.workspace.is_none());
}
