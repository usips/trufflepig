//! Explicit workspace membership and stable configuration identity.
//! Member roots retain filesystem identity so persisted navigation cannot retarget.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::runtime_error::{Result, RuntimeContext, RuntimeError};
use serde::{Deserialize, Serialize};

mod config_io;
mod workspace_registry;
#[cfg(test)]
use config_io::CONFIG_LIMIT;
pub use config_io::{read_document, resolve_path};
pub use workspace_registry::{
    RegisteredWorkspace, RegisteredWorkspaceMember, registered_workspaces,
    registered_workspaces_from, registry_path,
};

const MEMBER_LIMIT: usize = 32;
pub const CONFIG_NAME: &str = "trufflepig.workspace.toml";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct MemberIdentity {
    pub device: u64,
    pub inode: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub root: PathBuf,
    pub identity: Option<MemberIdentity>,
}

impl Member {
    /// Verify the configured checkout still exists with its captured identity.
    pub fn verify_identity(&self) -> Result<()> {
        let metadata = fs::metadata(&self.root)
            .with_context(|| format!("workspace member {} unavailable", self.name))?;
        if !metadata.is_dir() {
            return Err(RuntimeError::msg(format!(
                "workspace member {} is not a directory",
                self.name
            )));
        }
        if self.root.canonicalize()? != self.root {
            return Err(RuntimeError::msg(format!(
                "workspace member {} canonical path changed",
                self.name
            )));
        }
        let identity = self.identity.as_ref().with_context(|| {
            format!(
                "workspace member {} was unavailable when captured",
                self.name
            )
        })?;
        if identity.device != metadata.dev() || identity.inode != metadata.ino() {
            return Err(RuntimeError::msg(format!(
                "workspace member {} checkout was replaced",
                self.name
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WorkspaceConfig {
    pub name: String,
    pub id: String,
    pub path: PathBuf,
    pub members: Vec<Member>,
    pub semantic: SemanticConfig,
    pub output: OutputConfig,
}

/// Persistent workspace-level response defaults applied when a request
/// does not pass the corresponding flag explicitly.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct OutputConfig {
    /// Default `o200k_base` token budget for serialized responses.
    pub budget: Option<usize>,
}

/// Persistent workspace-level semantic retrieval preference.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct SemanticConfig {
    pub enabled: bool,
    pub rerank: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigDocument {
    workspace: WorkspaceSection,
    members: BTreeMap<String, MemberSection>,
    semantic: Option<SemanticSection>,
    output: Option<OutputSection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputSection {
    budget: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceSection {
    name: String,
    members: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberSection {
    path: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SemanticSection {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    rerank: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryDocument {
    pub workspaces: Vec<PathBuf>,
}

impl WorkspaceConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let path = resolve_path(path, &std::env::current_dir()?)?
            .canonicalize()
            .with_context(|| format!("workspace configuration unavailable: {}", path.display()))?;
        let document: ConfigDocument = read_document(&path)?;
        if !valid_name(&document.workspace.name) {
            return Err(RuntimeError::msg("invalid workspace name"));
        }
        if document.members.is_empty() {
            return Err(RuntimeError::msg("workspace must contain members"));
        }
        if document.members.len() > MEMBER_LIMIT {
            return Err(RuntimeError::msg("workspace exceeds 32 members"));
        }
        let names = if let Some(names) = document.workspace.members {
            let unique: BTreeSet<_> = names.iter().collect();
            if unique.len() != names.len() {
                return Err(RuntimeError::msg("duplicate workspace member selection"));
            }
            if unique.len() != document.members.len()
                || !unique
                    .iter()
                    .all(|name| document.members.contains_key(*name))
            {
                return Err(RuntimeError::msg(
                    "workspace.members must list every declared member exactly once",
                ));
            }
            names
        } else {
            document.members.keys().cloned().collect()
        };
        let base = path
            .parent()
            .context("workspace configuration has no parent")?;
        let mut members: Vec<Member> = Vec::with_capacity(names.len());
        for name in names {
            if !valid_name(&name) {
                return Err(RuntimeError::msg(format!(
                    "invalid workspace member name: {name}"
                )));
            }
            let root = resolve_path(&document.members[&name].path, base)?;
            let identity = match fs::metadata(&root) {
                Ok(metadata) => {
                    if !metadata.is_dir() {
                        return Err(RuntimeError::msg(format!(
                            "workspace member {name} is not a directory"
                        )));
                    }
                    Some(MemberIdentity {
                        device: metadata.dev(),
                        inode: metadata.ino(),
                    })
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error).context("inspect workspace member"),
            };
            for other in &members {
                if root.starts_with(&other.root) || other.root.starts_with(&root) {
                    return Err(RuntimeError::msg(format!(
                        "workspace members {name} and {} have duplicate or overlapping roots",
                        other.name
                    )));
                }
            }
            members.push(Member {
                name,
                root,
                identity,
            });
        }
        let id = config_id(&path);
        Ok(Self {
            name: document.workspace.name,
            id,
            path,
            members,
            semantic: document
                .semantic
                .map(|semantic| SemanticConfig {
                    enabled: semantic.enabled,
                    rerank: semantic.rerank,
                })
                .unwrap_or_default(),
            output: {
                let budget = document.output.and_then(|output| output.budget);
                if let Some(budget) = budget
                    && !(1..=tp_kernel::output_format::MAX_BUDGET).contains(&budget)
                {
                    return Err(RuntimeError::msg(format!(
                        "invalid workspace output budget: expected 1..{}",
                        tp_kernel::output_format::MAX_BUDGET
                    )));
                }
                OutputConfig { budget }
            },
        })
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn config_id(path: &Path) -> String {
    blake3::hash(path.as_os_str().as_bytes())
        .to_hex()
        .to_string()
}

#[cfg(test)]
mod tests;
