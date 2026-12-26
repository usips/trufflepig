# CLI usage

Default Linux builds are minimal and CPU-only (no ONNX, embeddings, reranker, or GPU):
install via `cargo install --path . --locked` (or `--git https://github.com/usips/trufflepig --locked`).
Put `$CARGO_HOME/bin` (default `$HOME/.cargo/bin`) on `PATH`; `command -v trufflepig` checks discovery.
`--root` defaults to the repository holding the current directory, or that directory outside any; one that only collects repositories
needs an explicit `--root` (`src/cli/implicit_root.rs`). Use the same root and cache for follow-up reads; configured workspaces route reads to their recorded member.
For `board`/`feedback` grammar, see the [board CLI contract](board-cli-contract.md); for identity, budgets, and errors, the [board contract](board-contract.md).

```sh
trufflepig --help -b 2000
trufflepig --root . --no-daemon index
trufflepig --root . search 'sym:TokenBucket'
trufflepig --root . search 'sym:User lang:php file:src/'
trufflepig --root . search 're:quarantine file:script/host -file:tests'
trufflepig --root . search 're:fn .*helper lang:rust'
trufflepig --root . --no-daemon search 'file:src/ kind:function'
trufflepig --root . semantic prepare --wait
trufflepig --root . semantic status
trufflepig semantic worker status
```

