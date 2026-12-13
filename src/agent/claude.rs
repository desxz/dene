//! Claude Code integration: PreToolUse hook registration in
//! settings.json (exec form, backed up, idempotent, replaced —
//! never duplicated — when the binary path changes).

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::agent::instructions::read_existing;
use crate::runner::report_error;
use crate::ui;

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

pub(crate) fn settings_hook_present(root: &Value) -> bool {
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

pub(crate) fn install_hook(spath: &Path, global: bool) -> i32 {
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

pub(crate) fn remove_hook(spath: &Path) {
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
        let removed = remove_hook_settings(&merged2).unwrap();
        let rv: Value = serde_json::from_str(&removed).unwrap();
        assert!(!settings_hook_present(&rv));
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
    }
}
