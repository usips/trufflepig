# Definition, reference, and outline navigation

By default, `show 'sym:'`, `refs`, and `map` answer from one published
snapshot. `--no-cache` symbol, map, and refs reads use current bytes as
described below. Every
word after the verb belongs to the query, so `show sym:X file:src/` and
`refs X lang:rust` need no quotes. `file:`/`-file:` values follow the
[retrieval contract](retrieval-contract.md) path-filter rules; `map PATH` treats
`PATH` as one `file:` value and outlines members when it names exactly one
indexed file. Qualification and import limits are in the
[language contract](language-contract.md).

## `show path:FILE[:START-END] ...`

Two to eight explicit `path:` targets share a checkout, workspace member and
request deadline. The client holds the selected directory open for the whole
request and reads targets locally in order, including duplicates,
with the [single-path rules](cli.md) for containment and current-file identity.
Read symbols, handles and continuations separately. Historical sides do not
apply. The token budget applies to each target. The complete response, including
JSON framing, fits the budget times the number of targets. That product may
not exceed 1,000,000 tokens.

JSON returns a `reads` array of ordinary source pages, each with its own revision,
verification fields and continuation. Lines output places complete pages one
after another, each with its own verification footer. A failed read occupies
its original position with `target`, `error` and `verified: false` in JSON, or
a target line, an `error:` line and `verified: false` in lines output. If space
is tight, the error shortens to its code, then the target to its one-based
position (`#2` for the second target).

Any failed read yields exit status 2 and a count on stderr while stdout retains
the ordered pages. Invalid requests, deadline expiry and budgets too small
for even a compact error fail the whole command.

Missing paths can offer a filename search in the same checkout. Indexed
candidate locators are disabled under `--no-cache` and otherwise use at most
500 ms of the remaining request deadline per miss.
For missing symbols the CLI suggests a shell-quoted literal regex
search with the original filters. The suggested commands preserve explicit
root, cache, workspace and member selection and cache-free mode. Searches
suggested for implicit workspace home reads include `ws:home`.

## `show 'sym:NAME [file:P] [lang:L] [kind:K]'`

Candidates are definitions named `NAME`; `sym:A::b` keeps `b` owned by type or
trait `A` (`impl A`, `impl Trait for A`, class `A`) or under module path `A`.
They rank by kind tier (declarations, modules, members, then locals and
imports), then non-test before test sites, then the file sharing the most leading
directories with the invocation directory (a workspace command's cwd relative to
its member root; the root for a single repository), then path. `search 'sym:'`
ranks its hits the same way.

The best candidate is read as a verified handle read. When an import outranks
every declaration, `show` follows its spelled path (`use a::b as c`, `pub use
a::b`) through at most four imports, resolving `crate::`, `self::`, and
`super::` against the importing module, and reads the declaration reached.

JSON adds `definitions` (declarations), `imports` (import rows, when nonzero),
`also` (up to five `PATH:START-END KIND` locators, tied declarations first), and
for an import trail `import: {via: [{site, path, reexport}], followed,
candidates}`, where `site` is `PATH:LINE` and `candidates` counts declarations
tied at the reached one's rank. Lines output prints `definitions: N (+M
imports)`, `also:` rows, and `via: re-export of a::b at PATH:LINE -> ... (1 of
N)`, or `import of a::b at PATH:LINE (declaration not indexed)`. A missing name
fails with `no_definition`, naming active filters and, when they excluded every
candidate, the count and best match without them.

`--no-cache show sym:NAME` selects from a bounded current-source snapshot without
persistent caches. An unwritable selected cache triggers this fallback automatically;
timeouts and corrupt caches remain errors. Name filters, ranking, and import following
stay the same: the scan prefilters namesake files and reads import targets outside a
`file:` filter when needed. It requires complete coverage to establish the best
candidate; an incomplete scan returns `source_unavailable` with coverage. Its
`read:path:` continuation binds the selected root and source revision; later reads
return `stale_source` if the file changes.

## `refs NAME [file:P] [lang:L] [kind:K]`

Sites are occurrences named `NAME`, reported as resolved, candidate, or
unresolved. `kind:` matches the occurrence role (`call`, `declaration`,
`import`, ...) or the kind of its resolved or candidate target; `refs A::b`
keeps sites whose target or a candidate is owned by `A`. A call on a value
other than the enclosing object (`job.b()`, not `self.b()`) has a type nobody
resolves: when its candidates are only its own file's definitions, they can name
`A` but not rule it out, so other owners count it as undecided. Rows order the
declaration, other code, imports (including `use` bindings), then every test
site whatever its role, each tier in path order. For `A::b`, sites that resolve
to `A` or write its name come before all sites that only may refer to it. Sites
on one line with the same role and resolution collapse into one row whose
`repeats` field holds the count (lines output appends `×N`). Coverage adds the exact totals `reference_sites` and
`reference_files`, and [`omitted_hits`](retrieval-contract.md#immutable-handles-and-pagination)
past the 10,000-site cap; the coverage summary reads `refs T sites in F files`.

Indexed `refs` verifies candidate files against current disk bytes (up to 128
hashed and 64 re-extracted): deleted files and files where the identifier was
removed disappear, modified unqualified files replace stale sites with current
occurrences, and overflow, unextractable files, or modified files that still
contain a cross-file-qualified or definition-kind target stay marked `differs`
with partial coverage and up to five `unsearched_paths`. Linked worktrees using
parent fallback also prefilter divergent files (up to 4,096 files / 128 MiB) to
discover newly added sites and drop removed ones, updating `reference_sites` and
`reference_files`.

## `map PATH`

A file lists types, functions, methods, and constants in source order, then
fields, variants, properties, and `mod` declarations. It omits the whole-file
module row and items of Rust `extern` blocks, which extraction marks with the
`extern block` container. A prefix lists one `kind: "file"` row per indexed
file spanning the whole file, whose `name` lists its types, then top-level
functions, constants, and macros, then `mod` declarations, comma-separated and
ending in ` +N` when more did not fit. A path with no indexed file fails with
`no_indexed_path: no indexed file under PATH; nearest: ...`, naming up to three
same-basename files or the closest entries under the deepest existing ancestor.
A path naming a current, extractable file that the published index does not
list yet (an unfinished reconcile, or a parent index that predates it) is
outlined from current bytes instead, with coverage
`worktree_map.status: "unindexed_current_file"`.

In a workspace, a miss counts as no home hits; the error is returned only when
no searched member has a row. A path that home resolves is answered there, even
by an empty outline, and does not widen.

With `--no-cache`, `map PATH` instead outlines the current root-relative file
at that path, or the per-file rows of up to 256 current files under a directory
prefix, without consulting an index or result cache. Its outline uses the same
item ordering and exclusions; a larger directory is partial and suggests a
subdirectory. `refs NAME` reads only current files containing the name and
resolves candidates among them, so cross-file targets are name candidates rather
than indexed imports. Each handle is a revision-bound `read:path:` cursor, so
`show` reads those current bytes without retaining a result set. A changed file
returns `stale_source`; traversal and symlink escapes remain invalid.

Test sites are paths with a `tests/`, `test/`, `__tests__/`, `fixtures/`, or
`testdata/` directory, `tests.rs`, `test.rs`, `*_test.*`, `*_tests.*`,
`test_*`, `*.spec.*`, or `*.test.*` files, and items or occurrences inside a
`mod tests`/`mod test` scope.
