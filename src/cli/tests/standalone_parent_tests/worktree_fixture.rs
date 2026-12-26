use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const CHILD_CASE: &str = "TRUFFLEPIG_STANDALONE_PARENT_CASE";

pub(super) struct WorktreeFixture {
    pub(super) scratch: tempfile::TempDir,
    pub(super) main: PathBuf,
    pub(super) worktree: PathBuf,
    pub(super) main_cache: PathBuf,
    pub(super) child_cache: PathBuf,
    pub(super) parent_generation: i64,
}

impl WorktreeFixture {
    pub(super) fn new() -> Result<Self> {
        let scratch = tp_test_support::scratch("standalone-parent-");
        let main = scratch.path().join("main");
        let worktree = scratch.path().join("linked-worktree");
        fs::create_dir_all(main.join("src"))?;
        fs::write(
            main.join("src/lib.rs"),
            "pub struct SharedThing;\npub fn parent_only_helper() {}\n",
        )?;
        git(&main, &["init", "--quiet", "--initial-branch=main"])?;
        git(&main, &["config", "user.name", "Trufflepig Test"])?;
        git(
            &main,
            &["config", "user.email", "trufflepig-test@example.invalid"],
        )?;
        git(&main, &["add", "."])?;
        git(&main, &["commit", "--quiet", "-m", "initial fixture"])?;

        let main_cache = crate::cli::cache_path(&main, None)?;
        let mut parent = tp_index::store::Store::open(&main, &main_cache)?;
        parent.index()?;
        let parent_generation = parent.generation()?;
        drop(parent);

        git(
            &main,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                worktree.to_str().context("fixture path is not UTF-8")?,
            ],
        )?;
        fs::write(
            worktree.join("src/lib.rs"),
            "pub struct SharedThing { pub worktree_marker: u8 }\npub fn worktree_only_helper() {}\npub struct WorktreeOnlySymbol;\n",
        )?;
        fs::write(
            worktree.join("src/only.rs"),
            "pub struct WorktreeOnlySymbol;\n",
        )?;
        let long_source = (1..=240)
            .map(|line| {
                format!(
                    "child_current_line_{line:03} alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango uniform victor whiskey xray yankee zulu\n"
                )
            })
            .collect::<String>();
        fs::write(worktree.join("src/long.txt"), long_source)?;

        let child_cache = crate::cli::cache_path(&worktree, None)?;
        ensure!(
            !child_cache.join("index.sqlite3").exists(),
            "fixture child cache must start unpublished"
        );
        Ok(Self {
            scratch,
            main,
            worktree,
            main_cache,
            child_cache,
            parent_generation,
        })
    }

    pub(super) fn assert_child_unpublished(&self) {
        assert!(
            !self.child_cache.join("index.sqlite3").exists(),
            "standalone reads must not publish the child index"
        );
    }

    pub(super) fn current_parent_generation(&self) -> Result<i64> {
        Ok(tp_index::store::Store::open_read(
            &self.main,
            &self.main_cache,
            tp_runtime::query_deadline::QueryDeadline::start(),
        )?
        .generation()?)
    }
}

pub(super) fn invoke(
    root: &Path,
    cache: &Path,
    words: &[&str],
    extra: &[String],
) -> Result<String> {
    let words = words.iter().map(|word| (*word).to_owned()).collect();
    invoke_owned(root, cache, words, extra)
}

pub(super) fn invoke_owned(
    root: &Path,
    cache: &Path,
    words: Vec<String>,
    extra: &[String],
) -> Result<String> {
    let mut args = vec![
        "--root".into(),
        root.display().to_string(),
        "--format".into(),
        "json".into(),
        "--diagnostics".into(),
        "off".into(),
    ];
    args.extend(extra.iter().cloned());
    args.extend(words);
    let options = crate::cli::parse(&args)?;
    let resolved_cache = crate::cli::cache_path(root, options.cache.as_deref())?;
    ensure!(
        resolved_cache == cache,
        "test helper cache differs from parsed CLI cache"
    );
    crate::cli::local(root, &resolved_cache, &options, true)
}

pub(super) fn json(value: impl AsRef<str>) -> Result<Value> {
    Ok(serde_json::from_str(value.as_ref())?)
}

