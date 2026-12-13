//! OpenCode integration: install/show/uninstall of the TypeScript
//! plugin that delegates to `dene hook opencode`.
//!
//! Modelled on rtk's OpenCode plugin: a thin shim registers both the
//! OpenCode 2.x (`execute.before` via `setup`) and 1.x
//! (`tool.execute.before` via `server()`) entrypoints, resolves the
//! dene binary (PATH → $DENE_BIN → standard install dirs), probes
//! capability with `hook opencode --help`, appends dene's directory
//! to the shell PATH, and fails open on any error.

use std::fs;
use std::path::{Path, PathBuf};

use crate::runner::report_error;
use crate::ui;

/// The plugin shipped by `dene init --opencode`. All rewrite
/// decisions stay in the binary (`dene hook opencode`); this file
/// only adapts OpenCode's plugin protocol to it.
const PLUGIN_TS: &str = r##"// dene opencode plugin (managed by `dene init --opencode`)
import { execFile } from "node:child_process";
import { existsSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { basename, delimiter, dirname, isAbsolute, join } from "node:path";

type Answer = { command?: string };

let cachedDenePath: string | null = null;
let probedBin: { bin: string; capable: boolean } | null = null;

function probeDirs(dirs: string[]): string | null {
  for (const dir of dirs) {
    const fullPath = join(dir, "dene");
    try {
      if (existsSync(fullPath) && !statSync(fullPath).isDirectory()) return fullPath;
    } catch {
      continue;
    }
  }
  return null;
}

function candidateDirs(): string[] {
  const home = homedir();
  return [
    join(home, ".cargo", "bin"),
    join(home, ".local", "bin"),
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/usr/bin",
  ];
}

/**
 * Resolves the dene binary: PATH first (it is the `dene` every
 * rewritten command will run), then $DENE_BIN when it is an absolute
 * path to a file named dene, then the standard install directories.
 * A directory named `dene` is skipped rather than returned.
 */
export function resolveDenePath(): string | null {
  if (cachedDenePath && existsSync(cachedDenePath)) return cachedDenePath;
  const fromPath = probeDirs((process.env.PATH ?? "").split(delimiter).filter(Boolean));
  if (fromPath) return (cachedDenePath = fromPath);
  const deneBinEnv = process.env.DENE_BIN;
  if (deneBinEnv && isAbsolute(deneBinEnv) && basename(deneBinEnv) === "dene") {
    try {
      if (existsSync(deneBinEnv) && !statSync(deneBinEnv).isDirectory()) {
        return (cachedDenePath = deneBinEnv);
      }
    } catch {
      // fall through to the candidate directories
    }
  }
  return (cachedDenePath = probeDirs(candidateDirs()));
}

/**
 * Probes for the `dene hook opencode` subcommand specifically:
 * `hook opencode --help` exits 0 with it and 2 without (clap usage
 * error), which separates capable binaries from older ones that a
 * version banner cannot distinguish. Cached per binary.
 */
export function probeDeneHook(deneBin: string): Promise<boolean> {
  if (probedBin?.bin === deneBin) return Promise.resolve(probedBin.capable);
  return new Promise((resolve) => {
    execFile(
      deneBin,
      ["hook", "opencode", "--help"],
      { encoding: "utf8", timeout: 3000, windowsHide: true },
      (error) => {
        if (error) return resolve(false);
        probedBin = { bin: deneBin, capable: true };
        resolve(true);
      }
    );
  });
}

/**
 * Invokes `dene hook opencode [--agent <name>] <command>` and returns
 * the rewritten command, or null to pass the original through.
 * Any failure (non-zero exit, timeout, non-JSON stdout) resolves to
 * null: a broken dene never blocks the tool call.
 */
export function runHookOpencode(
  deneBin: string,
  command: string,
  agent?: string,
  timeoutMs = 3000
): Promise<string | null> {
  const argv = ["hook", "opencode"];
  if (agent) argv.push("--agent", agent);
  argv.push(command);
  return new Promise((resolve) => {
    execFile(deneBin, argv, { encoding: "utf8", timeout: timeoutMs, windowsHide: true }, (error, stdout) => {
      if (error) return resolve(null);
      let answer: Answer;
      try {
        answer = JSON.parse(String(stdout ?? "").trim() || "{}");
      } catch {
        return resolve(null);
      }
      const rewritten = typeof answer?.command === "string" ? answer.command.trim() : "";
      resolve(rewritten && rewritten !== command ? rewritten : null);
    });
  });
}

export async function tryRewriteCommand(
  toolName: string,
  command: unknown,
  agent?: string
): Promise<string | null> {
  const tool = String(toolName ?? "").toLowerCase();
  if ((tool !== "bash" && tool !== "shell") || typeof command !== "string" || !command.trim()) {
    return null;
  }
  // Session-wide off switch (the per-command DENE_NO_HOOK=1 prefix is
  // handled inside dene itself, like rtk's RTK_DISABLED dual semantics).
  if (process.env.DENE_NO_HOOK === "1") return null;
  const deneBin = resolveDenePath();
  if (!deneBin) return null;
  if (!(await probeDeneHook(deneBin))) return null;
  try {
    return await runHookOpencode(deneBin, command, agent);
  } catch {
    return null;
  }
}

async function handleToolHook(tool: unknown, container: any, agent?: string) {
  if (!container || typeof container !== "object") return;
  const rewritten = await tryRewriteCommand(String(tool ?? ""), container.command, agent);
  if (rewritten) container.command = rewritten;
}

/**
 * Appends dene's directory to the spawned shell's PATH if absent, so
 * the bare `dene` in rewritten commands resolves to the same binary
 * that judged them. Appending (not prepending) keeps existing PATH
 * resolution unchanged.
 */
export function appendDeneDirToPath(env: Record<string, any>, deneDir: string): void {
  const currentPath = env.PATH ?? process.env.PATH ?? "";
  if (currentPath) {
    if (!currentPath.split(delimiter).includes(deneDir)) {
      env.PATH = `${currentPath}${delimiter}${deneDir}`;
    }
  } else {
    env.PATH = deneDir;
  }
}

async function ensureDeneUsable(): Promise<string | null> {
  const deneBin = resolveDenePath();
  if (!deneBin) {
    console.warn("[dene] dene binary not found (checked PATH, DENE_BIN and the standard install directories) — plugin disabled");
    return null;
  }
  if (!(await probeDeneHook(deneBin))) {
    console.warn(`[dene] ${deneBin} has no \`dene hook opencode\` subcommand — plugin disabled`);
    return null;
  }
  return deneBin;
}

/**
 * dene OpenCode plugin. OpenCode 2.x loads the object form via
 * `setup(ctx)`; OpenCode 1.x (>= 1.18.29) calls `server()`. Both
 * entrypoints register the same in-place command rewrite.
 */
const DeneOpenCodePlugin = {
  id: "dene",

  async setup(ctx: any) {
    const deneBin = await ensureDeneUsable();
    if (!deneBin) return;
    const deneDir = dirname(deneBin);
    await ctx?.shell?.hook?.("create.before", (e: any) => {
      if (!e) return;
      if (!e.env) e.env = {};
      appendDeneDirToPath(e.env, deneDir);
    });
    await ctx?.tool?.hook?.("execute.before", (e: any) =>
      handleToolHook(e?.tool, e?.input, typeof e?.agent === "string" ? e.agent : undefined)
    );
  },

  async server() {
    const deneBin = await ensureDeneUsable();
    if (!deneBin) return {};
    const deneDir = dirname(deneBin);
    return {
      "shell.env": (input: any, output: any) => {
        if (!output) return;
        if (!output.env) output.env = {};
        appendDeneDirToPath(output.env, deneDir);
      },
      "tool.execute.before": (input: any, output: any) =>
        handleToolHook(input?.tool, output?.args),
    };
  },
};

export default DeneOpenCodePlugin;
export { DeneOpenCodePlugin };
"##;

fn opencode_config_dir(home: Option<&Path>, xdg: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    if let Some(x) = xdg.filter(|v| !v.is_empty()) {
        let p = PathBuf::from(x);
        if p.is_absolute() {
            return Some(p.join("opencode"));
        }
    }
    home.map(|h| h.join(".config/opencode"))
}

fn opencode_plugin_path(
    global: bool,
    cwd: &Path,
    home: Option<&Path>,
    xdg: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    if global {
        let base = opencode_config_dir(home, xdg)
            .ok_or("HOME is not set and XDG_CONFIG_HOME is not set; cannot resolve the OpenCode config directory")?;
        Ok(base.join("plugins/dene.ts"))
    } else {
        Ok(cwd.join(".opencode/plugins/dene.ts"))
    }
}

fn parse_opencode_version(output: &str) -> Option<(u32, u32, u32)> {
    let start = output.find(|c: char| c.is_ascii_digit())?;
    let slice = &output[start..];
    let end = slice
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(slice.len());
    let mut parts = slice[..end].split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    let patch: u32 = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

fn opencode_supported(version: (u32, u32, u32)) -> bool {
    version >= (1, 18, 29)
}

fn find_in_path(name: &str, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let dirs = path_var?;
    std::env::split_paths(dirs)
        .map(|dir| dir.join(name))
        .find(|cand| cand.exists())
}

fn detect_opencode_version() -> Option<(u32, u32, u32)> {
    let bin = find_in_path("opencode", std::env::var_os("PATH").as_deref())?;
    let out = std::process::Command::new(&bin)
        .arg("--version")
        .output()
        .ok()?;
    parse_opencode_version(&String::from_utf8_lossy(&out.stdout))
}

pub(crate) fn show(global: bool, cwd: &Path, home: Option<&Path>, xdg: Option<&std::ffi::OsStr>) {
    match opencode_plugin_path(global, cwd, home, xdg) {
        Ok(path) => {
            let installed = fs::read_to_string(&path)
                .map(|c| c.contains("\"hook\", \"opencode\""))
                .unwrap_or(false);
            println!(
                "OpenCode: {} ({})",
                if installed {
                    "installed"
                } else {
                    "not installed"
                },
                path.display()
            );
        }
        Err(m) => println!("OpenCode: unavailable ({m})"),
    }
}

pub(crate) fn install(
    global: bool,
    cwd: &Path,
    home: Option<&Path>,
    xdg: Option<&std::ffi::OsStr>,
) -> i32 {
    let path = match opencode_plugin_path(global, cwd, home, xdg) {
        Ok(p) => p,
        Err(m) => return report_error("init", false, 1, m),
    };
    if let Some(v) = detect_opencode_version()
        && !opencode_supported(v)
    {
        return report_error(
            "init",
            false,
            1,
            format!(
                "OpenCode {}.{}.{} is too old: the dene plugin needs >= 1.18.29",
                v.0, v.1, v.2
            ),
        );
    }
    let existing = match fs::read_to_string(&path) {
        Ok(c) => Some(c),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return report_error(
                "init",
                false,
                1,
                format!("cannot read {}: {e}", path.display()),
            );
        }
    };
    match existing {
        Some(content) if content.trim() == PLUGIN_TS.trim() => {
            println!(
                "dene: OpenCode plugin already installed at {}",
                path.display()
            );
            0
        }
        Some(_) => report_error(
            "init",
            false,
            1,
            format!(
                "refusing to overwrite modified plugin file at {}",
                path.display()
            ),
        ),
        None => {
            let parent = path.parent().unwrap_or_else(|| Path::new("."));
            let write_result = fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))
                .and_then(|()| {
                    fs::write(&path, PLUGIN_TS)
                        .map_err(|e| format!("cannot write {}: {e}", path.display()))
                });
            match write_result {
                Ok(()) => {
                    println!(
                        "{} dene: installed OpenCode plugin in {}",
                        ui::green("✔"),
                        path.display()
                    );
                    0
                }
                Err(m) => report_error("init", false, 1, m),
            }
        }
    }
}

