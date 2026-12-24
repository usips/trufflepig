//! Sequence-gated inbox waiting and bounded waiter admission.

use super::{BoardHost, board_writer::recover_lock};
use crate::board_transport_error::{BoardTransportError, Result};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use tp_board_domain::{
    board_ids::EventSeq,
    board_protocol::{BoardOp, BoardReply, BoardRequest, BoardResult, InboxWait},
};
use tp_kernel::coded_error::CodedFailure;
use tp_runtime::query_deadline::QueryDeadline;

/// Inbox waiters one host parks at once. Each holds its router worker, so the
/// router board lane keeps at least as many workers again for other requests.
pub const BOARD_INBOX_WAITER_LIMIT: usize = 4;
const MAX_INBOX_WAIT: Duration = Duration::from_secs(15);
/// Least time a poll gets, so a wait ending beside a write still looks once more.
const LAST_POLL_WAIT: Duration = Duration::from_millis(100);

impl BoardHost {
    /// Inbox waiters currently holding a permit, for lane-capacity tests.
    #[doc(hidden)]
    pub fn parked_inbox_waiters(&self) -> usize {
        self.inner.waiters.load(Ordering::Acquire)
    }

    /// A one-shot rendezvous before the wait releases the sequence mutex.
    #[cfg(test)]
    pub(crate) fn next_inbox_wait_barrier(&self) -> std::sync::mpsc::Receiver<()> {
        let (entered, ready) = std::sync::mpsc::sync_channel(0);
        *recover_lock(&self.inner.next_inbox_wait) = Some(entered);
        ready
    }

    pub(super) fn wait_inbox(
        &self,
        request: &BoardRequest,
        deadline: &QueryDeadline,
    ) -> Result<BoardReply> {
        let mut reply = match self.handle_by(request, deadline) {
            Ok(reply) => reply,
            Err(error) if waiter_transient(&error) => {
                let BoardOp::Inbox { after, scope, .. } = &request.op else {
                    return Err(error);
                };
                let cursor = after.unwrap_or(EventSeq::new(0));
                let config = self.config()?;
                return Ok(BoardReply::new(
                    format!("local:{}", config.db_path.display()),
                    BoardResult::Inbox(Box::new(tp_board_domain::board_protocol::InboxReply {
                        scope: scope.clone(),
                        actor: request.actor.clone(),
                        cursor,
                        events: Vec::new(),
                        open: Vec::new(),
                        latest: cursor,
                        scanned_through: cursor,
                        advancing: false,
                        open_omitted: 0,
                        open_omitted_lower_bound: false,
                        query_truncated: false,
                        wait: InboxWait::Timeout,
                    })),
                ));
            }
            Err(error) => return Err(error),
        };
        if inbox_has_events(&reply) {
            set_wait(&mut reply, InboxWait::Ready);
            return Ok(reply);
        }
        let Some(_permit) = BoardInboxWaiterPermit::acquire(&self.inner.waiters) else {
            set_wait(&mut reply, InboxWait::Busy);
            return Ok(reply);
        };
        let timeout = deadline
            .remaining()
            .saturating_sub(Duration::from_secs(2))
            .min(MAX_INBOX_WAIT);
        let expires = Instant::now() + timeout;
        let mut observed = recover_lock(&self.inner.sequence);
        loop {
            let known = match &reply.result {
                BoardResult::Inbox(inbox) => inbox.latest,
                _ => EventSeq::new(0),
            };
            let remaining = expires.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                set_wait(&mut reply, InboxWait::Timeout);
                return Ok(reply);
            }
            if *observed <= known {
                #[cfg(test)]
                if let Some(entered) = recover_lock(&self.inner.next_inbox_wait).take() {
                    // A dropped receiver releases a failed test's sender as well.
                    let _ = entered.send(());
                }
                let (guard, _) = self
                    .inner
                    .changed
                    .wait_timeout(observed, remaining.min(Duration::from_secs(1)))
                    .unwrap_or_else(|poisoned| {
                        let (mut guard, timeout) = poisoned.into_inner();
                        *guard = EventSeq::default();
                        self.inner.sequence.clear_poison();
                        (guard, timeout)
                    });
                observed = guard;
            }
            drop(observed);
            // A slow poll spends the wait it has left. Abandoning a stored change
            // would report a timeout for an event the caller is waiting for.
            let polling = deadline.capped(
                expires
                    .saturating_duration_since(Instant::now())
                    .max(LAST_POLL_WAIT),
            );
            let sequence = match self.max_seq_by(&polling) {
                Ok(sequence) => sequence,
                Err(error) if waiter_transient(&error) => {
                    set_wait(&mut reply, InboxWait::Timeout);
                    return Ok(reply);
                }
                Err(error) => return Err(error),
            };
            if sequence > known {
                reply = match self.handle_by(request, &polling) {
                    Ok(reply) => reply,
                    Err(error) if waiter_transient(&error) => {
                        set_wait(&mut reply, InboxWait::Timeout);
                        return Ok(reply);
                    }
                    Err(error) => return Err(error),
                };
                if inbox_has_events(&reply) {
                    set_wait(&mut reply, InboxWait::Ready);
                    return Ok(reply);
                }
            }
            observed = recover_lock(&self.inner.sequence);
        }
    }
}

pub(super) struct BoardInboxWaiterPermit<'a>(&'a AtomicUsize);
impl<'a> BoardInboxWaiterPermit<'a> {
    pub(super) fn acquire(waiters: &'a AtomicUsize) -> Option<Self> {
        waiters
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < BOARD_INBOX_WAITER_LIMIT).then_some(count + 1)
            })
            .ok()?;
        Some(Self(waiters))
    }
}
impl Drop for BoardInboxWaiterPermit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
pub(super) fn inbox_has_events(reply: &BoardReply) -> bool {
    matches!(&reply.result, BoardResult::Inbox(inbox) if !inbox.events.is_empty())
}
fn set_wait(reply: &mut BoardReply, wait: InboxWait) {
    if let BoardResult::Inbox(inbox) = &mut reply.result {
        inbox.wait = wait;
    }
}

pub(super) fn waiter_transient(error: &BoardTransportError) -> bool {
    error.has_code(tp_kernel::coded_error::ErrorCode::TimedOut)
        || error.classify_board_error()
            == Some(tp_board_domain::board_protocol::BoardErrorCode::DatabaseLocked)
}
