//! `dene init`: install agent instructions (and optionally the
//! Claude Code PreToolUse hook) into an agent's config files.
//!
//! Modelled on how tools like rtk ship agent integration: a native
//! binary hook for agents that support rewrites, marked instruction
//! blocks (idempotent append/remove) for rules-file agents. Existing
//! user content in every touched file is preserved; settings.json is
//! backed up to settings.json.bak before modification.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::cli::InitArgs;
use crate::runner::{current_workspace, report_error};
use crate::ui;

const MARKER_START: &str = "<!-- dene:agent -->";
const MARKER_END: &str = "<!-- /dene:agent -->";

const SNIPPET: &str = "<!-- dene:agent -->\n\
## dene: run mutating commands in a snapshot\n\n\
Wrap commands that modify files (codegen, migrations, formatters,\n\
builds that write into the tree) so failures never touch the real\n\
workspace:\n\n\
  dene run --apply -- <command>\n\n\
- Success applies the diff atomically; failure leaves the tree\n\
  untouched and preserves the command's exit code.\n\
- Flaky tests: `dene hammer -n 30 -j 8 -- <test command>` runs\n\
  pristine parallel snapshots; exit 1 + FLAKY DETECTED means flaky.\n\
- Local CI: `dene ci <workflow.yml>` checkpoints every step and\n\
  offers rollback/retry on failure.\n\
- Machine-readable reports: add `--json` (single-line JSON,\n\
  schema_version 1) instead of parsing human output.\n\
- Git commands are never wrapped by dene hooks: .git is excluded\n\
  from snapshot diffs, so a wrapped commit would be lost.\n\
<!-- /dene:agent -->\n";

const CURSOR_FRONTMATTER: &str = "---\ndescription: Run file-mutating commands inside a dene snapshot\nalwaysApply: true\n---\n\n";

#[derive(Clone, Copy, PartialEq)]
enum Agent {
    Claude,
    Codex,
    Copilot,
    Cursor,
}

impl Agent {
    fn name(&self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Copilot => "Copilot",
            Agent::Cursor => "Cursor",
        }
    }
    fn all() -> [Agent; 4] {
        [Agent::Claude, Agent::Codex, Agent::Copilot, Agent::Cursor]
    }
}

fn instructions_path(
    agent: Agent,
    global: bool,
    cwd: &Path,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    match agent {
        Agent::Claude => {
            if global {
                let home = home.ok_or("HOME is not set; cannot resolve ~/.claude")?;
                Ok(home.join(".claude/CLAUDE.md"))
            } else {
                Ok(cwd.join("CLAUDE.md"))
            }
        }
        Agent::Codex => {
            if global {
                let home = home.ok_or("HOME is not set; cannot resolve ~/.codex")?;
                Ok(home.join(".codex/AGENTS.md"))
            } else {
                Ok(cwd.join("AGENTS.md"))
            }
        }
        Agent::Copilot => {
            if global {
                Err("copilot target is project-scoped only".to_string())
            } else {
                Ok(cwd.join(".github/muse-instructions.md"))
            }
        }
        Agent::Cursor => {
            if global {
                Err("cursor target is project-scoped only".to_string())
            } else {
                Ok(cwd.join(".cursor/rules/dene.mdc"))
            }
        }
    }
}

fn settings_path(global: bool, cwd: &Path, home: Option<&Path>) -> Result<PathBuf, String> {
    if global {
        let home = home.ok_or("HOME is not set; cannot resolve ~/.claude/settings.json")?;
        Ok(home.join(".claude/settings.json"))
    } else {
        Ok(cwd.join(".claude/settings.json"))
    }
}

fn append_snippet(content: &str) -> String {
    if content.contains(MARKER_START) {
        return content.to_string();
    }
    let mut out = content.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(SNIPPET);
    out
}

fn remove_snippet(content: &str) -> String {
    let Some(start) = content.find(MARKER_START) else {
        return content.to_string();
    };
    let Some(end_rel) = content[start..].find(MARKER_END) else {
        return content.to_string();
    };
    let end = start + end_rel + MARKER_END.len();
    let mut out = String::with_capacity(content.len());
    out.push_str(&content[..start]);
    out.push_str(&content[end..]);
    let trimmed = out.trim_end();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    }
}

fn is_effectively_empty(agent: Agent, content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.is_empty() || (agent == Agent::Cursor && trimmed == CURSOR_FRONTMATTER.trim())
}

