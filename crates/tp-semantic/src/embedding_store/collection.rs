//! Deletes vectors no root uses. The caller proves that `live` covers every root.
use super::{BATCH_ROWS, EmbeddingStore, store_file};
use crate::{content_identity::ContentKey, semantic_error::Result};
use rusqlite::params;
use std::collections::HashSet;

/// Shortest time between two collections of one store.
pub const COLLECTION_INTERVAL_SECONDS: i64 = 24 * 60 * 60;
/// A vector goes once collections this far apart both found it unused.
pub const UNUSED_GRACE_SECONDS: i64 = 24 * 60 * 60;
/// Pages freed per transaction, 4 MiB.
const VACUUM_PAGES: u32 = 256;
const COLLECTED_AT: &str = "collected_at";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Collected {
    pub stored: u64,
    pub unused: u64,
    pub removed: u64,
}

impl EmbeddingStore {
    pub fn collection_due(&self, now: i64) -> Result<bool> {
        Ok(store_file::read_time(&self.db, COLLECTED_AT)?
            .is_none_or(|collected| now - collected >= COLLECTION_INTERVAL_SECONDS))
    }

    /// Records vectors missing from `live` as unused, and deletes those recorded at
    /// least [`UNUSED_GRACE_SECONDS`] ago if `still_current` confirms that no root's
    /// index changed since `live` was read.
    pub fn collect(
        &mut self,
        live: &HashSet<ContentKey>,
        now: i64,
        still_current: impl FnOnce() -> bool,
    ) -> Result<Collected> {
        let mut outcome = Collected::default();
        let mut unused = Vec::new();
        {
            let mut statement = self.db.prepare("SELECT key FROM vectors")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                outcome.stored += 1;
                let key = row
                    .get_ref(0)?
                    .as_blob()
                    .ok()
                    .and_then(ContentKey::from_bytes);
                unused.extend(key.filter(|key| !live.contains(key)));
            }
        }
        outcome.unused = unused.len() as u64;
        let recorded = self.record_unused(live, &unused, now)?;
        let expired: Vec<_> = unused.iter().filter(|key| recorded.contains(key)).collect();
        if !expired.is_empty() && !still_current() {
            return Ok(outcome);
        }
        for batch in expired.chunks(BATCH_ROWS) {
            let tx = self.db.transaction()?;
            for key in batch {
                outcome.removed +=
                    tx.execute("DELETE FROM vectors WHERE key=?1", [key.as_bytes()])? as u64;
                tx.execute("DELETE FROM unused WHERE key=?1", [key.as_bytes()])?;
            }
            tx.commit()?;
        }
        store_file::write_time(&self.db, COLLECTED_AT, now)?;
        if outcome.removed > 0 {
            self.release_free_pages()?;
        }
        Ok(outcome)
    }

    /// Returns free pages to the filesystem in short transactions.
    fn release_free_pages(&self) -> Result<()> {
        let free_pages = || -> Result<i64> {
            Ok(self
                .db
                .pragma_query_value(None, "freelist_count", |row| row.get(0))?)
        };
        let mut free = free_pages()?;
        while free > 0 {
            // Each step frees one page, so the statement must run to its end.
            let mut vacuum = self
                .db
                .prepare_cached(&format!("PRAGMA incremental_vacuum({VACUUM_PAGES})"))?;
            let mut steps = vacuum.query([])?;
            while steps.next()?.is_some() {}
            drop(steps);
            let left = free_pages()?;
            if left >= free {
                break;
            }
            free = left;
        }
        self.db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    /// Updates the unused record and returns the keys that passed their grace.
    fn record_unused(
        &mut self,
        live: &HashSet<ContentKey>,
        unused: &[ContentKey],
        now: i64,
    ) -> Result<HashSet<ContentKey>> {
        let mut expired = HashSet::new();
        let mut used_again = Vec::new();
        {
            let mut statement = self.db.prepare("SELECT key,since FROM unused")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let Some(key) = ContentKey::from_bytes(row.get_ref(0)?.as_blob().unwrap_or(&[]))
                else {
                    continue;
                };
                if live.contains(&key) {
                    used_again.push(key);
                } else if now - row.get::<_, i64>(1)? >= UNUSED_GRACE_SECONDS {
                    expired.insert(key);
                }
            }
        }
        for batch in used_again.chunks(BATCH_ROWS) {
            let tx = self.db.transaction()?;
            for key in batch {
                tx.execute("DELETE FROM unused WHERE key=?1", [key.as_bytes()])?;
            }
            tx.commit()?;
        }
        for batch in unused.chunks(BATCH_ROWS) {
            let tx = self.db.transaction()?;
            for key in batch {
                tx.prepare_cached("INSERT OR IGNORE INTO unused VALUES(?1,?2)")?
                    .execute(params![key.as_bytes(), now])?;
            }
            tx.commit()?;
        }
        Ok(expired)
    }
}
