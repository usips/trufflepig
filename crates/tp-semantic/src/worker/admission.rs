use super::protocol::{MAX_INPUTS, MAX_RAW_INPUT_BYTES};
use crate::semantic_error::Result;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub const MAX_ADMITTED: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdmissionLimits {
    pub max_admitted: usize,
    pub max_raw_input_bytes: usize,
    pub max_inputs: usize,
}

impl Default for AdmissionLimits {
    fn default() -> Self {
        Self {
            max_admitted: MAX_ADMITTED,
            max_raw_input_bytes: MAX_RAW_INPUT_BYTES,
            max_inputs: MAX_INPUTS,
        }
    }
}

#[derive(Default)]
struct AdmissionState {
    queued: usize,
    inflight: usize,
    raw_input_bytes: usize,
}

#[derive(Clone)]
pub struct AdmissionController {
    limits: AdmissionLimits,
    state: Arc<Mutex<AdmissionState>>,
}

impl Default for AdmissionController {
    fn default() -> Self {
        Self::new(AdmissionLimits::default())
    }
}

fn lock_state(state: &Mutex<AdmissionState>) -> MutexGuard<'_, AdmissionState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AdmissionController {
    pub fn new(limits: AdmissionLimits) -> Self {
        Self {
            limits,
            state: Arc::new(Mutex::new(AdmissionState::default())),
        }
    }

    pub fn try_admit(&self, inputs: usize, raw_input_bytes: usize) -> Result<AdmissionTicket> {
        if inputs > self.limits.max_inputs {
            return Err(coded!(
                SemanticAdmission,
                "at most {} inputs per batch",
                self.limits.max_inputs
            )
            .into());
        }
        if raw_input_bytes > self.limits.max_raw_input_bytes {
            return Err(coded!(
                SemanticAdmission,
                "raw inputs exceed {} bytes",
                self.limits.max_raw_input_bytes
            )
            .into());
        }
        let mut state = lock_state(&self.state);
        if state.queued.saturating_add(state.inflight) >= self.limits.max_admitted {
            return Err(coded!(
                SemanticBusy,
                "{} batches already queued or in flight",
                self.limits.max_admitted
            )
            .into());
        }
        if raw_input_bytes > self.limits.max_raw_input_bytes - state.raw_input_bytes {
            return Err(coded!(SemanticBusy, "worker input byte budget exhausted").into());
        }
        state.queued += 1;
        state.raw_input_bytes += raw_input_bytes;
        Ok(AdmissionTicket {
            state: Arc::clone(&self.state),
            raw_input_bytes,
            started: false,
        })
    }

    #[cfg(test)]
    pub fn counts(&self) -> (usize, usize, usize) {
        let state = lock_state(&self.state);
        (state.queued, state.inflight, state.raw_input_bytes)
    }
}

pub struct AdmissionTicket {
    state: Arc<Mutex<AdmissionState>>,
    raw_input_bytes: usize,
    started: bool,
}

impl AdmissionTicket {
    pub fn begin(mut self) -> InflightTicket {
        let mut state = lock_state(&self.state);
        state.queued = state.queued.saturating_sub(1);
        state.inflight += 1;
        self.started = true;
        InflightTicket {
            state: Arc::clone(&self.state),
            raw_input_bytes: self.raw_input_bytes,
        }
    }
}

impl Drop for AdmissionTicket {
    fn drop(&mut self) {
        if self.started {
            return;
        }
        let mut state = lock_state(&self.state);
        state.queued = state.queued.saturating_sub(1);
        state.raw_input_bytes = state.raw_input_bytes.saturating_sub(self.raw_input_bytes);
    }
}

pub struct InflightTicket {
    state: Arc<Mutex<AdmissionState>>,
    raw_input_bytes: usize,
}

impl Drop for InflightTicket {
    fn drop(&mut self) {
        let mut state = lock_state(&self.state);
        state.inflight = state.inflight.saturating_sub(1);
        state.raw_input_bytes = state.raw_input_bytes.saturating_sub(self.raw_input_bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tp_kernel::coded_error::ErrorCode;

    #[test]
    fn shared_byte_pressure_is_retryable_but_an_oversized_batch_is_invalid() -> Result<()> {
        let admission = AdmissionController::new(AdmissionLimits {
            max_raw_input_bytes: 8,
            ..AdmissionLimits::default()
        });
        let active = admission.try_admit(1, 5)?.begin();
        let queued = admission.try_admit(1, 3)?;
        let busy = admission.try_admit(1, 1).err().unwrap();
        assert!(ErrorCode::SemanticBusy.matches(&busy));
        let oversized = admission.try_admit(1, 9).err().unwrap();
        assert!(ErrorCode::SemanticAdmission.matches(&oversized));
        assert_eq!(admission.counts(), (1, 1, 8));
        drop(queued);
        let _retry = admission.try_admit(1, 1)?;
        drop(active);
        assert_eq!(admission.counts(), (1, 0, 1));
        Ok(())
    }

    #[test]
    fn admission_counts_queued_and_inflight_and_releases_on_drop() -> Result<()> {
        let admission = AdmissionController::default();
        let ticket = admission.try_admit(1, 4)?;
        assert_eq!(admission.counts(), (1, 0, 4));
        let inflight = ticket.begin();
        assert_eq!(admission.counts(), (0, 1, 4));
        drop(inflight);
        assert_eq!(admission.counts(), (0, 0, 0));
        Ok(())
    }

    #[test]
    fn full_queue_is_busy_but_invalid_batch_sizes_still_fail_admission() -> Result<()> {
        let admission = AdmissionController::default();
        let mut tickets = Vec::with_capacity(MAX_ADMITTED);
        for _ in 0..MAX_ADMITTED {
            tickets.push(admission.try_admit(1, 1)?);
        }
        let full = admission.try_admit(1, 1).err().unwrap();
        assert!(ErrorCode::SemanticBusy.matches(&full));
        let invalid = admission.try_admit(MAX_INPUTS + 1, 1).err().unwrap();
        assert!(ErrorCode::SemanticAdmission.matches(&invalid));
        drop(tickets);
        assert_eq!(admission.counts(), (0, 0, 0));
        Ok(())
    }
}
