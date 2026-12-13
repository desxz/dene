//! Workspace checkpoints: named, detached CoW snapshots of the
//! whole tree that outlive a single command. Agent file-edit tools
//! (`Edit`, `Write`, `apply_patch`, …) bypass `dene run`'s shell
//! wrapping, so checkpoints are the rollback primitive for those:
//! take one before the agent starts (`dene checkpoint create`, or
//! automatically via the SessionStart hook), restore it when the
//! result is wrong.
//!
//! Storage: `$TMPDIR/dene_workspaces/checkpoints/<id>/` (the tree,
//! a detached copy/clone snapshot — never an OverlayFS mount) plus
//! a `<id>.json` sidecar `{label, workspace, created}`. Checkpoints
//! are scoped to the workspace they were taken from. Deleted with
//! `dene checkpoint drop`; nothing cleans them up automatically.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::cli::CheckpointArgs;
use crate::runner::{current_workspace, report_error};

static COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Meta {
    pub(crate) label: String,
    pub(crate) workspace: String,
    pub(crate) created: u64,
    /// Who created this checkpoint: "" (manual/session CLI) or
    /// "turn" (hook per-turn). Pruning only ever touches "turn".
    #[serde(default)]
    origin: String,
}

pub(crate) fn ensure_store() -> Result<PathBuf, String> {
    let workspaces = std::env::temp_dir().join("dene_workspaces");
    crate::backend::ensure_private_sandbox_root(&workspaces)
        .map_err(|e| format!("cannot create checkpoint store: {e}"))?;
    let root = workspaces.join("checkpoints");
    let _ = fs::create_dir_all(&root);
    match fs::symlink_metadata(&root) {
        Ok(md) if md.is_dir() && !md.file_type().is_symlink() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&root, fs::Permissions::from_mode(0o700));
            }
            Ok(root)
        }
        _ => Err(format!(
            "checkpoint store {} is not a usable directory",
            root.display()
        )),
    }
}

