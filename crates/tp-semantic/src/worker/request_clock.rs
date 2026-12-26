//! Query requests inherit an absolute deadline. Control and background clocks start after hashing.
use super::protocol::{Handshake, WorkerCommand, WorkerRequest};
use crate::{runtime_config::InferenceConfig, semantic_error::Result};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tp_kernel::coded_error::CodedContext;
#[cfg(feature = "semantic")]
use tp_runtime::{build_identity::BuildIdentity, query_deadline::QueryDeadline};

/// One request's handshake and the deadline of its exchange.
pub(super) struct RequestClock {
    handshake: Handshake,
    pub(super) deadline: Instant,
}

impl RequestClock {
    /// Allows `limit` for the exchange.
    pub(super) fn start(config: &InferenceConfig, limit: Duration) -> Self {
        Self::after(|| Handshake::for_config(config), limit)
    }

    fn after(handshake: impl FnOnce() -> Handshake, limit: Duration) -> Self {
        let handshake = handshake();
        Self {
            handshake,
            deadline: Instant::now() + limit,
        }
    }

    /// Ends the exchange no later than `caller`, whose clock also covers the handshake.
    #[cfg(feature = "semantic")]
    pub(super) fn until(config: &InferenceConfig, caller: &QueryDeadline) -> Result<Self> {
        let wait = caller.capped(super::QUEUE_LIMIT);
        let build = BuildIdentity::current()
            .build_id_until(&wait)
            .with_coded_context(|| coded!(SemanticWorker, "start executable digest"))?;
        if caller.expired() {
            return Err(coded!(SemanticTimeout, "query expired before worker handshake").into());
        }
        let build = build.with_coded_context(|| {
            coded!(
                SemanticLoading,
                "worker handshake is computing executable identity"
            )
        })?;
        Ok(Self {
            handshake: Handshake::with_build(config, build),
            deadline: caller.expires_at(),
        })
    }

    pub(super) fn request(&self, command: WorkerCommand) -> WorkerRequest {
        WorkerRequest {
            handshake: self.handshake.clone(),
            command,
        }
    }

    /// The deadline as the worker reads it, in Unix milliseconds.
    pub(super) fn unix_deadline_ms(&self) -> Result<u64> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(
                coded!(SemanticTimeout, "request exceeded its deadline before send").into(),
            );
        }
        Ok(SystemTime::now()
            .checked_add(remaining)
            .with_coded_context(|| coded!(SemanticWorker, "system clock overflow"))?
            .duration_since(UNIX_EPOCH)
            .with_coded_context(|| coded!(SemanticWorker, "system clock precedes unix epoch"))?
            .as_millis() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_millis(500);

    /// A handshake that takes longer than the exchange may.
    fn slow_handshake() -> Handshake {
        std::thread::sleep(LIMIT + Duration::from_millis(50));
        Handshake::for_config(&InferenceConfig::default())
    }

    #[test]
    fn a_slow_handshake_leaves_the_whole_limit() {
        let called = Instant::now();
        let clock = RequestClock::after(slow_handshake, LIMIT);
        assert!(clock.deadline - called >= LIMIT * 2);
    }

    #[cfg(feature = "semantic")]
    #[test]
    fn a_query_handshake_cannot_extend_the_callers_deadline() {
        let config = InferenceConfig::default();
        let caller = QueryDeadline::after(LIMIT);
        let clock = RequestClock::until(&config, &caller).unwrap();
        assert_eq!(clock.deadline, caller.expires_at());
        assert_eq!(clock.handshake, Handshake::for_config(&config));
        let expired = QueryDeadline::after(Duration::ZERO);
        let Err(error) = RequestClock::until(&config, &expired) else {
            panic!("an expired caller must not reach the worker")
        };
        assert!(
            error.to_string().starts_with("semantic_timeout:"),
            "{error}"
        );
    }
}
