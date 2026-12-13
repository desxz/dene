//! Claude Code integration: PreToolUse hook registration in
//! settings.json (exec form, backed up, idempotent, replaced —
//! never duplicated — when the binary path changes).

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::agent::files;
use crate::runner::report_error;
use crate::ui;

pub(crate) fn settings_path(
    global: bool,
    cwd: &Path,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    if global {
        let home = home.ok_or("HOME is not set; cannot resolve ~/.claude/settings.json")?;
        Ok(home.join(".claude/settings.json"))
    } else {
        Ok(cwd.join(".claude/settings.json"))
    }
}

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

pub(crate) fn settings_hook_present(root: &Value) -> bool {
    files::group_has(root, "PreToolUse", &entry_matches)
        || files::group_has(root, "SessionStart", &entry_matches)
        || files::group_has(root, "UserPromptSubmit", &entry_matches)
}

fn settings_hook_present_exact(root: &Value, event: &str, exe: &Path) -> bool {
    root.get("hooks")
        .and_then(|h| h.get(event))
        .and_then(|a| a.as_array())
        .is_some_and(|arr| arr.iter().any(|entry| entry_matches_exact(entry, exe)))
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

/// Matcher-less counterpart used for SessionStart and
/// UserPromptSubmit: same handler. `dene hook claude` turns
/// those events into whole-workspace checkpoints for rolling
/// back agent edits.
fn no_matcher_entry(command: &str) -> Value {
    serde_json::json!({
        "hooks": [{
            "type": "command",
            "command": command,
            "args": ["hook", "claude"],
        }],
    })
}

pub(crate) fn merge_hook_settings(
    content: &str,
    exe: &Path,
    global: bool,
) -> Result<String, String> {
    let root = files::parse_root(content, "settings.json")?;
    if settings_hook_present_exact(&root, "PreToolUse", exe)
        && settings_hook_present_exact(&root, "SessionStart", exe)
        && settings_hook_present_exact(&root, "UserPromptSubmit", exe)
    {
        return Ok(content.to_string());
    }
    let command = if global {
        exe.display().to_string()
    } else {
        "dene".to_string()
    };
    let merged = files::merge_group_entry(
        content,
        "PreToolUse",
        hook_entry(&command),
        &entry_matches,
        "settings.json",
    )?;
    let merged = files::merge_group_entry(
        &merged,
        "SessionStart",
        no_matcher_entry(&command),
        &entry_matches,
        "settings.json",
    )?;
    files::merge_group_entry(
        &merged,
        "UserPromptSubmit",
        no_matcher_entry(&command),
        &entry_matches,
        "settings.json",
    )
}

pub(crate) fn remove_hook_settings(content: &str) -> Result<String, String> {
    let cleaned =
        files::remove_group_entry(content, "PreToolUse", &entry_matches, "settings.json")?;
    let cleaned =
        files::remove_group_entry(&cleaned, "SessionStart", &entry_matches, "settings.json")?;
    files::remove_group_entry(
        &cleaned,
        "UserPromptSubmit",
        &entry_matches,
        "settings.json",
    )
}

pub(crate) fn install_hook(spath: &Path, global: bool) -> i32 {
    let (existing, _existed) = match files::read_existing(spath) {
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
    match files::write_json_file(spath, &existing, &merged) {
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

pub(crate) fn remove_hook(spath: &Path) -> i32 {
    let Ok((existing, existed)) = files::read_existing(spath) else {
        return 0;
    };
    if !existed {
        return 0;
    }
    let Ok(cleaned) = remove_hook_settings(&existing) else {
        return 0;
    };
    if cleaned == existing {
        return 0;
    }
    match files::write_json_file(spath, &existing, &cleaned) {
        Ok(()) => {
            println!(
                "{} dene: Claude hook removed from {}",
                ui::green("✔"),
                spath.display()
            );
            0
        }
        Err(m) => report_error("init", false, 1, m),
    }
}

pub(crate) fn hook_present_in_file(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|c| files::parse_root(&c, "settings.json").ok())
        .is_some_and(|root| settings_hook_present(&root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_and_remove_hook_settings() {
        let exe = Path::new("/usr/local/bin/dene");
        let merged = merge_hook_settings("", exe, true).unwrap();
        assert!(settings_hook_present(
            &serde_json::from_str::<Value>(&merged).unwrap()
        ));
        assert_eq!(merge_hook_settings(&merged, exe, true).unwrap(), merged);
        let existing = r#"{"model": "opus", "hooks": {"Stop": [{"matcher": "", "hooks": [{"type": "command", "command": "echo stop"}]}]}}"#;
        let merged2 = merge_hook_settings(existing, exe, true).unwrap();
        let v: Value = serde_json::from_str(&merged2).unwrap();
        assert_eq!(v["model"], "opus");
        assert!(v["hooks"]["Stop"].as_array().is_some());
        let merged_v: Value = serde_json::from_str(&merged).unwrap();
        assert!(merged_v["hooks"]["SessionStart"].as_array().is_some());
        assert!(merged_v["hooks"]["UserPromptSubmit"].as_array().is_some());
        let removed = remove_hook_settings(&merged2).unwrap();
        let rv: Value = serde_json::from_str(&removed).unwrap();
        assert!(!settings_hook_present(&rv));
        assert!(rv["hooks"].get("UserPromptSubmit").is_none());
        assert_eq!(rv["model"], "opus");
        assert!(rv["hooks"]["Stop"].as_array().is_some());
        assert_eq!(remove_hook_settings(existing).unwrap(), existing);
        let bare = merge_hook_settings(r#"{"hooks": {"PreToolUse": [{}]}}"#, exe, true).unwrap();
        let bv: Value = serde_json::from_str(&bare).unwrap();
        assert_eq!(bv["hooks"]["PreToolUse"].as_array().unwrap().len(), 2);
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
        assert_eq!(merge_hook_settings(&second, exe_b, true).unwrap(), second);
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
        assert!(merge_hook_settings(r#"{"hooks": {"UserPromptSubmit": 42}}"#, exe, true).is_err());
    }
}
