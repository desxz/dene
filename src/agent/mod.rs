//! Agent integrations: one uniform install framework for every
//! supported coding agent (modelled on rtk's tiers).
//!
//! Every agent installs through the same path: an instructions block
//! (always) plus, for hook-capable agents, a transparent command
//! hook (opt-in with `--hook`): Claude settings, Codex hooks.json,
//! Copilot hook file, Cursor hooks.json, OpenCode TypeScript plugin.
//! All hook decisions live in the binary (`dene hook <agent>`); the
//! per-agent modules here only handle that host's config files.

pub mod claude;
pub mod codex;
pub mod copilot;
pub mod cursor;
pub mod files;
pub mod hook;
pub mod instructions;
pub mod opencode;

use std::path::{Path, PathBuf};

use crate::agent::instructions::{
    append_snippet, contains_snippet, is_effectively_empty, remove_snippet,
};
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

/// Everything path resolution needs, gathered once in `run`.
pub struct Ctx {
    cwd: PathBuf,
    global: bool,
    home: Option<PathBuf>,
    xdg: Option<std::ffi::OsString>,
    codex_home: Option<std::ffi::OsString>,
    copilot_home: Option<std::ffi::OsString>,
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

    fn instructions_path(&self, ctx: &Ctx) -> Result<PathBuf, String> {
        match self {
            Agent::Claude => {
                if ctx.global {
                    let home = ctx
                        .home
                        .as_deref()
                        .ok_or("HOME is not set; cannot resolve ~/.claude")?;
                    Ok(home.join(".claude/CLAUDE.md"))
                } else {
                    Ok(ctx.cwd.join("CLAUDE.md"))
                }
            }
            Agent::Codex => {
                if ctx.global {
                    let base = codex::home_dir(ctx).ok_or(
                        "HOME is not set and CODEX_HOME is not set; cannot resolve ~/.codex",
                    )?;
                    Ok(base.join("AGENTS.md"))
                } else {
                    Ok(ctx.cwd.join("AGENTS.md"))
                }
            }
            Agent::Copilot => {
                if ctx.global {
                    let base = copilot::home_dir(ctx).ok_or(
                        "HOME is not set and COPILOT_HOME is not set; cannot resolve ~/.copilot",
                    )?;
                    Ok(base.join("copilot-instructions.md"))
                } else {
                    Ok(ctx.cwd.join(".github/copilot-instructions.md"))
                }
            }
            Agent::Cursor => {
                if ctx.global {
                    Err(
                        "cursor instructions are project-scoped (use --hook for a global hook)"
                            .to_string(),
                    )
                } else {
                    Ok(ctx.cwd.join(".cursor/rules/dene.mdc"))
                }
            }
            Agent::OpenCode => {
                if ctx.global {
                    let base = opencode::config_dir(ctx.home.as_deref(), ctx.xdg.as_deref())
                        .ok_or("HOME is not set and XDG_CONFIG_HOME is not set; cannot resolve the OpenCode config directory")?;
                    Ok(base.join("AGENTS.md"))
                } else {
                    Ok(ctx.cwd.join("AGENTS.md"))
                }
            }
        }
    }

    fn resolve_hook_path(&self, ctx: &Ctx) -> Result<PathBuf, String> {
        match self {
            Agent::Claude => claude::settings_path(ctx.global, &ctx.cwd, ctx.home.as_deref()),
            Agent::Codex => codex::hooks_path(ctx),
            Agent::Copilot => copilot::hook_path(ctx),
            Agent::Cursor => cursor::hooks_path(ctx),
            Agent::OpenCode => opencode::plugin_path(
                ctx.global,
                &ctx.cwd,
                ctx.home.as_deref(),
                ctx.xdg.as_deref(),
            ),
        }
    }
}

fn hook_command(global: bool) -> String {
    if global {
        std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    } else {
        "dene".to_string()
    }
}

fn show_one(agent: Agent, ctx: &Ctx) {
    match agent.instructions_path(ctx) {
        Ok(path) => {
            let installed = std::fs::read_to_string(&path)
                .map(|c| contains_snippet(agent, &c))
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
        }
        Err(m) => println!("{}: unavailable ({m})", agent.name()),
    }
    // Hook state is reported independently: Cursor has no global
    // instructions file, but its global hook still shows here.
    let hook = agent
        .resolve_hook_path(ctx)
        .map(|path| match agent {
            Agent::Claude => claude::hook_present_in_file(&path),
            Agent::Codex => codex::hook_present(&path),
            Agent::Copilot => copilot::hook_present(&path),
            Agent::Cursor => cursor::hook_present(&path),
            Agent::OpenCode => opencode::plugin_hook_present(&path),
        })
        .unwrap_or(false);
    println!(
        "  hook: {}",
        if hook { "installed" } else { "not installed" }
    );
}

/// Symlink guard root for project-scoped writes; global installs
/// (user dotfiles, legitimately symlinked) pass no guard.
fn guard_root(ctx: &Ctx) -> Option<&Path> {
    if ctx.global { None } else { Some(&ctx.cwd) }
}