fn workspace_key(workspace: &Path) -> String {
    fs::canonicalize(workspace)
        .unwrap_or_else(|_| workspace.to_path_buf())
        .display()
        .to_string()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Nanos segment of a checkpoint id (`dene-<pid>-<nanos>-<n>`);
/// 0 for malformed ids. Used to order checkpoints created
/// within the same `created` second.
fn id_nanos(id: &str) -> u128 {
    id.split('-')
        .nth(2)
        .and_then(|s| s.parse::<u128>().ok())
        .unwrap_or(0)
}

fn id_counter(id: &str) -> u64 {
    id.split('-')
        .nth(3)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

/// Ordering key for "newest": created second, then id nanos,
/// then the per-process counter (exact nanos ties).
fn sort_key(id: &str, meta: &Meta) -> (u64, u128, u64) {
    (meta.created, id_nanos(id), id_counter(id))
}

/// Checkpoint ids are exactly `dene-<digits>-<digits>-<digits>`.
/// Anything else in the store (planted files, traversal-shaped
/// stems like `..`) is never trusted as an id to read or delete.
fn valid_checkpoint_id(id: &str) -> bool {
    let mut parts = id.split('-');
    parts.next() == Some("dene")
        && parts
            .by_ref()
            .take(3)
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && parts.next().is_none()
}

fn new_id() -> String {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("dene-{}-{}-{n}", std::process::id(), nanos)
}

/// All readable sidecars in the store as `(id, meta)` pairs;
/// corrupt or partial sidecars are skipped.
fn read_metas(root: &Path) -> Vec<(String, Meta)> {
    let Ok(rd) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let id = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !valid_checkpoint_id(&id) {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<Meta>(&content) else {
            continue;
        };
        out.push((id, meta));
    }
    out
}

/// Newest checkpoint with this label for the workspace
/// (duplicate labels can exist after concurrent creates;
/// newest by `(created, id nanos)` wins deterministically
/// instead of depending on directory enumeration order).
fn find_meta(root: &Path, workspace_key: &str, label: &str) -> Option<(String, Meta)> {
    read_metas(root)
        .into_iter()
        .filter(|(_, m)| m.workspace == workspace_key && m.label == label)
        .max_by_key(|(id, m)| sort_key(id, m))
}

/// Newest checkpoint for a workspace key: max by
/// `(created, id nanos)` so same-second creations order
/// deterministically.
fn latest_at(root: &Path, key: &str) -> Option<(String, Meta)> {
    read_metas(root)
        .into_iter()
        .filter(|(_, m)| m.workspace == key)
        .max_by_key(|(id, m)| sort_key(id, m))
}

/// Resolve a label to its intact tree path (shared by restore
/// and status; a replaced or missing tree is an error).
fn tree_for(root: &Path, workspace: &Path, label: &str) -> Result<PathBuf, String> {
    let key = workspace_key(workspace);
    let (id, _) = find_meta(root, &key, label)
        .ok_or_else(|| format!("no checkpoint named {label} for this workspace"))?;
    let tree = root.join(&id);
    let intact = fs::symlink_metadata(&tree)
        .map(|md| md.is_dir() && !md.file_type().is_symlink())
        .unwrap_or(false);
    if !intact {
        return Err(format!(
            "checkpoint {label} tree was replaced or is missing: {}",
            tree.display()
        ));
    }
    Ok(tree)
}

/// What changed since a checkpoint, from the workspace's point
/// of view: added = exists now but not in the checkpoint.
pub(crate) fn status_at(
    root: &Path,
    workspace: &Path,
    label: &str,
) -> Result<crate::diff_engine::DiffReport, String> {
    let tree = tree_for(root, workspace, label)?;
    let excludes = crate::cache_bypass::diff_excludes(workspace, true);
    Ok(crate::diff_engine::compute_diff(
        &tree, workspace, &excludes,
    ))
}

fn create_at(root: &Path, workspace: &Path, label: &str, origin: &str) -> Result<Meta, String> {
    let key = workspace_key(workspace);
    if find_meta(root, &key, label).is_some() {
        return Err(format!(
            "checkpoint {label} already exists for this workspace"
        ));
    }
    let id = new_id();
    let dir = root.join(&id);
    let excludes = crate::cache_bypass::snapshot_excludes(workspace, true);
    let mut handle = crate::backend::create_snapshot_detached(workspace, &dir, &excludes)
        .map_err(|e| format!("cannot create checkpoint: {e}"))?;
    handle.keep_sandbox();
    let meta = Meta {
        label: label.to_string(),
        workspace: key,
        created: now_secs(),
        origin: origin.to_string(),
    };
    let sidecar = root.join(format!("{id}.json"));
    let content = serde_json::to_string_pretty(&meta).unwrap();
    fs::write(&sidecar, content).map_err(|e| format!("cannot write {}: {e}", sidecar.display()))?;
    Ok(meta)
}

/// Create a checkpoint (used by the CLI and the SessionStart hook).
pub(crate) fn create_for(workspace: &Path, label: &str) -> Result<Meta, String> {
    let root = ensure_store()?;
    create_at(&root, workspace, label, "")
}

/// Create with a generated label when none is given.
pub(crate) fn create_default(workspace: &Path, label: Option<&str>) -> Result<Meta, String> {
    match label {
        Some(label) => create_for(workspace, label),
        None => {
            let generated = format!("checkpoint-{}", now_secs());
            create_for(workspace, &generated)
        }
    }
}

pub(crate) fn list_for(root: &Path, workspace: &Path) -> Vec<Meta> {
    let key = workspace_key(workspace);
    let mut pairs: Vec<(String, Meta)> = read_metas(root)
        .into_iter()
        .filter(|(_, m)| m.workspace == key)
        .collect();
    pairs.sort_by_key(|(id, m)| sort_key(id, m));
    pairs.into_iter().map(|(_, m)| m).collect()
}

fn remove_tree_guarded(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(md) if md.file_type().is_symlink() => {
            let _ = fs::remove_file(path);
        }
        Ok(md) if md.is_dir() => {
            let _ = fs::remove_dir_all(path);
        }
        _ => {}
    }
}

/// Drop all but the newest `keep` checkpoints whose label
/// starts with `prefix` (oldest first). Other labels — session
/// checkpoints, manual ones — are never touched.
fn prune_labeled_at(root: &Path, key: &str, prefix: &str, keep: usize, origin: &str) {
    let mut turns: Vec<(String, Meta)> = read_metas(root)
        .into_iter()
        .filter(|(_, m)| {
            // Only genuine hook-created turn checkpoints of this
            // exact session: origin marker plus an all-nanos
            // suffix. Manual labels that merely look turn-like,
            // and other sessions whose ids share this prefix
            // (e.g. "a" vs "a-b"), never match.
            m.workspace == key
                && m.origin == origin
                && m.label.strip_prefix(prefix).is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
                })
        })
        .collect();
    turns.sort_by_key(|(id, m)| sort_key(id, m));
    let excess = turns.len().saturating_sub(keep);
    for (id, _) in turns.into_iter().take(excess) {
        remove_tree_guarded(&root.join(&id));
        let _ = fs::remove_file(root.join(format!("{id}.json")));
    }
    // Sweep orphan trees (snapshot taken, process died before
    // the sidecar landed): only id-shaped dirs older than an
    // hour, so a concurrent in-flight create is never touched.
    if let Ok(rd) = fs::read_dir(root) {
        for entry in rd.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !valid_checkpoint_id(&name) || root.join(format!("{name}.json")).exists() {
                continue;
            }
            let stale = entry
                .metadata()
                .ok()
                .and_then(|md| md.modified().ok())
                .is_some_and(|t| t.elapsed().is_ok_and(|age| age.as_secs() > 3600));
            if stale {
                remove_tree_guarded(&entry.path());
            }
        }
    }
}

