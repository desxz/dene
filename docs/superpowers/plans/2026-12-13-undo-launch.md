# Agent Undo + Launch Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship the "coding agent's undo" story: per-turn automatic checkpoints (Claude/Codex), one-word `dene undo`, `dene checkpoint status`, a recordable demo, launch drafts, and README updates — enough for a coordinated launch aimed at real usage and stars.

**Architecture:** Everything reuses the existing checkpoint store (`src/checkpoint.rs`) and hook adapters (`src/agent/`). New surface: two CLI entry points (`dene undo`, `checkpoint status`), one new hook event branch (`UserPromptSubmit` → create + prune turn checkpoints), one new registration group in Claude settings and Codex hooks.json, plus docs/demo assets. No new dependencies, no engine changes.

**Tech Stack:** Rust (clap, serde_json), existing test harnesses (`tests/common`, `tests/integration_checkpoint.rs`).

**Spec:** `docs/superpowers/specs/2026-12-13-undo-launch-design.md`

## Global Constraints

- TDD everywhere (AGENTS.md): failing test first, verified RED, then minimal code.
- Gates in order after every task batch: `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`. Final: fresh `--lcov` coverage must stay 100% lines on macOS (clean `target/llvm-cov-target` first; env `LLVM_COV`/`LLVM_PROFDATA` from `/opt/homebrew/opt/llvm/bin`).
- Hook stdout purity: hook paths never print to stdout; checkpoint helpers used by hooks are silent and best-effort.
- Restore stays explicit: prompt or `--yes` (`dene undo` mirrors `checkpoint restore` exactly). No auto-restore anywhere.
- Manual/session checkpoints are never auto-pruned; pruning only touches `turn-<session>-` labels of the same workspace+session.
- Docs EN+ZH move together; every user-visible string/behavior change lands in both READMEs.

## Review Focus

1. `dene undo` / `status` with zero checkpoints or unknown label → clean exit 1 with a message, never a panic or store creation side-effect beyond `ensure_store`.
2. Two checkpoints created within the same second → "latest" is deterministic (created secs, then id nanos), tested with crafted sidecars.
3. `status` direction: a file created after the checkpoint reads as **added**, a file deleted after it reads as **deleted** — inverted counts would mislead the restore decision; `.git` churn must not appear (diff_excludes).
4. `UserPromptSubmit` payload without `session_id`/`cwd` → fallback label/workspace, silent success, no stdout.
5. Prune boundary: exactly 20 turn checkpoints kept per session; the 21st create drops the oldest turn only — session/manual checkpoints untouched.

---

### Task 1: Checkpoint core — latest, status, prune primitives

**Files:**
- Modify: `src/checkpoint.rs` (add `now_nanos`, `id_nanos`, `latest_at`, `tree_for`, `status_at`, `prune_turns_at`/`prune_turns_for`; refactor `restore_at` to use `tree_for`)
- Test: `src/checkpoint.rs` unit tests (`metas_roundtrip_and_filter_by_workspace` extended or sibling tests)

**Interfaces:**
- Consumes: existing `read_metas`, `remove_tree_guarded`, `Meta`, `workspace_key`.
- Produces:
  - `pub(crate) fn now_nanos() -> u128` (nanos since epoch, 0 on clock error)
  - `fn id_nanos(id: &str) -> u128` (parses segment 2 of `dene-<pid>-<nanos>-<n>`, 0 on malformed)
  - `fn latest_at(root: &Path, key: &str) -> Option<(String, Meta)>` (max by `(created, id_nanos)`)
  - `fn tree_for(root: &Path, workspace: &Path, label: &str) -> Result<PathBuf, String>` (find + intact check, shared by restore/status)
  - `fn status_at(root: &Path, workspace: &Path, label: &str) -> Result<crate::diff_engine::DiffReport, String>` (`compute_diff(tree, workspace, diff_excludes(true))`)
  - `fn prune_turns_at(root: &Path, key: &str, prefix: &str, keep: usize)` and `pub(crate) fn prune_turns_for(workspace: &Path, prefix: &str, keep: usize)` (second ensures store, ignores errors)