fn run_hook_step(agent: Agent, args: &InitArgs, ctx: &Ctx, hook_path: Option<&Path>) -> i32 {
    let path = hook_path.expect("resolved above when hook involved");
    match agent {
        Agent::Claude => {
            if args.uninstall {
                claude::remove_hook(path)
            } else {
                claude::install_hook(path, args.global)
            }
        }
        Agent::Codex => {
            if args.uninstall {
                codex::remove_hook(path, guard_root(ctx))
            } else {
                codex::install_hook(
                    path,
                    &format!(
                        "{} hook codex",
                        files::shell_word(&hook_command(args.global))
                    ),
                    guard_root(ctx),
                )
            }
        }
        Agent::Copilot => {
            if args.uninstall {
                copilot::remove_hook(path, guard_root(ctx))
            } else {
                copilot::install_hook(path, &hook_command(args.global), guard_root(ctx))
            }
        }
        Agent::Cursor => {
            if args.uninstall {
                cursor::remove_hook(path, guard_root(ctx))
            } else {
                cursor::install_hook(path, &hook_command(args.global), guard_root(ctx))
            }
        }
        Agent::OpenCode => {
            if args.uninstall {
                opencode::uninstall(path)
            } else {
                opencode::install(path, guard_root(ctx))
            }
        }
    }
}

/// Older versions installed Copilot project instructions at
/// `.github/muse-instructions.md`, which Copilot CLI never reads.
/// On uninstall, strip our block from that legacy file too.
fn clean_legacy_copilot(ctx: &Ctx) {
    let legacy = ctx.cwd.join(".github/muse-instructions.md");
    let Ok((content, existed)) = files::read_existing(&legacy) else {
        return;
    };
    if !existed || !contains_snippet(Agent::Copilot, &content) {
        return;
    }
    let new = remove_snippet(&content, Agent::Copilot);
    if new.trim().is_empty() {
        let _ = std::fs::remove_file(&legacy);
    } else if !files::symlinked_below(&legacy, &ctx.cwd) {
        let _ = files::write_text_file(&legacy, &new);
    }
}

fn install_or_remove(agent: Agent, args: &InitArgs, ctx: &Ctx) -> i32 {
    // Resolve the hook config path once, up front, when the hook is
    // involved — a missing HOME is reported before anything writes.
    let hook_path: Option<PathBuf> = if args.hook || args.uninstall {
        match agent.resolve_hook_path(ctx) {
            Ok(p) => Some(p),
            Err(m) => return report_error("init", false, 1, m),
        }
    } else {
        None
    };
    let instructions = agent.instructions_path(ctx);

    // Install the hook before the instructions: a hook failure
    // (old OpenCode, modified managed file, symlinked path) then
    // leaves nothing behind, and a later instruction failure is
    // fixed by simply re-running (both steps are idempotent).
    if args.hook && !args.uninstall {
        if let Ok(p) = &instructions
            && let Some(root) = guard_root(ctx)
            && files::symlinked_below(p, root)
        {
            return report_error(
                "init",
                false,
                1,
                format!(
                    "refusing to write instructions through a symlinked {}",
                    p.display()
                ),
            );
        }
        let code = run_hook_step(agent, args, ctx, hook_path.as_deref());
        if code != 0 {
            return code;
        }
    }

    let path = match instructions {
        Ok(p) => p,
        // Cursor has no global instructions file; a global install
        // is hook-only (already done above when --hook was passed).
        Err(m) if agent == Agent::Cursor && ctx.global && (args.hook || args.uninstall) => {
            println!("dene: {m}");
            return if args.hook {
                0
            } else {
                run_hook_step(agent, args, ctx, hook_path.as_deref())
            };
        }
        Err(m) => return report_error("init", false, 1, m),
    };
    if !args.uninstall
        && let Some(root) = guard_root(ctx)
        && files::symlinked_below(&path, root)
    {
        return report_error(
            "init",
            false,
            1,
            format!(
                "refusing to write instructions through a symlinked {}",
                path.display()
            ),
        );
    }
    let (existing, existed) = match files::read_existing(&path) {
        Ok(v) => v,
        Err(m) => return report_error("init", false, 1, m),
    };

    if args.uninstall {
        let new = remove_snippet(&existing, agent);
        if !existed {
            println!(
                "dene: no {} instructions found at {}",
                agent.name(),
                path.display()
            );
        } else if is_effectively_empty(agent, &new) {
            let _ = std::fs::remove_file(&path);
            println!(
                "{} dene: removed {} instructions from {}",
                ui::green("✔"),
                agent.name(),
                path.display()
            );
        } else if guard_root(ctx).is_some_and(|root| files::symlinked_below(&path, root)) {
            println!(
                "dene: {} is a symlink; leaving {} instructions in place",
                path.display(),
                agent.name()
            );
        } else {
            if let Err(m) = files::write_text_file(&path, &new) {
                return report_error("init", false, 1, m);
            }
            println!(
                "{} dene: removed {} instructions from {}",
                ui::green("✔"),
                agent.name(),
                path.display()
            );
        }
        if agent == Agent::Copilot && !ctx.global {
            clean_legacy_copilot(ctx);
        }
        return run_hook_step(agent, args, ctx, hook_path.as_deref());
    }

    let base = if agent == Agent::Cursor && (!existed || existing.trim().is_empty()) {
        instructions::CURSOR_FRONTMATTER.to_string()
    } else {
        existing.clone()
    };
    let new = append_snippet(&base, agent);
    if existed && new == existing {
        println!(
            "dene: {} instructions already installed in {}",
            agent.name(),
            path.display()
        );
    } else {
        if let Err(m) = files::write_text_file(&path, &new) {
            return report_error("init", false, 1, m);
        }
        println!(
            "{} dene: installed {} instructions in {}",
            ui::green("✔"),
            agent.name(),
            path.display()
        );
    }
    0
}

