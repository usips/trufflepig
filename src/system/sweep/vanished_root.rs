//! Decides whether a missing root was deleted or may sit on an unmounted volume.
//! A root whose parent directory exists was deleted. Otherwise the root must lie
//! under the user's home, and its nearest existing ancestor must be a directory in
//! home on the cache base's device and not a mount point. Anything else (removable
//! media whose mount directory vanished, another device, a mount point, a file in
//! the way) may hide an unmounted volume, so its cache is kept.

use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// True when `root` is gone and the module rule proves it was deleted.
pub(super) fn root_deleted(root: &Path, base: &Path, home: Option<&Path>) -> bool {
    if fs::symlink_metadata(root).is_ok() {
        return false;
    }
    if root.parent().is_some_and(Path::is_dir) {
        return true;
    }
    let Some(home) = home.map(|home| home.canonicalize().unwrap_or_else(|_| home.to_owned()))
    else {
        return false;
    };
    let Some(ancestor) = nearest_existing_ancestor(root) else {
        return false;
    };
    if !root.starts_with(&home) || !ancestor.starts_with(&home) {
        return false;
    }
    let (Ok(ancestor_meta), Ok(base_meta)) = (fs::symlink_metadata(&ancestor), fs::metadata(base))
    else {
        return false;
    };
    if !ancestor_meta.is_dir() || ancestor_meta.dev() != base_meta.dev() {
        return false;
    }
    ancestor
        .parent()
        .and_then(|parent| fs::metadata(parent).ok())
        .is_some_and(|parent| parent.dev() == ancestor_meta.dev())
}

/// True when the Git common directory `common_dir` was deleted. Its parent is the
/// checkout itself, which can be an unmounted volume's empty mount point, so on top
/// of the module rule every missing component must be reported as not found and the
/// nearest existing ancestor must hold something.
pub(super) fn repository_deleted(common_dir: &Path, base: &Path, home: Option<&Path>) -> bool {
    for path in common_dir.ancestors() {
        match fs::symlink_metadata(path) {
            Ok(_) => {
                return path != common_dir
                    && fs::read_dir(path).is_ok_and(|mut entries| {
                        entries.next().is_some_and(|entry| entry.is_ok())
                    })
                    && root_deleted(common_dir, base, home);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    false
}

fn nearest_existing_ancestor(root: &Path) -> Option<PathBuf> {
    root.ancestors()
        .skip(1)
        .find(|ancestor| fs::symlink_metadata(ancestor).is_ok())
        .map(Path::to_owned)
}
