use super::manifest::*;
use super::retention::*;
use super::store::*;
use super::*;

#[test]
fn metas_roundtrip_and_filter_by_workspace() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-unit-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("f.txt"), "x").unwrap();
    let meta = create_at(&root, &ws, "base", "").unwrap();
    assert_eq!(meta.label, "base");
    assert!(
        create_at(&root, &ws, "base", "").is_err(),
        "duplicate rejected"
    );
    assert_eq!(list_for(&root, &ws).len(), 1);
    assert!(list_for(&root, &root.join("elsewhere")).is_empty());
    // Same label in another workspace is a different checkpoint.
    let other = root.join("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("g.txt"), "y").unwrap();
    assert!(create_at(&root, &other, "base", "").is_ok());
    // Restore brings the first workspace back.
    fs::write(ws.join("f.txt"), "changed").unwrap();
    restore_at(&root, &ws, "base", true).unwrap();
    assert_eq!(fs::read_to_string(ws.join("f.txt")).unwrap(), "x");
    assert!(read_metas(&root.join("missing-store")).is_empty());
    drop_at(&root, &ws, "base").unwrap();
    assert!(list_for(&root, &ws).is_empty());
    assert!(drop_at(&root, &ws, "base").is_err());
    let _ = fs::remove_dir_all(&root);
}

fn craft(root: &Path, ws: &Path, id: &str, label: &str, created: u64, origin: &str) {
    fs::create_dir_all(root.join(id)).unwrap();
    let meta = Meta {
        label: label.to_string(),
        workspace: workspace_key(ws),
        created,
        origin: origin.to_string(),
        kind: if origin == "run" {
            "delta".to_string()
        } else {
            "full".to_string()
        },
        added: Vec::new(),
        added_dirs: Vec::new(),
        deleted_dirs: Vec::new(),
    };
    fs::write(
        root.join(format!("{id}.json")),
        serde_json::to_string(&meta).unwrap(),
    )
    .unwrap();
    // Real checkpoints always pair a sidecar with a manifest.
    write_manifest(root, id, &Manifest::default()).unwrap();
}

