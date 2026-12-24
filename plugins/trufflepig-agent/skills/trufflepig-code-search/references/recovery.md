# Worktree fallback and recovery

Read this when a footer says `warming`, `served from`, or `differs`, when a read
reports `verified: false`, or when a search fails, is busy, or returns nothing.

## Linked worktrees

A linked worktree is its own checkout: run from it (`cd DIR && trufflepig-agent ...`
or `--root DIR`).

- Standalone parent reads use the main checkout's default cache, even with a
  custom `--cache`; that cache holds the worktree's results and divergence.
- Workspace parent reads use the configured member cache under the workspace
  base; worktree results and divergence stay separate.
- Index-based parent reads need a writable selected result cache and cover
  `search`, `refs`, `map`, and `show sym:`; explicit current paths read bytes
  without a cache.
- While the worktree index warms, the footer reads like
  `lunatic@wt warming → served from lunatic index (3 files differ)`. Without a
  parent it says `warming (no parent index)`, and an `index_warming` refusal
  names the reads that work meanwhile: `show path:FILE` and `--no-cache` discovery.
- `map FILE` outlines a current file that the serving index does not list yet.
- A `differs` hit can keep parent coordinates. `show` re-extracts changed files;
  failed re-extraction may show unverified parent bytes, so check `verified` and
  `source` before claiming current bytes.
- A plain, `sym:`, or `refs` miss with no parent-index candidate refreshes
  divergence, prefilters up to 4,096 divergent files against query literals, and
  re-extracts at most 64 matching files. Exceeding caps, a failed Git probe, or
  an unchecked file makes coverage partial and truncated (`--json` names up to five
  `unsearched_paths`): absence is not exhaustive and workspace home does not
  widen.
- Fallback reads reuse divergence for five seconds; `show`/`ctx` handles keep
  parent identity, and `more` pages survive parent republishes.

See the [workspace contract](https://github.com/usips/trufflepig/blob/master/docs/workspace-contract.md)
and [index contract](https://github.com/usips/trufflepig/blob/master/docs/index-contract.md).

## Empty, busy, and failed calls

- For a complete empty search, refine terms or try one exact or `re:` search
  before a bounded fallback. `warming` with a `served from` footer is an answer.
- Reads share one 30 s budget and at most five attempts, including startup,
  transport, and fallback. Board/feedback writes retry typed contention at most
  twice; other writes run once. Never replay an ambiguous write automatically.
- `show FILE`, `show path:FILE`, and `read:path:` continuations use one
  current-file fallback after explicit `daemon_busy` retries, or immediately on
  pre-dispatch `index_cache_unavailable`. A busy retry reserves 250 ms for that
  fallback; other timeouts and database locks do not trigger it.
- For cache-free discovery (e.g. a read-only sandbox), use `--no-cache` with
  `search 'sym:NAME'`, `search 'NAME kind:file'` (path matches first),
  `refs NAME`, `map FILE`, `map DIR/`, or `show sym:NAME`. Symbol reads also fall
  back automatically when the selected cache refuses access. These bounded reads write
  no cache and skip semantic/rerank lanes; run them one at a time, not in parallel.
- A partial page keeps its hits; follow its `next:` command or `hint:` scope
  (`file:DIR/`) instead of retrying the same query.
- `--no-daemon search/refs/map` also falls back on a typed pre-dispatch cache
  refusal; `cache_fallback` names the selected cache and cause. Neither mode
  bypasses source permissions or root containment.
- Current-source coverage names caps and unread files; partial coverage never
  proves absence.
- Copy returned `read:path:` handles to `show`. They bind current bytes to their
  verified root, expire when bytes change, and have no persisted `more` page.
- Use `ws:all` or `in:MEMBER` for dependency ownership. An unreadable home path
  can suggest a verified configured member without redirecting to it.
- After another busy search, retry manually at most once after load clears, then
  use the bounded fallback above. Do not loop, change cache identity, strip
  rejected flags, or restart services for repair.
- For an unreadable known path, use the harness's bounded exact-file reader and
  report the failure.

See the [CLI contract](https://github.com/usips/trufflepig/blob/master/docs/cli.md)
and [runtime contract](https://github.com/usips/trufflepig/blob/master/docs/runtime-contract.md).
