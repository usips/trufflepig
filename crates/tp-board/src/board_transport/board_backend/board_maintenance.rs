//! Bounded repository ingestion and background maintenance scheduling.

use super::{
    BoardHost, BoardMaintenanceClock,
    board_writer::{BoardHostBackendAccess, lock_before},
};
use crate::board_transport_error::Result;
use std::{
    sync::TryLockError,
    time::{Duration, Instant},
};
use tp_board_domain::{
    board_actor::BoardActor,
    board_protocol::{BoardError, BoardOp, BoardRequest, BoardResult, RepoScanTarget},
};
use tp_runtime::query_deadline::QueryDeadline;

const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(60);
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(2);
const IMPORT_BACKOFF_MAX: Duration = Duration::from_secs(60);

impl BoardMaintenanceClock {
    pub(super) fn check_due(&mut self, now: Instant) -> bool {
        if self
            .last_checked
            .is_some_and(|checked| now.duration_since(checked) < IDLE_CHECK_INTERVAL)
        {
            return false;
        }
        self.last_checked = Some(now);
        true
    }

    pub(super) fn import_ready(&self, now: Instant) -> bool {
        self.import_retry_at.is_none_or(|retry| now >= retry)
    }

    pub(super) fn import_finished(
        &mut self,
        now: Instant,
        summary: &crate::feedback_outbox::ImportSummary,
    ) {
        if summary.pending == 0 {
            self.import_retry_at = None;
            self.import_delay = Duration::ZERO;
        } else {
            self.import_delay = if self.import_delay.is_zero() {
                IDLE_CHECK_INTERVAL
            } else {
                self.import_delay.saturating_mul(2).min(IMPORT_BACKOFF_MAX)
            };
            self.import_retry_at = Some(now + self.import_delay);
        }
    }

