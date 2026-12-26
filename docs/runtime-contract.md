# Cache and daemon

The cache defaults to `$XDG_CACHE_HOME/trufflepig/<root-hash>`, or
`$HOME/.cache/trufflepig/<root-hash>`. `--cache DIRECTORY` overrides it. Each cache
belongs to one canonical root; use disk-backed storage for the index and staging
database and avoid RAM-backed `/tmp`. A standalone linked Git worktree owns a
separate cache that can seed from the main checkout's default cache when it holds
an index (`crates/tp-index/src/store/seed.rs`). Workspace cache selection follows the
[workspace contract](workspace-contract.md#retrieval-and-output). A worktree cache
records its root in a `cache-root` marker until it holds an index; `ws status`
reports a workspace worktree's seed outcome. On startup and every ten minutes the router
sweeps the default base (`src/system/sweep.rs`). After a one-minute grace period it evicts a cache no store
opened for 14 days (its `last-used` marker), and one whose recorded root was deleted: its parent directory exists, or the root is under `$HOME`
and its nearest existing ancestor is a directory under `$HOME` on the base's device and not a
mount point. Anything else, such as removable media whose `/media/$USER/<label>` directory
vanished, may be an unmounted volume, so that cache stays until idle. While their leases are free, kept caches
lose an index of an older schema revision, keeping embeddings, and `stage-*` directories other than `stage-index-checkpoint`.
A cache holding only `diagnostics/` names no root and goes once idle for 14 days; [histories](history-contract.md#storage) go with their repository.
`system prune` sweeps now and reports `evicted`, `removed_` `indexes`, `stages`, `diagnostics`, and `histories`, `compressed_segments`, and `vectors` ([stores](vector-stores.md)). Explicit `--cache` bases are never swept. History defaults to the normal cache base keyed by canonical Git common
directory, so linked worktrees share immutable Git facts. An explicit `--cache` isolates
history; `--history-cache DIRECTORY` selects a shared history-cache base. In workspace mode,
`--cache` supplies an isolated base with coordinator state and separate member caches.
A per-user system daemon gives agent harnesses one endpoint to allowlist. Its
socket is `daemon.sock` in the system directory (`crates/tp-runtime/src/runtime_paths.rs:dir_from`):
`$TRUFFLEPIG_SYSTEM_DIR` when absolute, else
`$XDG_RUNTIME_DIR/trufflepig/system` (the allowlist target) when absolute, else
`/run/user/<uid>/trufflepig/system` when that login-session directory exists, is
owned by the caller, and is mode 0700, else `$XDG_CACHE_HOME/trufflepig/system`,
else `$HOME/.cache/trufflepig/system`. Empty and relative values fall through at
every step, and with no absolute candidate there is no directory
(`system_unavailable`). `trufflepig system dir` prints the resolved directory.
For source operations, the router forwards requests to the owning workspace coordinator or per-root
daemon, starting a missing target and proxying the reply within 28 s
(`crates/tp-runtime/src/daemon_transport.rs:PROXY_REPLY_WAIT`), spawn wait included. Router replies, including
`timed_out` errors, remain answers. An unreachable router gets one `system ensure`
attempt within the client's 30 s budget, then one retry (`src/cli/client_command.rs`).
That attempt starts the router through the installed unit when the unit owns the
router directory, else as a detached `system-serve` (`src/system/managed_unit.rs`).
A request still unanswered, a `daemon_unavailable` reply (the owner could not be
reached or started), or a locally expired file-spool deadline falls back to the
per-root/coordinator path, then local dispatch (`src/cli.rs:run_with_context`). Daemons
issue their own sub-requests (workspace owner verbs, member `semantic` commands) directly
(`src/cli.rs:run_direct`), never through the router that may still be proxying
the request, and wait for them only within the request's query deadline. `stop`,
`index`, `init`, `ws`, `semantic status`, `semantic-check`, the `*-serve` verbs, and
`--no-daemon` requests never touch it. `system ensure` starts the router, `system stop` shuts
it down, `system status` reports if it runs, and `system-serve` serves it in the foreground.
The agent plugin ships a systemd user unit (`install.sh --systemd`) that keeps the router
running and restarts it on failure. Service stop/restart covers only router-spawned daemons. Client-fallback daemons survive it; stop each per root as described in
[runtime recovery](../plugins/trufflepig-agent/README.md#runtime-recovery-and-upgrades). `system status` does not list them yet. The
session-start hook starts that service when it is enabled, else runs `system ensure`.
`system ensure` starts a detached router only when no installed unit owns the router
directory, as with an isolated `TRUFFLEPIG_SYSTEM_DIR` router. Installation treats a
refused Unix-socket connection as an absent unmanaged router; managed service readiness still requires a live compatible reply
(`plugins/trufflepig-agent/scripts/install_agent.py:router_endpoint_present`).
A sandbox whose seccomp filter denies unix-socket connects (Muse's does) cannot
reach any socket. Its read-only cache can block indexed `--no-daemon` operations;
explicit current-path reads bypass the index and cache. Other routed requests
reach the router through its file spool. The router claims each `<request>.request`
file in `$TRUFFLEPIG_SPOOL_DIR`, else `/tmp/trufflepig-<uid>/spool`, by renaming it
to `<request>.claimed`, answers it on a worker with `<request>.reply`, and refreshes a `heartbeat`
file every second until it stops; a client whose socket connect fails spools its request only while
that heartbeat is under five seconds old. A restarted router answers unclaimed requests, never claimed ones.
The [Codex integration](../plugins/trufflepig-agent/README.md) configures a shared,
disk-backed spool for its wrapper and router; do not use the legacy `/tmp` default
on machines with RAM-backed temporary storage. Index-backed singleton commands start a per-root index daemon automatically.
Index-backed workspace queries start a coordinator unless `--no-daemon` is set; `ws show` and `ws status` inspect
locally. The coordinator starts member daemons when needed and reads their published
indexes. Semantic requests may start the shared per-user inference worker when enabled.
For source operations, `--no-daemon` launches or contacts no background process,
including the inference worker. Current-path `show` reads and `read:path:`
continuations read contained bytes without indexing or saving a result set;
other indexed reads may use bounded inline maintenance. Search then uses published
indexes and cached semantic vectors only. The explicit foreground path
`semantic prepare --no-daemon`
holds the root preparation lease while it runs. Explicit `index` reconciles locally;
`status` reports existing indexed coverage. `serve` runs the singleton index daemon
in the foreground and `stop` requests shutdown. In workspace mode, `stop` stops only
the coordinator; stop a member daemon with `trufflepig --no-workspace --root ROOT
stop`. Match `--root` and `--cache` to the daemon being controlled. Daemon startup
also launches a leased history worker without awaiting indexing. `hist-index --wait`
continues history batches until completion or explicit failure. `doctor` runs bounded
integrity/provenance probes without starting inference. The index daemon attempts
them once per publication. `semantic status` reports root preparation state; `semantic worker
status` reports shared-worker residency.
Every daemon assembles frames incrementally without blocking its accept loop,
with pending capacity 128 at the router and 64 at a root daemon or coordinator.
The loop waits on socket readiness only when no peer made progress. A connection
refused at capacity gets `daemon_busy`, and its request is read for up to 200 ms
before the socket closes, so the peer reads the refusal.
An incomplete frame expires after 5 s with `timed_out: phase=reading_frame`;
two ingress workers decode and classify complete frames, and classification may
perform I/O (`src/daemon/server.rs`, `src/daemon/server/ingress_frames.rs`).
Request work then enters bounded lanes (`crates/tp-runtime/src/request_pool.rs`,
`src/daemon/server/request_admission.rs`): query
lanes have 16 router, 8 coordinator, and 4 root workers, each with a 64-request
queue. Maintenance, regex, and semantic lanes have router widths/queues 16/32,
16/32, and 8/16; coordinator 4/8, 4/8, and 2/8; and root 1/8, 2/8, and 1/8.
`board`/`feedback` take a board lane (8/32 router, else 1/8); `system` takes a control lane (2/16, else 1/8).
Admission refusals return `daemon_busy` except Semantic `search` root-limit refusals, which run once in bounded
Query with semantic/rerank skipped. The fallback keeps the accepted deadline/cancellation and workspace settings;
successful pages expose `semantic_status=skipped`, `semantic_reason=root_limit`, `rerank_status=skipped`, and counts.
Query saturation returns `daemon_busy`; panics return `internal_error: MESSAGE` and workers continue. Router/coordinator
cap queued-plus-active maintenance/regex/semantic work per canonical root at 2/3/2; overlapping scopes share keys.
Permits cover scheduling/forwarding/reply wait, not background preparation (`src/daemon/server/root_work_limits.rs`).
Root widths are 1/2/1; regex and maintenance refusals keep their limits and never use this fallback.
One maintenance thread (`src/daemon/reconciler.rs`) watches non-pruned directories
(skipping `.git`, `target`, `node_modules`, `.trufflepig`, `.worktrees`, and nested repos,
capped at 4,096 watches before falling back to polling), reconciles on watch events and
periodically, trims allocator pages after reconcile, drains the spool, and runs publication probes. It and the
accept loop block when idle; file events, spooled requests, connections, and stops wake them (`src/daemon/server/daemon_wake.rs`).
Workers spawn lazily per lane up to their configured widths, and idle root daemons (15 min
default, `TRUFFLEPIG_ROOT_IDLE_SECS`) and coordinators (30 min, `TRUFFLEPIG_COORDINATOR_IDLE_SECS`)
exit cleanly once no request or background preparation is active; the next query respawns them
against the published index. A root daemon binds and serves before database work; until its initial reconcile publishes, reads answer
`index_warming` (`more`, `ctx`, handle, and path reads still work). The maintenance
thread lowers itself to nice 10 and idle I/O after that reconcile; request workers keep normal priority. At most two daemons of one cache base build a whole index at once (`src/cli/root_daemon/build_slots.rs`); the rest wait, those with a
waiting reader first. A daemon takes no slot while another process writes its index. Incremental passes, `trufflepig index`, and daemons with a `--cache` outside the base never wait.

Forwarding has accepted per-hop budgets of 28 s at the router, 24 s at a
coordinator, and 20 s at a root daemon. The wire carries no absolute deadline,
so these budgets do not form one cross-process deadline. Live search, navigation,
and source operations cap local execution at 20 s and honor the incoming expiry;
read-only Board operations use the same local cap after parsing, while writes and
`ingest` keep the incoming deadline
(`crates/tp-board/src/board_transport/board_backend/board_dispatch/host_run.rs:local_read_deadline`). Query-only
index and Board reads cap lock waits and interrupt long SQL statements at expiry. Deadline
checks are cooperative; a blocking system call can outlive the budget
(`crates/tp-runtime/src/query_deadline.rs`).
Inline index maintenance uses at most 2 s per root/member and reserves 250 ms from
the original read budget; workspace member slices share the original 20 s deadline
([index contract](index-contract.md#coherent-publication)).
The accepted budgets and pending-frame limits are set in `src/daemon/server.rs`.
This does not make every interactive read verb deadline-preemptible: the current
history dispatch calls `History::open`/`index` without `QueryDeadline`. Explicit
`index` and `init` maintenance runs uncapped once started. A bounded result that
finishes after its deadline becomes `timed_out` only for verbs whose handlers observe
the deadline: `search` (every lane), `show`, `more`, `ctx`, `refs`, `map`, and `status`.
`hist`, `since`, `diff`, `blame`, `hist-status`, `doctor`, `session`, `audit`, and
`semantic status` deliver a late success, which the router and client budgets may still
carry (`src/daemon/server.rs:discards_late_result`). A bounded request whose peer or
spool claim was withdrawn reports `timed_out` in every case.
A spooled request's accepted-tier budget is reduced by its publication age; if it has
expired, the router reports `timed_out` before classification.
`stop` stops accepting connections, finishes frames already accepted (each within its
5 s frame budget), releases the socket, and drains accepted work for up to
28 s, then rejects queued work and returns so the daemon process exits; requests
still running at that point may lose their reply. Liveness checks connect to the
socket (`crates/tp-runtime/src/daemon_transport.rs:running`) and never touch the startup lock. `system
ensure` uses one absolute 120 s startup deadline for status probes, the start, and
socket/spool polling. Its initial status probe waits at most 250 ms and a spooled ping 2 s; a bound
router gets the remaining budget, and a start only if it goes away. A unit-owned
start runs `systemctl --user reset-failed` (failure ignored) then `systemctl --user
start`; a start failure is `system_unavailable` and never falls back to a detached
spawn. Without a child handle the poll reads `ActiveState` and `NRestarts` through `systemctl
--user show` at most every 250 ms, and a `failed` or `inactive` unit, or a restart count above its
start baseline, fails at once with `system_unavailable` unless the router answers; failed reads are
ignored. Polling
uses the spool even when no socket runtime directory resolves. It starts no
probe or process after expiry and reports
`system_unavailable: router still starting after 120 s`. Clients allow at most
30 s for the read/retry operation, including startup, transport, backoff, and
fallback, and up to five reads with distinct [attempt IDs](diagnostics-contract.md#request-and-delivery-identity)
(`crates/tp-runtime/src/daemon_transport.rs:CLIENT_REPLY_WAIT`, `src/cli/retry.rs`). A spooled
request whose claiming router stops beating fails at once with
`daemon_unavailable`. Lane queue refusals include pool, queue depth/capacity,
cause, bounded `retry_after_ms`, and a retry hint. Read retries
cover explicit `daemon_busy`, database contention, dropped connections,
`index_warming`, raw `WouldBlock`/`TimedOut` only when an attempt took under 5 s,
and typed reply timeouts. A `daemon_reply_timeout: phase=awaiting_reply` can be
retried when the shared budget leaves 1 s for a useful attempt after backoff. A service `timed_out`
answer, including frame timeout, is final. Current-path `show` and
`read:path:` continuation can fall back locally when cache opening fails before
dispatch with `index_cache_unavailable`, or after retry exhaustion returns an
explicit `daemon_busy`, within the read's deadline. For such a read, every attempt ends
250 ms before the shared deadline from the first attempt, keeping that local-fallback reserve.
An attempt still running when its own capped deadline expires (a `daemon_reply_timeout` or
`timed_out` answer) falls back within the reserve. Timeouts that arrive before the cap, database locks, and ambiguous transport errors never
trigger it. If the fallback itself times out, the original reply is returned with
the fallback failure as context. Board and feedback
contention-only writes allow at most two attempts after explicit pre-dispatch
busy or database contention; other writes have no retry guarantee
(`src/cli/retry.rs`).
Workspace `index` and `init` run in the client, never on a coordinator worker.
Daemons have no build-version negotiation. On Linux, `router_binary_replaced` identifies the
owning process, executable, and cache. A unit-supervised router restarts itself onto a settled
replacement. Indexed requests can replace an old root daemon or coordinator at the same installation
path. The [router lifecycle](router-lifecycle.md) describes peer detection, read fallback,
manual recovery and placement in a low-weight slice. Very long cache paths can exceed Unix socket limits; use a shorter
`--cache` path. Watcher fallback and resource limits are documented in the
[index contract](index-contract.md).

## Durable board

The router answers `board` and `feedback` in-process before workspace resolution,
using its lazy board host. It starts no source-index daemon for these commands.
Router idle schedules Git ingestion separately from the maintenance loop and
imports durable feedback outbox records. Board data lives in the data directory,
outside cache sweeps and `forget-logs`. Storage, transport fallback, waiter limits,
retry safety, and protocol errors follow the [board contract](board-contract.md).
