//! Agent integrations: one uniform install framework for every
//! supported coding agent (modelled on rtk's tiers).
//!
//! Every agent installs through the same path: an instructions block
//! (always) plus, for hook-capable agents, a transparent command
//! hook (opt-in with `--hook`): Claude Code via a PreToolUse entry in
//! settings.json, OpenCode via its TypeScript plugin. Rules-file
//! agents (Codex, Copilot, Cursor) get instructions only.

pub mod claude;
pub mod hook;
pub mod instructions;
pub mod opencode;

use std::path::{Path, PathBuf};

use crate::cli::InitArgs;
use crate::runner::{current_workspace, report_error};
use crate::ui;

#[derive(Clone, Copy, PartialEq)]
pub enum Agent {
    Claude,
    Codex,
    Copilot,
    Cursor,
    OpenCode,
}

#[derive(Clone, Copy, PartialEq)]
enum HookKind {
    ClaudeSettings,
    OpenCodePlugin,
}

impl Agent {
    fn name(&self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Copilot => "Copilot",
            Agent::Cursor => "Cursor",
            Agent::OpenCode => "OpenCode",
        }
    }

    fn all() -> [Agent; 5] {
        [
            Agent::Claude,
            Agent::Codex,
            Agent::Copilot,
            Agent::Cursor,
            Agent::OpenCode,
        ]
    }

    fn supports_global(&self) -> bool {
        matches!(self, Agent::Claude | Agent::Codex | Agent::OpenCode)
    }

    fn hook_kind(&self) -> Option<HookKind> {
        match self {
            Agent::Claude => Some(HookKind::ClaudeSettings),
            Agent::OpenCode => Some(HookKind::OpenCodePlugin),
            _ => None,
        }
    }

    fn instructions_path(
        &self,
        global: bool,
        cwd: &Path,
        home: Option<&Path>,
        xdg: Option<&std::ffi::OsStr>,
    ) -> Result<PathBuf, String> {
        match self {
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
            Agent::OpenCode => {
                if global {
                    let base = opencode::config_dir(home, xdg).ok_or(
                        "HOME is not set and XDG_CONFIG_HOME is not set; cannot resolve the OpenCode config directory",
                    )?;
                    Ok(base.join("AGENTS.md"))
                } else {
                    Ok(cwd.join("AGENTS.md"))
                }
            }
        }
    }
}

fn claude_settings_path(global: bool, cwd: &Path, home: Option<&Path>) -> Result<PathBuf, String> {
    if global {
        let home = home.ok_or("HOME is not set; cannot resolve ~/.claude/settings.json")?;
        Ok(home.join(".claude/settings.json"))
    } else {
        Ok(cwd.join(".claude/settings.json"))
    }
}

fn show_one(
    agent: Agent,
    global: bool,
    cwd: &Path,
    home: Option<&Path>,
    xdg: Option<&std::ffi::OsStr>,
) {
    match agent.instructions_path(global, cwd, home, xdg) {
        Ok(path) => {
            let installed = std::fs::read_to_string(&path)
                .map(|c| c.contains(instructions::MARKER_START))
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
            match agent.hook_kind() {
                Some(HookKind::ClaudeSettings) => {
                    let hook = claude_settings_path(global, cwd, home)
                        .ok()
                        .and_then(|sp| std::fs::read_to_string(&sp).ok())
                        .and_then(|c| serde_json::from_str::<serde_json::Value>(&c).ok())
                        .is_some_and(|v| claude::settings_hook_present(&v));
                    println!(
                        "  hook: {}",
                        if hook { "installed" } else { "not installed" }
                    );
                }
                Some(HookKind::OpenCodePlugin) => {
                    let hook = opencode::plugin_path(global, cwd, home, xdg)
                        .map(|p| opencode::plugin_hook_present(&p))
                        .unwrap_or(false);
                    println!(
                        "  hook: {}",
                        if hook { "installed" } else { "not installed" }
                    );
                }
                None => {}
            }
        }
        Err(m) => println!("{}: unavailable ({m})", agent.name()),
    }
}

