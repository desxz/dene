# Launch drafts — dene ("your coding agent's undo")

Owner-edited starting points. No fabricated metrics anywhere.

## Record the demo first

```sh
brew install vhs        # or your package manager's equivalent
cargo build --release   # tape uses ./target/release/dene
vhs docs/demo/demo.tape # writes docs/demo/demo.gif (~15s)
```

Then replace the static terminal block at the top of README.md
with the gif (keep the text version below it for screen readers /
SEO). Fallback if vhs misbehaves: `bash docs/demo/run-demo.sh`
prints PASS and tells the same story.

## Show HN

Title: `Show HN: dene – run commands in a snapshot; failures roll back`

Body:

> I kept losing work when a coding agent went rogue in my repo —
> overwrote files, deleted a config, left junk everywhere. `git
> checkout` doesn't help with uncommitted work, and each agent
> has its own checkpoint story (or none).
>
> dene takes a whole-workspace snapshot in milliseconds (APFS
> clonefile / Linux reflink, copy fallback elsewhere) and sits in
> front of your agent:
>
> - Shell commands the agent runs are rewritten to execute inside
>   a snapshot (`dene init --claude --hook` etc.): success applies
>   the diff, failure rolls back with the exit code preserved.
> - For the agent's own file edits (which never pass through a
>   shell), Claude Code and Codex installs checkpoint the
>   workspace at session start and before every turn.
>   [`dene undo`](link) puts the tree back in one command.
>
> [demo gif]
>
> Also: `dene hammer` reruns a test in N pristine parallel
> snapshots to catch flaky tests, and `dene ci` runs GitHub
> Actions `run:` steps locally with per-step checkpoints and
> rollback/retry.
>
> Honest limitations: filesystem isolation only (network is
> shared unless `--no-network`); Windows uses the copy engine
> and needs `sh` on PATH for shell snippets; Cursor/Copilot get
> shell wrapping today, per-turn checkpoints are manual there.
> One binary, no daemon, no Docker. MIT.
>
> Would love feedback on the run UX especially: does
> auto-rollback on failure match how you work?

## r/ClaudeAI

Title: `dene run: snapshot rollback for Claude Code shell commands (+ undo for its edits)`

Body: same story, shorter. Lead with the gif. Mention:
`dene init --claude --hook` → session + per-turn checkpoints →
`dene undo` / `dene checkpoint status`. Note the difference from
/claude's native rewind: dene also rolls back *shell commands*
and works the same in Codex. Ask: "does per-turn checkpointing
slow your sessions down? APFS makes it ~free here, curious about
other setups."

## r/Cursor

Title: `dene: snapshot protection for Cursor shell commands + workspace undo`

Body: accurate scope — Cursor gets the `preToolUse` shell hook
today (commands run in snapshots, failures roll back), and
`dene checkpoint create` / `dene undo` for the agent's own file
edits. Don't oversell automatic checkpoints on Cursor.

## X thread (3 posts)

1. "Your coding agent just ran a command that trashed your tree.
   `git checkout` can't save uncommitted work. Meet dene: risky
   commands run in a snapshot; failures roll back untouched. [gif]"
2. "How it works: hooks rewrite mutating shell commands into CoW
   snapshots (APFS clonefile / Linux reflink, milliseconds).
   Failures roll back untouched, exit code preserved. For the
   agent's own edits, per-turn checkpoints + one `dene undo`."
3. "One binary, no daemon, no Docker. macOS/Linux/Windows.
   `dene hammer` catches flaky tests in parallel pristine
   snapshots too. Repo: [link] — feedback welcome, especially
   on the run UX."

## awesome-claude-code PR text

`- [dene](https://github.com/desxz/dene) — CoW snapshot CLI:
agent shell commands run in disposable snapshots (failures roll
back), per-turn workspace checkpoints with one-command undo for
Claude Code/Codex, flaky-test hammering, local CI checkpoints.`

## Posting checklist

- [x] Demo gif recorded (run story) and embedded in README Quick start (EN + ZH)
- [ ] Post Show HN Tue–Thu, 8–10am Pacific; reply to every
      comment in the first hour; no star-asking in the HN body
- [ ] Same-day: X thread, r/ClaudeAI, r/Cursor (scoped claims)
- [ ] awesome-claude-code PR after first HN wave (include gif)
- [ ] Watch: stars, release downloads (traffic API), issues —
      answer issues fast; first-user experience > features
- [ ] Week 2: if traction, unpark MCP (`docs/superpowers/specs/
      2026-12-13-mcp-server-design.md`) for registry discovery
