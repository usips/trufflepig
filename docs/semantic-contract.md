# Optional semantic retrieval

## Opt-in, runtime, and admission

Semantic retrieval is opt-in. Build with `semantic` for CPU inference or
`semantic-cuda` for CUDA inference. A workspace may set `[semantic] enabled =
true`; `--sem` enables the lane for a request and `--no-sem` overrides that
setting. Without opt-in, search remains lexical and structural and does not download,
load, or invoke a model.

A single per-user inference worker owns the model and ONNX Runtime session. It
selects CPU or CUDA from `$HOME/.config/trufflepig/inference.toml` (with model
and runtime paths also accepted from their environment variables). CUDA
configuration selects a GPU by UUID and resolves its current ordinal at worker
startup. The CUDA target is an NVIDIA RTX 4090 with 24 GiB of VRAM. `arena_bytes`
applies to each CUDA model session. Its arena grows to requested allocation
sizes rather than reserving geometric slack. The separate 16 GiB measurement
target and per-session arena setting do not cap total worker or machine memory.

The runtime configuration uses absolute paths. `TRUFFLEPIG_INFERENCE_CONFIG`
can select an isolated configuration for evaluation:

```toml
provider = "cuda"
gpu_uuid = "GPU-xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx"
model_dir = "/absolute/path/to/verified/model"
runtime_library = "/absolute/path/to/libonnxruntime.so"
cuda_preload_library = "/absolute/path/to/libcudnn.so"
arena_bytes = 10737418240
idle_unload_seconds = 300
rerank_model_dir = "/absolute/path/to/verified/reranker"
rerank_gpu_uuid = "GPU-yyyyyyyy-yyyy-yyyy-yyyy-yyyyyyyyyyyy"
```

`runtime_library` should name the library's major-version link (`/usr/lib/libonnxruntime.so.1`): a full
version stops existing at the next package upgrade. The optional preload remains loaded until the model is
released. A CUDA provider failure remains visible; provider registration never silently falls back to CPU.

`semantic-check` verifies pinned assets, publisher parity, and normalized
768-value outputs for the provider it actually runs. A CUDA result is admitted
as executable provider evidence only when the gate also records an actual CUDA
execution trace. The checked-in
[CUDA evidence](../evaluation/semantic_gate/cuda_result.json) records the
initial short-input CPU/CUDA parity, a final 4090 validation at 4,096 input
tokens, 8,192 padded tokens, 8 inputs, and a 10 GiB ORT arena, plus a trace with
1,185 CUDA kernel launches. Its bounded 256-region sample reaches 55.837647x
the measured CPU throughput and samples 7.59 GiB of process GPU memory. These
figures cover 39--512-byte regions and provide no performance estimate for a
full 4,096-byte corpus. The existing [CPU result](../evaluation/semantic_gate/cpu_result.json)
covers two publisher inputs and establishes executable CPU parity only.

The development retrieval replay reports CUDA mean file Recall@10 `0.333333`
against `0.458333` for `newfilefirstlexical`. The concurrent latency probe
reports p95 `6.08325262699509` seconds against a 5-second limit; serial p95 is
`1.4897110809979495` seconds but includes 6 nonready responses. The default
enable check therefore fails, and semantic retrieval remains opt-in.