pub(crate) fn uninstall(
    global: bool,
    cwd: &Path,
    home: Option<&Path>,
    xdg: Option<&std::ffi::OsStr>,
) -> i32 {
    let path = match opencode_plugin_path(global, cwd, home, xdg) {
        Ok(p) => p,
        Err(m) => return report_error("init", false, 1, m),
    };
    match fs::read_to_string(&path) {
        Ok(content) if content.trim() == PLUGIN_TS.trim() => {
            match fs::remove_file(&path)
                .map_err(|e| format!("cannot remove {}: {e}", path.display()))
            {
                Ok(()) => {
                    println!(
                        "{} dene: removed OpenCode plugin from {}",
                        ui::green("✔"),
                        path.display()
                    );
                    0
                }
                Err(m) => report_error("init", false, 1, m),
            }
        }
        Ok(_) => {
            println!(
                "dene: OpenCode plugin file was modified; leaving it in place at {}",
                path.display()
            );
            0
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("dene: no OpenCode plugin found at {}", path.display());
            0
        }
        Err(e) => report_error(
            "init",
            false,
            1,
            format!("cannot read {}: {e}", path.display()),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_paths_and_version_helpers() {
        let home = Path::new("/home/u");
        assert_eq!(
            opencode_config_dir(Some(home), Some(std::ffi::OsStr::new("/xdg"))).unwrap(),
            Path::new("/xdg/opencode")
        );
        assert_eq!(
            opencode_config_dir(Some(home), Some(std::ffi::OsStr::new("relative"))).unwrap(),
            Path::new("/home/u/.config/opencode")
        );
        assert_eq!(
            opencode_config_dir(Some(home), Some(std::ffi::OsStr::new(""))).unwrap(),
            Path::new("/home/u/.config/opencode")
        );
        assert_eq!(
            opencode_config_dir(Some(home), None).unwrap(),
            Path::new("/home/u/.config/opencode")
        );
        assert_eq!(opencode_config_dir(None, None), None);
        let cwd = Path::new("/work/proj");
        assert_eq!(
            opencode_plugin_path(false, cwd, Some(home), None).unwrap(),
            Path::new("/work/proj/.opencode/plugins/dene.ts")
        );
        assert_eq!(
            opencode_plugin_path(true, cwd, Some(home), None).unwrap(),
            Path::new("/home/u/.config/opencode/plugins/dene.ts")
        );
        assert!(opencode_plugin_path(true, cwd, None, None).is_err());

        assert_eq!(parse_opencode_version("opencode v2.5.1"), Some((2, 5, 1)));
        assert_eq!(parse_opencode_version("1.18.29"), Some((1, 18, 29)));
        assert_eq!(parse_opencode_version("garbage"), None);
        assert_eq!(parse_opencode_version("1.2"), None);
        assert!(!opencode_supported((1, 18, 28)));
        assert!(opencode_supported((1, 18, 29)));
        assert!(opencode_supported((2, 0, 0)));
    }

    #[test]
    fn find_in_path_searches_in_order() {
        let root = std::env::temp_dir().join(format!("dene-findpath-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("b/opencode"), "#!/bin/sh\n").unwrap();
        let path = std::env::join_paths([root.join("a"), root.join("b")]).unwrap();
        assert_eq!(
            find_in_path("opencode", Some(path.as_os_str())),
            Some(root.join("b/opencode"))
        );
        assert_eq!(find_in_path("opencode", None), None);
        assert_eq!(find_in_path("missing-tool", Some(path.as_os_str())), None);
        let _ = fs::remove_dir_all(&root);
    }
}
