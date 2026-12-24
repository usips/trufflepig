//! Starts the system router when none answers and waits for its first status reply.
use super::managed_unit;
use anyhow::{Result, bail};
use std::{
    fs,
    io::ErrorKind,
    process::Command,
    time::{Duration, Instant},
};
use tp_kernel::coded_error::{CodedContext, ErrorCode};
use tp_kernel::request_context::RequestContext;
use tp_runtime::{
    background_process::{
        BackgroundChild, BackgroundOwner, current_background_executable, spawn_background_for,
    },
    query_deadline::QueryDeadline,
    runtime_paths::{spool_dir, system_dir},
};

/// Longest `ensure` waits for a spawned router's first status answer.
pub(super) const ROUTER_START_WAIT: Duration = Duration::from_secs(120);
const ROUTER_STATUS_PROBE: Duration = Duration::from_millis(250);
/// Longest one spooled ping waits before it is sent again: a router that stops
/// or is killed can take a spooled request with it.
const SPOOLED_PING_WAIT: Duration = Duration::from_secs(2);

/// Starts the system daemon when no router answers its status ping, then waits
/// up to [`ROUTER_START_WAIT`] for that ping to be answered: a starting router
/// binds its socket before it migrates, so the wait covers migration. Board
/// configuration resolves lazily inside the spawned router, never here.
pub fn ensure() -> Result<()> {
    ensure_by(&QueryDeadline::after(ROUTER_START_WAIT))
}

/// Ensures a router under the caller's absolute request deadline.
pub(crate) fn ensure_by(deadline: &QueryDeadline) -> Result<()> {
    let start_wait = deadline.cap(ROUTER_START_WAIT);
    ensure_until(
        &deadline.capped(ROUTER_START_WAIT),
        start_wait,
        start_router,
    )
}

/// Starts the router through the installed unit when it owns this runtime
/// directory, else as a detached `system-serve`.
pub(super) fn start_router(deadline: &QueryDeadline) -> Result<managed_unit::RouterStart<'static>> {
    let dir = system_dir().with_coded_context(|| coded!(SystemUnavailable, "no runtime dir"))?;
    let unit = managed_unit::installed_unit_text()?;
    let systemctl_deadline = deadline.clone();
    managed_unit::start_router_with(
        unit.as_deref(),
        &dir,
        deadline,
        move |args| managed_unit::run_systemctl(args, &systemctl_deadline),
        spawn_router,
    )
}

fn spawn_router() -> Result<BackgroundChild> {
    let cache = system_dir().with_coded_context(|| coded!(SystemUnavailable, "no runtime dir"))?;
    let executable = current_background_executable(&cache, BackgroundOwner::Command)?;
    let mut command = Command::new(&executable);
    command.arg("system-serve");
    Ok(spawn_background_for(
        &mut command,
        &executable,
        "system router",
        &cache,
    )?)
}

