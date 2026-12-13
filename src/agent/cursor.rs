//! Cursor integration: a `preToolUse` hook (matcher `Shell`) merged
//! into `.cursor/hooks.json` (project) or `~/.cursor/hooks.json`
//! (global). Cursor accepts Claude-style nested output too, but its
//! native flat shape (`permission` + `updated_input`) is smaller.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::agent::Ctx;
use crate::agent::files;
use crate::runner::report_error;
use crate::ui;

pub(crate) fn hooks_path(ctx: &Ctx) -> Result<PathBuf, String> {
    if ctx.global {
        let home = ctx
            .home
            .as_deref()
            .ok_or("HOME is not set; cannot resolve ~/.cursor")?;
        Ok(home.join(".cursor/hooks.json"))
    } else {
        Ok(ctx.cwd.join(".cursor/hooks.json"))
    }
}

fn is_ours(entry: &Value) -> bool {
    entry
        .get("command")
        .and_then(|c| c.as_str())
        .is_some_and(|c| c.ends_with(" hook cursor"))
}

fn entry(command: &str) -> Value {
    serde_json::json!({
        "command": command,
        "matcher": "Shell",
        "timeout": 10,
    })
}

/// Ensure the top-level `"version": 1` Cursor requires. Input is
/// output we just serialized ourselves, so parsing cannot fail; the
/// fallback keeps the content untouched rather than erroring.
fn ensure_version(content: &str) -> String {
    let mut root: Value = serde_json::from_str(content).unwrap_or_else(|_| serde_json::json!({}));
    root.as_object_mut()
        .map(|obj| obj.entry("version").or_insert_with(|| serde_json::json!(1)));
    serde_json::to_string_pretty(&root).unwrap() + "\n"
}

pub(crate) fn install_hook(path: &Path, command: &str) -> i32 {
    let (existing, _existed) = match files::read_existing(path) {
        Ok(v) => v,
        Err(m) => return report_error("init", false, 1, m),
    };
    let merged = match files::merge_group_entry(
        &existing,
        "preToolUse",
        entry(&format!("{} hook cursor", files::shell_word(command))),
        &is_ours,
        "hooks.json",
    ) {
        Ok(m) => m,
        Err(m) => return report_error("init", false, 1, m),
    };
    let merged = ensure_version(&merged);
    if merged == existing {
        println!("dene: Cursor hook already registered in {}", path.display());
        return 0;
    }
    match files::write_json_file(path, &existing, &merged) {
        Ok(()) => {
            println!(
                "{} dene: Cursor hook registered in {}",
                ui::green("✔"),
                path.display()
            );
            0
        }
        Err(m) => report_error("init", false, 1, m),
    }
}

pub(crate) fn remove_hook(path: &Path) {
    let Ok((existing, existed)) = files::read_existing(path) else {
        return;
    };
    if !existed {
        return;
    }
    let Ok(cleaned) = files::remove_group_entry(&existing, "preToolUse", &is_ours, "hooks.json")
    else {
        return;
    };
    if cleaned != existing {
        let _ = files::write_json_file(path, &existing, &cleaned);
        println!(
            "{} dene: Cursor hook removed from {}",
            ui::green("✔"),
            path.display()
        );
    }
}

pub(crate) fn hook_present(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|c| files::parse_root(&c, "hooks.json").ok())
        .is_some_and(|root| files::group_has(&root, "preToolUse", &is_ours))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_version_adds_and_preserves() {
        let added = ensure_version("{}");
        let v: Value = serde_json::from_str(&added).unwrap();
        assert_eq!(v["version"], 1);
        let kept = ensure_version("{\"version\": 1, \"hooks\": {}}");
        let v: Value = serde_json::from_str(&kept).unwrap();
        assert_eq!(v["version"], 1);
        let fallback: Value = serde_json::from_str(&ensure_version("not json")).unwrap();
        assert_eq!(fallback["version"], 1);
    }
}