Use an explicit `search` verb for all queries; unknown commands exit 2 with an
error naming the likely command (`next` and `page` point to `more CURSOR`). No
command means `status`; `help` prints the `--help` text. `sym:` selects exact,
case-sensitive symbol occurrences, declarations before modules, members, locals,
and imports; `re:` scans live bytes and returns one occurrence per matching line,
with `^` and `$` matching at line boundaries as in grep. `file:` (repeatable),
`-file:`, `lang:`, and `kind:` filter as the
[retrieval contract](retrieval-contract.md#retrieval) defines; an empty filtered
search explains empty filters on coverage. Quote the whole query containing
`-file:`, such as `trufflepig search 'needle -file:tests'`; a standalone `-file:`
is parsed as an option. Quote `c#` in shell commands.
One JSON object plus newline is the default output; `--json` accepts the same
format. `--format lines` renders `search`, `refs`, `map`, `more`, and `show` as
tab-separated lines for agents that read output directly: one
`HANDLE<TAB>[MEMBER/]PATH:START-END[<TAB>NAME]` line per hit with an optional
indented `LINE: TEXT` snippet. The `coverage:` line follows the hits. Continuing pages print
`next: more CURSOR`; the first adds a `hint:` line for `-n N` or `-b N`.
`truncated: true` appears when present. `show` prints a `PATH [(MEMBER)] lines FIRST-LAST` header,
`LINE<TAB>text` rows, `next: show CURSOR` when the budget cut the read (explicit path reads print the
remaining range, `next: show [--member M] path:FILE:N-M`), and a `verified:` footer (`verified: current file` for explicit path reads, which JSON
marks `"source": "current_file"`) that flags `encoding: byte-escaped` once.
Other source verbs stay JSON. A failure is a JSON `error` object on stdout and plain text on stderr; with `--format lines` it prints
once, on stderr. A refused option or command names the working command. Source `show` defaults to a 2500-token budget,
never below a workspace's `[output].budget`; `-b/--budget` otherwise defaults to
600 `o200k_base` tokens of rendered stdout, or to the workspace's `[output].budget` when one is set. Search ranks files first and emits one compact representative
per file before the `-n/--limit` page cap (20 files by default); the budget may
fit fewer. Each hit includes a `file` URI, line span, and immutable handle, and
a `snippet` (`line`, `text` of at most 120 characters): the line in the span
that mentions the most distinct query terms, else the hit's name, the earliest
on ties; a code line beats a comment line with one more term.
A page keeps snippets while at least eight hits (or all remaining hits) fit,
otherwise it drops them for more locators. Snippets locate evidence; `show`
remains the verified read. Increase the budget when a hit or source line cannot fit.
Budget failures include a retry hint on stderr even when no JSON error fits.
`--help`, `--version`, and option parsing errors print plain, unbudgeted text
(parsing errors also on stderr, or only there with `--format lines`); help ends with a query, navigation, and page summary.

## Workspace search

```sh
trufflepig --workspace evaluation/workspaces/space.toml ws show
trufflepig --workspace evaluation/workspaces/space.toml search 'airlock'
trufflepig search 'crayon in:tgstation'
trufflepig search 'airlock ws:home'
trufflepig ws status
trufflepig ws discover ~/Source/lunatic ~/Source/tales-from-space ~/Source/tgstation
```

An explicit `--workspace FILE` selects named local checkouts. Otherwise, discovery
checks the nearest ancestor `trufflepig.workspace.toml`, then the global registry.
`--no-workspace` retains singleton operation. An explicit subtree `--root` never
silently expands to a configured member root. Unselected workspace queries search
the home member and widen to all members when home has no hits; see the
[workspace contract](workspace-contract.md#retrieval-and-output).
`in:NAME` or `--member NAME` selects a member; `ws:home` selects the invocation
checkout, which may be a linked Git worktree standing in for its member, and
`ws:all` searches the complete workspace. File-first ranking fuses
member lanes with provenance; compact hits carry a percent-encoded `file` URI,
lines, and owner-qualified handle. Pagination freezes captured member snapshots;
missing members are reported as incomplete coverage. Use `show`, `more`, and `ctx`
from any member of the same workspace; persisted handles retain their original
owner. Explicit paths, history revisions, sessions, and other owner commands use
home or `--member NAME`. `ws discover` returns only a proposed configuration and
does not scan unrelated directories. See the [workspace contract](workspace-contract.md)
for schema, cache behavior, routing guarantees, and current limits.

## Follow-up reads and navigation

Copy `hits[].handle` (the first column in lines format) into `show` or `ctx`.
The `next:` label introduces `more CURSOR` or `show CURSOR`; invoke as
`trufflepig more CURSOR` or `trufflepig show CURSOR`. Widening advice is separate. JSON
`next` is the bare cursor. Search pages use compact
file-first entries, whose `name` appears only for symbol hits; `show` supplies
source lines for a selected handle.

```text
trufflepig show SET:ORDINAL
trufflepig more SET@OFFSET
trufflepig ctx SET:ORDINAL
trufflepig refs refill_tokens
trufflepig map src/
trufflepig show path:src/main.rs:1-20
trufflepig show 'sym:refill_tokens file:src/'
```

`show 'sym:NAME'` (optional `file:`, `lang:`, `kind:`, quoted or not) reads the best-ranked
definition as a verified handle read. `--no-cache show 'sym:NAME'` reads current bytes;
an unwritable selected cache triggers that fallback automatically. Filters, ranking,
import following and owner selection stay the same ([navigation contract](navigation-contract.md)).

A handle is a 12-hex-character result-set ID plus a one-based ordinal. A pagination
cursor uses the same set ID and a zero-based next offset. Handles survive restart
within their retention limits; they never name the latest unrelated query. In a
workspace, the result set freezes each member owner and generation, so later ranking
or configuration changes cannot retarget a handle. `show` continuations retain
source identity and remaining bytes; pass their `next` value unchanged to `show`.
A handle whose file changed answers `stale_source`: run a fresh search or an
explicitly current path read. `show 'sym:NAME'` on a changed file instead returns
the definition from the current bytes, marked `verified: false` and
`freshness: unpublished`, once a serving daemon has had 3 s to republish.
`stale_result` means the graph generation changed and `ctx` needs a fresh handle.

Paths are percent-encoded; paste them unchanged into `show` (`%20`, `%25`, `%3A`). `file:` and `path:` accept root-relative paths; absolute paths report `invalid_path`.
`show path:FILE[:START-END]` (`:N` is one line) reads contained current bytes, including unindexed Markdown, without an index, writable cache, or saved result set; `--no-daemon` bypasses the daemon.
JSON marks `source:"current_file"` and `verified:false`. The token budget alone bounds a read's rows, at most 16 source bytes per token; a longer single line is `budget_too_small`, naming the line and the `show` command that continues after it. Opaque stateless `read:path:` cursors bind the selected root/member, range, and revision across processes; revision changes return `stale_source`.
`.` and `..` resolve by text inside the root; paths that leave it, absolute paths, and symlinks are rejected. A missing path names the closest reads: an indexed file of that name, a member, a symbol, or `map DIR`. Persistent `daemon_busy` retries and current-path fallback are bounded; see the [runtime contract](runtime-contract.md#cache-and-daemon). Use the harness file reader for external inputs.

## Historical navigation

```text
trufflepig hist-index --wait
trufflepig hist-status
trufflepig --member NAME hist path:src/main.rs
trufflepig hist sym:TokenBucket
trufflepig since HEAD~3 path:src/main.rs
trufflepig since HEAD --uncommitted
trufflepig diff HEAD --target path:src/main.rs
trufflepig show SET:ORDINAL --side before
trufflepig blame path:src/main.rs
trufflepig blame path:src/main.rs --raw
trufflepig blame path:src/main.rs --ignore-revs-file .git-blame-ignore-revs
```

History requires Git 2.55 or newer and local objects. Ordinary search remains
available when history is unavailable. `hist` uses captured first-parent history;
`since` compares the exact resolved revision directly with captured HEAD, or with
one published working-tree generation under `--uncommitted`. `diff` compares a
commit with its first parent; only explicit targets permit budgeted source hunks.
Historical changes require `show HANDLE --side before|after` for exact source.
`path:` selectors use the selected root or workspace member; missing paths found
under the invocation subdirectory report root-relative spellings. `sym:` uses exact live
symbol occurrences; ambiguous matches return selectable handles. The [history contract](history-contract.md)
defines correspondence limits, immutable reads, resource exclusions, and coverage.

## Diagnostics and sessions

```text
trufflepig session start
trufflepig --session SESSION_ID search 'refill tokens'
trufflepig --session SESSION_ID show SET:ORDINAL
trufflepig session end SESSION_ID
trufflepig audit SESSION_ID
trufflepig forget-logs
```

Diagnostic logs use explicit `--session ID` or `TRUFFLEPIG_SESSION`; they do not
infer sessions from processes or daemons. Board origins use the native harness
session rules in the [board contract](board-contract.md#identity-references-and-authority).
Optional `--client NAME` labels the caller. Diagnostics default to bounded metadata;
`--diagnostics detailed` records bounded raw queries, and `--diagnostics off`
disables request recording. `audit` reports retained summaries.
See [diagnostics](diagnostics-contract.md) for delivery evidence, retention, overlap labels, incomplete-window limits, and [error codes](diagnostics-contract.md#error-codes).

## Cache and daemon

See the [runtime contract](runtime-contract.md) for cache ownership, daemon lifecycle, upgrades, and sandbox spool transport.

## Optional semantic retrieval

Default builds provide lexical/structural retrieval. Install with
`cargo install --path . --locked --features semantic` for CPU inference or
`--features semantic-cuda` for CUDA support. Configure the pinned model, ONNX Runtime
library, provider, GPU UUID, and ORT arena in `$HOME/.config/trufflepig/inference.toml`;
model and runtime paths may also use `TRUFFLEPIG_MODEL_DIR` and `ORT_DYLIB_PATH`. Run
`semantic-check MODEL_DIRECTORY` to verify assets and provider execution before
preparing a root. `semantic prepare` schedules missing source-region vectors for
background preparation; `semantic prepare --wait` waits for the requested generation, and first for the index if a new
root has none. It fails if the daemon stops or an hour passes first; units that failed are reported with exit code 0.
`semantic status` reports preparation coverage. `semantic worker status` and
`semantic worker stop` inspect or stop the shared per-user worker. Missing assets,
provider failures, pending vectors, and query timeouts remain explicit statuses
while lexical results stay available. `--no-sem` disables semantic retrieval,
including a workspace's persistent opt-in; `--rerank`/`--no-rerank` also toggles
rerank. Source regions are never embedded synchronously during search; search uses
the cache and has a 500 ms semantic query deadline before returning lexical fallback.
The [semantic contract](semantic-contract.md) defines worker, cache, snapshot, and
status behavior; [evaluation usage](evaluation-contract.md) defines the reproducible
fixture and development-task measurements.
