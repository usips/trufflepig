//! Bounded TOML document reading and canonical path resolution for workspace configs.

use crate::runtime_error::{Result, RuntimeContext, RuntimeError};
use std::{
    fs::File,
    io::Read,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

pub(super) const CONFIG_LIMIT: u64 = 256 * 1024;

/// Resolve config-relative paths and existing ancestors without creating directories.
pub fn resolve_path(path: &Path, base: &Path) -> Result<PathBuf> {
    let mut components = path.components();
    let expanded = if components.next() == Some(Component::Normal(std::ffi::OsStr::new("~"))) {
        PathBuf::from(std::env::var_os("HOME").context("HOME is required to expand ~")?)
            .join(components.as_path())
    } else {
        if path.as_os_str().as_bytes().starts_with(b"~") {
            return Err(RuntimeError::msg("only ~/ paths support tilde expansion"));
        }
        path.to_path_buf()
    };
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        base.join(expanded)
    };
    if !absolute.is_absolute() {
        return Err(RuntimeError::msg("workspace path base must be absolute"));
    }
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => {
                resolved.push(other.as_os_str());
                match resolved.canonicalize() {
                    Ok(canonical) => resolved = canonical,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error).context("resolve workspace path"),
                }
            }
        }
    }
    Ok(resolved)
}

pub fn read_document<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let mut bytes = Vec::new();
    File::open(path)
        .with_context(|| format!("open {}", path.display()))?
        .take(CONFIG_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > CONFIG_LIMIT {
        return Err(RuntimeError::msg("workspace configuration exceeds 256 KiB"));
    }
    let contents = std::str::from_utf8(&bytes).context("workspace configuration is not UTF-8")?;
    toml::from_str(contents)
        .with_context(|| format!("parse workspace configuration {}", path.display()))
}
