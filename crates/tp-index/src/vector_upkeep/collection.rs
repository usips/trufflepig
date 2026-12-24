//! Marks the vectors every root still uses and deletes the others. Any root whose
//! index cannot tell what it uses stops the pass before anything is recorded.
use super::{CollectedStore, FileLock, VectorUpkeep, root_caches::RootCache};
use crate::{
    index_error::Result,
    store::{
        index_readiness::{CompleteIndex, IndexReadiness, index_readiness},
        region_bodies::RegionBodies,
    },
};
use std::collections::HashSet;
use tp_semantic::{
    ContentKey,
    embedding_store::{Collected, EmbeddingStore, StoreLocation},
};

pub(super) const LEASE_FILE: &str = "collect.lock";

pub(super) fn collect(
    location: &StoreLocation,
    members: &[&RootCache],
    now: i64,
    report: &mut VectorUpkeep,
) {
    match try_collect(location, members, now, report) {
        Ok(Some(outcome)) => report.collected.push(CollectedStore {
            store: location.directory().to_owned(),
            outcome,
        }),
        Ok(None) => {}
        Err(error) => report.deferred.push(super::CacheReason {
            cache: location.directory().to_owned(),
            reason: error.to_string(),
        }),
    }
}

/// `None` when the store does not exist, is not due, is being collected, or a root
/// deferred the pass.
fn try_collect(
    location: &StoreLocation,
    members: &[&RootCache],
    now: i64,
    report: &mut VectorUpkeep,
) -> Result<Option<Collected>> {
    if !EmbeddingStore::exists(location)? {
        return Ok(None);
    }
    let Some(_lease) = FileLock::try_exclusive(&location.directory().join(LEASE_FILE))? else {
        return Ok(None);
    };
    let mut store = EmbeddingStore::open(location)?;
    if !store.collection_due(now)? {
        return Ok(None);
    }
    let mut indexes = Vec::with_capacity(members.len());
    let deferred = report.deferred.len();
    for member in members {
        match index_readiness(&member.path) {
            IndexReadiness::NeverIndexed => {}
            IndexReadiness::Incomplete(reason) => report.deferred.push(member.because(reason)),
            IndexReadiness::Complete(index) => indexes.push((*member, index)),
        }
    }
    if report.deferred.len() > deferred || indexes.is_empty() {
        return Ok(None);
    }
    let mut live = LiveKeys::default();
    for (member, index) in &indexes {
        if let Err(error) = live.add(index) {
            report
                .deferred
                .push(member.because(format!("its index is unreadable: {error}")));
        }
    }
    if report.deferred.len() > deferred {
        return Ok(None);
    }
    let publications: Vec<_> = indexes
        .into_iter()
        .map(|(member, index)| (member, index.publication))
        .collect();
    let still_current = || {
        publications.iter().all(|(member, publication)| {
            matches!(index_readiness(&member.path), IndexReadiness::Complete(index)
                if index.publication == *publication)
        })
    };
    Ok(Some(store.collect(&live.keys, now, still_current)?))
}

/// Content keys in use. Checkouts share most revisions, so each region of one
/// revision is hashed once.
#[derive(Default)]
struct LiveKeys {
    keys: HashSet<ContentKey>,
    hashed: HashSet<RegionText>,
}

/// A region's text, which its content revision and span determine.
#[derive(PartialEq, Eq, Hash)]
struct RegionText {
    revision: String,
    start: u32,
    end: u32,
}

impl LiveKeys {
    fn add(&mut self, index: &CompleteIndex) -> Result<()> {
        let mut statement = index.conn.prepare(
            "SELECT f.revision,r.start,r.end FROM regions r JOIN files f ON f.id=r.file_id
             WHERE f.revision IS NOT NULL ORDER BY r.file_id,r.id",
        )?;
        let mut bodies = RegionBodies::new(&index.conn)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let region = RegionText {
                revision: row.get(0)?,
                start: row.get(1)?,
                end: row.get(2)?,
            };
            if self.hashed.contains(&region) {
                continue;
            }
            let body = bodies.read(&region.revision, region.start, region.end)?;
            self.keys.insert(ContentKey::of(&body));
            self.hashed.insert(region);
        }
        Ok(())
    }
}
