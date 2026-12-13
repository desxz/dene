# Agent undo + launch — design

Date: 2026-12-13
Status: draft (awaiting approval)
Supersedes for sequencing: `2026-12-13-mcp-server-design.md`
(parked, see its status line).

## Intent and why

Goal (stated by owner): real usage, usefulness, hype, ≥1k stars.
Stars come from launch moments, not feature lists. The one-line
story a stranger gets in five seconds is not "CoW snapshot CLI"
but **"your coding agent's undo"**: the agent mangles the
workspace, one command puts it back. Everything in this design
exists to make that story true end-to-end and demoable in ~15
seconds: per-turn checkpoints taken automatically by the agent
hooks, a one-word `dene undo`, a `dene status` that shows what
changed since the checkpoint (so the agent can see and even undo
its own damage), a recordable demo, and launch drafts for the
channels that actually move stars (Show HN, r/ClaudeAI, r/Cursor,
X, awesome-list PRs once a star base exists).

The foundation does not change: same snapshot engine, same
checkpoint store, same hook adapters. MCP is deferred, not
dropped — its spec stays parked until launch traction exists.

## Goals

- `dene undo [LABEL] [--yes]`: restore one checkpoint (LABEL) or
  the latest one for this workspace. One word, prompt or `--yes`,
  same restore semantics as `checkpoint restore`.
- `dene checkpoint status [LABEL]`: what changed since the
  checkpoint (added/modified/deleted, correct direction), or
  "no changes". Human output; exit 0; unknown label exit 1.
- Per-turn checkpoints for Claude Code + Codex: the existing
  hook also fires on `UserPromptSubmit` and snapshots the
  workspace before the turn's edits. Labels
  `turn-<session>-<nanos>`; the store keeps the newest 20 per
  session (older ones pruned automatically, best-effort).
- Hook registration grows the third group (`UserPromptSubmit`)
  for Claude settings + Codex hooks.json, with merge/remove/
  present parity (stale replacement, bad-shape errors before
  any write, hook-first install order untouched).
- Demo + launch assets: `docs/demo/demo.tape` (VHS) and
  `docs/demo/run-demo.sh` (deterministic fallback script),
  `docs/launch.md` (Show HN / Reddit / X drafts + checklist).
- README (EN + ZH): hero gains the undo moment; checkpoint
  section documents undo/status/per-turn; agent section says
  per-turn checkpoints are Claude/Codex today, manual
  `checkpoint create` elsewhere.

## Non-goals

- No auto-restore on failure. Restore stays an explicit,
  confirmed act (prompt or `--yes`); the hook never guesses
  that a turn "failed".
- No Cursor/Copilot auto-checkpoints yet: their session/turn
  hook payloads were not verified against live clients; manual
  `dene checkpoint create` covers them. (Protocols can be
  verified later the same way Claude/Codex were.)
- No MCP work in this round (parked spec).
- No `checkpoint prune` CLI: retention is an internal
  keep-newest-20 rule for hook-created turn checkpoints only;
  named/manual checkpoints are never auto-pruned.
- No `--json` for undo/status in v1 (checkpoint family is
  human-only today; revisit if agents need it).

## Approaches considered

1. **Undo story + launch (chosen).** Small, sharp product
   increments on the existing checkpoint core, then a recorded
   demo and a coordinated multi-channel launch. Trade-off:
   Claude Code has native rewind — the pitch must stress
   cross-agent coverage and shell-command rollback, which
   native rewind does not span.
2. **MCP-first distribution (parked).** Spec exists
   (`2026-12-13-mcp-server-design.md`). Registries are an
   evergreen discovery channel but produce a trickle, not a
   launch moment; MCP tool calls are also agent-chosen rather
   than transparent, weakening the core promise. Revisit after
   launch traction, or if a registry accepts us early.
3. **Awesome-lists / marketplaces only.** Rejected: list
   gatekeepers typically require an existing star base
   (chicken-and-egg), and listings alone do not create a
   launch spike.

## How it gets built (parts decided)

- `src/checkpoint.rs`:
  - `latest_at(root, workspace_key) -> Option<(String, Meta)>`:
    max by `(created, id_nanos)` where `id_nanos` parses the
    nanos segment of the checkpoint id — deterministic even
    when several checkpoints share a created-second.
  - `status_at(root, workspace, label) -> Result<DiffReport,
    String>`: intact-tree check (shared with restore), then
    `compute_diff(base=tree, modified=workspace,
    diff_excludes)` — added means "exists now, appeared since
    the checkpoint". CLI `status` prints the change list (or
    "no changes since checkpoint X").
  - `prune_turns_at(root, key, prefix, keep)`: drops oldest
    beyond `keep` by the same ordering; guarded tree removal,
    sidecar removal. SessionStart checkpoints are never
    pruned (different prefix).
  - CLI: `CheckpointCommands::Status { label }`; new top-level
    `dene undo` (`UndoArgs { label, yes }`) in `cli.rs` +
    `main.rs` dispatch, resolving label-or-latest then calling
    the existing `restore_at` (prompt/`--yes`, change list,
    failure mapping unchanged).
- `src/agent/hook.rs`: `UserPromptSubmit` branch for
  claude/codex mirroring SessionStart: label
  `turn-<sanitized-session ≤32>-<now_nanos>`, `create_for`,
  then `prune_turns_for(workspace, prefix, 20)`; silent,
  best-effort, no stdout. `DENE_NO_HOOK=1` already
  short-circuits before this. One sanitize helper shared by
  session/turn labels.
- Registration (`claude.rs`, `codex.rs`): third group
  `UserPromptSubmit` (no matcher) merged/removed/presented
  exactly like SessionStart; exact-present check covers all
  three events; bad-shape (non-array) errors surface before
  any write via the existing hook-first install order.
- Tests (TDD, gates unchanged): unit for latest/prune/status
  ordering with crafted sidecars; integration for undo
  (latest + labeled + none), status direction, per-turn hook
  creating ≤20 checkpoints, registration merge/remove of the
  third group, bad-shape refusal with nothing written.
- Assets: `docs/demo/demo.tape` + `run-demo.sh` tell one
  story — agent-style bad edit lands, `dene status` shows the
  damage, `dene undo` restores, `git status` clean.
  `docs/launch.md`: HN title/body, r/ClaudeAI + r/Cursor
  drafts, X thread, awesome-claude-code PR text, posting
  checklist (timing, first-hour replies, demo link).
- README EN+ZH: hero console gains a 3-line undo beat;
  checkpoint section gains undo/status/per-turn; limitations
  unchanged (checkpoint restore semantics already documented).

## Left to the builder

- Exact demo script wording/timings in the tape.
- Launch copy tone (drafts are starting points, owner edits).
- Whether `undo` prints the resolved label when restoring
  latest (default: yes, one line).
