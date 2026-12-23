//! Decides which unresolved sites of a qualified `refs A::b` belong to `A`.
use crate::{index_error::Result, search::qualified_name::QualifiedName, store::Store};
use std::collections::HashMap;

/// Longest candidate list the resolver stores. A list this long was cut, so it
/// neither proves nor rules out an owner.
pub(super) const CUT_CANDIDATES: usize = 64;

/// Whose definition an unresolved site of `refs A::b` names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SiteOwner {
    Named,
    Other,
    /// `value.b()` or `Self::b()` with no complete candidate list.
    Unknown,
}

/// Judges unresolved sites from the owner their source writes and from complete
/// candidate lists; sites share few lists, so each is checked once.
pub(super) struct SiteOwners<'a> {
    store: &'a Store,
    name: &'a QualifiedName,
    lists: HashMap<String, bool>,
}

impl<'a> SiteOwners<'a> {
    pub(super) fn new(store: &'a Store, name: &'a QualifiedName) -> Self {
        Self {
            store,
            name,
            lists: HashMap::new(),
        }
    }

    pub(super) fn judge(
        &mut self,
        source: &[u8],
        start: usize,
        candidates: &str,
    ) -> Result<SiteOwner> {
        let written = written_owner(source, start);
        if written
            .as_ref()
            .is_some_and(|owner| owner.name == self.name.owner_hint().as_bytes())
        {
            return Ok(SiteOwner::Named);
        }
        let listed = candidates.bytes().filter(|&byte| byte == b',').count() + 1;
        if candidates != "[]" && listed < CUT_CANDIDATES {
            return Ok(if self.list_names_owner(candidates)? {
                SiteOwner::Named
            } else {
                SiteOwner::Other
            });
        }
        Ok(match written {
            Some(owner) if owner.scoped && owner.name != b"Self" => SiteOwner::Other,
            _ => SiteOwner::Unknown,
        })
    }

    pub(super) fn list_names_owner(&mut self, candidates: &str) -> Result<bool> {
        if let Some(&known) = self.lists.get(candidates) {
            return Ok(known);
        }
        let ids: Vec<i64> = serde_json::from_str(candidates)?;
        let mut names_owner = false;
        for id in ids {
            let (path, container): (String, Option<String>) = self.store.conn.query_row(
                "SELECT f.path,d.container FROM definitions d JOIN files f ON f.id=d.file_id WHERE d.id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if self.name.matches(&path, container.as_deref()).is_some() {
                names_owner = true;
                break;
            }
        }
        self.lists.insert(candidates.to_owned(), names_owner);
        Ok(names_owner)
    }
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
