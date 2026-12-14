use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::backend::{SnapshotHandle, create_snapshot, unique_sandbox_path};
use crate::cache_bypass::{diff_excludes, snapshot_excludes};
use crate::cli::RunArgs;
use crate::diff_engine::{DiffReport, compute_diff, unified_diff};
use crate::runner::{
    apply_and_report, command_env, current_workspace, exit_code, report_error, run_inherit,
};
use crate::ui;

/// Diff the sandbox against the workspace, reusing the stat index
/// recorded at snapshot time when available (the common fast path).
fn diff_report(handle: &mut SnapshotHandle, source: &Path, excludes: &[PathBuf]) -> DiffReport {
    match handle.take_base_index() {
        Some(index) => {
            crate::diff_engine::compute_diff_indexed(index, source, handle.path(), excludes)
        }
        None => compute_diff(source, handle.path(), excludes),
    }
}

pub fn run(args: RunArgs) -> i32 {
    let source = current_workspace();
    let source: PathBuf = source.canonicalize().unwrap_or(source);
    let bypass = !args.no_cache_bypass;
    let excludes = snapshot_excludes(&source, bypass);
    let diff_excludes = diff_excludes(&source, bypass);

    let mut handle = match create_snapshot(&source, &unique_sandbox_path(), &excludes) {
        Ok(h) => h,
        Err(e) => {
            return crate::runner::report_error(
                "run",
                args.json,
                1,
                format!("cannot create sandbox: {e}"),
            );
        }
    };
    if args.keep_sandbox {
        handle.keep_sandbox();
        if !args.json {
            println!("Sandbox kept at: {}", handle.path().display());
            #[cfg(target_os = "linux")]
            if handle.is_overlay() {
                println!(
                    "Overlay mount left active; unmount with: fusermount3 -u {}",
                    handle.path().display()
                );
            }
        }
    }

    let env = command_env(&source, handle.path(), bypass);
    let started = Instant::now();
    let timeout = args.timeout.map(Duration::from_secs);
    let status = match run_inherit(&args.command, handle.path(), &env, timeout, args.no_network) {
        Ok(s) => s,
        Err(e) => {
            // Conventional codes: 127 when the executable does not exist.
            let code = if e.kind() == std::io::ErrorKind::NotFound {
                127
            } else {
                1
            };
            let message = format!("cannot execute '{}': {e}", args.command[0]);
            if args.json {
                let report = diff_report(&mut handle, &source, &diff_excludes);
                print_json(
                    &report,
                    code,
                    started.elapsed(),
                    &handle,
                    args.keep_sandbox,
                    ApplyOutcome {
                        applied: false,
                        failures: Vec::new(),
                        error: Some(message),
                    },
                    None,
                );
                return code;
            }
            return report_error("run", false, code, message);
        }
    };
    let code = exit_code(status);
    let elapsed = started.elapsed();
    // Hook mode: the agent is reading this output as tool context, so
    // keep it to the command's own output plus one failure line.
    let quiet = std::env::var_os("DENE_QUIET").is_some() && !args.json;
    if let Err(e) = handle.verify_intact() {
        return report_error(
            "run",
            args.json,
            1,
            format!("sandbox integrity check failed: {e}"),
        );
    }
    // The failure paths below never read the report (JSON mode
    // does), so skip the sandbox walk when it cannot be used.
    let report = if code != 0 && !args.json {
        crate::diff_engine::DiffReport::default()
    } else {
        diff_report(&mut handle, &source, &diff_excludes)
    };
    if report.incomplete && !args.json {
        eprintln!("dene: warning: some sandbox entries could not be read; refusing to apply");
    }

    if code != 0 {
        if args.json {
            print_json(
                &report,
                code,
                elapsed,
                &handle,
                args.keep_sandbox,
                ApplyOutcome {
                    applied: false,
                    failures: Vec::new(),
                    error: None,
                },
                None,
            );
        } else if quiet {
            eprintln!("dene: command failed (exit code {code}); workspace untouched");
        } else {
            println!(
                "{} Command failed (exit code {code}) after {:.2}s. Workspace untouched.",
                ui::red("✖"),
                elapsed.as_secs_f64()
            );
        }
        return code;
    }

    let apply_requested = args.apply && !args.discard;
    if args.json {
        let (failures, checkpoint) = if apply_requested {
            let checkpoint = maybe_retain(&source, &report, args.no_retain, quiet);
            (
                apply_and_report(handle.path(), &source, &report),
                checkpoint,
            )
        } else {
            (Vec::new(), None)
        };
        let complete = failures.is_empty();
        print_json(
            &report,
            0,
            elapsed,
            &handle,
            args.keep_sandbox,
            ApplyOutcome {
                applied: apply_requested && complete,
                failures,
                error: None,
            },
            checkpoint,
        );
        return if complete { 0 } else { 1 };
    }

    if quiet {
        if args.apply && !args.discard {
            let _ = maybe_retain(&source, &report, args.no_retain, quiet);
            let failures = apply_and_report(handle.path(), &source, &report);
            return if failures.is_empty() { 0 } else { 1 };
        }
        return 0;
    }

    println!(
        "{} Command succeeded ({:.2}s). Changes in isolated snapshot:",
        ui::green("✔"),
        elapsed.as_secs_f64()
    );
    ui::print_change_list(&report, &source, handle.path());

    if args.discard {
        println!("Changes discarded (--discard).");
        return 0;
    }
    if args.apply {
        return finish_apply(&handle, &source, &report, args.no_retain);
    }

    loop {
        match ui::prompt_line("Apply changes to workspace? [y/N/d]: ") {
            None => {
                println!("Changes discarded.");
                return 0;
            }
            Some(answer) => match answer.to_ascii_lowercase().as_str() {
                "y" | "yes" => {
                    return finish_apply(&handle, &source, &report, args.no_retain);
                }
                "d" | "diff" => {
                    let ud = unified_diff(&source, handle.path(), &report);
                    if ud.is_empty() {
                        println!("(no textual diff — changes are binary or empty)");
                    } else {
                        print!("{ud}");
                    }
                }
                "" | "n" | "no" => {
                    println!("Changes discarded.");
                    return 0;
                }
                _ => println!("Please answer y (apply), n (discard), or d (diff)."),
            },
        }
    }
}

