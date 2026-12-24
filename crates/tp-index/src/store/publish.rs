//! Publishes a staged index into the live index in one transaction
//! ([publication storage](../../docs/index-storage-contract.md#publication-storage)).
//! Only rows of added, removed, and differing files change.
mod diff_writes;
mod observation_journal;
mod publication_diff;
mod resolver_rows;
mod stored_blobs;

pub(super) use observation_journal::{create_journal, observations_since};

use super::interning::prune_interned;
use super::{Coverage, Publication, published_contract, regions};
use crate::index_error::{IndexError, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

/// FTS5 drops delete markers only when a merge reaches its oldest segment, so
/// `optimize` runs once the documents changed since the last one reach this
/// fraction of all documents; automerge bounds segment counts in between.
const OPTIMIZE_CHURN_DIVISOR: i64 = 4;

pub(super) fn publish(
    conn: &mut Connection,
    staged: &Path,
    coverage: &Coverage,
    fingerprint: &str,
    publication: &Publication,
) -> Result<()> {
    conn.execute(
        "ATTACH DATABASE ?1 AS staged",
        [staged
            .to_str()
            .ok_or_else(|| IndexError::msg("non-UTF8 cache directory"))?],
    )?;
    // Files are inserted and deleted together with their rows; per-row foreign
    // key probes would only repeat what the diff already guarantees.
    let result = conn
        .execute_batch("PRAGMA foreign_keys=OFF;")
        .map_err(Into::into)
        .and_then(|()| publish_attached(conn, coverage, fingerprint, publication));
    let restored = conn.execute_batch("PRAGMA foreign_keys=ON;");
    let detach = conn.execute_batch("DETACH DATABASE staged");
    result?;
    restored?;
    detach?;
    Ok(())
}

fn publish_attached(
    conn: &mut Connection,
    coverage: &Coverage,
    fingerprint: &str,
    publication: &Publication,
) -> Result<()> {
    let transaction = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    observation_journal::append_observations(&transaction, publication)?;
    let diff = publication_diff::plan(&transaction)?;
    let churn = diff_writes::apply(&transaction, &diff)?;
    if diff.is_first_load() {
        #[cfg(feature = "semantic")]
        super::region_keys::record_contract(&transaction)?;
        set_meta(&transaction, "documents_churn", "0")?;
    } else {
        compact_documents(&transaction, churn.changed)?;
    }
    transaction
        .execute_batch("UPDATE meta SET value=CAST(value AS INTEGER)+1 WHERE key='generation';")?;
    transaction.execute(
        "UPDATE meta SET value=?1 WHERE key='coverage'",
        [serde_json::to_string(coverage)?],
    )?;
    set_meta(&transaction, "fingerprint", fingerprint)?;
    set_meta(&transaction, "regions_contract", &regions::contract())?;
    set_meta(
        &transaction,
        "rows_contract",
        &published_contract::rows_contract(),
    )?;
    let mut publication = publication.clone();
    publication.capture_completed_ms = timestamp_ms()?.max(publication.capture_started_ms);
    set_meta(
        &transaction,
        "publication",
        &serde_json::to_string(&publication)?,
    )?;
    transaction.commit()?;
    Ok(())
}

/// Bounds FTS5 delete markers to a quarter of the documents, amortizing each
/// `optimize` and interned-text prune over the churn that made it necessary.
fn compact_documents(tx: &Connection, changed: usize) -> Result<()> {
    if changed == 0 {
        return Ok(());
    }
    let previous: i64 = tx
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key='documents_churn'",
            [],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let churn = previous.saturating_add(i64::try_from(changed)?);
    let total: i64 = tx.query_row("SELECT count(*) FROM main.regions", [], |row| row.get(0))?;
    let churn = if churn.saturating_mul(OPTIMIZE_CHURN_DIVISOR) >= total.max(1) {
        tx.execute_batch("INSERT INTO main.documents(documents) VALUES('optimize');")?;
        prune_interned(tx)?;
        0
    } else {
        churn
    };
    set_meta(tx, "documents_churn", &churn.to_string())
}

fn set_meta(tx: &Connection, key: &str, value: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub(super) fn timestamp_ms() -> Result<u64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| IndexError::msg(error.to_string()))?
        .as_millis()
        .try_into()?)
}
