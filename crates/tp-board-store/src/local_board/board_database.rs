//! Secure durable database creation and forward-only schema migrations.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::Connection;

use super::{BoardError, invalid, sql_error};
use tp_board_domain::board_protocol::BoardErrorCode;

mod board_read_open;
mod board_schema;
mod database_path;

pub(super) use board_read_open::open_read_with_timeout;
pub use board_schema::SCHEMA_VERSION;
#[cfg(test)]
use board_schema::{
    SCHEMA_V1, SCHEMA_V2, SCHEMA_V3, SCHEMA_V4, SCHEMA_V5, SCHEMA_V6, SCHEMA_V7, SCHEMA_V8,
    SCHEMA_V9, SCHEMA_V10, SCHEMA_V11, SCHEMA_V12, SCHEMA_V13, SCHEMA_V14,
};

/// Bytes a writable connection keeps of its WAL after a checkpoint resets it.
pub(super) const BOARD_JOURNAL_SIZE_LIMIT: i64 = 64 * 1024 * 1024;

#[cfg(test)]
pub(super) fn open(path: &Path) -> Result<(Connection, PathBuf), BoardError> {
    open_with_timeout(path, Duration::from_secs(5))
}

fn migration_step(from: i64) -> Result<&'static str, BoardError> {
    board_schema::migration_step(from)
        .ok_or_else(|| unavailable(format!("missing schema migration from version {from}")))
}

/// Builds a stale fixture by applying migration steps up to `version`, for
/// migration tests; skips the open path's permission and journal checks.
#[doc(hidden)]
pub fn seed_storage_schema(path: &Path, version: i64) -> Result<(), BoardError> {
    let connection = Connection::open(path).map_err(sql_error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|error| io_error(&error))?;
    }
    for from in 0..version {
        connection
            .execute_batch(migration_step(from)?)
            .map_err(sql_error)?;
    }
    connection
        .pragma_update(None, "user_version", version)
        .map_err(sql_error)?;
    Ok(())
}

pub(super) fn open_with_timeout(
    path: &Path,
    timeout: Duration,
) -> Result<(Connection, PathBuf), BoardError> {
    let deadline = Instant::now() + timeout.min(Duration::from_secs(5));
    let resolved = database_path::prepare_database_path(path)?;
    let mut conn = Connection::open(&resolved).map_err(sql_error)?;
    let version: i64 = retry_busy(&conn, deadline, || {
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
    })?;
    if version > SCHEMA_VERSION {
        return Err(BoardError::new(
            BoardErrorCode::SchemaNewer,
            format!("schema version {version} is newer than supported {SCHEMA_VERSION}"),
        ));
    }
    let journal: String = retry_busy(&conn, deadline, || {
        conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
    })?;
    if !journal.eq_ignore_ascii_case("wal") {
        return Err(unavailable("database cannot enable WAL journal mode"));
    }
    retry_busy(&conn, deadline, || {
        conn.execute_batch(&format!(
            "PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA journal_size_limit={BOARD_JOURNAL_SIZE_LIMIT};"
        ))
    })?;
    conn.busy_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(sql_error)?;
    #[cfg(test)]
    tests::upgrade_schema_before_lock(&resolved);
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(sql_error)?;
    apply_migrations_and_meta(&tx, &resolved)?;
    tx.commit().map_err(sql_error)?;
    conn.busy_timeout(timeout.min(Duration::from_secs(5)))
        .map_err(sql_error)?;
    Ok((conn, resolved))
}

fn apply_migrations_and_meta(
    tx: &rusqlite::Transaction<'_>,
    resolved: &Path,
) -> Result<(), BoardError> {
    let locked_version: i64 = tx
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(sql_error)?;
    if locked_version > SCHEMA_VERSION {
        return Err(BoardError::new(
            BoardErrorCode::SchemaNewer,
            "database schema became newer than supported",
        ));
    }
    for version in locked_version..SCHEMA_VERSION {
        slowed_migration_step();
        tx.execute_batch(migration_step(version)?)
            .map_err(sql_error)?;
        tx.pragma_update(None, "user_version", version + 1)
            .map_err(sql_error)?;
    }
    tx.execute(
        concat!(
            "INSERT INTO board_meta(key,value) VALUES('resolved_path',?1) ON CONFLICT(key) ",
            "DO UPDATE SET value=excluded.value"
        ),
        [resolved.to_string_lossy().as_ref()],
    )
    .map_err(sql_error)?;
    // The database identity is minted once and never rotated: existing stores
    // backfill on their next writable open, with no schema migration.
    let board_uuid = uuid::Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO board_meta(key,value) VALUES('board_uuid',?1) ON CONFLICT(key) DO NOTHING",
        [&board_uuid],
    )
    .map_err(sql_error)?;
    Ok(())
}

fn retry_busy<T>(
    conn: &Connection,
    deadline: Instant,
    mut operation: impl FnMut() -> rusqlite::Result<T>,
) -> Result<T, BoardError> {
    loop {
        conn.busy_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(sql_error)?;
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) => {
                let busy = matches!(
                    &error,
                    rusqlite::Error::SqliteFailure(code, _)
                        if matches!(code.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                );
                let remaining = deadline.saturating_duration_since(Instant::now());
                if !busy || remaining.is_zero() {
                    return Err(sql_error(error));
                }
                // Journal-mode lock promotion can fail without invoking SQLite's busy handler.
                std::thread::sleep(remaining.min(Duration::from_millis(1)));
            }
        }
    }
}

/// Sleeps once per applied migration step while the router test holds
/// migration open; unset outside that test, so migration timing never changes.
fn slowed_migration_step() {
    let delay = std::env::var("TRUFFLEPIG_SYSTEM_TEST_MIGRATION_STEP_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    if delay > 0 {
        std::thread::sleep(std::time::Duration::from_millis(delay));
    }
}

fn io_error(error: &std::io::Error) -> BoardError {
    unavailable(error.to_string())
}

fn unavailable(message: impl Into<String>) -> BoardError {
    invalid(BoardErrorCode::BoardUnavailable, message)
}

#[cfg(test)]
pub(super) fn legacy_schema() -> &'static str {
    SCHEMA_V1
}
