# Claude Code integration

## Installation and discovery

```sh
plugins/trufflepig-agent/install.sh --claude --check "$PWD"
```

Alternatively, install the Claude plugin from this repository's marketplace
(`.claude-plugin/marketplace.json`); it carries both skills and the hooks in
`hooks/hooks.json`, run from `${CLAUDE_PLUGIN_ROOT}`:

```sh
claude plugin marketplace add ~/Source/trufflepig
claude plugin install trufflepig-agent@trufflepig
plugins/trufflepig-agent/install.sh --commands --claude   # wrapper commands, permission
```

With the plugin enabled, `install.sh --claude` links neither the personal skills
nor the hooks and removes the settings hooks and skill links an earlier settings
install added, so nothing runs twice; it still adds the wrapper permission and
runtime access. Rerun it after enabling the plugin. `claude --plugin-dir plugins/trufflepig-agent` loads a checkout
for a single session. `claude plugin validate --strict` checks both manifests.

`--claude` installs `trufflepig-code-search` and `trufflepig-plan-board` at
`$CLAUDE_CONFIG_DIR/skills/`, defaulting to
`~/.claude/skills/`. Claude follows each symlink to this
checkout. Personal skills apply across projects; a project-only manual install
uses `.claude/skills`, not `.agents/skills`. Keep the checkout available because
the skills and commands are linked to it.

