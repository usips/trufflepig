# Navigation evaluation

The [navigation replay](../evaluation/navigation_replay.py) complements the
[retrieval replay](evaluation-contract.md) with 600-token compact, file-first
responses, at most three result pages including the first search, and eight
total tool calls. Search entries carry a percent-encoded `file` URI, inclusive
line span, and immutable handle; source text is retrieved with `show`.
Its label is **oracle-assisted navigation replay**: relevance labels choose
which returned handles to read. It measures tool navigation mechanisms, not
agent judgment, task success, billed usage, or token savings.

```sh
python3 evaluation/navigation_replay.py --trufflepig target/debug/trufflepig
python3 evaluation/navigation_replay.py --trufflepig target/debug/trufflepig \
  --manifest evaluation/manifests/navigation.json
python3 -m unittest discover -s evaluation -p 'test_*.py'
```

The default uses the existing frozen retrieval corpus. The
[navigation fixtures](../evaluation/manifests/navigation.json) add complementary
source requirements, result pagination, source continuations, and required call
context. Regression tests inject revision changes, changed emitted bytes,
incomplete delivery, gaps in source coverage, and exhausted page/call limits.
These synthetic cases are authored labels, not independently graded evidence.

## Matched first lookups

Run the same frozen tasks with three first-query choices and ranked opens.

```sh
python3 evaluation/navigation_replay.py --trufflepig target/debug/trufflepig \
  --paired-lookups > target/lookup-trials.json
jq '{by_project_query, comparisons, excluded}' target/lookup-trials.json
```

The [ranked-lookups-v1 workflow](../evaluation/lookup_trials.py) admits every
bare `sym:NAME` query with an ASCII identifier and no required context.
It lists exclusions before measuring results. The default corpus contains
ten such tasks across Rust, TypeScript, JavaScript, Luau and DreamMaker,
including ambiguous names. Each task runs `sym:NAME`, `re:NAME` and `NAME`
on the same indexed snapshot. First position rotates in manifest order.
An optional `--manifest` uses the same frozen-file and label contract.
The project key defaults to the corpus root basename unless the manifest
supplies `project`. Each invocation measures one project.

Each arm opens handles in rank order and follows source continuations before
the next handle. It uses the same page, call and response limits as the
oracle workflow. Labels determine scoring and when to stop. They never
select a handle. A missing or duplicate arm invalidates the comparison.

- **First-file accuracy** is the fraction of all tasks whose first search hit
  has a labeled path. Empty and failed lookups stay in the denominator.
  `first_open_correct` counts tasks whose first verified open has that path.
  Either path can be correct while the returned lines miss the label.
- **First verified line** requires all labeled bytes on one source line,
  with the verification rules below. Its time sums CLI wall durations through
  that response, including process startup and earlier failures. The timer
  excludes indexing, scoring, JSON decoding and optional token counting.
  `wrong_file_opens` counts verified handles outside labeled paths through
  that line or exhaustion, counting a continuation only once per handle.
  `extra_calls_spent` counts calls beyond one search and one open in that
  same interval. A miss retains spent usage and null time and calls to line.
- **Latency** reports sample sizes, medians and nearest-rank p95 by project
  and query type. Search latency includes fully delivered errors. Incomplete
  searches retain their spent time separately in events. First-line latency
  uses observed lines only. Missing lines, incomplete evidence, incomplete
  delivery and unavailable token costs have separate counts.
- **Paired timing** uses the median of per-task symbol minus baseline seconds
  for tasks with a verified line in both arms. Negative favors symbol lookup.
  Read it alongside the counts for both, either arm alone and neither,
  wrong opens, first-file accuracy and the coverage records on each event.

This small fixture replay measures query choice under a fixed reading policy.
It cannot establish whether workers follow a handoff or supply evidence of
answer correctness, warning delivery or Board notice loss and duplication.
Those checks remain necessary before adopting a faster workflow.

## Versioned records and workflow

[records.py](../evaluation/records.py) defines runner-neutral, JSON-serializable
version-one task, event, outcome, and usage records. Tasks carry a query,
original-byte relevance spans, snapshot hashes, and an optional `requires_ctx`.
Events preserve emitted identities, original result ranks, operation, typed
status, delivery completeness, coverage, truncation, and measured usage.
Outcomes separate metadata discovery from fully covered source evidence and
required context. A miss or exhausted limit remains an incomplete outcome.

The [navigation-v1 workflow](../evaluation/workflows/navigation-v1.json) defines
the selection, stopping, and accounting contract independently of an agent
runner. Paired development-task trials use the sample and arms in the
[evaluation contract](evaluation-contract.md); this replay remains a
runner-neutral navigation measurement. A runner may populate input-token usage
only from actual observations; the CLI replay leaves it unknown.

## Evidence and costs

A hit overlapping a labeled span counts as metadata discovery. Source evidence
requires the entire labeled byte span to be covered by emitted source lines
from successful, completely delivered responses. Each source response must
be verified; the first read pins the revision for continuations, since compact
search metadata omits revisions. Its emitted text must match the
frozen source at its original byte coordinates. Multiple reads may jointly
cover a label; repeated or overlapping lines do not fill gaps. Search metadata
and `ctx` relationships do not count as source evidence.

A task requiring context additionally needs a successful, untruncated `ctx`
response with observed relationships for a selected handle. Context is a
mechanical navigation requirement, not a grade of relationship relevance.
Continuations pass their returned target unchanged to `show`; stale revisions
and unavailable reads remain visible failures. Workspace result sets retain
each member owner and publication generation, so `more` preserves the original
cross-repository file order after the first page.

The harness measures complete captured stdout bytes, separate stderr bytes,
wall time, and tool calls. Pipe capture is delivery to this local runner; it
does not assert delivery to another agent. A timeout preserves partial bytes
and marks delivery incomplete. Setup indexing is outside task usage.

For exact output counts, install the [evaluation dependencies](../evaluation/requirements.txt)
in a virtual environment with `python3 -m pip install -r evaluation/requirements.txt`.
Python `tiktoken` counts the emitted UTF-8 with `o200k_base`, including framing.
Without it, token counts are null and costs are censored. Byte counts are never
converted into estimated tokens.
Tokens to first evidence and complete evidence are cumulative observed output
costs. Misses retain spent cost and null completion cost. Incomplete delivery,
unknown tokens, and incomplete navigation retain explicit censoring.
