# Free-text ranking

How ordinary (non-`sym:`, non-`re:`) search orders files. Fixed snapshot,
query and options determine the order ([retrieval contract](retrieval-contract.md)).
SQLite sorts candidate metadata. Selected hits read indexed source by revision
for line coordinates and previews.

## Lanes and fusion

Ordinary queries collapse each retrieval lane to its first region per file
before a 1,000-file lane cap. Lanes run in this order
([`concept_query`](../crates/tp-index/src/search/concept_query.rs)):

- exact definitions of the whole text; for `A::b`, the definitions of `b`
  that `sym:A::b` resolves ([`qualified_name`](../crates/tp-index/src/search/qualified_name.rs));
- identifier occurrences: for a single identifier-shaped token (with `_`,
  `::`, a lower-to-upper case change, or letters and digits), files with an
  occurrence of that name (for `A::b`, of `b` in files that also use `A`), most
  uses first, represented by the region of the first declaration or use;
- for two or more terms, a phrase lane and an all-terms (one region) lane;
- the any-term lane and filenames, as for every free-text query.

Ranks combine with reciprocal rank fusion (`k = 60`), with stable path ties.
Lane weights are 3 for an identifier query's exact declarations (not locals,
parameters or imports), 2 for phrase matches, 3 for the any-term lane of text with two or more terms (not
identifiers or `kind:file`), and 1 otherwise. Filename
evidence has weight 2 for an exact normalized stem, 1 for all query tokens in
the basename, and 0.5 for partial path matches. An identifier query ranks files
in tiers before score: a file whose stem is the token (`tick_rate.rs`), then
files declaring it, then files using, binding or importing it, then the rest.
Phrase evidence keeps its lane weight in reciprocal-rank fusion and does not
change these identifier ordering tiers.

The returned hit for each file comes from its strongest evidence across lanes.
Phrase evidence shares the top representative tier with named and declared
evidence when identifier tiers apply; identifier uses follow, then absent
evidence. For other queries, phrase hits precede hits without phrase evidence.
Equal-tier evidence keeps the earlier lane, then the earlier rank within that
lane. This representative hit supplies the file's region and the evidence used
by reranking. A text quoted as one `"…"` literal (no inner quotes) runs the
phrase lane alone.

## Path prior

A path prior multiplies each lane contribution of test paths and Markdown
files (including `AGENTS.md`, `CLAUDE.md`) by 0.7: a demoted file at lane rank
`r` scores like an undemoted one at rank `1.43r + 26`. A test path
([`path_class`](../crates/tp-index/src/search/path_class.rs)) has a `tests/`, `__tests__/`,
`spec/` or `testdata/` directory, or a `test/` one not followed by `src/`; a
`tests` or `*_tests` stem; a `.test.` or `.spec.` name; or is `*_test.go`,
`*_test.py`, `test_*.py` or `*_spec.rb`. Bare `test` stems, other `*_test`
stems and `fixtures/` directories are production paths. Tests keep full weight
when the query names tests (`test`, `tests`, `testing`, `spec`, `fixture`) or a
`file:` component is a test directory; docs keep it when the query names docs
(`doc`, `docs`, `documentation`, `readme`, `markdown`, `md`, `agents`,
`claude`, `guide`), sets `lang:text`, or `file:` selects a doc path or `docs/`.
`kind:file` queries and, outside identifier queries, files whose basename holds
every query term are never demoted ([`path_prior`](../crates/tp-index/src/search/path_prior.rs));
demoted files remain eligible. Semantic file ranks then fuse with the combined
ranking at equal weight, the prior applying once to them and the identifier
tiers holding; literal queries skip them. After the current-source check, an
opt-in rerank stage reorders the top 32 fused files, once per query; hits
replaced from current bytes stay unscored. A workspace reranks its merged member
ranking rather than each member's; see the
[semantic contract](semantic-contract.md#optional-reranking).

## Current-source check

Before an answer is ranked for display, every file among its indexed hits is hashed from current bytes on the
shared read threads. Hits from removed files disappear. Hits from changed files are replaced by what the same
lanes find in the current text, and later candidates move up. Re-extraction covers 64 changed files, or more
while fewer than 20 hits are confirmed. A hit that cannot be confirmed (binary, oversized, unreadable,
unextractable, or out of time) is left out and named in `unsearched_paths`, which is the only way this check
makes a page partial. `refs` keeps such sites and flags them `differs`. A page from `more` shows hits as
checked when the search ran.

## Live regex search

Hits list sources before tests before docs, leaving with the sources any class the query targets (see
[path prior](#path-prior)). Within a class, lines that declare the whole matched name come first
([`declared_name`](../crates/tp-index/src/search/live/declared_name.rs) reads leading keywords), then path
and line order. Hits from one file keep line order.

The walk opens only directories a `file:` prefix can reach. At most eight threads read files and share one
slot for files over 1 MiB. A capped scan keeps the same hits on every run. A scan uses at most three
quarters of the remaining deadline. Stopped there, it returns its hits as a `truncated`, partial page:
`live_unscanned_files` counts listed files left unread and `live_scan` records `incomplete`. Such a page
never proves absence, and an implicit home search that ends this way does not widen. Cancellation, or a
deadline spent before reading, fails with `timed_out`.

## Empty answers

`filter_diagnosis` also names the one change that finds something, with example paths and the command to
run: another letter case, no `kind:`, no `file:`, or `refs` for a name that is used but not defined
([`empty_answer`](../crates/tp-index/src/search/empty_answer.rs)). Live scans for this share at most 1.5 s,
and a workspace explains only the first member it searches.
