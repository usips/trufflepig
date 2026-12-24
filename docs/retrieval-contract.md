# Search and source inspection

## Retrieval

Ordinary search combines case-sensitive exact identifier lookup and
identifier-aware lexical retrieval. Original identifiers and snake/camel
expansions have separate index representations. Fixed snapshot, query, and
options determine ranking, with stable source-path and byte-span tie breaks;
wall-clock deadlines do not silently select which lanes contribute. The
optional [rerank stage](semantic-contract.md#optional-reranking) keeps this
determinism claim for a fixed model and provider.

`re:<pattern>` searches live files, and with `kind:file` matches indexed paths instead. Path, language, and kind filters apply before
result limits, and every lane and live walk shares one path matcher
([`PathFilter`](../crates/tp-index/src/search/path_filter.rs)). Values are percent-encoded like
indexed paths (`file:café/` and `file:caf%C3%A9/` agree). A bare `%` is encoded as
a literal percent; valid `%HH` escapes are accepted case-insensitively, so use
`%25` when a literal percent precedes two hex digits. A `file:` value matches the
root-relative paths it prefixes when some indexed path continues it at `/`,
`.`, or its end; otherwise it matches where it starts a path component
(`file:script/host` matches `crates/a/src/script/host.rs`, never `ghost.rs`, and
`file:src` beside only `src-tauri/` also reaches `crates/a/src/`). Repeated
`file:` values OR together; `-file:` values exclude paths they match at any
component start. `*` (any run of characters, `/` included) and `?` (one character) make a value
a glob that ends at a component end: `file:ui/*.ts` matches `ui/a.ts` and `ui/b/c.ts`, not `ui/a.tsx`.
`map` lists a file's members when its prefix names exactly one
indexed file (`map ./src/x.rs`, `map host.rs`), never for a directory prefix.
An empty `lang:` filters nothing; otherwise
`lang:` names a recorded language, case-insensitively: `rust`, `typescript`,
`javascript`, `csharp`, `php`, `luau`, `dreammaker`, or `text`. `rs`, `ts`/`tsx`,
`js`/`jsx`, `cs`, `c#`, `phtml`, `lua`, and `dm` are aliases; `md`, `markdown`,
`toml`, `json`, and `txt` mean `text`, which covers docs, configuration, and
every other extension.
`.php` and `.phtml` files are `php`. Other names fail with `unknown_language`.
Tests, docs, and configuration remain eligible; free-text ranking demotes tests
and docs unless a query targets them, favors phrase matches, and ranks an
identifier's definitions and uses first (see
[file ranking](ranking-contract.md)). Hits can identify
a symbol, a source region, or a file. Searchable source regions cover the entire
eligible file, including long-symbol middles and gaps between definitions.
Resource-excluded files remain discoverable by path with their exclusion reason.
A query with only path, language, or kind filters has no semantic input and skips
embedding preparation and reranking. Adding free text makes semantic retrieval
eligible, including `kind:file` queries that rank whole-file regions.

