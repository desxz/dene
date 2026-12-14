#![cfg(unix)]
mod common;

use std::fs;

use common::{Proj, combined, dene_env, lock_dir, running_as_root, unlock_dir};

#[test]
fn checkpoint_create_list_restore_drop() {
    let p = Proj::new("checkpoint-basic");
    p.write("f.txt", "original\n");
    let out = p.dene(&["checkpoint", "create", "before"], "");
    assert!(out.status.success(), "{}", combined(&out));

    // Duplicate label is an error.
    let out = p.dene(&["checkpoint", "create", "before"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("already exists"),
        "{}",
        combined(&out)
    );

    p.write("f.txt", "changed\n");
    p.write("added.txt", "new\n");

    let out = p.dene(&["checkpoint", "list"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(combined(&out).contains("before"), "{}", combined(&out));

    let out = p.dene(&["checkpoint", "restore", "before", "--yes"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("f.txt").as_deref(), Some("original\n"));
    assert!(!p.exists("added.txt"));

    let out = p.dene(&["checkpoint", "drop", "before"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let out = p.dene(&["checkpoint", "list"], "");
    assert!(
        combined(&out).contains("no checkpoints"),
        "{}",
        combined(&out)
    );

    // Unknown labels error for both restore and drop.
    let out = p.dene(&["checkpoint", "restore", "before", "--yes"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("no checkpoint"),
        "{}",
        combined(&out)
    );
    let out = p.dene(&["checkpoint", "drop", "before"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
}

#[test]
fn checkpoint_restore_prompts_without_yes() {
    let p = Proj::new("checkpoint-prompt");
    p.write("f.txt", "original\n");
    assert!(
        p.dene(&["checkpoint", "create", "base"], "")
            .status
            .success()
    );
    p.write("f.txt", "changed\n");

    // "n" cancels: exit 1, workspace untouched.
    let out = p.dene(&["checkpoint", "restore", "base"], "n\n");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("cancelled"), "{}", combined(&out));
    assert_eq!(p.read("f.txt").as_deref(), Some("changed\n"));

    // "y" confirms.
    let out = p.dene(&["checkpoint", "restore", "base"], "y\n");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("f.txt").as_deref(), Some("original\n"));
}

#[test]
fn checkpoint_scoped_to_workspace() {
    let p = Proj::new("checkpoint-scope");
    let other = Proj::new("checkpoint-scope-other");
    p.write("f.txt", "a\n");
    assert!(
        p.dene(&["checkpoint", "create", "mine"], "")
            .status
            .success()
    );

    // Same store (shared TMPDIR), different workspace: not found here.
    let shared = p.tmpdir.to_str().unwrap().to_string();
    let out = dene_env(
        &other,
        &["checkpoint", "restore", "mine", "--yes"],
        &[("TMPDIR", &shared)],
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let out = dene_env(&other, &["checkpoint", "list"], &[("TMPDIR", &shared)], "");
    assert!(
        combined(&out).contains("no checkpoints"),
        "{}",
        combined(&out)
    );
}

#[test]
fn checkpoint_default_label_and_corrupt_sidecars() {
    let p = Proj::new("checkpoint-default");
    p.write("f.txt", "x\n");
    let out = p.dene(&["checkpoint", "create"], "");
    assert!(out.status.success(), "{}", combined(&out));

    // Corrupt sidecars are skipped, valid ones still list.
    let store = p.tmpdir.join("dene_workspaces/checkpoints");
    fs::write(store.join("broken.json"), "not json").unwrap();
    fs::create_dir(store.join("dirsidecar.json")).unwrap();
    // Valid-id sidecars that fail at read/parse still skip cleanly.
    fs::create_dir(store.join("dene-9-9-9.json")).unwrap();
    fs::write(store.join("dene-9-9-8.json"), "not json").unwrap();
    fs::write(store.join("empty.json"), "{}\n").unwrap();
    let out = p.dene(&["checkpoint", "list"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(combined(&out).contains("checkpoint-"), "{}", combined(&out));
}

#[test]
fn session_start_hook_creates_checkpoint() {
    let p = Proj::new("checkpoint-session");
    p.write("f.txt", "x\n");
    for agent in ["claude", "codex"] {
        let payload = format!(
            r#"{{"hook_event_name": "SessionStart", "session_id": "s/1", "source": "startup", "cwd": "{}"}}"#,
            p.dir.display()
        );
        let out = p.dene(&["hook", agent], &payload);
        assert!(out.status.success(), "{}", combined(&out));
        assert!(
            out.stdout.is_empty(),
            "hook stdout stays clean: {}",
            combined(&out)
        );
    }
    let out = p.dene(&["checkpoint", "list"], "");
    assert!(combined(&out).contains("session-s-1"), "{}", combined(&out));

    // No cwd field: falls back to the process working directory,
    // and a duplicate session checkpoint is silently ignored.
    let payload = r#"{"hook_event_name": "SessionStart", "session_id": "s/1", "source": "resume"}"#;
    let out = p.dene(&["hook", "claude"], payload);
    assert!(out.status.success(), "{}", combined(&out));
}

#[cfg(unix)]
#[test]
fn checkpoint_replaced_blob_errors_and_drop_removes_link_only() {
    let p = Proj::new("checkpoint-replaced");
    p.write("f.txt", "x\n");
    assert!(
        p.dene(&["checkpoint", "create", "base"], "")
            .status
            .success()
    );
    let store = p.tmpdir.join("dene_workspaces/checkpoints");
    let victim = p.tmpdir.join("victim");
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("keep.txt"), "keep\n").unwrap();
    // The checkpoint's only blob is replaced by a symlink into the
    // victim dir: restore must refuse it, drop must not follow it.
    let blob = fs::read_dir(store.join("blobs"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter_map(|e| fs::read_dir(e.path()).ok())
        .flat_map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()))
        .next()
        .expect("checkpoint blob");
    fs::remove_file(&blob).unwrap();
    std::os::unix::fs::symlink(&victim, &blob).unwrap();
    // Force the restore to actually place the file from the blob.
    p.write("f.txt", "changed\n");

    let out = p.dene(&["checkpoint", "restore", "base", "--yes"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("was replaced"),
        "{}",
        combined(&out)
    );

    let out = p.dene(&["checkpoint", "drop", "base"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(
        fs::read_to_string(victim.join("keep.txt")).unwrap(),
        "keep\n"
    );
}

#[cfg(unix)]
#[test]
fn checkpoint_store_symlink_refused() {
    let p = Proj::new("checkpoint-store-link");
    p.write("f.txt", "x\n");
    let workspaces = p.tmpdir.join("dene_workspaces");
    fs::create_dir_all(&workspaces).unwrap();
    let victim = p.tmpdir.join("victim-store");
    fs::create_dir_all(&victim).unwrap();
    std::os::unix::fs::symlink(&victim, workspaces.join("checkpoints")).unwrap();
    let out = p.dene(&["checkpoint", "create", "base"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("checkpoint store"),
        "{}",
        combined(&out)
    );
    assert!(fs::read_dir(&victim).unwrap().next().is_none());
}

#[cfg(unix)]
#[test]
fn checkpoint_restore_apply_failure_errors() {
    use std::os::unix::fs::PermissionsExt;
    if common::running_as_root() {
        return;
    }
    let p = Proj::new("checkpoint-restore-fail");
    p.write("sub/f.txt", "original\n");
    assert!(
        p.dene(&["checkpoint", "create", "base"], "")
            .status
            .success()
    );
    p.write("sub/f.txt", "changed\n");
    fs::set_permissions(p.dir.join("sub"), fs::Permissions::from_mode(0o500)).unwrap();
    let out = p.dene(&["checkpoint", "restore", "base", "--yes"], "");
    fs::set_permissions(p.dir.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("restore incomplete"),
        "{}",
        combined(&out)
    );
}

#[test]
fn checkpoint_store_as_file_refused() {
    let p = Proj::new("checkpoint-store-file");
    p.write("f.txt", "x\n");
    fs::write(p.tmpdir.join("dene_workspaces"), "not a dir").unwrap();
    let out = p.dene(&["checkpoint", "create", "base"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("checkpoint store"),
        "{}",
        combined(&out)
    );
    let out = p.dene(&["checkpoint", "list"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
}

#[cfg(unix)]
#[test]
fn checkpoint_create_unreadable_workspace_errors() {
    use std::os::unix::fs::PermissionsExt;
    if common::running_as_root() {
        return;
    }
    let p = Proj::new("checkpoint-unreadable");
    p.write("locked/f.txt", "x\n");
    fs::set_permissions(p.dir.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
    let out = p.dene(&["checkpoint", "create", "base"], "");
    fs::set_permissions(p.dir.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("cannot create checkpoint"),
        "{}",
        combined(&out)
    );
}

#[test]
fn checkpoint_drop_with_missing_tree() {
    let p = Proj::new("checkpoint-drop-missing-tree");
    p.write("f.txt", "x\n");
    assert!(
        p.dene(&["checkpoint", "create", "base"], "")
            .status
            .success()
    );
    let store = p.tmpdir.join("dene_workspaces/checkpoints");
    let tree = fs::read_dir(&store)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|path| path.is_dir() && !path.is_symlink())
        .expect("checkpoint tree");
    fs::remove_dir_all(&tree).unwrap();
    let out = p.dene(&["checkpoint", "drop", "base"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let out = p.dene(&["checkpoint", "list"], "");
    assert!(
        combined(&out).contains("no checkpoints"),
        "{}",
        combined(&out)
    );
}

#[test]
fn undo_restores_latest_and_labeled() {
    let p = Proj::new("undo-basic");
    p.write("f.txt", "v1\n");
    assert!(
        p.dene(&["checkpoint", "create", "first"], "")
            .status
            .success()
    );
    p.write("f.txt", "v2\n");
    assert!(
        p.dene(&["checkpoint", "create", "second"], "")
            .status
            .success()
    );
    p.write("f.txt", "v3\n");

    // No label: latest checkpoint wins.
    let out = p.dene(&["undo", "--yes"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(combined(&out).contains("second"), "{}", combined(&out));
    assert_eq!(p.read("f.txt").as_deref(), Some("v2\n"));

    // Labeled undo goes to the named checkpoint.
    let out = p.dene(&["undo", "first", "--yes"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("f.txt").as_deref(), Some("v1\n"));

    // Prompt path (no --yes) reads the answer like restore does;
    // without a label it again resolves the latest ("second").
    p.write("f.txt", "v9\n");
    let out = p.dene(&["undo"], "y\n");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("f.txt").as_deref(), Some("v2\n"));
}

#[test]
fn undo_and_status_without_checkpoints_error() {
    let p = Proj::new("undo-empty");
    let out = p.dene(&["undo", "--yes"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("no checkpoints"),
        "{}",
        combined(&out)
    );
    let out = p.dene(&["checkpoint", "status"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
}

#[test]
fn checkpoint_status_direction_and_clean() {
    let p = Proj::new("status-basic");
    p.write("keep.txt", "v1\n");
    p.write("gone.txt", "bye\n");
    assert!(
        p.dene(&["checkpoint", "create", "base"], "")
            .status
            .success()
    );

    // Clean tree: explicit no-changes line.
    let out = p.dene(&["checkpoint", "status", "base"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(combined(&out).contains("no changes"), "{}", combined(&out));

    p.write("keep.txt", "v2\n");
    p.write("new.txt", "hi\n");
    fs::remove_file(p.dir.join("gone.txt")).unwrap();
    let out = p.dene(&["checkpoint", "status", "base"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let text = combined(&out);
    assert!(text.contains("new.txt"), "{text}");
    assert!(text.contains("gone.txt"), "{text}");
    assert!(text.contains("keep.txt"), "{text}");
    // Additions/deletions carry their A/D markers.
    assert!(text.contains("A  new.txt"), "{text}");
    assert!(text.contains("D  gone.txt"), "{text}");

    // Default status resolves the latest checkpoint too.
    let out = p.dene(&["checkpoint", "status"], "");
    assert!(out.status.success(), "{}", combined(&out));

    // Unknown label errors.
    let out = p.dene(&["checkpoint", "status", "nope"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("no checkpoint named"),
        "{}",
        combined(&out)
    );
}

#[test]
fn user_prompt_submit_creates_turn_checkpoint_and_prunes() {
    let p = Proj::new("turn-checkpoints");
    p.write("f.txt", "x\n");
    let payload = |sid: &str| {
        format!(
            r#"{{"hook_event_name": "UserPromptSubmit", "session_id": "{sid}", "cwd": "{}"}}"#,
            p.dir.display()
        )
    };
    for agent in ["claude", "codex"] {
        let out = p.dene(&["hook", agent], &payload("sess1"));
        assert!(out.status.success(), "{}", combined(&out));
        assert!(
            out.stdout.is_empty(),
            "hook stdout stays clean: {}",
            combined(&out)
        );
    }
    let out = p.dene(&["checkpoint", "list"], "");
    let text = combined(&out);
    assert!(text.contains("turn-sess1-"), "{text}");

    // 25 more turns, each with a change (empty turns store no
    // checkpoint): retention caps turn checkpoints at 20.
    for i in 0..25 {
        p.write("f.txt", &format!("x{i}\n"));
        let out = p.dene(&["hook", "claude"], &payload("sess1"));
        assert!(out.status.success(), "{}", combined(&out));
    }
    let out = p.dene(&["checkpoint", "list"], "");
    let text = combined(&out);
    let turns = text
        .lines()
        .filter(|l| l.starts_with("turn-sess1-"))
        .count();
    assert_eq!(
        turns, 20,
        "exactly the newest 20 turn checkpoints kept: {text}"
    );

    // No cwd field: falls back to process cwd, still silent success.
    let out = p.dene(
        &["hook", "claude"],
        r#"{"hook_event_name": "UserPromptSubmit", "session_id": "nocwd"}"#,
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert!(out.stdout.is_empty(), "{}", combined(&out));
}

#[test]
fn user_prompt_submit_broken_store_stays_silent() {
    let p = Proj::new("turn-broken-store");
    p.write("f.txt", "x\n");
    // Store root is a regular file: checkpoint creation must
    // fail silently inside the hook (no stdout, exit 0).
    fs::write(p.tmpdir.join("dene_workspaces"), "not a dir").unwrap();
    let payload = format!(
        r#"{{"hook_event_name": "UserPromptSubmit", "session_id": "s1", "cwd": "{}"}}"#,
        p.dir.display()
    );
    let out = p.dene(&["hook", "claude"], &payload);
    assert!(out.status.success(), "{}", combined(&out));
    assert!(out.stdout.is_empty(), "{}", combined(&out));
}

#[cfg(unix)]
#[test]
fn user_prompt_submit_create_failure_stays_silent() {
    use std::os::unix::fs::PermissionsExt;
    if common::running_as_root() {
        return;
    }
    let p = Proj::new("turn-create-fails");
    p.write("locked/f.txt", "x\n");
    fs::set_permissions(p.dir.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
    let payload = format!(
        r#"{{"hook_event_name": "UserPromptSubmit", "session_id": "s1", "cwd": "{}"}}"#,
        p.dir.display()
    );
    let out = p.dene(&["hook", "claude"], &payload);
    fs::set_permissions(p.dir.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(out.status.success(), "{}", combined(&out));
    assert!(out.stdout.is_empty(), "{}", combined(&out));
}

#[test]
fn undo_duplicate_label_picks_newest_tree() {
    let p = Proj::new("undo-duplicate-label");
    p.write("f.txt", "v1\n");
    assert!(
        p.dene(&["checkpoint", "create", "base"], "")
            .status
            .success()
    );
    // Simulate a concurrent create that produced a second "base"
    // checkpoint with newer content: capture the newer content for
    // real, then re-label a copy of that checkpoint as a newer
    // duplicate "base" (created + id nanos both newer).
    p.write("f.txt", "v2-newer\n");
    assert!(
        p.dene(&["checkpoint", "create", "second"], "")
            .status
            .success()
    );
    let store = p.tmpdir.join("dene_workspaces/checkpoints");
    let second_sidecar = fs::read_dir(&store)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|x| {
            x.extension().is_some_and(|e| e == "json")
                && !x
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .contains("manifest")
                && serde_json::from_str::<serde_json::Value>(
                    &fs::read_to_string(x).unwrap_or_default(),
                )
                .is_ok_and(|v| v["label"] == "second")
        })
        .expect("second sidecar");
    let second_id = second_sidecar
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let new_id = "dene-9-9999999999999999999-0";
    fs::copy(
        store.join(format!("{second_id}.manifest.json")),
        store.join(format!("{new_id}.manifest.json")),
    )
    .unwrap();
    let mut meta: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&second_sidecar).unwrap()).unwrap();
    meta["label"] = serde_json::json!("base");
    meta["created"] = serde_json::json!(9999999999u64);
    fs::write(
        store.join(format!("{new_id}.json")),
        serde_json::to_string(&meta).unwrap(),
    )
    .unwrap();

    p.write("f.txt", "current\n");
    let out = p.dene(&["undo", "base", "--yes"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("f.txt").as_deref(), Some("v2-newer\n"));
}

#[test]
fn hook_empty_cwd_and_missing_session_id() {
    let p = Proj::new("turn-empty-cwd");
    p.write("f.txt", "x\n");
    // Empty cwd string is treated as absent (process workspace).
    let payload = r#"{"hook_event_name": "UserPromptSubmit", "session_id": "emptycwd", "cwd": ""}"#;
    let out = p.dene(&["hook", "claude"], payload);
    assert!(out.status.success(), "{}", combined(&out));
    assert!(out.stdout.is_empty(), "{}", combined(&out));
    // Change the tree so the next turn is not an empty capture.
    p.write("f.txt", "y\n");
    // Missing session_id: sanitizes to the empty bucket label.
    let payload = format!(
        r#"{{"hook_event_name": "UserPromptSubmit", "cwd": "{}"}}"#,
        p.dir.display()
    );
    let out = p.dene(&["hook", "codex"], &payload);
    assert!(out.status.success(), "{}", combined(&out));
    let out = p.dene(&["checkpoint", "list"], "");
    let text = combined(&out);
    assert!(text.contains("turn-emptycwd-"), "{text}");
    assert!(text.contains("turn--"), "{text}");
}

#[test]
fn checkpoint_status_ignores_dotgit_churn() {
    let p = Proj::new("status-dotgit");
    p.write(".git/HEAD", "ref: refs/heads/main\n");
    p.write("f.txt", "v1\n");
    assert!(
        p.dene(&["checkpoint", "create", "base"], "")
            .status
            .success()
    );
    p.write(".git/HEAD", "ref: refs/heads/other\n");
    p.write("f.txt", "v2\n");
    let out = p.dene(&["checkpoint", "status", "base"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let text = combined(&out);
    assert!(text.contains("f.txt"), "{text}");
    assert!(!text.contains(".git"), "{text}");
}

#[test]
fn undo_unknown_label_errors() {
    let p = Proj::new("undo-unknown-label");
    p.write("f.txt", "x\n");
    assert!(
        p.dene(&["checkpoint", "create", "base"], "")
            .status
            .success()
    );
    let out = p.dene(&["undo", "nope", "--yes"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("no checkpoint named"),
        "{}",
        combined(&out)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn run_apply_retains_undo_point() {
    let p = Proj::new("run-retain");
    p.write("f.txt", "v1\n");
    let out = p.dene(
        &["run", "--apply", "--", "sh", "-c", "printf v2 > f.txt"],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("f.txt").as_deref(), Some("v2"));
    let out = p.dene(&["checkpoint", "list"], "");
    let text = combined(&out);
    assert!(text.contains("run-"), "run checkpoint retained: {text}");
    // The retained point is the pre-run state.
    let out = p.dene(&["undo", "--yes"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("f.txt").as_deref(), Some("v1\n"));
}

#[test]
fn run_no_retention_when_nothing_applied() {
    let p = Proj::new("run-no-retain");
    p.write("f.txt", "v1\n");
    // No-change run: nothing to undo to.
    let out = p.dene(&["run", "--apply", "--", "true"], "");
    assert!(out.status.success(), "{}", combined(&out));
    // Discarded change: workspace never moved, no point retained.
    let out = p.dene(
        &["run", "--discard", "--", "sh", "-c", "printf v2 > f.txt"],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    // Failed run: auto-discarded, no retention.
    let out = p.dene(
        &[
            "run",
            "--apply",
            "--",
            "sh",
            "-c",
            "printf v3 > f.txt; exit 1",
        ],
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let out = p.dene(&["checkpoint", "list"], "");
    let text = combined(&out);
    assert!(
        !text.lines().any(|l| l.starts_with("run-")),
        "no retention expected: {text}"
    );
    assert_eq!(p.read("f.txt").as_deref(), Some("v1\n"));
}

#[test]
fn run_keep_sandbox_skips_retention() {
    let p = Proj::new("run-keep-noretain");
    p.write("f.txt", "v1\n");
    let out = p.dene(
        &[
            "run",
            "--apply",
            "--keep-sandbox",
            "--",
            "sh",
            "-c",
            "printf v2 > f.txt",
        ],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("Sandbox kept at"),
        "{}",
        combined(&out)
    );
    let out = p.dene(&["checkpoint", "list"], "");
    let list_text = combined(&out);
    assert!(
        list_text.lines().any(|l| l.starts_with("run-")),
        "keep-sandbox no longer blocks retention: {list_text}"
    );
}

#[test]
fn run_retention_delta_preserves_intervening_edits() {
    #[cfg(target_os = "linux")]
    let _ = (); // overlay runs also retain via delta (engine-independent)
    let p = Proj::new("run-delta");
    p.write("f.txt", "v1\n");
    p.write("other.txt", "keep me\n");
    let out = p.dene(
        &["run", "--apply", "--", "sh", "-c", "printf v2 > f.txt"],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    // Intervening user edit to an untouched file must survive undo.
    p.write("other.txt", "user edit after run\n");
    let out = p.dene(&["undo", "--yes"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("f.txt").as_deref(), Some("v1\n"));
    assert_eq!(
        p.read("other.txt").as_deref(),
        Some("user edit after run\n")
    );
}

#[test]
fn run_no_retain_flag_and_env() {
    let p = Proj::new("run-noretain");
    p.write("f.txt", "v1\n");
    let out = p.dene(
        &[
            "run",
            "--apply",
            "--no-retain",
            "--",
            "sh",
            "-c",
            "printf v2 > f.txt",
        ],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let out = dene_env(
        &p,
        &["run", "--apply", "--", "sh", "-c", "printf v3 > f.txt"],
        &[("DENE_RUN_RETENTION", "0")],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let out = p.dene(&["checkpoint", "list"], "");
    let text = combined(&out);
    assert!(!text.lines().any(|l| l.starts_with("run-")), "{text}");
}

#[test]
fn run_quiet_retention_default_off_env_force_on() {
    let p = Proj::new("run-quiet-retain");
    p.write("f.txt", "v1\n");
    let out = dene_env(
        &p,
        &["run", "--apply", "--", "sh", "-c", "printf v2 > f.txt"],
        &[("DENE_QUIET", "1")],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let out = p.dene(&["checkpoint", "list"], "");
    assert!(
        !combined(&out).lines().any(|l| l.starts_with("run-")),
        "{}",
        combined(&out)
    );
    let out = dene_env(
        &p,
        &["run", "--apply", "--", "sh", "-c", "printf v3 > f.txt"],
        &[("DENE_QUIET", "1"), ("DENE_RUN_RETENTION", "1")],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let out = p.dene(&["checkpoint", "list"], "");
    assert!(
        combined(&out).lines().any(|l| l.starts_with("run-")),
        "{}",
        combined(&out)
    );
}

#[test]
fn run_keep_sandbox_still_retains_delta() {
    let p = Proj::new("run-keep-retains");
    p.write("f.txt", "v1\n");
    let out = p.dene(
        &[
            "run",
            "--apply",
            "--keep-sandbox",
            "--",
            "sh",
            "-c",
            "printf v2 > f.txt",
        ],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let out = p.dene(&["checkpoint", "list"], "");
    assert!(
        combined(&out).lines().any(|l| l.starts_with("run-")),
        "{}",
        combined(&out)
    );
}

#[test]
fn checkpoint_status_warns_on_unreadable_workspace() {
    if running_as_root() {
        return; // chmod 000 does not block root
    }
    let p = Proj::new("status-locked");
    p.write("sub/keep.txt", "x\n");
    let out = p.dene(&["checkpoint", "create", "base"], "");
    assert!(out.status.success(), "{}", combined(&out));
    lock_dir(&p, "sub");
    let out = p.dene(&["checkpoint", "status"], "");
    unlock_dir(&p, "sub");
    assert!(
        combined(&out).contains("could not be read"),
        "{}",
        combined(&out)
    );
    assert_eq!(p.read("sub/keep.txt").as_deref(), Some("x\n"));
}

#[test]
fn checkpoint_restore_corrupt_manifest_fails_safely() {
    let p = Proj::new("corrupt-manifest");
    p.write("f.txt", "original\n");
    let out = p.dene(&["checkpoint", "create", "base"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let store = p.tmpdir.join("dene_workspaces/checkpoints");
    for entry in fs::read_dir(&store).unwrap().filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.to_string_lossy().ends_with(".manifest.json") {
            fs::write(&path, "garbage").unwrap();
        }
    }
    p.write("f.txt", "changed\n");
    let out = p.dene(&["checkpoint", "restore", "base", "--yes"], "");
    assert!(!out.status.success(), "{}", combined(&out));
    assert!(combined(&out).contains("corrupt"), "{}", combined(&out));
    assert_eq!(
        p.read("f.txt").as_deref(),
        Some("changed\n"),
        "corrupt manifest must not rewrite the workspace"
    );
}
