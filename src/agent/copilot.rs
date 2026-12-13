//! Copilot integration: a dedicated hook file
//! (`.github/hooks/dene.json` in a project, `$COPILOT_HOME/hooks/dene.json`
//! or `~/.copilot/hooks/dene.json` globally) using a fail-open shell
//! wrapper, plus the instructions file handled by the shared
//! framework. Install refuses to overwrite a file that is not ours
//! but updates our own stale registrations; uninstall removes only
//! our entries, preserving any the user added alongside them.

use std::path::{Path, PathBuf};

use crate::agent::Ctx;
use crate::agent::files;
use crate::runner::report_error;
use crate::ui;

pub(crate) fn home_dir(ctx: &Ctx) -> Option<PathBuf> {
    if let Some(x) = ctx.copilot_home.as_ref().filter(|v| !v.is_empty()) {
        let p = PathBuf::from(x);
        if p.is_absolute() {
            return Some(p);
        }
    }
    ctx.home.as_ref().map(|h| h.join(".copilot"))
}

pub(crate) fn hook_path(ctx: &Ctx) -> Result<PathBuf, String> {
    if ctx.global {
        let base = home_dir(ctx)
            .ok_or("HOME is not set and COPILOT_HOME is not set; cannot resolve ~/.copilot")?;
        Ok(base.join("hooks/dene.json"))
    } else {
        Ok(ctx.cwd.join(".github/hooks/dene.json"))
    }
}

fn shipped_content(command: &str) -> String {
    // Fail-open shell wrapper in the cross-platform `command` field
    // (honored by Copilot CLI and cloud agent alike, unlike the
    // CLI-only exec form): when dene is missing the hook exits 0
    // instead of failing closed and denying every Bash call.
    let bin = files::shell_word(command);
    let wrapper = format!("command -v {bin} >/dev/null 2>&1 && exec {bin} hook copilot || exit 0");
    let value = serde_json::json!({
        "version": 1,
        "hooks": {
            "preToolUse": [{
                "type": "command",
                "command": wrapper,
                "matcher": "bash|run_in_terminal",
                "timeoutSec": 10,
            }],
        },
    });
    serde_json::to_string_pretty(&value).unwrap() + "\n"
}

/// Is this `preToolUse` entry ours? Recognizes both the current
/// shell-wrapper form and the legacy exec/args form, so updates and
/// uninstalls work across versions.
fn entry_is_ours(entry: &serde_json::Value) -> bool {
    entry.get("args") == Some(&serde_json::json!(["hook", "copilot"]))
        || entry
            .get("command")
            .and_then(|c| c.as_str())
            .is_some_and(|c| c.contains("hook copilot"))
}

fn is_ours_content(content: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(content) else {
        return false;
    };
    let Some(arr) = v
        .get("hooks")
        .and_then(|h| h.get("preToolUse"))
        .and_then(|a| a.as_array())
    else {
        return false;
    };
    arr.iter().any(entry_is_ours)
}

/// Remove our entries from `preToolUse`. Returns the stripped root
/// when at least one entry was ours, None otherwise.
fn strip_ours(content: &str) -> Option<serde_json::Value> {
    let mut root = files::parse_root(content, "hooks.json").ok()?;
    let hooks = root.get_mut("hooks")?.as_object_mut()?;
    let arr = hooks.get_mut("preToolUse")?.as_array_mut()?;
    let before = arr.len();
    arr.retain(|e| !entry_is_ours(e));
    if arr.len() == before {
        return None;
    }
    if arr.is_empty() {
        hooks.remove("preToolUse");
    }
    if hooks.is_empty() {
        root.as_object_mut()?.remove("hooks");
    }
    Some(root)
}

