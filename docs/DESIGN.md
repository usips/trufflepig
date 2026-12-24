# Trufflepig design

Trufflepig locates source spans for agents exploring complex repositories. Exact
identifiers, lexical search, structural navigation, and verified follow-up reads
are the core. Correct source identity takes priority over compact output.

The required scope is a Linux CLI operating locally on CPU, with Rust,
TypeScript/JavaScript, C#, PHP, Luau, and DreamMaker extraction. Tests, documentation,
configuration, and uncovered regions of source files remain searchable. Optional
semantic retrieval requires an explicit `--sem` request.

## Contracts

[CLI usage](cli.md) describes runnable commands and current operational limits.

- [Search, handles, reads, and output](retrieval-contract.md)
- [Free-text lanes, evidence tiers, and path prior](ranking-contract.md)
- [Definition, reference, and outline navigation](navigation-contract.md)
- [Authoritative storage and publication](index-contract.md)
- [Index database revision, recovery, and reclamation](index-storage-contract.md)
- [Index tables, facts encoding, and how queries read them](index-layout-contract.md)
- [Cache ownership, daemon lifecycle, and transport](runtime-contract.md)
- [Router binary replacement, read fallback, and daemon placement](router-lifecycle.md)
- [Plan revisions, task claims, commit links, and storage](board-contract.md)
- [Board and feedback command grammar](board-cli-contract.md)
- [Feedback filing, triage, and the durable outbox](board-feedback-contract.md)
- [Local board HTTP, authentication, and live views](board-web-contract.md)
- [Board web UI behavior](board-web-ui.md)
- [Historical navigation and local Git objects](history-contract.md)
- [Diagnostic retention, sessions, and delivery evidence](diagnostics-contract.md)
- [Language extraction and relationship evidence](language-contract.md)
- [PHP extraction and XenForo metadata candidates](php-contract.md)
- [Semantic inference gate and resource limits](semantic-contract.md)
- [Vector stores shared by checkouts](vector-stores.md)
- [Evaluation and acceptance](evaluation-contract.md)
- [Retained licensing declarations for Josh](licensing-notes.md)

These documents specify required behavior. Executable tests and evaluation
reports establish what the implementation actually verifies; a requirement alone
is not evidence of support or measured performance.

## Workspace crates

The repository root is the `trufflepig` binary package and the Cargo workspace.
Library crates live under `crates/`; each depends only on crates listed before it.

| Crate | Owns | Workspace dependencies |
| --- | --- | --- |
| `tp-extract` | tree-sitter and DreamMaker extraction | none |
| `tp-kernel` | pure zero-I/O error codes, identities, spans, output format types, path codec, request context | none |
| `tp-runtime` | OS/process/Git runners, SQLite query deadlines, tokenizer output budgets, line diffs, workspace config, daemon socket/spool transport, build identity | `tp-kernel` |
| `tp-semantic` | embeddings, rerank, the inference worker; `semantic` and `semantic-cuda` features | `tp-kernel`, `tp-runtime` |
| `tp-index` | store, publication, sources, search, results, probes, optional semantic preparation (`semantic` feature) | `tp-extract`, `tp-kernel`, `tp-runtime`, optional `tp-semantic` |
| `tp-history` | Git history, blame, and source diffs | `tp-extract`, `tp-index`, `tp-kernel`, `tp-runtime` |
| `tp-board-domain` | pure zero-I/O board actors, validated IDs, vocabulary, protocol ops/records, `BoardBackend` trait | `tp-kernel` |
| `tp-board-store` | durable SQLite board store, Git commit ingest/review packets, board config, projects, markup, runtime markers | `tp-board-domain`, `tp-kernel`, `tp-runtime` |
| `tp-board-web` | local/LAN board HTTP server, HMAC guard, SSE stream, and embedded web UI assets | `tp-board-domain`, `tp-board-store`, `tp-kernel`, `tp-runtime` |
| `tp-board` | board CLI grammar, router/client transport, `BoardHost`, feedback outbox, and budgeted rendering | `tp-board-domain`, `tp-board-store`, `tp-kernel`, `tp-runtime` |
| `tp-standards` | standalone standards gate crate (lines, docs, tree, names, layout, orphans, tuples, crate edges, build cache, debt ratchets) | none |
| `tp-test-support` | dev-only test harness (runtime `repo_root`, `target/t` scratch, Git & socket fixtures) | `tp-kernel` |
| `trufflepig` (root) | `cli`, `daemon`, `system`, `workspace`, `diagnostics`, `main.rs` | `tp-board`, `tp-board-domain`, `tp-board-store`, `tp-board-web`, `tp-extract`, `tp-history`, `tp-index`, `tp-kernel`, `tp-runtime`, optional `tp-semantic` |

