# Changelog

All notable changes to this project are documented here. The format
is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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

[Unreleased]: https://github.com/desxz/dene/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/desxz/dene/releases/tag/v0.1.0