fn hook_entry(command: &str) -> Value {
    serde_json::json!({
        "matcher": "Bash",
        "hooks": [{
            "type": "command",
            "command": command,
            "args": ["hook", "claude"],
        }],
    })
}

/// Does this PreToolUse group contain a dene hook registration?
/// Matching is by argv (`hook claude`) only, never by binary path:
/// reinstalling from a different dene location must replace the old
/// registration instead of duplicating or stranding it.
fn entry_matches(entry: &Value) -> bool {
    let Some(hooks) = entry.get("hooks").and_then(|h| h.as_array()) else {
        return false;
    };
    hooks
        .iter()
        .any(|h| h.get("args") == Some(&serde_json::json!(["hook", "claude"])))
}

fn entry_matches_exact(entry: &Value, exe: &Path) -> bool {
    let Some(hooks) = entry.get("hooks").and_then(|h| h.as_array()) else {
        return false;
    };
    let exe_str = exe.display().to_string();
    hooks.iter().any(|h| {
        h.get("args") == Some(&serde_json::json!(["hook", "claude"]))
            && h.get("command").and_then(|c| c.as_str()) == Some(exe_str.as_str())
    })
}

fn settings_hook_present(root: &Value) -> bool {
    root.get("hooks")
        .and_then(|h| h.get("PreToolUse"))
        .and_then(|a| a.as_array())
        .is_some_and(|arr| arr.iter().any(entry_matches))
}

fn settings_hook_present_exact(root: &Value, exe: &Path) -> bool {
    root.get("hooks")
        .and_then(|h| h.get("PreToolUse"))
        .and_then(|a| a.as_array())
        .is_some_and(|arr| arr.iter().any(|entry| entry_matches_exact(entry, exe)))
}

fn parse_settings(content: &str) -> Result<Value, String> {
    if content.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    let value: Value = serde_json::from_str(content)
        .map_err(|e| format!("settings.json is not valid JSON: {e}"))?;
    if value.as_object().is_none() {
        return Err("settings.json is not a JSON object".to_string());
    }
    Ok(value)
}

fn merge_hook_settings(content: &str, exe: &Path, global: bool) -> Result<String, String> {
    let mut root = parse_settings(content)?;
    if settings_hook_present_exact(&root, exe) {
        return Ok(content.to_string());
    }
    let obj = root.as_object_mut().expect("checked by parse_settings");
    let hooks = obj.entry("hooks").or_insert_with(|| serde_json::json!({}));
    let hooks_obj = hooks
        .as_object_mut()
        .ok_or("settings.json hooks is not an object")?;
    let pre = hooks_obj
        .entry("PreToolUse")
        .or_insert_with(|| serde_json::json!([]));
    let arr = pre
        .as_array_mut()
        .ok_or("settings.json hooks.PreToolUse is not an array")?;
    // Replace any previous dene registration (possibly from a
    // different binary path) instead of duplicating it.
    arr.retain(|entry| !entry_matches(entry));
    let command = if global {
        exe.display().to_string()
    } else {
        "dene".to_string()
    };
    arr.push(hook_entry(&command));
    Ok(serde_json::to_string_pretty(&root).unwrap() + "\n")
}

fn remove_hook_settings(content: &str) -> Result<String, String> {
    let mut root = parse_settings(content)?;
    if !settings_hook_present(&root) {
        return Ok(content.to_string());
    }
    let mut hooks = root
        .get("hooks")
        .and_then(|h| h.as_object())
        .cloned()
        .unwrap_or_default();
    let pre_empty = hooks
        .get_mut("PreToolUse")
        .and_then(|a| a.as_array_mut())
        .map(|arr| {
            arr.retain(|entry| !entry_matches(entry));
            arr.retain(|entry| {
                entry
                    .get("hooks")
                    .and_then(|h| h.as_array())
                    .is_some_and(|h| !h.is_empty())
            });
            arr.is_empty()
        })
        .unwrap_or(false);
    if pre_empty {
        hooks.remove("PreToolUse");
    }
    let obj = root.as_object_mut().expect("checked by parse_settings");
    if hooks.is_empty() {
        obj.remove("hooks");
    } else {
        obj.insert("hooks".to_string(), Value::Object(hooks));
    }
    Ok(serde_json::to_string_pretty(&root).unwrap() + "\n")
}

