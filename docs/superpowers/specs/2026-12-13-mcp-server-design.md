# dene MCP server — design

Date: 2026-12-13
Status: DEFERRED (2026-12-13) — undo+launch prioritized first
(`2026-12-13-undo-launch-design.md`); revisit after launch traction.

## Intent and why

dene's agent hooks are per-host protocols (Claude settings, Codex
hooks.json, Copilot hook files, Cursor hooks.json, OpenCode TS
plugin). Every MCP-capable client (Claude Code, Cursor, VS Code,
Codex, and the long tail behind `mcp.so`/Glama/Smithery listings)
speaks one protocol instead. Adding a `dene mcp` stdio server turns
dene's snapshot execution into two tools any MCP client can call
without per-host hook plumbing, and puts dene in the MCP registries
where agent-tool users browse — the distribution channel chosen for
the "used + hyped + ≥1k stars" goal. The snapshot engine, cache
bypass, checkpoint store, and JSON discipline stay untouched; MCP
is one more adapter on top of the same core, like `dene hook`.

## Goals

- `dene mcp` serves MCP (stdio transport, protocol 2025-06-18)
  with two tools: `dene_run`-equivalent snapshot execution exposed
  as tool `run_in_snapshot`, and checkpoint management exposed as
  tool `checkpoint` (actions create/list/status/restore/drop).
- A client that has never seen dene can: initialize, list tools,
  call `run_in_snapshot` with a shell command, get exit code +
  bounded output, and read the workspace outcome (applied on
  success, discarded on failure — the existing core semantics).
- Registry-ready facts: serverInfo name `dene`, version from the
  crate version, `tools.listChanged: true`, README documents
  client config for Claude Code (`.mcp.json`), Cursor
  (`.cursor/mcp.json`), and VS Code (`.vscode/mcp.json`).
- 100% macOS line coverage and the existing gates stay green.

## Non-goals / anti-goals

- No HTTP/SSE transport (auth/session surface; stdio is what
  registries and local clients use).
- No `hammer` or `ci` tools in v1 (long-running, file-oriented;
  revisit after registry traction).
- No resources/prompts/sampling; tools only.
- Anti-goal: a chatty server. stdout carries protocol messages
  only; anything else on stdout corrupts the session. A bug that
  prints to stdout is a broken integration, so all diagnostics go
  to stderr with a `[dene-mcp]` prefix.
- Anti-goal: replacing the hooks. MCP is additive; hook installs
  keep working exactly as today.

## Constraints

- Hand-rolled JSON-RPC over stdio with the existing serde_json
  dependency. No new crate (the protocol subset we serve —
  initialize, ping, tools/list, tools/call, notifications — is
  ~150 lines; an SDK would own our async/threading story).
- Signal lifecycle: `main` installs the global SIGINT/SIGTERM
  handler (sticky `INTERRUPTED` flag + child kill). The MCP loop
  checks the flag at the top of every iteration and exits (0)
  when set — a mid-request interrupt kills the running child,
  the tool call returns `isError` with the signal exit, and the
  loop then exits instead of serving a zombie session whose
  every later run would be killed at registration.
- Sequential request processing: read one line, answer, repeat.
  MCP permits concurrent requests by id; our tools are
  workspace-mutating and long-running, so serial execution is a
  feature (no two snapshot runs interleave in one workspace).
  Clients that pipeline will simply wait.
- Workspace = the server process's current directory at launch
  (MCP clients spawn servers in the workspace). All operations,
  checkpoint scoping included, resolve against it once at startup.
