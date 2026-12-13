//! Claude Code PreToolUse hook: `dene hook claude`.
//!
//! Reads the hook JSON on stdin, decides whether the Bash command
//! mutates the workspace, and — for those — rewrites it to run inside
//! a dene snapshot (`DENE_QUIET=1 dene run --apply -- sh -c '...'`).
//! Everything else passes through untouched. The hook never blocks:
//! any parse problem or unexpected shape means "no decision" (exit 0,
//! no output), so Claude's normal permission flow applies.

use std::io;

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
    "terraform",
    "ansible",
    "rm",
    "mv",
    "cp",
    "mkdir",
    "touch",
    "tee",
    "install",
    "patch",
    "dd",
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

const PASS_VERBS: &[&str] = &[
    "ls", "cat", "echo", "pwd", "head", "tail", "wc", "file", "stat", "grep", "rg", "fd", "which",
    "type", "env", "printenv", "date", "whoami", "hostname", "uname", "ps", "df", "du", "tree",
    "jq", "yq", "curl", "cd", "export", "true", "false", "test", "open", "code", "dene", "find",
    "kill", "jobs", "history",
];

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
        let mut skip_next = false;
        let mut in_stdbuf = false;
        for token in part.split_whitespace() {
            if skip_next {
                skip_next = false;
                continue; // timeout's duration argument
            }
            if token.contains('=') && !token.starts_with('-') {
                continue; // VAR=value assignment prefix
            }
            match token {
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
                _ => {}
            }
            let base = token.rsplit('/').next().unwrap_or(token);
            verbs.push(
                base.trim_matches(|c: char| c == '\'' || c == '"')
                    .to_string(),
            );
            break;
        }
    }
    verbs
}

fn segment_has_inplace(command: &str) -> bool {
    command.split(['&', ';', '|']).any(|seg| {
        let tokens: Vec<&str> = seg.split_whitespace().collect();
        let verb = tokens.iter().find(|t| !t.contains('=')).map(|t| {
            t.rsplit('/')
                .next()
                .unwrap_or(t)
                .trim_matches(|c: char| c == '\'' || c == '"')
        });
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

/// Conservative mutation heuristic: wrap when any segment is a known
/// mutating/build verb (or an in-place edit), never wrap git,
/// substitutions, heredocs or process substitution (their quoting
/// semantics are too easy to get wrong), and never wrap read-only
/// or unknown commands.
/// Is this whitespace token a redirection to a file (`>`, `>>`,
/// `2>file`)? Descriptor duplications (`2>&1`, `>&2`) are not.
fn is_file_redirect(token: &str) -> bool {
    let Some(gt) = token.find('>') else {
        return false;
    };
    let (prefix, rest) = token.split_at(gt);
    prefix.bytes().all(|b| b.is_ascii_digit()) && !rest.starts_with(">&")
}

fn should_wrap(command: &str) -> bool {
    if command.contains("DENE_NO_HOOK=1") {
        return false;
    }
    if command.contains("$(")
        || command.contains('`')
        || command.contains("<<")
        || command.contains("<(")
        || command.contains(">(")
    {
        return false;
    }
    let verbs = segment_verbs(command);
    if verbs.iter().any(|v| v == "git") {
        return false;
    }
    if command.split_whitespace().any(is_file_redirect) {
        return true;
    }
    if verbs.iter().any(|v| WRAP_VERBS.contains(&v.as_str())) {
        return true;
    }
    if verbs.iter().all(|v| PASS_VERBS.contains(&v.as_str())) {
        return false;
    }
    segment_has_inplace(command)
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
            dene_path,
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
        serde_json::json!({
            "permissionDecision": "ask",
            "permissionDecisionReason": "dene: running in a CoW snapshot; failures roll back",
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

pub fn run(args: crate::cli::HookArgs) -> i32 {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    if args.agent == "opencode" {
        // OpenCode plugin protocol: the command arrives as one argv
        // element (after an optional --agent <name>); answer with
        // {"command": "..."} when rewriting, {} to pass through.
        let command = args.command.join(" ");
        let answer = rewritten_command(&command, &exe)
            .map(|c| serde_json::json!({ "command": c }))
            .unwrap_or_else(|| serde_json::json!({}));
        println!("{answer}");
        return 0;
    }
    let input = io::read_to_string(io::stdin()).unwrap_or_default();
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&input) else {
        return 0;
    };
    // Codex does not support permissionDecision "ask" (it marks the
    // hook failed and continues); its only rewrite path is allow +
    // updatedInput, so Codex gets "allow" while Claude gets "ask".
    let transformed = match args.agent.as_str() {
        "copilot" => copilot_transform(&value, &exe),
        "cursor" => cursor_transform(&value, &exe),
        "codex" => hook_transform(&value, &exe, "allow"),
        _ => hook_transform(&value, &exe, "ask"),
    };
    if let Some(out) = transformed {
        println!("{out}");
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
    }

    #[test]
    fn passes_readonly_git_and_unknown() {
        assert!(!decision("ls -la"));
        assert!(!decision("cat Cargo.toml"));
        assert!(!decision("git status"));
        assert!(!decision("git commit -am x"));
        assert!(!decision("make && git commit -am x"));
        assert!(!decision("ls $(date)"));
        assert!(!decision("echo `hostname`"));
        assert!(!decision("cat <<EOF\nx\nEOF"));
        assert!(!decision("diff <(ls) <(ls)"));
        assert!(!decision("some-unknown-tool --flag"));
        assert!(!decision(""));
        assert!(!decision("sed -n '1p' f.txt"));
        assert!(!decision("gofmt main.go"));
        assert!(!decision("dene run -- cargo test"));
        assert!(!decision("echo hi | grep h"));
        assert!(!decision("curl https://example.com"));
        assert!(!decision("DENE_NO_HOOK=1 cargo test"));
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
}