/// Hook entry point for per-turn checkpoints: ensure the
/// store, create, then prune older turns of the same session.
/// Returns whether the checkpoint was created; every failure
/// is silent (hooks must never fail the tool call).
pub(crate) fn create_turn_checkpoint(workspace: &Path, label: &str, prefix: &str) -> bool {
    let Ok(root) = ensure_store() else {
        return false;
    };
    let created = create_at(&root, workspace, label, "turn").is_ok();
    if created {
        prune_labeled_at(&root, &workspace_key(workspace), prefix, 20, "turn");
    }
    created
}

/// Create an auto-retention checkpoint from the workspace's
/// current tree (used by `dene run` right before applying, so
/// the retained tree is the exact pre-run state), then prune
/// older `run-…` checkpoints beyond the newest 20.
pub(crate) fn create_run_checkpoint(workspace: &Path, label: &str) -> Result<Meta, String> {
    let root = ensure_store()?;
    let meta = create_at(&root, workspace, label, "")?;
    prune_labeled_at(&root, &workspace_key(workspace), "run-", 20, "");
    Ok(meta)
}

pub(crate) fn drop_at(root: &Path, workspace: &Path, label: &str) -> Result<(), String> {
    let key = workspace_key(workspace);
    let (id, _) = find_meta(root, &key, label)
        .ok_or_else(|| format!("no checkpoint named {label} for this workspace"))?;
    remove_tree_guarded(&root.join(&id));
    let _ = fs::remove_file(root.join(format!("{id}.json")));
    Ok(())
}

pub(crate) fn restore_at(
    root: &Path,
    workspace: &Path,
    label: &str,
    assume_yes: bool,
) -> Result<(), String> {
    let report = restore_core(root, workspace, label, assume_yes)?;
    let tree = tree_for(root, workspace, label)?;
    crate::ui::print_change_list(&report, workspace, &tree);
    Ok(())
}

/// Quiet restore core: applies and returns the diff report
/// without printing (MCP must never write non-protocol lines
/// to its stdout stream). The prompt gate stays CLI-side via
/// `assume_yes=false` returning Err("restore cancelled").
pub(crate) fn restore_core(
    root: &Path,
    workspace: &Path,
    label: &str,
    assume_yes: bool,
) -> Result<crate::diff_engine::DiffReport, String> {
    let tree = tree_for(root, workspace, label)?;
    if !assume_yes {
        let answer = crate::ui::prompt_line(&format!(
            "Restore checkpoint {label} over {}? previously taken state wins; current changes are lost [y/N] ",
            workspace.display()
        ));
        if answer.as_deref() != Some("y") {
            return Err("restore cancelled".to_string());
        }
    }
    let excludes = crate::cache_bypass::diff_excludes(workspace, true);
    let report = crate::diff_engine::compute_diff(workspace, &tree, &excludes);
    let failures = crate::diff_engine::apply_diff(&tree, workspace, &report);
    if failures.is_empty() {
        Ok(report)
    } else {
        let (rel, msg) = &failures[0];
        Err(format!(
            "restore incomplete: {} file(s) failed; first: {}: {msg}",
            failures.len(),
            rel.display()
        ))
    }
}