- [ ] **Step 1: Write failing tests** — in `checkpoint.rs` tests: craft sidecars+dirs in a temp root (ids `dene-1-<nanos>-0` with same `created`, labels `turn-s-1..3`, one `session-s`, one manual `mine`); assert `latest_at` picks highest nanos on tie; `status_at` direction (file created after → added contains it; file deleted after → deleted contains it); `prune_turns_at(.., "turn-s-", 2)` leaves newest 2 turn dirs + session + manual untouched. `now_nanos() > 0`; `id_nanos("dene-42-123456789-0") == 123456789`; `id_nanos("junk") == 0`.
- [ ] **Step 2: Run to verify RED** — `cargo test --bin dene checkpoint::` → compile errors (missing fns).
- [ ] **Step 3: Implement** the six functions; refactor `restore_at` to call `tree_for` (behavior identical, existing tests are the regression net).
- [ ] **Step 4: Run to verify GREEN** — `cargo test --bin dene checkpoint::` PASS; full bin suite PASS.
- [ ] **Step 5: Commit** — `feat(checkpoint): latest/status/prune core primitives`

### Task 2: CLI — `dene undo` + `checkpoint status`

**Files:**
- Modify: `src/cli.rs` (add `Undo(UndoArgs)`, `CheckpointCommands::Status`), `src/main.rs` (dispatch), `src/checkpoint.rs` (`run()` arms)
- Test: `tests/integration_checkpoint.rs`

**Interfaces:**
- Consumes: Task 1 `latest_at`, `status_at`, `tree_for`, existing `restore_at`.
- Produces: `UndoArgs { label: Option<String>, yes: bool }` (`dene undo [LABEL] [-y|--yes]`); `Status { label: Option<String> }`.

- [ ] **Step 1: Write failing tests** — `undo_restores_latest_and_labeled`: create base+second checkpoint with change between, `dene undo --yes` → first state back; `dene undo <label>` labeled path; `dene undo` with no checkpoints → exit 1 "no checkpoints"; `checkpoint status` shows added/deleted names correctly and "no changes" when clean; unknown label status → exit 1.
- [ ] **Step 2: Run to verify RED** — `cargo test --test integration_checkpoint undo` → unrecognized subcommand.'
- [ ] **Step 3: Implement** — `Undo` arm resolves label-or-latest then existing restore flow (print resolved label on success); `Status` arm prints change list via `ui::print_change_list(&report, &tree, workspace)` — note arg order: base=tree, modified=workspace.
- [ ] **Step 4: Run to verify GREEN** — integration_checkpoint PASS.
- [ ] **Step 5: Commit** — `feat(cli): dene undo + checkpoint status`

### Task 3: Per-turn checkpoints in hooks (Claude/Codex)

**Files:**
- Modify: `src/agent/hook.rs` (sanitize refactor, `turn_label`, `turn_prefix`, `UserPromptSubmit` branch), `src/checkpoint.rs` (`now_nanos` already from Task 1)
- Test: `src/agent/hook.rs` unit tests; `tests/integration_checkpoint.rs`

**Interfaces:**
- Consumes: Task 1 `create_for`, `prune_turns_for`; existing `session_label` behavior.
- Produces: `fn sanitize_id(s: &str, max: usize) -> String`, `fn turn_label(session_id: &str) -> String` (`turn-<sanitized≤32>-<nanos>`), `fn turn_prefix(session_id: &str) -> String`.

- [ ] **Step 1: Write failing tests** — unit: `turn_label` shape/sanitize/empty-session; integration: `UserPromptSubmit` payload (claude + codex, with cwd) → exit 0, stdout empty, `checkpoint list` shows a `turn-…` label; fire 25 turn payloads (distinct nanos labels via real time — call the hook binary in a loop) → at most 20 `turn-` labels remain, session checkpoint untouched; payload without cwd still succeeds.
- [ ] **Step 2: Run to verify RED.**
- [ ] **Step 3: Implement** — refactor `session_label` onto `sanitize_id(s, 48)`; add branch after SessionStart block: `hook_event_name == "UserPromptSubmit"` → create + prune(20), return 0.
- [ ] **Step 4: Run to verify GREEN.**
- [ ] **Step 5: Commit** — `feat(hook): per-turn checkpoints on UserPromptSubmit`

### Task 4: Registration — third hook group (Claude settings + Codex)

**Files:**
- Modify: `src/agent/claude.rs`, `src/agent/codex.rs` (rename `session_entry` → `no_matcher_entry`, merge/remove/present across three events)
- Test: unit tests in both files; `tests/integration_init.rs`