    #[expect(
        clippy::print_stderr,
        reason = "background daemon maintenance reports deduplicated errors on stderr"
    )]
    pub(super) fn report_once(&mut self, code: &'static str, message: &str) {
        if !self.reported_errors.contains(&code) {
            self.reported_errors.push(code);
            eprintln!("trufflepig: board maintenance {code}: {message}");
        }
    }

    pub(super) fn reap_finished_worker(&mut self, now: Instant) {
        let Some(finished) = self.running.take() else {
            return;
        };
        match finished.join() {
            Ok(Ok(Some(summary))) => {
                self.import_finished(now, &summary);
                if let Some(code) = summary.retry_error {
                    self.report_once(code.as_str(), "feedback import deferred");
                }
            }
            Ok(Ok(None)) => {}
            outcome => {
                let error = match outcome {
                    Ok(Err(error)) => error,
                    _ => BoardError::new(
                        tp_board_domain::board_protocol::BoardErrorCode::BoardUnavailable,
                        "maintenance worker panicked",
                    ),
                };
                self.report_once(error.code.as_str(), &error.message);
                if self.running_import {
                    self.import_finished(
                        now,
                        &crate::feedback_outbox::ImportSummary {
                            pending: 1,
                            ..Default::default()
                        },
                    );
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct MaintenanceWork {
    ingest: bool,
    import: bool,
}

impl BoardHost {
    pub(super) fn repositories(
        &self,
        actor: &BoardActor,
        plan: Option<tp_board_domain::board_ids::PlanId>,
        deadline: &QueryDeadline,
    ) -> Result<Vec<RepoScanTarget>> {
        let system_actor = BoardActor::system(&actor.user, &actor.host)?;
        let request = BoardRequest::system(system_actor, BoardOp::Repositories { plan })
            .with_system_origin("ingest")?;
        let reply = self.handle_by(&request, deadline)?;
        let BoardResult::Repositories(targets) = reply.result else {
            return Err(coded!(
                BoardApiMismatch,
                "repositories backend returned an unexpected result"
            )
            .into());
        };
        Ok(targets
            .into_iter()
            .filter(|target| target.registration.host == actor.host)
            .collect())
    }

    pub(super) fn ingest(
        &self,
        actor: &BoardActor,
        plan: Option<tp_board_domain::board_ids::PlanId>,
        deadline: &QueryDeadline,
    ) -> Result<(
        Vec<RepoScanTarget>,
        tp_board_store::commit_ingest::IngestReport,
    )> {
        let actor = BoardActor::system(&actor.user, &actor.host)?;
        let mut targets = self.repositories(&actor, plan, deadline)?;
        let mut ingestor = match lock_before(&self.inner.ingestor, deadline, "ingest") {
            Ok(ingestor) => ingestor,
            Err(error) => {
                return Ok((
                    targets,
                    tp_board_store::commit_ingest::IngestReport {
                        errors: vec![tp_kernel::coded_error::format_chain(&error)],
                        ..tp_board_store::commit_ingest::IngestReport::default()
                    },
                ));
            }
        };
        let report = ingestor.ingest(
            &mut BoardHostBackendAccess(self, deadline.clone()),
            &actor,
            &targets,
            deadline.remaining(),
        )?;
        for target in &mut targets {
            if report.completed.iter().any(|registration| {
                registration.repo_key == target.registration.repo_key
                    && registration.host == target.registration.host
                    && registration.common_dir == target.registration.common_dir
            }) {
                target.scan_error = None;
            }
        }
        Ok((targets, report))
    }

    /// Starts bounded maintenance without running git or importer work on daemon idle.
    pub fn idle(&self) {
        let mut clock = match self.inner.maintenance.try_lock() {
            Ok(clock) => clock,
            Err(TryLockError::WouldBlock) => return,
            Err(TryLockError::Poisoned(poisoned)) => {
                let mut clock = poisoned.into_inner();
                *clock = BoardMaintenanceClock::default();
                self.inner.maintenance.clear_poison();
                clock
            }
        };
        let now = Instant::now();
        if !clock.check_due(now) {
            return;
        }
        if clock
            .running
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            return;
        }
        clock.reap_finished_worker(now);
        let Some((snapshot, refresh_due)) = self.idle_config() else {
            return;
        };
        let config = match snapshot {
            Some(Ok(config)) => Some(config),
            Some(Err(error)) => {
                clock.report_once(error.code.as_str(), &error.message);
                None
            }
            None => None,
        };
        let pending = clock.import_ready(now)
            && std::fs::read_dir(tp_runtime::runtime_paths::spool_dir()).is_ok_and(|entries| {
                entries.filter_map(std::result::Result::ok).any(|entry| {
                    entry
                        .path()
                        .extension()
                        .is_some_and(|ext| ext == "feedback")
                })
            });
        let ingest_due = config
            .as_ref()
            .is_some_and(|config| config.db_path.is_file())
            && clock
                .last_started
                .is_none_or(|started| started.elapsed() >= MAINTENANCE_INTERVAL);
        if !pending && !ingest_due && !refresh_due {
            return;
        }
        let host = self.clone();
        match std::thread::Builder::new()
            .name("board-maintenance".to_owned())
            .spawn(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    host.maintain(MaintenanceWork {
                        ingest: ingest_due,
                        import: pending,
                    })
                }))
                .unwrap_or_else(|_| {
                    Err(BoardError::new(
                        tp_board_domain::board_protocol::BoardErrorCode::BoardUnavailable,
                        "maintenance worker panicked",
                    ))
                })
            }) {
            Ok(worker) => {
                clock.running = Some(worker);
                clock.running_import = pending;
                if ingest_due {
                    clock.last_started = Some(now);
                }
            }
            Err(error) => clock.report_once("board_unavailable", &format!("spawn: {error}")),
        }
    }

    fn maintain(
        &self,
        work: MaintenanceWork,
    ) -> std::result::Result<Option<crate::feedback_outbox::ImportSummary>, BoardError> {
        let config = self.config().map_err(BoardError::from)?;
        let actor = config.system_actor().map_err(BoardError::from)?;
        let summary = if work.import {
            Some(crate::feedback_outbox::import_pending(
                &tp_runtime::runtime_paths::spool_dir(),
                &mut BoardHostBackendAccess(self, QueryDeadline::after(Duration::from_secs(15))),
            )?)
        } else {
            None
        };
        if work.ingest && config.db_path.is_file() {
            let deadline = QueryDeadline::after(Duration::from_secs(15));
            let ingested = self.ingest(&actor, None, &deadline);
            let checkpointed = self.checkpoint_board_wal();
            ingested.map_err(BoardError::from)?;
            checkpointed?;
        }
        Ok(summary)
    }

    /// Truncates the writer's WAL on the maintenance cadence. A request that
    /// holds the writer, or a writer never opened, skips this round.
    pub(super) fn checkpoint_board_wal(&self) -> std::result::Result<bool, BoardError> {
        let Ok(backend) = self.inner.backend.try_lock() else {
            return Ok(false);
        };
        backend.as_ref().map_or(
            Ok(false),
            tp_board_store::local_board::LocalBoard::checkpoint_wal,
        )
    }
}