/// Starts the router with `start` once none listens, then polls its status. A
/// router that is stopping still listens for a moment, so that is checked again
/// before each poll. A detached child is watched for exit; an installed unit is
/// watched through its systemd state.
pub(super) fn ensure_until<'run>(
    deadline: &QueryDeadline,
    start_wait: Duration,
    start: impl FnOnce(&QueryDeadline) -> Result<managed_unit::RouterStart<'run>>,
) -> Result<()> {
    let ping = ["system".to_owned(), "status".to_owned()];
    let context = RequestContext::new(None, None);
    if poll(&ping, &context, &deadline.capped(ROUTER_STATUS_PROBE))?.is_some() {
        return Ok(());
    }
    ensure_router_starting(deadline, start_wait)?;
    let dir = system_dir().with_coded_context(|| coded!(SystemUnavailable, "no runtime dir"))?;
    let mut start = Some(start);
    let mut child = None;
    let mut unit = None;
    loop {
        ensure_router_starting(deadline, start_wait)?;
        if start.is_some() && !tp_runtime::daemon_transport::running_by(&dir, deadline)? {
            ensure_router_starting(deadline, start_wait)?;
            fs::create_dir_all(&dir).with_coded_context(|| {
                coded!(
                    RouterCacheCreateFailed,
                    "cannot create system router cache {}",
                    dir.display()
                )
            })?;
            ensure_router_starting(deadline, start_wait)?;
            match start.take().map(|start| start(deadline)).transpose()? {
                Some(managed_unit::RouterStart::Child(started)) => child = Some(started),
                Some(managed_unit::RouterStart::Unit(started)) => unit = Some(started),
                None => {}
            }
        }
        if poll(&ping, &context, deadline)?.is_some() {
            return Ok(());
        }
        ensure_router_starting(deadline, start_wait)?;
        // A racing spawn exits on the socket bind while its winner serves; a
        // spawn that is gone with no listener fails before the cap.
        if child.as_ref().is_some_and(BackgroundChild::exited)
            && !tp_runtime::daemon_transport::running_by(&dir, deadline)?
        {
            bail!(coded!(
                SystemUnavailable,
                "system router for cache {} did not start",
                dir.display()
            ));
        }
        // A unit that failed or crash-loops has no child to exit, so its state
        // decides the start; a router that already answers is left to the poll.
        if let Some(state) = unit.as_mut().and_then(|unit| unit.failure(Instant::now()))
            && !tp_runtime::daemon_transport::running_by(&dir, deadline)?
        {
            return Err(managed_unit::did_not_start(&state));
        }
        std::thread::sleep(Duration::from_millis(25).min(deadline.remaining()));
    }
}

/// Reports the existing startup failure after the one absolute deadline expires.
fn ensure_router_starting(deadline: &QueryDeadline, start_wait: Duration) -> Result<()> {
    if deadline.expired() {
        let cache = system_dir()
            .map(|cache| cache.display().to_string())
            .unwrap_or_else(|| "<unavailable>".into());
        bail!(coded!(
            SystemUnavailable,
            "router still starting after {} s for cache {cache}",
            start_wait.as_secs()
        ));
    }
    Ok(())
}

/// Probes the socket and spool using the same absolute startup deadline.
fn poll(
    ping: &[String],
    context: &RequestContext,
    deadline: &QueryDeadline,
) -> Result<Option<String>> {
    if deadline.expired() {
        return Ok(None);
    }
    poll_at(
        system_dir().as_deref(),
        &spool_dir(),
        ping,
        context,
        deadline,
    )
}

pub(super) fn poll_at(
    runtime: Option<&std::path::Path>,
    spool: &std::path::Path,
    ping: &[String],
    context: &RequestContext,
    deadline: &QueryDeadline,
) -> Result<Option<String>> {
    if deadline.expired() {
        return Ok(None);
    }
    if let Some(dir) = runtime {
        let reply =
            match tp_runtime::daemon_transport::request_by(dir, ping, context, deadline.clone()) {
                Ok(reply) => reply,
                Err(error) if poll_budget_spent(&error) || router_went_away(&error) => None,
                Err(error) => return Err(error.into()),
            };
        if let Some(reply) = reply {
            return Ok((!deadline.expired()).then_some(reply));
        }
    }
    if deadline.expired() {
        return Ok(None);
    }
    let ping_deadline = deadline.capped(SPOOLED_PING_WAIT);
    match tp_runtime::daemon_transport::spool::request(spool, ping, context, ping_deadline) {
        Ok(_) if deadline.expired() => Ok(None),
        Ok(reply) => Ok(reply),
        Err(error) if poll_budget_spent(&error) || ErrorCode::DaemonUnavailable.matches(&error) => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

/// Whether a bounded poll error only reports its own expired budget.
fn poll_budget_spent(error: &tp_runtime::runtime_error::RuntimeError) -> bool {
    tp_runtime::daemon_transport::spool::is_spool_or_coded_timeout(error)
        || error.reply_timeout().is_some()
        || error
            .has_io_error_kind(|kind| matches!(kind, ErrorKind::WouldBlock | ErrorKind::TimedOut))
}

/// Whether the router closed the connection without a reply, as one that stops
/// does to connections it never accepted.
fn router_went_away(error: &tp_runtime::runtime_error::RuntimeError) -> bool {
    error.has_io_error_kind(|kind| {
        matches!(
            kind,
            ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof
        )
    })
}