/// Keep the pre-run state as an automatically pruned `run-…`
/// delta checkpoint, so `dene undo` can roll back a successful-
/// but-regretted command. Called right before applying: the
/// workspace still holds the pre-images, and only those paths
/// are copied (O(changed bytes), engine-independent).
/// Best-effort: retention failure never fails the run.
fn maybe_retain(
    source: &Path,
    report: &DiffReport,
    no_retain: bool,
    quiet: bool,
) -> Option<String> {
    crate::checkpoint::try_retain_delta(source, report, quiet, no_retain)
}

fn finish_apply(
    handle: &SnapshotHandle,
    source: &Path,
    report: &DiffReport,
    no_retain: bool,
) -> i32 {
    let checkpoint = maybe_retain(source, report, no_retain, false);
    let failures = apply_and_report(handle.path(), source, report);
    if failures.is_empty() {
        println!("{} Applied to workspace.", ui::green("✔"));
        if let Some(label) = checkpoint {
            println!("  Pre-run checkpoint {label} kept — dene undo restores it");
        }
        0
    } else {
        println!(
            "{} Command succeeded, but {} change(s) could not be applied. Workspace left partially updated.",
            ui::red("✖"),
            failures.len()
        );
        1
    }
}

struct ApplyOutcome {
    applied: bool,
    failures: Vec<String>,
    error: Option<String>,
}

fn print_json(
    report: &DiffReport,
    code: i32,
    elapsed: Duration,
    handle: &SnapshotHandle,
    keep_sandbox: bool,
    outcome: ApplyOutcome,
    checkpoint: Option<String>,
) {
    let mut value = serde_json::Value::Object(crate::runner::envelope_map(
        "run",
        code == 0 && outcome.failures.is_empty(),
        code,
    ));
    let obj = value.as_object_mut().unwrap();
    obj.insert(
        "duration_ms".to_string(),
        serde_json::json!(elapsed.as_millis()),
    );
    obj.insert("applied".to_string(), outcome.applied.into());
    obj.insert(
        "apply_failures".to_string(),
        serde_json::json!(outcome.failures),
    );
    obj.insert(
        "sandbox".to_string(),
        if keep_sandbox {
            serde_json::Value::String(handle.path().to_string_lossy().into_owned())
        } else {
            serde_json::Value::Null
        },
    );
    crate::runner::merge_report(&mut value, report);
    let obj = value.as_object_mut().unwrap();
    if let Some(error) = outcome.error {
        obj.insert("error".to_string(), serde_json::Value::String(error));
    }
    obj.insert(
        "checkpoint".to_string(),
        match &checkpoint {
            Some(label) => serde_json::json!({ "label": label, "kind": "run" }),
            None => serde_json::Value::Null,
        },
    );
    println!("{value}");
}
