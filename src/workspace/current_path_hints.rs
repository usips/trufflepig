//! Help locate a missing source path without widening source reads.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use anyhow::Error;
use tp_runtime::query_deadline::QueryDeadline;

use super::member_root::MemberRoot;
use tp_runtime::workspace_config::WorkspaceConfig;

const MAX_MEMBER_ROOT_CHECKS: usize = 32;

pub(super) fn decorate_source_unavailable(
    config: &WorkspaceConfig,
    member: &MemberRoot,
    target: &str,
    error: Error,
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

    let mut other_members = Vec::with_capacity(config.members.len().min(MAX_MEMBER_ROOT_CHECKS));
    for candidate in config.members.iter().take(MAX_MEMBER_ROOT_CHECKS) {
        if deadline.expired() {
            return error;
        }
        if candidate.name == member.name() {
            continue;
        }
        if candidate.verify_identity().is_err() || deadline.expired() {
            return error;
        }
        match inspect_direct_file(&candidate.root, &relative, deadline) {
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
    if let Some((name, rest)) = member_prefixed(config, member, &relative, deadline) {
        let path = tp_kernel::path_codec::encode_path(&rest);
        help.push_str(&format!(
            "; `{name}` is a workspace member; use `--member {name} show path:{path}{range}`"
        ));
    }
    if !other_members.is_empty() {
        let switches = other_members
            .iter()
            .map(|name| format!("`--member {name}`"))
            .collect::<Vec<_>>()
            .join(" or ");
        help.push_str(&format!("; retry with {switches}"));
    }
    if relative.components().count() == 1
        && let Some(recipe) = owner_search_recipe(&relative)
    {
        help.push_str(&format!("; discover its owner with {recipe}"));
    }
    if deadline.expired() {
        return error;
    }
    match crate::cli_errors::coded_error(&error) {
        Some(unavailable) => unavailable.appended(&format!("; {help}")).into(),
        None => error,
    }
}

/// The member named by the first component of `relative`, with the rest of the path,
/// when that member holds the file (`zed/crates/a.rs` read from another member).
fn member_prefixed<'a>(
    config: &'a WorkspaceConfig,
    selected: &MemberRoot,
    relative: &Path,
    deadline: &QueryDeadline,
) -> Option<(&'a str, PathBuf)> {
    let mut components = relative.components();
    let first = components.next()?.as_os_str().to_str()?;
    let named = config
        .members
        .iter()
        .find(|candidate| candidate.name == first && candidate.name != selected.name())?;
    named.verify_identity().ok()?;
    let rest = components.as_path();
    (inspect_direct_file(&named.root, rest, deadline) == DirectFile::Present)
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

fn owner_search_recipe(relative: &Path) -> Option<String> {
    let basename = relative.file_name()?.to_str()?;
    if !basename
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return None;
    }
    Some(format!("`search 'file:{basename} kind:file ws:all'`"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_errors::ErrorCodeExt as _;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, symlink},
    };
    use tp_runtime::workspace_config::{Member, MemberIdentity, OutputConfig, SemanticConfig};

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

    fn decorate(
        config: &WorkspaceConfig,
        member: &MemberRoot,
        target: &str,
        error: Error,
    ) -> Error {
        decorate_source_unavailable(config, member, target, error, &QueryDeadline::start())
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
        assert!(message.contains("`--member owner`"));
        assert!(!message.contains("`--member project`"));
        assert!(message.contains("search 'file:entity_completions.rs kind:file ws:all'"));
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
            decorate_source_unavailable(&config, &member, "valid.rs", original, &expired)
                .to_string(),
            expected
        );
        let message = decorate(&config, &member, "nested/link", missing()).to_string();
        assert!(!message.contains("`--member other`"));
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
}