#[test]
fn latest_prune_and_status_ordering() {
    assert!(now_nanos() > 0);
    assert_eq!(id_nanos("dene-42-123456789-0"), 123456789);
    assert_eq!(id_nanos("junk"), 0);
    let root = std::env::temp_dir().join(format!("dene-ckpt-core-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    // Same created second: nanos decides.
    craft(&root, &ws, "dene-1-100-0", "turn-s-100", 1000, "turn");
    craft(&root, &ws, "dene-1-300-0", "turn-s-300", 1000, "turn");
    craft(&root, &ws, "dene-1-200-0", "turn-s-200", 1000, "turn");
    craft(&root, &ws, "dene-2-50-0", "session-s", 900, "");
    craft(&root, &ws, "dene-3-9999-0", "mine", 100, "");
    let key = workspace_key(&ws);
    let (id, meta) = latest_at(&root, &key).unwrap();
    assert_eq!(id, "dene-1-300-0");
    assert_eq!(meta.label, "turn-s-300");
    assert!(latest_at(&root, "no-such-workspace").is_none());

    // Prune keeps newest 2 turn checkpoints, spares the rest.
    prune_labeled_at(&root, &key, "turn-s-", 2, "turn");
    let labels: Vec<String> = read_metas(&root)
        .into_iter()
        .map(|(_, m)| m.label)
        .collect();
    assert!(labels.contains(&"turn-s-300".to_string()), "{labels:?}");
    assert!(labels.contains(&"turn-s-200".to_string()), "{labels:?}");
    assert!(!labels.contains(&"turn-s-100".to_string()), "{labels:?}");
    assert!(labels.contains(&"session-s".to_string()), "{labels:?}");
    assert!(labels.contains(&"mine".to_string()), "{labels:?}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn status_direction_created_after_is_added() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-status-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("keep.txt"), "v1").unwrap();
    fs::write(ws.join("gone.txt"), "bye").unwrap();
    create_at(&root, &ws, "base", "").unwrap();
    fs::write(ws.join("keep.txt"), "v2").unwrap();
    fs::write(ws.join("new.txt"), "hi").unwrap();
    fs::remove_file(ws.join("gone.txt")).unwrap();
    let report = status_at(&root, &ws, "base").unwrap();
    assert_eq!(report.added, vec![PathBuf::from("new.txt")]);
    assert_eq!(report.deleted, vec![PathBuf::from("gone.txt")]);
    assert_eq!(report.modified, vec![PathBuf::from("keep.txt")]);
    assert!(status_at(&root, &ws, "nope").is_err());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn prune_never_touches_manual_or_cross_session_turn_labels() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-scope-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    // Manual checkpoint that merely looks like a turn label.
    craft(&root, &ws, "dene-1-10-0", "turn-s1-keep", 10, "");
    // Hand-made turn-shaped label with non-nanos suffix.
    craft(&root, &ws, "dene-1-20-0", "turn-s1-abc", 20, "turn");
    // Another session whose id extends this one's prefix.
    craft(&root, &ws, "dene-1-30-0", "turn-s1-b-30", 30, "turn");
    // Genuine turns of s1.
    craft(&root, &ws, "dene-1-40-0", "turn-s1-40", 40, "turn");
    let key = workspace_key(&ws);
    prune_labeled_at(&root, &key, "turn-s1-", 0, "turn");
    let labels: Vec<String> = read_metas(&root)
        .into_iter()
        .map(|(_, m)| m.label)
        .collect();
    assert!(labels.contains(&"turn-s1-keep".to_string()), "{labels:?}");
    assert!(labels.contains(&"turn-s1-abc".to_string()), "{labels:?}");
    assert!(labels.contains(&"turn-s1-b-30".to_string()), "{labels:?}");
    assert!(!labels.contains(&"turn-s1-40".to_string()), "{labels:?}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn find_meta_picks_newest_duplicate_and_reads_old_sidecars() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-dup-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    craft(&root, &ws, "dene-1-100-0", "base", 1000, "");
    craft(&root, &ws, "dene-1-300-0", "base", 1000, "");
    let key = workspace_key(&ws);
    let (id, _) = find_meta(&root, &key, "base").unwrap();
    assert_eq!(id, "dene-1-300-0", "newest duplicate wins, not fs order");
    // Legacy tree sidecars (written before the kind field
    // existed) are ignored: the store is tmp-ephemeral and the
    // tree format is no longer read.
    fs::create_dir_all(root.join("dene-5-1-0")).unwrap();
    fs::write(
        root.join("dene-5-1-0.json"),
        format!(
            "{{\"label\":\"old\",\"workspace\":{},\"created\":1}}",
            serde_json::to_string(&key).unwrap()
        ),
    )
    .unwrap();
    let metas = read_metas(&root);
    let labels: Vec<&str> = metas.iter().map(|(_, m)| m.label.as_str()).collect();
    assert!(
        !metas.iter().any(|(_, m)| m.label == "old"),
        "legacy sidecar ignored: {labels:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn prune_caps_run_checkpoints_at_newest() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-runprune-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    for i in 1..=25u64 {
        craft(
            &root,
            &ws,
            &format!("dene-1-{i}-0"),
            &format!("run-{i}"),
            i,
            "",
        );
    }
    craft(&root, &ws, "dene-1-999-0", "mine", 1, "");
    let key = workspace_key(&ws);
    prune_labeled_at(&root, &key, "run-", 20, "");
    let labels: Vec<String> = read_metas(&root)
        .into_iter()
        .map(|(_, m)| m.label)
        .collect();
    assert_eq!(labels.len(), 21, "20 run- kept + manual: {labels:?}");
    assert!(labels.contains(&"run-25".to_string()), "{labels:?}");
    assert!(labels.contains(&"run-6".to_string()), "{labels:?}");
    assert!(!labels.contains(&"run-5".to_string()), "{labels:?}");
    assert!(labels.contains(&"mine".to_string()), "{labels:?}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn find_meta_tie_breaks_on_id_counter() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-tie-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    craft(&root, &ws, "dene-1-100-0", "base", 1000, "");
    craft(&root, &ws, "dene-1-100-7", "base", 1000, "");
    let key = workspace_key(&ws);
    let (id, _) = latest_at(&root, &key).unwrap();
    assert_eq!(
        id, "dene-1-100-7",
        "counter segment breaks exact nanos ties"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn read_metas_skips_malformed_ids() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-badid-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    craft(&root, &ws, "dene-1-100-0", "good", 1000, "");
    // Hand-planted sidecars whose stems are not checkpoint ids
    // (including traversal-shaped ones) must never be read.
    for name in ["..json", "junk.json", "dene-x-y-z.json"] {
        fs::write(
            root.join(name),
            format!(
                "{{\"label\":\"planted\",\"workspace\":{},\"created\":1}}",
                serde_json::to_string(&workspace_key(&ws)).unwrap()
            ),
        )
        .unwrap();
    }
    let labels: Vec<String> = read_metas(&root)
        .into_iter()
        .map(|(_, m)| m.label)
        .collect();
    assert_eq!(labels, vec!["good".to_string()]);
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn prune_sweeps_stale_orphans_only() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-orphan-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    craft(&root, &ws, "dene-1-100-0", "turn-s-100", 1000, "turn");
    // Orphan: tree dir without sidecar, backdated two hours.
    let stale = root.join("dene-7-111-0");
    fs::create_dir_all(&stale).unwrap();
    let old = SystemTime::now() - std::time::Duration::from_secs(7200);
    fs::File::open(&stale)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(old))
        .unwrap();
    // Fresh orphan: may be an in-flight create; must survive.
    let fresh = root.join("dene-7-222-0");
    fs::create_dir_all(&fresh).unwrap();
    let key = workspace_key(&ws);
    prune_labeled_at(&root, &key, "turn-s-", 20, "turn");
    prune_labeled_at(&root.join("missing-store"), &key, "turn-", 20, "turn");
    assert!(!stale.exists(), "stale orphan swept");
    assert!(
        fresh.exists(),
        "fresh orphan kept (possible in-flight create)"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn delta_capture_restore_and_status() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-delta-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("mod.txt"), "v1").unwrap();
    fs::write(ws.join("del.txt"), "gone-soon").unwrap();
    fs::write(ws.join("keep.txt"), "stable").unwrap();
    fs::create_dir_all(ws.join("gone-dir")).unwrap();
    // Simulated run report: mod.txt modified, del.txt deleted,
    // new.txt added — captured while ws still holds pre-state.
    let report = crate::diff_engine::DiffReport {
        incomplete: false,
        added: vec![PathBuf::from("new.txt")],
        modified: vec![PathBuf::from("mod.txt")],
        deleted: vec![PathBuf::from("del.txt")],
        added_dirs: vec![PathBuf::from("newdir")],
        deleted_dirs: vec![PathBuf::from("gone-dir")],
    };
    let meta = create_run_delta_at(&root, &ws, &report, "run-42", "dene-9-42-0").unwrap();
    assert_eq!(meta.origin, "run");
    assert_eq!(meta.added, vec!["new.txt".to_string()]);
    assert_eq!(meta.deleted_dirs, vec!["gone-dir".to_string()]);
    let pre = delta_map(&root, "dene-9-42-0").unwrap();
    assert_eq!(
        fs::read_to_string(blob_path(&root, &pre[Path::new("mod.txt")].hash)).unwrap(),
        "v1"
    );
    assert_eq!(
        fs::read_to_string(blob_path(&root, &pre[Path::new("del.txt")].hash)).unwrap(),
        "gone-soon"
    );
    assert!(
        !pre.contains_key(Path::new("keep.txt")),
        "unchanged files are not stored"
    );
    assert!(
        !pre.contains_key(Path::new("new.txt")),
        "added files have no pre-image"
    );
    // Nothing changed yet: status is clean.
    let clean = status_at(&root, &ws, "run-42").unwrap();
    assert!(clean.is_empty(), "clean status: {clean:?}");

    // The run happens: workspace moves on.
    fs::write(ws.join("mod.txt"), "v2").unwrap();
    fs::remove_file(ws.join("del.txt")).unwrap();
    fs::write(ws.join("new.txt"), "created").unwrap();
    fs::create_dir_all(ws.join("newdir")).unwrap();
    fs::remove_dir(ws.join("gone-dir")).unwrap();
    fs::write(ws.join("keep.txt"), "user edit after").unwrap();

    // Status reads as changes since the checkpoint.
    let status = status_at(&root, &ws, "run-42").unwrap();
    assert_eq!(status.added, vec![PathBuf::from("new.txt")]);
    assert_eq!(status.modified, vec![PathBuf::from("mod.txt")]);
    assert_eq!(status.deleted, vec![PathBuf::from("del.txt")]);
    assert_eq!(status.added_dirs, vec![PathBuf::from("newdir")]);
    assert_eq!(status.deleted_dirs, vec![PathBuf::from("gone-dir")]);
    assert!(status_at(&root, &ws, "nope").is_err());
    // User already removed the added file: restore tolerates it.
    fs::remove_file(ws.join("new.txt")).unwrap();

    // Restore: delta paths return, intervening edit survives.
    let back = restore_core(&root, &ws, "run-42", true).unwrap();
    assert_eq!(back.added, vec![PathBuf::from("del.txt")]);
    // new.txt was already gone before restore: nothing to delete.
    assert!(back.deleted.is_empty(), "{:?}", back.deleted);
    assert_eq!(fs::read_to_string(ws.join("mod.txt")).unwrap(), "v1");
    assert_eq!(fs::read_to_string(ws.join("del.txt")).unwrap(), "gone-soon");
    assert!(!ws.join("new.txt").exists());
    assert!(!ws.join("newdir").exists(), "added dir removed");
    assert!(ws.join("gone-dir").is_dir(), "deleted dir recreated");
    assert_eq!(
        fs::read_to_string(ws.join("keep.txt")).unwrap(),
        "user edit after"
    );
    // An unrelated fifo in the workspace is not this
    // checkpoint's business (delta status is scoped).
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("mkfifo")
            .arg(ws.join("pipe"))
            .status();
        let st = status_at(&root, &ws, "run-42").unwrap();
        assert!(st.added.is_empty() && st.deleted.is_empty(), "{st:?}");
        let _ = fs::remove_file(ws.join("pipe"));
    }
    // Second added file appears; restore deletes it again.
    fs::write(ws.join("new.txt"), "again").unwrap();
    restore_core(&root, &ws, "run-42", true).unwrap();
    assert!(!ws.join("new.txt").exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn delta_capture_failure_cleans_up() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-deltaerr-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    // Report names a file that does not exist in the workspace.
    let report = crate::diff_engine::DiffReport {
        incomplete: false,
        modified: vec![PathBuf::from("ghost.txt")],
        ..Default::default()
    };
    assert!(create_run_delta_at(&root, &ws, &report, "run-1", "dene-9-1-0").is_err());
    assert!(
        !root.join("dene-9-1-0.json").exists() && !manifest_path(&root, "dene-9-1-0").exists(),
        "nothing published on capture failure"
    );
    // Duplicate label is rejected before any capture.
    fs::write(ws.join("real.txt"), "x").unwrap();
    let report2 = crate::diff_engine::DiffReport {
        incomplete: false,
        modified: vec![PathBuf::from("real.txt")],
        ..Default::default()
    };
    create_run_delta_at(&root, &ws, &report2, "run-1", "dene-9-2-0").unwrap();
    assert!(create_run_delta_at(&root, &ws, &report2, "run-1", "dene-9-3-0").is_err());
    // Sidecar path blocked by a directory: nothing is published
    // (the manifest alone is never listed or resolved).
    fs::create_dir_all(root.join("dene-9-4-0.json")).unwrap();
    assert!(create_run_delta_at(&root, &ws, &report2, "run-4", "dene-9-4-0").is_err());
    assert!(
        find_meta(&root, &workspace_key(&ws), "run-4").is_none(),
        "unpublished on sidecar failure"
    );
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn delta_symlink_lifecycle() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-symlink-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("mod.txt"), "v1").unwrap();
    std::os::unix::fs::symlink("mod.txt", ws.join("link.txt")).unwrap();
    let report = crate::diff_engine::DiffReport {
        incomplete: false,
        modified: vec![PathBuf::from("link.txt")],
        ..Default::default()
    };
    create_run_delta_at(&root, &ws, &report, "run-7", "dene-9-7-0").unwrap();
    let pre = delta_map(&root, "dene-9-7-0").unwrap();
    let retained = &pre[Path::new("link.txt")].entry;
    assert!(
        matches!(retained, crate::diff_engine::EntryKind::Symlink(t) if t == Path::new("mod.txt"))
    );
    // Unchanged link: clean status.
    assert!(status_at(&root, &ws, "run-7").unwrap().is_empty());
    // Retargeted link: modified.
    fs::remove_file(ws.join("link.txt")).unwrap();
    std::os::unix::fs::symlink("del.txt", ws.join("link.txt")).unwrap();
    let st = status_at(&root, &ws, "run-7").unwrap();
    assert_eq!(st.modified, vec![PathBuf::from("link.txt")], "{st:?}");
    // Removed link: deleted.
    fs::remove_file(ws.join("link.txt")).unwrap();
    let st = status_at(&root, &ws, "run-7").unwrap();
    assert_eq!(st.deleted, vec![PathBuf::from("link.txt")], "{st:?}");
    // Restore brings the original target back.
    restore_at(&root, &ws, "run-7", true).unwrap();
    assert_eq!(
        fs::read_link(ws.join("link.txt")).unwrap(),
        Path::new("mod.txt")
    );
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn delta_status_broken_symlink_counts_modified() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-broken-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("mod.txt"), "v1").unwrap();
    let report = crate::diff_engine::DiffReport {
        incomplete: false,
        modified: vec![PathBuf::from("mod.txt")],
        ..Default::default()
    };
    create_run_delta_at(&root, &ws, &report, "run-8", "dene-9-8-0").unwrap();
    // Workspace path replaced by a dangling symlink: metadata
    // follows the link and fails -> counts as modified.
    fs::remove_file(ws.join("mod.txt")).unwrap();
    std::os::unix::fs::symlink("nowhere", ws.join("mod.txt")).unwrap();
    let st = status_at(&root, &ws, "run-8").unwrap();
    assert_eq!(st.modified, vec![PathBuf::from("mod.txt")], "{st:?}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn restore_delta_error_paths() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-restoreerr-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(ws.join("sub")).unwrap();
    fs::write(ws.join("sub/f.txt"), "v1").unwrap();
    let report = crate::diff_engine::DiffReport {
        incomplete: false,
        modified: vec![PathBuf::from("sub/f.txt")],
        ..Default::default()
    };
    create_run_delta_at(&root, &ws, &report, "run-9", "dene-9-9-0").unwrap();
    // Parent dir replaced by a regular file: copy-back blocked.
    fs::remove_dir_all(ws.join("sub")).unwrap();
    fs::write(ws.join("sub"), "blocker").unwrap();
    let err = restore_core(&root, &ws, "run-9", true).err().unwrap();
    assert!(err.contains("cannot restore"), "{err}");
    // Destination replaced by an empty directory: the atomic
    // place replaces it wholesale.
    fs::remove_file(ws.join("sub")).unwrap();
    fs::create_dir_all(ws.join("sub/f.txt")).unwrap();
    restore_core(&root, &ws, "run-9", true).unwrap();
    assert_eq!(fs::read_to_string(ws.join("sub/f.txt")).unwrap(), "v1");
    // Deleted-dir recreate blocked by a regular file.
    let report2 = crate::diff_engine::DiffReport {
        incomplete: false,
        deleted_dirs: vec![PathBuf::from("blocked")],
        ..Default::default()
    };
    create_run_delta_at(&root, &ws, &report2, "run-10", "dene-9-10-0").unwrap();
    fs::write(ws.join("blocked"), "not a dir").unwrap();
    let err = restore_core(&root, &ws, "run-10", true).err().unwrap();
    assert!(err.contains("cannot restore blocked"), "{err}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn prune_never_touches_run_origin_manual_labels() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-runorigin-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    craft(&root, &ws, "dene-1-10-0", "run-10", 10, "run");
    craft(&root, &ws, "dene-1-20-0", "run-manual", 20, "");
    let key = workspace_key(&ws);
    prune_labeled_at(&root, &key, "run-", 0, "run");
    let labels: Vec<String> = read_metas(&root)
        .into_iter()
        .map(|(_, m)| m.label)
        .collect();
    assert!(!labels.contains(&"run-10".to_string()), "{labels:?}");
    assert!(labels.contains(&"run-manual".to_string()), "{labels:?}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn budget_eviction_keeps_manual_and_drops_oldest_auto() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-budget-{}", std::process::id()));
    assert_eq!(blob_bytes(&root.join("missing-store")), 0);
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    craft(&root, &ws, "dene-1-100-0", "run-100", 100, "run");
    craft(&root, &ws, "dene-1-90-0", "turn-x-90", 90, "turn");
    craft(&root, &ws, "dene-1-300-0", "mine", 300, "");
    // ~2 MB blob referenced by all three checkpoints' manifests.
    let big_hash = format!("ab{}", "0".repeat(62));
    let big_blob = blob_path(&root, &big_hash);
    fs::create_dir_all(big_blob.parent().unwrap()).unwrap();
    fs::write(&big_blob, vec![0u8; 2_000_000]).unwrap();
    fs::write(root.join("blobs/stray.txt"), "not a shard").unwrap();
    let tmp_blob = big_blob.with_file_name(".tmp-9-9-deadbeef");
    fs::write(&tmp_blob, "in flight").unwrap();
    let manifest_with_blob = |path: &str| Manifest {
        upserts: vec![ManifestEntry {
            path: path.to_string(),
            kind: "f".to_string(),
            hash: big_hash.clone(),
            len: 2_000_000,
            mtime_set: false,
            mtime_secs: 0,
            mtime_nanos: 0,
            mode: 0o644,
            target: String::new(),
            ctime_set: false,
            ctime_secs: 0,
            ctime_nanos: 0,
            ino: 0,
            dev: 0,
            pack: 0,
            offset: 0,
        }],
        ..Default::default()
    };
    write_manifest(&root, "dene-1-100-0", &manifest_with_blob("blob.bin")).unwrap();
    write_manifest(&root, "dene-1-90-0", &manifest_with_blob("blob.bin")).unwrap();
    let mut manual = manifest_with_blob("blob.bin");
    manual.upserts.push(ManifestEntry {
        path: "link".to_string(),
        kind: "l".to_string(),
        hash: String::new(),
        len: 0,
        mtime_set: false,
        mtime_secs: 0,
        mtime_nanos: 0,
        mode: 0,
        target: "blob.bin".to_string(),
        ctime_set: false,
        ctime_secs: 0,
        ctime_nanos: 0,
        ino: 0,
        dev: 0,
        pack: 0,
        offset: 0,
    });
    write_manifest(&root, "dene-1-300-0", &manual).unwrap();
    evict_to_budget(&root, 1_000_000);
    assert!(
        !root.join("dene-1-90-0.json").exists(),
        "oldest turn (full) evicted via rebase drop"
    );
    assert!(
        !root.join("dene-1-100-0.json").exists(),
        "oldest run (delta) evicted"
    );
    assert!(
        root.join("dene-1-300-0.json").exists(),
        "manual never evicted"
    );
    assert!(big_blob.exists(), "blob still referenced by manual");
    assert!(
        root.join("blobs/stray.txt").exists(),
        "stray file untouched"
    );
    assert!(tmp_blob.exists(), "in-flight clone left alone");
    drop_at(&root, &ws, "mine").unwrap();
    gc_blobs(&root);
    assert!(!big_blob.exists(), "unreferenced blob collected");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn evict_stops_when_rebase_write_fails() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-evictfail-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    craft(&root, &ws, "dene-1-100-0", "turn-x-100", 100, "turn");
    craft(&root, &ws, "dene-1-200-0", "mine", 200, "");
    let big_hash = format!("cd{}", "1".repeat(62));
    let big_blob = blob_path(&root, &big_hash);
    fs::create_dir_all(big_blob.parent().unwrap()).unwrap();
    fs::write(&big_blob, vec![0u8; 2_000_000]).unwrap();
    write_manifest(
        &root,
        "dene-1-100-0",
        &Manifest {
            upserts: vec![ManifestEntry {
                path: "blob.bin".to_string(),
                kind: "f".to_string(),
                hash: big_hash,
                len: 2_000_000,
                mtime_set: false,
                mtime_secs: 0,
                mtime_nanos: 0,
                mode: 0o644,
                target: String::new(),
                ctime_set: false,
                ctime_secs: 0,
                ctime_nanos: 0,
                ino: 0,
                dev: 0,
                pack: 0,
                offset: 0,
            }],
            ..Default::default()
        },
    )
    .unwrap();
    // Successor's manifest path blocked: rebasing it fails, and
    // eviction must stop rather than spin.
    fs::remove_file(manifest_path(&root, "dene-1-200-0")).unwrap();
    fs::create_dir_all(manifest_path(&root, "dene-1-200-0")).unwrap();
    evict_to_budget(&root, 1);
    assert!(root.join("dene-1-100-0.json").exists(), "nothing dropped");
    assert!(big_blob.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn retention_policy_env_parsing() {
    // SAFETY of env races: only this test reads/writes these
    // vars in-process; other checkpoint tests use explicit roots.
    unsafe { std::env::remove_var("DENE_CHECKPOINT_KEEP_RUN") };
    unsafe { std::env::remove_var("DENE_CHECKPOINT_BUDGET_MB") };
    let p = retention_policy();
    assert_eq!(p.keep_run, 20);
    assert_eq!(p.keep_turn, 20);
    assert_eq!(p.budget_bytes, 1024 * 1024 * 1024);
    unsafe { std::env::set_var("DENE_CHECKPOINT_KEEP_RUN", "3") };
    unsafe { std::env::set_var("DENE_CHECKPOINT_BUDGET_MB", "7") };
    let p = retention_policy();
    assert_eq!(p.keep_run, 3);
    assert_eq!(p.budget_bytes, 7 * 1024 * 1024);
    unsafe { std::env::set_var("DENE_CHECKPOINT_KEEP_RUN", "garbage") };
    assert_eq!(retention_policy().keep_run, 20);
    unsafe { std::env::remove_var("DENE_CHECKPOINT_KEEP_RUN") };
    unsafe { std::env::remove_var("DENE_CHECKPOINT_BUDGET_MB") };
}

#[test]
fn resolved_file_ref_handles_packed_nonfile_and_empty_hash() {
    use crate::diff_engine::{EntryKind, FileRef};
    let root = Path::new("/store");
    let ws = Path::new("/ws");
    let packed = ResolvedEntry {
        entry: EntryKind::Symlink(PathBuf::from("target")),
        hash: String::new(),
        pack: 9,
        offset: 3,
    };
    assert_eq!(
        resolved_file_ref(root, ws, Path::new("x"), &packed),
        FileRef::Packed {
            path: crate::checkpoint::pack::pack_path(root, 9),
            offset: 3,
            len: 0,
        }
    );
    let empty_hash = ResolvedEntry {
        entry: EntryKind::Symlink(PathBuf::from("target")),
        hash: String::new(),
        pack: 0,
        offset: 0,
    };
    assert_eq!(
        resolved_file_ref(root, ws, Path::new("x"), &empty_hash),
        FileRef::Path(ws.join("x"))
    );
}

#[test]
fn compose_manifests_overlays_upserts_deletes_dirs_and_locators() {
    use crate::diff_engine::EntryKind;
    let mk = |path: &str, len: u64, pack: u64, offset: u64| {
        let mut e = entry_to_manifest(
            Path::new(path),
            &EntryKind::Symlink(PathBuf::from(path)),
            "",
        );
        e.len = len;
        e.pack = pack;
        e.offset = offset;
        e
    };
    let first = Manifest {
        upserts: vec![mk("a", 1, 7, 11), mk("b", 2, 0, 0)],
        deletes: vec!["c".to_string(), "d".to_string()],
        dir_upserts: vec![("dir1".to_string(), 0o755)],
        dir_deletes: vec!["dir2".to_string()],
    };
    let second = Manifest {
        upserts: vec![mk("b", 3, 8, 22), mk("c", 4, 9, 33)],
        deletes: vec!["a".to_string()],
        dir_upserts: vec![("dir2".to_string(), 0o700)],
        dir_deletes: vec!["dir1".to_string(), "dir3".to_string()],
    };
    let merged = compose_manifests(&first, &second);
    let ups: Vec<&str> = merged.upserts.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(ups, vec!["b", "c"]);
    assert_eq!(
        (
            merged.upserts[0].len,
            merged.upserts[0].pack,
            merged.upserts[0].offset
        ),
        (3, 8, 22)
    );
    assert_eq!(
        (
            merged.upserts[1].len,
            merged.upserts[1].pack,
            merged.upserts[1].offset
        ),
        (4, 9, 33)
    );
    assert_eq!(merged.deletes, vec!["a".to_string(), "d".to_string()]);
    assert_eq!(merged.dir_upserts, vec![("dir2".to_string(), 0o700)]);
    assert_eq!(
        merged.dir_deletes,
        vec!["dir1".to_string(), "dir3".to_string()]
    );
}

#[test]
fn drop_full_composes_successor_without_resolving_prefix_manifests() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-compose-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    for i in 0..50 {
        fs::write(ws.join(format!("f{i:02}.txt")), format!("base-{i}\n")).unwrap();
    }
    create_at(&root, &ws, "c1", "").unwrap();
    fs::write(ws.join("f00.txt"), "c2-edit\n").unwrap();
    fs::write(ws.join("added2.txt"), "a2\n").unwrap();
    create_at(&root, &ws, "c2", "").unwrap();
    fs::write(ws.join("f01.txt"), "c3-edit\n").unwrap();
    fs::remove_file(ws.join("added2.txt")).unwrap();
    fs::write(ws.join("f00.txt"), "c3-edit\n").unwrap();
    create_at(&root, &ws, "c3", "").unwrap();
    let key = workspace_key(&ws);
    let (c1_id, _) = find_meta(&root, &key, "c1").unwrap();
    let (c3_id, _) = find_meta(&root, &key, "c3").unwrap();
    // Dropping c2 must only need c2's and c3's manifests; a corrupt
    // prefix (c1) must not break the rebase.
    fs::write(manifest_path(&root, &c1_id), "garbage").unwrap();
    drop_at(&root, &ws, "c2").unwrap();
    let merged = load_manifest(&root, &c3_id).unwrap();
    let ups: Vec<&str> = merged.upserts.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(ups, vec!["f00.txt", "f01.txt"]);
    assert_eq!(merged.upserts[0].len, 8, "c2 edit then c3 edit composes");
    assert_eq!(merged.deletes, vec!["added2.txt".to_string()]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn full_chain_deltas_rebase_and_restore() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-chain-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(ws.join("sub")).unwrap();
    fs::create_dir_all(ws.join("emptydir")).unwrap();
    fs::write(ws.join("a.txt"), "a1").unwrap();
    fs::write(ws.join("keep.txt"), "stable").unwrap();
    fs::write(ws.join("sub/b.txt"), "b1").unwrap();
    create_at(&root, &ws, "c1", "").unwrap();
    // c2: a deleted, b touched (same content), newdir added,
    // emptydir removed.
    fs::remove_file(ws.join("a.txt")).unwrap();
    fs::write(ws.join("sub/b.txt"), "b1").unwrap();
    fs::create_dir_all(ws.join("newdir")).unwrap();
    fs::write(ws.join("newdir/f.txt"), "n").unwrap();
    fs::remove_dir(ws.join("emptydir")).unwrap();
    create_at(&root, &ws, "c2", "").unwrap();
    // c3: b modified.
    fs::write(ws.join("sub/b.txt"), "b2").unwrap();
    create_at(&root, &ws, "c3", "").unwrap();
    assert!(status_at(&root, &ws, "c3").unwrap().is_empty());
    // Dropping the middle link rebases c3 onto c1.
    drop_at(&root, &ws, "c2").unwrap();
    assert!(status_at(&root, &ws, "c3").unwrap().is_empty());
    assert_eq!(
        fs::read_to_string(ws.join("sub/b.txt")).unwrap(),
        "b2",
        "c3 content survives rebase"
    );
    // Restore c3 over junk.
    fs::write(ws.join("junk.txt"), "j").unwrap();
    fs::create_dir_all(ws.join("extra")).unwrap();
    fs::write(ws.join("sub/b.txt"), "dirty").unwrap();
    restore_core(&root, &ws, "c3", true).unwrap();
    assert!(!ws.join("a.txt").exists());
    assert!(!ws.join("junk.txt").exists());
    assert!(!ws.join("extra").exists());
    assert_eq!(fs::read_to_string(ws.join("sub/b.txt")).unwrap(), "b2");
    assert_eq!(fs::read_to_string(ws.join("newdir/f.txt")).unwrap(), "n");
    assert!(!ws.join("emptydir").exists());
    drop_at(&root, &ws, "c1").unwrap();
    drop_at(&root, &ws, "c3").unwrap();
    assert!(list_for(&root, &ws).is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn delta_fifo_lifecycle_and_drop() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let root = std::env::temp_dir().join(format!("dene-ckpt-fifo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("file.txt"), "x").unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(ws.join("pipe"))
        .status()
        .unwrap();
    assert!(status.success());
    let report = crate::diff_engine::DiffReport {
        incomplete: false,
        modified: vec![PathBuf::from("pipe"), PathBuf::from("file.txt")],
        ..Default::default()
    };
    create_run_delta_at(&root, &ws, &report, "run-fifo", "dene-9-11-0").unwrap();
    fs::remove_file(ws.join("pipe")).unwrap();
    let st = status_at(&root, &ws, "run-fifo").unwrap();
    assert_eq!(st.deleted, vec![PathBuf::from("pipe")], "{st:?}");
    restore_core(&root, &ws, "run-fifo", true).unwrap();
    let md = fs::symlink_metadata(ws.join("pipe")).unwrap();
    assert!(md.file_type().is_fifo(), "fifo recreated on restore");
    assert!(status_at(&root, &ws, "run-fifo").unwrap().is_empty());
    fs::set_permissions(ws.join("pipe"), fs::Permissions::from_mode(0o777)).unwrap();
    let st = status_at(&root, &ws, "run-fifo").unwrap();
    assert_eq!(st.modified, vec![PathBuf::from("pipe")], "{st:?}");
    drop_at(&root, &ws, "run-fifo").unwrap();
    assert!(list_for(&root, &ws).is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn full_symlink_status_and_restore_prints() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-fsym-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("real.txt"), "x").unwrap();
    std::os::unix::fs::symlink("real.txt", ws.join("link")).unwrap();
    create_at(&root, &ws, "base", "").unwrap();
    fs::remove_file(ws.join("link")).unwrap();
    std::os::unix::fs::symlink("other.txt", ws.join("link")).unwrap();
    let st = status_at(&root, &ws, "base").unwrap();
    assert_eq!(st.modified, vec![PathBuf::from("link")], "{st:?}");
    restore_at(&root, &ws, "base", true).unwrap();
    assert_eq!(
        fs::read_link(ws.join("link")).unwrap(),
        Path::new("real.txt")
    );
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn create_at_unreadable_file_errors() {
    use std::os::unix::fs::PermissionsExt;
    (unsafe { libc::geteuid() } != 0).then(|| {
        let root = std::env::temp_dir().join(format!("dene-ckpt-unread-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("ws");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("locked.txt"), "y").unwrap();
        fs::set_permissions(ws.join("locked.txt"), fs::Permissions::from_mode(0o000)).unwrap();
        let err = create_at(&root, &ws, "base", "").err().unwrap();
        fs::set_permissions(ws.join("locked.txt"), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            err.contains("cannot capture locked.txt: unreadable"),
            "{err}"
        );
        let _ = fs::remove_dir_all(&root);
    });
}

#[test]
fn manifest_write_blocked_and_entry_arms() {
    use crate::diff_engine::EntryKind;
    let root = std::env::temp_dir().join(format!("dene-ckpt-mwrite-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(manifest_path(&root, "dene-1-1-0")).unwrap();
    let err = write_manifest(&root, "dene-1-1-0", &Manifest::default())
        .err()
        .unwrap();
    assert!(err.contains("cannot write"), "{err}");
    // Pre-epoch mtime encodes as unset; fifo encodes kind "p".
    let pre = entry_to_manifest(
        Path::new("x"),
        &EntryKind::File {
            len: 3,
            mtime: Some(UNIX_EPOCH - std::time::Duration::from_secs(1)),
            mode: 0o644,
            ctime: None,
            ino: 7,
            dev: 9,
        },
        "h",
    );
    assert!(!pre.mtime_set);
    assert_eq!((pre.ino, pre.dev), (7, 9));
    let fifo = entry_to_manifest(Path::new("p"), &EntryKind::Fifo { mode: 0o644 }, "");
    assert_eq!(fifo.kind, "p");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn ensure_private_dir_permission_error() {
    use std::os::unix::fs::PermissionsExt;
    (unsafe { libc::geteuid() } != 0).then(|| {
        let root = std::env::temp_dir().join(format!("dene-ckpt-privdir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let locked = root.join("locked");
        fs::create_dir_all(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let err = ensure_private_dir(&locked.join("sub")).err().unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.contains("cannot create checkpoint store"), "{err}");
        let _ = fs::remove_dir_all(&root);
    });
}

#[cfg(unix)]
#[test]
fn orphan_sweep_symlink_and_file() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-orphan-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    let victim = root.join("victim");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("keep.txt"), "keep").unwrap();
    let past = SystemTime::now() - std::time::Duration::from_secs(7200);
    let backdate = |path: &Path| {
        let f = fs::File::open(path).unwrap();
        f.set_times(fs::FileTimes::new().set_modified(past))
            .unwrap();
    };
    std::os::unix::fs::symlink(&victim, root.join("dene-7-1-0")).unwrap();
    // DirEntry::metadata is lstat: backdate the link itself.
    {
        use std::os::unix::ffi::OsStrExt;
        let link = root.join("dene-7-1-0");
        let c = std::ffi::CString::new(link.as_os_str().as_bytes()).unwrap();
        let when = past.duration_since(SystemTime::UNIX_EPOCH).unwrap();
        let times = [
            libc::timespec {
                tv_sec: when.as_secs() as _,
                tv_nsec: 0,
            },
            libc::timespec {
                tv_sec: when.as_secs() as _,
                tv_nsec: 0,
            },
        ];
        let rc = unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                c.as_ptr(),
                times.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        assert_eq!(rc, 0, "utimensat link");
    }
    fs::write(root.join("dene-7-2-0"), "x").unwrap();
    backdate(&root.join("dene-7-2-0"));
    prune_labeled_at(&root, &workspace_key(&ws), "turn-", 0, "turn");
    assert!(
        !root.join("dene-7-1-0").exists(),
        "stale orphan link removed"
    );
    assert_eq!(
        fs::read_to_string(victim.join("keep.txt")).unwrap(),
        "keep",
        "victim untouched"
    );
    assert!(root.join("dene-7-2-0").exists(), "regular file left alone");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn restore_apply_cannot_delete_in_readonly_dir() {
    (unsafe { libc::geteuid() } != 0).then(|| {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("dene-ckpt-applyfail-a-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("ws");
        fs::create_dir_all(&ws).unwrap();
        create_at(&root, &ws, "base", "").unwrap();
        fs::create_dir_all(ws.join("ro")).unwrap();
        fs::write(ws.join("ro/f.txt"), "x").unwrap();
        fs::set_permissions(ws.join("ro"), fs::Permissions::from_mode(0o555)).unwrap();
        let err = restore_core(&root, &ws, "base", true).err().unwrap();
        fs::set_permissions(ws.join("ro"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.contains("cannot delete"), "{err}");
        let _ = fs::remove_dir_all(&root);
    });
}

#[test]
fn restore_apply_cannot_remove_nonempty_dir() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-applyfail-b-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    create_at(&root, &ws, "base", "").unwrap();
    fs::create_dir_all(ws.join("newdir/target")).unwrap();
    fs::write(ws.join("newdir/target/blob"), "x").unwrap();
    let err = restore_core(&root, &ws, "base", true).err().unwrap();
    assert!(err.contains("cannot remove directory"), "{err}");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn restore_apply_cannot_create_dir_readonly() {
    (unsafe { libc::geteuid() } != 0).then(|| {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("dene-ckpt-applyfail-c-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("ws");
        fs::create_dir_all(ws.join("ro/newdir")).unwrap();
        // Capture with ro already 555 (its checkpoint mode), so
        // restore does not chmod it writable before creating.
        fs::set_permissions(ws.join("ro"), fs::Permissions::from_mode(0o555)).unwrap();
        create_at(&root, &ws, "base", "").unwrap();
        fs::set_permissions(ws.join("ro"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir(ws.join("ro/newdir")).unwrap();
        fs::set_permissions(ws.join("ro"), fs::Permissions::from_mode(0o555)).unwrap();
        let err = restore_core(&root, &ws, "base", true).err().unwrap();
        fs::set_permissions(ws.join("ro"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.contains("cannot create directory"), "{err}");
        let _ = fs::remove_dir_all(&root);
    });
}

#[test]
fn restore_apply_deleted_dir_removed_wholesale() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-applyfail-e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(ws.join("tree/sub")).unwrap();
    fs::write(ws.join("tree/sub/f.txt"), "x").unwrap();
    let report = crate::diff_engine::DiffReport {
        incomplete: false,
        deleted: vec![PathBuf::from("tree")],
        ..Default::default()
    };
    let failures = apply_resolved(
        &ResolvedFiles::new(),
        &ResolvedDirs::new(),
        &root,
        &ws,
        &report,
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert!(!ws.join("tree").exists());
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn restore_apply_cannot_create_symlink_readonly() {
    (unsafe { libc::geteuid() } != 0).then(|| {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("dene-ckpt-applyfail-d-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("ws");
        fs::create_dir_all(ws.join("sub")).unwrap();
        fs::write(ws.join("sub/f.txt"), "x").unwrap();
        std::os::unix::fs::symlink("f.txt", ws.join("sub/link")).unwrap();
        create_at(&root, &ws, "base", "").unwrap();
        fs::remove_file(ws.join("sub/link")).unwrap();
        fs::set_permissions(ws.join("sub"), fs::Permissions::from_mode(0o555)).unwrap();
        let err = restore_core(&root, &ws, "base", true).err().unwrap();
        fs::set_permissions(ws.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.contains("cannot create symlink"), "{err}");
        let _ = fs::remove_dir_all(&root);
    });
}

#[cfg(unix)]
#[test]
fn delta_capture_unreadable_preimage_errors() {
    (unsafe { libc::geteuid() } != 0).then(|| {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("dene-ckpt-dlock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("ws");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("locked.txt"), "y").unwrap();
        fs::set_permissions(ws.join("locked.txt"), fs::Permissions::from_mode(0o000)).unwrap();
        let report = crate::diff_engine::DiffReport {
            incomplete: false,
            modified: vec![PathBuf::from("locked.txt")],
            ..Default::default()
        };
        assert!(create_run_delta_at(&root, &ws, &report, "run-6", "dene-9-6-0").is_err());
        fs::set_permissions(ws.join("locked.txt"), fs::Permissions::from_mode(0o644)).unwrap();
        let _ = fs::remove_dir_all(&root);
    });
}

#[cfg(unix)]
#[test]
fn forged_mtime_replacement_is_captured() {
    // Same length/mode/mtime but different content (cp -p style
    // replacement): the ctime/ino fingerprint must defeat the
    // mtime shortcut and capture the new content.
    let root = std::env::temp_dir().join(format!("dene-ckpt-forged-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("f.txt"), "AAAA").unwrap();
    create_at(&root, &ws, "base", "").unwrap();
    let mtime = fs::metadata(ws.join("f.txt")).unwrap().modified().unwrap();
    let replaced = ws.join("f.txt.new");
    fs::write(&replaced, "BBBB").unwrap();
    let f = fs::OpenOptions::new().write(true).open(&replaced).unwrap();
    f.set_times(fs::FileTimes::new().set_modified(mtime))
        .unwrap();
    drop(f);
    fs::rename(&replaced, ws.join("f.txt")).unwrap();
    // Status sees the content change despite the forged mtime.
    let st = status_at(&root, &ws, "base").unwrap();
    assert_eq!(st.modified, vec![PathBuf::from("f.txt")], "{st:?}");
    create_at(&root, &ws, "second", "").unwrap();
    fs::write(ws.join("f.txt"), "CCCC").unwrap();
    restore_core(&root, &ws, "second", true).unwrap();
    assert_eq!(fs::read_to_string(ws.join("f.txt")).unwrap(), "BBBB");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn full_capture_with_fifo_roundtrip() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-ffifo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("f.txt"), "x").unwrap();
    let status = std::process::Command::new("mkfifo")
        .arg(ws.join("pipe"))
        .status()
        .unwrap();
    assert!(status.success());
    create_at(&root, &ws, "base", "").unwrap();
    assert!(status_at(&root, &ws, "base").unwrap().is_empty());
    fs::remove_file(ws.join("pipe")).unwrap();
    let st = status_at(&root, &ws, "base").unwrap();
    assert_eq!(st.deleted, vec![PathBuf::from("pipe")], "{st:?}");
    restore_core(&root, &ws, "base", true).unwrap();
    use std::os::unix::fs::FileTypeExt;
    assert!(
        fs::symlink_metadata(ws.join("pipe"))
            .unwrap()
            .file_type()
            .is_fifo()
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn empty_turn_checkpoint_is_skipped() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-emptyturn-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("f.txt"), "v1").unwrap();
    create_at(&root, &ws, "turn-s-1", "turn").unwrap();
    // No changes since: the turn checkpoint stores nothing.
    let err = create_at(&root, &ws, "turn-s-2", "turn").err().unwrap();
    assert!(err.contains("unchanged"), "{err}");
    assert_eq!(list_for(&root, &ws).len(), 1);
    // A real change captures normally again, and manual
    // checkpoints are never skipped.
    fs::write(ws.join("f.txt"), "v2").unwrap();
    create_at(&root, &ws, "turn-s-3", "turn").unwrap();
    create_at(&root, &ws, "manual", "").unwrap();
    assert_eq!(list_for(&root, &ws).len(), 3);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn explicit_drop_collects_unreferenced_blobs() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-dropgc-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "one").unwrap();
    create_at(&root, &ws, "c1", "").unwrap();
    fs::write(ws.join("a.txt"), "two").unwrap();
    create_at(&root, &ws, "c2", "").unwrap();
    assert_eq!(blob_files(&root).len(), 2, "one blob per unique content");
    drop_at(&root, &ws, "c2").unwrap();
    let left = blob_files(&root);
    assert_eq!(left.len(), 1, "dropped content's blob collected");
    assert_eq!(
        fs::read_to_string(&left[0]).unwrap(),
        "one",
        "c1's blob survives"
    );
    assert!(status_at(&root, &ws, "c1").is_ok(), "c1 still resolves");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn materialize_blob_collision_and_errors() {
    let root = std::env::temp_dir().join(format!("dene-blob-edge-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let src = root.join("src.txt");
    fs::create_dir_all(&root).unwrap();
    fs::write(&src, "content").unwrap();
    let hash = crate::sha256::hash_file_hex(&src).unwrap();
    // A directory squatting on the content address is a collision
    // with a non-file: never treated as a valid blob.
    let dst = blob_path(&root, &hash);
    fs::create_dir_all(&dst).unwrap();
    assert_eq!(materialize_blob(&root, &src, &mut HashSet::new()), None);
    // A missing source cannot be hashed.
    assert_eq!(
        materialize_blob(&root, &root.join("missing"), &mut HashSet::new()),
        None
    );
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn materialize_blob_clone_failure_is_none() {
    (unsafe { libc::geteuid() } != 0).then(|| {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("dene-blob-ro-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src.txt");
        fs::create_dir_all(&root).unwrap();
        fs::write(&src, "content").unwrap();
        let hash = crate::sha256::hash_file_hex(&src).unwrap();
        let shard = blob_path(&root, &hash).parent().unwrap().to_path_buf();
        fs::create_dir_all(&shard).unwrap();
        fs::set_permissions(&shard, fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(
            materialize_blob(&root, &src, &mut HashSet::new()),
            None,
            "clone EACCES -> None"
        );
        fs::set_permissions(&shard, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(&root);
    });
}

#[cfg(unix)]
#[test]
fn capture_entries_parallel_handles_specials_and_errors() {
    use crate::diff_engine::EntryKind;
    let root = std::env::temp_dir().join(format!("dene-capedge-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "a").unwrap();
    fs::write(ws.join("b.txt"), "b").unwrap();
    // A single special entry takes the serial branch.
    let single = capture_entries_parallel(
        &root,
        &ws,
        vec![(
            PathBuf::from("link"),
            EntryKind::Symlink(PathBuf::from("a.txt")),
            None,
        )],
    )
    .unwrap();
    assert_eq!(single[0].kind, "l");
    // Parallel branch surfaces an unreadable file as an error.
    (unsafe { libc::geteuid() } != 0).then(|| {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(ws.join("b.txt"), fs::Permissions::from_mode(0o000)).unwrap();
        let err = capture_entries_parallel(
            &root,
            &ws,
            vec![
                (
                    PathBuf::from("a.txt"),
                    EntryKind::File {
                        len: 1,
                        mtime: None,
                        mode: 0o644,
                        ctime: None,
                        ino: 0,
                        dev: 0,
                    },
                    None,
                ),
                (
                    PathBuf::from("b.txt"),
                    EntryKind::File {
                        len: 1,
                        mtime: None,
                        mode: 0o644,
                        ctime: None,
                        ino: 0,
                        dev: 0,
                    },
                    None,
                ),
            ],
        )
        .err()
        .unwrap();
        fs::set_permissions(ws.join("b.txt"), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(err.contains("unreadable"), "{err}");
    });
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn prune_and_gc_throttles_after_collecting() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-throttle-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "one").unwrap();
    create_at(&root, &ws, "turn-s-1", "turn").unwrap();
    fs::write(ws.join("a.txt"), "two").unwrap();
    create_at(&root, &ws, "turn-s-2", "turn").unwrap();
    let key = workspace_key(&ws);

    // Keep only the newest: the older manifest dies, its blob
    // is collected, and the throttle marker is written.
    prune_and_gc(&root, &key, "turn-s-", 1, "turn");
    assert_eq!(list_for(&root, &ws).len(), 1);
    let marker = root.join(".gc-ts");
    assert!(marker.exists(), "gc ran and marked the store");
    assert!(
        fs::read_to_string(&marker)
            .unwrap()
            .trim()
            .parse::<u64>()
            .is_ok()
    );

    // A fresh marker suppresses GC: leave an orphan behind and
    // prove it survives a second prune within the interval.
    let orphan = blob_path(&root, &"aa".repeat(32)[..]);
    fs::create_dir_all(orphan.parent().unwrap()).unwrap();
    fs::write(&orphan, "orphan").unwrap();
    prune_and_gc(&root, &key, "turn-s-", 1, "turn");
    assert!(orphan.exists(), "throttled GC skipped");

    // An unparsable marker is treated as stale and GC runs.
    fs::write(&marker, "not-a-number").unwrap();
    gc_throttled(&root, std::time::Duration::from_secs(600));
    assert!(!orphan.exists(), "stale marker triggers collection");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn gc_throttled_at_respects_interval_and_ignores_marker_errors() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-throttle2-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join(".gc-ts"), "1000").unwrap();
    gc_throttled_at(&root, std::time::Duration::from_secs(600), 1500);
    assert_eq!(fs::read_to_string(root.join(".gc-ts")).unwrap(), "1000");
    gc_throttled_at(&root, std::time::Duration::from_secs(600), 1700);
    assert_eq!(fs::read_to_string(root.join(".gc-ts")).unwrap(), "1700");
    // No prune to do: no GC, no marker rewrite.
    prune_and_gc(&root, "no-such-workspace", "turn-", 0, "turn");
    assert_eq!(fs::read_to_string(root.join(".gc-ts")).unwrap(), "1700");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn capture_many_same_shard_files_creates_one_blob() {
    // Identical contents hash to the same shard: the shard cache
    // and content-address EEXIST path both collapse the work.
    let root = std::env::temp_dir().join(format!("dene-shard-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let mut pending = Vec::new();
    for i in 0..300 {
        let rel = PathBuf::from(format!("f{i}.txt"));
        fs::write(ws.join(&rel), "same content").unwrap();
        pending.push((
            rel,
            crate::diff_engine::EntryKind::File {
                len: 12,
                mtime: None,
                mode: 0o644,
                ctime: None,
                ino: 0,
                dev: 0,
            },
            None,
        ));
    }
    let entries = capture_entries_parallel(&root, &ws, pending).unwrap();
    assert_eq!(entries.len(), 300);
    assert_eq!(blob_files(&root).len(), 1, "one content-addressed blob");
    assert_eq!(entries[0].hash, entries[299].hash);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ensure_shard_retries_after_failure() {
    let root = std::env::temp_dir().join(format!("dene-shard2-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let mut cache = HashSet::new();
    let shard = root.join("ab");
    ensure_shard(&shard, &mut cache).unwrap();
    assert!(shard.is_dir());
    // Cached: no second create even if the path now blocks.
    fs::remove_dir(&shard).unwrap();
    fs::write(&shard, "file").unwrap();
    ensure_shard(&shard, &mut cache).unwrap();
    // A failed creation is evicted from the cache for a retry.
    let mut fresh = HashSet::new();
    assert!(ensure_shard(&shard, &mut fresh).is_err());
    assert!(fresh.is_empty(), "failed shard not cached");
    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn restore_and_status_flag_unreadable_workspace() {
    use std::os::unix::fs::PermissionsExt;
    (unsafe { libc::geteuid() } != 0).then(|| {
        let root = std::env::temp_dir().join(format!("dene-ckpt-locked-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("ws");
        fs::create_dir_all(ws.join("sub")).unwrap();
        fs::write(ws.join("sub/keep.txt"), "important\n").unwrap();
        create_at(&root, &ws, "base", "").unwrap();
        fs::set_permissions(ws.join("sub"), fs::Permissions::from_mode(0o000)).unwrap();
        let st = status_at(&root, &ws, "base").unwrap();
        assert!(st.incomplete, "status must flag unreadable entries: {st:?}");
        let err = restore_at(&root, &ws, "base", true).err().unwrap();
        fs::set_permissions(ws.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(err.contains("unreadable"), "{err}");
        assert_eq!(
            fs::read_to_string(ws.join("sub/keep.txt")).unwrap(),
            "important\n"
        );
        let _ = fs::remove_dir_all(&root);
    });
}

#[test]
fn load_manifest_missing_and_corrupt_are_errors() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-loaderr-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let missing = load_manifest(&root, "dene-9-9-9").err().unwrap();
    assert!(missing.contains("cannot read"), "{missing}");
    fs::write(manifest_path(&root, "dene-9-9-9"), "garbage").unwrap();
    let corrupt = load_manifest(&root, "dene-9-9-9").err().unwrap();
    assert!(corrupt.contains("corrupt"), "{corrupt}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn gc_with_corrupt_manifest_deletes_nothing() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-gcguard-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("f.txt"), "data\n").unwrap();
    create_at(&root, &ws, "base", "").unwrap();
    let before = blob_files(&root);
    assert_eq!(before.len(), 1);
    // Corrupt the only manifest: GC must not treat its blobs as
    // unreachable and delete them.
    for path in fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
    {
        if path.to_string_lossy().ends_with(".manifest.json") {
            fs::write(&path, "garbage").unwrap();
        }
    }
    gc_blobs(&root);
    assert_eq!(
        blob_files(&root).len(),
        1,
        "blobs survive corrupt-manifest GC"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn restore_with_corrupt_manifest_errors_and_preserves_workspace() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-corrupt-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("f.txt"), "original\n").unwrap();
    create_at(&root, &ws, "base", "").unwrap();
    for path in fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
    {
        if path.to_string_lossy().ends_with(".manifest.json") {
            fs::write(&path, "garbage").unwrap();
        }
    }
    fs::write(ws.join("f.txt"), "changed\n").unwrap();
    let err = restore_at(&root, &ws, "base", true).err().unwrap();
    assert!(err.contains("corrupt"), "{err}");
    assert_eq!(fs::read_to_string(ws.join("f.txt")).unwrap(), "changed\n");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolved_for_unknown_id_is_error() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-unk-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("f.txt"), "x\n").unwrap();
    create_at(&root, &ws, "base", "").unwrap();
    let err = resolved_for(&root, &workspace_key(&ws), "dene-9-9-9")
        .err()
        .unwrap();
    assert!(err.contains("unknown checkpoint"), "{err}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn manifest_writes_leave_no_tmp_files() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-tmp-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("f.txt"), "x\n").unwrap();
    create_at(&root, &ws, "base", "").unwrap();
    let leftovers: Vec<String> = fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "tmp leftovers: {leftovers:?}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn write_manifest_under_a_file_errors() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-blocked-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.parent().unwrap()).unwrap();
    fs::write(&root, "not a dir").unwrap();
    let err = write_manifest(&root, "dene-1-1-0", &Manifest::default())
        .err()
        .unwrap();
    assert!(err.contains("cannot write"), "{err}");
    let _ = fs::remove_file(&root);
}

#[test]
fn same_size_edits_recapture_and_touched_reuse_blob() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-probe-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    for i in 0..300 {
        fs::write(ws.join(format!("f{i:03}.txt")), format!("content-{i:03}\n")).unwrap();
    }
    create_at(&root, &ws, "base", "").unwrap();
    assert_eq!(blob_files(&root).len(), 300);
    // Two same-size edits (fingerprint changes, content differs) and
    // one touch (mtime only). The edits must recapture; the touch
    // must reuse its blob via the stored hash.
    fs::write(ws.join("f000.txt"), "Content-000\n").unwrap();
    fs::write(ws.join("f001.txt"), "Content-001\n").unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(30);
    let f = fs::OpenOptions::new()
        .write(true)
        .open(ws.join("f002.txt"))
        .unwrap();
    f.set_times(fs::FileTimes::new().set_modified(later))
        .unwrap();
    drop(f);
    create_at(&root, &ws, "second", "").unwrap();
    assert_eq!(
        blob_files(&root).len(),
        302,
        "only the two edits store new blobs"
    );
    restore_at(&root, &ws, "second", true).unwrap();
    assert_eq!(
        fs::read_to_string(ws.join("f000.txt")).unwrap(),
        "Content-000\n"
    );
    assert_eq!(
        fs::read_to_string(ws.join("f001.txt")).unwrap(),
        "Content-001\n"
    );
    assert_eq!(
        fs::read_to_string(ws.join("f002.txt")).unwrap(),
        "content-002\n"
    );
    restore_at(&root, &ws, "base", true).unwrap();
    assert_eq!(
        fs::read_to_string(ws.join("f000.txt")).unwrap(),
        "content-000\n"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn same_content_fingerprint_and_hash_paths() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-samec-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let file = ws.join("f.txt");
    fs::write(&file, "payload-data\n").unwrap();
    let md = fs::metadata(&file).unwrap();
    let retained = ResolvedEntry {
        entry: crate::diff_engine::file_entry_of(&md),
        hash: crate::sha256::hash_file_hex(&file).unwrap(),
        pack: 0,
        offset: 0,
    };
    // Identical fingerprint: no hashing needed.
    assert!(same_content(&retained, &file));
    // Touched mtime, same bytes: hash compare against stored hash.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(30);
    let f = fs::OpenOptions::new().write(true).open(&file).unwrap();
    f.set_times(fs::FileTimes::new().set_modified(later))
        .unwrap();
    drop(f);
    assert!(same_content(&retained, &file), "touched file keeps content");
    // Same-size edit: modified. (Explicit distinct mtime: on
    // platforms whose stat fingerprint is len-only, two writes in
    // the same timestamp tick would otherwise compare equal.)
    fs::write(&file, "payload-DATA\n").unwrap();
    let later60 = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    let f = fs::OpenOptions::new().write(true).open(&file).unwrap();
    f.set_times(fs::FileTimes::new().set_modified(later60))
        .unwrap();
    drop(f);
    assert!(!same_content(&retained, &file));
    // Mode-only change with identical bytes still counts as changed.
    fs::write(&file, "payload-data\n").unwrap();
    let f = fs::OpenOptions::new().write(true).open(&file).unwrap();
    f.set_times(fs::FileTimes::new().set_modified(later))
        .unwrap();
    drop(f);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            !same_content(&retained, &file),
            "mode change alone is a change"
        );
    }
    // Dangling symlink at the path: metadata fails, not same.
    fs::remove_file(&file).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("nowhere", &file).unwrap();
    assert!(!same_content(&retained, &file));
    #[cfg(unix)]
    {
        use crate::diff_engine::EntryKind;
        // Non-file retained entry against a readable file: the
        // fingerprint differs and the File destructure falls through.
        fs::remove_file(&file).unwrap();
        fs::write(&file, "payload-data\n").unwrap();
        let link_retained = ResolvedEntry {
            entry: EntryKind::Symlink(PathBuf::from("payload-data\n")),
            hash: String::new(),
            pack: 0,
            offset: 0,
        };
        assert!(!same_content(&link_retained, &file));
        // Empty stored hash with a touched file: not same.
        let no_hash = ResolvedEntry {
            entry: retained.entry.clone(),
            hash: String::new(),
            pack: 0,
            offset: 0,
        };
        fs::remove_file(&file).unwrap();
        fs::write(&file, "payload-data\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
            let f = fs::OpenOptions::new().write(true).open(&file).unwrap();
            f.set_times(fs::FileTimes::new().set_modified(later))
                .unwrap();
            drop(f);
        }
        assert!(!same_content(&no_hash, &file));
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn empty_hash_file_entry_uses_workspace_fallback() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-nohash-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("f.txt"), "payload\n").unwrap();
    create_at(&root, &ws, "base", "").unwrap();
    // Tamper: file entry loses its hash (hand-edited/legacy manifest).
    let (id, _) = find_meta(&root, &workspace_key(&ws), "base").unwrap();
    let mut manifest = load_manifest(&root, &id).unwrap();
    manifest.upserts[0].hash = String::new();
    write_manifest(&root, &id, &manifest).unwrap();
    // Fingerprint moves (mtime), len+mode hold: status byte-compares
    // via the workspace fallback path and sees the file unchanged.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(30);
    let f = fs::OpenOptions::new()
        .write(true)
        .open(ws.join("f.txt"))
        .unwrap();
    f.set_times(fs::FileTimes::new().set_modified(later))
        .unwrap();
    drop(f);
    let st = status_at(&root, &ws, "base").unwrap();
    assert!(st.modified.is_empty(), "{st:?}");
    restore_at(&root, &ws, "base", true).unwrap();
    assert_eq!(fs::read_to_string(ws.join("f.txt")).unwrap(), "payload\n");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn restore_many_changed_files() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-restore300-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    for i in 0..300 {
        fs::write(ws.join(format!("f{i:03}.txt")), format!("orig-{i:03}\n")).unwrap();
    }
    create_at(&root, &ws, "base", "").unwrap();
    for i in 0..300 {
        fs::write(ws.join(format!("f{i:03}.txt")), format!("edit-{i:03}\n")).unwrap();
    }
    restore_at(&root, &ws, "base", true).unwrap();
    for i in [0usize, 3, 299] {
        assert_eq!(
            fs::read_to_string(ws.join(format!("f{i:03}.txt"))).unwrap(),
            format!("orig-{i:03}\n")
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn surviving_label_detects_immediate_eviction() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-retain0-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("f.txt"), "original\n").unwrap();
    let report = crate::diff_engine::DiffReport {
        modified: vec![PathBuf::from("f.txt")],
        ..Default::default()
    };
    let meta = create_run_delta_at(&root, &ws, &report, "run-x", "dene-9-9-0").unwrap();
    assert_eq!(surviving_label(&root, &meta).as_deref(), Some("run-x"));
    // Zero budget evicts every automatic checkpoint, including the
    // one just created.
    evict_to_budget(&root, 0);
    assert_eq!(surviving_label(&root, &meta), None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn blob_bytes_sums_many_blobs() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-blobbytes-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let mut total = 0u64;
    for i in 0..300u64 {
        let hash = format!("{i:064x}");
        let path = blob_path(&root, &hash);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![b'x'; (i % 7) as usize]).unwrap();
        total += i % 7;
    }
    assert_eq!(blob_bytes(&root), total);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ensure_private_dir_tightens_existing_dir() {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("dene-ckpt-privfix-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    ensure_private_dir(&root).unwrap();
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn mtime_trusted_caches_and_leaves_no_litter() {
    let root = std::env::temp_dir().join(format!("dene-trust-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let first = crate::diff_engine::mtime_trusted(&root);
    let second = crate::diff_engine::mtime_trusted(&root);
    assert_eq!(first, second);
    let litter: Vec<String> = fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".dene-probe-"))
        .collect();
    assert!(litter.is_empty(), "probe litter: {litter:?}");
    // A file as root cannot host probes: untrusted, and no panic.
    let file = root.join("afile");
    fs::write(&file, "x").unwrap();
    assert!(!crate::diff_engine::mtime_trusted(&file));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn restore_rejects_truncated_blob() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-trunc-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "aaaaaaaaaa\n").unwrap();
    fs::write(ws.join("b.txt"), "bbbbbbbbbb\n").unwrap();
    create_at(&root, &ws, "base", "").unwrap();
    // Truncate a.txt's blob: its length no longer matches the
    // manifest, so restore must refuse that entry (not silently
    // restore short content) while still restoring b.txt.
    let (id, _) = find_meta(&root, &workspace_key(&ws), "base").unwrap();
    let manifest = load_manifest(&root, &id).unwrap();
    let a_hash = manifest
        .upserts
        .iter()
        .find(|e| e.path == "a.txt")
        .unwrap()
        .hash
        .clone();
    let blob = blob_path(&root, &a_hash);
    fs::write(&blob, "short").unwrap();
    fs::write(ws.join("a.txt"), "edited-a\n").unwrap();
    fs::write(ws.join("b.txt"), "edited-b\n").unwrap();
    let err = restore_at(&root, &ws, "base", true).err().unwrap();
    assert!(err.contains("restore incomplete"), "{err}");
    assert_eq!(fs::read_to_string(ws.join("a.txt")).unwrap(), "edited-a\n");
    assert_eq!(
        fs::read_to_string(ws.join("b.txt")).unwrap(),
        "bbbbbbbbbb\n"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn materialize_blob_failure_modes_clean_tmp() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-matfail-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    let src = ws.join("f.txt");
    fs::write(&src, "data").unwrap();
    let mut shards = HashSet::new();
    // Missing source: clone fails, None, no tmp left behind.
    assert_eq!(
        materialize_blob_with_hash(&root, &ws.join("missing"), "ab", &mut shards),
        None
    );
    // Blob path squatted by a directory: rename fails, None, no tmp.
    let hash = crate::sha256::hash_file_hex(&src).unwrap();
    let dst = blob_path(&root, &hash);
    fs::create_dir_all(&dst).unwrap();
    assert_eq!(
        materialize_blob_with_hash(&root, &src, &hash, &mut shards),
        None
    );
    let tmp_leftovers: Vec<String> = fs::read_dir(dst.parent().unwrap())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".tmp-"))
        .collect();
    assert!(tmp_leftovers.is_empty(), "{tmp_leftovers:?}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn run_delta_capture_many_files_restores_preimages() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-delta300-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    for i in 0..300 {
        fs::write(ws.join(format!("f{i:03}.txt")), format!("orig-{i:03}\n")).unwrap();
    }
    let report = crate::diff_engine::DiffReport {
        modified: (0..300)
            .map(|i| PathBuf::from(format!("f{i:03}.txt")))
            .collect(),
        ..Default::default()
    };
    create_run_delta_at(&root, &ws, &report, "run-many", "dene-9-300-0").unwrap();
    for i in 0..300 {
        fs::write(ws.join(format!("f{i:03}.txt")), format!("edit-{i:03}\n")).unwrap();
    }
    restore_core(&root, &ws, "run-many", true).unwrap();
    for i in [0usize, 42, 299] {
        assert_eq!(
            fs::read_to_string(ws.join(format!("f{i:03}.txt"))).unwrap(),
            format!("orig-{i:03}\n")
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn packed_small_files_roundtrip_compress_gc_and_restore() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-pack-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(ws.join("sub")).unwrap();
    let mut raw_total = 0usize;
    for i in 0..600 {
        let body = format!("pack-content-{i:03}-{}", "abcdef".repeat(20));
        raw_total += body.len();
        fs::write(ws.join(format!("f{i:03}.txt")), &body).unwrap();
    }
    fs::write(ws.join("sub/exec.sh"), "#!/bin/sh\necho hi\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(ws.join("sub/exec.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    create_at(&root, &ws, "base", "").unwrap();
    assert!(
        blob_files(&root).is_empty(),
        "small batch should pack, not create 600 loose blobs"
    );
    let packs = pack_files(&root);
    assert!(!packs.is_empty() && packs.len() < 16, "{packs:?}");
    let manifest = load_manifest(
        &root,
        &find_meta(&root, &workspace_key(&ws), "base").unwrap().0,
    )
    .unwrap();
    assert!(manifest.upserts.iter().all(|e| e.pack != 0));
    assert!(
        blob_bytes(&root) < raw_total as u64,
        "compressed packs {} should beat raw {}",
        blob_bytes(&root),
        raw_total
    );
    fs::write(ws.join("f000.txt"), "changed\n").unwrap();
    fs::remove_file(ws.join("f001.txt")).unwrap();
    fs::write(ws.join("added.txt"), "new\n").unwrap();
    let st = status_at(&root, &ws, "base").unwrap();
    assert_eq!(st.modified, vec![PathBuf::from("f000.txt")]);
    assert_eq!(st.deleted, vec![PathBuf::from("f001.txt")]);
    assert_eq!(st.added, vec![PathBuf::from("added.txt")]);
    restore_at(&root, &ws, "base", true).unwrap();
    assert!(
        fs::read_to_string(ws.join("f000.txt"))
            .unwrap()
            .starts_with("pack-content-000-")
    );
    assert!(ws.join("f001.txt").exists());
    assert!(!ws.join("added.txt").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(ws.join("sub/exec.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
    }
    drop_at(&root, &ws, "base").unwrap();
    assert!(pack_files(&root).is_empty(), "unreferenced packs collected");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn packed_incompressible_corrupt_pack_reports_restore_failure() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-packerr-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    for i in 0..600 {
        let mut x = 0x9e37_79b9u32 ^ (i as u32).wrapping_mul(2654435761);
        let data: Vec<u8> = (0..300)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x & 0xff) as u8
            })
            .collect();
        fs::write(ws.join(format!("f{i:03}.bin")), data).unwrap();
    }
    create_at(&root, &ws, "base", "").unwrap();
    let (id, _) = find_meta(&root, &workspace_key(&ws), "base").unwrap();
    let manifest = load_manifest(&root, &id).unwrap();
    let entry = manifest
        .upserts
        .iter()
        .find(|e| e.path == "f000.bin")
        .unwrap();
    assert_ne!(entry.pack, 0);
    let pack = crate::checkpoint::pack::pack_path(&root, entry.pack);
    assert!(pack.exists());
    let original = fs::read(&pack).unwrap();
    fs::write(&pack, &original[..entry.offset as usize + 2]).unwrap();
    fs::write(ws.join("f000.bin"), b"tampered").unwrap();
    let err = restore_at(&root, &ws, "base", true).err().unwrap();
    assert!(err.contains("restore incomplete"), "{err}");
    assert_eq!(fs::read(ws.join("f000.bin")).unwrap(), b"tampered");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn packed_same_size_edits_touch_keep_locator_and_dedupe_content() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-packcmp-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    for i in 0..600 {
        fs::write(ws.join(format!("f{i:03}.txt")), "same payload 123\n").unwrap();
    }
    create_at(&root, &ws, "base", "").unwrap();
    let (base_id, _) = find_meta(&root, &workspace_key(&ws), "base").unwrap();
    let base_manifest = load_manifest(&root, &base_id).unwrap();
    assert!(base_manifest.upserts.iter().all(|e| e.pack != 0));
    let loc = (
        base_manifest.upserts[1].pack,
        base_manifest.upserts[1].offset,
    );
    let packs = pack_files(&root);
    assert_eq!(packs.len(), 1);
    assert!(
        fs::metadata(&packs[0]).unwrap().len() < 600,
        "identical contents stored once in the pack"
    );
    // Touched same content: fingerprint moves, byte compare against
    // packed record proves unchanged; locator is preserved on recapture.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(30);
    let f = fs::OpenOptions::new()
        .write(true)
        .open(ws.join("f001.txt"))
        .unwrap();
    f.set_times(fs::FileTimes::new().set_modified(later))
        .unwrap();
    drop(f);
    let st = status_at(&root, &ws, "base").unwrap();
    assert!(st.is_empty(), "{st:?}");
    create_at(&root, &ws, "second", "").unwrap();
    let (second_id, _) = find_meta(&root, &workspace_key(&ws), "second").unwrap();
    let second = load_manifest(&root, &second_id).unwrap();
    let touched = second
        .upserts
        .iter()
        .find(|e| e.path == "f001.txt")
        .unwrap();
    assert_eq!(
        (touched.pack, touched.offset),
        loc,
        "touched entry keeps pack locator"
    );
    // Same-size edit f002 differs: packed byte compare detects it.
    fs::write(ws.join("f002.txt"), "Same payload 123\n").unwrap();
    let st = status_at(&root, &ws, "base").unwrap();
    assert_eq!(st.modified, vec![PathBuf::from("f002.txt")]);
    restore_at(&root, &ws, "base", true).unwrap();
    assert_eq!(
        fs::read_to_string(ws.join("f002.txt")).unwrap(),
        "same payload 123\n"
    );
    // Dropping the second checkpoint runs GC while base's packed
    // manifest keeps its pack reachable; a stray pack is collected.
    let base_pack = packs[0].clone();
    let stray = crate::checkpoint::pack::pack_path(&root, 0xdead_beef);
    fs::write(&stray, "stray").unwrap();
    drop_at(&root, &ws, "second").unwrap();
    assert!(!stray.exists(), "unreachable pack collected");
    assert!(base_pack.exists(), "referenced pack kept");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn packed_update_uses_precomputed_hashes_and_missing_source_errors() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-packupd-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    for i in 0..600 {
        fs::write(ws.join(format!("f{i:03}.txt")), format!("value-{i:03}\n")).unwrap();
    }
    create_at(&root, &ws, "base", "").unwrap();
    let (base_id, _) = find_meta(&root, &workspace_key(&ws), "base").unwrap();
    let base_manifest = load_manifest(&root, &base_id).unwrap();
    let base_upsert = &base_manifest.upserts[0];
    // Same-length edits for all files except f000 (touched only):
    // probe_touched computes hashes and passes them precomputed.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(30);
    let f = fs::OpenOptions::new()
        .write(true)
        .open(ws.join("f000.txt"))
        .unwrap();
    f.set_times(fs::FileTimes::new().set_modified(later))
        .unwrap();
    drop(f);
    for i in 1..600 {
        fs::write(ws.join(format!("f{i:03}.txt")), format!("Value-{i:03}\n")).unwrap();
    }
    create_at(&root, &ws, "second", "").unwrap();
    let (second_id, _) = find_meta(&root, &workspace_key(&ws), "second").unwrap();
    let second = load_manifest(&root, &second_id).unwrap();
    assert_eq!(second.upserts.len(), 600);
    assert!(second.upserts.iter().all(|e| e.pack != 0));
    let touched = second
        .upserts
        .iter()
        .find(|e| e.path == "f000.txt")
        .unwrap();
    assert_eq!(
        (touched.pack, touched.offset, &touched.hash),
        (base_upsert.pack, base_upsert.offset, &base_upsert.hash)
    );
    restore_core(&root, &ws, "base", true).unwrap();
    assert_eq!(
        fs::read_to_string(ws.join("f001.txt")).unwrap(),
        "value-001\n"
    );
    // A vanished source in a pack-mode batch surfaces as a capture error.
    let mut pending = Vec::new();
    for i in 0..600 {
        let rel = PathBuf::from(format!("missing-{i:03}.txt"));
        pending.push((
            rel,
            crate::diff_engine::EntryKind::File {
                len: 10,
                mtime: None,
                mode: 0o644,
                ctime: None,
                ino: 0,
                dev: 0,
            },
            None,
        ));
    }
    let err = capture_entries_parallel(&root, &ws, pending).unwrap_err();
    assert!(err.contains("unreadable"), "{err}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn packed_gc_removes_stray_pack_and_tmp_files_are_ignored() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-packgc-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(crate::checkpoint::pack::packs_dir(&root)).unwrap();
    fs::write(
        crate::checkpoint::pack::packs_dir(&root).join(".tmp-keep"),
        "in-flight",
    )
    .unwrap();
    fs::write(
        crate::checkpoint::pack::packs_dir(&root).join("not-a-pack"),
        "stray",
    )
    .unwrap();
    assert_eq!(pack_files(&root).len(), 1, "tmp filtered, stray listed");
    assert!(
        crate::checkpoint::pack::packs_dir(&root)
            .join(".tmp-keep")
            .exists()
    );
    gc_blobs(&root);
    assert!(
        !crate::checkpoint::pack::packs_dir(&root)
            .join("not-a-pack")
            .exists()
    );
    assert!(
        crate::checkpoint::pack::packs_dir(&root)
            .join(".tmp-keep")
            .exists()
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn manifest_v3_binary_roundtrip_shrinks_shared_prefixes_and_keeps_v2_readable() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-mf3-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    for i in 0..200 {
        let rel = format!("packages/pkg{:03}/file{:03}.txt", i / 20, i);
        fs::create_dir_all(ws.join(&rel).parent().unwrap()).unwrap();
        fs::write(ws.join(rel), format!("content-{i:03}\n")).unwrap();
    }
    create_at(&root, &ws, "base", "").unwrap();
    let (id, _) = find_meta(&root, &workspace_key(&ws), "base").unwrap();
    let path = manifest_path(&root, &id);
    let bytes = fs::read(&path).unwrap();
    assert!(bytes.starts_with(b"DENE-MF3\n"), "v3 magic header");
    let loaded = load_manifest(&root, &id).unwrap();
    assert_eq!(loaded.upserts.len(), 200);
    let mut v2 = b"DENE-MF2\n".to_vec();
    v2.extend(postcard::to_stdvec(&loaded).unwrap());
    assert!(
        bytes.len() * 2 < v2.len(),
        "v3 {}B should be under half v2 {}B with shared prefixes",
        bytes.len(),
        v2.len()
    );
    // Legacy v2 binary and JSON manifests still load to the same state.
    atomic_write(&path, &v2).unwrap();
    let from_v2 = load_manifest(&root, &id).unwrap();
    assert_eq!(from_v2.upserts.len(), 200);
    assert_eq!(from_v2.upserts[0].path, loaded.upserts[0].path);
    assert_eq!(from_v2.upserts[0].hash, loaded.upserts[0].hash);
    atomic_write(&path, serde_json::to_string(&loaded).unwrap().as_bytes()).unwrap();
    let from_json = load_manifest(&root, &id).unwrap();
    assert_eq!(from_json.upserts.len(), 200);
    assert_eq!(from_json.upserts[199].hash, loaded.upserts[199].hash);
    // Truncated v3 payload is a corrupt-manifest error.
    write_manifest(&root, &id, &loaded).unwrap();
    let full = fs::read(&path).unwrap();
    fs::write(&path, &full[..full.len() - 8]).unwrap();
    let err = load_manifest(&root, &id).err().unwrap();
    assert!(err.contains("corrupt"), "{err}");
    // Restore through the rewritten v3 manifest still works end to end.
    write_manifest(&root, &id, &loaded).unwrap();
    fs::write(ws.join("packages/pkg000/file000.txt"), "changed\n").unwrap();
    restore_at(&root, &ws, "base", true).unwrap();
    assert_eq!(
        fs::read_to_string(ws.join("packages/pkg000/file000.txt")).unwrap(),
        "content-000\n"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn manifest_v2_binary_roundtrip_smaller_and_legacy_json_loads() {
    let root = std::env::temp_dir().join(format!("dene-ckpt-binmf-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    for i in 0..200 {
        fs::write(ws.join(format!("f{i:03}.txt")), format!("content-{i:03}\n")).unwrap();
    }
    create_at(&root, &ws, "base", "").unwrap();
    let (id, _) = find_meta(&root, &workspace_key(&ws), "base").unwrap();
    let path = manifest_path(&root, &id);
    let bytes = fs::read(&path).unwrap();
    assert!(bytes.starts_with(b"DENE-MF3\n"), "v3 magic header");
    let loaded = load_manifest(&root, &id).unwrap();
    assert_eq!(loaded.upserts.len(), 200);
    let json_len = serde_json::to_string(&loaded).unwrap().len();
    assert!(
        bytes.len() < json_len && bytes.len() < 24_000,
        "binary manifest {}B should beat JSON {}B and stay small",
        bytes.len(),
        json_len
    );
    // Legacy JSON form (no magic) still loads to the same manifest.
    atomic_write(&path, serde_json::to_string(&loaded).unwrap().as_bytes()).unwrap();
    let legacy = load_manifest(&root, &id).unwrap();
    assert_eq!(legacy.upserts.len(), 200);
    assert_eq!(legacy.upserts[0].hash, loaded.upserts[0].hash);
    assert_eq!(legacy.upserts[0].path, loaded.upserts[0].path);
    // Truncated binary payload is a corrupt-manifest error.
    write_manifest(&root, &id, &loaded).unwrap();
    let full = fs::read(&path).unwrap();
    fs::write(&path, &full[..full.len() - 8]).unwrap();
    let err = load_manifest(&root, &id).err().unwrap();
    assert!(err.contains("corrupt"), "{err}");
    // Restore through the v2 manifest still works end to end.
    write_manifest(&root, &id, &loaded).unwrap();
    fs::write(ws.join("f000.txt"), "changed\n").unwrap();
    restore_at(&root, &ws, "base", true).unwrap();
    assert_eq!(
        fs::read_to_string(ws.join("f000.txt")).unwrap(),
        "content-000\n"
    );
    let _ = fs::remove_dir_all(&root);
}
