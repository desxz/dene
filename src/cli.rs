use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "dene",
    version,
    about = "Run commands, tests and local CI steps in isolated CoW snapshots",
    long_about = "dene runs a command inside a millisecond Copy-on-Write snapshot of the \
                  workspace. On success you can apply the changes; on failure the original \
                  tree stays clean. `hammer` reruns a test in parallel pristine snapshots \
                  to catch flaky tests; `ci` wraps GitHub Actions run: steps with automatic \
                  checkpoints."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Run one command in an isolated snapshot
    Run(RunArgs),
    /// Run a test command N times in parallel pristine snapshots
    Hammer(HammerArgs),
    /// Run a GitHub Actions workflow's run: steps with checkpoints
    Ci(CiArgs),
    /// Install dene into an AI coding agent (Claude Code, Codex, ...)
    Init(InitArgs),
    /// Agent hook entry point (invoked by agent hook settings, not by hand)
    Hook(HookArgs),
    /// Named whole-workspace snapshots for rolling back agent edits
    Checkpoint(CheckpointArgs),
    /// Restore the latest checkpoint (or a named one) — undo for agents
    Undo(UndoArgs),
    /// Serve MCP (stdio) tools: run_in_snapshot + checkpoint
    Mcp,
}

#[derive(clap::Args, Debug)]
pub struct RunArgs {
    /// Apply changes without asking when the command succeeds
    #[arg(short = 'y', long = "apply")]
    pub apply: bool,
    /// Always discard changes (dry-run / exploration)
    #[arg(long = "discard")]
    pub discard: bool,
    /// Disable the build-cache bypass (fully isolate target/, node_modules/, ...)
    #[arg(long = "no-cache-bypass")]
    pub no_cache_bypass: bool,
    /// Keep the sandbox directory after exit (for debugging)
    #[arg(long = "keep-sandbox")]
    pub keep_sandbox: bool,
    /// Stop the command after N seconds (SIGTERM to its process group, then SIGKILL)
    #[arg(long = "timeout", value_parser = clap::value_parser!(u64).range(1..))]
    pub timeout: Option<u64>,
    /// Emit a single JSON report (never prompts unless --apply is also given)
    #[arg(long = "json")]
    pub json: bool,
    /// Block network access for the command (macOS sandbox-exec /
    /// Linux netns; loopback included)
    #[arg(long = "no-network")]
    pub no_network: bool,
    /// Do not retain a pre-run checkpoint for `dene undo`
    #[arg(long = "no-retain")]
    pub no_retain: bool,
    /// Command to run, e.g. dene run -- cargo test
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
    pub command: Vec<String>,
}

#[derive(clap::Args, Debug)]
pub struct HammerArgs {
    /// Total number of runs
    #[arg(short = 'n', long = "runs", default_value_t = 20)]
    pub runs: usize,
    /// Parallel workers (default: half the logical cores, min 1)
    #[arg(short = 'j', long = "jobs")]
    pub jobs: Option<usize>,
    /// Stop launching new runs after the first failure
    #[arg(long = "fail-fast")]
    pub fail_fast: bool,
    /// Disable the build-cache bypass (fully isolate target/, node_modules/, ...)
    #[arg(long = "no-cache-bypass")]
    pub no_cache_bypass: bool,
    /// Kill each run after N seconds
    #[arg(long = "timeout", value_parser = clap::value_parser!(u64).range(1..))]
    pub timeout: Option<u64>,
    /// Block network access for every worker (macOS sandbox-exec /
    /// Linux netns; loopback included)
    #[arg(long = "no-network")]
    pub no_network: bool,
    /// Emit a JSON report
    #[arg(long = "json")]
    pub json: bool,
    /// Test command, e.g. dene hammer -n 30 -- pytest tests/
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
    pub command: Vec<String>,
}

#[derive(clap::Args, Debug)]
pub struct CiArgs {
    /// Path to the workflow YAML file
    pub workflow: PathBuf,
    /// Run only this job (default: all jobs in order)
    #[arg(long = "job")]
    pub job: Option<String>,
    /// Pause before every step ([Enter] run / [s]hell / [a]bort)
    #[arg(long = "step")]
    pub step: bool,
    /// Never apply the accumulated changes to the workspace at the end
    #[arg(long = "discard")]
    pub discard: bool,
    /// Disable the build-cache bypass
    #[arg(long = "no-cache-bypass")]
    pub no_cache_bypass: bool,
    /// Kill each step attempt after N seconds
    #[arg(long = "timeout", value_parser = clap::value_parser!(u64).range(1..))]
    pub timeout: Option<u64>,
    /// Block network access for every step (macOS sandbox-exec /
    /// Linux netns; loopback included). Recovery shells stay open.
    #[arg(long = "no-network")]
    pub no_network: bool,
    /// Emit a JSON report; failures abort without prompting
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(clap::Args, Debug)]
pub struct InitArgs {
    /// Claude Code: CLAUDE.md instructions (+ ~/.claude when --global)
    #[arg(long = "claude")]
    pub claude: bool,
    /// OpenAI Codex: AGENTS.md instructions
    #[arg(long = "codex")]
    pub codex: bool,
    /// GitHub Copilot: .github/copilot-instructions.md (+ ~/.copilot when --global)
    #[arg(long = "copilot")]
    pub copilot: bool,
    /// Cursor: .cursor/rules/dene.mdc (project only; --global installs the hook only)
    #[arg(long = "cursor")]
    pub cursor: bool,
    /// OpenCode: AGENTS.md instructions (+ TypeScript plugin in .opencode/plugins with --hook)
    #[arg(long = "opencode")]
    pub opencode: bool,
    /// Install at user level instead of the project (all agents; Cursor hook-only)
    #[arg(short = 'g', long = "global")]
    pub global: bool,
    /// Also register the transparent command hook for the selected agent(s)
    #[arg(long = "hook")]
    pub hook: bool,
    /// Remove a previous install (instructions block and hook, where installed)
    #[arg(long = "uninstall")]
    pub uninstall: bool,
    /// Print install status for the selected agents and exit
    #[arg(long = "show")]
    pub show: bool,
}

#[derive(clap::Args, Debug)]
pub struct CheckpointArgs {
    #[command(subcommand)]
    pub command: CheckpointCommands,
}

#[derive(Subcommand, Debug)]
pub enum CheckpointCommands {
    /// Snapshot the workspace under LABEL (default: generated)
    Create {
        #[arg(value_name = "LABEL")]
        label: Option<String>,
    },
    /// List this workspace's checkpoints
    List,
    /// Restore the workspace to LABEL's state (asks unless --yes)
    Restore {
        #[arg(value_name = "LABEL")]
        label: String,
        #[arg(short = 'y', long = "yes")]
        yes: bool,
    },
    /// Delete LABEL's snapshot
    Drop {
        #[arg(value_name = "LABEL")]
        label: String,
    },
    /// Show what changed since LABEL (default: latest checkpoint)
    Status {
        #[arg(value_name = "LABEL")]
        label: Option<String>,
    },
}

#[derive(clap::Args, Debug)]
pub struct UndoArgs {
    /// Checkpoint to restore (default: latest for this workspace)
    #[arg(value_name = "LABEL")]
    pub label: Option<String>,
    /// Skip the confirmation prompt
    #[arg(short = 'y', long = "yes")]
    pub yes: bool,
}

#[derive(clap::Args, Debug)]
pub struct HookArgs {
    /// Agent name whose hook protocol to serve (claude, codex, copilot, cursor, opencode)
    pub agent: String,
    /// OpenCode mode: the command to judge (single argv element)
    pub command: Vec<String>,
}
