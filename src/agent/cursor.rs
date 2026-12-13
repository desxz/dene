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

pub(crate) fn install_hook(path: &Path, command: &str, guard_root: Option<&Path>) -> i32 {
    if guard_root.is_some_and(|root| files::symlinked_below(path, root)) {
        return report_error(
            "init",
            false,
            1,
            format!(
                "refusing to register a hook through a symlinked {}",
                path.display()
            ),
        );
    }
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
    // Ensure the top-level "version": 1 Cursor requires. `merged` is
    // our own serialization, so parsing cannot fail.
    let mut root: Value = serde_json::from_str(&merged).expect("merged is valid JSON");
    root.as_object_mut()
        .expect("merged root is an object")
        .entry("version")
        .or_insert_with(|| serde_json::json!(1));
    let merged = serde_json::to_string_pretty(&root).unwrap() + "\n";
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

pub(crate) fn remove_hook(path: &Path, guard_root: Option<&Path>) -> i32 {
    if guard_root.is_some_and(|root| files::symlinked_below(path, root)) {
        println!(
            "dene: {} resolves through a symlink; leaving the Cursor hook registration in place",
            path.display()
        );
        return 0;
    }
    let Ok((existing, existed)) = files::read_existing(path) else {
        return 0;
    };
    if !existed {
        return 0;
    }
    let Ok(cleaned) = files::remove_group_entry(&existing, "preToolUse", &is_ours, "hooks.json")
    else {
        return 0;
    };
    if cleaned == existing {
        return 0;
    }
    match files::write_json_file(path, &existing, &cleaned) {
        Ok(()) => {
            println!(
                "{} dene: Cursor hook removed from {}",
                ui::green("✔"),
                path.display()
            );
            0
        }
        Err(m) => report_error("init", false, 1, m),
    }
}

pub(crate) fn hook_present(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|c| files::parse_root(&c, "hooks.json").ok())
        .is_some_and(|root| files::group_has(&root, "preToolUse", &is_ours))
}
