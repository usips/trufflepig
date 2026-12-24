//! Read-only Git plumbing with bounded subprocess lifetime and output.

mod checkout_files;
mod git_command_failure;
mod git_resource_limits;
pub use checkout_files::recorded_common_dir;

use crate::{
    process_capture::{self, CaptureError},
    query_deadline::QueryDeadline,
    runtime_error::{Result, RuntimeContext, RuntimeError},
};
pub use git_command_failure::GitCommandFailed;
pub use git_resource_limits::{ResourceLimitExceeded, is_resource_limited};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tp_kernel::identity::GitOid;

pub const MAX_BLOB_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug)]
pub struct GitRepository {
    pub root: PathBuf,
    pub common_dir: PathBuf,
    /// Repository-relative root, empty at repository root, otherwise ending in `/`.
    pub root_prefix: String,
}

/// Canonical Git common directory of `directory`'s repository or worktree.
/// Runs only `rev-parse`, without the history version gate.
pub fn common_dir(directory: &Path) -> Result<PathBuf> {
    common_dir_bounded(directory, COMMAND_TIMEOUT)
}

/// Common-directory discovery sharing the caller's Git subprocess budget.
pub fn common_dir_bounded(directory: &Path, timeout: Duration) -> Result<PathBuf> {
    output_path(run_bounded(
        directory,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        timeout,
    )?)?
    .canonicalize()
    .context("canonicalize Git common directory")
}

/// Runs one read-only plumbing command in `directory`, killed after `timeout`.
pub fn run_bounded(directory: &Path, args: &[&str], timeout: Duration) -> Result<Vec<u8>> {
    let arguments: Vec<_> = args.iter().map(OsStr::new).collect();
    execute_bounded(directory, &arguments, None, timeout, GitPolicy::Bounded)
}

/// A complete scan refuses Git warnings that may describe skipped objects.
pub fn run_bounded_strict(directory: &Path, args: &[&str], timeout: Duration) -> Result<Vec<u8>> {
    let arguments: Vec<_> = args.iter().map(OsStr::new).collect();
    execute_bounded(
        directory,
        &arguments,
        None,
        timeout,
        GitPolicy::CompleteScan,
    )
}

impl GitRepository {
    pub fn discover(root: &Path) -> Result<Self> {
        let root = root.canonicalize().context("canonicalize history root")?;
        let version = execute(&root, &["version"], None)?;
        let version = std::str::from_utf8(&version)?
            .split_whitespace()
            .nth(2)
            .unwrap_or("");
        let mut parts = version.split('.');
        let major: u32 = parts.next().unwrap_or("").parse()?;
        let minor: u32 = parts.next().unwrap_or("").parse()?;
        if (major, minor) < (2, 55) {
            return Err(RuntimeError::msg("history requires Git 2.55 or newer"));
        }
        let top = output_path(execute(&root, &["rev-parse", "--show-toplevel"], None)?)?;
        let common_dir = output_path(execute(
            &root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            None,
        )?)?
        .canonicalize()?;
        let prefix = root
            .strip_prefix(&top)
            .context("history root is outside repository")?;
        let mut root_prefix = prefix
            .to_str()
            .context("history root requires UTF-8")?
            .to_owned();
        if !root_prefix.is_empty() {
            root_prefix.push('/');
        }
        let repository = Self {
            root: top,
            common_dir,
            root_prefix,
        };
        if repository.common_dir.join("info/grafts").exists() {
            return Err(RuntimeError::msg("history does not support grafts"));
        }
        if !repository
            .run(&["for-each-ref", "--format=%(refname)", "refs/replace/"])?
            .is_empty()
        {
            return Err(RuntimeError::msg(
                "history does not support replacement refs",
            ));
        }
        Ok(repository)
    }

