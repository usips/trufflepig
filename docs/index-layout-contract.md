# Index layout

What `index.sqlite3` stores and how readers use it. The tables are in
`crates/tp-index/src/store/schema.rs`; the file's lifecycle, staging, and publication are in the
[storage contract](index-storage-contract.md).

## Stored once

Names, definition kinds, and resolver provenances are interned
(`crates/tp-index/src/store/interning.rs`); a publication that runs `optimize` also drops
unused names and provenances. The `definitions` view restores the text.

- `contents` holds one checksummed zstd frame per revision, with its length and last
  line in plain columns (`crates/tp-index/src/store/contents.rs`). It is the only copy of
  source text: `regions` holds spans, and `documents` is a contentless FTS5 table.
- `extraction_cache.facts` holds each file's definitions, occurrences, and
  relationships ([facts encoding](#facts-encoding)); `files.facts_id` names a file's row, and
  `files.module_references` marks the files whose facts hold module paths.
- `name_files` lists the files that have an occurrence of each name.
- `occurrence_resolutions` holds only occurrences whose target, candidates, or
  provenance a resolver changed, by extraction ordinal. `synthetic_occurrences` holds
  XenForo metadata occurrences, which no extraction reports.
- `relationships` holds every kind but `calls`, which readers take from the facts.

**Definition ids** are `files.id << 17 | ordinal`
(`crates/tp-index/src/store/definition_id.rs`), so a file's definitions are one rowid range.
The ordinal is the extraction position, and a file's own module definition always has
the last one. An edit can therefore renumber a file's other definitions: nothing outside
one publication may store an id, and cross-file rows are derived again when their
target's file changes. The extraction fact limit keeps ordinals in range. Select a file's
definitions with `d.id BETWEEN f.first_definition AND f.last_definition`; the view
computes `file_id`, so filtering on it reads every definition.

## Facts encoding

A blob (`crates/tp-index/src/store/facts.rs`) is a format byte, a checksum, and four sections:
sorted strings, definitions, occurrences grouped by name, and relationships. It is a
function of revision, grammar, and extraction version alone and holds no index ids, so
equal files share one row. Kinds, roles, and static provenances are stored as positions
in the `tp-extract` word lists, which the extraction version hashes.

Blobs are untrusted. Every length, offset, and position is checked, and a failure is a
typed `FactsError`, never a panic. A pass that reads such a blob extracts the file again
and replaces it. A query extracts it again from `contents` and answers from that.

## Region keys

`regions.content_key` holds the 32-byte key a region's vector is stored under, so semantic
search and preparation match vectors without reading `contents`
(`crates/tp-index/src/store/region_keys.rs`). A key covers the text, the embedding model, and its
input contract; the `region_key_contract` meta names the last two. When they change, the
next unbounded pass recomputes every key in place, without a new generation. Until then, and
for rows a build without the semantic feature wrote, readers compute keys from the text.

## Occurrence reads

`crates/tp-index/src/store/occurrence_lookup.rs` reads a name's files from `name_files`, then only
that name's group from each blob, and applies stored resolutions. An unresolved call,
read, or type outside PHP takes global candidates: the first 64 definitions of its name in
its language (TypeScript and JavaScript count as one), by path, span, and ordinal. They
are derived per query, so an edit never rewrites another file's rows for them, and the
order never depends on row ids.
