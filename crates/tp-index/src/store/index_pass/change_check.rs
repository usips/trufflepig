//! Looking for changes before a bounded pass creates its preparation database.
use crate::index_error::Result;
use crate::store::{Coverage, Store, index_checkpoint, php_resolver, publish, scan};
use rusqlite::OptionalExtension;
use std::collections::BTreeSet;
use tp_runtime::query_deadline::QueryDeadline;

pub(in crate::store) struct ObservedTree {
    pub capture_started_ms: u64,
    pub observation: scan::TreeObservation,
}

pub(in crate::store) enum PreparationNeed {
    Unchanged(Coverage),
    Changed(Box<ObservedTree>),
}

impl Store {
    pub(super) fn observe_tree(
        &self,
        damaged: &BTreeSet<String>,
        deadline: Option<&QueryDeadline>,
    ) -> Result<ObservedTree> {
        Ok(ObservedTree {
            capture_started_ms: publish::timestamp_ms()?,
            observation: scan::TreeObservation::observe(
                &self.conn,
                &self.index_root,
                &self.cache,
                damaged,
                deadline,
            )?,
        })
    }

    /// Looks for changes before creating a preparation database, which an unchanged
    /// tree without `damaged` rows never uses. A slice that ends here leaves an empty stage, so the next
    /// one prepares first and counts toward required maintenance.
    pub(in crate::store) fn observe_before_preparing(
        &self,
        damaged: &BTreeSet<String>,
        deadline: &QueryDeadline,
    ) -> Result<PreparationNeed> {
        let looked = (|| {
            index_checkpoint::cleanup_stale_stages(&self.cache, Some(deadline))?;
            let observed = self.observe_tree(damaged, Some(deadline))?;
            if let Some((coverage, scan_fingerprint)) = observed.observation.unchanged_tally()
                && self.is_unchanged_and_refresh(
                    &scan_fingerprint,
                    &coverage,
                    &observed.observation.stat_refresh(),
                )?
            {
                return Ok(PreparationNeed::Unchanged(coverage));
            }
            Ok(PreparationNeed::Changed(Box::new(observed)))
        })();
        if looked.is_err() && deadline.time_expired() && !deadline.cancelled() {
            index_checkpoint::reserve_stage(&self.cache)?;
        }
        looked
    }

    pub(super) fn is_unchanged_and_refresh(
        &self,
        scan_fingerprint: &str,
        coverage: &Coverage,
        stat_refresh: &scan::StatRefresh,
    ) -> Result<bool> {
        let fingerprint =
            scan::resolved_fingerprint(scan_fingerprint, php_resolver::SHARED_RESOLVER_REVISION);
        let unchanged = self.publication_unchanged(&fingerprint, coverage)?;
        if unchanged {
            stat_refresh.apply(&self.conn)?;
        }
        Ok(unchanged)
    }

    /// Whether the published index already matches this scan.
    fn publication_unchanged(&self, fingerprint: &str, coverage: &Coverage) -> Result<bool> {
        let previous: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key='fingerprint'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if previous.as_deref() != Some(fingerprint) {
            return Ok(false);
        }
        Ok(self.coverage()?.walk_failures == coverage.walk_failures
            && self.publication()?.is_some())
    }
}