    pub fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        execute(&self.root, args, None)
    }

    pub fn tree_entry(&self, commit: &GitOid, root_relative: &Path) -> Result<Vec<u8>> {
        if root_relative.as_os_str().is_empty()
            || !root_relative
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(RuntimeError::msg("target must be a confined relative path"));
        }
        let path = Path::new(&self.root_prefix).join(root_relative);
        let commit_hex = commit.to_hex();
        execute_os(
            &self.root,
            &[
                OsStr::new("ls-tree"),
                OsStr::new("-z"),
                OsStr::new(commit_hex.as_str()),
                OsStr::new("--"),
                path.as_os_str(),
            ],
            None,
        )
    }

    pub fn run_with_input(&self, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
        if input.len() > MAX_BLOB_BYTES {
            return Err(ResourceLimitExceeded("Git input exceeds blob resource limit").into());
        }
        execute(&self.root, args, Some(input))
    }

    pub fn resolve(&self, revision: &str) -> Result<GitOid> {
        if revision.is_empty() || revision.starts_with('-') {
            return Err(RuntimeError::msg("invalid revision"));
        }
        let expression = format!("{revision}^{{commit}}");
        let output = self.run(&["rev-parse", "--verify", "--end-of-options", &expression])?;
        Ok(GitOid::parse(std::str::from_utf8(&output)?.trim_end())?)
    }

    pub fn blob(&self, oid: &GitOid) -> Result<Vec<u8>> {
        read_blob(&self.common_dir, oid.to_hex().as_str())
    }

    pub fn repository_path(&self, path: &str) -> Result<String> {
        if path.is_empty()
            || !Path::new(path)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(RuntimeError::msg(
                "target must be a relative path without traversal",
            ));
        }
        Ok(format!("{}{path}", self.root_prefix))
    }

    #[cfg(test)]
    pub fn scoped_path<'a>(&self, path: &'a str) -> Option<&'a str> {
        path.strip_prefix(&self.root_prefix)
    }
}

/// Read an existing blob by exact object identity; never fetch or archive it.
pub fn read_blob(repository: &Path, blob: &str) -> Result<Vec<u8>> {
    let oid = GitOid::parse(blob)?;
    let oid_hex = oid.to_hex();
    let size = execute(repository, &["cat-file", "-s", oid_hex.as_str()], None)
        .context("historical blob unavailable")?;
    let size: usize = std::str::from_utf8(&size)?.trim_end().parse()?;
    if size > MAX_BLOB_BYTES {
        return Err(ResourceLimitExceeded("historical blob exceeds 2 MiB resource limit").into());
    }
    let contents = execute(repository, &["cat-file", "blob", oid_hex.as_str()], None)
        .context("historical blob unavailable")?;
    if contents.len() != size {
        return Err(RuntimeError::msg(
            "historical blob size changed during read",
        ));
    }
    let actual = execute(
        repository,
        &["hash-object", "--stdin", "--no-filters"],
        Some(&contents),
    )?;
    if std::str::from_utf8(&actual)?.trim_end() != oid_hex.as_str() {
        return Err(RuntimeError::msg(
            "historical blob identity verification failed",
        ));
    }
    Ok(contents)
}

fn output_path(bytes: Vec<u8>) -> Result<PathBuf> {
    let mut bytes = bytes;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    Ok(PathBuf::from(OsString::from_vec(bytes)))
}

fn execute(directory: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let arguments: Vec<_> = args.iter().map(OsStr::new).collect();
    execute_os(directory, &arguments, input)
}

