# dene

[![CI](https://github.com/desxz/dene/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/desxz/dene/actions/workflows/ci.yml)
[![Release](https://github.com/desxz/dene/actions/workflows/release.yml/badge.svg)](https://github.com/desxz/dene/releases)
[![Latest release](https://img.shields.io/github/v/release/desxz/dene)](https://github.com/desxz/dene/releases)
[![Coverage](https://img.shields.io/badge/coverage-100%25-brightgreen)](https://github.com/desxz/dene/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**English** | [简体中文](README.zh-CN.md)

<p align="center">
  <img src="assets/dene-banner.jpg" alt="dene — try it safely" width="860">
</p>


**Try it safely.** Run any command, test suite, or local CI step inside
a millisecond Copy-on-Write (CoW) snapshot of your workspace. Review
the diff and apply it — or throw it away. If the command fails, your
real tree is untouched. Hammer the same pristine snapshot in parallel
to catch flaky tests before they reach CI.

```console
$ dene run -- cargo test
✔ Command succeeded (1.42s). Changes in isolated snapshot:
  M  src/auth/token.rs (+18, -4)
  A  tests/auth_edge_case.rs (+45)
Apply changes to workspace? [y/N/d]: y
✔ Applied to workspace.

$ dene hammer -n 30 -j 8 -- pytest tests/auth
⚠ FLAKY DETECTED: 28 passed, 2 failed (6.7% failure rate).

$ dene ci .github/workflows/ci.yml
▶ Job "build"
▶ Step 3 "Run integration tests"
Step 3 "Run integration tests" failed. [r]ollback & retry | [s]hell in snapshot | [a]bort: r
↻ Rolled back to checkpoint; retrying step 3 (attempt 2).

$ # ...and when your coding agent mangles the workspace itself:
$ dene checkpoint status base
  M  src.txt (+1, -1)
  A  junk.log (+1)
  D  app.conf (-1)
$ dene undo base --yes
  M  src.txt (+0, -0)
  A  app.conf (+0)
  D  junk.log (binary)
✔ dene: workspace restored from checkpoint base
```

- **Millisecond snapshots** on CoW filesystems (APFS `clonefile`,
  Linux reflink/`FICLONE`, rootless OverlayFS), plain-copy fallback
  everywhere else.
- **One binary** (Linux can use an optional `fuse-overlayfs` helper),
  no daemon, no Docker — your host tools run directly.
- **Agent-friendly**: one stable JSON contract across all commands
  (see [JSON output](#json-output)), plus one-command agent setup
  (see [Agent integration](#agent-integration)).
- **Cache-aware**: `target/`, `node_modules/`, `.venv/` and friends are
  shared by symlink instead of cloned, so snapshots stay fast even
  with multi-GB build directories.

## Contents

- [Why dene?](#why-dene)
- [Install](#install)
- [Quick start](#quick-start)
- [Agent integration](#agent-integration)
- [Commands](#commands)
  - [`dene run`](#dene-run)
  - [`dene hammer`](#dene-hammer)
  - [`dene ci`](#dene-ci)
  - [`dene init` / `dene hook`](#dene-init--dene-hook)
  - [`dene checkpoint`](#dene-checkpoint)
  - [Exit codes](#exit-codes)
- [JSON output](#json-output)
- [Configuration](#configuration)
- [How it works](#how-it-works)
- [Platform support](#platform-support)
- [Limitations](#limitations)
- [FAQ](#faq)
- [Development](#development)
- [Contributing](#contributing)
- [License](#license)

## Why dene?

Two recurring pains in local development and AI-assisted coding:

1. **Irreversible mutations.** A migration, a code generator, or a
   coding agent rewrites your tree in place. When it goes wrong,
   `git clean` and rebuilds cost minutes — and untracked work-in-progress
   is collateral damage.
2. **Invisible flaky tests.** Tests pass once, then fail randomly in
   CI because of leftovers from previous runs. `--count=N` loops don't
   help when every iteration shares (and pollutes) the same directory.

|  | dene | `git stash`/`clean` | `cp -a` + manual diff | Docker |
|---|---|---|---|---|
| Isolation | Full tree, incl. untracked files | Tracked (or `-u`) only | Full, manual | Full, image-based |
| Snapshot cost | Milliseconds (CoW) | Fast, but manual | Full copy, every time | Image build + startup |
| Rollback | Automatic on failure | Manual | Manual | Automatic |
| Parallel clean runs | Built in (`hammer`) | No | No | Possible, heavy |

## Install

Prebuilt binaries for macOS, Linux and Windows are on
[GitHub Releases](https://github.com/desxz/dene/releases):

```sh
# macOS (Apple Silicon shown; pick your target from the release page)
tar -xzf dene-v0.1.0-aarch64-apple-darwin.tar.gz
sudo cp dene-v0.1.0-aarch64-apple-darwin/dene /usr/local/bin/

# verify the download (Linux: sha256sum -c ...)
shasum -a 256 -c dene-v0.1.0-aarch64-apple-darwin.tar.gz.sha256
# Windows: extract dene-v0.1.0-x86_64-pc-windows-msvc.tar.gz and put
# the folder containing dene.exe on your PATH
```

Or build from source:

```sh
cargo install --git https://github.com/desxz/dene --tag v0.1.0
# or, from a checkout:
cargo build --release   # binary at target/release/dene
```

Linux binaries are built on Ubuntu 22.04 and need a glibc of that era
or newer.

Package managers:

```sh
brew trust desxz/tap          # current Homebrew asks first
brew install desxz/tap/dene   # macOS/Linux
scoop bucket add dene https://github.com/desxz/scoop-bucket  # Windows (PowerShell)
scoop install dene
```

Using an AI coding agent? Run `dene init --claude` (or `--opencode`)
after installing — see [Agent integration](#agent-integration).

## Quick start

```sh
# 1. The interactive default: review, then y/n/d(diff)
dene run -- cargo test

# 2. Non-interactive: apply on success, discard on failure
dene run --apply -- npm test

# 3. Dry-run / exploration: never touch the real tree
dene run --discard -- some-generator --force

# 4. Flakiness hunt: 30 parallel runs from one pristine snapshot
dene hammer -n 30 -j 8 -- pytest tests/auth

# 5. Run a GitHub Actions workflow locally, with per-step checkpoints
dene ci .github/workflows/ci.yml

# 6. When your agent mangles the tree itself: inspect, then undo
dene checkpoint status
dene undo --yes
```

The `--` separator is recommended but optional (`dene run cargo test`
works too), and a single quoted shell snippet is executed via `sh -c`:
`dene run --apply -- "make && make test"`.

Your agent mangling the tree itself? Same idea, one command to undo:

<p align="center">
  <img src="docs/demo/demo.gif" alt="dene demo: an agent breaks the tree, dene checkpoint status shows the damage, dene undo restores it" width="860">
</p>

## Agent integration

Install dene into your coding agent the way rtk does — one init
command per agent, idempotent and reversible. Every agent gets the
same marked instructions block and, with `--hook`, a transparent
command hook. All hook decisions live in the binary
(`dene hook <agent>`); each agent module only adapts that host's
config files:

| Agent | Install | Instructions | With `--hook` |
|---|---|---|---|
| Claude Code | `dene init --claude [--global] [--hook]` | `CLAUDE.md` (global: `~/.claude/CLAUDE.md`) | PreToolUse Bash hook + session/per-turn checkpoints in `.claude/settings.json` (global: `~/.claude/settings.json`, absolute binary path) |
| Codex | `dene init --codex [--global] [--hook]` | `AGENTS.md` (global: `$CODEX_HOME/AGENTS.md` or `~/.codex/AGENTS.md`) | PreToolUse hook + session/per-turn checkpoints in `.codex/hooks.json` (global: `$CODEX_HOME/hooks.json`) |
| Copilot | `dene init --copilot [--global] [--hook]` | `.github/copilot-instructions.md` (global: `$COPILOT_HOME/copilot-instructions.md` or `~/.copilot/copilot-instructions.md`) | Managed hook file `.github/hooks/dene.json` (global: `$COPILOT_HOME/hooks/dene.json`) |
| Cursor | `dene init --cursor [--global] [--hook]` | `.cursor/rules/dene.mdc` (project only) | `preToolUse` hook in `.cursor/hooks.json` (global: `~/.cursor/hooks.json`, hook-only) |
| OpenCode | `dene init --opencode [--global] [--hook]` | `AGENTS.md` (global: `$XDG_CONFIG_HOME/opencode/AGENTS.md` or `~/.config/opencode/AGENTS.md`) | TypeScript plugin `.opencode/plugins/dene.ts` (global: config-dir `plugins/`) |

```sh
dene init --show              # what's installed where
dene init --claude --uninstall
```

Hook behavior (all five agents):

- *Mutating* shell commands — build/test runners, formatters,
  `rm`/`mv`/`cp`, in-place edits, file redirects — are rewritten to
  run inside a snapshot (`DENE_QUIET=1 dene run --apply -- sh -c '...'`):
  success applies the diff, failure rolls back with the exit code
  preserved, and dene adds no output of its own. Read-only commands
  (flag-aware: `find` without `-exec`/`-delete`, `curl` without
  `-o`/`-O`, `sed` without `-i`, …), `git` (dene never diffs `.git`
  — a wrapped commit would be lost), and unknown verbs pass
  through unchanged; mutating verbs, in-place edits, file
  redirects, write-flagged tools, and substitutions whose inner
  command writes are wrapped. Process substitution passes through
  because `/bin/sh` on Linux (dash) cannot execute it wrapped.
  Outside-workspace effects (absolute paths, network, system
  state) are never rolled back either way; the per-turn
  checkpoint — skipped when a turn changed nothing — remains the
  safety net for those. The
  hook itself never blocks a call: on any internal error it exits
  with no decision and the host's normal flow applies.
- Approval differs per host: Claude shows the rewritten command for
  approval (`ask`); OpenCode judges it with its own permission
  rules; Copilot substitutes the rewritten arguments and lets its
  normal permission flow judge them. Codex and Cursor have no
  working `ask` on this path, so their hooks answer `allow` with the
  rewritten command — installing `--hook` there is explicit opt-in
  to auto-approval of wrapped commands.
- Opt out per command with a `DENE_NO_HOOK=1` prefix, or for a whole
  session by exporting `DENE_NO_HOOK=1`.
- Before writing a settings file, init backs up the previous file
  to `<file>.bak` (never through a symlinked backup) and preserves
  all existing content. Reinstalling from a different dene path
  replaces the old hook registration instead of duplicating it or
  refusing to update; uninstall removes only dene's instructions
  block and hook entries, leaving everything else (including other
  hooks sharing the same file) untouched. Project-scoped installs
  register the bare `dene` command (portable in repos); `--global`
  installs use the absolute binary path.
- Codex requires hook trust: run `/hooks` in Codex once after
  installing (and again if the binary path changes) or the hook
  silently never runs.
- Claude headless (`-p`) cannot answer approval prompts, so an
  `ask` there denies the call. Set `DENE_HOOK_ALLOW=1` for
  unattended runs to auto-approve rewritten commands instead.
- If a hook install fails (too-old OpenCode, a modified managed
  file, a symlinked config path), init reports the error and
  writes nothing — no half-installed state. Project-scoped writes
  refuse symlinked paths; global dotfiles may be symlinks.

- Agent *file-edit tools* (`Edit`/`Write`/`apply_patch`) never pass
  through a shell, so `run` wrapping cannot protect them. Claude
  Code and Codex `--hook` installs therefore also checkpoint the
  whole workspace at session start and before every turn:
  `dene undo` rolls back the agent's most recent turn (or the
  whole session via `dene checkpoint restore session-<id>`).
  `dene checkpoint create` works manually for other
  agents (see [Commands](#dene-checkpoint)).

Any MCP client can use dene without hooks — Claude Code, Cursor,
VS Code Copilot, Codex and friends all speak MCP. Run
`dene mcp` and register the stdio server:

```json
// .mcp.json (Claude Code) / .cursor/mcp.json (Cursor) / .vscode/mcp.json (VS Code)
{
  "mcpServers": {
    "dene": { "command": "dene", "args": ["mcp"] }
  }
}
```

Tools: `run_in_snapshot` (`command`, optional `apply` /
`timeout_seconds`) runs a shell snippet inside a snapshot —
applied on success, discarded on failure, exit code preserved —
and `checkpoint` (create/list/status/restore/drop; restore
requires `confirm: true`). Requests run sequentially in the
server's workspace directory; the server prints protocol
messages only to stdout.

The OpenCode plugin is a thin TypeScript shim (both the 1.x
`tool.execute.before` and 2.x `execute.before` entrypoints); all
decisions stay in the binary (`dene hook opencode`). It resolves dene
via `PATH`, then `$DENE_BIN` (absolute path to a file named `dene`),
then standard install directories, appends dene's directory to the
spawned shell's `PATH` so the bare `dene` in rewritten commands
resolves to the judging binary, and needs OpenCode **≥ 1.18.29**
(init checks the readable version and installs nothing if too old).

Prefer a plugin install for Claude Code? This repo is also a
marketplace:

```
/plugin marketplace add desxz/dene
/plugin install dene@dene
```

The plugin's hook script delegates to the `dene` binary on your
`PATH` and is a no-op when dene isn't installed.

## Commands

### `dene run`

Run one command in an isolated snapshot. On success (exit 0) the
changed files are summarised and you choose: `y` apply, `n`/Enter
discard, `d` show the unified diff and ask again. On failure the
workspace is guaranteed untouched.

| Flag | Effect |
|---|---|
| `-y`, `--apply` | Apply automatically on success (still discarded on failure) |
| `--discard` | Never apply (dry-run) |
| `--no-cache-bypass` | Fully isolate cache dirs too (`target/` is cloned, not symlinked) |
| `--keep-sandbox` | Keep the sandbox after exit and print its path (debugging) |
| `--timeout <s>` | Stop the command after N seconds (SIGTERM to its process group, then SIGKILL) |
| `--json` | One JSON report on stdout; never prompts unless `--apply` is also given |
| `--no-network` | Block all network access for the command, loopback included (macOS `sandbox-exec` / Linux network namespace) |

### `dene hammer`

Run a test command N times, each time from a fresh clone of one
pristine base snapshot, with bounded parallelism.

| Flag | Effect |
|---|---|
| `-n`, `--runs <N>` | Total runs (default 20) |
| `-j`, `--jobs <N>` | Parallel workers (default: half the logical cores, min 1) |
| `--fail-fast` | Stop launching new runs after the first failure |
| `--no-cache-bypass` | Fully isolate cache dirs per worker |
| `--timeout <s>` | Kill each run after N seconds |
| `--no-network` | Block network access for every worker, loopback included |
| `--json` | JSON report (output included for failing runs only) |

Outcomes are reported as `Deterministic` (all passed),
`FLAKY DETECTED` (mixed results, with the first failure's output), or
`Deterministic failure` (all failed).

### `dene ci`

Execute the `run:` steps of a GitHub Actions workflow locally. A
checkpoint snapshot is taken before every step; a failed step offers
`[r]ollback & retry`, `[s]hell in snapshot`, or `[a]bort`. When all
steps succeed, the accumulated changes are applied to the workspace
(unless `--discard`).

| Flag | Effect |
|---|---|
| `--job <name>` | Run only this job (original id or expanded matrix name) |
| `--step` | Pause before every step: Enter = run, `s` = shell, `a` = abort |
| `--discard` | Never apply the accumulated changes at the end |
| `--no-cache-bypass` | Disable cache sharing |
| `--timeout <s>` | Kill each step attempt after N seconds |
| `--no-network` | Block network access for every step, loopback included (recovery shells stay open) |
| `--json` | JSON report; failures abort without prompting |

Supported workflow features: full YAML (serde_yaml_ng) including
**anchors/aliases**; `env:` at workflow/job/step level (merged
workflow → job → step, last wins); `defaults.run.{shell,working-directory}`;
step `working-directory:` and `shell:` (`bash`/`sh`/explicit path);
`strategy.matrix` with `exclude`/`include`, expanded into one job per
combination (named e.g. `build (os=ubuntu, node=20)`); and
`${{ matrix.* }}` / `${{ env.* }}` substitution in names, `run:`
scripts and env values, and step `if:` conditions over `matrix.*`,
`runner.os` and `env.*` (comparisons, `&&`/`||`/`!`,
`always()`/`success()`/`failure()`; unknown expressions run the
step). Remote `uses:` steps are skipped with a
warning — your local checkout is used as-is. Other `${{ }}`
expressions (e.g. `github.*`) are passed through literally.

### `dene init` / `dene hook`

`dene init` installs agent integrations (see
[Agent integration](#agent-integration)); `dene hook <agent>` is the
entry point those integrations call — you never run it by hand.
`dene hook claude|codex|copilot|cursor` speaks each host's PreToolUse
JSON protocol on stdin/stdout; `dene hook opencode <command>` answers
`{"command": "..."}` or `{}` on stdout for the OpenCode plugin.

### `dene checkpoint`

Named whole-workspace snapshots that outlive a single command —
the rollback primitive for changes that never pass through a shell
(an agent's own `Edit`/`Write` tool calls):

```sh
dene checkpoint create [LABEL]   # snapshot now (generated label if omitted)
dene checkpoint list             # this workspace's checkpoints
dene checkpoint restore LABEL    # roll the workspace back (asks; --yes skips)
dene checkpoint drop LABEL       # delete the snapshot
dene checkpoint status [LABEL]   # what changed since a checkpoint (default: latest)
dene undo [LABEL] [--yes]        # one word: restore the latest (or named) checkpoint
```

Checkpoints are content-addressed under
`$TMPDIR/dene_workspaces/checkpoints/` (mode 0700), scoped to the
workspace they were taken from: unique file contents live once in
a shared blob store (batches of small files are packed and
compressed into bounded pack files, larger files stay as reflinked
blobs), and each checkpoint is a small manifest referencing blobs
(full checkpoints chain against the previous one), so capturing
costs O(changed bytes) however large the tree is. Shared cache dirs (`target/`, `node_modules/`, …) and `.git`
are not captured or restored — caches are write-through by
design, as with `run`. Restore overwrites current workspace changes back to
the checkpoint state; it asks first unless `--yes` is given. With
`--hook`, Claude Code and Codex installs also take a checkpoint
automatically at session start (`session-<id>`), so a whole
agent session's edits can be rolled back with one restore. The
same hooks also checkpoint before every turn (`turn-<session>-…`,
newest 20 kept per session — only hook-created turn checkpoints
are pruned, manual and session checkpoints never are), so
`dene undo` rolls back a single turn; `dene checkpoint status`
shows exactly what changed since any checkpoint. `dene run`
also retains its pre-run state as an automatically pruned
`run-…` checkpoint whenever it applies changes, so a
successful-but-regretted command can be undone too.

### Exit codes

| Situation | Code |
|---|---|
| Wrapped command succeeds (changes applied or discarded) | 0 |
| Wrapped command/step fails | the command's own exit code |
| Executable not found | 127 |
| Stopped by `--timeout` | 143 (137 if SIGTERM is ignored) |
| Changes could not be written back | 1 |
| `hammer`: flaky or deterministic failure | 1 |
| Interrupted (Ctrl+C/SIGINT) | 130 |
| Usage errors (bad flags, `--runs 0`) | 2 |

## JSON output

`run`, `hammer` and `ci` emit exactly one JSON object on stdout in
`--json` mode — including runtime errors. The envelope is stable
across commands:

- `command` — `"run"` | `"hammer"` | `"ci"`
- `schema_version` — currently `1`
- `success` — bool
- `exit_code` — int, matching the process exit code

Example (`dene run --json`, pretty-printed with `jq`; on the wire it
is a single compact line):

```json
{
  "command": "run",
  "schema_version": 1,
  "success": true,
  "exit_code": 0,
  "applied": false,
  "apply_failures": [],
  "duration_ms": 8,
  "sandbox": null,
  "added": ["added.txt"],
  "modified": ["src.txt"],
  "deleted": [],
  "added_dirs": [],
  "deleted_dirs": []
}
```

Command-specific fields:

- **`run`** — `duration_ms`, `applied`, `apply_failures` (paths that
  could not be written), `sandbox` (path when `--keep-sandbox`),
  `error` (when the command could not be started), plus the diff
  lists above.
- **`hammer`** — `runs`, `completed`, `passed`, `failed`, `flaky`,
  `deterministic_failure`, `interrupted`, `avg_duration_ms`, and
  `results` with per-failure `{run, exit_code, duration_ms, stdout,
  stderr}` (passing runs' output is omitted to keep reports small).
- **`ci`** — `steps_run`, `steps_skipped`, the diff lists on success;
  on failure `failed_step {index, name}`, the captured `stdout`/
  `stderr` of the failing step, and `discarded_changes` (the diff
  that was rolled back).

Argument-parsing errors exit 2 with usage text on stderr, like any
clap binary; everything after argument parsing honours `--json`.

## Configuration

### `.deneignore`

Paths the sandbox should *share* with the real workspace instead of
cloning — writes go straight through, and they never appear in diffs.
One pattern per line: a bare name or `*` glob matches at any depth;
a pattern containing `/` is workspace-relative; a leading `/` anchors
at the root.

```
target
build
*.log
```

By default these cache locations are already shared: `target/`,
`node_modules/`, `.next/`, `.nuxt/`, `.venv/`, `venv/`,
`__pycache__/`, `.pytest_cache/` — plus Cargo's `target` via
`CARGO_TARGET_DIR` injection for Rust projects. Use
`--no-cache-bypass` to clone them too. Legacy `.snapignore` files are
still read.

### Environment variables

| Variable | Effect |
|---|---|
| `DENE_NO_OVERLAY=1` | Linux: skip the OverlayFS attempt (copy instead). `SNAP_NO_OVERLAY` is also honored. |
| `DENE_ALLOW_EXTERNAL_SYMLINKS=1` | Keep workspace symlinks that point outside the tree verbatim in sandboxes (see Limitations). |
| `DENE_QUIET=1` | Suppress dene's own summary lines (used by the agent hooks so only the command's output reaches the agent). |
| `DENE_NO_HOOK=1` | Hook opt-out: prefix a command with it to leave that command unwrapped, or export it to disable hooks for the whole agent session. |
| `DENE_HOOK_ALLOW=1` | Claude Code headless (`-p`): auto-approve rewritten commands instead of `ask` (which nothing can answer there and which denies the call). |
| `CARGO_TARGET_DIR` | Respected as-is; dene only fills it in when unset (shared `target/` with bypass, sandbox-local without). |
| `SHELL` | Shell opened by `ci` recovery / `--step` (`s` command). |
| `TMPDIR` | Sandbox root (`$TMPDIR/dene_workspaces`, mode 0700). Keep it on the same filesystem as your workspace for CoW speed. |

## How it works

```
                ┌─────────────┐
 workspace ────▶│   sandbox   │── run ──▶ diff ──▶ apply / discard
  (real tree)   │  (CoW clone)│
                └─────────────┘
 hammer:  base snapshot ──▶ N workers, each reset per run
 ci:      checkpoint before each step; rollback = sync from checkpoint
 agent:   hook rewrites mutating commands into the run above
```

1. **Snapshot.** The workspace is cloned into `$TMPDIR/dene_workspaces`
   (mode 0700): one APFS `clonefile` of the whole tree on macOS
   (per-entry copy fallback); Linux tries `FICLONE` reflinks,
   then a rootless `fuse-overlayfs` mount, then a plain copy. Cache
   dirs (above) are symlinked to the originals instead of cloned; on
   OverlayFS they are shadowed by a synthetic lower layer of symlinks,
   so a multi-GB `target/` is never walked. Sandbox roots are mode
   0700 and always live outside your project.
2. **Run.** The command executes in the clone with stdio inherited
   (interactive tools work). `hammer` seeds each worker from one
   pristine base and resets it between runs; `ci` keeps checkpoint
   snapshots between steps.
3. **Diff & apply.** Added/modified/deleted files *and* directories
   are computed (length + mode + streamed content hash). Applying
   writes each file next to its target and
   renames atomically; failures are reported per path and exit
   non-zero — success is never claimed for a partial apply.
4. **Cleanup.** A finished sandbox is renamed into
   `$TMPDIR/dene_trash` and reaped by a detached `rm -rf`, so
   teardown (~200 ms per 10k files of pure APFS unlink cost) never
   blocks the command (Windows uses a detached `rmdir`); leftovers
   from a SIGKILL are swept after an hour. Overlay mounts are unmounted first. `hammer` reuses one
   worker sandbox per thread and resets it in place from the base
   (diff + relink + socket sweep) instead of cloning again.

## Performance

Measured numbers, method and ceilings live in
[`docs/performance.md`](docs/performance.md) and are reproducible with
`scripts/bench.sh` (add `--check` to fail on a regression). On a 10k-file
tree: `dene run` ~0.2 s, first checkpoint ~0.2 s, warm checkpoint
~0.05 s, `hammer` ~0.1 s per run.

## Platform support

| Platform | Mechanism | Notes |
|---|---|---|
| macOS (APFS) | `clonefile(2)` whole-tree | Primary development platform |
| Linux — Btrfs / XFS / bcachefs | `FICLONE` reflink per file | No privileges needed |
| Linux — other filesystems | OverlayFS via `fuse-overlayfs` if installed, else copy fallback | `DENE_NO_OVERLAY=1` forces copy |
| Elsewhere | Plain copy | Correct, just slower (one warning line) |
| Windows | Plain copy | Needs `sh` on `PATH` for shell snippets; agent hooks target POSIX shells |

Linux prebuilt binaries require glibc ≥ 2.35 (Ubuntu 22.04 era).

## Limitations

- **Filesystem isolation only.** `hammer` workers share the network:
  tests binding the same TCP port can still collide. Opt-in
  `--no-network` (on `run`/`hammer`/`ci`) blocks *all* network
  access, loopback included.
- **Special files.** Sockets and device nodes are not cloned or
  applied. Applying a change to one name of a hardlinked file
  replaces that name, breaking the link.
- **Windows: symlinks and FIFOs are not cloned into sandboxes**,
  and applying a symlink change reports an error rather than
  writing it.
- **Symlinks escaping the workspace are neutralized** in sandboxes
  (replaced by a dangling link, with a warning) so commands cannot
  write outside the tree through them; set
  `DENE_ALLOW_EXTERNAL_SYMLINKS=1` to keep them verbatim. On Linux,
  workspaces containing such symlinks skip OverlayFS and use the
  copying snapshot instead.
- **`dene ci` steps inherit your full shell environment** — don't
  run untrusted workflows with secrets exported (use a scrubbed
  environment such as `env -i PATH=$PATH dene ci ...`).
  `working-directory:` values resolving outside the sandbox are
  refused, and workflow files over 1 MiB are rejected.
- **`.git` is never applied back.** It is cloned so git commands work
  in the sandbox, but diffs deliberately exclude it.
- **Cache sharing is write-through.** With the default bypass,
  commands writing to `target/`/`node_modules/` modify the real cache
  (that's the point) — use `--no-cache-bypass` for full isolation.
- **Interactive stdin is shared.** A command that reads stdin (e.g.
  `cat`) consumes input meant for the `[y/N/d]` prompt; prefer
  `--apply`/`--discard` in scripts.
- **Overlay sandboxes run a helper process** (`fuse-overlayfs`) for
  their lifetime. `--keep-sandbox` leaves the mount active;
  unmount with `fusermount3 -u <path>`.

## FAQ

**Does dene replace git?**
No. Dene is an ephemeral execution sandbox; git remains your history
(and `.git` changes are never applied back — see Limitations).

**Do I need Docker?**
No. dene calls host filesystem primitives directly: your compilers,
test runners and scripts run natively, with your real caches.

**Why is my snapshot slow with a fallback warning?**
Your filesystem (or `$TMPDIR`, if it's a different volume) doesn't
support CoW cloning — `clonefile`/`FICLONE` fail, e.g. with `EXDEV`
across volumes. Point `TMPDIR` at the same volume as the workspace,
or use a reflink-capable filesystem.

**Can coding agents use it?**
Yes — that's a primary use case: `dene init --claude` (or
`--codex`, `--copilot`, `--cursor`, `--opencode`) wires it into that
agent with instructions and, with `--hook`, a transparent hook; and
the `--json` reports (see [JSON output](#json-output)) are built for
agents consuming them directly.

**Where do sandboxes live?**
`$TMPDIR/dene_workspaces/dene-*` (mode 0700), removed on exit.
`--keep-sandbox` preserves one for debugging and prints its path.

## Development

Requirements: Rust 1.88+ (edition 2024).

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

CI enforces **100% line coverage** on the macOS build (the coverage
badge above links to that job): the suite must keep every line of the
host-platform code covered, including error paths — new branches need
tests. Linux-specific modules are compiled and exercised by the
Ubuntu job but are outside the 100% gate. CI also runs an MSRV
(1.88) test job and `cargo deny check` for licenses/advisories.

Project layout:

```
src/
  agent/        dene init + agent hooks (all five agents)
  backend/      snapshot engines: APFS clonefile, Linux reflink/overlay, copy
  runner/       run / hammer / ci engines (ci split into parse / condition / engine)
  diff_engine   tree diffing + atomic apply
  cache_bypass  shared-cache (symlink) policy + .deneignore handling
  ui            prompts and summaries
tests/          integration suites for run / hammer / ci / init
plugins/        Claude Code marketplace plugin (hook delegate)
```

Dogfood it — run dene's own CI workflow inside dene:

```sh
dene ci --discard .github/workflows/ci.yml
```

Releases: push a `v*` tag; the release workflow builds macOS/Linux/Windows
binaries for four targets, checksums them, and publishes a GitHub
Release with notes.

## Contributing

Issues and pull requests are welcome. Before opening a PR:

- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`
  and `cargo test` pass;
- new behaviour comes with tests (the suite is the spec for the JSON
  envelope and exit codes — breaking changes bump `schema_version`);
- README examples still work verbatim.

See [CONTRIBUTING.md](CONTRIBUTING.md) for the full checklist.

## License

MIT — see [LICENSE](LICENSE).
