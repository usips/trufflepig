//! Per-user system daemon routing CLI requests to owning workspace or root daemons.
//! Each request is proxied on its own worker, bounded by `tp_runtime::daemon_transport::PROXY_REPLY_WAIT`.

pub(crate) mod daemon_scope;
mod managed_unit;
mod route;
pub(crate) mod router_lifecycle;
mod router_start;
pub mod sweep;

use tp_kernel::coded_error::CodedContext;
use tp_runtime::runtime_paths::{spool_dir, system_dir};
#[cfg(test)]
mod tests;

use crate::daemon::{self, AcceptedRequest, DaemonHandler};
use anyhow::Result;
use route::route;
use router_lifecycle::{RouterLifecycle, SPAWNED_STOP_WAIT};
pub use router_start::ensure;
pub(crate) use router_start::ensure_by;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};
use sweep::{SWEEP_GRACE, SWEEP_INTERVAL, sweep};
use tp_runtime::query_deadline::QueryDeadline;

/// Stops a listening system daemon through its socket.
pub fn stop() -> Result<String> {
    Ok(tp_runtime::daemon_transport::stop(
        &system_dir().with_coded_context(|| coded!(SystemUnavailable, "no runtime dir"))?,
    )?)
}

/// Serves the system daemon, proxying socket and spooled requests to their
/// owners concurrently and sweeping the default cache base at startup and every
/// `SWEEP_INTERVAL` on a background thread, so a slow daemon stop never
/// blocks the request path. A supervised router returns
/// [`router_lifecycle::RouterRestart`] after draining for a replaced binary.
pub fn serve() -> Result<()> {
    let runtime =
        system_dir().with_coded_context(|| coded!(SystemUnavailable, "no runtime dir"))?;
    let lifecycle = Arc::new(RouterLifecycle::from_environment(Some(&runtime)));
    let router = SystemRouter {
        runtime: Some(runtime.clone()),
        cache_base: crate::cli::cache_base().ok(),
        sweeps: Mutex::new(SweepClock::default()),
        board: tp_board::BoardHost::default(),
        lifecycle: Arc::clone(&lifecycle),
    };
    // Migration runs in `on_bound`, after the socket binds and before the
    // accept loop, so waiting clients queue instead of spawning a second router.
    let served = daemon::serve_router(&runtime, &spool_dir(), router);
    if let Err(error) = &served
        && router_lifecycle::exit_status(error).is_some()
    {
        // Old-binary daemons close cleanly before the unit replaces the router.
        lifecycle.stop_spawned(SPAWNED_STOP_WAIT);
    }
    served
}

/// The router's request handler; each request is routed independently.
struct SystemRouter {
    runtime: Option<PathBuf>,
    cache_base: Option<PathBuf>,
    sweeps: Mutex<SweepClock>,
    board: tp_board::BoardHost,
    lifecycle: Arc<RouterLifecycle>,
}

#[derive(Default)]
struct SweepClock {
    last_sweep: Option<Instant>,
    running: Option<JoinHandle<()>>,
}

impl DaemonHandler for SystemRouter {
    fn on_bound(&self) {
        // Best-effort: the router must serve despite a broken board configuration.
        let _ = self
            .board
            .ensure_writer(&QueryDeadline::after(Duration::from_secs(5)));
    }

    fn request(&self, request: AcceptedRequest) -> Result<String> {
        route(
            &self.board,
            &self.lifecycle,
            self.runtime.as_deref(),
            &request.args,
            &request.context,
            request.deadline,
        )
    }

    fn requested_exit(&self) -> Option<anyhow::Error> {
        self.lifecycle
            .tick(Instant::now(), SystemTime::now())
            .map(anyhow::Error::new)
    }

    fn idle(&self) {
        self.board.idle();
        let (Some(base), Ok(mut clock)) = (&self.cache_base, self.sweeps.lock()) else {
            return;
        };
        if clock.running.as_ref().is_none_or(JoinHandle::is_finished)
            && clock
                .last_sweep
                .is_none_or(|started| started.elapsed() >= SWEEP_INTERVAL)
        {
            if let Some(finished) = clock.running.take() {
                let _ = finished.join();
            }
            let base = base.clone();
            clock.running = Some(std::thread::spawn(move || {
                // Moving and collecting vectors reads whole databases.
                tp_runtime::background_priority::lower_current_thread();
                let home = std::env::var_os("HOME").map(PathBuf::from);
                sweep(&base, home.as_deref(), SystemTime::now(), SWEEP_GRACE);
            }));
            clock.last_sweep = Some(Instant::now());
        }
    }
}