pub(super) fn stateless_cursor_parts(cursor: &str) -> Result<(&str, &str, usize)> {
    let body = cursor
        .strip_prefix("read:")
        .context("stateless continuation must start with read:")?;
    let (span_revision, offset) = body
        .rsplit_once('@')
        .context("stateless continuation has no byte offset")?;
    let (span, revision) = span_revision
        .rsplit_once('@')
        .context("stateless continuation has no source revision")?;
    Ok((span, revision, offset.parse()?))
}

pub(super) fn path_cursor_span(root: &Path, start: &Value, end: &Value) -> Result<String> {
    let canonical_root = root.canonicalize()?;
    let root_digest = blake3::hash(canonical_root.as_os_str().as_bytes()).to_hex();
    Ok(format!(
        "path:{root_digest}:src/long.txt:{}-{}",
        start.as_u64().context("path read has no start byte")?,
        end.as_u64().context("path read has no end byte")?,
    ))
}

pub(super) fn saved_generation(root: &Path, cache: &Path, handle: &str) -> Result<i64> {
    let parsed: tp_kernel::identity::ResultHandle = handle.parse()?;
    let store = tp_index::store::Store::unpublished(root, cache)?;
    Ok(tp_index::results::load_entries(&store, &parsed.set.to_string())?.generation)
}

pub(super) fn assert_unpublished_index(root: &Path, cache: &Path) -> Result<()> {
    let index = cache.join("index.sqlite3");
    ensure!(
        index.is_file(),
        "reconcile attempt should initialize the index schema"
    );
    let connection =
        rusqlite::Connection::open_with_flags(&index, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let generation: String =
        connection.query_row("SELECT value FROM meta WHERE key='generation'", [], |row| {
            row.get(0)
        })?;
    ensure!(
        generation == "0",
        "held lease published generation {generation}"
    );
    let publication_count: i64 =
        connection.query_row("SELECT count(*) FROM publication_windows", [], |row| {
            row.get(0)
        })?;
    ensure!(
        publication_count == 0,
        "held lease wrote publication records"
    );

    let error = match tp_index::store::Store::open_read(
        root,
        cache,
        tp_runtime::query_deadline::QueryDeadline::start(),
    ) {
        Ok(_) => anyhow::bail!("generation-zero index must be warming"),
        Err(error) => error,
    };
    ensure!(tp_index::store::is_index_warming(&error), "{error:#}");
    Ok(())
}

pub(super) fn git(root: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()?;
    ensure!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

pub(super) fn in_isolated_child(case: &str) -> Result<bool> {
    if std::env::var(CHILD_CASE).as_deref() == Ok(case) {
        return Ok(true);
    }

    let directory = tp_test_support::scratch("standalone-parent-process-");
    let paths = [
        "home", "cache", "config", "data", "runtime", "system", "spool", "tmp",
    ]
    .map(|name| directory.path().join(name));
    for path in &paths {
        fs::create_dir_all(path)?;
    }
    fs::set_permissions(&paths[4], fs::Permissions::from_mode(0o700))?;

    let test_name = format!("cli::tests::standalone_parent_tests::{case}");
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            test_name.as_str(),
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_CASE, case)
        .env_remove("TRUFFLEPIG_SESSION")
        .env_remove("TRUFFLEPIG_REQUEST_ID")
        .env("HOME", &paths[0])
        .env("XDG_CACHE_HOME", &paths[1])
        .env("XDG_CONFIG_HOME", &paths[2])
        .env("XDG_DATA_HOME", &paths[3])
        .env("XDG_RUNTIME_DIR", &paths[4])
        .env("TRUFFLEPIG_SYSTEM_DIR", &paths[5])
        .env("TRUFFLEPIG_SPOOL_DIR", &paths[6])
        .env("TMPDIR", &paths[7])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(90);
    let timed_out = loop {
        if child.try_wait()?.is_some() {
            break false;
        }
        if Instant::now() >= deadline {
            child.kill()?;
            break true;
        }
        thread::sleep(Duration::from_millis(10));
    };
    let output = child.wait_with_output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    println!("{stdout}{stderr}");
    ensure!(!timed_out, "standalone parent fixture exceeded 90 seconds");
    ensure!(
        output.status.success(),
        "standalone parent fixture failed: {stdout}{stderr}"
    );
    ensure!(
        stdout.contains("running 1 test") && stdout.contains("1 passed; 0 failed; 0 ignored"),
        "child must execute the requested test: {stdout}"
    );
    Ok(false)
}
