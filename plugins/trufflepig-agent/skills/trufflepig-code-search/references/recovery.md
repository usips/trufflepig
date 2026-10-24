# Linked worktrees, feedback, and recovery

Runtime detail moved out of [the code-search skill](../SKILL.md). Read it when a
footer says `warming`, `served from`, `differs`, or `partial`, when a read is
busy or refused, or when a Trufflepig failure forces a workaround.

## Linked worktree reads

A linked worktree is its own checkout: run from it (`cd DIR && trufflepig-agent ...`
or `--root DIR`). Standalone parent reads use the main checkout's default cache even with
custom `--cache`, which holds worktree results and divergence. Workspace parent reads use the
configured member cache under the workspace base; worktree results/divergence stay separate.
Index-based parent reads need a writable selected result cache. Explicit current paths read bytes
without a cache; `refs` stays index-only. The footer reads like
`lunatic@wt warming → served from lunatic index (3 files differ)`. A `differs` hit
can retain parent coordinates. `show` re-extracts changed files; failed
re-extraction may show unverified parent bytes, so check `verified` and `source`.
An exact `sym:` miss with no parent-index candidate refreshes divergence and checks at
most 64 changed files. If more than 64 paths changed, Git probing fails, or a
changed file remains unchecked, coverage is partial and truncated, so absence
is not exhaustive and home does not widen.
Fallback reads reuse divergence for five seconds; `show`/`ctx` handles keep parent identity.
`more` pages survive parent republishes. Without a parent, the footer says
`warming (no parent index)`. See the
[workspace contract](https://github.com/usips/trufflepig/blob/master/docs/workspace-contract.md) and
[index contract](https://github.com/usips/trufflepig/blob/master/docs/index-contract.md).

## Failure feedback

Report a Trufflepig failure only when it forces a workaround. Use the four-field
body, categories, and 4 KiB limit in the
[feedback contract](https://github.com/usips/trufflepig/blob/feat/trufflepig-board/docs/board-feedback-contract.md#report-fields);
do not copy a second template here. The wrapper adds call metadata,
never source output. If reporting fails, state that once and continue the fallback.

## Retry budgets and bounded fallbacks

For a complete empty search, refine terms or try one exact/regex search before a bounded fallback.
`warming` with a `served from` footer is an answer. Reads share one 30 s budget and at most five
attempts, including startup, transport, and fallback. Board/feedback writes retry typed contention
at most twice; other writes run once. Never automatically replay an ambiguous write.
`show FILE`, `show path:FILE`, and `read:path:` continuations use one current-file fallback after
explicit `daemon_busy` retries or immediately on pre-dispatch `index_cache_unavailable`.
A busy retry reserves 250 ms for that fallback; other timeouts and database locks do not trigger it.
For cache-free discovery, use `--no-cache search 'sym:NAME'`, `--no-cache search 'file:NAME kind:file'`,
or `--no-cache map FILE`. These bounded current-source reads write no cache and skip semantic/rerank.
`--no-daemon search/map` also falls back on a typed pre-dispatch cache refusal; `cache_fallback`
preserves the selected cache and cause. Neither mode bypasses source permissions or root containment.
Current-source coverage names caps and unread files: partial coverage never proves absence.
Copy returned `read:path:` handles to `show`; they bind current bytes to their verified root, expire
when bytes change, and have no persisted `more` page. Use `ws:all` or `in:MEMBER` for dependency
ownership; an unreadable home path can suggest a verified configured member without redirecting it.
After another busy search, retry manually at most once after load clears, then use this bounded
fallback. Do not loop, change cache identity, strip rejected flags, or restart services for repair.
For an unreadable known path, use the harness's bounded exact-file reader and report the failure.
See the [CLI contract](https://github.com/usips/trufflepig/blob/master/docs/cli.md) and [runtime contract](https://github.com/usips/trufflepig/blob/master/docs/runtime-contract.md).