fn write_settings(path: &Path, old: &str, new: &str) -> Result<(), String> {
    let backup = path.with_file_name("settings.json.bak");
    let _ = path.exists().then(|| fs::write(&backup, old));
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    fs::write(path, new).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn read_existing(path: &Path) -> Result<(String, bool), String> {
    match fs::read_to_string(path) {
        Ok(content) => Ok((content, true)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((String::new(), false)),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

fn write_instructions(path: &Path, content: &str) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    fs::write(path, content).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn show_one(agent: Agent, global: bool, cwd: &Path, home: Option<&Path>) {
    match instructions_path(agent, global, cwd, home) {
        Ok(path) => {
            let installed = fs::read_to_string(&path)
                .map(|c| c.contains(MARKER_START))
                .unwrap_or(false);
            println!(
                "{}: {} ({})",
                agent.name(),
                if installed {
                    "installed"
                } else {
                    "not installed"
                },
                path.display()
            );
            if agent == Agent::Claude {
                let hook = settings_path(global, cwd, home)
                    .ok()
                    .and_then(|sp| fs::read_to_string(&sp).ok())
                    .and_then(|c| serde_json::from_str::<Value>(&c).ok())
                    .is_some_and(|v| settings_hook_present(&v));
                println!(
                    "  hook: {}",
                    if hook { "installed" } else { "not installed" }
                );
            }
        }
        Err(msg) => println!("{}: unavailable ({msg})", agent.name()),
    }
}

fn install_or_remove(agent: Agent, args: &InitArgs, cwd: &Path, home: Option<&Path>) -> i32 {
    // Resolve the Claude settings path once, up front, when the hook
    // is involved — a missing HOME is reported before anything writes.
    let spath: Option<PathBuf> = if agent == Agent::Claude && (args.hook || args.uninstall) {
        match settings_path(args.global, cwd, home) {
            Ok(p) => Some(p),
            Err(m) => return report_error("init", false, 1, m),
        }
    } else {
        None
    };
    let path = match instructions_path(agent, args.global, cwd, home) {
        Ok(p) => p,
        Err(m) => return report_error("init", false, 1, m),
    };
    let (existing, existed) = match read_existing(&path) {
        Ok(v) => v,
        Err(m) => return report_error("init", false, 1, m),
    };
    if args.uninstall {
        let new = remove_snippet(&existing);
        if !existed {
            println!(
                "dene: no {} instructions found at {}",
                agent.name(),
                path.display()
            );
        } else if is_effectively_empty(agent, &new) {
            let _ = fs::remove_file(&path);
            println!(
                "{} dene: removed {} instructions from {}",
                ui::green("✔"),
                agent.name(),
                path.display()
            );
        } else {
            if let Err(m) = write_instructions(&path, &new) {
                return report_error("init", false, 1, m);
            }
            println!(
                "{} dene: removed {} instructions from {}",
                ui::green("✔"),
                agent.name(),
                path.display()
            );
        }
        if let Some(spath) = &spath {
            remove_claude_hook(spath);
        }
        return 0;
    }

    let base = if agent == Agent::Cursor && !existed {
        CURSOR_FRONTMATTER.to_string()
    } else {
        existing.clone()
    };
    let new = append_snippet(&base);
    if existed && new == existing {
        println!(
            "dene: {} instructions already installed in {}",
            agent.name(),
            path.display()
        );
    } else {
        if let Err(m) = write_instructions(&path, &new) {
            return report_error("init", false, 1, m);
        }
        println!(
            "{} dene: installed {} instructions in {}",
            ui::green("✔"),
            agent.name(),
            path.display()
        );
    }
    if agent == Agent::Claude && args.hook {
        return install_claude_hook(
            spath.as_deref().expect("resolved above for --hook"),
            args.global,
        );
    }
    0
}

fn install_claude_hook(spath: &Path, global: bool) -> i32 {
    let (existing, _existed) = match read_existing(spath) {
        Ok(v) => v,
        Err(m) => return report_error("init", false, 1, m),
    };
    let exe = std::env::current_exe().unwrap_or_default();
    let merged = match merge_hook_settings(&existing, &exe, global) {
        Ok(m) => m,
        Err(m) => return report_error("init", false, 1, m),
    };
    if merged == existing {
        println!(
            "dene: Claude hook already registered in {}",
            spath.display()
        );
        return 0;
    }
    match write_settings(spath, &existing, &merged) {
        Ok(()) => {
            println!(
                "{} dene: Claude hook registered in {}",
                ui::green("✔"),
                spath.display()
            );
            0
        }
        Err(m) => report_error("init", false, 1, m),
    }
}

fn remove_claude_hook(spath: &Path) {
    let Ok((existing, existed)) = read_existing(spath) else {
        return;
    };
    if !existed {
        return;
    }
    let Ok(cleaned) = remove_hook_settings(&existing) else {
        return;
    };
    (cleaned != existing).then(|| {
        let _ = write_settings(spath, &existing, &cleaned);
        println!(
            "{} dene: Claude hook removed from {}",
            ui::green("✔"),
            spath.display()
        );
    });
}

pub fn run(args: InitArgs) -> i32 {
    let cwd = current_workspace();
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let home_ref = home.as_deref();
    let xdg = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty());

    let mut agents: Vec<Agent> = Vec::new();
    if args.claude {
        agents.push(Agent::Claude);
    }
    if args.codex {
        agents.push(Agent::Codex);
    }
    if args.copilot {
        agents.push(Agent::Copilot);
    }
    if args.cursor {
        agents.push(Agent::Cursor);
    }

    if args.show {
        let shown: &[Agent] = if agents.is_empty() {
            &Agent::all()
        } else {
            &agents
        };
        for agent in shown {
            show_one(*agent, args.global, &cwd, home_ref);
        }
        if args.opencode || agents.is_empty() {
            crate::agent::opencode::show(args.global, &cwd, home_ref, xdg.as_deref());
        }
        return 0;
    }

    if agents.is_empty() && !args.opencode {
        return report_error(
            "init",
            false,
            2,
            "specify at least one agent: --claude, --codex, --copilot, --cursor or --opencode (or use --show)",
        );
    }
    if args.hook && !args.claude {
        return report_error("init", false, 2, "--hook is only supported with --claude");
    }
    if args.global
        && !args.opencode
        && agents
            .iter()
            .all(|a| matches!(a, Agent::Copilot | Agent::Cursor))
    {
        return report_error(
            "init",
            false,
            2,
            "--global is only supported for --claude and --codex",
        );
    }

    for agent in &agents {
        let code = install_or_remove(*agent, &args, &cwd, home_ref);
        if code != 0 {
            return code;
        }
    }
    if args.opencode {
        let code = if args.uninstall {
            crate::agent::opencode::uninstall(args.global, &cwd, home_ref, xdg.as_deref())
        } else {
            crate::agent::opencode::install(args.global, &cwd, home_ref, xdg.as_deref())
        };
        if code != 0 {
            return code;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_append_is_idempotent_and_preserves_content() {
        assert_eq!(append_snippet(""), SNIPPET);
        let with_text = append_snippet("# Mine\n");
        assert!(with_text.starts_with("# Mine\n\n"));
        assert_eq!(append_snippet(&with_text), with_text);
        let no_newline = append_snippet("# Mine");
        assert!(no_newline.starts_with("# Mine\n\n"));
    }

    #[test]
    fn snippet_removal_roundtrips() {
        let original = "# Mine\n\nkeep this\n";
        let installed = append_snippet(original);
        assert_eq!(remove_snippet(&installed), original);
        assert_eq!(remove_snippet("no markers here\n"), "no markers here\n");
        let only = append_snippet("");
        assert_eq!(remove_snippet(&only), "");
        // Unterminated marker: untouched.
        let broken = "<!-- dene:agent -->\nforever\n";
        assert_eq!(remove_snippet(broken), broken);
    }

    #[test]
    fn merge_and_remove_hook_settings() {
        let exe = Path::new("/usr/local/bin/dene");
        let merged = merge_hook_settings("", exe, true).unwrap();
        assert!(settings_hook_present(
            &serde_json::from_str::<Value>(&merged).unwrap()
        ));
        // Idempotent: merging again returns the input unchanged.
        assert_eq!(merge_hook_settings(&merged, exe, true).unwrap(), merged);
        // Existing settings preserved.
        let existing = r#"{"model": "opus", "hooks": {"Stop": [{"matcher": "", "hooks": [{"type": "command", "command": "echo stop"}]}]}}"#;
        let merged2 = merge_hook_settings(existing, exe, true).unwrap();
        let v: Value = serde_json::from_str(&merged2).unwrap();
        assert_eq!(v["model"], "opus");
        assert!(v["hooks"]["Stop"].as_array().is_some());
        // Removal restores the pre-hook shape minus our entry.
        let removed = remove_hook_settings(&merged2).unwrap();
        let rv: Value = serde_json::from_str(&removed).unwrap();
        assert!(!settings_hook_present(&rv));
        assert_eq!(rv["model"], "opus");
        assert!(rv["hooks"]["Stop"].as_array().is_some());
        // Removing when absent is a no-op.
        assert_eq!(remove_hook_settings(existing).unwrap(), existing);
        // Entries without a hooks array are preserved, ours appended.
        let bare = merge_hook_settings(r#"{"hooks": {"PreToolUse": [{}]}}"#, exe, true).unwrap();
        let bv: Value = serde_json::from_str(&bare).unwrap();
        assert_eq!(bv["hooks"]["PreToolUse"].as_array().unwrap().len(), 2);
        // Removal keeps sibling entries (second retain pass evaluates).
        let sibling = r#"{"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "/usr/local/bin/dene", "args": ["hook", "claude"]}]}, {"matcher": "Bash", "hooks": [{"type": "command", "command": "other"}]}]}}"#;
        let cleaned = remove_hook_settings(sibling).unwrap();
        let cv: Value = serde_json::from_str(&cleaned).unwrap();
        let arr = cv["hooks"]["PreToolUse"].as_array().unwrap().clone();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["hooks"][0]["command"], "other");
    }

    #[test]
    fn merge_replaces_stale_registration_and_scopes_command() {
        let exe_a = Path::new("/opt/a/dene");
        let exe_b = Path::new("/opt/b/dene");
        let first = merge_hook_settings("", exe_a, true).unwrap();
        let second = merge_hook_settings(&first, exe_b, true).unwrap();
        let v: Value = serde_json::from_str(&second).unwrap();
        let arr = v["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(arr.len(), 1, "stale registration replaced, not duplicated");
        assert_eq!(arr[0]["hooks"][0]["command"], "/opt/b/dene");
        // Same exe again: byte-identical (idempotent).
        assert_eq!(merge_hook_settings(&second, exe_b, true).unwrap(), second);
        // Project scope installs a PATH-relative command (portable in repos).
        let proj = merge_hook_settings("", exe_a, false).unwrap();
        let pv: Value = serde_json::from_str(&proj).unwrap();
        assert_eq!(pv["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "dene");
    }

    #[test]
    fn merge_hook_settings_rejects_bad_shapes() {
        let exe = Path::new("/usr/local/bin/dene");
        assert!(merge_hook_settings("not json", exe, true).is_err());
        assert!(merge_hook_settings("[1,2]", exe, true).is_err());
        assert!(merge_hook_settings(r#"{"hooks": 42}"#, exe, true).is_err());
        assert!(merge_hook_settings(r#"{"hooks": {"PreToolUse": 42}}"#, exe, true).is_err());
        assert!(remove_hook_settings("not json").is_err());
    }

    #[test]
    fn instructions_paths_per_agent_and_scope() {
        let cwd = Path::new("/work/proj");
        let home = Path::new("/home/u");
        assert_eq!(
            instructions_path(Agent::Claude, false, cwd, Some(home)).unwrap(),
            Path::new("/work/proj/CLAUDE.md")
        );
        assert_eq!(
            instructions_path(Agent::Claude, true, cwd, Some(home)).unwrap(),
            Path::new("/home/u/.claude/CLAUDE.md")
        );
        assert_eq!(
            instructions_path(Agent::Codex, true, cwd, Some(home)).unwrap(),
            Path::new("/home/u/.codex/AGENTS.md")
        );
        assert_eq!(
            instructions_path(Agent::Copilot, false, cwd, Some(home)).unwrap(),
            Path::new("/work/proj/.github/muse-instructions.md")
        );
        assert_eq!(
            instructions_path(Agent::Cursor, false, cwd, Some(home)).unwrap(),
            Path::new("/work/proj/.cursor/rules/dene.mdc")
        );
        assert!(instructions_path(Agent::Copilot, true, cwd, Some(home)).is_err());
        assert!(instructions_path(Agent::Cursor, true, cwd, Some(home)).is_err());
        assert!(instructions_path(Agent::Claude, true, cwd, None).is_err());
        assert_eq!(
            settings_path(false, cwd, Some(home)).unwrap(),
            Path::new("/work/proj/.claude/settings.json")
        );
        assert_eq!(
            settings_path(true, cwd, Some(home)).unwrap(),
            Path::new("/home/u/.claude/settings.json")
        );
        assert!(settings_path(true, cwd, None).is_err());
    }

    #[test]
    fn effectively_empty_detects_cursor_frontmatter() {
        assert!(is_effectively_empty(Agent::Claude, ""));
        assert!(is_effectively_empty(Agent::Claude, "  \n"));
        assert!(is_effectively_empty(Agent::Cursor, CURSOR_FRONTMATTER));
        assert!(!is_effectively_empty(Agent::Cursor, "text"));
    }
}
