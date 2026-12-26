//! Help locate a missing source path without widening source reads.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use crate::cli::{Arguments, usage_hints::scoped_command};
use anyhow::Error;
use tp_runtime::query_deadline::QueryDeadline;

use super::member_root::{GIT_PROBE_TIMEOUT, MemberRoot, home_root};
use tp_runtime::workspace_config::{Member, WorkspaceConfig};

const MAX_MEMBER_ROOT_CHECKS: usize = 32;

pub(super) fn decorate_source_unavailable(
    config: &WorkspaceConfig,
    member: &MemberRoot,
    target: &str,
    error: Error,
    options: &Arguments,
    deadline: &QueryDeadline,
) -> Error {
    if !is_source_unavailable(&error) {
        return error;
    }
    if deadline.expired() || member.verify_identity().is_err() || deadline.expired() {
        return error;
    }
    let Some((relative, range)) = relative_target(target) else {
        return error;
    };
    if inspect_direct_file(&member.root, &relative, deadline) != DirectFile::Missing
        || deadline.expired()
    {
        return error;
    }

    // Only an explicit read outside home can suggest home as another owner.
    // A retry from a linked worktree selects that worktree for its member.
    let home = if options.member.is_some() && !member.is_home {
        let Ok(home) = home_root(
            &config.members,
            &options.root,
            deadline.cap(GIT_PROBE_TIMEOUT),
        ) else {
            return error;
        };
        home
    } else {
        None
    };
    let mut other_members = Vec::with_capacity(config.members.len().min(MAX_MEMBER_ROOT_CHECKS));
    for candidate in config.members.iter().take(MAX_MEMBER_ROOT_CHECKS) {
        if deadline.expired() {
            return error;
        }
        if candidate.name == member.name() {
            continue;
        }
        let Some(root) = verified_root(candidate, home.as_ref()) else {
            return error;
        };
        match inspect_direct_file(root, &relative, deadline) {
            DirectFile::Present => other_members.push(candidate.name.as_str()),
            DirectFile::DeadlineExpired => return error,
            DirectFile::Missing | DirectFile::Unsafe => {}
        }
        if deadline.expired() {
            return error;
        }
    }
    if deadline.expired() {
        return error;
    }

    let mut help = format!(
        "selected member `{}` root `{}`; path values are relative to this root",
        member.display_name(),
        member.root.display()
    );
    let owner_read = |name: &str, path: &Path| {
        let path = tp_kernel::path_codec::encode_path(path);
        let mut owner = options.clone();
        owner.member = Some(name.to_owned());
        scoped_command(&owner, "show", &format!("path:{path}{range}"))
    };
    if let Some((name, rest)) = member_prefixed(config, member, home.as_ref(), &relative, deadline)
        && let Some(command) = owner_read(name, &rest)
    {
        help.push_str(&format!(
            "; `{name}` is a workspace member; use `{command}`"
        ));
    }
    if let Some((name, others)) = other_members.split_first()
        && let Some(command) = owner_read(name, &relative)
    {
        help.push_str(&format!("; another member has this path: `{command}`"));
        if !others.is_empty() {
            help.push_str(&format!(" (also in {})", others.join(", ")));
        }
    }
    if deadline.expired() {
        return error;
    }
    match crate::cli_errors::coded_error(&error) {
        Some(unavailable) => unavailable.appended(&format!("; {help}")).into(),
        None => error,
    }
}

fn verified_root<'a>(member: &'a Member, home: Option<&'a MemberRoot>) -> Option<&'a Path> {
    if let Some(home) = home.filter(|home| home.name() == member.name) {
        home.verify_identity().ok()?;
        Some(&home.root)
    } else {
        member.verify_identity().ok()?;
        Some(&member.root)
    }
}

/// The member named by the first component of `relative`, with the rest of the path,
/// when that member holds the file (`zed/crates/a.rs` read from another member).
fn member_prefixed<'a>(
    config: &'a WorkspaceConfig,
    selected: &MemberRoot,
    home: Option<&MemberRoot>,
    relative: &Path,
    deadline: &QueryDeadline,
) -> Option<(&'a str, PathBuf)> {
    let mut components = relative.components();
    let first = components.next()?.as_os_str().to_str()?;
    let named = config
        .members
        .iter()
        .find(|candidate| candidate.name == first && candidate.name != selected.name())?;
    let root = verified_root(named, home)?;
    let rest = components.as_path();
    (inspect_direct_file(root, rest, deadline) == DirectFile::Present)
        .then(|| (named.name.as_str(), rest.to_path_buf()))
}

fn is_source_unavailable(error: &Error) -> bool {
    use crate::cli_errors::ErrorCodeExt as _;
    tp_kernel::coded_error::ErrorCode::SourceUnavailable.is_anywhere_in(error)
}

/// The normalized path of an explicit read and its `:RANGE` text, empty for a whole file.
fn relative_target(target: &str) -> Option<(PathBuf, String)> {
    let has_path_prefix = target.starts_with("path:");
    let mut encoded_path = target.strip_prefix("path:").unwrap_or(target);
    if encoded_path.is_empty()
        || encoded_path.starts_with("read:")
        || encoded_path.starts_with("cursor:")
    {
        return None;
    }
    let mut suffix = String::new();
    if encoded_path.contains(':') {
        if !has_path_prefix {
            return None;
        }
        let (path, range) = encoded_path.rsplit_once(':')?;
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        let first = first.parse::<usize>().ok()?;
        let last = last.parse::<usize>().ok()?;
        if path.is_empty() || first == 0 || last < first {
            return None;
        }
        suffix = format!(":{first}-{last}");
        encoded_path = path;
    }
    let decoded = tp_kernel::path_codec::decode_path(encoded_path).ok()?;
    Some((tp_index::source::normalize_relative(&decoded)?, suffix))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectFile {
    Missing,
    Present,
    Unsafe,
    DeadlineExpired,
}

fn inspect_direct_file(root: &Path, relative: &Path, deadline: &QueryDeadline) -> DirectFile {
    if deadline.expired() {
        return DirectFile::DeadlineExpired;
    }
    let Ok(canonical_root) = root.canonicalize() else {
        return DirectFile::Unsafe;
    };
    if canonical_root != root {
        return DirectFile::Unsafe;
    }

    let mut path = canonical_root.clone();
    let mut components = relative.components().peekable();
    while let Some(Component::Normal(component)) = components.next() {
        path.push(component);
        if deadline.expired() {
            return DirectFile::DeadlineExpired;
        }
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return DirectFile::Missing;
            }
            Err(_) => return DirectFile::Unsafe,
        };
        if metadata.file_type().is_symlink() {
            return DirectFile::Unsafe;
        }
        if components.peek().is_some() {
            if !metadata.is_dir() {
                return DirectFile::Unsafe;
            }
        } else {
            if !metadata.is_file() {
                return DirectFile::Unsafe;
            }
            if deadline.expired() {
                return DirectFile::DeadlineExpired;
            }
            return match path.canonicalize() {
                Ok(canonical) if canonical.starts_with(&canonical_root) => DirectFile::Present,
                _ => DirectFile::Unsafe,
            };
        }
    }
    DirectFile::Unsafe
}

#[cfg(test)]
mod tests;
