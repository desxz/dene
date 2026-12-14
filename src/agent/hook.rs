//! Agent command hooks: `dene hook <agent>` for Claude Code, Codex,
//! Copilot and Cursor (JSON on stdin/stdout) plus the OpenCode plugin
//! protocol (argv in, JSON answer out).
//!
//! The hook decides whether a shell command mutates the workspace
//! and — for those — rewrites it to run inside a dene snapshot
//! (`DENE_QUIET=1 dene run --apply -- sh -c '...'`). Everything else
//! passes through untouched. The hook never blocks: any parse
//! problem or unexpected shape means "no decision" (exit 0, no
//! output), so the host's normal permission flow applies. Session
//! opt-out: `DENE_NO_HOOK=1`; Claude headless opt-in to auto-allow:
//! `DENE_HOOK_ALLOW=1`.

use std::io;
use std::io::Read as _;
use std::io::Write as _;

const WRAP_VERBS: &[&str] = &[
    "cargo",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "deno",
    "go",
    "pytest",
    "python",
    "python3",
    "node",
    "make",
    "gcc",
    "cc",
    "clang",
    "rustc",
    "gradle",
    "mvn",
    "rm",
    "mv",
    "cp",
    "mkdir",
    "touch",
    "tee",
    "patch",
    "prettier",
    "eslint",
    "ruff",
    "black",
    "isort",
    "clang-format",
    "npx",
    "uv",
    "poetry",
    "pip",
    "pip3",
    "cmake",
    "ninja",
    "gradlew",
    "xcodebuild",
    "dotnet",
    "swift",
    "bazel",
];

/// Index of the verb token in `tokens`, skipping `VAR=value`
/// assignment prefixes and wrapper utilities that pass through to
/// the real verb: `env`/`time`/`nohup`/`command` are transparent,
/// `timeout` also consumes its duration argument, and `stdbuf`
/// consumes its option tokens. Shared by segment verbs, in-place
/// detection, and substitution verbs so classification cannot
/// diverge per caller.
fn verb_index(tokens: &[&str]) -> Option<usize> {
    let mut skip_next = false;
    let mut in_stdbuf = false;
    for (i, token) in tokens.iter().enumerate() {
        if skip_next {
            skip_next = false;
            continue; // timeout's duration argument
        }
        if token.contains('=') && !token.starts_with('-') {
            continue; // VAR=value assignment prefix
        }
        match *token {
            "env" | "time" | "nohup" | "command" => continue,
            "timeout" => {
                skip_next = true;
                continue;
            }
            "stdbuf" => {
                in_stdbuf = true;
                continue;
            }
            _ if in_stdbuf && token.starts_with('-') => continue,
            _ => return Some(i),
        }
    }
    None
}

/// Path-base + quote trim shared by the verb extractors.
fn verb_base(token: &str) -> &str {
    token
        .rsplit('/')
        .next()
        .unwrap_or(token)
        .trim_matches(|c: char| c == '\'' || c == '"')
}

/// Split a shell command into naive segments and return each
/// segment's verb (leading `VAR=value` assignments skipped, paths
/// reduced to their base name).
fn segment_verbs(command: &str) -> Vec<String> {
    let mut verbs = Vec::new();
    for part in command
        .split("&&")
        .flat_map(|s| s.split("||"))
        .flat_map(|s| s.split(';'))
        .flat_map(|s| s.split('|'))
    {
        let tokens: Vec<&str> = part.split_whitespace().collect();
        if let Some(idx) = verb_index(&tokens) {
            verbs.push(verb_base(tokens[idx]).to_string());
        }
    }
    verbs
}

/// Verbs inside command substitutions (`$(…)`, backticks),
/// including heredoc bodies (unquoted heredocs expand them).
/// The first word of each substitution is classified like a
/// segment verb, so `ls $(date)` passes but `echo $(rm x)` wraps.
fn substitution_verbs(command: &str) -> Vec<String> {
    let mut verbs = Vec::new();
    let mut idx = 0;
    while idx < command.len() {
        let from = &command[idx..];
        let pos = [from.find("$("), from.find('`')]
            .into_iter()
            .flatten()
            .min();
        let Some(pos) = pos else { break };
        let start = idx + pos + if from[pos..].starts_with("$(") { 2 } else { 1 };
        let tokens: Vec<&str> = command[start..]
            .split_whitespace()
            .map(|t| t.trim_start_matches(['(', '$']))
            .collect();
        if let Some(vidx) = verb_index(&tokens) {
            let verb: String = verb_base(tokens[vidx])
                .chars()
                .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '['))
                .collect();
            if !verb.is_empty() {
                verbs.push(verb)
            }
        }
        idx = start;
    }
    verbs
}

