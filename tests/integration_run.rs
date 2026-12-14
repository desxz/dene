#![cfg(unix)]
mod common;

use std::fs;
use std::path::Path;

use common::{
    Proj, combined, lock_dir, running_as_root, send_sigint, spawn_dene, unlock_dir,
    wait_for_workspaces, wait_timeout, workspace_entries,
};

fn modify_script() -> &'static str {
    "printf 'changed\\n' > src.txt; printf 'new\\n' > added.txt"
}

#[test]
fn apply_flag_applies_changes() {
    let p = Proj::new("apply");
    p.write("src.txt", "hello\n");
    let out = p.dene(&["run", "--apply", "--", "sh", "-c", modify_script()], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("src.txt").as_deref(), Some("changed\n"));
    assert_eq!(p.read("added.txt").as_deref(), Some("new\n"));
    let text = combined(&out);
    assert!(text.contains("Command succeeded"), "{text}");
    assert!(text.contains("src.txt"), "{text}");
    assert!(text.contains("added.txt"), "{text}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let ws = p.tmpdir.join("dene_workspaces");
        if ws.exists() {
            let mode = fs::metadata(&ws).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "sandbox root must be private");
        }
    }
}

#[test]
fn failed_command_discards_and_preserves_exit_code() {
    let p = Proj::new("fail");
    p.write("src.txt", "hello\n");
    let out = p.dene(
        &[
            "run",
            "--",
            "sh",
            "-c",
            "printf 'bad\\n' > src.txt; printf 'x\\n' > added.txt; exit 3",
        ],
        "",
    );
    assert_eq!(out.status.code(), Some(3), "{}", combined(&out));
    assert_eq!(p.read("src.txt").as_deref(), Some("hello\n"));
    assert!(!p.exists("added.txt"));
    assert!(
        combined(&out).contains("Workspace untouched"),
        "{}",
        combined(&out)
    );
}

#[cfg(unix)]
#[test]
fn readonly_dir_snapshot_and_failed_apply_exit_nonzero() {
    use std::os::unix::fs::PermissionsExt;
    let p = Proj::new("readonly");
    p.write("ro/.keep", "");
    let ro = p.dir.join("ro");
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    // The command makes its sandbox copy writable, so only the apply back
    // to the read-only original directory can fail.
    let out = p.dene(
        &[
            "run",
            "--apply",
            "--",
            "sh",
            "-c",
            "chmod 755 ro && printf 'x\\n' > ro/new.txt",
        ],
        "",
    );
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let text = combined(&out);
    assert!(text.contains("Failed to apply"), "{text}");
    assert!(!p.exists("ro/new.txt"));
}

#[test]
fn discard_flag_never_applies() {
    let p = Proj::new("discard");
    p.write("src.txt", "hello\n");
    let out = p.dene(&["run", "--discard", "--", "sh", "-c", modify_script()], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("src.txt").as_deref(), Some("hello\n"));
    assert!(!p.exists("added.txt"));
}

#[test]
fn interactive_yes_applies_no_discards() {
    let p = Proj::new("yes");
    p.write("src.txt", "hello\n");
    let out = p.dene(&["run", "--", "sh", "-c", modify_script()], "y\n");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("src.txt").as_deref(), Some("changed\n"));

    let p = Proj::new("no");
    p.write("src.txt", "hello\n");
    let out = p.dene(&["run", "--", "sh", "-c", modify_script()], "\n");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("src.txt").as_deref(), Some("hello\n"));
    assert!(!p.exists("added.txt"));
}

#[cfg(unix)]
#[test]
fn prompt_answer_survives_child_reading_stdin_line() {
    // The prompt reads byte-by-byte (no 8 KiB buffering), so when
    // the child consumes one stdin line, the [y/N/d] answer queued
    // after it still reaches the prompt.
    let p = Proj::new("prompt-after-child-read");
    p.write("src.txt", "hello\n");
    let out = p.dene(
        &[
            "run",
            "--",
            "sh",
            "-c",
            "read x; printf 'changed\\n' > src.txt",
        ],
        "child-line\ny\n",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("src.txt").as_deref(), Some("changed\n"));
}

