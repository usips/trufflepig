//! Portable repository identities derived from canonical root commits.
use crate::board_domain_error::{BoardDomainError, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{fmt, str::FromStr};
use tp_kernel::identity::GitOid;

#[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct RepoKey(Box<str>);

const _: () = assert!(size_of::<RepoKey>() == 16);
const _: () = assert!(size_of::<Option<RepoKey>>() == 16);

impl RepoKey {
    pub fn from_roots(roots: impl IntoIterator<Item = GitOid>) -> Result<Self> {
        let mut roots: Vec<_> = roots.into_iter().collect();
        roots.sort_unstable();
        roots.dedup();
        if roots.is_empty() {
            return Err(coded!(InvalidReference, "repository has no root commits").into());
        }
        let mut value = String::with_capacity(roots.iter().map(|oid| oid.hex_len() + 1).sum());
        for (index, root) in roots.iter().enumerate() {
            if index != 0 {
                value.push(',');
            }
            value.push_str(root.to_hex().as_str());
        }
        if value.len() > 32768 {
            return Err(coded!(
                InvalidReference,
                "repository root identity exceeds 32768 bytes"
            )
            .into());
        }
        Ok(Self(value.into_boxed_str()))
    }
    pub fn parse(value: &str) -> Result<Self> {
        if value.len() > 32768 {
            return Err(coded!(
                InvalidReference,
                "repository root identity exceeds 32768 bytes"
            )
            .into());
        }
        let roots = value
            .split(',')
            .map(GitOid::parse)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| coded!(InvalidReference, "repository roots: {error}"))?;
        let key = Self::from_roots(roots)?;
        if key.as_str() != value {
            return Err(coded!(
                InvalidReference,
                "repository roots must be sorted, unique, lowercase full oids"
            )
            .into());
        }
        Ok(key)
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl fmt::Display for RepoKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
impl FromStr for RepoKey {
    type Err = BoardDomainError;
    fn from_str(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}
string_serde!(RepoKey);
