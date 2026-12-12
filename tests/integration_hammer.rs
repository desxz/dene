mod common;

use common::{
    Proj, combined, send_sigint, spawn_dene, wait_for_workspaces, wait_timeout, workspace_entries,
};

#[test]
fn all_pass_is_deterministic() {
    let p = Proj::new("hammerpass");
    p.write("src.txt", "hello\n");
    let out = p.dene(&["hammer", "-n", "5", "-j", "2", "--", "true"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("Deterministic: 5/5 runs passed"),
        "{}",
        combined(&out)
    );
}

#[test]
fn all_fail_is_deterministic_failure() {
    let p = Proj::new("hammerfail");
    p.write("src.txt", "hello\n");
    let out = p.dene(&["hammer", "-n", "3", "-j", "1", "--", "false"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("Deterministic failure: 0/3"),
        "{}",
        combined(&out)
    );
}

#[test]
fn flaky_detected_via_shared_counter() {
    let p = Proj::new("hammerflaky");
    p.write("src.txt", "hello\n").write("target/.keep", "");
    // target/ is the shared (symlinked) cache dir: every run appends once
    // under a mkdir lock, odd-numbered runs fail. A correctly isolated
    // hammer must see both outcomes.
    let script = "while ! mkdir target/.lock 2>/dev/null; do sleep 0.01; done; \
                  printf 'x\\n' >> target/count; \
                  n=$(wc -l < target/count | tr -d ' '); \
                  rmdir target/.lock; \
                  if [ $((n % 2)) -eq 1 ]; then echo odd-run-failed >&2; exit 1; fi";
    let out = p.dene(
        &["hammer", "-n", "20", "-j", "4", "--", "sh", "-c", script],
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let text = combined(&out);
    assert!(text.contains("FLAKY DETECTED"), "{text}");
    assert!(text.contains("passed") && text.contains("failed"), "{text}");
    assert!(
        text.contains("odd-run-failed"),
        "first failure output missing:\n{text}"
    );
}

#[test]
fn runs_do_not_leak_files_between_workers() {
    let p = Proj::new("hammeriso");
    p.write("src.txt", "hello\n");
    // Every run starts pristine: if workers shared a workspace, the marker
    // left by run 1 would fail all later runs.
    let script = "if [ -f marker ]; then exit 1; fi; printf x > marker";
    let out = p.dene(
        &["hammer", "-n", "10", "-j", "4", "--", "sh", "-c", script],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert!(!p.exists("marker"));
}

#[test]
fn hammer_json_report() {
    let p = Proj::new("hammerjson");
    p.write("src.txt", "hello\n");
    let out = p.dene(
        &["hammer", "-n", "4", "-j", "2", "--json", "--", "true"],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout must be pure JSON");
    assert_eq!(v["runs"], serde_json::json!(4));
    assert_eq!(v["passed"], serde_json::json!(4));
    assert_eq!(v["failed"], serde_json::json!(0));
    assert_eq!(v["flaky"], serde_json::json!(false));
    // Same envelope as `run --json` / `ci --json`: agents parse one shape.
    assert_eq!(v["command"], serde_json::json!("hammer"));
    assert_eq!(v["schema_version"], serde_json::json!(1));
    assert_eq!(v["success"], serde_json::json!(true));
    assert_eq!(v["exit_code"], serde_json::json!(0));
}

#[test]
fn hammer_json_failure_shape() {
    let p = Proj::new("hammer-json-fail");
    p.write("src.txt", "hello\n");
    let out = p.dene(
        &["hammer", "-n", "2", "-j", "1", "--json", "--", "false"],
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout must be pure JSON");
    assert_eq!(v["success"], serde_json::json!(false));
    assert_eq!(v["exit_code"], serde_json::json!(1));
    assert_eq!(v["deterministic_failure"], serde_json::json!(true));
}

#[test]
fn no_cache_bypass_isolates_target() {
    let p = Proj::new("hammer-nocache");
    p.write("src.txt", "hello\n").write("target/.keep", "");
    let out = p.dene(
        &[
            "hammer",
            "-n",
            "3",
            "-j",
            "2",
            "--no-cache-bypass",
            "--",
            "sh",
            "-c",
            "printf 'out\\n' > target/out.txt",
        ],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        !p.exists("target/out.txt"),
        "hammer without cache bypass leaked sandbox writes into the real target/"
    );
}

#[test]
fn timeout_kills_hanging_runs() {
    let p = Proj::new("hammer-timeout");
    p.write("src.txt", "hello\n");
    let start = std::time::Instant::now();
    let out = p.dene(
        &[
            "hammer",
            "-n",
            "2",
            "-j",
            "2",
            "--timeout",
            "1",
            "--",
            "sleep",
            "5",
        ],
        "",
    );
    assert!(
        start.elapsed() < std::time::Duration::from_secs(6),
        "hammer timeout did not kill hanging runs"
    );
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let text = combined(&out);
    assert!(text.contains("Deterministic failure: 0/2"), "{text}");
    assert!(text.contains("timed out"), "{text}");
}

#[test]
fn hammer_json_usage_error_is_json() {
    let p = Proj::new("hammer-json-usage");
    let out = p.dene(&["hammer", "-n", "0", "--json", "--", "true"], "");
    assert_eq!(out.status.code(), Some(2), "{}", combined(&out));
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout must be pure JSON");
    assert_eq!(v["command"], serde_json::json!("hammer"));
    assert_eq!(v["success"], serde_json::json!(false));
    assert_eq!(v["exit_code"], serde_json::json!(2));
    assert!(v["error"].as_str().unwrap().contains("--runs"));
}

#[cfg(unix)]
#[test]
fn ctrl_c_stops_hammer_and_cleans_up() {
    let p = Proj::new("hammer-ctrlc");
    p.write("src.txt", "hello\n");
    let child = spawn_dene(&p, &["hammer", "-n", "50", "-j", "2", "--", "sleep", "2"]);
    wait_for_workspaces(&p.tmpdir, 2, 10);
    send_sigint(child.id());
    let out = wait_timeout(child, 20);
    assert_eq!(out.status.code(), Some(130), "{}", combined(&out));
    assert!(combined(&out).contains("Interrupted"), "{}", combined(&out));
    let leftovers = workspace_entries(&p.tmpdir);
    assert!(leftovers.is_empty(), "orphaned sandboxes: {leftovers:?}");
}