const FIND_WRITE_FLAGS: &[&str] = &[
    "-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprintf", "-fls",
];

fn find_writes(verbs: &[String], tokens: &[&str]) -> bool {
    verbs.iter().any(|v| v == "find")
        && tokens
            .iter()
            .any(|t| FIND_WRITE_FLAGS.iter().any(|f| t.starts_with(f)))
}

fn curl_writes(verbs: &[String], tokens: &[&str]) -> bool {
    verbs.iter().any(|v| v == "curl")
        && tokens.iter().any(|t| {
            if let Some(short) = t.strip_prefix('-').filter(|s| !s.starts_with('-')) {
                short
                    .chars()
                    .any(|c| matches!(c, 'o' | 'O' | 'J' | 'T' | 'D' | 'K'))
            } else {
                [
                    "--output",
                    "--remote-name",
                    "--remote-header-name",
                    "--upload-file",
                    "--dump-header",
                    "--trace",
                    "--trace-ascii",
                    "--trace-config",
                    "--config",
                ]
                .iter()
                .any(|f| t.starts_with(f))
            }
        })
}

fn segment_has_inplace(command: &str) -> bool {
    command.split(['&', ';', '|']).any(|seg| {
        let tokens: Vec<&str> = seg.split_whitespace().collect();
        let verb = verb_index(&tokens).map(|idx| verb_base(tokens[idx]));
        match verb {
            Some("sed") => tokens
                .iter()
                .any(|t| t.starts_with("-i") || *t == "--in-place"),
            Some("perl") => tokens.iter().any(|t| t.starts_with("-pi")),
            Some("gofmt") => tokens.contains(&"-w"),
            _ => false,
        }
    })
}

/// Does the command redirect to a file? Scans outside single/double
/// quotes so `echo "a > b"` and `awk '{print ">"}'` stay read-only,
/// while attached forms (`hi>f`), `&>`, `<>` and `>>` still count.
/// `>&2` / `2>&1` descriptor duplications and `>(` process
/// substitution are skipped; an unterminated quote is treated as
/// non-redirect (the turn checkpoint remains the net).
fn has_file_redirect(command: &str) -> bool {
    let bytes = command.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match quote {
            Some(q) => {
                if c == b'\\' && q == b'"' {
                    i += 2;
                    continue;
                }
                if c == q {
                    quote = None;
                }
            }
            None => {
                if c == b'\'' || c == b'"' {
                    quote = Some(c);
                } else if c == b'\\' {
                    i += 2;
                    continue;
                } else if c == b'>' {
                    match bytes.get(i + 1) {
                        Some(b'&') | Some(b'(') => {
                            i += 2;
                            continue;
                        }
                        _ => return true,
                    }
                }
            }
        }
        i += 1;
    }
    false
}

