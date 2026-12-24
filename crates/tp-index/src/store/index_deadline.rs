use crate::index_error::{IndexError, Result};
use rusqlite::Connection;
use std::time::Duration;
use tp_kernel::coded_error::{CodedFailure, ErrorCode};
use tp_runtime::query_deadline::QueryDeadline;

pub(super) const SQLITE_PROGRESS_STEPS: i32 = 4_096;
pub(super) const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const SQLITE_DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest maintenance slice one inline read spends; a read that waits for a held
/// writer lease lasts at least this long.
pub const INLINE_MAINTENANCE_MAX: Duration = Duration::from_secs(2);
const INLINE_MAINTENANCE_RESERVE: Duration = Duration::from_millis(250);

pub(super) fn inline_maintenance_eligibility() -> Duration {
    INLINE_MAINTENANCE_MAX.saturating_sub(INLINE_MAINTENANCE_RESERVE)
}

/// The next member's maintenance slice within what `deadline` has left.
pub fn inline_maintenance_deadline(deadline: &QueryDeadline) -> QueryDeadline {
    deadline.capped(inline_slice(deadline.remaining()))
}

/// Every slice leaves [`INLINE_MAINTENANCE_RESERVE`] of the original budget.
fn inline_slice(remaining: Duration) -> Duration {
    remaining
        .saturating_sub(INLINE_MAINTENANCE_RESERVE)
        .min(INLINE_MAINTENANCE_MAX)
}

pub(super) fn check(deadline: &QueryDeadline) -> Result<()> {
    if deadline.expired() {
        return Err(coded!(TimedOut, "query deadline expired").into());
    }
    Ok(())
}

pub(super) fn install(conn: &mut Connection, deadline: &QueryDeadline) -> Result<()> {
    check(deadline)?;
    attach(conn, deadline)?;
    check(deadline)
}

/// Installs the deadline's busy timeout and progress handler without checking expiry.
pub(super) fn attach(conn: &mut Connection, deadline: &QueryDeadline) -> Result<()> {
    conn.busy_timeout(deadline.cap(SQLITE_BUSY_TIMEOUT))?;
    let progress_deadline = deadline.clone();
    conn.progress_handler(
        SQLITE_PROGRESS_STEPS,
        Some(move || progress_deadline.expired()),
    )?;
    Ok(())
}

pub(super) fn clear(conn: &mut Connection) -> Result<()> {
    conn.progress_handler(0, None::<fn() -> bool>)?;
    conn.busy_timeout(SQLITE_DEFAULT_BUSY_TIMEOUT)?;
    Ok(())
}

/// Removes the progress handler for a COMMIT that expiry must not abort while
/// keeping the busy timeout capped by the slice deadline.
pub(super) fn suspend_for_commit(conn: &mut Connection, deadline: &QueryDeadline) -> Result<()> {
    conn.progress_handler(0, None::<fn() -> bool>)?;
    conn.busy_timeout(deadline.cap(SQLITE_BUSY_TIMEOUT))?;
    Ok(())
}

pub(super) fn classify(deadline: &QueryDeadline, error: IndexError) -> IndexError {
    let error = error.classify_deadline(deadline);
    if deadline.expired() && !ErrorCode::TimedOut.matches(&error) {
        error
            .wrap_coded(|| coded!(TimedOut, "query deadline expired"))
            .into()
    } else {
        error
    }
}

pub(super) fn is_deadline_interruption(error: &IndexError) -> bool {
    ErrorCode::TimedOut.is_anywhere_in_failure(error) || error.is_sqlite_interrupted()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slices_share_the_original_budget_and_never_renew_it() {
        let ms = Duration::from_millis;
        for (budget, slices) in [
            (ms(750), [ms(500), Duration::ZERO, Duration::ZERO]),
            (ms(5_000), [ms(2_000), ms(2_000), ms(750)]),
            (ms(20_000), [ms(2_000); 3]),
            (ms(250), [Duration::ZERO; 3]),
        ] {
            let mut remaining = budget;
            for slice in slices {
                assert_eq!(inline_slice(remaining), slice, "{budget:?} {remaining:?}");
                remaining -= slice;
                assert!(remaining >= INLINE_MAINTENANCE_RESERVE, "{budget:?}");
            }
        }
    }
}