pub fn run(args: InitArgs) -> i32 {
    let ctx = Ctx {
        cwd: current_workspace(),
        global: args.global,
        home: std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        xdg: std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()),
        codex_home: std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()),
        copilot_home: std::env::var_os("COPILOT_HOME").filter(|v| !v.is_empty()),
    };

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
            show_one(*agent, &ctx);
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

    for agent in &agents {
        let code = install_or_remove(*agent, &args, &ctx);
        if code != 0 {
            return code;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(global: bool, home: Option<&Path>, xdg: Option<&std::ffi::OsStr>) -> Ctx {
        Ctx {
            cwd: PathBuf::from("/work/proj"),
            global,
            home: home.map(|p| p.to_path_buf()),
            xdg: xdg.map(|s| s.to_os_string()),
            codex_home: None,
            copilot_home: None,
        }
    }

    #[test]
    fn instructions_paths_per_agent_and_scope() {
        let home = Path::new("/home/u");
        let xdg_s = if cfg!(windows) { "C:\\xdg" } else { "/xdg" };
        let xdg = std::ffi::OsStr::new(xdg_s);
        let cc = ctx(false, Some(home), None);
        assert_eq!(
            Agent::Claude.instructions_path(&cc).unwrap(),
            Path::new("/work/proj/CLAUDE.md")
        );
        let cg = ctx(true, Some(home), None);
        assert_eq!(
            Agent::Claude.instructions_path(&cg).unwrap(),
            Path::new("/home/u/.claude/CLAUDE.md")
        );
        assert_eq!(
            Agent::Codex.instructions_path(&cc).unwrap(),
            Path::new("/work/proj/AGENTS.md")
        );
        assert_eq!(
            Agent::Codex.instructions_path(&cg).unwrap(),
            Path::new("/home/u/.codex/AGENTS.md")
        );
        assert_eq!(
            Agent::Copilot.instructions_path(&cc).unwrap(),
            Path::new("/work/proj/.github/copilot-instructions.md")
        );
        assert_eq!(
            Agent::Copilot.instructions_path(&cg).unwrap(),
            Path::new("/home/u/.copilot/copilot-instructions.md")
        );
        assert_eq!(
            Agent::Cursor.instructions_path(&cc).unwrap(),
            Path::new("/work/proj/.cursor/rules/dene.mdc")
        );
        assert!(Agent::Cursor.instructions_path(&cg).is_err());
        assert_eq!(
            Agent::OpenCode.instructions_path(&cc).unwrap(),
            Path::new("/work/proj/AGENTS.md")
        );
        let cx = ctx(true, Some(home), Some(xdg));
        assert_eq!(
            Agent::OpenCode.instructions_path(&cx).unwrap(),
            PathBuf::from(xdg_s).join("opencode/AGENTS.md")
        );
        let cn = ctx(true, None, None);
        assert!(Agent::Claude.instructions_path(&cn).is_err());
        assert!(Agent::Codex.instructions_path(&cn).is_err());
        assert!(Agent::Copilot.instructions_path(&cn).is_err());
        assert!(Agent::OpenCode.instructions_path(&cn).is_err());
        let mut with_codex_home = ctx(true, None, None);
        let codex_custom = if cfg!(windows) {
            "C:\\custom-codex"
        } else {
            "/custom-codex"
        };
        with_codex_home.codex_home = Some(std::ffi::OsString::from(codex_custom));
        assert_eq!(
            Agent::Codex.instructions_path(&with_codex_home).unwrap(),
            PathBuf::from(codex_custom).join("AGENTS.md")
        );
        let mut with_copilot_home = ctx(true, None, None);
        let copilot_custom = if cfg!(windows) {
            "C:\\custom-copilot"
        } else {
            "/custom-copilot"
        };
        with_copilot_home.copilot_home = Some(std::ffi::OsString::from(copilot_custom));
        assert_eq!(
            Agent::Copilot
                .instructions_path(&with_copilot_home)
                .unwrap(),
            PathBuf::from(copilot_custom).join("copilot-instructions.md")
        );
    }
}