fn install_or_remove(
    agent: Agent,
    args: &InitArgs,
    cwd: &Path,
    home: Option<&Path>,
    xdg: Option<&std::ffi::OsStr>,
) -> i32 {
    // Resolve the Claude settings path once, up front, when the hook
    // is involved — a missing HOME is reported before anything writes.
    let spath: Option<PathBuf> = if agent == Agent::Claude && (args.hook || args.uninstall) {
        match claude_settings_path(args.global, cwd, home) {
            Ok(p) => Some(p),
            Err(m) => return report_error("init", false, 1, m),
        }
    } else {
        None
    };
    let plugin_path: Option<PathBuf> = if agent == Agent::OpenCode && (args.hook || args.uninstall)
    {
        match opencode::plugin_path(args.global, cwd, home, xdg) {
            Ok(p) => Some(p),
            Err(m) => return report_error("init", false, 1, m),
        }
    } else {
        None
    };
    let path = match agent.instructions_path(args.global, cwd, home, xdg) {
        Ok(p) => p,
        Err(m) => return report_error("init", false, 1, m),
    };
    let (existing, existed) = match instructions::read_existing(&path) {
        Ok(v) => v,
        Err(m) => return report_error("init", false, 1, m),
    };

    if args.uninstall {
        let new = instructions::remove_snippet(&existing);
        if !existed {
            println!(
                "dene: no {} instructions found at {}",
                agent.name(),
                path.display()
            );
        } else if instructions::is_effectively_empty(agent, &new) {
            let _ = std::fs::remove_file(&path);
            println!(
                "{} dene: removed {} instructions from {}",
                ui::green("✔"),
                agent.name(),
                path.display()
            );
        } else {
            if let Err(m) = instructions::write_instructions(&path, &new) {
                return report_error("init", false, 1, m);
            }
            println!(
                "{} dene: removed {} instructions from {}",
                ui::green("✔"),
                agent.name(),
                path.display()
            );
        }
        return match agent.hook_kind() {
            Some(HookKind::ClaudeSettings) => {
                claude::remove_hook(spath.as_deref().expect("resolved above for Claude"));
                0
            }
            Some(HookKind::OpenCodePlugin) => opencode::uninstall(
                plugin_path
                    .as_deref()
                    .expect("resolved above for OpenCode hook"),
            ),
            None => 0,
        };
    }

    let base = if agent == Agent::Cursor && !existed {
        instructions::CURSOR_FRONTMATTER.to_string()
    } else {
        existing.clone()
    };
    let new = instructions::append_snippet(&base);
    if existed && new == existing {
        println!(
            "dene: {} instructions already installed in {}",
            agent.name(),
            path.display()
        );
    } else {
        if let Err(m) = instructions::write_instructions(&path, &new) {
            return report_error("init", false, 1, m);
        }
        println!(
            "{} dene: installed {} instructions in {}",
            ui::green("✔"),
            agent.name(),
            path.display()
        );
    }
    match agent.hook_kind() {
        Some(HookKind::ClaudeSettings) if args.hook => claude::install_hook(
            spath.as_deref().expect("resolved above for --hook"),
            args.global,
        ),
        Some(HookKind::OpenCodePlugin) if args.hook => {
            opencode::install(plugin_path.as_deref().expect("resolved above for --hook"))
        }
        _ => 0,
    }
}

pub fn run(args: InitArgs) -> i32 {
    let cwd = current_workspace();
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let home_ref = home.as_deref();
    let xdg = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty());
    let xdg_ref = xdg.as_deref();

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
    if args.opencode {
        agents.push(Agent::OpenCode);
    }

    if args.show {
        let shown: &[Agent] = if agents.is_empty() {
            &Agent::all()
        } else {
            &agents
        };
        for agent in shown {
            show_one(*agent, args.global, &cwd, home_ref, xdg_ref);
        }
        return 0;
    }

    if agents.is_empty() {
        return report_error(
            "init",
            false,
            2,
            "specify at least one agent: --claude, --codex, --copilot, --cursor or --opencode (or use --show)",
        );
    }
    if args.hook && !args.claude && !args.opencode {
        return report_error(
            "init",
            false,
            2,
            "--hook is only supported with --claude or --opencode",
        );
    }
    if args.global && agents.iter().all(|a| !a.supports_global()) {
        return report_error(
            "init",
            false,
            2,
            "--global is only supported for --claude, --codex and --opencode",
        );
    }

    for agent in &agents {
        let code = install_or_remove(*agent, &args, &cwd, home_ref, xdg_ref);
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
    fn instructions_paths_per_agent_and_scope() {
        let cwd = Path::new("/work/proj");
        let home = Path::new("/home/u");
        let xdg = std::ffi::OsStr::new("/xdg");
        let p = |a: Agent, g: bool, h: Option<&Path>, x: Option<&std::ffi::OsStr>| {
            a.instructions_path(g, cwd, h, x).unwrap()
        };
        assert_eq!(
            p(Agent::Claude, false, Some(home), None),
            Path::new("/work/proj/CLAUDE.md")
        );
        assert_eq!(
            p(Agent::Claude, true, Some(home), None),
            Path::new("/home/u/.claude/CLAUDE.md")
        );
        assert_eq!(
            p(Agent::Codex, false, Some(home), None),
            Path::new("/work/proj/AGENTS.md")
        );
        assert_eq!(
            p(Agent::Codex, true, Some(home), None),
            Path::new("/home/u/.codex/AGENTS.md")
        );
        assert_eq!(
            p(Agent::Copilot, false, Some(home), None),
            Path::new("/work/proj/.github/muse-instructions.md")
        );
        assert_eq!(
            p(Agent::Cursor, false, Some(home), None),
            Path::new("/work/proj/.cursor/rules/dene.mdc")
        );
        assert_eq!(
            p(Agent::OpenCode, false, Some(home), None),
            Path::new("/work/proj/AGENTS.md")
        );
        assert_eq!(
            p(Agent::OpenCode, true, Some(home), Some(xdg)),
            Path::new("/xdg/opencode/AGENTS.md")
        );
        assert_eq!(
            p(Agent::OpenCode, true, Some(home), None),
            Path::new("/home/u/.config/opencode/AGENTS.md")
        );
        assert!(
            Agent::Copilot
                .instructions_path(true, cwd, Some(home), None)
                .is_err()
        );
        assert!(
            Agent::Cursor
                .instructions_path(true, cwd, Some(home), None)
                .is_err()
        );
        assert!(
            Agent::Claude
                .instructions_path(true, cwd, None, None)
                .is_err()
        );
        assert!(
            Agent::Codex
                .instructions_path(true, cwd, None, None)
                .is_err()
        );
        assert!(
            Agent::OpenCode
                .instructions_path(true, cwd, None, None)
                .is_err()
        );
        assert_eq!(
            claude_settings_path(false, cwd, Some(home)).unwrap(),
            Path::new("/work/proj/.claude/settings.json")
        );
        assert_eq!(
            claude_settings_path(true, cwd, Some(home)).unwrap(),
            Path::new("/home/u/.claude/settings.json")
        );
        assert!(claude_settings_path(true, cwd, None).is_err());
    }
}