fn has_any_hooks(root: &serde_json::Value) -> bool {
    root.get("hooks")
        .and_then(|h| h.as_object())
        .is_some_and(|hooks| {
            hooks
                .values()
                .any(|v| v.as_array().is_some_and(|a| !a.is_empty()))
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
    let shipped = shipped_content(command);
    match files::read_existing(path) {
        Ok((existing, true)) if existing.trim() == shipped.trim() => {
            println!("dene: Copilot hook already installed at {}", path.display());
            0
        }
        Ok((existing, true)) if is_ours_content(&existing) => {
            // Our file from another version/binary path: update it
            // in place instead of refusing forever.
            match files::write_text_file(path, &shipped) {
                Ok(()) => {
                    println!(
                        "{} dene: Copilot hook updated at {}",
                        ui::green("✔"),
                        path.display()
                    );
                    0
                }
                Err(m) => report_error("init", false, 1, m),
            }
        }
        Ok((_, true)) => report_error(
            "init",
            false,
            1,
            format!(
                "refusing to overwrite modified hook file at {}",
                path.display()
            ),
        ),
        Ok((_, false)) => match files::write_text_file(path, &shipped) {
            Ok(()) => {
                println!(
                    "{} dene: Copilot hook installed at {}",
                    ui::green("✔"),
                    path.display()
                );
                0
            }
            Err(m) => report_error("init", false, 1, m),
        },
        Err(m) => report_error("init", false, 1, m),
    }
}

pub(crate) fn remove_hook(path: &Path, guard_root: Option<&Path>) -> i32 {
    match files::read_existing(path) {
        Ok((content, true)) => match strip_ours(&content) {
            None => {
                println!(
                    "dene: {} was modified; leaving the Copilot hook file in place",
                    path.display()
                );
                0
            }
            Some(root) if has_any_hooks(&root) => {
                // The user added their own entries to our file:
                // rewrite without ours, never delete their hooks.
                if guard_root.is_some_and(|root| files::symlinked_below(path, root)) {
                    println!(
                        "dene: {} resolves through a symlink; leaving the Copilot hook file in place",
                        path.display()
                    );
                    return 0;
                }
                let cleaned = serde_json::to_string_pretty(&root).unwrap() + "\n";
                match files::write_text_file(path, &cleaned) {
                    Ok(()) => {
                        println!(
                            "{} dene: Copilot hook removed from {}",
                            ui::green("✔"),
                            path.display()
                        );
                        0
                    }
                    Err(m) => report_error("init", false, 1, m),
                }
            }
            Some(_) => {
                match std::fs::remove_file(path)
                    .map_err(|e| format!("cannot remove {}: {e}", path.display()))
                {
                    Ok(()) => {
                        println!(
                            "{} dene: Copilot hook removed from {}",
                            ui::green("✔"),
                            path.display()
                        );
                        0
                    }
                    Err(m) => report_error("init", false, 1, m),
                }
            }
        },
        Ok((_, false)) => {
            println!("dene: no Copilot hook found at {}", path.display());
            0
        }
        Err(m) => report_error("init", false, 1, m),
    }
}

pub(crate) fn hook_present(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .map(|c| is_ours_content(&c))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copilot_home_resolution() {
        let home = Path::new("/home/u");
        let ctx = |copilot_home: Option<&std::ffi::OsStr>| Ctx {
            cwd: PathBuf::from("/work/proj"),
            global: true,
            home: Some(home.to_path_buf()),
            xdg: None,
            codex_home: None,
            copilot_home: copilot_home.map(|s| s.to_os_string()),
        };
        let custom = if cfg!(windows) {
            "C:\\custom"
        } else {
            "/custom"
        };
        assert_eq!(
            hook_path(&ctx(Some(std::ffi::OsStr::new(custom)))).unwrap(),
            PathBuf::from(custom).join("hooks/dene.json")
        );
        assert_eq!(
            hook_path(&ctx(Some(std::ffi::OsStr::new("relative")))).unwrap(),
            Path::new("/home/u/.copilot/hooks/dene.json")
        );
        assert_eq!(
            hook_path(&ctx(None)).unwrap(),
            Path::new("/home/u/.copilot/hooks/dene.json")
        );
        let mut no_home = ctx(None);
        no_home.home = None;
        assert!(hook_path(&no_home).is_err());
        let mut proj = ctx(None);
        proj.global = false;
        assert_eq!(
            hook_path(&proj).unwrap(),
            Path::new("/work/proj/.github/hooks/dene.json")
        );
    }

    #[test]
    fn shipped_content_shape() {
        let content = shipped_content("dene");
        let v: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(v["version"], 1);
        let entry = &v["hooks"]["preToolUse"][0];
        let cmd = entry["command"].as_str().unwrap();
        assert!(cmd.contains("exec dene hook copilot"), "{cmd}");
        assert!(cmd.contains("|| exit 0"), "{cmd}");
        assert_eq!(entry["matcher"], "bash|run_in_terminal");
        assert!(entry.get("exec").is_none());
        // Absolute paths are shell-quoted in the wrapper.
        let abs = shipped_content("/my dir/dene");
        assert!(abs.contains("exec '/my dir/dene' hook copilot"), "{abs}");
    }
}
