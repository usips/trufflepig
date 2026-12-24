//! Repository identity read from a checkout's `.git` entry, without a subprocess.
use crate::runtime_error::{Result, RuntimeContext, RuntimeError};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

/// Canonical Git common directory of the checkout containing `directory`, as `git
/// rev-parse --git-common-dir` reports it. `None` means no ancestor has a `.git`
/// entry; anything that leaves the answer open, such as an unmounted or unreadable
/// path, is an error.
pub fn recorded_common_dir(directory: &Path) -> Result<Option<PathBuf>> {
    let directory = directory
        .canonicalize()
        .context("canonicalize checkout directory")?;
    for ancestor in directory.ancestors() {
        let entry = ancestor.join(".git");
        let metadata = match fs::metadata(&entry) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if metadata.is_dir() {
            return Ok(Some(entry.canonicalize()?));
        }
        let recorded = fs::read_to_string(&entry)?;
        let git_dir = recorded
            .strip_prefix("gitdir:")
            .ok_or_else(|| RuntimeError::msg("malformed .git file"))?;
        let git_dir = ancestor.join(git_dir.trim());
        let common_dir = match fs::read_to_string(git_dir.join("commondir")) {
            Ok(common) => git_dir.join(common.trim()),
            // A submodule or separate Git directory is its own common directory.
            Err(error) if error.kind() == ErrorKind::NotFound => git_dir,
            Err(error) => return Err(error.into()),
        };
        return Ok(Some(common_dir.canonicalize()?));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_runner::common_dir;

    fn git(root: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=Test", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgSign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn recorded_common_dir_agrees_with_git() {
        let scratch = tp_test_support::scratch_dir();
        let main = scratch.path().join("main");
        fs::create_dir_all(main.join("nested")).unwrap();
        git(&main, &["init", "-q"]);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "root"]);
        git(&main, &["worktree", "add", "-q", "--detach", "../linked"]);
        git(
            &main,
            &[
                "init",
                "-q",
                "--separate-git-dir",
                "../apart.git",
                "../apart",
            ],
        );
        for checkout in ["main", "main/nested", "linked", "apart"] {
            let checkout = scratch.path().join(checkout);
            assert_eq!(
                recorded_common_dir(&checkout).unwrap(),
                Some(common_dir(&checkout).unwrap()),
                "{checkout:?}"
            );
        }
        assert!(recorded_common_dir(&scratch.path().join("missing")).is_err());
        fs::write(main.join("nested/.git"), "not a pointer").unwrap();
        assert!(recorded_common_dir(&main.join("nested")).is_err());
    }
}
