# dene plugin for Claude Code

Registers a `PreToolUse` hook for the Bash tool. Before a command
executes, the hook (the `dene hook claude` binary command, via
`hooks/dene-hook.sh`) decides whether the command mutates the
workspace. Mutating/build commands are rewritten to run inside a
dene CoW snapshot (`dene run --apply -- sh -c '...'` with
`DENE_QUIET=1`): on success the diff is applied, on failure the
workspace is untouched and the exit code is preserved. Read-only
commands, `git` commands, and anything the hook cannot classify
safe-pass through unchanged; the hook never blocks a call.

Requires the `dene` binary on your `PATH` (see the
[main README](../../README.md#agent-integration)). Without it the
hook is a no-op.

Install:

```
/plugin marketplace add desxz/dene
/plugin install dene@dene
```

Or skip the plugin and use `dene init --claude --hook`, which
registers the same hook directly in your settings.json.
