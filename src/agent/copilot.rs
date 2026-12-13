//! Copilot integration: a dedicated hook file
//! (`.github/hooks/dene.json` in a project, `$COPILOT_HOME/hooks/dene.json`
//! or `~/.copilot/hooks/dene.json` globally) in exec form, plus the
//! instructions file handled by the shared framework. The hook file
//! is wholly managed by dene: install refuses to overwrite a modified
//! file, uninstall removes only the shipped content.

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
    let value = serde_json::json!({
        "version": 1,
        "hooks": {
            "preToolUse": [{
                "type": "command",
                "exec": command,
                "args": ["hook", "copilot"],
                "timeoutSec": 10,
            }],
        },
    });
    serde_json::to_string_pretty(&value).unwrap() + "\n"
}

pub(crate) fn install_hook(path: &Path, command: &str) -> i32 {
    let shipped = shipped_content(command);
    match files::read_existing(path) {
        Ok((existing, true)) if existing.trim() == shipped.trim() => {
            println!("dene: Copilot hook already installed at {}", path.display());
            0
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

pub(crate) fn remove_hook(path: &Path) -> i32 {
    match files::read_existing(path) {
        Ok((content, true)) => {
            let is_ours = serde_json::from_str::<serde_json::Value>(&content)
                .ok()
                .and_then(|v| {
                    v.get("hooks")?
                        .get("preToolUse")?
                        .as_array()?
                        .iter()
                        .any(|e| {
                            e.get("args").and_then(|a| a.as_array()).is_some_and(|a| {
                                a.len() == 2 && a[0] == "hook" && a[1] == "copilot"
                            })
                        })
                        .then_some(())
                })
                .is_some();
            if is_ours {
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
            } else {
                println!(
                    "dene: {} was modified; leaving the Copilot hook file in place",
                    path.display()
                );
                0
            }
        }
        Ok((_, false)) => {
            println!("dene: no Copilot hook found at {}", path.display());
            0
        }
        Err(m) => report_error("init", false, 1, m),
    }
}

pub(crate) fn hook_present(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .map(|c| c.contains("\"hook\"") && c.contains("\"copilot\""))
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
        assert_eq!(
            hook_path(&ctx(Some(std::ffi::OsStr::new("/custom")))).unwrap(),
            Path::new("/custom/hooks/dene.json")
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
        assert_eq!(v["hooks"]["preToolUse"][0]["exec"], "dene");
        assert_eq!(
            v["hooks"]["preToolUse"][0]["args"],
            serde_json::json!(["hook", "copilot"])
        );
    }
}