The [asset manifest](../evaluation/semantic_gate/model.json) pins the model and
tokenizer revisions; the reranker's assets are pinned separately in
[`evaluation/semantic_gate/reranker.json`](../evaluation/semantic_gate/reranker.json).
Use masked mean pooling, L2 normalization, and all 768
`f32` dimensions. Do not silently substitute another model or tokenizer.
[Publisher configuration and inference example](https://huggingface.co/jinaai/jina-embeddings-v2-base-code)

## Optional reranking

Reranking is opt-in per request via `--rerank` / `--no-rerank`, or a
workspace's persistent `[semantic] rerank = true`; see [CLI usage](cli.md).
The pinned cross-encoder is `rozgo/bge-reranker-v2-m3`, an ONNX export of the
Apache-2.0 BAAI weights; its manifest is
[`evaluation/semantic_gate/reranker.json`](../evaluation/semantic_gate/reranker.json).
Licensing review for these weights is tracked separately and is not part of
this contract.

The shared per-user worker owns the reranker alongside the embedding model.
`rerank_model_dir` selects its verified asset directory; an optional
`rerank_gpu_uuid` names a second GPU for CUDA, and the worker's
`CUDA_VISIBLE_DEVICES` mask lists both the embedding and rerank GPU UUIDs.
Without `rerank_gpu_uuid`, the reranker shares `gpu_uuid`. The reranker's
CUDA session allows TF32 math because its scores are never cached; the
embedding session disables TF32 to keep cached vectors parity-gated.

Each rerank request scores at most 32 documents against one query, with a
4,096-byte bound per document and per query, truncating tokenized pairs at
1,024 tokens, in batches of 8 documents sorted by byte length (each batch
pads to its longest pair), under a 1,500 ms query deadline. Scores return in
the caller's document order. The stage
reorders only the top 32 files from the fused lexical/semantic ranking.
It uses the representative hit's evidence tiers from
[file ranking](ranking-contract.md): phrase hits and, for identifier queries,
named and declaring files share the first tier; identifier-use hits follow,
then other hits. Within each tier, scored hits sort by descending rerank score,
with ties breaking by fused rank; hits the reranker could not score keep their
fused order below their tier's scored hits. A document is the hit's span (a
file hit's first 4,096 bytes) read from the indexed content of the hit's
revision. The stage follows the
[current-source check](index-contract.md#coherent-publication), so a hit replaced from
current bytes has no indexed document and stays unscored; no hit is scored on
stale indexed text. A linked worktree answered from its parent's index
([workspace contract](workspace-contract.md#retrieval-and-output)) reranks
after swapping in its changed files' current candidates, under the
workspace deadline rule below; the replacements stay unscored.

A workspace query reranks once. Member ranks [interleave](workspace-contract.md) after current-source checks,
then one model scores the top 32 merged hits. Entries keep their member and member rank. Each answering member
reports the shared status and its own scored count. The first also reports the shared reason, up to 200
characters. Reading documents and scoring share the [rerank deadline](#query-deadlines).

A timeout, missing model or provider failure keeps fused order. Coverage includes `rerank_status` (`ready`,
`unavailable` or `skipped`), `rerank_reason` when unavailable and `rerank_window` counting scored hits on success.
`--no-daemon` never reranks. Diagnostics record the `rerank` lane and `elapsed_us` in the root's event or in
a workspace event naming no member.

## Preparation and cache

Interactive semantic searches opt in through a per-root cache marker. Daemon maintenance
or publication schedules preparation outside the query path. Each sweep submits missing
content keys for one published generation to the worker. Keys cover model and tokenizer
revisions, pooling, normalization, dimensions, input version and source bytes. Renames can
reuse vectors in the [store](vector-stores.md) while source occurrences change.

Preparation resumes after root-daemon restarts and retries transient worker failures. A request made before the
first publication is stored and answers `waiting_for_index`; the first published generation starts it, and `--wait`
waits for both. A preparation error never ends the root daemon. An explicit `semantic prepare` reconciles terminal `completed` and `capacity` runs against the current cache and retries failed
content. Ordinary scheduling does not reopen terminal runs or repeatedly retry failed content. Run state is
bound to the index epoch. A recreated index restarts generations, so the first request, sweep, or status read
against it discards prior runs and clamps the persisted request to the new generation; the root stays opted in
and content-keyed vectors are reused. Runs are bound to the store's identity too, so a store that replaced a
damaged one is refilled by the next sweep (`crates/tp-index/src/semantic_preparation/preparation_cache.rs`).

Source-region retrieval is cache-only. Search never embeds candidate regions on the query path. Query
preparation may obtain one query vector from the worker; the query vector is computed before opening the index
read snapshot. Stored vectors join occurrences from that one snapshot, so a completion for stale source cannot
attach to a replacement occurrence.

Every actual inference call accepts at most 8 inputs and 8,192 padded tokens;
each input is bounded at 4,096 model tokens. Excessive inputs fail explicitly.
Worker admission limits queued bytes and request size. Shared pressure is retryable (`semantic_busy`).

## Query deadlines

Each optional stage takes at most half the remaining query time. Embedding is capped at 500 ms, the vector
scan at 2 s and reranking at 1,500 ms including document reads. Preparation and the worker handshake count.
The first query can start one background executable hash and waits up to 100 ms of its stage for the digest.
Later queries reuse that hash. A pending digest reports `semantic_loading`. File reads may outlast a deadline.

Connection, submission and dispatch take at most 100 ms of the stage budget. Cold models start loading and
reply immediately. Full queues reject requests. A stalled queue or late worker reports `semantic_timeout`.
Search does not retry. Missing contributions leave lexical and structural hits with explicit coverage.
A late scan contributes no prefix of hits. A late rerank keeps the fused order. Background indexing can wait
for a load.

[Diagnostics](diagnostics-contract.md) record `embedding_wait` and `rerank_wait` on the retrieval trace,
including failures. `queue_us` measures from connection attempt to rejection, timeout or dispatch marker.
Only dispatched requests have `worker_us`, from that marker to reply or failure. Both include IPC.
`query_preparation_us` includes embedding waits. The semantic lane measures the vector scan alone.
A workspace records preparation on the first member and reranking once on the workspace.

No dimension truncation, quantization, ANN or machine-wide hard memory cap is part of this contract.

`--no-daemon` never contacts or starts the worker. [Foreground preparation](cli.md) acquires the same root
preparation lease and runs locally. Foreground CUDA requires `CUDA_VISIBLE_DEVICES` to equal the comma-joined
`gpu_uuid` and `rerank_gpu_uuid` list. The shared worker sets this mask itself.

## Worker lifecycle and diagnostics

The worker begins loading each configured model (`model_dir`, `rerank_model_dir`) when it starts, on that
model's executor thread, so the first query need not trigger a cold start and status answers meanwhile. Every
request carries a handshake of protocol version, build id
(`crates/tp-runtime/src/build_identity.rs:BuildIdentity`), configuration, and model fingerprint; the worker
answers any other handshake with `handshake_mismatch`.

`semantic worker status` reports whether the per-user worker is running, its selected provider and GPU
identity, whether the model is loaded, and pending work. `semantic worker stop` asks it to release its model
and exit. Models stay resident for the worker's lifetime unless `inference.toml` sets a positive
`idle_unload_seconds`; each model then unloads after that idle period and reloads on its next request (during
which queries report `semantic_loading` or `rerank_loading`). Once both lanes are unloaded and idle for
twice `idle_unload_seconds` with zero pending work, the worker exits to release host allocator and CUDA
memory; the next request restarts it. Each model's executor hashes its pinned assets once per worker process;
a reload hashes a file again only when its device, inode, size, or modification time changed. Status and
diagnostics report residency without attributing whole-process RSS solely to model tensors.

Reloading takes seconds, longer than any query waits, so the workspace coordinator warms the models on every
`search`, `show`, `refs`, or `map` call in a workspace that enables semantics or reranking, unless the call
has `--no-sem` or `--no-daemon`. It sends at most one request per 30 seconds from a detached thread; the call
neither waits for it nor reports its failure. A warm request restarts both idle timers and loads unloaded
models, or starts the worker, at most once per 10 minutes and process. It never retries a failed load; only a
request that needs the model does. Preparation, Board calls, and notice polls do not warm, so an idle machine
unloads (`src/workspace/model_warmup.rs`).

After a model-load failure, the worker retries lazily after 500 ms, doubles the cooldown after each failure,
and caps it at 30 seconds. The latest load error remains visible through the cooldown and retry.
A successful load clears it. Until then, the worker answers waiting and new requests with that error
instead of queuing them. A worker that loses an executor thread exits after 30 seconds, and the next request
starts another. An ONNX Runtime library that cannot be loaded is refused with the dynamic loader's message before `ort`
opens it. `semantic status` includes the worker's state and errors, and coverage lines print each unavailable
lane's reason.

Doctor probes check that stored vectors have the right length and are finite and
normalized, without starting inference.