#[test]
fn interactive_diff_shows_unified_diff_then_applies() {
    let p = Proj::new("diff");
    p.write("src.txt", "hello\n");
    let out = p.dene(&["run", "--", "sh", "-c", modify_script()], "d\ny\n");
    assert!(out.status.success(), "{}", combined(&out));
    let text = combined(&out);
    assert!(text.contains("-hello"), "{text}");
    assert!(text.contains("+changed"), "{text}");
    assert_eq!(p.read("src.txt").as_deref(), Some("changed\n"));
}

#[test]
fn json_output_is_machine_readable() {
    let p = Proj::new("json");
    p.write("src.txt", "hello\n");
    let out = p.dene(&["run", "--json", "--", "sh", "-c", modify_script()], "");
    assert!(out.status.success(), "{}", combined(&out));
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout must be pure JSON");
    assert_eq!(v["success"], serde_json::json!(true));
    assert_eq!(v["exit_code"], serde_json::json!(0));
    assert_eq!(v["command"], serde_json::json!("run"));
    assert_eq!(v["schema_version"], serde_json::json!(1));
    assert_eq!(v["applied"], serde_json::json!(false));
    assert!(
        v["modified"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "src.txt")
    );
    assert!(
        v["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "added.txt")
    );
    assert_eq!(p.read("src.txt").as_deref(), Some("hello\n"));
}

#[test]
fn deletions_apply_on_apply() {
    let p = Proj::new("del");
    p.write("gone.txt", "x\n").write("keep.txt", "y\n");
    let out = p.dene(&["run", "--apply", "--", "rm", "gone.txt"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(!p.exists("gone.txt"));
    assert!(p.exists("keep.txt"));
}

#[test]
fn executable_bit_preserved_on_apply() {
    let p = Proj::new("exec");
    p.write("script.sh", "echo hi\n");
    let out = p.dene(
        &["run", "--apply", "--", "sh", "-c", "chmod +x script.sh"],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(p.dir.join("script.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "executable bit lost: {mode:o}");
    }
}

#[test]
fn cache_bypass_target_shared_and_excluded_from_diff() {
    let p = Proj::new("cache");
    p.write("src.txt", "hello\n")
        .write("target/keep.txt", "k\n");
    let out = p.dene(
        &[
            "run",
            "--json",
            "--",
            "sh",
            "-c",
            "printf 'out\\n' > target/out.txt; printf 'y\\n' > src.txt",
        ],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let all: Vec<String> = ["added", "modified", "deleted"]
        .iter()
        .flat_map(|k| {
            v[*k]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        !all.iter().any(|x| x.starts_with("target/")),
        "diff leaked target: {all:?}"
    );
    // target is symlinked back to the real one: the write lands in the original.
    assert!(
        p.exists("target/out.txt"),
        "shared build cache not written through"
    );
    // but normal files were not applied (json without --apply discards)
    assert_eq!(p.read("src.txt").as_deref(), Some("hello\n"));
}

#[test]
fn no_cache_bypass_fully_isolates_target() {
    let p = Proj::new("nocache");
    p.write("src.txt", "hello\n")
        .write("target/keep.txt", "k\n");
    let out = p.dene(
        &[
            "run",
            "--json",
            "--no-cache-bypass",
            "--",
            "sh",
            "-c",
            "printf 'out\\n' > target/out.txt",
        ],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "target/out.txt")
    );
    assert!(!p.exists("target/out.txt"));
}

#[test]
fn keep_sandbox_leaves_dir_and_prints_path() {
    let p = Proj::new("keep");
    p.write("src.txt", "hello\n");
    let out = p.dene(
        &[
            "run",
            "--discard",
            "--keep-sandbox",
            "--",
            "sh",
            "-c",
            modify_script(),
        ],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let text = combined(&out);
    let ws_root = p.tmpdir.join("dene_workspaces");
    let kept: Vec<&Path> = text
        .split_whitespace()
        .filter_map(|w| {
            let trimmed = w.trim_matches(|c: char| {
                !c.is_alphanumeric() && c != '/' && c != '_' && c != '-' && c != '.'
            });
            let path = Path::new(trimmed);
            path.parent().and_then(|parent| {
                if parent == ws_root.as_path() {
                    Some(path)
                } else {
                    None
                }
            })
        })
        .collect();
    assert!(!kept.is_empty(), "sandbox path not printed:\n{text}");
    assert!(
        kept[0].exists(),
        "kept sandbox missing: {}",
        kept[0].display()
    );
    let _ = fs::remove_dir_all(kept[0]);
}

#[test]
fn empty_dirs_created_and_removed_on_apply() {
    let p = Proj::new("emptydir");
    p.write("src.txt", "hello\n");
    let out = p.dene(
        &["run", "--apply", "--", "sh", "-c", "mkdir -p newempty/sub"],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert!(p.dir.join("newempty/sub").is_dir(), "empty dir not applied");
    assert!(combined(&out).contains("newempty/"), "{}", combined(&out));

    let out = p.dene(&["run", "--apply", "--", "rm", "-rf", "newempty"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        !p.dir.join("newempty").exists(),
        "deleted dir survived apply"
    );
}

#[test]
fn json_spawn_error_is_json_with_exit_127() {
    let p = Proj::new("jsonspawn");
    p.write("src.txt", "hello\n");
    let out = p.dene(
        &[
            "run",
            "--json",
            "--",
            "definitely-not-a-real-binary-snapxyz",
        ],
        "",
    );
    assert_eq!(out.status.code(), Some(127), "{}", combined(&out));
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout must be pure JSON");
    assert_eq!(v["success"], serde_json::json!(false));
    assert_eq!(v["exit_code"], serde_json::json!(127));
    assert!(v["error"].as_str().is_some_and(|e| !e.is_empty()));
}

#[test]
fn timeout_kills_long_command_and_discards() {
    let p = Proj::new("timeout");
    p.write("src.txt", "hello\n");
    let start = std::time::Instant::now();
    let out = p.dene(&["run", "--timeout", "1", "--", "sleep", "5"], "");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(4),
        "timeout did not kill the child promptly"
    );
    assert_eq!(out.status.code(), Some(143), "{}", combined(&out));
    assert!(combined(&out).contains("Workspace untouched"));
    assert_eq!(p.read("src.txt").as_deref(), Some("hello\n"));
}

#[cfg(unix)]
#[test]
fn symlink_retarget_preserved_on_apply() {
    let p = Proj::new("symlink");
    p.write("a.txt", "a\n").write("b.txt", "b\n");
    std::os::unix::fs::symlink("a.txt", p.dir.join("link")).unwrap();
    let out = p.dene(
        &["run", "--apply", "--", "sh", "-c", "ln -sf b.txt link"],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let target = std::fs::read_link(p.dir.join("link")).unwrap();
    assert_eq!(target, std::path::PathBuf::from("b.txt"));
}

#[test]
fn command_without_double_dash_and_single_string_shell_form() {
    let p = Proj::new("nodash");
    p.write("src.txt", "hello\n");
    // no `--` separator
    let out = p.dene(&["run", "--apply", "touch", "made.txt"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(p.exists("made.txt"));
    // single quoted shell snippet as one argument
    let out = p.dene(&["run", "--apply", "--", "printf 'x\\n' > shell.txt"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("shell.txt").as_deref(), Some("x\n"));
}

#[cfg(unix)]
#[test]
fn ctrl_c_cleans_up_sandbox() {
    let p = Proj::new("ctrlc");
    p.write("src.txt", "hello\n");
    let child = spawn_dene(&p, &["run", "--", "sleep", "30"]);
    wait_for_workspaces(&p.tmpdir, 1, 10);
    send_sigint(child.id());
    let out = wait_timeout(child, 10);
    assert!(!out.status.success());
    let leftovers = workspace_entries(&p.tmpdir);
    assert!(leftovers.is_empty(), "orphaned sandboxes: {leftovers:?}");
    assert_eq!(p.read("src.txt").as_deref(), Some("hello\n"));
}

#[test]
fn json_failure_report_includes_discarded_diff() {
    let p = Proj::new("jsonfail");
    p.write("src.txt", "hello\n");
    let out = p.dene(
        &[
            "run",
            "--json",
            "--",
            "sh",
            "-c",
            "printf 'bad\n' > src.txt; exit 3",
        ],
        "",
    );
    assert_eq!(out.status.code(), Some(3), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["success"], serde_json::json!(false));
    assert_eq!(v["applied"], serde_json::json!(false));
    assert!(
        v["modified"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "src.txt")
    );
}

#[test]
fn json_apply_success_applies() {
    let p = Proj::new("jsonapply");
    p.write("src.txt", "hello\n");
    let out = p.dene(
        &[
            "run",
            "--json",
            "--apply",
            "--",
            "sh",
            "-c",
            modify_script(),
        ],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["applied"], serde_json::json!(true));
    assert_eq!(p.read("src.txt").as_deref(), Some("changed\n"));
}

#[test]
fn json_keep_sandbox_reports_path() {
    let p = Proj::new("jsonkeep");
    p.write("src.txt", "hello\n");
    let out = p.dene(
        &["run", "--json", "--keep-sandbox", "--discard", "--", "true"],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let path = v["sandbox"].as_str().expect("sandbox path in JSON");
    assert!(std::path::Path::new(path).exists());
    let _ = fs::remove_dir_all(path);
}

#[test]
fn json_spawn_permission_error_exits_1() {
    let p = Proj::new("jsonspawnperm");
    let out = p.dene(&["run", "--json", "--", "."], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["exit_code"], serde_json::json!(1));
    assert!(v["error"].as_str().unwrap().contains("cannot execute"));
}

#[test]
fn prompt_eof_discards_and_invalid_reprompts() {
    let p = Proj::new("prompteof");
    p.write("src.txt", "hello\n");
    let out = p.dene(&["run", "--", "sh", "-c", modify_script()], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(combined(&out).contains("Changes discarded."));
    assert_eq!(p.read("src.txt").as_deref(), Some("hello\n"));

    let p = Proj::new("promptinvalid");
    p.write("src.txt", "hello\n");
    let out = p.dene(&["run", "--", "sh", "-c", modify_script()], "x\ny\n");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("Please answer"),
        "{}",
        combined(&out)
    );
    assert_eq!(p.read("src.txt").as_deref(), Some("changed\n"));
}

#[test]
fn binary_summary_and_diff_prompt() {
    let p = Proj::new("bindiff");
    fs::write(p.dir.join("bin.dat"), [0xff, 0x00]).unwrap();
    let out = p.dene(
        &["run", "--", "sh", "-c", "printf '\\377\\001' > bin.dat"],
        "d\nn\n",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let text = combined(&out);
    assert!(text.contains("(binary)"), "{text}");
    assert!(text.contains("(no textual diff"), "{text}");
}

#[test]
fn no_changes_summary() {
    let p = Proj::new("nochanges");
    p.write("src.txt", "hello\n");
    let out = p.dene(&["run", "--discard", "--", "true"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("(no changes)"),
        "{}",
        combined(&out)
    );
}

#[cfg(unix)]
#[test]
fn fifo_in_workspace_is_skipped() {
    let p = Proj::new("fifo-ws");
    p.write("src.txt", "hello\n");
    let status = std::process::Command::new("mkfifo")
        .arg(p.dir.join("pipe"))
        .status()
        .unwrap();
    assert!(status.success());
    let out = p.dene(&["run", "--discard", "--", "true"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("(no changes)"),
        "{}",
        combined(&out)
    );
}

#[cfg(unix)]
#[test]
fn snapshot_failure_is_json_error() {
    if running_as_root() {
        return;
    }
    let p = Proj::new("snapfail");
    p.write("locked/f.txt", "x\n").write("src.txt", "hello\n");
    lock_dir(&p, "locked");
    let out = p.dene(&["run", "--json", "--", "true"], "");
    unlock_dir(&p, "locked");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["success"], serde_json::json!(false));
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("cannot create sandbox"),
        "{v}"
    );
}

#[test]
fn spawn_permission_error_nonjson() {
    let p = Proj::new("spawnperm");
    let out = p.dene(&["run", "--", "."], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cannot execute '.'"),
        "{}",
        combined(&out)
    );
}

#[test]
fn timeout_not_triggered_fast_command_succeeds() {
    let p = Proj::new("timeout-ok");
    let out = p.dene(&["run", "--timeout", "5", "--discard", "--", "true"], "");
    assert!(out.status.success(), "{}", combined(&out));
}

#[test]
fn prompt_without_trailing_newline_still_applies() {
    let p = Proj::new("prompteofpartial");
    p.write("src.txt", "hello\n");
    let out = p.dene(&["run", "--", "sh", "-c", modify_script()], "y");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("src.txt").as_deref(), Some("changed\n"));
}

#[cfg(unix)]
fn escaping_fixture(p: &Proj) -> std::path::PathBuf {
    let outside = p.tmpdir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "secret\n").unwrap();
    std::os::unix::fs::symlink(&outside, p.dir.join("ext-link")).unwrap();
    outside
}

#[cfg(unix)]
#[test]
fn escaping_symlink_is_neutralized() {
    let p = Proj::new("symlink-escape");
    p.write("src.txt", "hello\n");
    let outside = escaping_fixture(&p);
    let out = p.dene(
        &[
            "run",
            "--apply",
            "--",
            "sh",
            "-c",
            "printf 'pwned\n' > ext-link/pwned.txt",
        ],
        "",
    );
    // The write fails loudly (dangling neutralized link) and the
    // command's exit code is preserved (dash: 2, bash-as-sh: 1);
    // nothing reaches outside.
    assert_ne!(out.status.code(), Some(0), "{}", combined(&out));
    assert!(out.status.code().is_some(), "{}", combined(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("escapes the workspace"),
        "{}",
        combined(&out)
    );
    assert!(
        !outside.join("pwned.txt").exists(),
        "sandbox wrote through an escaping symlink into the outside dir"
    );
}

#[cfg(unix)]
#[test]
fn escaping_symlink_survives_noop_apply() {
    let p = Proj::new("symlink-noop");
    p.write("src.txt", "hello\n");
    let _outside = escaping_fixture(&p);
    let before = fs::read_link(p.dir.join("ext-link")).unwrap();
    // A no-op successful command must not report or rewrite the
    // neutralized link: the sandbox representation differs from
    // the workspace original by design, not by user edit.
    let out = p.dene(&["run", "--apply", "--", "sh", "-c", "true"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(fs::read_link(p.dir.join("ext-link")).unwrap(), before);
}

#[cfg(target_os = "macos")]
#[test]
fn run_cross_volume_uses_legacy_diff() {
    // A workspace on the system volume cannot be tree-cloned into
    // the data-volume temp dir (EXDEV): snapshot falls back to the
    // legacy copy and the diff takes the non-indexed path.
    assert!(std::path::Path::new("/System/Library/CoreServices").is_dir());
    let tmp = std::env::temp_dir().join(format!("dene-xvol-run-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let out = common::dene_command()
        .args(["run", "--", "sh", "-c", "true"])
        .current_dir("/System/Library/CoreServices")
        .env("TMPDIR", &tmp)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[test]
fn escaping_symlink_allowed_with_env_opt_in() {
    use std::io::Write;
    let p = Proj::new("symlink-allow");
    p.write("src.txt", "hello\n");
    let outside = escaping_fixture(&p);
    let mut cmd = common::dene_command();
    cmd.args([
        "run",
        "--apply",
        "--",
        "sh",
        "-c",
        "printf 'ok\n' > ext-link/pwned.txt",
    ])
    .current_dir(&p.dir)
    .env("TMPDIR", &p.tmpdir)
    .env("DENE_ALLOW_EXTERNAL_SYMLINKS", "1")
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    child.stdin.as_mut().unwrap().write_all(b"").unwrap();
    drop(child.stdin.take());
    let out = wait_timeout(child, 30);
    assert!(out.status.success(), "{}", combined(&out));
    assert!(outside.join("pwned.txt").exists());
}

#[cfg(unix)]
#[test]
fn sandbox_root_replaced_by_symlink_is_refused() {
    let p = Proj::new("sandbox-swap");
    p.write("src.txt", "hello\n");
    let out = p.dene(
        &[
            "run",
            "--apply",
            "--",
            "sh",
            "-c",
            "d=$PWD; cd /; rm -rf \"$d\"; ln -s /tmp \"$d\"",
        ],
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("sandbox integrity"),
        "{}",
        combined(&out)
    );
    assert_eq!(p.read("src.txt").as_deref(), Some("hello\n"));
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn no_network_flag_blocks_loopback() {
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let p = Proj::new("no-network");
    p.write(
        "probe.py",
        &format!("import socket\nsocket.create_connection(('127.0.0.1',{port}),timeout=3)\n"),
    );
    // Without the flag the loopback connection succeeds.
    let out = p.dene(&["run", "--discard", "--", "python3", "probe.py"], "");
    assert!(out.status.success(), "{}", combined(&out));
    // With --no-network it is blocked by the launcher wrapper.
    let out = p.dene(
        &[
            "run",
            "--discard",
            "--no-network",
            "--",
            "python3",
            "probe.py",
        ],
        "",
    );
    assert!(!out.status.success(), "{}", combined(&out));
}

#[test]
fn apply_refused_when_sandbox_dir_unreadable() {
    if running_as_root() {
        return; // chmod 000 does not block root
    }
    let p = Proj::new("incomplete-apply");
    p.write("sub/keep.txt", "important\n")
        .write("top.txt", "top\n");
    let out = p.dene(
        &[
            "run",
            "--apply",
            "--no-retain",
            "--",
            "sh",
            "-c",
            "chmod 000 sub; echo changed >> top.txt",
        ],
        "",
    );
    assert!(
        !out.status.success(),
        "apply must be refused: {}",
        combined(&out)
    );
    assert_eq!(p.read("sub/keep.txt").as_deref(), Some("important\n"));
    assert_eq!(
        p.read("top.txt").as_deref(),
        Some("top\n"),
        "refusal must not partially apply"
    );
    assert!(combined(&out).contains("unreadable"), "{}", combined(&out));
}

#[test]
fn timeout_kills_grandchildren() {
    let p = Proj::new("timeout-group");
    let pidfile = p.tmpdir.join("gc.pid");
    let script = format!(
        "sleep 60 >/dev/null 2>&1 & echo $! > {}; wait",
        pidfile.display()
    );
    let out = p.dene(&["run", "--timeout", "1", "--", "sh", "-c", &script], "");
    assert!(!out.status.success(), "{}", combined(&out));
    let gc_pid: i32 = fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // A zombie has already been killed: on some Linux containers the
    // orphaned grandchild is reparented to a PID 1 that does not reap
    // it, and `kill -0` still succeeds for zombies.
    let is_zombie = |pid: i32| {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| {
                s.rsplit_once(')')
                    .and_then(|(_, rest)| rest.trim_start().chars().next())
            })
            .is_some_and(|state| state == 'Z')
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut alive = true;
    while std::time::Instant::now() < deadline {
        let probe = std::process::Command::new("kill")
            .args(["-0", &gc_pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        if !probe.is_ok_and(|s| s.success()) || is_zombie(gc_pid) {
            alive = false;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if alive {
        let _ = std::process::Command::new("kill")
            .args(["-9", &gc_pid.to_string()])
            .status();
    }
    assert!(!alive, "grandchild {gc_pid} survived the timeout kill");
}

#[test]
fn timeout_kills_child_ignoring_sigterm() {
    let p = Proj::new("timeout-term");
    let start = std::time::Instant::now();
    let out = p.dene(
        &[
            "run",
            "--timeout",
            "1",
            "--",
            "sh",
            "-c",
            "trap '' TERM; sleep 30",
        ],
        "",
    );
    assert!(!out.status.success(), "{}", combined(&out));
    assert!(
        start.elapsed() < std::time::Duration::from_secs(10),
        "SIGTERM-ignoring child was not escalated to SIGKILL: {:?}",
        start.elapsed()
    );
}

#[test]
fn apply_many_new_files_prints_full_change_list() {
    let p = Proj::new("many-apply");
    p.write("seed.txt", "seed\n");
    let out = p.dene(
        &[
            "run",
            "--apply",
            "--no-retain",
            "--",
            "sh",
            "-c",
            "for i in $(seq 1 300); do echo x > new$i.txt; done",
        ],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let text = combined(&out);
    let added_lines: Vec<&str> = text.lines().filter(|l| l.contains("  A  new")).collect();
    assert_eq!(
        added_lines.len(),
        300,
        "change list: {}",
        &text[..text.len().min(2000)]
    );
    assert!(text.contains("A  new1.txt"), "{text}");
    assert!(text.contains("A  new300.txt"), "{text}");
    assert_eq!(p.read("new300.txt").as_deref(), Some("x\n"));
}
