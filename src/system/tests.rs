mod board_marker_tests;
mod managed_unit_tests;
mod router_restart_tests;
mod router_spawn_tests;
mod router_start_tests;
mod router_status_tests;

use super::router_start::{ROUTER_START_WAIT, ensure_until, poll_at, start_router};
use super::*;
use std::path::Path;
use std::process::Command;
use tp_kernel::request_context::RequestContext;

fn ensure_with<'run>(
    start_wait: Duration,
    start: impl FnOnce(&QueryDeadline) -> Result<managed_unit::RouterStart<'run>>,
) -> Result<()> {
    let deadline = QueryDeadline::after(start_wait);
    ensure_until(&deadline, start_wait, start)
}
