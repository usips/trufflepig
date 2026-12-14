//! Filesystem validation and private creation for writable board storage paths.

use super::{BoardError, io_error, unavailable};
use std::path::{Path, PathBuf};

/// Validates directory permissions, refuses symlink targets, and ensures a
/// writable `0600` database file exists before SQLite opens it.
pub(super) fn prepare_database_path(path: &Path) -> Result<PathBuf, BoardError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = prepare_database_dir(parent)?;
    let name = path
        .file_name()
        .ok_or_else(|| unavailable("database path has no filename"))?;
    let resolved = parent.join(name);
    if resolved
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err(unavailable("database path is a symbolic link"));
    }
    ensure_database_file(&resolved)?;
    Ok(resolved)
}

fn prepare_database_dir(parent: &Path) -> Result<PathBuf, BoardError> {
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        let mut missing = Vec::new();
        let mut probe = parent;
        while !probe.exists() {
            missing.push(probe);
            let Some(ancestor) = probe.parent() else {
                break;
            };
            probe = ancestor;
        }
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .or_else(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    Ok(())
                } else {
                    Err(e)
                }
            })
            .map_err(|error| io_error(&error))?;
        missing
    };
    #[cfg(not(unix))]
    std::fs::create_dir_all(parent).map_err(|error| io_error(&error))?;
    let parent = parent.canonicalize().map_err(|error| io_error(&error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if created.is_empty() {
            // A pre-existing directory is never chmodded: the owner chose its mode.
            let mode = parent
                .metadata()
                .map_err(|error| io_error(&error))?
                .permissions()
                .mode();
            if mode & 0o077 != 0 {
                return Err(unavailable(format!(
                    concat!(
                        "database directory {} is group/world-accessible (mode {:04o}); ",
                        "move the database to a private directory or tighten it yourself with chmod 0700"
                    ),
                    parent.display(),
                    mode & 0o777
                )));
            }
            if mode & 0o200 == 0 {
                return Err(unavailable("database directory is not writable"));
            }
        } else {
            for directory in created {
                std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
                    .map_err(|error| io_error(&error))?;
            }
        }
    }
    Ok(parent)
}

fn ensure_database_file(resolved: &Path) -> Result<(), BoardError> {
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(resolved) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = resolved
                    .metadata()
                    .map_err(|error| io_error(&error))?
                    .permissions()
                    .mode();
                if mode & 0o077 != 0 {
                    return Err(unavailable("database file permissions must be 0600"));
                }
                if mode & 0o200 == 0 {
                    return Err(unavailable("database file is not writable"));
                }
            }
            Ok(())
        }
        Err(error) => Err(io_error(&error)),
    }
}
