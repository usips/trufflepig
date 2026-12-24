//! Decides which unresolved sites of a qualified `refs A::b` belong to `A`.
use super::{call_receiver::on_value, owner_reach::OwnerReach};
use crate::{
    index_error::Result,
    search::qualified_name::{QualifiedName, owner_name},
    store::{GLOBAL_CANDIDATES, NamedFile, OccurrenceSite, Store},
};
use std::{collections::HashMap, rc::Rc};

/// Whose definition a site of `refs A::b` names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SiteOwner {
    /// The site resolves to the owner or writes its name.
    Named,
    /// The owner has one of the definitions the site may refer to.
    Candidate,
    Other,
    /// `value.b()` or `Self::b()` with no list that settles it.
    Unknown,
}

/// Judges resolved sites from their target, and others from the owner their source writes and from complete
/// candidate lists; sites share few lists, so each is checked once.
pub(super) struct SiteOwners<'a> {
    store: &'a Store,
    name: &'a QualifiedName,
    lists: HashMap<Rc<[i64]>, bool>,
    definitions: HashMap<i64, bool>,
    /// Read once a site cannot be judged otherwise.
    reach: Option<OwnerReach>,
}

impl<'a> SiteOwners<'a> {
    pub(super) fn new(store: &'a Store, name: &'a QualifiedName) -> Self {
        Self {
            store,
            name,
            lists: HashMap::new(),
            definitions: HashMap::new(),
            reach: None,
        }
    }

    /// `source` loads the bytes of `file`, which only unresolved sites need.
    pub(super) fn judge<'s>(
        &mut self,
        file: &NamedFile,
        site: &OccurrenceSite,
        source: impl FnOnce() -> rusqlite::Result<&'s [u8]>,
    ) -> Result<SiteOwner> {
        let owner = self.judge_site(&file.language, site, source)?;
        if owner != SiteOwner::Unknown {
            return Ok(owner);
        }
        let reach = match &mut self.reach {
            Some(reach) => reach,
            none => none.insert(OwnerReach::load(&self.store.conn, self.name)?),
        };
        Ok(if reach.admits(&file.language, &site.role) {
            SiteOwner::Unknown
        } else {
            SiteOwner::Other
        })
    }

    fn judge_site<'s>(
        &mut self,
        language: &str,
        site: &OccurrenceSite,
        source: impl FnOnce() -> rusqlite::Result<&'s [u8]>,
    ) -> Result<SiteOwner> {
        if let Some(target) = site.target {
            return Ok(if self.names_owner(target)? {
                SiteOwner::Named
            } else {
                SiteOwner::Other
            });
        }
        let (source, start) = (source()?, site.start as usize);
        let value = site.role == "call" && on_value(language, source, start);
        // PHP writes `$class::b()` for a class held in a variable, whose name is no owner.
        let written = written_owner(source, start).filter(|_| !(value && language == "php"));
        if written
            .as_ref()
            .is_some_and(|owner| owner.name == self.name.owner_hint().as_bytes())
        {
            return Ok(SiteOwner::Named);
        }
        if !site.candidates.is_empty() && !site.candidates_cut {
            if self.list_names_owner(&site.candidates)? {
                return Ok(SiteOwner::Candidate);
            }
            // A list of the calling file's own definitions cannot rule out an owner
            // elsewhere when the type of the value is unknown.
            let whole = site.provenance.ends_with(GLOBAL_CANDIDATES);
            if whole || !value || self.writes_candidate(written.as_ref(), &site.candidates)? {
                return Ok(SiteOwner::Other);
            }
        }
        Ok(match written {
            Some(owner) if owner.scoped && !names_enclosing(owner.name, &site.provenance) => {
                SiteOwner::Other
            }
            _ => SiteOwner::Unknown,
        })
    }

    /// Whether the site writes the owner of a candidate, as `Local.make()` does.
    fn writes_candidate(
        &self,
        written: Option<&WrittenOwner<'_>>,
        candidates: &[i64],
    ) -> Result<bool> {
        let Some(Ok(owner)) = written.map(|owner| std::str::from_utf8(owner.name)) else {
            return Ok(false);
        };
        for &id in candidates {
            let container: Option<String> = self
                .store
                .conn
                .prepare_cached("SELECT container FROM definitions WHERE id=?1")?
                .query_row([id], |row| row.get(0))?;
            if owner_name(container.as_deref()).as_deref() == Some(owner) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn list_names_owner(&mut self, candidates: &Rc<[i64]>) -> Result<bool> {
        if let Some(&known) = self.lists.get(candidates) {
            return Ok(known);
        }
        let mut names_owner = false;
        for &id in candidates.iter() {
            names_owner = self.names_owner(id)?;
            if names_owner {
                break;
            }
        }
        self.lists.insert(Rc::clone(candidates), names_owner);
        Ok(names_owner)
    }

    fn names_owner(&mut self, id: i64) -> Result<bool> {
        if let Some(&known) = self.definitions.get(&id) {
            return Ok(known);
        }
        let mut statement = self.store.conn.prepare_cached(
            "SELECT f.path,d.container FROM definitions d JOIN files f ON f.id=d.file_id WHERE d.id=?1",
        )?;
        let (path, container): (String, Option<String>) =
            statement.query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let named = self.name.matches(&path, container.as_deref()).is_some();
        self.definitions.insert(id, named);
        Ok(named)
    }
}

/// Whether a written owner is a keyword for whatever surrounds the site, or for its
/// parent, and so does not say which type or module that is.
fn names_enclosing(owner: &[u8], provenance: &str) -> bool {
    // PHP keywords ignore case; elsewhere `Parent` is an ordinary type name.
    let php = provenance.starts_with("php_");
    [
        &b"self"[..],
        b"Self",
        b"super",
        b"crate",
        b"static",
        b"parent",
    ]
    .iter()
    .any(|keyword| owner == *keyword || php && owner.eq_ignore_ascii_case(keyword))
}

/// The identifier written directly before a name.
pub(super) struct WrittenOwner<'s> {
    pub name: &'s [u8],
    /// Joined by `::` (`A::b`, `A::<T>::b`), so it names a type or module.
    pub scoped: bool,
}

pub(super) fn written_owner(source: &[u8], start: usize) -> Option<WrittenOwner<'_>> {
    let before = source.get(..start)?.trim_ascii_end();
    let (mut owner, scoped) = match before.strip_suffix(b"::") {
        Some(owner) => (owner, true),
        None => (
            before
                .strip_suffix(b".")
                .or_else(|| before.strip_suffix(b":"))?,
            false,
        ),
    };
    owner = owner.trim_ascii_end();
    if owner.ends_with(b">") {
        let mut depth = 0i32;
        let open = owner.iter().rposition(|byte| {
            match byte {
                b'>' => depth += 1,
                b'<' => depth -= 1,
                _ => {}
            }
            depth == 0
        })?;
        owner = &owner[..open];
        owner = owner.strip_suffix(b"::").unwrap_or(owner);
    }
    let start = owner
        .iter()
        .rposition(|&byte| !(byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80))
        .map_or(0, |index| index + 1);
    (start < owner.len()).then(|| WrittenOwner {
        name: &owner[start..],
        scoped,
    })
}
