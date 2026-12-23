# Changelog

All notable changes to this project are documented here. The format
is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0] - 2026-12-23

### Fixed

- `dene run --apply` no longer deletes workspace files when part of
  the sandbox tree is unreadable (e.g. a directory the command
  `chmod 000`s): incomplete diffs are refused wholesale.
- Corrupt or torn checkpoint manifests now fail hard instead of
  resolving to an empty tree (which could delete workspace files on
  restore or let GC delete referenced blobs); manifest and sidecar
  writes are atomic (tmp + rename).
- Timeout/interrupt now signal the command's whole process group
  (SIGTERM, short grace, then SIGKILL): grandchildren no longer
  leak past killed shells into later `hammer` iterations. Timeout
  exit code is 143 (137 only when SIGTERM is ignored).
- `hammer --fail-fast` interrupts in-flight runs instead of only
  stopping new launches; failed hardlink relinks in worker reset
  no longer report a diverged worker as pristine.
- Hook classification: `env FOO=1 sed -i`, `time sed -i`,
  `stdbuf`/`timeout` wrappers (also inside `$(...)`) no longer hide
  the real verb from in-place/substitution checks.

### Changed

- Migrated the implementation from Rust to Blood 0.0.19. Removed the
  Cargo/Rust source tree and ported the CLI, snapshot backends,
  checkpoint store, agent hooks, CI runner, and MCP server to Blood
  with a small native FFI package. All 444 original tests are
  preserved and pass (`blood test`), `blood lint` is warning-free, and
  the benchmark regression gate passes. Linux snapshots currently use
  the copy fallback (`FICLONE`/OverlayFS pending); macOS keeps the APFS
  `clonefile` path.
- Snapshot creation on macOS clones the whole tree with one kernel
  `clonefile` (wide single-directory workspaces: 1.8 s → 0.3 s on
  the 10k-file bench); placement, line stats, byte compares, and
  run-delta capture run in parallel. A same-size edit in a 300 MB
  file's turn checkpoint drops from 1.78 s to 0.17 s (hardware
  SHA-256 + single-hash capture against the stored hash).
- Checkpoint manifests are now v3 binary (`DENE-MF3` header: raw
  32-byte digests, tagged kinds, front-coded sorted paths, and
  delta-encoded stat fields; 1.14 MB → 0.57 MB for a 10k-file
  checkpoint) with legacy `DENE-MF2` and JSON manifests still
  readable. Dropping a checkpoint composes adjacent delta manifests
  directly instead of re-resolving the tree.
- Batches of 512+ small files (≤512 bytes) are stored in bounded
  LZ4/raw compressed pack files instead of one inode per file:
  a first 10k-file checkpoint drops from ~6.3 MiB to ~1.4 MiB actual
  disk, 1.16 s → ~0.15 s, and the store creates 10 files instead of
  10,002. Larger files and small batches keep reflink blobs; GC and
  budget eviction cover both. Uses Blood's LZ4 package.
- Snapshot planning scans top-level entries in parallel and skips
  indexing `.git` (still cloned and fixup-scanned); apply's atomic
  rename fast path no longer lstats every destination first; shared
  runner parallelism uses `std.tasks.parallel_for` / `par_map`.
- `scripts/bench.sh` strips ambient `DENE_*` knobs, waits for async
  teardown between scenarios, records actual first-checkpoint disk
  allocation, and tightens regression ceilings (including storage).

## [0.1.0] - 2026-12-13

### Added

- `dene run` — run any command in an isolated Copy-on-Write snapshot
  (APFS `clonefile`, Linux `FICLONE` reflink / rootless OverlayFS,
  copy fallback); interactive apply/discard/diff, `--apply`,
  `--discard`, `--keep-sandbox`, `--timeout`, `--json`.
- `dene hammer` — run a test command N times in parallel pristine
  snapshots to detect flaky tests (`--fail-fast`, `--timeout`, `--json`).
- `dene ci` — run GitHub Actions `run:` steps locally with per-step
  checkpoint snapshots and a rollback/retry/shell recovery menu;
  matrix expansion, anchors, env layering, step `if:` evaluation,
  `working-directory:` confinement.
- `dene init` — install agent instructions (Claude Code, Codex,
  Copilot, Cursor) and an optional Claude Code PreToolUse Bash hook
  (`dene hook claude`) that wraps mutating commands in snapshots.
- Claude Code plugin marketplace (`/plugin marketplace add desxz/dene`).
- Stable JSON envelope (`schema_version` 1) across run/hammer/ci for
  agents and scripts.
- Cache sharing for `target/`, `node_modules/`, `.venv/` and friends
  (symlinked, never walked) with `--no-cache-bypass` opt-out;
  `.deneignore` (legacy `.snapignore` still read).
- Hardened sandbox boundaries: private exclusive sandbox roots,
  escaping-symlink neutralization, sandbox-root integrity checks,
  workflow size cap, SHA-pinned GitHub Actions.

[Unreleased]: https://github.com/desxz/dene/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/desxz/dene/releases/tag/v0.2.0
[0.1.0]: https://github.com/desxz/dene/releases/tag/v0.1.0
