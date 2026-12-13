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
    /// Agent hook entry point (invoked by Claude Code settings, not by hand)
    Hook(HookArgs),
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
    /// Kill the command after N seconds (exit code 137)
    #[arg(long = "timeout", value_parser = clap::value_parser!(u64).range(1..))]
    pub timeout: Option<u64>,
    /// Emit a single JSON report (never prompts unless --apply is also given)
    #[arg(long = "json")]
    pub json: bool,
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
    /// GitHub Copilot: .github/muse-instructions.md (project only)
    #[arg(long = "copilot")]
    pub copilot: bool,
    /// Cursor: .cursor/rules/dene.mdc (project only)
    #[arg(long = "cursor")]
    pub cursor: bool,
    /// OpenCode: TypeScript plugin in .opencode/plugins (or the OpenCode config dir with --global)
    #[arg(long = "opencode")]
    pub opencode: bool,
    /// Install at user level (~/.claude, ~/.codex) instead of the project
    #[arg(short = 'g', long = "global")]
    pub global: bool,
    /// Claude Code only: also register the PreToolUse Bash hook in settings.json
    #[arg(long = "hook")]
    pub hook: bool,
    /// Remove a previous install (instructions block and, for Claude, the hook)
    #[arg(long = "uninstall")]
    pub uninstall: bool,
    /// Print install status for the selected agents and exit
    #[arg(long = "show")]
    pub show: bool,
}

#[derive(clap::Args, Debug)]
pub struct HookArgs {
    /// Agent name whose hook protocol to serve (claude, opencode)
    pub agent: String,
    /// OpenCode mode: the agent name reported by the executing tool
    #[arg(long = "agent", value_name = "NAME")]
    pub agent_name: Option<String>,
    /// OpenCode mode: the command to judge (single argv element)
    pub command: Vec<String>,
}
