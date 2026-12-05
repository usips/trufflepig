# Read completed tasks

Use the wrapper for recent completions. The first command reads across the Board.
The second reads one plan. Bare `board done` reads the current repository and
unlinked plans when the repository resolves, and the full Board otherwise.

```sh
trufflepig-agent --json board done --all -n 20
trufflepig-agent --json board done P7 -n 20
```

Use `--project NAME|ID` or `--project unscoped` in place of `--all`. An explicit
plan must belong to the selected project. Follow the reply’s `next` command for
older tasks. Its `--after SEQ:P7.N` carries the wire cursor’s sequence and task ID.
See the [CLI collection contract](https://github.com/usips/trufflepig/blob/master/docs/board-cli-contract.md#collection-bounds).

## Calendar dates on Board API 15

Calendar clients filter by the recorded `done_at` of tasks currently in Done.
Reopening removes the task. Completing it again gives it a new completion time.
Pass the date range in the typed `done_tasks` operation. The CLI reads above
span all completion dates. This example is the `op` field of a request for
December 2026 in UTC. The enclosing request carries `api: 15`. The web shell
advertises the typed version, and `trufflepig --board-api-version` prints the
installed CLI’s version.

```json
{
  "op": "done_tasks",
  "scope": "all",
  "plan": "P7",
  "period": {"start": 1796083200, "end": 1798761600},
  "before": null,
  "limit": 200
}
```

For a local calendar day or month, convert its opening midnight and the next
day’s or month’s opening midnight independently to Unix seconds. The range
includes `start` and excludes `end`. It must be positive and at most 32 days.
Set `period` to `"undated"` for tasks missing their timestamp. Omit it or use
`null` to include all dates.

Omit `plan` to read across the selected scope. A supplied plan must exist.
A plan outside the wire scope produces an empty page. The host resolves named
projects to repository keys. The [read scope contract](https://github.com/usips/trufflepig/blob/master/docs/board-projects.md#read-scopes)
defines `"all"`, `"unscoped"`, `{"repo":"K"}` and `{"keys":["K"]}`.

Request 1–200 tasks per page. Start with `before: null` and pass each reply’s
whole `next_before` object as `before` until it is null. Keep the same scope,
plan and period across pages. Counts and cursors apply to the filtered set.
