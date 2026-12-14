//! Spooled request claim, admission, and lane-submit dispatch for daemon servers.
use super::{
    AcceptedRequest, AdmissionDecision, AdmissionRefusal, DaemonHandler, RefusalCause,
    RequestAdmission, ServerState, apply_semantic_fallback, discards_late_result, guarded_request,
    normalize_owned_query_timeout, refusal_for_snapshot,
};
use crate::cli_errors::answer_spooled_result;
use std::sync::{Arc, Mutex};
use tp_runtime::daemon_transport::spool::{ClaimedSpoolRequest, SpoolServer};
use tp_runtime::request_pool::PooledJob;

/// Claims each pending spooled request, classifies it before admission, and
/// checks client withdrawal before a queued request reaches the handler.
#[expect(
    clippy::too_many_lines,
    reason = "single spooled-request claim, classify, admit, and lane-submit loop"
)]
pub(in crate::daemon) fn dispatch_spooled<H: DaemonHandler>(
    spool: &mut SpoolServer,
    handler: &Arc<H>,
    admission: &Arc<RequestAdmission>,
    state: &ServerState,
) {
    for claimed in spool.claim() {
        if !claimed.is_claimed() {
            continue;
        }
        state.touch();
        let deadline = claimed.deadline(admission.accepted_budget());
        if deadline.time_expired() {
            answer_spooled_result(
                claimed,
                Err(anyhow::anyhow!(coded!(
                    TimedOut,
                    "spooled request expired before classification"
                ))),
            );
            continue;
        }
        let (context, args) = match claimed.arguments() {
            Ok(arguments) => arguments,
            Err(error) => {
                if claimed.is_claimed() {
                    claimed.answer_result(Err(error));
                }
                continue;
            }
        };
        if !claimed.is_claimed() {
            continue;
        }
        if deadline.time_expired() {
            answer_spooled_result(
                claimed,
                Err(anyhow::anyhow!(coded!(
                    TimedOut,
                    "spooled request expired before classification"
                ))),
            );
            continue;
        }
        let classified = match crate::cli::classify_daemon_request(&args) {
            Ok(classified) => classified,
            Err(error) => {
                answer_spooled_result(claimed, Err(error));
                continue;
            }
        };
        if !claimed.is_claimed() {
            continue;
        }
        if deadline.time_expired() {
            answer_spooled_result(
                claimed,
                Err(anyhow::anyhow!(coded!(
                    TimedOut,
                    "spooled request expired during classification"
                ))),
            );
            continue;
        }
        let original_class = classified.class;
        let (_, original_pool) = admission.execution(original_class);
        let admitted = match admission.admit(&classified, args) {
            Ok(AdmissionDecision::Admitted(admitted)) => *admitted,
            Ok(AdmissionDecision::RootLimit(limit)) => {
                let snapshot = original_pool.snapshot();
                let refusal = AdmissionRefusal::new(
                    original_pool.name(),
                    snapshot.queue_depth,
                    snapshot.queue_capacity,
                    RefusalCause::RootLimit,
                )
                .with_active_verb(snapshot.active_verb)
                .with_root_limit(limit.outstanding, limit.limit);
                refusal.log();
                claimed.answer_result(Err(refusal.error()));
                continue;
            }
            Err(error) => {
                answer_spooled_result(claimed, Err(error));
                continue;
            }
        };
        if !claimed.is_claimed() {
            continue;
        }
        if deadline.time_expired() {
            answer_spooled_result(
                claimed,
                Err(anyhow::anyhow!(coded!(
                    TimedOut,
                    "spooled request expired during admission"
                ))),
            );
            continue;
        }
        let class = admitted.class;
        let args = admitted.args;
        let permit = admitted.permit;
        let fallback = admitted.fallback;
        let (_, pool) = admission.execution(class);
        let claimed = Arc::new(Mutex::new(Some(claimed)));
        let job: PooledJob = {
            let (handler, claimed) = (Arc::clone(handler), Arc::clone(&claimed));
            Box::new(move || {
                let _permit = permit;
                if let Some(claimed) = take_claim(&claimed) {
                    if !claimed.is_claimed() {
                        return;
                    }
                    let result = if deadline.expired() {
                        Err(anyhow::anyhow!(coded!(
                            TimedOut,
                            "spooled request expired before dispatch"
                        )))
                    } else {
                        guarded_request(
                            &*handler,
                            AcceptedRequest {
                                context,
                                args,
                                deadline: deadline.clone(),
                            },
                        )
                    };
                    let result = apply_semantic_fallback(result, fallback);
                    let result = if result.is_ok() && discards_late_result(class, &deadline) {
                        Err(anyhow::anyhow!(coded!(TimedOut, "query deadline expired")))
                    } else {
                        result
                    };
                    let result = normalize_owned_query_timeout(class, result, &deadline);
                    answer_spooled_result(claimed, result);
                }
            })
        };
        if let Err((cause, job)) = pool.submit_labeled(class.verb, job) {
            drop(job);
            if let Some(claimed) = take_claim(&claimed)
                && claimed.is_claimed()
            {
                let refusal = refusal_for_snapshot(pool.name(), pool.snapshot(), cause);
                refusal.log();
                claimed.answer_result(Err(refusal.error()));
            }
        }
    }
}

fn take_claim(claimed: &Mutex<Option<ClaimedSpoolRequest>>) -> Option<ClaimedSpoolRequest> {
    claimed.lock().ok().and_then(|mut claimed| claimed.take())
}