fn execute_os(directory: &Path, args: &[&OsStr], input: Option<&[u8]>) -> Result<Vec<u8>> {
    execute_bounded(directory, args, input, COMMAND_TIMEOUT, GitPolicy::History)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum GitPolicy {
    History,
    Bounded,
    CompleteScan,
}

fn execute_bounded(
    directory: &Path,
    args: &[&OsStr],
    input: Option<&[u8]>,
    timeout: Duration,
    policy: GitPolicy,
) -> Result<Vec<u8>> {
    execute_with_program(directory, args, input, timeout, policy, OsStr::new("git"))
}

#[expect(
    clippy::too_many_lines,
    reason = "single security-hardened Git plumbing command builder"
)]
fn execute_with_program(
    directory: &Path,
    args: &[&OsStr],
    input: Option<&[u8]>,
    timeout: Duration,
    policy: GitPolicy,
    program: &OsStr,
) -> Result<Vec<u8>> {
    let explicit_git_dir = args.first() == Some(&OsStr::new("--git-dir=."));
    let args = if explicit_git_dir { &args[1..] } else { args };
    let name = args.first().and_then(|name| name.to_str()).unwrap_or("");
    if !matches!(
        name,
        "version"
            | "rev-parse"
            | "symbolic-ref"
            | "rev-list"
            | "for-each-ref"
            | "cat-file"
            | "hash-object"
            | "ls-tree"
            | "diff-tree"
            | "diff"
            | "show"
            | "log"
            | "blame"
            | "ls-files"
            | "status"
            | "check-ignore"
            | "config"
    ) {
        return Err(RuntimeError::msg("unsupported Git plumbing command"));
    }
    if name == "hash-object" && args.contains(&OsStr::new("-w")) {
        return Err(RuntimeError::msg("Git object writes are forbidden"));
    }
    if name == "config"
        && args
            != [
                OsStr::new("config"),
                OsStr::new("--null"),
                OsStr::new("--name-only"),
                OsStr::new("--list"),
            ]
        && args
            != [
                OsStr::new("config"),
                OsStr::new("--null"),
                OsStr::new("--get-regexp"),
                OsStr::new("^(remote\\.origin\\.url|core\\.repositoryformatversion)$"),
            ]
    {
        return Err(RuntimeError::msg(
            "only read-only Git configuration enumeration is permitted",
        ));
    }
    if name == "symbolic-ref"
        && args
            != [
                OsStr::new("symbolic-ref"),
                OsStr::new("-q"),
                OsStr::new("HEAD"),
            ]
    {
        return Err(RuntimeError::msg(
            "only read-only symbolic HEAD resolution is permitted",
        ));
    }
    let filter_overrides = if name == "blame" {
        filter_overrides(directory)?
    } else {
        Vec::new()
    };
    let mut command = Command::new(program);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") && key != "GIT_CEILING_DIRECTORIES" {
            command.env_remove(key);
        }
    }
    command.current_dir(directory);
    // Git 2.43 lacks the global switch. Protocol denial prevents a compatible
    // bounded probe from fetching objects; version-gated history keeps it.
    if policy == GitPolicy::History {
        command.arg("--no-lazy-fetch");
    }
    command
        .args([
            "--no-pager",
            "--no-optional-locks",
            "--no-replace-objects",
            "--literal-pathspecs",
        ])
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "log.showSignature=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "credential.helper=",
            "-c",
            "protocol.allow=never",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "-c",
            "submodule.recurse=false",
        ])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_PAGER", "cat")
        .env("LC_ALL", "C");
    if explicit_git_dir {
        command.arg("--git-dir=.");
    }
    command.arg(name);
    command.env("GIT_CONFIG_COUNT", filter_overrides.len().to_string());
    for (index, (key, value)) in filter_overrides.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    if matches!(name, "diff" | "diff-tree" | "show" | "log") {
        command.args(["--no-ext-diff", "--no-textconv"]);
    }
    if name == "blame" {
        command.arg("--no-textconv");
    }
    command.args(&args[1..]);
    collect_process(
        command,
        input,
        timeout,
        MAX_OUTPUT_BYTES,
        policy == GitPolicy::CompleteScan,
    )
}

// Git's supplied-buffer blame calls convert_to_git even with --no-textconv.
// Config keys stay native bytes; environment overrides avoid parsing subsection names.
fn filter_overrides(directory: &Path) -> Result<Vec<(OsString, &'static str)>> {
    let names = execute(
        directory,
        &["config", "--null", "--name-only", "--list"],
        None,
    )?;
    let filters: std::collections::BTreeSet<_> = names
        .split(|&byte| byte == 0)
        .filter_map(|name| {
            name.starts_with(b"filter.")
                .then_some(name)
                .and_then(|name| name.rsplitn(2, |&byte| byte == b'.').nth(1))
        })
        .collect();
    if filters.len() > 1024 || filters.iter().any(|name| name.len() > 4096) {
        return Err(
            ResourceLimitExceeded("Git filter configuration exceeds resource limit").into(),
        );
    }
    let mut overrides = Vec::with_capacity(filters.len() * 3);
    for name in filters {
        for (suffix, value) in [
            (b".clean".as_slice(), ""),
            (b".process".as_slice(), ""),
            (b".required".as_slice(), "false"),
        ] {
            let mut key = Vec::with_capacity(name.len() + suffix.len());
            key.extend_from_slice(name);
            key.extend_from_slice(suffix);
            overrides.push((OsString::from_vec(key), value));
        }
    }
    Ok(overrides)
}

