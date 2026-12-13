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
fn hook_transform(input: &serde_json::Value, dene_path: &str) -> Option<serde_json::Value> {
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
            "permissionDecision": "ask",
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
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&input)
        && let Some(out) = hook_transform(&value, &exe)
    {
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
        let out = hook_transform(&input, "/usr/local/bin/dene").expect("should rewrite");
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
        let out = hook_transform(&input, "dene").unwrap();
        let cmd = out["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap();
        assert_eq!(
            cmd,
            "DENE_QUIET=1 dene run --apply -- sh -c 'cargo test -- --grep '\\''auth'\\'''"
        );
    }

    #[test]
    fn transform_passes_non_bash_and_malformed() {
        assert!(
            hook_transform(
                &json!({"tool_name": "Read", "tool_input": {"file_path": "x"}}),
                "dene"
            )
            .is_none()
        );
        assert!(
            hook_transform(
                &json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
                "dene"
            )
            .is_none()
        );
        assert!(hook_transform(&json!({"tool_name": "Bash", "tool_input": {}}), "dene").is_none());
        assert!(
            hook_transform(
                &json!({"tool_name": "Bash", "tool_input": {"command": 42}}),
                "dene"
            )
            .is_none()
        );
        assert!(hook_transform(&json!({}), "dene").is_none());
    }
}