Claude can select this skill automatically from its description. Invoke
`/trufflepig-code-search` to request it explicitly. The shared frontmatter does
not disable model invocation, hide the command, fork a subagent, inject shell
commands, or pre-approve tools. Codex's `agents/openai.yaml` is not Claude's
invocation policy. See [Claude skills](https://code.claude.com/docs/en/skills).

Use a new Claude session after installation so the session hook runs. Existing
sessions may discover the skill through file watching but lack session exports.
Safe mode, disabled hooks, setting-source restrictions, managed customization
policies, and `skillOverrides` can change availability; the installer does not
override those controls. Check `/skills` and `/hooks` in the target session.

## Session attribution

The installer merges one synchronous, unfiltered `SessionStart` command into
Claude's user `settings.json`, preserving unrelated hooks and settings. It runs
on startup, resume, clear, and compaction. The hook reads `session_id` from JSON
stdin and appends a shell-quoted `TRUFFLEPIG_CLAUDE_SESSION` export to
`CLAUDE_ENV_FILE`. Each session owns its environment file, so concurrent sessions
in one repository do not overwrite a shared per-directory marker. Repeated
starts append the current identity; later Bash calls use the latest export.

This uses the documented [hook environment interface](https://code.claude.com/docs/en/hooks#persist-environment-variables).
`${CLAUDE_SESSION_ID}` in skill text is a substitution, not a guaranteed Bash
environment variable. The wrapper detects the documented `CLAUDECODE=1` or
`CLAUDE_CODE_CHILD_SESSION=1` markers and reads the integration's exported session.
See [Claude environment variables](https://code.claude.com/docs/en/env-vars).
Identity can come from explicit CLI `--session` or `TRUFFLEPIG_SESSION`, the
native harness session, or `AGENT_SESSION_ID`. If none is present, the wrapper
preserves the missing identity; it does not synthesize a harness/directory/day
token. Missing environment files or hook I/O errors do not block startup.

## Search guidance and steering

Claude Code on this platform has no Grep or Glob tools: it runs `grep` and `find`
through Bash (shadowed by bundled ugrep/bfs). Guidance therefore targets shell
searches, not tool names.

When a session starts inside an indexed checkout (a registered workspace member
or a Git root with a default index cache), the `SessionStart` hook also returns a
short `additionalContext` note with a definition and a text lookup, optional
path and local workspace scope, and guidance on native readers.
It asks the main agent to include a lookup for the worker's actual target.
Paging, filters, worktree fallback, and recovery stay in the
[search skill](skills/trufflepig-code-search/SKILL.md).
`SessionStart` context does not reach subagents, so the same script, registered
for `SubagentStart`, returns that guidance (without the briefing reminder) as the
subagent's `additionalContext`. Claude's `SubagentStart` payload carries the parent
`session_id` and a unique `agent_id`. Their SHA-256 with a NUL separator yields a
stable `claude-agent-<24 hex>` token, shared by tool hooks and that subagent's stop
hook. It does not replace the parent session export. Workers use the worker address
and role from the lead's brief; `agent_type` does not select a Board role.
Outside indexed checkouts, or with steering `off`, code-search guidance is omitted.
Subagent identity guidance is still returned whenever Claude supplies both IDs. If either
ID is missing, the hook marks attribution unavailable and tells the child to obtain a unique
`--session` value from its parent before making board calls; it must not reuse the parent's
identity for `board hello` or other identity-sensitive writes.

The installer merges search steering on `PreToolUse`/`PostToolUse` Bash and
`PreToolUse` Agent hooks, then adds `claude-hooks.py` for Bash identity rewriting,
all-tool post-use notices, and session/subagent cleanup. Identity rewriting and Bash
search steering are parallel `PreToolUse` hooks; each receives the original command,
so steering classifies the pre-rewrite input.
Tool hooks fire inside subagents too; their payloads carry `agent_id` and
`agent_type`, which audit records retain. Deny reasons and `additionalContext`
reach the model; plain `PreToolUse` stdout does not, so nudges wait for `PostToolUse`.
Claude Code documents `SubagentStart` and `PreToolUse` `additionalContext` as
model context too; the `Agent` brief check and subagent guidance rely on that.
In the default `nudge` mode, `PreToolUse` records reads and searches.
Reads run silently. A search marked `nudge` is eligible for advice, and
`suppressed` means the hook already claimed that lookup for the actor.
`PostToolUse` claims each new suggestion atomically before delivery.
The bounded cache holds only digests and timestamps. A claim expires
after a day or earlier on eviction. Missing sessions skip suppression.
A piped or chained `trufflepig-agent` call (apart from a leading `cd DIR &&`)
gets a footer tip. For an `Agent` brief directing a code grep, `PreToolUse`
suggests a lookup to the lead using the target and directory when clear.
Quoted, negated and log searches are ignored. To include a lookup in the
worker's prompt, put a line like `Trufflepig lookup: fn tick in src/` or
`Trufflepig lookup: def refresh in tools/job.py` in the brief. For one
unambiguous request, the hook appends the suggested command via `updatedInput`
and shows it to the lead. It leaves permission evaluation to Claude.
Other briefs stay unchanged. In `strict` mode
`PreToolUse` returns `permissionDecision: "deny"` with the equivalent command for
definition, body, outline, and reference searches. See
[Other harness hooks](README.md#other-harness-hooks) for classes, fallbacks, and
`install.sh --steer MODE`.

Inside a subagent, the PreToolUse hook inserts `--session claude-agent-...` right
after the executable of direct `trufflepig-agent` and `trufflepig` Bash calls, so
the command still starts with `trufflepig-agent` and `Bash(trufflepig-agent *)`
still matches it. Explicit `TRUFFLEPIG_SESSION=` and `--session` overrides remain
intact; all other tool input fields are preserved. The hook returns `updatedInput`
without `permissionDecision`, which the [SDK hook contract](https://code.claude.com/docs/en/agent-sdk/hooks#modified-input-not-applied)
defines as normal permission evaluation; no permission decision is bypassed.
`TRUFFLEPIG_CLAUDE_IDENTITY_REWRITE=0` disables the rewrite. The `SubagentStart`
note tells each subagent to pass the same `--session` on `board` commands
itself; searches need no session.

After a tool call, the hook may schedule a detached `board pending` read for a
marked actor, at most once per minute. A later eligible wrapper or hook call
delivers the queued IDs, model and age. Free text stays out of context.
Only a successful flush advances the local delivery cursor for those notices.
The wrapper and hook share `claude-notices` under the configured runtime directory
or, without one, `$XDG_STATE_HOME/trufflepig` (default `~/.local/state/trufflepig`).
An unavailable Board leaves the tool's response intact.

The [notice cache](bin/trufflepig_board_notices.py) holds up to 128 registered
actors in 1 MiB. Each keeps its own cursor and up to 128 delivered question IDs
for the current set of claims and worker bindings. An unseen older question can
still surface. A changed assignment can make a question relevant again.
Passive delivery leaves the Board inbox cursor untouched.

Successful `board hello`, `claim`, `new` and `post` calls mark the actor and owning
Claude process (`pid:starttime`). `SessionEnd` and `SubagentStop` send a bounded
`board bye` only for their own marked identity. Another attached process cannot
end the live owner's claims. A successful bye retires the marker. Failed and
timed-out calls leave it intact. Neither lifecycle hook returns model context.

## Execution and sandbox

Claude invokes `trufflepig-agent` through Bash. The wrapper uses the same
[shared runtime and router](README.md#install) as Codex. The installer adds
`Bash(trufflepig-agent *)` to `permissions.allow` so wrapper calls never prompt, and
appends only the runtime directory to `sandbox.filesystem.allowWrite`. It neither
enables nor disables sandboxing, changes permission modes, excludes commands from
isolation, nor grants blanket Unix socket access.

Claude documents [specific sandbox write paths](https://code.claude.com/docs/en/sandboxing#configuration)
for tools that need state outside the project. When socket access is unavailable,
the wrapper can reach the router through the configured disk-backed spool. The
router must run with that same spool setting. Use `--systemd` during initial
router setup or an intentional upgrade; adding Claude to an existing configured
runtime does not require restarting the service.

## Verification and removal

```sh
python3 -m unittest discover -s plugins/trufflepig-agent/tests -p 'test_*.py'
trufflepig-audit --harness claude --since 1 --json
trufflepig-audit --harness claude --since 72 --adoption
```

In a fresh session, ask Claude to locate an implementation, then inspect the
trace for skill selection and `trufflepig-agent search` followed by `show` or
`ctx`. `/trufflepig-code-search` tests explicit activation. Discovery and hook
initialization can be checked without a model turn using Claude's SDK control
interface; neither proves that a model will choose the skill on every prompt.
Compare the audit session with Claude's actual session ID, including separate
sessions in the same working directory and a resumed session.

`install.sh --claude --uninstall` (with the same `--bin` as the install) removes
the personal skill symlinks into this checkout, exactly the settings hook entries
the installer added, and the `Bash(trufflepig-agent *)` permission; unrelated
hooks and settings stay. Settings writes follow a symlinked `settings.json` to
its target. `install.sh --claude --steer off` disables steering without editing
settings. Remove the runtime allowWrite entry if no other Claude integration needs
it. Shared wrapper commands, runtime configuration, and the service may still be
used by other harnesses.