/// A label as given, or the latest checkpoint's label for
/// this workspace when none was given.
pub(crate) fn resolve_label(
    root: &Path,
    workspace: &Path,
    label: Option<&str>,
) -> Result<String, String> {
    match label {
        Some(label) => Ok(label.to_string()),
        None => latest_at(root, &workspace_key(workspace))
            .map(|(_, m)| m.label)
            .ok_or_else(|| {
                format!(
                    "no checkpoints for this workspace ({})",
                    workspace.display()
                )
            }),
    }
}

pub(crate) fn run_undo(args: crate::cli::UndoArgs) -> i32 {
    let workspace = current_workspace();
    let result = ensure_store().and_then(|root| {
        let label = resolve_label(&root, &workspace, args.label.as_deref())?;
        restore_at(&root, &workspace, &label, args.yes).map(|()| label)
    });
    match result {
        Ok(label) => {
            println!(
                "{} dene: workspace restored from checkpoint {label}",
                crate::ui::green("✔")
            );
            0
        }
        Err(m) => report_error("checkpoint", false, 1, m),
    }
}

pub fn run(args: CheckpointArgs) -> i32 {
    use crate::cli::CheckpointCommands;
    let workspace = current_workspace();
    match args.command {
        CheckpointCommands::Create { label } => {
            match create_default(&workspace, label.as_deref()) {
                Ok(meta) => {
                    println!(
                        "{} dene: checkpoint {} created for {}",
                        crate::ui::green("✔"),
                        meta.label,
                        workspace.display()
                    );
                    0
                }
                Err(m) => report_error("checkpoint", false, 1, m),
            }
        }
        CheckpointCommands::Status { label } => {
            let result = ensure_store().and_then(|root| {
                let label = resolve_label(&root, &workspace, label.as_deref())?;
                let tree = tree_for(&root, &workspace, &label)?;
                let report = status_at(&root, &workspace, &label)?;
                Ok((label, tree, report))
            });
            match result {
                Ok((label, tree, report)) => {
                    if report.is_empty() {
                        println!("dene: no changes since checkpoint {label}");
                    } else {
                        crate::ui::print_change_list(&report, &tree, &workspace);
                    }
                    0
                }
                Err(m) => report_error("checkpoint", false, 1, m),
            }
        }
        CheckpointCommands::List => {
            let root = match ensure_store() {
                Ok(r) => r,
                Err(m) => return report_error("checkpoint", false, 1, m),
            };
            let metas = list_for(&root, &workspace);
            if metas.is_empty() {
                println!("dene: no checkpoints for {}", workspace.display());
            } else {
                for meta in &metas {
                    println!("{}  created_unix={}", meta.label, meta.created);
                }
            }
            0
        }
        CheckpointCommands::Restore { label, yes } => {
            let result = ensure_store().and_then(|root| restore_at(&root, &workspace, &label, yes));
            match result {
                Ok(()) => {
                    println!(
                        "{} dene: workspace restored from checkpoint {label}",
                        crate::ui::green("✔")
                    );
                    0
                }
                Err(m) => report_error("checkpoint", false, 1, m),
            }
        }
        CheckpointCommands::Drop { label } => {
            let result = ensure_store().and_then(|root| drop_at(&root, &workspace, &label));
            match result {
                Ok(()) => {
                    println!("{} dene: checkpoint {label} dropped", crate::ui::green("✔"));
                    0
                }
                Err(m) => report_error("checkpoint", false, 1, m),
            }
        }
    }
}

#[cfg(test)]
mod tests {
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
        };
        fs::write(
            root.join(format!("{id}.json")),
            serde_json::to_string(&meta).unwrap(),
        )
        .unwrap();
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
        // Sidecars written before the origin field existed parse
        // with a default origin instead of being skipped.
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
            metas
                .iter()
                .any(|(_, m)| m.label == "old" && m.origin.is_empty()),
            "old sidecar readable: {labels:?}"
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
}
