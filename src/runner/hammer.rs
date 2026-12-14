use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use crate::backend::{create_snapshot, reset_worker, unique_sandbox_path};
use crate::cache_bypass::snapshot_excludes;
use crate::cli::HammerArgs;
use crate::runner::{command_env, current_workspace, exit_code, report_error, run_capture};
use crate::ui;

fn avg_duration_ms(results: &[RunResult]) -> u128 {
    if results.is_empty() {
        0
    } else {
        results.iter().map(|r| r.duration_ms).sum::<u128>() / results.len() as u128
    }
}

struct RunResult {
    run: usize,
    exit_code: i32,
    duration_ms: u128,
    stdout: String,
    stderr: String,
}

fn lock_results(m: &Mutex<Vec<RunResult>>) -> std::sync::MutexGuard<'_, Vec<RunResult>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn run(args: HammerArgs) -> i32 {
    if args.runs == 0 {
        return report_error("hammer", args.json, 2, "--runs must be at least 1");
    }
    let source = current_workspace();
    let source: PathBuf = source.canonicalize().unwrap_or(source);
    let bypass = !args.no_cache_bypass;
    let excludes = snapshot_excludes(&source, bypass);

    // Pristine base snapshot; every worker clones from it.
    let base = match create_snapshot(&source, &unique_sandbox_path(), &excludes) {
        Ok(h) => h,
        Err(e) => {
            return report_error(
                "hammer",
                args.json,
                1,
                format!("cannot create base snapshot: {e}"),
            );
        }
    };

    let total_runs = args.runs;
    let fail_fast = args.fail_fast;
    let jobs = args
        .jobs
        .unwrap_or_else(|| {
            let cores = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1);
            (cores / 2).max(1)
        })
        .max(1)
        .min(total_runs);

    let next = AtomicUsize::new(1);
    let any_failed = AtomicBool::new(false);
    let results: Mutex<Vec<RunResult>> = Mutex::new(Vec::new());

    std::thread::scope(|scope| {
        for _ in 0..jobs {
            let next = &next;
            let any_failed = &any_failed;
            let results = &results;
            let base = &base;
            let excludes = &excludes;
            let command = &args.command;
            let source = &source;
            scope.spawn(move || {
                // One reused worker sandbox per thread: iterations
                // after the first reset it from the base instead of
                // cloning again (reset falls back to a fresh clone
                // whenever anything looks off).
                let mut worker: Option<crate::backend::SnapshotHandle> = None;
                loop {
                    if crate::INTERRUPTED.load(Ordering::SeqCst)
                        || (fail_fast && any_failed.load(Ordering::SeqCst))
                    {
                        break;
                    }
                    let run_no = next.fetch_add(1, Ordering::SeqCst);
                    if run_no > total_runs {
                        break;
                    }
                    let reset_ok = worker
                        .as_mut()
                        .is_some_and(|w| reset_worker(base, w, excludes));
                    if !reset_ok {
                        match create_snapshot(base.path(), &unique_sandbox_path(), excludes) {
                            Ok(h) => worker = Some(h),
                            Err(e) => {
                                any_failed.store(true, Ordering::SeqCst);
                                lock_results(results).push(RunResult {
                                    run: run_no,
                                    exit_code: 1,
                                    duration_ms: 0,
                                    stdout: String::new(),
                                    stderr: format!("snapshot failed: {e}"),
                                });
                                continue;
                            }
                        }
                    }
                    let worker = worker.as_mut().unwrap();
                    let env = command_env(source, worker.path(), bypass);
                    let started = Instant::now();
                    let timeout = args.timeout.map(std::time::Duration::from_secs);
                    let (mut code, stdout, mut stderr) =
                        match run_capture(command, worker.path(), &env, timeout, args.no_network) {
                            Ok(cap) => {
                                let mut stderr = cap.stderr;
                                if cap.timed_out {
                                    stderr.push_str(&format!(
                                        "\n[dene hammer: timed out after {}s; process killed]\n",
                                        args.timeout.unwrap_or_default()
                                    ));
                                }
                                (exit_code(cap.status), cap.stdout, stderr)
                            }
                            Err(e) => (1, String::new(), format!("spawn failed: {e}")),
                        };
                    if code == 0
                        && let Err(e) = worker.verify_intact()
                    {
                        code = 1;
                        stderr.push_str(&format!("\nsnapshot integrity check failed: {e}\n"));
                    }
                    if code != 0 {
                        any_failed.store(true, Ordering::SeqCst);
                        if fail_fast {
                            // Cancel peers still in-flight instead of
                            // letting them run to completion; children
                            // spawned after this point die at registration.
                            crate::runner::cancel_children();
                        }
                    }
                    lock_results(results).push(RunResult {
                        run: run_no,
                        exit_code: code,
                        duration_ms: started.elapsed().as_millis(),
                        stdout,
                        stderr,
                    });
                }
            });
        }
    });

    let mut results = results.into_inner().unwrap_or_else(|e| e.into_inner());
    results.sort_by_key(|r| r.run);
    let completed = results.len();
    let passed = results.iter().filter(|r| r.exit_code == 0).count();
    let failed = completed - passed;
    let flaky = passed > 0 && failed > 0;
    let interrupted = crate::INTERRUPTED.load(Ordering::SeqCst);
    let avg_ms = avg_duration_ms(&results);

    let final_code = if interrupted {
        130
    } else if failed == 0 && completed == total_runs {
        0
    } else {
        1
    };

    if args.json {
        // Passing runs' output is noise; only report it for failures.
        let arr: Vec<serde_json::Value> = results
            .iter()
            .filter(|r| r.exit_code != 0)
            .map(|r| {
                serde_json::json!({
                    "run": r.run,
                    "exit_code": r.exit_code,
                    "duration_ms": r.duration_ms,
                    "stdout": r.stdout,
                    "stderr": r.stderr,
                })
            })
            .collect();
        let mut value = serde_json::Value::Object(crate::runner::envelope_map(
            "hammer",
            final_code == 0,
            final_code,
        ));
        let obj = value.as_object_mut().unwrap();
        obj.insert("runs".to_string(), total_runs.into());
        obj.insert("completed".to_string(), completed.into());
        obj.insert("passed".to_string(), passed.into());
        obj.insert("failed".to_string(), failed.into());
        obj.insert("flaky".to_string(), flaky.into());
        obj.insert(
            "deterministic_failure".to_string(),
            (passed == 0 && !interrupted).into(),
        );
        obj.insert("interrupted".to_string(), interrupted.into());
        obj.insert("avg_duration_ms".to_string(), serde_json::json!(avg_ms));
        obj.insert("results".to_string(), serde_json::Value::Array(arr));
        println!("{value}");
    } else if interrupted {
        println!(
            "{} Interrupted: {completed}/{total_runs} runs completed.",
            ui::yellow("⚠")
        );
    } else if passed == completed && completed > 0 {
        println!(
            "{} Deterministic: {passed}/{total_runs} runs passed (avg {avg_ms}ms).",
            ui::green("✔")
        );
    } else if flaky {
        let rate = failed as f64 * 100.0 / completed.max(1) as f64;
        println!(
            "{} FLAKY DETECTED: {passed} passed, {failed} failed ({rate:.1}% failure rate).",
            ui::yellow("⚠")
        );
    } else {
        println!(
            "{} Deterministic failure: 0/{total_runs} runs passed.",
            ui::red("✖")
        );
    }

    if !args.json && !interrupted {
        if let Some(first) = results.iter().find(|r| r.exit_code != 0) {
            println!(
                "First failing run (run {}, exit code {}):",
                first.run, first.exit_code
            );
            print!("{}", first.stdout);
            print!("{}", first.stderr);
            if !first.stdout.is_empty() && !first.stdout.ends_with('\n') {
                println!();
            }
            if !first.stderr.is_empty() && !first.stderr.ends_with('\n') {
                println!();
            }
        }
        if completed < total_runs {
            println!("(stopped early: {completed}/{total_runs} runs completed, --fail-fast)");
        }
    }

    final_code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(ms: u128) -> RunResult {
        RunResult {
            run: 1,
            exit_code: 0,
            duration_ms: ms,
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    #[test]
    fn avg_duration_of_empty_is_zero() {
        assert_eq!(avg_duration_ms(&[]), 0);
    }

    #[test]
    fn avg_duration_means_the_runs() {
        assert_eq!(avg_duration_ms(&[result(10), result(20), result(31)]), 20);
    }
}
