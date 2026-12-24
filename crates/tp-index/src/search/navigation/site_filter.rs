//! The `kind:` and owner conditions of `refs`, checked against the definitions
//! a site refers to. Sites share candidates, so each definition is read once.
use crate::{index_error::Result, store::OccurrenceSite};
use rusqlite::{Connection, OptionalExtension};
use std::collections::HashMap;

pub(super) struct SiteFilter<'a> {
    conn: &'a Connection,
    /// An occurrence role or the kind of a referred definition; empty accepts all.
    kind: &'a str,
    /// Text the container or path of a resolved target must contain; empty accepts
    /// all. Unresolved sites pass: their owner is judged from their source.
    owner: &'a str,
    referred: HashMap<i64, ReferredDefinition>,
}

/// Which conditions one definition meets.
#[derive(Clone, Copy, Default)]
struct ReferredDefinition {
    kind: bool,
    owner: bool,
}

impl<'a> SiteFilter<'a> {
    pub(super) fn new(conn: &'a Connection, kind: &'a str, owner: &'a str) -> Self {
        Self {
            conn,
            kind,
            owner,
            referred: HashMap::new(),
        }
    }

    pub(super) fn accepts(&mut self, site: &OccurrenceSite) -> Result<bool> {
        let mut kind = self.kind.is_empty() || site.role == self.kind;
        if let Some(target) = site.target
            && !(kind && self.owner.is_empty())
        {
            let referred = self.referred(target)?;
            kind |= referred.kind;
            if !self.owner.is_empty() && !referred.owner {
                return Ok(false);
            }
        }
        for &id in site.candidates.iter() {
            if kind {
                break;
            }
            kind = self.referred(id)?.kind;
        }
        Ok(kind)
    }

    fn referred(&mut self, id: i64) -> Result<ReferredDefinition> {
        if let Some(known) = self.referred.get(&id) {
            return Ok(*known);
        }
        let found = self
            .conn
            .prepare_cached(
                "SELECT d.kind=?2,
                        instr(coalesce(d.container,'')||'/'||replace(f.path,'-','_'),?3)>0
                 FROM definitions d JOIN files f ON f.id=d.file_id WHERE d.id=?1",
            )?
            .query_row(rusqlite::params![id, self.kind, self.owner], |row| {
                Ok(ReferredDefinition {
                    kind: row.get(0)?,
                    owner: row.get(1)?,
                })
            })
            .optional()?
            .unwrap_or_default();
        self.referred.insert(id, found);
        Ok(found)
    }
}