/// Proportional mutation heuristic. Wrapping costs a snapshot
/// (plus an approval prompt on Claude), so it is reserved for
/// commands that plausibly write the workspace:
/// - never wrap `git` (dene never diffs `.git`, so a wrapped
///   commit would be lost) or `DENE_NO_HOOK=1`;
/// - process substitution passes through: `/bin/sh` is dash on
///   Linux and cannot execute it wrapped, so wrapping would
///   break working commands (turn checkpoint remains the net);
/// - wrap known mutating/build verbs, in-place edits, file
///   redirects (attached forms included), `find`/`curl` with
///   write flags, and substitutions whose inner verb writes;
/// - pass provably read-only verbs (flag-aware for `find`,
///   `curl`, `sed`, `gofmt`) and unknown verbs — unknown
///   long-tail tools in agent loops are overwhelmingly reads,
///   and wrapping all of them costs a snapshot and a prompt
///   per exotic command for coverage the turn checkpoint
///   already approximates. Fail-closed blanket wrapping was
///   tried and reverted for exactly that disproportionality.
fn should_wrap(command: &str) -> bool {
    if command.contains("DENE_NO_HOOK=1") {
        return false;
    }
    let mut verbs = segment_verbs(command);
    verbs.extend(substitution_verbs(command));
    if verbs.iter().any(|v| v == "git") {
        return false;
    }
    if command.contains("<(") || command.contains(">(") {
        return false;
    }
    if has_file_redirect(command) {
        return true;
    }
    if segment_has_inplace(command) {
        return true;
    }
    if verbs.iter().any(|v| WRAP_VERBS.contains(&v.as_str())) {
        return true;
    }
    let tokens: Vec<&str> = command.split_whitespace().collect();
    find_writes(&verbs, &tokens) || curl_writes(&verbs, &tokens)
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Transform one PreToolUse hook input. Returns the hook output JSON
/// when the command should be rewritten, None to pass through.
fn hook_transform(
    input: &serde_json::Value,
    dene_path: &str,
    permission_decision: &str,
) -> Option<serde_json::Value> {
    if input.get("tool_name").and_then(|v| v.as_str()) != Some("Bash") {
        return None;
    }
    let tool_input = input.get("tool_input")?;
    let command = tool_input.get("command")?.as_str()?;
    if !should_wrap(command) {
        return None;
    }
    let rewritten = rewritten_command(command, dene_path)?;
    let mut updated = tool_input.clone();
    updated["command"] = serde_json::Value::String(rewritten);
    Some(serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": permission_decision,
            "permissionDecisionReason": "dene: running in a CoW snapshot; failures roll back",
            "updatedInput": updated,
        }
    }))
}

fn rewritten_command(command: &str, dene_path: &str) -> Option<String> {
    should_wrap(command).then(|| {
        format!(
            "DENE_QUIET=1 {} run --apply -- sh -c {}",
            crate::agent::files::shell_word(dene_path),
            shell_single_quote(command)
        )
    })
}

/// Extract the command string from a Claude/Codex-style tool_input
/// object (snake_case payloads).
fn command_of(tool_input: &serde_json::Value) -> Option<String> {
    tool_input.get("command")?.as_str().map(str::to_string)
}

/// Copilot hook (both payload shapes):
/// - PascalCase `PreToolUse`: snake_case `tool_name`/`tool_input`
///   (object or JSON string) -> Claude-shaped `hookSpecificOutput`.
/// - camelCase `preToolUse`: `toolName`/`toolArgs` (object or JSON
///   string) -> flat `{permissionDecision, modifiedArgs}`.
///
/// Anything unrecognized passes through (None).
fn copilot_transform(input: &serde_json::Value, dene_path: &str) -> Option<serde_json::Value> {
    if let Some(tool_name) = input.get("tool_name").and_then(|v| v.as_str()) {
        if tool_name != "Bash" {
            return None;
        }
        let tool_input = parse_maybe_json(input.get("tool_input")?)?;
        let command = command_of(&tool_input)?;
        return rewritten_command(&command, dene_path).map(|rewritten| {
            let mut updated = tool_input.clone();
            updated["command"] = serde_json::Value::String(rewritten);
            serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "ask",
                    "permissionDecisionReason": "dene: running in a CoW snapshot; failures roll back",
                    "updatedInput": updated,
                }
            })
        });
    }
    let tool_name = input.get("toolName")?.as_str()?;
    if tool_name != "bash" && tool_name != "run_in_terminal" {
        return None;
    }
    let tool_args = parse_maybe_json(input.get("toolArgs")?)?;
    let command = command_of(&tool_args)?;
    rewritten_command(&command, dene_path).map(|rewritten| {
        let mut updated = tool_args.clone();
        updated["command"] = serde_json::Value::String(rewritten);
        // No permissionDecision: the host permission flow judges the
        // rewritten command. An "ask" here would hard-deny in
        // Copilot autopilot/cloud, where nobody can answer.
        serde_json::json!({
            "modifiedArgs": updated,
        })
    })
}

/// toolArgs/tool_input may be a JSON object or a JSON-encoded string.
fn parse_maybe_json(value: &serde_json::Value) -> Option<serde_json::Value> {
    match value {
        serde_json::Value::String(s) => serde_json::from_str(s).ok(),
        other => Some(other.clone()),
    }
}

