mod agent;
mod backend;
mod cache_bypass;
mod checkpoint;
mod cli;
mod diff_engine;
mod mcp;
mod parallel;
mod runner;
mod sha256;
mod ui;

use clap::Parser;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use cli::{Cli, Commands};

pub static INTERRUPTED: AtomicBool = AtomicBool::new(false);

fn install_signal_handler() {
    // On Ctrl+C / SIGTERM: interrupt every live child (run, ci shell, all
    // hammer workers) and let Drop-based cleanup remove the sandboxes.
    let _ = ctrlc::set_handler(|| {
        INTERRUPTED.store(true, Ordering::SeqCst);
        runner::interrupt_children();
    });
}

fn main() -> ExitCode {
    // Let a closed downstream pipe (e.g. `dene ... | head`) terminate us
    // quietly instead of panicking on the next println!.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    install_signal_handler();
    let cli = Cli::parse();
    let code = match cli.command {
        Commands::Run(args) => runner::single::run(args),
        Commands::Hammer(args) => runner::hammer::run(args),
        Commands::Ci(args) => runner::ci_yaml::run(args),
        Commands::Init(args) => agent::run(args),
        Commands::Hook(args) => agent::hook::run(args),
        Commands::Checkpoint(args) => checkpoint::run(args),
        Commands::Undo(args) => checkpoint::run_undo(args),
        Commands::Mcp => mcp::run(),
    };
    ExitCode::from(code.clamp(0, 255) as u8)
}