fn collect_process(
    mut command: Command,
    input: Option<&[u8]>,
    timeout: Duration,
    limit: usize,
    strict: bool,
) -> Result<Vec<u8>> {
    let captured =
        process_capture::capture(&mut command, input, &QueryDeadline::after(timeout), limit)
            .map_err(|error| match error {
                CaptureError::Spawn(source) => {
                    RuntimeError::from(source).context("start Git plumbing")
                }
                CaptureError::MissingPipe("stdout") => RuntimeError::msg("Git stdout unavailable"),
                CaptureError::MissingPipe("stderr") => RuntimeError::msg("Git stderr unavailable"),
                CaptureError::MissingPipe(_) => RuntimeError::msg("Git stdin unavailable"),
                CaptureError::ConfigurePipe(source) => {
                    RuntimeError::from(source).context("configure Git pipe")
                }
                CaptureError::Io(source) => RuntimeError::from(source),
                CaptureError::TimedOut => RuntimeError::msg("Git plumbing timed out"),
                CaptureError::OutputLimit => {
                    ResourceLimitExceeded("Git output exceeds resource limit").into()
                }
            })?;
    if !captured.status.success() {
        return Err(GitCommandFailed::new(
            captured.status.code(),
            String::from_utf8_lossy(&captured.stderr[..captured.stderr.len().min(2048)])
                .into_owned(),
        )
        .into());
    }
    if strict && !captured.stderr.is_empty() {
        return Err(RuntimeError::msg(format!(
            "Git plumbing warning prevents a complete scan: {}",
            String::from_utf8_lossy(&captured.stderr[..captured.stderr.len().min(2048)])
        )));
    }
    Ok(captured.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, process::Stdio, time::Instant};

    #[test]
    fn bounded_git_rejects_symbolic_ref_writes_and_arbitrary_git_dirs() {
        let root = tp_test_support::repo_root();
        let write = run_bounded(
            root,
            &["symbolic-ref", "HEAD", "refs/heads/unwanted"],
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(write.to_string().contains("read-only symbolic HEAD"));
        let directory = run_bounded(
            root,
            &["--git-dir=/unwanted", "rev-parse", "HEAD"],
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(directory.to_string().contains("unsupported Git plumbing"));
    }

    fn git(root: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=History Test",
                "-c",
                "user.email=history@example.invalid",
            ])
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    }

    fn repository(format: &str) -> tempfile::TempDir {
        let directory = tp_test_support::scratch_dir();
        git(
            directory.path(),
            &["init", &format!("--object-format={format}")],
        );
        std::fs::create_dir(directory.path().join("inside")).unwrap();
        std::fs::write(
            directory.path().join("inside/[literal].rs"),
            b"fn original() {}\r\n",
        )
        .unwrap();
        git(directory.path(), &["add", "."]);
        git(directory.path(), &["commit", "-m", "initial"]);
        directory
    }

    #[test]
    fn git_exact_blobs_and_scope_support_both_object_formats() {
        for format in ["sha1", "sha256"] {
            let directory = repository(format);
            let repository = GitRepository::discover(&directory.path().join("inside")).unwrap();
            assert_eq!(repository.root_prefix, "inside/");
            assert_eq!(
                repository.repository_path("[literal].rs").unwrap(),
                "inside/[literal].rs"
            );
            assert!(repository.repository_path("../outside.rs").is_err());
            assert_eq!(repository.scoped_path("outside.rs"), None);
            assert_eq!(
                repository.scoped_path("inside/[literal].rs"),
                Some("[literal].rs")
            );
            let head = repository.resolve("HEAD").unwrap();
            assert_eq!(head.hex_len(), if format == "sha1" { 40 } else { 64 });
            let oid = git(directory.path(), &["rev-parse", "HEAD:inside/[literal].rs"]);
            std::fs::write(directory.path().join("inside/[literal].rs"), b"edited").unwrap();
            assert_eq!(
                read_blob(&repository.common_dir, &oid).unwrap(),
                b"fn original() {}\r\n"
            );
            assert!(repository.resolve("--all").is_err());
            assert!(read_blob(&repository.common_dir, &"0".repeat(oid.len())).is_err());
        }
    }

    #[test]
    fn git_linked_worktrees_share_common_identity() {
        let directory = repository("sha1");
        let linked = directory.path().join("linked");
        git(
            directory.path(),
            &["worktree", "add", "-b", "linked", linked.to_str().unwrap()],
        );
        let original = GitRepository::discover(directory.path()).unwrap();
        let other = GitRepository::discover(&linked).unwrap();
        assert_eq!(original.common_dir, other.common_dir);
        assert_ne!(original.root, other.root);
    }

    #[test]
    fn git_literal_paths_and_external_driver_suppression() {
        let directory = repository("sha1");
        std::fs::write(directory.path().join("inside/l.rs"), b"other").unwrap();
        git(directory.path(), &["add", "."]);
        git(directory.path(), &["commit", "-m", "second"]);
        let repository = GitRepository::discover(directory.path()).unwrap();
        let output = repository
            .run(&[
                "ls-tree",
                "--name-only",
                "HEAD",
                "--",
                "inside/[literal].rs",
            ])
            .unwrap();
        assert_eq!(output, b"inside/[literal].rs\n");
        git(directory.path(), &["config", "diff.external", "false"]);
        std::fs::write(directory.path().join("inside/[literal].rs"), b"changed\n").unwrap();
        assert!(
            repository
                .run(&["diff", "HEAD", "--", "inside/[literal].rs"])
                .is_ok()
        );
    }

    #[test]
    fn git_blob_resource_limit_and_replacements_are_explicit() {
        let directory = repository("sha1");
        std::fs::write(directory.path().join("large"), vec![0; MAX_BLOB_BYTES + 1]).unwrap();
        let oid = git(directory.path(), &["hash-object", "-w", "large"]);
        let repository = GitRepository::discover(directory.path()).unwrap();
        assert!(
            read_blob(&repository.common_dir, &oid)
                .unwrap_err()
                .to_string()
                .contains("resource limit")
        );
        assert!(repository.run(&["hash-object", "-w", "large"]).is_err());
        git(
            directory.path(),
            &["update-ref", &format!("refs/replace/{oid}"), &oid],
        );
        assert!(
            GitRepository::discover(directory.path())
                .unwrap_err()
                .to_string()
                .contains("replacement refs")
        );
    }

    #[test]
    fn git_process_bounds_cover_output_and_descendant_lifetime() {
        let mut flood = Command::new("sh");
        flood.args(["-c", "while :; do printf '0123456789abcdef'; done"]);
        assert!(
            collect_process(flood, None, Duration::from_secs(2), 1024, false)
                .unwrap_err()
                .to_string()
                .contains("resource limit")
        );
        let mut retained_pipe = Command::new("sh");
        retained_pipe.args(["-c", "sleep 10 & exit 0"]);
        let started = Instant::now();
        assert!(
            collect_process(retained_pipe, None, Duration::from_millis(100), 1024, false)
                .unwrap_err()
                .to_string()
                .contains("timed out")
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn bounded_board_git_uses_243_compatible_no_fetch_policy() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tp_test_support::scratch("git-243-");
        let program = directory.path().join("git243");
        std::fs::write(&program, "#!/bin/sh\nprotocol=no\nfor arg do\n case \"$arg\" in\n --no-lazy-fetch) exit 129;;\n protocol.allow=never) protocol=yes;;\n esac\ndone\n[ \"$protocol\" = yes ] || exit 2\n[ \"$GIT_NO_LAZY_FETCH\" = 1 ] || exit 3\n[ \"${GIT_ALLOW_PROTOCOL+x}\" = x ] && [ -z \"$GIT_ALLOW_PROTOCOL\" ] || exit 4\nprintf 'compatible\\n'\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        for policy in [GitPolicy::Bounded, GitPolicy::CompleteScan] {
            let output = execute_with_program(
                directory.path(),
                &[OsStr::new("rev-list"), OsStr::new("HEAD")],
                None,
                Duration::from_secs(2),
                policy,
                program.as_os_str(),
            )
            .unwrap();
            assert_eq!(output, b"compatible\n");
        }
        assert!(
            execute_with_program(
                directory.path(),
                &[OsStr::new("rev-list"), OsStr::new("HEAD")],
                None,
                Duration::from_secs(2),
                GitPolicy::History,
                program.as_os_str()
            )
            .is_err()
        );
    }

    #[test]
    fn bounded_board_git_does_not_fetch_missing_promisor_objects() {
        use tp_test_support::GitFixture;
        let fixture = GitFixture::new();
        let oid = fixture.commit("root");
        let clone = fixture.directory.path().join("promisor");
        fixture.git(&[
            "clone",
            "--quiet",
            "--no-hardlinks",
            fixture.root.to_str().unwrap(),
            clone.to_str().unwrap(),
        ]);
        fixture.git_in(&clone, &["config", "extensions.partialClone", "origin"]);
        fixture.git_in(&clone, &["config", "remote.origin.promisor", "true"]);
        fixture.git_in(&clone, &["config", "protocol.file.allow", "always"]);
        let oid_hex = oid.to_hex();
        let missing = clone
            .join(".git/objects")
            .join(&oid_hex[..2])
            .join(&oid_hex[2..]);
        assert!(missing.is_file());
        std::fs::remove_file(&missing).unwrap();
        assert!(
            run_bounded_strict(
                &clone,
                &["rev-list", "--max-parents=0", "HEAD"],
                Duration::from_secs(2)
            )
            .is_err()
        );
        assert!(
            !missing.exists(),
            "the bounded read must not replenish a missing object"
        );
    }

    #[test]
    fn git_suppresses_configured_signature_verifier() {
        use std::os::unix::fs::PermissionsExt;
        let directory = repository("sha1");
        let verifier = directory.path().join("verifier");
        std::fs::write(&verifier, "#!/bin/sh\ntouch \"$0.ran\"\nexit 1\n").unwrap();
        std::fs::set_permissions(&verifier, std::fs::Permissions::from_mode(0o700)).unwrap();
        git(
            directory.path(),
            &["config", "gpg.program", verifier.to_str().unwrap()],
        );
        git(directory.path(), &["config", "log.showSignature", "true"]);
        let original = git(directory.path(), &["cat-file", "commit", "HEAD"]);
        let signed = original.replacen("\n\n", "\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n ZmFrZQ==\n -----END PGP SIGNATURE-----\n\n", 1);
        let mut process = Command::new("git")
            .current_dir(directory.path())
            .args(["hash-object", "-t", "commit", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        process
            .stdin
            .take()
            .unwrap()
            .write_all(signed.as_bytes())
            .unwrap();
        let output = process.wait_with_output().unwrap();
        assert!(output.status.success());
        let oid = String::from_utf8(output.stdout).unwrap();
        git(directory.path(), &["log", "-1", "--format=%H", oid.trim()]);
        let marker = directory.path().join("verifier.ran");
        assert!(
            marker.exists(),
            "fixture must exercise the configured verifier"
        );
        std::fs::remove_file(&marker).unwrap();
        let repository = GitRepository::discover(directory.path()).unwrap();
        repository
            .run(&["log", "-1", "--format=%H", oid.trim()])
            .unwrap();
        assert!(!marker.exists());
    }

    #[test]
    fn git_supplied_blame_disables_clean_and_process_helpers() {
        use std::os::unix::fs::PermissionsExt;
        for driver in ["clean", "process"] {
            let directory = repository("sha1");
            let helper = directory.path().join("filter-helper");
            std::fs::write(&helper, "#!/bin/sh\ntouch \"$0.ran\"\ncat\n").unwrap();
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::write(
                directory.path().join(".gitattributes"),
                "*.rs filter=hostile\n",
            )
            .unwrap();
            git(
                directory.path(),
                &[
                    "config",
                    &format!("filter.hostile.{driver}"),
                    helper.to_str().unwrap(),
                ],
            );
            git(
                directory.path(),
                &["config", "filter.hostile.required", "true"],
            );
            git(directory.path(), &["config", "core.autocrlf", "true"]);
            let arguments = [
                "blame",
                "--no-textconv",
                "--line-porcelain",
                "--contents",
                "-",
                "--",
                "inside/[literal].rs",
            ];
            let contents = b"fn original() {}\r\n";
            let mut unprotected = Command::new("git");
            unprotected.current_dir(directory.path()).args(arguments);
            let _ = collect_process(
                unprotected,
                Some(contents),
                Duration::from_millis(500),
                MAX_OUTPUT_BYTES,
                false,
            );
            let marker = directory.path().join("filter-helper.ran");
            assert!(
                marker.exists(),
                "fixture must execute configured {driver} helper"
            );
            std::fs::remove_file(&marker).unwrap();
            let repository = GitRepository::discover(directory.path()).unwrap();
            let output = repository.run_with_input(&arguments, contents).unwrap();
            assert!(
                !marker.exists(),
                "configured {driver} helper must remain disabled"
            );
            assert!(
                output.ends_with(b"\tfn original() {}\r\n"),
                "original bytes must be retained"
            );
        }
    }

    #[test]
    fn git_native_tree_paths_preserve_non_utf8_bytes() {
        let directory = repository("sha1");
        let filename = OsString::from_vec(b"inside/raw-\xff.rs".to_vec());
        std::fs::write(directory.path().join(&filename), b"fn raw() {}\n").unwrap();
        git(directory.path(), &["add", "."]);
        git(directory.path(), &["commit", "-m", "native path"]);
        let repository = GitRepository::discover(directory.path()).unwrap();
        let entry = repository
            .tree_entry(&repository.resolve("HEAD").unwrap(), Path::new(&filename))
            .unwrap();
        assert!(entry.ends_with(b"\tinside/raw-\xff.rs\0"));
        assert!(
            repository
                .tree_entry(
                    &repository.resolve("HEAD").unwrap(),
                    Path::new("../outside")
                )
                .is_err()
        );
    }
}