- `run_in_snapshot` semantics mirror `dene run --apply`:
  - params: `command` (string, shell snippet, required),
    `apply` (bool, default true), `timeout_seconds` (int,
    optional, default 120, clamped to 1..=3600).
  - argv form is deliberately not offered: agents think in shell
    strings; the snippet path (`sh -c`) is the core path already.
  - success + apply → diff applied; success + apply=false →
    discarded, report says so; failure → always discarded,
    `isError: true`, exit code preserved in the payload.
  - Safety steps mirror `single.rs` exactly: `verify_intact`
    on the sandbox before diffing, `diff_excludes` (includes
    `.git`) for `compute_diff` — never `snapshot_excludes`
    alone, or `.git/index` churn would apply back into the real
    repo.
  - Failure mapping (payload is always the JSON string below):
    partial `apply_diff` failures → `isError: true`,
    `exit_code` becomes 1 (command's code if it also failed),
    plus a `failures: ["path: reason", …]` field; snapshot
    create or spawn failure → `isError: true`,
    `exit_code: 1`, `applied: false`, `error: "<message>"`
    field, no stdout/stderr fields.
  - output: single text content holding a JSON string
    `{exit_code, applied, timed_out, stdout, stderr}` with the
    existing 64 KiB tail caps from `run_capture`. No
    structuredContent/outputSchema in v1 (max client compat).
- `checkpoint` tool params: `action`
  (create|list|status|restore|drop), `label` (required except
  list; generated when omitted on create), `confirm` (bool,
  required true for restore — the destructive action), mirroring
  the CLI's prompt/`--yes` split: an LLM must pass confirm
  explicitly, there is no interactive prompt over MCP.
- Tool-level failures (command exit != 0, checkpoint errors,
  invalid restore label) are results with `isError: true` and a
  text payload, never JSON-RPC errors. Protocol-level problems
  (unknown tool, malformed params, unknown method) are JSON-RPC
  errors (`-32602` invalid params, `-32601` method not found).
- Error boundary (schema vs semantic): JSON-RPC errors for
  protocol/schema problems — unknown tool (`-32602`), unknown
  method (`-32601`), malformed params object (missing or
  wrong-typed required fields, unknown `action`, conditionally
  required `label` absent for restore/status/drop) → all
  `-32602`. Semantic outcomes are tool results with
  `isError: true`: command failure, apply failures, unknown
  checkpoint label, restore without `confirm: true`.
- Invalid JSON input lines are dropped silently (no id to answer
  to); a line exceeding 1 MiB is skipped the same way (mirrors
  the hook stdin cap).
- `initialize` negotiation: echo the client's protocolVersion if
  it is one of 2024-11-05 / 2025-03-26 / 2025-06-18, else answer
  2025-06-18. `serverInfo.version` = crate version.
  `instructions` field: one paragraph telling the model when to
  prefer `run_in_snapshot` over plain shell (mutating commands)
  and that failures never touch the workspace.

## Approaches considered

1. **Hand-rolled minimal server (chosen).** One new module
   `src/mcp.rs`: line loop, dispatch, two tool handlers reusing
   `runner::run_capture`, `backend::create_snapshot`,
   `diff_engine`, and the checkpoint store functions. Trade-off:
   we own protocol details (version negotiation, error shapes)
   but stay dependency-free and test the dispatch as pure
   line→response mapping.
2. **rmcp (official Rust SDK).** Faster to a spec-perfect server,
   async runtime, macro-free but heavier; pulls tokio ecosystem
   into a deliberately synchronous, single-binary tool and
   complicates the 100% coverage gate (SDK seams we cannot test
   from here). Rejected for v1; can revisit if transport needs
   (HTTP, sampling) ever enter scope.
3. **MCP via `dene hook` reuse.** Treating MCP calls as another
   hook protocol flavor. Rejected: hooks are stateless
   stdin→stdout decisions; MCP is a long-lived session with
   tools/list discovery — different shape, shared core functions
   are already factored for reuse.

## How it gets built (parts decided)

- New subcommand `dene mcp` (no flags in v1), dispatched in
  `main.rs` to `mcp::run() -> i32` (0 on clean EOF).
- `src/mcp.rs`:
  - `handle_line(&str, &Ctx) -> Option<String>`: parse, route
    notifications (no `id` → None), dispatch methods:
    `initialize`, `ping`, `tools/list`, `tools/call`;
    everything else → `-32601` (requests) / dropped
    (notifications).
  - `Ctx { workspace: PathBuf }` resolved once in `run()` via
    `current_workspace()`.
  - `tools()` returns the static two-tool definition array
    (name/title/description/inputSchema); kept as a
    `serde_json::json!` literal so the schema is reviewable.
  - `call_run(args) -> ToolResult`: validate (command present
    string, apply bool default true, timeout clamp), snapshot
    via existing `create_snapshot` + `snapshot_excludes(
    bypass=true)`, `run_capture` with the snippet split exactly
    like `resolve_command` (single string → `sh -c` via
    `run_shell_capture` to reuse program selection), apply via
    `compute_diff`/`apply_diff` on success&&apply, always drop
    the handle otherwise.
  - `call_checkpoint(args) -> ToolResult`: thin adapter over
    the checkpoint store (create/list/status/restore/drop);
    `status` returns `status_for`'s five counts as JSON text.
    Restore requires `confirm: true` (else `isError`) and never
    prompts — the quiet core has no fd-0 reads.
- `src/checkpoint.rs` refactor to a quiet core (required for
  stdout purity — the CLI's `restore_at` prints a change list
  and prompts on fd 0, both fatal on the MCP transport):
  - `restore_core(root, workspace, label) -> Result<DiffReport,
    String>`: intact-tree check + compute + apply, no printing,
    no prompting. CLI `restore_at` keeps prompt + change-list
    printing around it (behavior unchanged).
  - `status_for(root, workspace, label) -> Result<DiffReport,
    String>`: `compute_diff(base=checkpoint_tree,
    modified=workspace, diff_excludes)` — counts read as
    "changed since the checkpoint" (added = exists now, not in
    checkpoint; deleted = in checkpoint, gone now). All five
    report fields (added/modified/deleted/added_dirs/
    deleted_dirs) are surfaced, never folded.
  - `list_for`, `drop_at` become `pub(crate)`; `Meta` fields
    `pub(crate)`; `ensure_store` `pub(crate)` (MCP passes the
    store root explicitly, like the unit tests already do).
- Tests (TDD, existing gates):
  - Unit (`mcp.rs` tests): initialize negotiation (known,
    unknown, missing version), tools/list shape, ping,
    unknown method/tool errors, malformed line → None,
    oversized line → None, notification → None, param
    validation errors.
  - Integration (`tests/integration_mcp.rs`): spawn
    `dene mcp`, drive a full session over piped stdin/stdout:
    initialize → tools/list → run_in_snapshot success applies
    file change; failing command isError + file unchanged;
    checkpoint create → break file → restore (confirm true)
    → original back; restore without confirm → isError.
- Docs: README EN+ZH get an "MCP" subsection under Agent
  integration with the three client config snippets and the
  tool table; platform/limitations untouched.

## Distribution follow-ups (after v1 ships)

- Submit listings: Glama, mcp.so, Smithery (needs the README
  configs + a 30-second demo GIF; the GIF also serves the
  deferred launch assets).
- `dene init` MCP config writing (`--mcp` flag per client) as a
  fast follow if registry traction shows up.

## Left to the builder

- Exact error-message wording for param validation.
- Whether `run_in_snapshot` also accepts `argv` array in v1
  (default: no; add only if a registry review demands it).
- Line-length handling for responses (single-line JSON via
  serde_json::to_string; no pretty printing on the wire).
