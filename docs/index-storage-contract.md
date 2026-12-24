# Index database lifecycle

`<cache>/index.sqlite3` is a rebuildable cache of the working tree. Publication
semantics are in the [index contract](index-contract.md); this document covers the
database file itself (`crates/tp-index/src/store/live_index.rs`, `crates/tp-index/src/store/schema.rs`).

## Schema revision

`PRAGMA user_version` holds `crates/tp-index/src/store/schema.rs:INDEX_SCHEMA_REVISION`. Bump it
on any table, column, or index change. There are no migrations:

- The writer (`Store::open`) creates the schema in an empty database and stamps
  the revision. A database with tables and another revision, including an
  unstamped one, has every table dropped and is then recreated empty, so the
  next pass rebuilds it at generation 1 with a new index epoch.
- Discarding needs a free writer lease (`index.lock`). While another writer holds
  it, opening answers `index_warming` and leaves the file untouched.
- Readers (`Store::open_read`) answer `index_warming` for another revision.
- A worktree seed stamps its staged database with the same revision and skips a
  member index of another one (`crates/tp-index/src/store/seed.rs`).
- The [router sweep](runtime-contract.md#cache-and-daemon) removes an index of an
  older revision that no daemon has reopened.

Opening an index this build already initialized writes nothing, so `Store::open`
never waits for a publication's write lock
(`crates/tp-index/src/store/live_index.rs:is_initialized`).

New databases use `auto_vacuum=INCREMENTAL`; a discarded database gets one
`VACUUM` after its tables are dropped, which also returns its old pages.

The tables, the facts encoding, and how queries read them are in the
[layout contract](index-layout-contract.md).

A seed copies only extraction facts, up to 512 MiB as stored, and embeddings. The
embeddings copy stops 250 ms before the seed deadline, so the facts still publish.

## Corruption recovery

SQLite `DatabaseCorrupt` or `NotADatabase` on the live index is recovered by
quarantine, never by repair:

- When the writer open fails this way and the writer lease is free, the index
  and its WAL move to `index.corrupt.sqlite3` (and `-wal`), the shared-memory
  file is removed, and an empty index is created. Each quarantine replaces the
  previous one, so at most one corrupt copy is retained.
- When an unbounded pass fails this way and `PRAGMA quick_check` confirms the
  live index is damaged, the pass quarantines it under its lease and returns the
  error; the next pass rebuilds. Bounded slices only report the error. A pass that
  reads damaged `contents` does the same, because no other copy of those bytes exists.
- A held lease leaves a corrupt file in place; its writer recovers it.

Selected-cache refusals (read-only or unopenable caches) are separate; see
`crates/tp-index/src/store/cache_access.rs`. Retained checkpoint corruption follows
`crates/tp-index/src/store/index_checkpoint/checkpoint_storage.rs:is_disposable_stage_error`.

## Unchanged files

`files` records each file's `stat_size`, `stat_mtime_ns`, `stat_ctime_ns`,
`stat_inode`, and `stat_device` (`crates/tp-index/src/store/scan/file_stat.rs`). A pass first walks
and stats the tree (`crates/tp-index/src/store/scan/tree_observation.rs`): a file whose stat equals
the recorded one keeps its published revision without being read or hashed. Other
published files are read and hashed one at a time; bytes that match the published
revision are dropped, and at most 16 MiB of changed bytes are held before staging,
which reads the rest again. When every file
matches the publication and the fingerprint is unchanged, the pass stages and
publishes nothing; it only records stats observed for files whose revision stands.

A stat is recorded only when its modification and status-change times are at least
2 s older than the pass start; a racy file is hashed again on the next pass, as in
Git's index. Read errors and files whose length changed while being read record no
stat, and a cancelled extraction is read again. Stat columns are observations, not
index content.

## Staged build

Each pass stages into `stage-*/index.sqlite3` with `journal_mode=OFF` and
`synchronous=OFF`; any failure discards the directory. Staged tables are loaded
without secondary indexes, and staged documents are plain rows rather than FTS.
Staged file ids follow walk order exactly as in a full rebuild, because the PHP
resolvers order by row id. Module candidates follow paths, and provenance names
classes and add-ons by content, so neither depends on row ids. Every file's definitions
are staged, but only the occurrences a resolver reads: whole PHP files, and `require`,
`import_path`, and `include` elsewhere (`crates/tp-index/src/store/scan/fact_rows.rs`). Calls are
not staged. Bytes, extraction cache rows, and regions are staged
only for files listed in the staged-only `restaged` table: a new or changed
revision, or every file when the live `regions_contract` meta differs from
`crates/tp-index/src/store/regions.rs:contract`. Published bytes of the other revisions are then
copied from the live index, so resolvers read the complete tree. The pass creates
the secondary indexes after the scan and before resolution. Inserts reuse
statements compiled once per connection.

## Cross-file resolution

Resolution is global: module and include targets, and PHP inheritance, XenForo
extensions, and parent projections read other files' definitions and bytes, and the PHP
resolvers share one derived-fact budget, so an
edit to one file can change rows stored for any other. Each staged pass therefore
runs every resolver over the complete staged tree, exactly as a full rebuild does,
and publication compares results instead of predicting dependents. Tracking
dependents would duplicate each resolver's lookup rules and drift with them.

## Publication storage

Publication writes the difference between staged and live rows
(`crates/tp-index/src/store/publish/diff_writes.rs`); an empty index takes the same path:

- Files pair by path; a path keeps its `files.id`, and an added path gets a fresh id.
- Definitions of a changed file compare by ordinal; a definition that only moved
  leaves the name index alone. Postings change only for names the file gained or lost.
- Staged occurrences are compared with the file's facts, and what differs becomes its
  resolutions. Resolutions and relationships are replaced per file when they differ,
  with definition ids moved to live files (`crates/tp-index/src/store/publish/resolver_rows.rs`).
- Regions and their FTS documents of restaged and removed files are deleted by
  rowid and reinserted under fresh ids.
- Bytes are added for restaged revisions and dropped once no file references them;
  extraction cache rows keep exactly the current version's rows for current files.

The result is the full rebuild's rows up to row ids, stat columns, and row order.
Foreign keys are off inside the transaction, which writes files and their rows
together. FTS5 drops
delete markers only when a merge reaches its oldest segment, so the `documents_churn`
meta counts documents deleted or inserted since the last `optimize`; once it reaches
a quarter of all documents, the publication runs `optimize` and resets it. FTS5
automerge bounds segment counts in between.

After a committed publication the writer reclaims space, best effort:
`PRAGMA incremental_vacuum` returns free pages to the filesystem, then
`wal_checkpoint(TRUNCATE)` runs without waiting on its busy handler. A reader on
an older snapshot leaves the WAL in place; `journal_size_limit` (64 MiB) trims it
at a later reset. A bounded slice skips reclamation once its deadline expires.

## Connections

| Connection | Journal | Sync | Page cache | Map |
| --- | --- | --- | --- | --- |
| Writer | WAL | NORMAL | 8 MiB | none |
| Reader | WAL (read-only, `query_only`) | n/a | 2 MiB | 256 MiB |
| Staged build | OFF | OFF | 4 MiB | none |

`synchronous=NORMAL` can lose the last publication on power loss but never
corrupts the WAL; the next reconcile republishes it.

## Extraction cache identity

Durable extractions key on `crates/tp-index/src/store/scan.rs:extraction_cache_version`: the
extraction contract revision, the word lists that facts store by
position, and the locked versions of every `tree-sitter*` crate, which `crates/tp-index/build.rs` reads from the workspace `Cargo.lock`
into `TRUFFLEPIG_GRAMMAR_VERSIONS`. Other dependency changes keep cached facts. Bump
`EXTRACTION_CONTRACT_REVISION` for any extractor change.
