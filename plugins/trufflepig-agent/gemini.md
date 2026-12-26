# Gemini CLI and Antigravity integration

Install the shared search and plan board skills and wrapper:

```sh
plugins/trufflepig-agent/install.sh --gemini --check "$PWD"
gemini skills list
```

The installer links `trufflepig-code-search` and `trufflepig-plan-board` into
both `~/.gemini/skills` (or `$GEMINI_CLI_HOME/.gemini/skills` when
`GEMINI_CLI_HOME` is set, following Gemini CLI's user-home override) and
`~/.gemini/config/skills` (Antigravity's global customization directory).
Gemini also discovers `~/.agents/skills`, which may already expose skills from
a Codex install. The installer preserves unmanaged destinations and configures
the shared disk-backed runtime. Router setup and GPU build options are in the
[installation guide](README.md#install).

Gemini discovers user skills across projects. Run `gemini skills list` or
`/skills list` in an interactive session to verify discovery. After an install
while Gemini is already running, use `/skills reload` (or `/skills refresh`)
to rescan; opening a new session also loads the current skill files.
Automatic skill selection remains Gemini's decision.

Gemini shell calls set `GEMINI_CLI=1`. Ordinary shells may lack the hook's
`GEMINI_SESSION_ID`. Without another session, the audit groups these as `unattributed`.

Antigravity's `agy` launcher exports `ANTIGRAVITY_CONVERSATION_ID`. Keep this
nonzero, hyphenated UUID intact when passing the environment to child shells.
The wrapper and CLI recognize that ID, `ANTIGRAVITY_AGENT=1` or an `agy`
ancestor. Antigravity never borrows `GEMINI_SESSION_ID`. A launcher can set
`TRUFFLEPIG_SESSION` for an actor without obscuring the observed conversation.
`TRUFFLEPIG_AGENT_HARNESS` alone supplies a hint without proving origin.

If Gemini's shell does not include the user bin directory in `PATH`, invoke the
wrapper by its installed path (the default is `~/.local/bin/trufflepig-agent`):

```sh
"$HOME/.local/bin/trufflepig-agent" search 'sym:main'
python3 plugins/trufflepig-agent/scripts/check_agent.py --wrapper "$HOME/.local/bin/trufflepig-agent" "$PWD"
trufflepig-audit --harness gemini --since 1 --json
```

The installer does not change Gemini permissions. The workspace sandbox must
allow the wrapper and shared runtime directory; see
[runtime recovery](README.md#runtime-recovery-and-upgrades). Remove the two
installed skill links to uninstall these native discovery entries. A shared
`.agents/skills` link may continue to expose them.

Harness contracts: [Agent Skills](https://geminicli.com/docs/cli/using-agent-skills/),
[shell tool](https://geminicli.com/docs/tools/shell/).