/// Cursor preToolUse hook: snake_case input like Claude's, flat
/// output. Cursor accepts `ask` on preToolUse but does not enforce
/// it, so we answer `allow` with the rewritten input (Cursor still
/// applies its own permission flow to the rewritten command).
fn cursor_transform(input: &serde_json::Value, dene_path: &str) -> Option<serde_json::Value> {
    if input.get("tool_name").and_then(|v| v.as_str()) != Some("Shell") {
        return None;
    }
    let tool_input = input.get("tool_input")?;
    let command = command_of(tool_input)?;
    rewritten_command(&command, dene_path).map(|rewritten| {
        let mut updated = tool_input.clone();
        updated["command"] = serde_json::Value::String(rewritten);
        serde_json::json!({
            "permission": "allow",
            "updated_input": updated,
        })
    })
}

/// Workspace for hook-triggered checkpoints: the payload's
/// `cwd` when present, else the process working directory.
fn hook_workspace(value: &serde_json::Value) -> std::path::PathBuf {
    value
        .get("cwd")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(crate::runner::current_workspace)
}

/// Keep only label-safe characters (others become '-'),
/// truncated to `max` chars.
fn sanitize_id(s: &str, max: usize) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(max)
        .collect()
}

/// Checkpoint label for a hook session id: filesystem-safe,
/// truncated, and stable across resume so re-firing is a duplicate
/// the checkpoint store rejects (and the hook ignores).
fn session_label(session_id: &str) -> String {
    let cleaned = sanitize_id(session_id, 48);
    if cleaned.is_empty() {
        "session".to_string()
    } else {
        format!("session-{cleaned}")
    }
}

fn turn_prefix(session_id: &str) -> String {
    format!("turn-{}-", sanitize_id(session_id, 32))
}

/// Per-turn checkpoint label: session prefix + creation nanos,
/// so same-session turns order deterministically and pruning
/// can scope by prefix.
fn turn_label(session_id: &str) -> String {
    format!(
        "{}{}",
        turn_prefix(session_id),
        crate::checkpoint::now_nanos()
    )
}

fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

/// Cap on hook stdin: real payloads are small; anything bigger is
/// not a hook call we should act on (and must not be read unbounded).
const STDIN_CAP: usize = 1 << 20;

