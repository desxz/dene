// dene opencode plugin (managed by `dene init --opencode`)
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
