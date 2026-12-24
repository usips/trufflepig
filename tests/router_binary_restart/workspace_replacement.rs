use crate::{
    PrivateRouter, install_binary, private_command, replace_binary, wait_for_exit, wait_for_socket,
};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tp_kernel::{
    identity::{ContentRevision, ResultCursor, ResultHandle},
    path_codec::encode_path,
};
use tp_runtime::{
    daemon_transport::{SOCKET_NAME, running, stop},
    workspace_config::WorkspaceConfig,
};
use tp_test_support::{GitFixture, copied_executable::spawn_copied};

const QUERY: &str = "re:background_tile file:crates/lunatic-client-app/";
const FILE: &str = "crates/lunatic-client-app/src/frame/passes.rs";
const CURRENT: &str = "fn background_tile_worktree() {}\n";
const CALLS_FILE: &str = "worktree_calls.rs";

struct LinkedWorkspace {
    directory: tempfile::TempDir,
    linked: PathBuf,
    config: PathBuf,
    cache: PathBuf,
    owner_cache: PathBuf,
}

impl LinkedWorkspace {
    fn new() -> Self {
        let home = GitFixture::new();
        let root = home.directory.path();
        let linked = root.join("linked");
        let decoy = root.join("decoy");
        for (member, source) in [
            (&home.root, "fn parent_marker() {}\n"),
            (&decoy, "fn background_tile_decoy() {}\n"),
        ] {
            let path = member.join(FILE);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, source).unwrap();
        }
        home.git(&["add", "--", FILE]);
        home.commit("initial fixture");
        home.git(&[
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
        ]);
        fs::write(linked.join(FILE), CURRENT).unwrap();
        fs::write(
            linked.join("outside_filter.rs"),
            "fn background_tile_outside_filter() {}\n",
        )
        .unwrap();
        let config = root.join("workspace.toml");
        fs::write(
            &config,
            "[workspace]\nname='fixture'\n[members.home]\npath='repo'\n[members.decoy]\npath='decoy'\n",
        )
        .unwrap();
        let workspace = WorkspaceConfig::load(&config).unwrap();
        let cache = root.join("c");
        let owner_cache = cache.join("workspace").join(&workspace.id[..24]);
        Self {
            directory: home.directory,
            linked,
            config,
            cache,
            owner_cache,
        }
    }

    fn root(&self) -> &Path {
        self.directory.path()
    }

    fn command(&self, binary: &Path) -> Command {
        let mut command = private_command(self.root(), binary);
        command
            .current_dir(&self.linked)
            .arg("--workspace")
            .arg(&self.config)
            .arg("--cache")
            .arg(&self.cache)
            .args(["--diagnostics", "off"]);
        command
    }

    fn start_coordinator(&self, binary: &Path) -> IndexDaemon {
        IndexDaemon::start(
            self.command(binary).arg("workspace-serve"),
            &self.owner_cache,
        )
    }

    #[track_caller]
    fn run(&self, binary: &Path, words: &[&str]) -> String {
        let mut command = self.command(binary);
        command
            .args(words)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = spawn_copied(&mut command).wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{words:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    #[track_caller]
    fn json(&self, binary: &Path, words: &[&str]) -> Value {
        let rendered = self.run(binary, words);
        serde_json::from_str(&rendered).unwrap_or_else(|error| panic!("{error}: {rendered}"))
    }

    fn after_warming(&self, binary: &Path, words: &[&str]) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let page = self.json(binary, words);
            if page["coverage"][0]["state"] != "warming" {
                return page;
            }
            assert!(
                Instant::now() < deadline,
                "member index did not publish: {page}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for LinkedWorkspace {
    fn drop(&mut self) {
        stop_test_daemon(&self.owner_cache);
        if let Ok(members) = fs::read_dir(self.cache.join("members")) {
            for member in members.flatten() {
                stop_test_daemon(&member.path());
            }
        }
    }
}

fn stop_test_daemon(cache: &Path) {
    let _ = stop(cache);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && running(cache) {
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct IndexDaemon(Child);

impl IndexDaemon {
    fn start(command: &mut Command, cache: &Path) -> Self {
        let mut daemon = Self(spawn_copied(command));
        wait_for_socket(&mut daemon.0, cache);
        daemon
    }

    #[track_caller]
    fn assert_stopped(&mut self, role: &str) {
        let exited = wait_for_exit(&mut self.0, Duration::from_secs(5))
            .unwrap_or_else(|| panic!("the previous {role} did not stop"));
        assert!(exited.success(), "{role} exited with {exited}");
    }
}

impl Drop for IndexDaemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn replaced_coordinator_at_a_different_path_falls_back_to_worktree_source() {
    let workspace = LinkedWorkspace::new();
    let client = Path::new(env!("CARGO_BIN_EXE_trufflepig"));
    let _router = PrivateRouter::start(workspace.root(), client, false);
    let owner = install_binary(workspace.root());
    let _coordinator = workspace.start_coordinator(&owner);
    fs::remove_file(owner).unwrap();

    let rendered = workspace.run(client, &["--format", "lines", "-b", "850", "search", QUERY]);
    assert!(
        rendered.contains("home@linked complete; scope home"),
        "{rendered}"
    );
    assert!(
        rendered.contains("router_fallback router_binary_replaced"),
        "{rendered}"
    );
    let page = workspace.json(client, &["--json", "-b", "1600", "search", QUERY]);
    assert_eq!(page["scope"], "home", "{page}");
    assert_eq!(page["coverage"].as_array().unwrap().len(), 1, "{page}");
    assert_eq!(page["coverage"][0]["worktree"], "linked", "{page}");
    assert_eq!(page["router_fallback"]["coverage"], "complete", "{page}");
    assert_eq!(page["hits"].as_array().unwrap().len(), 1, "{page}");
    let hit = &page["hits"][0];
    assert_eq!(hit["snippet"]["text"], CURRENT.trim(), "{page}");
    let handle = hit["handle"].as_str().unwrap();
    assert!(
        handle.starts_with("read:path:") && rendered.starts_with(handle),
        "{rendered}"
    );
    let shown = workspace.json(client, &["--json", "show", handle]);
    assert_eq!(
        shown["revision"],
        ContentRevision::of(CURRENT.as_bytes()).to_string(),
        "{shown}"
    );
    assert!(shown.to_string().contains(CURRENT.trim()), "{shown}");

    for (format, budget) in [("lines", "850"), ("json", "1600")] {
        let failed = workspace
            .command(client)
            .args(["--format", format, "-b", budget, "map", "missing.rs"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains("workspace_unavailable:"), "{stderr}");
        assert!(stderr.contains("absence=not_proven"), "{stderr}");
        assert!(
            stderr.contains("with `--no-cache` before `map`"),
            "{stderr}"
        );
    }
}

#[test]
fn coordinator_startup_displaces_a_replaced_listener() {
    let workspace = LinkedWorkspace::new();
    let binary = install_binary(workspace.root());
    let mut old = workspace.start_coordinator(&binary);
    replace_binary(&binary);

    // Put the contender directly at the bind step, with the old process already
    // listening. No routed client can retire the old owner for it.
    // A partial request keeps the old listener draining past the startup poll.
    let mut pending = UnixStream::connect(workspace.owner_cache.join(SOCKET_NAME)).unwrap();
    pending.write_all(&1_u32.to_be_bytes()).unwrap();
    let started = Instant::now();
    let mut successor = IndexDaemon(spawn_copied(
        workspace.command(&binary).arg("workspace-serve"),
    ));
    let status = wait_for_exit(&mut old.0, Duration::from_secs(8))
        .expect("the startup contender stopped the old coordinator");
    assert!(status.success(), "old coordinator exited with {status}");
    assert!(started.elapsed() > Duration::from_secs(3));
    wait_for_socket(&mut successor.0, &workspace.owner_cache);
    assert!(successor.0.try_wait().unwrap().is_none());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end subprocess test verifies replaced coordinator recovery across worktrees"
)]
fn current_router_recovers_indexed_worktree_refs_from_a_replaced_coordinator() {
    let workspace = LinkedWorkspace::new();
    fs::write(
        workspace.linked.join(CALLS_FILE),
        "fn worktree_caller() {\n    background_tile_worktree();\n    background_tile_worktree();\n}\n",
    )
    .unwrap();
    let binary = install_binary(workspace.root());
    // Explicit queries of other members require a published index.
    workspace.run(&binary, &["--member", "decoy", "index"]);
    let mut coordinator = workspace.start_coordinator(&binary);
    let decoy_root = workspace.root().join("decoy").canonicalize().unwrap();
    let decoy_key = blake3::hash(encode_path(&decoy_root).as_bytes()).to_hex();
    let decoy_cache = workspace.cache.join("members").join(&decoy_key[..24]);
    let mut decoy = IndexDaemon::start(
        private_command(workspace.root(), &binary)
            .args(["--no-workspace", "--root"])
            .arg(&decoy_root)
            .arg("--cache")
            .arg(&decoy_cache)
            .args(["--diagnostics", "off", "serve"]),
        &decoy_cache,
    );
    replace_binary(&binary);
    let _router = PrivateRouter::start(workspace.root(), &binary, false);

    let first = workspace.after_warming(
        &binary,
        &[
            "--json",
            "-b",
            "3000",
            "-n",
            "1",
            "refs",
            "background_tile_worktree",
        ],
    );
    assert_eq!(first["coverage"].as_array().unwrap().len(), 1, "{first}");
    let coverage = &first["coverage"][0];
    assert_eq!(coverage["member"], "home", "{first}");
    assert_eq!(coverage["worktree"], "linked", "{first}");
    assert_eq!(coverage["state"], "searched", "{first}");
    assert!(
        coverage["generation"]
            .as_u64()
            .is_some_and(|generation| generation > 0),
        "{first}"
    );
    assert_eq!(coverage["partial"], false, "{first}");
    assert_eq!(coverage["reference_sites"], 3, "{first}");
    assert_eq!(coverage["reference_files"], 2, "{first}");
    assert_eq!(first["truncated"], false, "{first}");

    let cursor = first["next"].as_str().expect("indexed refs cursor");
    let first_hits = first["hits"].as_array().unwrap();
    assert_eq!(first_hits.len(), 1, "{first}");
    let more = workspace.json(&binary, &["--json", "-b", "3000", "more", cursor]);
    let more_hits = more["hits"].as_array().unwrap();
    assert_eq!(more_hits.len(), 2, "{more}");
    assert!(more["next"].is_null(), "{more}");
    let result_set = cursor.parse::<ResultCursor>().unwrap().set;
    for (hit, (file, line)) in
        first_hits
            .iter()
            .chain(more_hits)
            .zip([(FILE, 1), (CALLS_FILE, 2), (CALLS_FILE, 3)])
    {
        assert_eq!(hit["member"], "home", "{hit}");
        let path = encode_path(&workspace.linked.join(file));
        assert_eq!(hit["file"], format!("file://{path}"), "{hit}");
        assert_eq!(hit["start_line"], line, "{hit}");
        let handle: ResultHandle = hit["handle"].as_str().unwrap().parse().unwrap();
        assert_eq!(handle.set, result_set, "{hit}");
    }
    let handle = first_hits[0]["handle"].as_str().unwrap();
    let shown = workspace.json(&binary, &["--json", "show", handle]);
    assert_eq!(shown["worktree"], "linked", "{shown}");
    assert_eq!(shown["verified"], true, "{shown}");
    assert_eq!(
        shown["revision"],
        ContentRevision::of(CURRENT.as_bytes()).to_string(),
        "{shown}"
    );

    let search = workspace.run(
        &binary,
        &["--format", "lines", "-b", "1600", "search", QUERY],
    );
    assert!(search.contains(CURRENT.trim()), "{search}");
    assert!(search.contains("home@linked complete"), "{search}");
    assert!(!search.contains("router_fallback"), "{search}");

    coordinator.assert_stopped("coordinator");
    assert!(
        running(&workspace.owner_cache),
        "the successor coordinator answers"
    );

    assert!(
        decoy.0.try_wait().unwrap().is_none(),
        "an unselected daemon stays up"
    );
    let page = workspace.after_warming(
        &binary,
        &[
            "--json",
            "-b",
            "1600",
            "search",
            "sym:background_tile_decoy",
            "in:decoy",
        ],
    );
    assert_eq!(page["coverage"][0]["state"], "searched", "{page}");
    assert_eq!(page["hits"][0]["member"], "decoy", "{page}");
    assert_eq!(page["hits"][0]["name"], "background_tile_decoy", "{page}");
    decoy.assert_stopped("member daemon");
    // The published index answered while the successor was still starting.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !running(&decoy_cache) {
        assert!(
            Instant::now() < deadline,
            "the member daemon has no successor"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