pub fn run(args: crate::cli::HookArgs) -> i32 {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    if args.agent == "opencode" {
        // OpenCode plugin protocol: the command arrives as argv;
        // answer with {"command": "..."} when rewriting, {} to pass.
        let command = args.command.join(" ");
        let answer = if env_is_one("DENE_NO_HOOK") {
            serde_json::json!({})
        } else {
            rewritten_command(&command, &exe)
                .map(|c| serde_json::json!({ "command": c }))
                .unwrap_or_else(|| serde_json::json!({}))
        };
        let _ = writeln!(io::stdout(), "{answer}");
        return 0;
    }
    if !matches!(
        args.agent.as_str(),
        "claude" | "codex" | "copilot" | "cursor"
    ) {
        return 2;
    }
    if env_is_one("DENE_NO_HOOK") {
        return 0;
    }
    let mut input = String::new();
    let _ = io::stdin()
        .take((STDIN_CAP + 1) as u64)
        .read_to_string(&mut input);
    if input.len() > STDIN_CAP {
        return 0;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&input) else {
        return 0;
    };
    // SessionStart (Claude/Codex): take a whole-workspace checkpoint
    // so the agent's own file edits this session can be rolled back
    // with `dene checkpoint restore`. Best-effort and silent: hook
    // stdout must stay clean, and a duplicate (resume) is ignored.
    if matches!(args.agent.as_str(), "claude" | "codex")
        && value.get("hook_event_name").and_then(|v| v.as_str()) == Some("SessionStart")
    {
        let session_id = value
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let label = session_label(session_id);
        let workspace = hook_workspace(&value);
        let _ = crate::checkpoint::create_for(&workspace, &label);
        return 0;
    }
    // UserPromptSubmit (Claude/Codex): checkpoint before each turn
    // so `dene undo` rolls back one turn of agent edits. Keeps the
    // newest 20 per session; the rest is pruned best-effort.
    if matches!(args.agent.as_str(), "claude" | "codex")
        && value.get("hook_event_name").and_then(|v| v.as_str()) == Some("UserPromptSubmit")
    {
        let session_id = value
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let workspace = hook_workspace(&value);
        let _ = crate::checkpoint::create_turn_checkpoint(
            &workspace,
            &turn_label(session_id),
            &turn_prefix(session_id),
        );
        return 0;
    }
    // Codex does not support permissionDecision "ask" (it marks the
    // hook failed and continues); its only rewrite path is allow +
    // updatedInput, so Codex gets "allow" while Claude gets "ask"
    // (or "allow" when DENE_HOOK_ALLOW=1 opts into headless runs).
    let transformed = match args.agent.as_str() {
        "copilot" => copilot_transform(&value, &exe),
        "cursor" => cursor_transform(&value, &exe),
        "codex" => hook_transform(&value, &exe, "allow"),
        _ => hook_transform(
            &value,
            &exe,
            if env_is_one("DENE_HOOK_ALLOW") {
                "allow"
            } else {
                "ask"
            },
        ),
    };
    if let Some(out) = transformed {
        let _ = writeln!(io::stdout(), "{out}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decision(command: &str) -> bool {
        should_wrap(command)
    }

    #[test]
    fn wraps_mutating_and_build_commands() {
        assert!(decision("cargo test"));
        assert!(decision("npm run build"));
        assert!(decision("pytest tests/auth"));
        assert!(decision("make all"));
        assert!(decision("rm -rf target"));
        assert!(decision("FOO=1 cargo build"));
        assert!(decision("/usr/bin/make install"));
        assert!(decision("cd sub && cargo test"));
        assert!(decision("sed -i 's/a/b/' f.txt"));
        assert!(decision("sed -i.bak 's/a/b/' f.txt"));
        assert!(decision("perl -pi -e 's/a/b/' f.txt"));
        assert!(decision("gofmt -w main.go"));
        assert!(decision("python3 scripts/gen.py"));
        assert!(decision("ls && cargo test"));
        assert!(decision("env FOO=1 cargo test"));
        assert!(decision("timeout 30 cargo test"));
        assert!(decision("time make"));
        assert!(decision("nohup cargo build"));
        assert!(decision("stdbuf -oL cargo build"));
        assert!(decision("npx tsc --noEmit"));
        assert!(decision("uv run pytest"));
        assert!(decision("./gradlew build"));
        assert!(decision("xcodebuild build"));
        assert!(!decision("env | grep FOO"));
        assert!(decision("printf 'x\\n' > out.txt"));
        assert!(decision("echo hi >> log.txt"));
        assert!(decision("make 2>build.log"));
        assert!(!decision("echo hi 2>&1"));
        assert!(!decision("echo hi >&2"));
        // Write-flag forms of otherwise read-only tools wrap, as
        // do attached redirects and substitutions whose inner
        // verb writes.
        assert!(decision("find . -name '*.log' -delete"));
        assert!(decision("find . -exec rm {} +"));
        assert!(decision("curl -o out.bin https://example.com/x"));
        assert!(decision("curl -sO https://example.com/x"));
        assert!(decision("curl --output=x https://example.com"));
        assert!(decision("echo hi>attached.txt"));
        assert!(decision("cat f.txt>out.txt"));
        assert!(decision("echo $(rm scratch.txt)"));
        assert!(decision("cat <<EOF\n$(rm scratch.txt)\nEOF"));
    }

    #[test]
    fn passes_readonly_flag_aware_and_unknown() {
        assert!(!decision("ls -la"));
        assert!(!decision("cat Cargo.toml"));
        assert!(!decision("git status"));
        assert!(!decision("git commit -am x"));
        assert!(!decision("make && git commit -am x"));
        assert!(!decision(""));
        assert!(!decision("gofmt main.go"));
        assert!(!decision("gofmt -l ."));
        assert!(!decision("dene run -- cargo test"));
        assert!(!decision("echo hi | grep h"));
        assert!(!decision("find . -name '*.rs'"));
        assert!(!decision("find . -type f -print"));
        assert!(!decision("curl https://example.com"));
        assert!(!decision("curl -s https://example.com | head -1"));
        assert!(!decision("sed -n '1p' f.txt"));
        assert!(!decision("ls $(date)"));
        assert!(!decision("echo `hostname`"));
        assert!(!decision("echo $(env FOO=1 date)"));
        assert!(!decision("echo $()"));
        assert!(!decision("cat <<EOF\nx\nEOF"));
        assert!(!decision("diff <(ls) <(ls)"));
        assert!(!decision("some-unknown-tool --flag"));
        assert!(!decision("terraform plan"));
        assert!(!decision("open report.html"));
        assert!(!decision("diff a.txt b.txt"));
        assert!(!decision("read answer"));
        assert!(!decision("[ -f Cargo.toml ]"));
        assert!(!decision("DENE_NO_HOOK=1 cargo test"));
    }

    #[test]
    fn turn_label_shape() {
        let label = turn_label("sess/1");
        assert!(label.starts_with("turn-sess-1-"), "{label}");
        let nanos: u128 = label.rsplit('-').next().unwrap().parse().unwrap();
        assert!(nanos > 0, "{label}");
        assert!(
            turn_label("").starts_with("turn--"),
            "empty session still labels"
        );
        assert!(
            turn_prefix("a b").starts_with("turn-a-b"),
            "prefix sanitizes"
        );
    }

    #[test]
    fn session_label_sanitizes_and_truncates() {
        assert_eq!(session_label("abc-123_X"), "session-abc-123_X");
        assert_eq!(session_label("a/b c"), "session-a-b-c");
        assert_eq!(session_label(""), "session");
        let long = session_label(&"x".repeat(100));
        assert_eq!(long.len(), "session-".len() + 48);
    }

    #[test]
    fn rewritten_command_quotes_dene_path_with_spaces() {
        assert_eq!(
            rewritten_command("cargo test", "/my dir/dene").unwrap(),
            "DENE_QUIET=1 '/my dir/dene' run --apply -- sh -c 'cargo test'"
        );
        assert_eq!(
            rewritten_command("cargo test", "dene").unwrap(),
            "DENE_QUIET=1 dene run --apply -- sh -c 'cargo test'"
        );
    }

    #[test]
    fn transform_rewrites_bash_and_preserves_fields() {
        let input = json!({
            "session_id": "s1",
            "tool_name": "Bash",
            "tool_input": {"command": "cargo test", "description": "run tests", "timeout": 120000}
        });
        let out = hook_transform(&input, "/usr/local/bin/dene", "ask").expect("should rewrite");
        let updated = &out["hookSpecificOutput"]["updatedInput"];
        assert_eq!(updated["description"], "run tests");
        assert_eq!(updated["timeout"], 120000);
        assert_eq!(
            updated["command"],
            "DENE_QUIET=1 /usr/local/bin/dene run --apply -- sh -c 'cargo test'"
        );
        assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "ask");
    }

    #[test]
    fn transform_quotes_single_quotes_in_command() {
        let input =
            json!({"tool_name": "Bash", "tool_input": {"command": "cargo test -- --grep 'auth'"}});
        let out = hook_transform(&input, "dene", "ask").unwrap();
        let cmd = out["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap();
        assert_eq!(
            cmd,
            "DENE_QUIET=1 dene run --apply -- sh -c 'cargo test -- --grep '\\''auth'\\'''"
        );
    }

    #[test]
    fn copilot_and_cursor_transforms() {
        // PascalCase (VS Code style, snake_case payload).
        let pascal = json!({"tool_name": "Bash", "tool_input": {"command": "cargo test"}});
        let out = copilot_transform(&pascal, "dene").unwrap();
        assert_eq!(
            out["hookSpecificOutput"]["updatedInput"]["command"],
            "DENE_QUIET=1 dene run --apply -- sh -c 'cargo test'"
        );
        // tool_input as JSON string.
        let pascal_str =
            json!({"tool_name": "Bash", "tool_input": "{\"command\": \"cargo test\"}"});
        assert!(copilot_transform(&pascal_str, "dene").is_some());
        // camelCase with toolArgs object.
        let camel =
            json!({"toolName": "bash", "toolArgs": {"command": "cargo test", "description": "d"}});
        let out = copilot_transform(&camel, "dene").unwrap();
        assert_eq!(out["modifiedArgs"]["description"], "d");
        assert!(
            out["modifiedArgs"]["command"]
                .as_str()
                .unwrap()
                .contains("run --apply")
        );
        // No permissionDecision: Copilot's normal permission flow
        // judges the rewritten command (an "ask" would hard-deny
        // in autopilot/cloud where nobody can answer).
        assert!(out.get("permissionDecision").is_none());
        // camelCase with toolArgs JSON string + run_in_terminal.
        let camel_str =
            json!({"toolName": "run_in_terminal", "toolArgs": "{\"command\": \"cargo test\"}"});
        assert!(copilot_transform(&camel_str, "dene").is_some());
        // Non-bash tools pass through in both shapes.
        assert!(
            copilot_transform(
                &json!({"tool_name": "Read", "tool_input": {"command": "cargo test"}}),
                "dene"
            )
            .is_none()
        );
        assert!(
            copilot_transform(
                &json!({"toolName": "view", "toolArgs": {"command": "cargo test"}}),
                "dene"
            )
            .is_none()
        );
        assert!(
            copilot_transform(&json!({"toolName": "bash", "toolArgs": "not json"}), "dene")
                .is_none()
        );
        assert!(copilot_transform(&json!({}), "dene").is_none());

        // Cursor: Shell only, flat output.
        let cur = json!({"tool_name": "Shell", "tool_input": {"command": "cargo test", "working_directory": "/w"}});
        let out = cursor_transform(&cur, "dene").unwrap();
        assert_eq!(out["permission"], "allow");
        assert_eq!(out["updated_input"]["working_directory"], "/w");
        assert!(
            cursor_transform(
                &json!({"tool_name": "Read", "tool_input": {"command": "cargo test"}}),
                "dene"
            )
            .is_none()
        );
        assert!(
            cursor_transform(&json!({"tool_name": "Shell", "tool_input": {}}), "dene").is_none()
        );
    }

    #[test]
    fn transform_passes_non_bash_and_malformed() {
        assert!(
            hook_transform(
                &json!({"tool_name": "Read", "tool_input": {"file_path": "x"}}),
                "dene",
                "ask"
            )
            .is_none()
        );
        assert!(
            hook_transform(
                &json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
                "dene",
                "ask"
            )
            .is_none()
        );
        assert!(
            hook_transform(
                &json!({"tool_name": "Bash", "tool_input": {}}),
                "dene",
                "ask"
            )
            .is_none()
        );
        assert!(
            hook_transform(
                &json!({"tool_name": "Bash", "tool_input": {"command": 42}}),
                "dene",
                "ask"
            )
            .is_none()
        );
        assert!(hook_transform(&json!({}), "dene", "ask").is_none());
    }

    #[test]
    fn wrappers_do_not_hide_inplace_or_substitution_verbs() {
        // env assignments / time / stdbuf before an in-place edit:
        // the real verb is sed in every case.
        assert!(decision("env FOO=1 sed -i s/a/b/ f"));
        assert!(decision("time sed -i s/a/b/ f"));
        assert!(decision("stdbuf -oL sed -i s/a/b/ f"));
        assert!(decision("timeout 5 sed -i s/a/b/ f"));
        assert!(decision("nohup perl -pi -e s/a/b/ f"));
        // Wrappers inside substitutions expose the real verb too.
        assert!(decision("echo $(timeout 5 rm x)"));
        assert!(decision("echo $(stdbuf -oL rm x)"));
        assert!(decision("echo $(env rm x)"));
        // Read-only forms still pass.
        assert!(!decision("env FOO=1 ls"));
        assert!(!decision("timeout 5 ls"));
        assert!(!decision("stdbuf -oL cat f"));
        assert!(!decision("echo $(timeout 5 ls)"));
        assert!(!decision("sed -n 1p f"));
    }

    #[test]
    fn redirect_detection_is_quote_aware() {
        assert!(!has_file_redirect("echo \"a > b\""));
        assert!(!has_file_redirect("echo '>'"));
        assert!(!has_file_redirect("echo hi >&2"));
        assert!(!has_file_redirect("echo hi 2>&1"));
        assert!(!has_file_redirect("cat <<EOF\nx\nEOF"));
        assert!(!has_file_redirect("echo \"unterminated > f"));
        assert!(!has_file_redirect("echo \"a \\\"> b\""));
        assert!(has_file_redirect("echo a > f"));
        assert!(has_file_redirect("echo a>f"));
        assert!(has_file_redirect("echo a >> f"));
        assert!(has_file_redirect("echo a &> f"));
        assert!(has_file_redirect("cat f <> g"));
        assert!(has_file_redirect("2>build.log"));
        assert!(has_file_redirect("echo a\\ > f"));
        assert!(!has_file_redirect("echo \\> f"));
        assert!(has_file_redirect("tee >(cat) > out"));
        assert!(!decision("echo \"a > b\""));
        assert!(!decision("awk '{print \">\"}' f"));
        assert!(decision("echo \"quoted\" > f"));
    }
}