Coverage describes indexed files, parser failures, semantic coverage, and result truncation separately. An
interrupted or incomplete search cannot claim an exhaustive absence of hits. An empty complete search is
successful; unavailable lanes and stale source are explicit responses. A live `re:` scan stopped by its
deadline returns the hits it found as a partial page; see [live regex
search](ranking-contract.md#live-regex-search). An empty filtered search adds `filter_diagnosis` to coverage:
how many indexed paths each `file:` value matched, with up to three nearest paths by name when it matched
none, `lang:X matched 0 files`, and whether the filters only fail together or `-file:` excluded every match. A
complete search without hits also [names what would find something](ranking-contract.md#empty-answers).
Workspace lines pages name the members sharing each explanation.

## Immutable handles and pagination

Persisted entries (`live_source`, `commit`, `change`) carry an immutable
12-hex-character result-set ID and ordinal. `show <handle>` never redirects to
a newer search; a missing bare mistyped handle fails `invalid_handle` instead of
a path error.

`more <cursor>` names its result set and next ordinal explicitly; JSON carries
the bare cursor as `next`. Pagination keeps original ranking and revisions, and
persisted sets survive daemon restart until their ten-minute expiry. Expiration
and eviction produce explicit errors. Each database keeps the newest 200 sets, by order of insertion,
within 64 MiB compressed; a set holds at most 10,000 hits, 32 MiB plain and 2 MiB compressed
(`crates/tp-index/src/results/stored_payload.rs`). Entries are stored as locators over
shared tables and expand per page (`crates/tp-index/src/results/packed_entries.rs`). Matches left out
of a `refs` answer or a saved set are counted exactly in coverage as `omitted_hits: {count, narrow_with}`;
lines read `N hits omitted, narrow with ...`. Other capped searches report `truncated` alone. Eviction returns up
to 1,024 free pages. `results.sqlite3` and `workspace.sqlite3` are versioned caches rebuilt on `user_version` changes.

Reference targets and candidates carry explicit path, revision, and byte spans.
A page may shorten a candidate list while reporting `candidates_total` and
`candidates_truncated`; replay `more SET@OFFSET` with a larger budget to inspect
the retained list. At least one candidate remains visible when that hit fits.

## Reads and graph freshness

`show <handle>` opens and reads the source once, hashes that buffer, compares it
with the handle's revision, and renders only that same buffer. Mismatch returns
`stale_source`; indexed coordinates never address changed bytes. Moved or deleted
sources fail explicitly. In-place concurrent writes may produce an unmatched
buffer, which also fails the revision check.

`show path:a-b` explicitly reads current coordinates without claiming indexed
freshness. Paths are relative to the selected root (the selected workspace member
when a workspace is active). Reject absolute paths, traversal, and symlink escapes;
verify the opened file remains within the root. If a missing path exists relative to
the invocation subdirectory, report the equivalent root-relative spelling. A
path-like filename containing separators used by the CLI is reversibly escaped
rather than guessed.

Only the current graph is retained. `ctx <handle>` requires the handle's index
generation and source revision to match the current graph; otherwise return
`stale_result`. The agent
obtains current graph handles with a fresh search. `refs A::b` keeps sites whose target or candidate `A`
owns and unresolved sites that write `A` directly before `b`; `reference_sites_undecided` counts the
unresolved rest (`value.b()`, `Self::b()`, `parent::b()`) that may name it, not uses in unrelated languages; the
summary names it with `refs b`. `refs` exposes occurrence evidence and resolver provenance as described in the
[language contract](language-contract.md).

## Coordinates, serialization, and budgets

Half-open original-file byte spans are canonical. Displayed lines are one-based
and inclusive. Count newline bytes in the original buffer; CRLF is one break.
BOM bytes stay in offsets. Lexical text may use lossy UTF-8 decoding, but hit spans refer to the original
byte region rather than offsets inferred from that decoded text. Invalid
encoding never silently shifts source coordinates.

Paths use percent encoding of raw Unix bytes, including `%`, `:`, `@`, spaces,
control bytes, and non-ASCII bytes. `show` reports invalid source bytes as
`byte-escaped` text with explicit original-byte start/end values.
Output never injects ANSI control sequences through repository text. The CLI
emits one JSON object plus newline by default; `--json` accepts that same format.
`--format lines` selects the tab-separated renderer for result pages and `show`
(`crates/tp-index/src/results/result_lines.rs`, `crates/tp-index/src/source/show_lines.rs`); it carries the same handles,
paths, line spans, cursors, and truncation flags with a one-line coverage summary,
keeps byte-escaped text verbatim, and never applies to errors or other verbs.

Every stdout response is bounded by `o200k_base` applied to the complete serialized
response in the selected format, including headers, escaping, metadata, truncation
notices, and the final newline. The default is 600 tokens; no minimum hit count is promised. Counts come
from read-only build-time tables (`crates/tp-runtime/src/output/token_counter.rs`) and equal `tiktoken-rs`. A count is only a guarantee for that tokenizer, not an estimate guaranteed for
another model. Tiny budgets return a fitting explicit status or no bytes when
no complete status fits. Pagination has a fresh response budget.

Lifecycle fields such as creation/expiry times and random set identifiers are
excluded from the deterministic-ranking guarantee. Source and metadata are
clearly distinguishable; source excerpts do not become tool instructions.

`show` emits at most 200 source rows per response. Indexed result handles and
historical continuations keep source revision and remaining byte range in the
result cache and follow its expiry and eviction limits.
Cache-free current-path reads use an opaque stateless
`read:path:` continuation bound to the selected root/member, source revision, and
remaining byte range. It survives process boundaries without result-cache
persistence; revision changes return `stale_source`. Pass the returned continuation
to `show` unchanged.
Historical continuations retain the exact commit/blob/path identity described in
the [history contract](history-contract.md). Historical entries are invalid inputs
to live `ctx`.

One client emission boundary handles successful responses, help, version, usage
errors, execution errors, zero-budget silence, and broken pipes. Errors exit 2
with a budgeted JSON error when it fits and a separate stderr diagnostic.
Insufficient-budget failures include a retry hint on stderr even when no JSON
error fits. Budget zero emits no stdout bytes. Successful empty complete search
exits zero.
[Diagnostics](diagnostics-contract.md) distinguish prepared tokens from bytes
accepted by the stdout writer and require complete receipts for viewed evidence.

Workspace queries merge independently ranked member results before rendering.
Persisted owner identities route foreign reads and context; provenance consumes
the same output budget. See the [workspace contract](workspace-contract.md).

## Cache-free current-source discovery

`search`, `refs NAME`, and `map PATH` accept `--no-cache` to discover current
files without opening or writing the selected index or result cache. Search keeps
the normal exact, lexical, path, language, kind, and live-regex rules over bounded
current bytes; semantic retrieval and reranking are unavailable and coverage says
so. Scoped queries bind their normal path filters before reading source, and
reading starts in the invocation directory. `refs` resolves name candidates in
the extracted current files. `map PATH` outlines one file, or up to 256 files
under a directory prefix.

A literal prefilter reads bytes without extraction: `sym:` and `refs` need the
final name segment case-sensitively, and free text needs each lowercase token of
one term in order, separated only by non-alphanumeric bytes, in the bytes or
path. Text files with diacritic letters always pass, since lexical retrieval
folds them; regex and non-ASCII queries are not prefiltered. A ruled-out file
counts as searched (`prefiltered_files`). Filter-only `kind:file` queries catalog
paths without reading source; free-text `kind:file` queries rank path matches
first and read bodies only while the page has room (`body_lane`).

The source walk remains inside the selected repository root, does not follow
symlinks, excludes `.git`, `target`, `node_modules`, `.trufflepig`, and the
selected cache, and observes shared file, byte, fact, walk, hit, and deadline
limits. Extraction stops at three quarters of the remaining deadline; a walk,
read, or extraction limit returns hits found so far with `complete: false`,
`current_source.limit`, and up to five `PATH (REASON)` entries in
`unsearched_paths` (JSON only; `lines` summaries give counts and kinds). Live regex deadlines keep their
hits as a partial page. Partial pages carry a `hint` and, when a
narrower scope exists, a `next_step` command. Read/walk failures, hit caps, and
oversized text files (>2 MiB passing prefilter or >16 MiB unread) stay incomplete
and name their reason (`source_failures`, `hit_cap`, `oversized`); binary files
are policy-excluded (`excluded_files`) without breaking `complete`. Parse
failures keep lexical search complete while marking structural queries (`sym:`,
`refs`, `map`, non-`file` `kind:`) partial (`parse_failure`). Empty results
report `absence: not_proven` when incomplete. Coverage detail shrinks before hits
do; workspace `--no-cache` `lines` summarize each member's state and scope. A
cache-free hit carries a revision-bound `read:path:` handle without a persisted
set (`next` stays null); page truncation is separate from coverage completeness.

An automatic cache-free retry occurs only when the selected cache is refused
before ordinary dispatch with the typed cache-unavailable condition. The page
identifies that fallback, selected cache, and original cause. Errors from a
dispatched index operation do not trigger a current-source retry.
