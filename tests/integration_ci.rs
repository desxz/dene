#![cfg(unix)]
mod common;

use common::{Proj, combined, wait_timeout};
use std::io::Write;
use std::process::{Command, Stdio};
const BASIC: &str = r#"
name: CI
on: [push]
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Make file
        run: printf 'hello\n' > made.txt
      - name: Env check
        run: test "$FOO" = bar && printf 'foo-ok\n' > foo.txt
        env:
          FOO: bar
"#;

#[test]
fn ci_skips_uses_runs_steps_and_applies() {
    let p = Proj::new("ci-basic");
    p.write("src.txt", "hello\n").write("ci.yml", BASIC);
    let out = p.dene(&["ci", "ci.yml"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let text = combined(&out);
    assert!(
        text.contains("Skipping remote action: actions/checkout@v4"),
        "{text}"
    );
    assert_eq!(p.read("made.txt").as_deref(), Some("hello\n"));
    assert_eq!(p.read("foo.txt").as_deref(), Some("foo-ok\n"));
}

const BLOCK: &str = r#"
jobs:
  build:
    env:
      GREETING: from-job
    steps:
      - name: Block scalar
        run: |
          printf '%s\n' "$GREETING" > greet.txt
          printf 'second line\n' >> greet.txt
"#;

#[test]
fn ci_block_scalar_and_job_env() {
    let p = Proj::new("ci-block");
    p.write("ci.yml", BLOCK);
    let out = p.dene(&["ci", "ci.yml"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(
        p.read("greet.txt").as_deref(),
        Some("from-job\nsecond line\n")
    );
}

const FAILING: &str = r#"
jobs:
  build:
    steps:
      - run: printf 'a\n' > a.txt
      - name: Boom
        run: |
          printf 'b\n' > b.txt
          exit 7
"#;

#[test]
fn ci_abort_discards_everything_and_preserves_exit_code() {
    let p = Proj::new("ci-abort");
    p.write("ci.yml", FAILING);
    let out = p.dene(&["ci", "ci.yml"], "a\n");
    assert_eq!(out.status.code(), Some(7), "{}", combined(&out));
    assert!(!p.exists("a.txt"), "aborted ci leaked step 1 changes");
    assert!(!p.exists("b.txt"));
}

#[test]
fn ci_eof_on_prompt_aborts_instead_of_hanging() {
    let p = Proj::new("ci-eof");
    p.write("ci.yml", FAILING);
    let out = p.dene(&["ci", "ci.yml"], "");
    assert_eq!(out.status.code(), Some(7), "{}", combined(&out));
    assert!(!p.exists("b.txt"));
}

#[test]
fn ci_json_failure_reports_failed_step() {
    let p = Proj::new("ci-json-fail");
    p.write("ci.yml", FAILING);
    let out = p.dene(&["ci", "--json", "ci.yml"], "");
    assert_eq!(out.status.code(), Some(7), "{}", combined(&out));
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout must be pure JSON");
    assert_eq!(v["success"], serde_json::json!(false));
    assert_eq!(v["exit_code"], serde_json::json!(7));
    assert_eq!(v["failed_step"]["name"], serde_json::json!("Boom"));
    assert_eq!(v["command"], serde_json::json!("ci"));
    assert_eq!(v["schema_version"], serde_json::json!(1));
    assert_eq!(v["applied"], serde_json::json!(false));
    assert!(
        v["discarded_changes"]["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "a.txt")
    );
    assert!(!p.exists("a.txt"), "aborted ci leaked step 1 changes");
    assert!(!p.exists("b.txt"));
}

#[test]
fn ci_json_missing_file_is_json_error() {
    let p = Proj::new("ci-json-missing");
    let out = p.dene(&["ci", "--json", "nope.yml"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout must be pure JSON");
    assert_eq!(v["success"], serde_json::json!(false));
    assert_eq!(v["command"], serde_json::json!("ci"));
    assert!(v["error"].as_str().is_some_and(|e| e.contains("nope.yml")));
}

#[test]
fn ci_json_success_shape() {
    let p = Proj::new("ci-json-ok");
    p.write("ci.yml", BASIC);
    let out = p.dene(&["ci", "--json", "ci.yml"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout must be pure JSON");
    assert_eq!(v["command"], serde_json::json!("ci"));
    assert_eq!(v["schema_version"], serde_json::json!(1));
    assert_eq!(v["success"], serde_json::json!(true));
    assert_eq!(v["applied"], serde_json::json!(true));
    assert!(
        v["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "made.txt")
    );
}

const RETRY: &str = r#"
jobs:
  build:
    steps:
      - run: |
          printf 'x\n' >> target/count
          c=$(wc -l < target/count | tr -d ' ')
          if [ "$c" = "1" ]; then printf 'junk\n' > junk.txt; mkdir junkdir; exit 1; fi
          if [ -d junkdir ]; then exit 3; fi
          printf 'ok\n' > final.txt
"#;

#[test]
fn ci_rollback_and_retry_recovers() {
    let p = Proj::new("ci-retry");
    p.write("target/.keep", "").write("ci.yml", RETRY);
    let out = p.dene(&["ci", "ci.yml"], "r\n");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("final.txt").as_deref(), Some("ok\n"));
    assert!(
        !p.exists("junk.txt"),
        "rollback did not undo the failed step"
    );
    assert!(
        !p.exists("junkdir"),
        "rollback left the failed step's directory"
    );
}

#[test]
fn ci_shell_in_snapshot_then_abort() {
    let p = Proj::new("ci-shell");
    p.write("ci.yml", FAILING);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dene"));
    cmd.args(["ci", "ci.yml"])
        .current_dir(&p.dir)
        .env("TMPDIR", &p.tmpdir)
        .env("SHELL", "/bin/sh")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"s\nprintf 'seen\\n' > shell.txt\nexit\na\n")
        .unwrap();
    drop(child.stdin.take());
    let out = wait_timeout(child, 20);
    assert_eq!(out.status.code(), Some(7), "{}", combined(&out));
    assert!(
        !p.exists("shell.txt"),
        "abort after shell leaked sandbox changes"
    );
    assert!(!p.exists("a.txt"));
}

const MATRIX: &str = r#"
jobs:
  build:
    strategy:
      matrix:
        os: [alpha, beta]
    steps:
      - run: |
          mkdir -p sub
      - working-directory: sub
        run: printf '%s\n' '${{ matrix.os }}' > where.txt
"#;

#[test]
fn ci_matrix_and_working_directory() {
    let p = Proj::new("ci-matrix");
    p.write("ci.yml", MATRIX);
    let out = p.dene(&["ci", "ci.yml"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("build (os=beta)"),
        "{}",
        combined(&out)
    );
    // Last combo wins in the shared workspace; wd step landed in sub/.
    assert_eq!(p.read("sub/where.txt").as_deref(), Some("beta\n"));
}

const ANCHOR: &str = r#"
shared: &shared-env
  FOO: from-anchor
jobs:
  build:
    env: *shared-env
    steps:
      - name: Anchored run
        run: &script |
          printf '%s\n' "$FOO" > anchor.txt
      - run: *script
"#;

#[test]
fn ci_yaml_anchors_are_resolved() {
    let p = Proj::new("ci-anchor");
    p.write("ci.yml", ANCHOR);
    let out = p.dene(&["ci", "ci.yml"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("anchor.txt").as_deref(), Some("from-anchor\n"));
}

#[test]
fn ci_json_spawn_error_stays_json() {
    let p = Proj::new("ci-spawn-err");
    p.write(
        "ci.yml",
        r#"
jobs:
  build:
    steps:
      - name: Bad working dir
        working-directory: does-not-exist
        run: echo hi
"#,
    );
    let out = p.dene(&["ci", "--json", "ci.yml"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout must be pure JSON");
    assert_eq!(v["success"], serde_json::json!(false));
    assert_eq!(v["exit_code"], serde_json::json!(1));
    assert_eq!(
        v["failed_step"]["name"],
        serde_json::json!("Bad working dir")
    );
    assert!(
        v["stderr"]
            .as_str()
            .is_some_and(|s| s.contains("cannot start step")),
        "{v}"
    );
}

const ENV_LAYERS: &str = r#"
env:
  FOO: workflow
jobs:
  build:
    env:
      FOO: job
    steps:
      - run: printf '%s\n' "$FOO" > runtime.txt
      - env:
          FOO: step
        run: printf '%s\n' "$FOO" '${{ env.FOO }}' > subst.txt
"#;

#[test]
fn ci_env_last_layer_wins_for_shell_and_expressions() {
    let p = Proj::new("ci-env-layers");
    p.write("ci.yml", ENV_LAYERS);
    let out = p.dene(&["ci", "ci.yml"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("runtime.txt").as_deref(), Some("job\n"));
    assert_eq!(p.read("subst.txt").as_deref(), Some("step\nstep\n"));
}

const TWO_JOBS: &str = r#"
jobs:
  first:
    steps:
      - run: printf '1\n' > first.txt
  second:
    steps:
      - run: printf '2\n' > second.txt
"#;

#[test]
fn ci_job_filter_runs_only_that_job() {
    let p = Proj::new("ci-job");
    p.write("ci.yml", TWO_JOBS);
    let out = p.dene(&["ci", "ci.yml", "--job", "second"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(!p.exists("first.txt"));
    assert_eq!(p.read("second.txt").as_deref(), Some("2\n"));
}

#[test]
fn ci_step_pause_proceeds_and_abort_letters() {
    let p = Proj::new("ci-step-proceed");
    p.write(
        "ci.yml",
        "jobs:\n  b:\n    steps:\n      - run: printf 'x\\n' > made.txt\n",
    );
    let out = p.dene(&["ci", "--step", "ci.yml"], "\n");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("made.txt").as_deref(), Some("x\n"));

    let p = Proj::new("ci-step-abort");
    p.write(
        "ci.yml",
        "jobs:\n  b:\n    steps:\n      - run: printf 'x\\n' > made.txt\n",
    );
    let out = p.dene(&["ci", "--step", "ci.yml"], "a\n");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("Aborted before step"),
        "{}",
        combined(&out)
    );
    assert!(!p.exists("made.txt"));

    let p = Proj::new("ci-step-eof");
    p.write(
        "ci.yml",
        "jobs:\n  b:\n    steps:\n      - run: printf 'x\\n' > made.txt\n",
    );
    let out = p.dene(&["ci", "--step", "ci.yml"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("Aborted (EOF)"),
        "{}",
        combined(&out)
    );
    assert!(!p.exists("made.txt"));
}

#[test]
fn ci_step_shell_then_proceed() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let p = Proj::new("ci-step-shell");
    p.write(
        "ci.yml",
        "jobs:\n  b:\n    steps:\n      - run: printf 'step\\n' > step.txt\n",
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_dene"))
        .args(["ci", "--step", "ci.yml"])
        .current_dir(&p.dir)
        .env("TMPDIR", &p.tmpdir)
        .env("SHELL", "/bin/sh")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Stage the writes: a shell with buffered stdin (dash) would
    // otherwise swallow the final blank line before dene's next
    // prompt reads it. Real terminals never have this problem.
    let stdin = child.stdin.as_mut().unwrap();
    stdin.write_all(b"s\n").unwrap();
    stdin.flush().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    stdin
        .write_all(b"printf 'from-shell\\n' > shellstep.txt\nexit\n")
        .unwrap();
    stdin.flush().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    stdin.write_all(b"\n").unwrap();
    stdin.flush().unwrap();
    drop(child.stdin.take());
    let out = wait_timeout(child, 20);
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("shellstep.txt").as_deref(), Some("from-shell\n"));
    assert_eq!(p.read("step.txt").as_deref(), Some("step\n"));
}

#[test]
fn ci_timeout_json_reports_timed_out_step() {
    let p = Proj::new("ci-timeout-json");
    p.write(
        "ci.yml",
        "jobs:\n  b:\n    steps:\n      - name: Slow\n        run: sleep 5\n",
    );
    let out = p.dene(&["ci", "--json", "--timeout", "1", "ci.yml"], "");
    assert_eq!(out.status.code(), Some(143), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["stderr"]
            .as_str()
            .is_some_and(|s| s.contains("step timed out")),
        "{v}"
    );
}

#[test]
fn ci_spawn_error_nonjson_reports_and_aborts() {
    let p = Proj::new("ci-spawn-plain");
    p.write(
        "ci.yml",
        r#"
jobs:
  build:
    steps:
      - name: Bad wd
        working-directory: missing-dir
        run: echo hi
"#,
    );
    let out = p.dene(&["ci", "ci.yml"], "a\n");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let text = combined(&out);
    assert!(text.contains("cannot start step"), "{text}");
    assert!(text.contains("failed"), "{text}");
}

const ROLLBACK_FAIL: &str = r#"
jobs:
  build:
    steps:
      - run: |
          printf 'x\n' >> target/count
          c=$(wc -l < target/count | tr -d ' ')
          if [ "$c" = "1" ]; then mkdir ro; printf 'x\n' > ro/f.txt; chmod 555 ro; exit 1; fi
          chmod 755 ro; rm -rf ro; printf 'ok\n' > final.txt
"#;

#[test]
fn ci_rollback_failures_are_reported_and_retry_recovers() {
    let p = Proj::new("ci-rollback-fail");
    p.write("target/.keep", "").write("ci.yml", ROLLBACK_FAIL);
    let out = p.dene(&["ci", "ci.yml"], "r\n");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("Rollback failed"),
        "{}",
        combined(&out)
    );
    assert_eq!(p.read("final.txt").as_deref(), Some("ok\n"));
    assert!(!p.exists("ro"));
}

#[test]
fn ci_json_discard_success_shape() {
    let p = Proj::new("ci-json-discard");
    p.write("ci.yml", BASIC);
    let out = p.dene(&["ci", "--json", "--discard", "ci.yml"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["applied"], serde_json::json!(false));
    assert_eq!(v["success"], serde_json::json!(true));
    assert!(!p.exists("made.txt"), "discarded ci leaked changes");
}

#[cfg(unix)]
#[test]
fn ci_apply_failure_nonjson_exits_1() {
    use std::os::unix::fs::PermissionsExt;
    let p = Proj::new("ci-applyfail");
    p.write("ro/.keep", "");
    p.write(
        "ci.yml",
        "jobs:\n  b:\n    steps:\n      - run: chmod 755 ro && printf 'x\\n' > ro/new.txt\n",
    );
    std::fs::set_permissions(p.dir.join("ro"), std::fs::Permissions::from_mode(0o555)).unwrap();
    let out = p.dene(&["ci", "ci.yml"], "");
    std::fs::set_permissions(p.dir.join("ro"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("could not be applied"),
        "{}",
        combined(&out)
    );
    assert!(!p.exists("ro/new.txt"));
}

#[cfg(unix)]
#[test]
fn ci_checkpoint_failure_is_reported() {
    if common::running_as_root() {
        return;
    }
    let p = Proj::new("ci-ckptfail");
    p.write(
        "ci.yml",
        r#"
jobs:
  build:
    steps:
      - run: |
          mkdir locked
          printf 'x\n' > locked/f.txt
          chmod 000 locked
      - run: echo never
"#,
    );
    let out = p.dene(&["ci", "ci.yml"], "");
    // The locked dir only ever existed inside the discarded sandbox.
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("cannot create checkpoint"),
        "{}",
        combined(&out)
    );
}

#[cfg(unix)]
#[test]
fn ci_sandbox_failure_is_json_error() {
    if common::running_as_root() {
        return;
    }
    let p = Proj::new("ci-snapfail");
    p.write("locked/f.txt", "x\n");
    p.write("ci.yml", "jobs:\n  b:\n    steps:\n      - run: echo hi\n");
    common::lock_dir(&p, "locked");
    let out = p.dene(&["ci", "--json", "ci.yml"], "");
    common::unlock_dir(&p, "locked");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("cannot create sandbox"),
        "{v}"
    );
}

#[test]
fn ci_json_parse_error_and_no_jobs_and_missing_job() {
    let p = Proj::new("ci-json-errors");
    p.write("bad.yml", "jobs:\n  b: [unclosed\n");
    let out = p.dene(&["ci", "--json", "bad.yml"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["error"].as_str().unwrap().contains("cannot parse"), "{v}");

    p.write("empty.yml", "name: nothing\n");
    let out = p.dene(&["ci", "--json", "empty.yml"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["error"].as_str().unwrap().contains("no jobs found"),
        "{v}"
    );

    p.write("ok.yml", BASIC);
    let out = p.dene(&["ci", "--json", "--job", "missing", "ok.yml"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["error"].as_str().unwrap().contains("not found"), "{v}");
}

#[test]
fn ci_recovery_invalid_answer_reprompts() {
    let p = Proj::new("ci-reprompt");
    p.write("ci.yml", FAILING);
    let out = p.dene(&["ci", "ci.yml"], "x\na\n");
    assert_eq!(out.status.code(), Some(7), "{}", combined(&out));
    assert!(
        combined(&out).contains("Please answer r, s, or a."),
        "{}",
        combined(&out)
    );
}

#[test]
fn ci_discard_nonjson_success() {
    let p = Proj::new("ci-discard-plain");
    p.write("ci.yml", BASIC);
    let out = p.dene(&["ci", "--discard", "ci.yml"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("Changes discarded"),
        "{}",
        combined(&out)
    );
    assert!(!p.exists("made.txt"));
}

#[test]
fn ci_working_directory_escape_is_step_failure() {
    let p = Proj::new("ci-wd-escape");
    p.write(
        "ci.yml",
        r#"
jobs:
  build:
    steps:
      - name: Escape
        working-directory: ../outside
        run: printf 'pwned\n' > pwned.txt
"#,
    );
    let out = p.dene(&["ci", "--json", "ci.yml"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["failed_step"]["name"], serde_json::json!("Escape"));
    assert!(
        v["stderr"]
            .as_str()
            .is_some_and(|s| s.contains("escapes workspace")),
        "{v}"
    );
    assert!(!p.tmpdir.join("dene_workspaces/outside/pwned.txt").exists());
}

#[cfg(unix)]
#[test]
fn ci_workspace_replaced_by_step_is_refused() {
    let p = Proj::new("ci-ws-swap");
    p.write(
        "ci.yml",
        r#"
jobs:
  build:
    steps:
      - run: |
          d=$PWD; cd /; rm -rf "$d"; ln -s /tmp "$d"
      - run: echo never
"#,
    );
    let out = p.dene(&["ci", "ci.yml"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("sandbox integrity"),
        "{}",
        combined(&out)
    );
}

#[test]
fn ci_oversized_workflow_is_rejected() {
    let p = Proj::new("ci-too-large");
    let big = format!(
        "jobs:\n  b:\n    steps:\n      - run: echo hi\n# {}\n",
        "x".repeat(1_100_000)
    );
    p.write("ci.yml", &big);
    let out = p.dene(&["ci", "--json", "ci.yml"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["error"].as_str().unwrap().contains("too large"), "{v}");
}

#[test]
fn ci_if_condition_skips_step() {
    let p = Proj::new("ci-if-skip");
    p.write(
        "ci.yml",
        r#"
jobs:
  build:
    steps:
      - name: Never
        if: false
        run: printf 'no\n' > skipped.txt
      - name: Always
        if: true
        run: printf 'yes\n' > ran.txt
      - name: Cross only
        if: ${{ matrix.cross }}
        run: printf 'cross\n' > cross.txt
"#,
    );
    let out = p.dene(&["ci", "ci.yml"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let text = combined(&out);
    assert!(text.contains("Skipping step 1"), "{text}");
    assert!(text.contains("Skipping step 3"), "{text}");
    assert!(!p.exists("skipped.txt"));
    assert!(!p.exists("cross.txt"));
    assert_eq!(p.read("ran.txt").as_deref(), Some("yes\n"));
}

#[cfg(unix)]
#[test]
fn ci_rollback_refused_when_workspace_replaced() {
    // A step that replaces the sandbox root with a symlink and then
    // fails must not trick rollback into syncing checkpoint<->victim:
    // the outside directory stays bit-for-bit untouched and no retry
    // executes outside the sandbox.
    let p = Proj::new("ci-rswap");
    let victim = p.tmpdir.join("victim");
    std::fs::create_dir_all(&victim).unwrap();
    std::fs::write(victim.join("keep.txt"), "KEEP ME\n").unwrap();
    p.write(
        "ci.yml",
        &format!(
            r#"
jobs:
  build:
    steps:
      - name: Swap
        run: |
          d=$PWD; cd /; rm -rf "$d"; ln -s "{victim}" "$d"; exit 9
"#,
            victim = victim.display()
        ),
    );
    let out = p.dene(&["ci", "ci.yml"], "r\n");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("sandbox integrity"),
        "{}",
        combined(&out)
    );
    assert_eq!(
        std::fs::read_to_string(victim.join("keep.txt")).unwrap(),
        "KEEP ME\n"
    );
    let names: Vec<String> = std::fs::read_dir(&victim)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["keep.txt".to_string()]);
}

#[cfg(unix)]
#[test]
fn ci_shell_refused_when_workspace_replaced() {
    let p = Proj::new("ci-sswap");
    let victim = p.tmpdir.join("victim");
    std::fs::create_dir_all(&victim).unwrap();
    std::fs::write(victim.join("keep.txt"), "KEEP ME\n").unwrap();
    p.write(
        "ci.yml",
        &format!(
            r#"
jobs:
  build:
    steps:
      - name: Swap
        run: |
          d=$PWD; cd /; rm -rf "$d"; ln -s "{victim}" "$d"; exit 9
"#,
            victim = victim.display()
        ),
    );
    let out = p.dene(&["ci", "ci.yml"], "s\na\n");
    assert_eq!(out.status.code(), Some(9), "{}", combined(&out));
    assert!(
        combined(&out).contains("sandbox integrity"),
        "{}",
        combined(&out)
    );
    assert_eq!(
        std::fs::read_to_string(victim.join("keep.txt")).unwrap(),
        "KEEP ME\n"
    );
}

#[cfg(unix)]
#[test]
fn ci_workspace_replaced_in_last_step_is_refused() {
    let p = Proj::new("ci-ws-swap-last");
    p.write(
        "ci.yml",
        r#"
jobs:
  build:
    steps:
      - run: |
          d=$PWD; cd /; rm -rf "$d"; ln -s /tmp "$d"
"#,
    );
    let out = p.dene(&["ci", "ci.yml"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("sandbox integrity"),
        "{}",
        combined(&out)
    );
    assert!(!p.exists("made.txt"));
}

#[cfg(unix)]
#[test]
fn ci_json_replaced_workspace_failure_shape() {
    let p = Proj::new("ci-ws-swap-json");
    p.write(
        "ci.yml",
        r#"
jobs:
  build:
    steps:
      - name: Swap and fail
        run: |
          d=$PWD; cd /; rm -rf "$d"; ln -s /tmp "$d"; exit 9
"#,
    );
    let out = p.dene(&["ci", "--json", "ci.yml"], "");
    assert_eq!(out.status.code(), Some(9), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["failed_step"]["name"], serde_json::json!("Swap and fail"));
    assert_eq!(
        v["discarded_changes"],
        serde_json::json!({
            "added": [], "modified": [], "deleted": [],
            "added_dirs": [], "deleted_dirs": []
        })
    );
}

#[test]
fn ci_runner_os_condition_uses_matrix_axis() {
    let p = Proj::new("ci-runner-os");
    p.write(
        "ci.yml",
        r#"
jobs:
  build:
    strategy:
      matrix:
        os: [macos-latest, ubuntu-latest]
    steps:
      - run: |
          if [ "$DENE_MATRIX_OS" = "x" ]; then :; fi
          printf 'ran\n' >> oslog.txt
        env:
          DENE_MATRIX_OS: x
      - if: runner.os == 'macOS'
        run: printf 'mac\n' > mac.txt
      - if: runner.os == 'Linux'
        run: printf 'linux\n' > linux.txt
"#,
    );
    let out = p.dene(&["ci", "ci.yml"], "");
    assert!(out.status.success(), "{}", combined(&out));
    // On any host, the macOS combo writes mac.txt and the Ubuntu
    // combo writes linux.txt: runner.os follows the matrix, not the host.
    assert_eq!(p.read("mac.txt").as_deref(), Some("mac\n"));
    assert_eq!(p.read("linux.txt").as_deref(), Some("linux\n"));
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn ci_no_network_flag_blocks_step_connect() {
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let p = Proj::new("ci-no-network");
    p.write(
        "probe.py",
        &format!("import socket\nsocket.create_connection(('127.0.0.1',{port}),timeout=3)\n"),
    );
    p.write(
        "ci.yml",
        "jobs:\n  build:\n    steps:\n      - run: python3 probe.py\n",
    );
    let out = p.dene(&["ci", "--no-network", "--discard", "ci.yml"], "");
    assert!(!out.status.success(), "{}", combined(&out));
    let out = p.dene(&["ci", "--discard", "ci.yml"], "");
    assert!(out.status.success(), "{}", combined(&out));
}
