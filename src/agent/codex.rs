//! Codex integration: instructions (AGENTS.md via `instructions`)
//! plus a PreToolUse hook in `.codex/hooks.json` /
//! `$CODEX_HOME/hooks.json` speaking the same stdin/stdout shape as
//! Claude Code (`dene hook codex`).

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::agent::Ctx;
use crate::agent::files;
use crate::runner::report_error;
use crate::ui;

pub(crate) fn home_dir(ctx: &Ctx) -> Option<PathBuf> {
    if let Some(x) = ctx.codex_home.as_ref().filter(|v| !v.is_empty()) {
        let p = PathBuf::from(x);
        if p.is_absolute() {
            return Some(p);
        }
    }
    ctx.home.as_ref().map(|h| h.join(".codex"))
}

pub(crate) fn hooks_path(ctx: &Ctx) -> Result<PathBuf, String> {
    if ctx.global {
        let base = home_dir(ctx)
            .ok_or("HOME is not set and CODEX_HOME is not set; cannot resolve ~/.codex")?;
        Ok(base.join("hooks.json"))
    } else {
        Ok(ctx.cwd.join(".codex/hooks.json"))
    }
}

fn is_ours(entry: &Value) -> bool {
    let Some(hooks) = entry.get("hooks").and_then(|h| h.as_array()) else {
        return false;
    };
    hooks.iter().any(|h| {
        h.get("command")
            .and_then(|c| c.as_str())
            .is_some_and(|c| c.ends_with(" hook codex"))
    })
}

fn entry(command: &str) -> Value {
    serde_json::json!({
        "matcher": "Bash",
        "hooks": [{
            "type": "command",
            "command": command,
        }],
    })
}

/// Matcher-less counterpart for SessionStart/UserPromptSubmit:
/// `dene hook codex` turns those into whole-workspace checkpoints
/// for rolling back edits.
fn no_matcher_entry(command: &str) -> Value {
    serde_json::json!({
        "hooks": [{
            "type": "command",
            "command": command,
        }],
    })
}

/// Project-scope writes refuse a symlinked path under `guard_root`:
/// registering a hook through a link would run commands from a
/// directory the user never named. Global installs pass no guard
/// (symlinked dotfiles are legitimate).
fn symlinked(path: &Path, guard_root: Option<&Path>) -> bool {
    guard_root.is_some_and(|root| files::symlinked_below(path, root))
}

pub(crate) fn install_hook(path: &Path, command: &str, guard_root: Option<&Path>) -> i32 {
    if symlinked(path, guard_root) {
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
    // Merge always: a stale registration from another binary path is
    // replaced, and an identical one round-trips to "already".
    let merged = match files::merge_group_entry(
        &existing,
        "PreToolUse",
        entry(command),
        &is_ours,
        "hooks.json",
    ) {
        Ok(m) => m,
        Err(m) => return report_error("init", false, 1, m),
    };
    let merged = match files::merge_group_entry(
        &merged,
        "SessionStart",
        no_matcher_entry(command),
        &is_ours,
        "hooks.json",
    ) {
        Ok(m) => m,
        Err(m) => return report_error("init", false, 1, m),
    };
    let merged = match files::merge_group_entry(
        &merged,
        "UserPromptSubmit",
        no_matcher_entry(command),
        &is_ours,
        "hooks.json",
    ) {
        Ok(m) => m,
        Err(m) => return report_error("init", false, 1, m),
    };
    if merged == existing {
        println!("dene: Codex hook already registered in {}", path.display());
        return 0;
    }
    match files::write_json_file(path, &existing, &merged) {
        Ok(()) => {
            println!(
                "{} dene: Codex hook registered in {}",
                ui::green("✔"),
                path.display()
            );
            println!(
                "dene: run /hooks in Codex once to trust this hook \
                 (re-trust if the binary path changes)"
            );
            0
        }
        Err(m) => report_error("init", false, 1, m),
    }
}

pub(crate) fn remove_hook(path: &Path, guard_root: Option<&Path>) -> i32 {
    if symlinked(path, guard_root) {
        println!(
            "dene: {} resolves through a symlink; leaving the Codex hook registration in place",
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
    let Ok(cleaned) = files::remove_group_entry(&existing, "PreToolUse", &is_ours, "hooks.json")
        .and_then(|c| files::remove_group_entry(&c, "SessionStart", &is_ours, "hooks.json"))
        .and_then(|c| files::remove_group_entry(&c, "UserPromptSubmit", &is_ours, "hooks.json"))
    else {
        return 0;
    };
    if cleaned == existing {
        return 0;
    }
    match files::write_json_file(path, &existing, &cleaned) {
        Ok(()) => {
            println!(
                "{} dene: Codex hook removed from {}",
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
        .is_some_and(|root| {
            files::group_has(&root, "PreToolUse", &is_ours)
                || files::group_has(&root, "SessionStart", &is_ours)
                || files::group_has(&root, "UserPromptSubmit", &is_ours)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_ours_requires_hook_array() {
        assert!(!is_ours(&serde_json::json!({})));
        assert!(!is_ours(&serde_json::json!({"matcher": "Bash"})));
        assert!(is_ours(
            &serde_json::json!({"hooks": [{"command": "/x/dene hook codex"}]})
        ));
    }

    #[test]
    fn codex_home_resolution() {
        let home = Path::new("/home/u");
        let ctx = |codex_home: Option<&std::ffi::OsStr>| Ctx {
            cwd: PathBuf::from("/work/proj"),
            global: true,
            home: Some(home.to_path_buf()),
            xdg: None,
            codex_home: codex_home.map(|s| s.to_os_string()),
            copilot_home: None,
        };
        let custom = ["/c", "C:\\c"][cfg!(windows) as usize];
        assert_eq!(
            hooks_path(&ctx(Some(std::ffi::OsStr::new(custom)))).unwrap(),
            PathBuf::from(custom).join("hooks.json")
        );
        assert_eq!(
            hooks_path(&ctx(Some(std::ffi::OsStr::new("relative")))).unwrap(),
            Path::new("/home/u/.codex/hooks.json")
        );
        assert_eq!(
            hooks_path(&ctx(None)).unwrap(),
            Path::new("/home/u/.codex/hooks.json")
        );
        let mut no_home = ctx(None);
        no_home.home = None;
        assert!(hooks_path(&no_home).is_err());
        let mut proj = ctx(None);
        proj.global = false;
        assert_eq!(
            hooks_path(&proj).unwrap(),
            Path::new("/work/proj/.codex/hooks.json")
        );
    }
}
