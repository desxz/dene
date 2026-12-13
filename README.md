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

Prebuilt binaries for macOS and Linux are on
[GitHub Releases](https://github.com/desxz/dene/releases):

```sh
# macOS (Apple Silicon shown; pick your target from the release page)
tar -xzf dene-v0.1.0-aarch64-apple-darwin.tar.gz
sudo cp dene-v0.1.0-aarch64-apple-darwin/dene /usr/local/bin/

# verify the download (Linux: sha256sum -c ...)
shasum -a 256 -c dene-v0.1.0-aarch64-apple-darwin.tar.gz.sha256
```

Or build from source:

```sh
cargo install --git https://github.com/desxz/dene --tag v0.1.0
# or, from a checkout:
cargo build --release   # binary at target/release/dene
```

Linux binaries are built on Ubuntu 22.04 and need a glibc of that era
or newer.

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
```

The `--` separator is recommended but optional (`dene run cargo test`
works too), and a single quoted shell snippet is executed via `sh -c`:
`dene run --apply -- "make && make test"`.

## Agent integration

Install dene into your coding agent the way rtk does — one init
command, idempotent and reversible:

```sh
dene init --claude            # project CLAUDE.md instructions
dene init --claude --global   # ~/.claude/CLAUDE.md (all projects)
dene init --claude --hook     # + PreToolUse Bash hook in settings.json
dene init --opencode          # OpenCode plugin (.opencode/plugins/dene.ts)
dene init --show              # what's installed where
dene init --claude --uninstall
```

| Target | Flag | Installs |
|---|---|---|
| Claude Code | `--claude` | Instructions block in `CLAUDE.md` (project) or `~/.claude/CLAUDE.md` (`--global`); with `--hook`, also a PreToolUse Bash hook in `settings.json` |
| Codex | `--codex` | Instructions block in `AGENTS.md` (project) or `~/.codex/AGENTS.md` (`--global`) |
| Copilot | `--copilot` | Instructions block in `.github/muse-instructions.md` (project only) |
| Cursor | `--cursor` | `.cursor/rules/dene.mdc` with frontmatter (project only) |
| OpenCode | `--opencode` | TypeScript plugin at `.opencode/plugins/dene.ts` (project) or `$XDG_CONFIG_HOME/opencode/plugins/dene.ts` / `~/.config/opencode/plugins/dene.ts` (`--global`) |

Rules-file targets (Copilot, Cursor, Codex instructions) rely on the
model following the block; the Claude hook and the OpenCode plugin
rewrite *transparently* before execution.

**Claude Code hook** (`dene hook claude`, registered in exec form with
an absolute dene path for `--global`, bare `dene` for project scope):
mutating Bash commands — build/test runners, formatters, `rm`/`mv`/`cp`,
in-place edits, file redirects — are rewritten to run inside a snapshot
with `DENE_QUIET=1`, so dene adds no output of its own. Rewritten
commands ask for approval showing the modified command; read-only
commands, `git` (dene never diffs `.git` — a wrapped commit would be
lost), command substitutions and unknown verbs pass through unchanged,
and the hook fails open on any parse problem. Opt out per command with
`DENE_NO_HOOK=1 <command>`. Before writing settings, init backs up
`settings.json` to `settings.json.bak` and preserves all existing
content; reinstalling from a different dene path replaces the old
registration instead of duplicating it.

**OpenCode plugin** (`.opencode/plugins/dene.ts`, also installed by
`dene init --opencode`): a thin TypeScript shim registering both the
OpenCode 2.x (`setup` + `execute.before`) and 1.x
(`tool.execute.before`, OpenCode ≥ 1.18.29) entrypoints. All decisions
stay in the binary (`dene hook opencode [--agent <name>] <command>`);
the plugin resolves dene via `PATH`, then `$DENE_BIN` (absolute path
to a file named `dene`), then standard install directories, appends
dene's directory to the spawned shell's `PATH`, and passes commands
through unchanged on any failure. `dene init --opencode` refuses to
install when it can read an OpenCode version older than 1.18.29 and
never overwrites a modified plugin file.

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
| `--timeout <s>` | Kill the command after N seconds (exit code 137) |
| `--json` | One JSON report on stdout; never prompts unless `--apply` is also given |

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
`dene hook claude` speaks the Claude Code PreToolUse JSON protocol on
stdin/stdout; `dene hook opencode [--agent <name>] <command>` answers
`{"command": "..."}` or `{}` on stdout for the OpenCode plugin.

### Exit codes

| Situation | Code |
|---|---|
| Wrapped command succeeds (changes applied or discarded) | 0 |
| Wrapped command/step fails | the command's own exit code |
| Executable not found | 127 |
| Killed by `--timeout` | 137 |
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
| `DENE_NO_HOOK=1` | Per-command hook opt-out: prefix a command with it and the Claude hook leaves it unwrapped. |
| `CARGO_TARGET_DIR` | Respected as-is; dene only fills it in when unset (shared `target/` with bypass, sandbox-local without). |
| `SHELL` | Shell opened by `ci` recovery / `--step` (`s` command). |
| `TMPDIR` | Sandbox root (`$TMPDIR/dene_workspaces`, mode 0700). Keep it on the same filesystem as your workspace for CoW speed. |

## How it works

```
                ┌─────────────┐
 workspace ────▶│   sandbox   │── run ──▶ diff ──▶ apply / discard
  (real tree)   │  (CoW clone)│
                └─────────────┘
 hammer:  base snapshot ──▶ N parallel clones, one per run
 ci:      checkpoint before each step; rollback = sync from checkpoint
 agent:   hook rewrites mutating commands into the run above
```

1. **Snapshot.** The workspace is cloned into `$TMPDIR/dene_workspaces`
   (mode 0700): APFS `clonefile` per file on macOS; Linux tries `FICLONE` reflinks,
   then a rootless `fuse-overlayfs` mount, then a plain copy. Cache
   dirs (above) are symlinked to the originals instead of cloned; on
   OverlayFS they are shadowed by a synthetic lower layer of symlinks,
   so a multi-GB `target/` is never walked. Sandbox roots are mode
   0700 and always live outside your project.
2. **Run.** The command executes in the clone with stdio inherited
   (interactive tools work). `hammer` clones each worker from one
   pristine base; `ci` keeps checkpoint snapshots between steps.
3. **Diff & apply.** Added/modified/deleted files *and* directories
   are computed (length + mode + streamed content hash; mtime
   equality is only trusted on filesystems whose timestamp resolution
   dene probes). Applying writes each file next to its target and
   renames atomically; failures are reported per path and exit
   non-zero — success is never claimed for a partial apply.
4. **Cleanup.** Sandboxes remove themselves on drop — including on
   panic and Ctrl+C. Overlay mounts are unmounted first.

## Platform support

| Platform | Mechanism | Notes |
|---|---|---|
| macOS (APFS) | `clonefile(2)` per file | Primary development platform |
| Linux — Btrfs / XFS / bcachefs | `FICLONE` reflink per file | No privileges needed |
| Linux — other filesystems | OverlayFS via `fuse-overlayfs` if installed, else copy fallback | `DENE_NO_OVERLAY=1` forces copy |
| Elsewhere | Plain copy | Correct, just slower (one warning line) |
| Windows | — | Not supported |

Linux prebuilt binaries require glibc ≥ 2.35 (Ubuntu 22.04 era).

## Limitations

- **Filesystem isolation only.** `hammer` workers share the network:
  tests binding the same TCP port can still collide.
- **No network/device special files.** FIFOs, sockets and device
  nodes are not cloned or applied; hardlinks become independent
  files inside the sandbox.
- **Symlinks escaping the workspace are neutralized** in sandboxes
  (replaced by a dangling link, with a warning) so commands cannot
  write outside the tree through them; set
  `DENE_ALLOW_EXTERNAL_SYMLINKS=1` to keep them verbatim. On Linux,
  workspaces containing such symlinks skip OverlayFS and use the
  copying snapshot instead.
- **`dene ci` confines steps to the workspace**: `working-directory:`
  values that resolve outside the sandbox are refused, sandbox roots
  are integrity-checked between steps, and workflow files over 1 MiB
  are rejected. Steps inherit your full shell environment — don't run
  untrusted workflows with secrets exported; use a scrubbed
  environment (`env -i PATH=$PATH dene ci ...`) for untrusted code.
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
- **Killing dene with SIGKILL** (or losing power) can orphan the
  in-flight sandbox under `$TMPDIR/dene_workspaces` — same contract
  as any temp directory; it is safe to delete.

## FAQ

**Does dene replace git?**
No. dene is an ephemeral execution sandbox; git remains your history.
Inside the sandbox git works normally, but `.git` changes are never
applied back — committing in a sandbox has no effect on your repo.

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
`--opencode`) wires it into Claude Code/OpenCode with a hook, and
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
  agent/        dene init + agent hooks (Claude Code, OpenCode)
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

Releases: push a `v*` tag; the release workflow builds macOS/Linux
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
