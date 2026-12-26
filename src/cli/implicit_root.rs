//! Chooses the root a command without `--root` indexes outside every workspace:
//! the repository holding the invocation directory, so its subdirectories share
//! one index. A directory outside any repository is its own root unless it
//! merely collects repositories, which would index each of them again.
use super::{Arguments, Path, PathBuf, Result};
use std::{collections::VecDeque, ffi::OsStr, fs};

/// Trees an enclosing repository's index never holds, so roots inside stay put.
const UNINDEXED_DIRECTORIES: [&str; 4] = ["target", "node_modules", ".git", ".trufflepig"];
/// Bounds of the search for nested repositories below a directory outside any.
const NESTED_DEPTH: usize = 2;
const NESTED_DIRECTORIES: usize = 512;

/// The canonical root for `options`, whose `--root` canonicalizes to `start`.
/// `options` then names that root, and a `show` path that exists only below
/// `start` is rebased onto it.
pub(super) fn select(options: &mut Arguments, start: PathBuf) -> Result<PathBuf> {
    if let Some(root) = implicit_repository(options, &start) {
        rebase_shown_path(options, &start, &root);
        options.root.clone_from(&root);
        return Ok(root);
    }
    if keeps_start(options) {
        return Ok(start);
    }
    let reads_paths = options.words.first().is_some_and(|verb| verb == "show")
        && options
            .words
            .get(1)
            .is_some_and(|target| tp_index::source::acquisition::is_current_path_target(target));
    if !reads_paths && let [first, second, ..] = nested_repositories(&start).as_slice() {
        anyhow::bail!(coded!(
            InvalidRoot,
            "{} is not a repository but holds several ({}, {}, ...); run inside one, or pass --root to index them all",
            start.display(),
            first.display(),
            second.display()
        ));
    }
    Ok(start)
}

fn keeps_start(options: &Arguments) -> bool {
    options.explicit_root || options.words.first().is_some_and(|verb| verb == "stop")
}

/// Shared by dispatch and diagnostics. Only dispatch rebases paths or checks
/// whether a directory outside a repository holds multiple repositories.
pub(crate) fn implicit_repository(options: &Arguments, start: &Path) -> Option<PathBuf> {
    if keeps_start(options) {
        return None;
    }
    let home = std::env::var_os("HOME").and_then(|home| Path::new(&home).canonicalize().ok());
    enclosing_repository(start, home.as_deref())
}

/// The nearest ancestor of `start`, itself included, that is a repository. The
/// home directory and anything above it never stand in for a directory below.
fn enclosing_repository(start: &Path, home: Option<&Path>) -> Option<PathBuf> {
    for directory in start.ancestors() {
        if directory != start && home.is_some_and(|home| home.starts_with(directory)) {
            return None;
        }
        if is_repository(directory) {
            return Some(directory.to_owned());
        }
        if directory
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| UNINDEXED_DIRECTORIES.contains(&name))
        {
            return None;
        }
    }
    None
}

/// A checkout's `.git` directory holds `HEAD`; a linked worktree's or submodule's is a file.
fn is_repository(directory: &Path) -> bool {
    let git = directory.join(".git");
    git.is_file() || git.join("HEAD").is_file()
}

/// Up to two repositories below `start`, breadth first within the search bounds.
fn nested_repositories(start: &Path) -> Vec<PathBuf> {
    let mut found = Vec::with_capacity(2);
    let mut visited = 0;
    let mut pending = VecDeque::from([(start.to_owned(), 0)]);
    while let Some((directory, depth)) = pending.pop_front() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            visited += 1;
            if visited > NESTED_DIRECTORIES {
                return found;
            }
            let path = entry.path();
            if is_repository(&path) {
                found.push(path);
                if found.len() == 2 {
                    return found;
                }
            } else if depth + 1 < NESTED_DEPTH {
                pending.push_back((path, depth + 1));
            }
        }
    }
    found
}

/// Keeps `show path:FILE` relative to the invocation directory working when the
/// root moved above it; a path that exists from the root keeps that meaning.
fn rebase_shown_path(options: &mut Arguments, start: &Path, root: &Path) {
    let Ok(prefix) = start.strip_prefix(root) else {
        return;
    };
    let [verb, targets @ ..] = options.words.as_mut_slice() else {
        return;
    };
    if prefix.as_os_str().is_empty() {
        return;
    }
    if verb != "show" || targets.first().is_some_and(|word| word.starts_with("sym:")) {
        return;
    }
    for target in targets {
        rebase_target(target, start, root, prefix);
    }
}

fn rebase_target(target: &mut String, start: &Path, root: &Path, prefix: &Path) {
    use tp_kernel::path_codec::{decode_path, encode_path};
    let Some(shown) = target.strip_prefix("path:") else {
        return;
    };
    let file = shown
        .rsplit_once(':')
        .filter(|(_, lines)| lines.starts_with(|first: char| first.is_ascii_digit()))
        .map_or(shown, |(file, _)| file);
    let range = &shown[file.len()..];
    let Ok(decoded) = decode_path(file) else {
        return;
    };
    if decoded.is_relative() && !root.join(&decoded).exists() && start.join(&decoded).is_file() {
        let rebased = encode_path(&prefix.join(decoded));
        *target = format!("path:{rebased}{range}");
    }
}

#[cfg(test)]
mod tests;
