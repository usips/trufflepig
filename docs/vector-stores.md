# Vector stores

Where source and query vectors are kept, and when they are moved or deleted. How they
are computed and used is in the [semantic contract](semantic-contract.md).

## Layout

Every checkout of one Git repository reads and writes one store,
`objects/<hash of the common directory>/` below the default cache base, so a worktree
sees the vectors of its main checkout. Roots outside Git, and a cache chosen with
`--cache`, keep the store inside their own cache
(`crates/tp-semantic/src/embedding_store/location.rs`). Rows hold a content key and a
vector; the key covers the model and input contract. Readers open one SQLite snapshot
without a lock and treat a missing store or an invalid vector as a miss. A store has a
5 GiB budget; when it is full, preparation ends in `capacity`.

Query vectors match no source region, so each cache directory keeps the 2,048 most
recently used ones apart in `query-vectors.sqlite3`.

Store files are numbered. A reader that meets damage leaves a mark; the next writer or
router sweep checks the file and, if it fails, creates the next number from every vector
that can still be read. The damaged file stays until the next replacement. Searches
answer lexically meanwhile.

## Upkeep

The router sweep (`crates/tp-index/src/vector_upkeep.rs`) keeps stores:

- **Moving.** Vectors in a root's older `embeddings.sqlite` are copied in, and
  preparation does the same before it computes anything. The old file is then emptied in
  place, unless a preparation still holds its lease. One that is damaged or of another
  layout stays and is reported under `kept`. While a move runs, `semantic status` says
  `moving_vectors`.
- **Collecting.** At most daily, vectors no root's regions use are recorded, and removed
  when a collection at least a day later finds them unused again. The pass stops before
  recording anything, and reports `deferred`, while any root of the repository has an
  index that is missing, empty, unpublished, of another schema, unreadable, or from a
  scan with unreadable directories. A cache whose repository cannot be determined
  defers every store. A cache no writer ever opened an index in is ignored, and one
  whose index is gone stops deferring when it is evicted.
- **Removing.** A store goes with its repository, under the rule for
  [histories](history-contract.md#storage).