**Interfaces:**
- Consumes: `files::merge_group_entry` / `remove_group_entry` (unchanged).
- Produces: Claude settings gain `UserPromptSubmit` group; Codex hooks.json gains `UserPromptSubmit` group; exact-present check spans PreToolUse+SessionStart+UserPromptSubmit; `settings_hook_present`/`hook_present` true if any of the three groups is ours.

- [ ] **Step 1: Write failing tests** — claude unit: merged settings contain `UserPromptSubmit` group with args `["hook","claude"]`, removal clears all three, bad shape `{"hooks":{"UserPromptSubmit":42}}` errors; codex integration mirrors (`init_codex_bad_sessionstart_shape_errors` pattern for the new event), plus install→show→uninstall round-trip leaves no dene entries.
- [ ] **Step 2: Run to verify RED.**
- [ ] **Step 3: Implement** third merge/remove in both modules (second merge error arm pattern copies to third).
- [ ] **Step 4: Run to verify GREEN** — unit + integration_init PASS (existing assertions on PreToolUse stay valid).
- [ ] **Step 5: Commit** — `feat(init): register UserPromptSubmit checkpoint hook`

### Task 5: Demo + launch assets

**Files:**
- Create: `docs/demo/demo.tape`, `docs/demo/run-demo.sh`, `docs/launch.md`

**Interfaces:**
- Consumes: Tasks 2–4 CLI/hooks (demo must use only shipped behavior).

- [ ] **Step 1: Write `run-demo.sh`** — deterministic: `mktemp` proj, init file, `dene checkpoint create base`, simulated agent breakage (overwrite + delete + add junk), `dene checkpoint status`, `dene undo --yes`, verify original restored, print PASS. Uses `DENE` env override for the binary path (default: `cargo run`-built release binary path documented in header comment).
- [ ] **Step 2: Run it** — `bash docs/demo/run-demo.sh` → PASS on this machine.
- [ ] **Step 3: Write `demo.tape`** — VHS script telling the same story in ~15s (Type commands, Sleep small, Output `docs/demo/demo.gif`).
- [ ] **Step 4: Write `docs/launch.md`** — Show HN title/body draft, r/ClaudeAI + r/Cursor drafts, X thread (3 posts), awesome-claude-code PR text, checklist (record gif → README replace static terminal block → post Tue–Thu → first-hour replies → star-burst links). No fabricated metrics.
- [ ] **Step 5: Commit** — `docs: demo tape/script + launch drafts`

### Task 6: README EN + ZH

**Files:**
- Modify: `README.md`, `README.zh-CN.md`

**Interfaces:**
- Consumes: Tasks 2–4 behavior + Task 5 assets (tape path referenced, gif embed only if user records it — link the tape, don't fake a gif).

- [ ] **Step 1: EN edits** — hero console gains undo beat after failure rollback lines; checkpoint section documents `undo`/`status`/per-turn (Claude/Codex auto, keep-20, manual elsewhere); Contents gains `dene checkpoint` + undo anchors already present — verify anchors.
- [ ] **Step 2: ZH mirror** — identical content changes in Chinese.
- [ ] **Step 3: Verify** — `grep -n "dene undo" README.md README.zh-CN.md` both hit; anchors resolve (`dene-checkpoint`).
- [ ] **Step 4: Commit** — `docs(readme): undo story EN+ZH`

### Task 7: Full gates + release

**Files:**
- Modify: none expected (docs/code from Tasks 1–6)

- [ ] **Step 1:** `cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked` all green.
- [ ] **Step 2:** Fresh coverage gate (`rm -rf target/llvm-cov-target`, llvm-cov env) → 100% output recorded.
- [ ] **Step 3:** Dogfood `./target/release/dene ci --json --discard .github/workflows/ci.yml` exit 0.
- [ ] **Step 4:** Commit any stragglers; push main; watch CI (incl. windows unit) green.
- [ ] **Step 5:** Retag `v0.1.0` at HEAD (delete/recreate/push), watch release green, verify 5 assets, smoke downloaded macOS asset (version + undo restore scenario).
- [ ] **Step 6:** Report with Panel: shipped / deferred (Cursor/Copilot auto-checkpoint, MCP) / launch checklist status.