The root package pins `[[bin]] name = "trufflepig"`, keeps `default = []` so
default installs stay minimal and CPU-only (zero `tp-semantic`, ONNX Runtime,
embedding, reranker, or CUDA dependencies), and enables optional `tp-semantic`
only when `--features semantic` or `--features semantic-cuda` is requested. Shared test fixtures
live in the dev-only `tp-test-support` crate rather than Cargo features on
production crates. `src/cli/emission.rs:execute` installs
`crates/tp-runtime/src/build_identity.rs:BuildIdentity` once at startup; its first
reader hashes the running image with BLAKE3, so workspace edits never require a root
`build.rs` or invalidate cross-worktree compilation caches.
`crates/tp-index/build.rs` derives the extraction-cache grammar versions from
the workspace `Cargo.lock`.

## Errors, concurrency, and determinism

Library crates define compact `thiserror` error enums (`<= 40 B`, cold payloads
boxed) implementing `tp_kernel::coded_error::CodedFailure` over 8-byte
`CodedError` wrappers; `anyhow` is confined to the root `trufflepig` CLI
boundary (`src/cli_errors.rs`). Production crates enable
`clippy::unwrap_used`, `clippy::expect_used`, `clippy::panic`, `clippy::todo`,
`clippy::unimplemented`, and `clippy::print_stdout`.

Concurrency stays on one synchronous lock family (`std::sync::Mutex` and
`Condvar`, enforced by `tp-standards`) with `arc_swap::ArcSwapOption` for
lock-free read-mostly handle swaps (`src/cli/root_daemon.rs`). Every production
channel is a bounded `std::sync::mpsc::sync_channel` with explicit non-blocking
shedding and drop counters on overload (`RequestPool`, `DiagnosticQueue`,
`WorkerRuntime`, `RerankLane`), and hot cross-thread atomics are padded with
`crossbeam_utils::CachePadded`. Deterministic output crates (`tp-extract`,
`tp-index`, `tp-history`, `tp-board-domain`, `tp-board-store`, `tp-board`)
enforce `clippy::iter_over_hash_type`.

## Scope boundaries

Repository content is data, never executable instructions. Trufflepig does not
edit source, answer questions in generated prose, upload source, or provide a
complete compiler/type-checker model. Candidates remain visible and distinct
from statically resolved relationships.
The board stores agent-authored plan text and evidence; Trufflepig generates none.

The live SQLite WAL database with FTS5 publishes source and graph facts together.
A separate history database retains immutable Git facts and captured-tip traversal
views; diagnostics retain bounded observations and explicit session baselines.
A live result identifies its source revision and index generation. Historical
changes identify commit, blob, path, and original-byte span on each side. These
databases have independent transaction boundaries. The board has its own durable
database, independent of source, history, and diagnostic caches.

Tantivy, custom mmap stores, vector quantization, dimension truncation, ANN,
HyDE, PageRank, LSP/SCIP, and MCP are outside the required scope. An opt-in
cross-encoder rerank stage reorders the top 32 fused files; see the
[semantic contract](semantic-contract.md) for its bounds and fallback. All-ref
traversal, historical ranking/embeddings, cochange/hotness, agent transcript
adapters, and paired-agent trial orchestration remain outside this release.
GPU support cannot block CPU use. No latency, memory, hit-count, or retrieval
quality guarantee follows from the design.
Agent harness integration lives in
[plugins/trufflepig-agent](../plugins/trufflepig-agent/README.md): a shared
skill, a wrapper command that tags requests and writes per-call audit records,
and a summarizer that flags struggling sessions.

## Evidence and limits

Codebase-Memory reports approximately tenfold lower token use and 2.1-fold fewer
calls, with exploration quality scores of 0.83 versus 0.92. Its author-graded,
one-model exploration study motivates evaluation; it does not demonstrate equal
patch success. [Study and limitations](https://arxiv.org/html/2603.27277v1#S4.SS1)

The FTS5 feasibility experiment establishes basic identifier expansion and
transactional behavior only. Repository-scale performance and retrieval quality
require the [evaluation protocol](evaluation-contract.md).

Explicit multi-repository retrieval and owner routing follow the
[workspace contract](workspace-contract.md). Each member retains its own index.
