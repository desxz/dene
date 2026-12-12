# dene

[![CI](https://github.com/desxz/dene/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/desxz/dene/actions/workflows/ci.yml)
[![Release](https://github.com/desxz/dene/actions/workflows/release.yml/badge.svg)](https://github.com/desxz/dene/releases)

**Try it safely.** Run any command, test suite, or local CI step inside
a millisecond Copy-on-Write (CoW) snapshot of your workspace. On
success, review and apply the changes; on failure, the original tree
is untouched. Hammer the same pristine snapshot in parallel to catch
flaky tests.

- macOS (APFS `clonefile`) and Linux (Btrfs/XFS reflink via `FICLONE`,
  rootless OverlayFS via `fuse-overlayfs` when available), with a
  plain-copy fallback everywhere else.
- One binary, no daemon, no Docker.
- Build caches (`target/`, `node_modules/`, `.venv/`, ...) are symlinked
  back to the real ones so snapshots stay fast; add your own via
  `.deneignore`.

## Install

Prebuilt binaries for macOS and Linux are published on
[GitHub Releases](https://github.com/desxz/dene/releases) — download,
unpack, and put `dene` on your `PATH`.

Or build from source:

```sh
cargo install --git https://github.com/desxz/dene --tag v0.1.0
# or
cargo build --release   # binary at target/release/dene
```

## Quick start (30 seconds)

```sh
# 1. Run a risky refactor in isolation, review, apply or discard
dene run -- cargo test
#    ✔ Command succeeded (1.42s). Changes in isolated snapshot:
#      M  src/auth/token.rs (+18, -4)
#    Apply changes to workspace? [y/N/d]:

# 2. Non-interactive: auto-apply on success, auto-discard on failure
dene run --apply -- npm test

# 3. Was that new test flaky? 30 parallel runs from one pristine snapshot
dene hammer -n 30 -j 8 -- pytest tests/auth
#    ⚠ FLAKY DETECTED: 28 passed, 2 failed (6.7% failure rate).

# 4. Wrap an existing GitHub Actions workflow locally
dene ci .github/workflows/ci.yml
#    Every run: step gets a checkpoint snapshot first. On failure:
#    Step 3 "Run integration tests" failed. [r]ollback & retry | [s]hell in snapshot | [a]bort:
```

Machine-readable output for agents/scripts: `dene run --json`,
`dene hammer --json`, `dene ci --json`. All three emit one JSON object
on stdout — including runtime errors — with a stable envelope:
`command` (`"run"`/`"hammer"`/`"ci"`), `schema_version` (currently 1),
`success` (bool), and `exit_code` (int). Command-specific fields:
diff lists (`added`/`modified`/`deleted`/`added_dirs`/`deleted_dirs`)
for `run`/`ci`; run counts and per-failure output for `hammer`; and
for a failed `ci` step the captured output plus `discarded_changes`
(what the aborted run would have applied). Exit codes mirror the
wrapped command (hammer returns 1 when flakiness or a deterministic
failure is detected, 130 when interrupted; argument-parsing errors
exit 2 with usage text like any clap binary).

## Flags

`dene run`: `--apply/-y`, `--discard`, `--no-cache-bypass`, `--keep-sandbox`, `--timeout <s>`, `--json`

`dene hammer`: `-n/--runs` (default 20), `-j/--jobs` (default half the
logical cores, min 1), `--fail-fast`, `--no-cache-bypass`, `--timeout <s>`, `--json`

`dene ci <file>`: `--job <name>`, `--step` (pause before every step),
`--discard` (never apply at the end), `--no-cache-bypass`,
`--timeout <s>` (per step), `--json`

## `.deneignore`

One path per line (relative to the workspace root, or a bare name with
`*` globs applying at any depth; a leading `/` anchors at the root).
Listed paths are shared with the real workspace instead of being
copied — writes go straight through, and they never show up in diffs.
Intended for build caches and logs. (Legacy `.snapignore` files are
still read.)

```
target
build
*.log
```

## How it works

1. **Snapshot.** The workspace is cloned into `$TMPDIR/dene_workspaces`
   (mode 0700): APFS `clonefile` on macOS, `FICLONE` reflinks on
   Btrfs/XFS, a rootless `fuse-overlayfs` mount on Linux when
   available, else a plain copy. Cache directories are symlinked back
   to the originals instead of being cloned, so snapshots stay
   millisecond-fast even with a multi-GB `target/`.
2. **Run.** Your command executes inside the clone with stdio
   inherited; `hammer` clones per-worker from one pristine base;
   `ci` checkpoints before every step.
3. **Diff & apply.** Added/modified/deleted files *and* directories
   are computed (length + mode + streamed content hash). Applying
   writes each file to a sibling temp name and renames it atomically;
   any file that cannot be written is reported and exits non-zero.
4. **Cleanup.** Sandboxes remove themselves on drop — including on
   panic and Ctrl+C. On Linux overlay snapshots the FUSE mount is
   unmounted first.

## Notes & limits

- Sandboxes are removed on exit — including on panic and
  Ctrl+C/SIGINT. In `hammer`, Ctrl+C interrupts every worker and
  exits with code 130.
- Empty directories are tracked like files: creating or removing one
  in the sandbox is reflected on apply (and on CI rollback). If the
  wrapped command cannot be executed at all, `dene run` exits 127
  (not found) and still emits a JSON report with an `error` field
  under `--json`.
- If a change cannot be written back (read-only directory, disk full),
  dene reports every failed path and exits non-zero instead of
  claiming success.
- `.git` is cloned into the sandbox (so git works there) but never
  diffed or applied back.
- On filesystems without CoW, dene falls back to a full copy with a
  one-line warning.
- `dene ci` parses workflows with serde_yaml (full YAML syntax,
  including anchors/aliases): `env:` at workflow/job/step level,
  `defaults.run.{shell,working-directory}`, step
  `working-directory:`/`shell:`, `strategy.matrix` (axes +
  `exclude`/`include`) expanded into one job per combination, and
  `${{ matrix.* }}` / `${{ env.* }}` substitution. `uses:` steps are
  skipped with a warning; other `${{ }}` expressions pass through
  literally. With `--json`, step output is captured and only a
  failing step's output is included in the report, so stdout stays
  valid JSON. Env layering merges workflow → job → step (last wins),
  and the shell and `${{ env.* }}` see the same merged values.
- On Linux, snapshots try reflink (Btrfs/XFS) first, then a rootless
  OverlayFS mount via `fuse-overlayfs` when available, then a plain
  copy. Set `DENE_NO_OVERLAY=1` to skip the overlay attempt
  (`SNAP_NO_OVERLAY` is still honored). Cache paths are shadowed by a
  synthetic lower layer of symlinks, so a multi-GB `target/` is
  never walked. Each overlay sandbox runs a helper FUSE process
  that is unmounted and removed on exit; `--keep-sandbox` leaves
  the mount active (unmount with `fusermount3 -u <path>`).
- Isolation is filesystem-only: parallel `hammer` workers share the
  network, so tests binding the same TCP port can still collide.
- Special files (FIFOs, sockets, device nodes) are not cloned or
  applied; hardlinks become independent files in the sandbox.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Dogfood it — run dene's own CI workflow inside dene:

```sh
dene ci --discard .github/workflows/ci.yml
```

Releases are cut by tagging: push a `v*` tag and the release workflow
builds, checksums, and publishes binaries for macOS and Linux.

## License

MIT — see [LICENSE](LICENSE).
