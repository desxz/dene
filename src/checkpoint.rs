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
    /// Who created this checkpoint: "" (manual/session CLI),
    /// "turn" (hook per-turn) or "run" (run delta retention).
    /// Pruning only ever touches its own origin.
    #[serde(default)]
    origin: String,
    /// Delta checkpoints only: paths the run created (deleted
    /// again on restore). Empty for full-tree checkpoints.
    #[serde(default)]
    pub(crate) added: Vec<String>,
    #[serde(default)]
    pub(crate) added_dirs: Vec<String>,
    #[serde(default)]
    pub(crate) deleted_dirs: Vec<String>,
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
fn intact_tree(root: &Path, id: &str, label: &str) -> Result<PathBuf, String> {
    let tree = root.join(id);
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

fn tree_for(root: &Path, workspace: &Path, label: &str) -> Result<PathBuf, String> {
    let key = workspace_key(workspace);
    let (id, _) = find_meta(root, &key, label)
        .ok_or_else(|| format!("no checkpoint named {label} for this workspace"))?;
    intact_tree(root, &id, label)
}

/// What changed since a checkpoint, from the workspace's point
/// of view: added = exists now but not in the checkpoint.
pub(crate) fn status_at(
    root: &Path,
    workspace: &Path,
    label: &str,
) -> Result<crate::diff_engine::DiffReport, String> {
    let key = workspace_key(workspace);
    let (id, meta) = find_meta(root, &key, label)
        .ok_or_else(|| format!("no checkpoint named {label} for this workspace"))?;
    let tree = intact_tree(root, &id, label)?;
    if meta.origin == "run" {
        return status_delta(&meta, &tree, workspace);
    }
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
        added: Vec::new(),
        added_dirs: Vec::new(),
        deleted_dirs: Vec::new(),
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

/// Retention policy for automatic checkpoints: how many
/// `run-`/`turn-` checkpoints to keep per workspace and the
/// total store budget. Env-tunable; invalid values fall back
/// to the defaults.
pub(crate) struct RetentionPolicy {
    pub(crate) keep_run: usize,
    pub(crate) keep_turn: usize,
    pub(crate) budget_bytes: u64,
}

fn env_num<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok().and_then(|v| v.parse::<T>().ok())
}

pub(crate) fn retention_policy() -> RetentionPolicy {
    RetentionPolicy {
        keep_run: env_num::<usize>("DENE_CHECKPOINT_KEEP_RUN").unwrap_or(20),
        keep_turn: env_num::<usize>("DENE_CHECKPOINT_KEEP_TURN").unwrap_or(20),
        budget_bytes: env_num::<u64>("DENE_CHECKPOINT_BUDGET_MB")
            .map(|mb| mb.saturating_mul(1024 * 1024))
            .unwrap_or(1024 * 1024 * 1024),
    }
}

/// Whether `dene run` should retain a pre-run checkpoint:
/// explicit `--no-retain` and `DENE_RUN_RETENTION=0` always
/// disable; hook/quiet mode disables unless explicitly
/// `DENE_RUN_RETENTION=1`.
pub(crate) fn retention_allowed(quiet: bool, no_retain: bool) -> bool {
    if no_retain {
        return false;
    }
    match std::env::var_os("DENE_RUN_RETENTION").as_deref() {
        Some(v) if v == "0" => false,
        Some(v) if v == "1" => true,
        _ => !quiet,
    }
}

/// Retention entry point shared by `dene run` and MCP:
/// policy gate + delta capture, best-effort. Some(label)
/// when a checkpoint was retained.
pub(crate) fn try_retain_delta(
    workspace: &Path,
    report: &crate::diff_engine::DiffReport,
    quiet: bool,
    no_retain: bool,
) -> Option<String> {
    if report.is_empty() || !retention_allowed(quiet, no_retain) {
        return None;
    }
    let label = format!("run-{}", now_nanos());
    create_run_delta(workspace, report, &label)
        .ok()
        .map(|m| m.label)
}

/// Total bytes of regular files under the store (symlinks
/// counted by link length from metadata, never followed).
fn store_bytes(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.metadata().ok().map(|md| (e.path(), md)))
        {
            if entry.1.is_dir() && !entry.1.file_type().is_symlink() {
                stack.push(entry.0);
            } else {
                total += entry.1.len();
            }
        }
    }
    total
}

/// Evict oldest automatic checkpoints (run/turn origins)
/// until the store fits the budget. Manual checkpoints are
/// never evicted; with nothing left to evict this stops.
fn evict_to_budget(root: &Path, budget: u64) {
    while store_bytes(root) > budget {
        let oldest = read_metas(root)
            .into_iter()
            .filter(|(_, m)| m.origin == "run" || m.origin == "turn")
            .min_by_key(|(id, m)| sort_key(id, m));
        match oldest {
            Some((id, _)) => {
                remove_tree_guarded(&root.join(&id));
                let _ = fs::remove_file(root.join(format!("{id}.json")));
            }
            None => break,
        }
    }
}

#[cfg(unix)]
fn symlink_at(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink_at(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "symlink capture requires unix",
    ))
}

/// Relative paths of all non-directory entries under `dir`
/// (files and symlinks), recursively.
fn walk_files(dir: &Path, base: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.filter_map(|e| e.ok()) {
        let path = entry.path();
        let ft = entry.file_type();
        if ft.as_ref().is_ok_and(|ft| ft.is_dir()) {
            walk_files(&path, base, out);
        } else if ft.as_ref().is_ok_and(|ft| ft.is_file() || ft.is_symlink()) {
            out.push(path.strip_prefix(base).unwrap().to_path_buf());
        }
    }
}

fn path_strings(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// Capture a delta checkpoint: pre-images of exactly the
/// paths the run modified or deleted, plus a manifest of what
/// it added. Cost is O(changed bytes), independent of tree
/// size and engine. Call while the workspace still holds the
/// pre-run state (right before applying).
pub(crate) fn create_run_delta(
    workspace: &Path,
    report: &crate::diff_engine::DiffReport,
    label: &str,
) -> Result<Meta, String> {
    let root = ensure_store()?;
    create_run_delta_at(&root, workspace, report, label, &new_id())
}

/// Copy one pre-image (regular file via CoW clone, symlink
/// recreated as a link) into the retained tree.
fn capture_one(src: &Path, dst: &Path) -> std::io::Result<()> {
    let md = fs::symlink_metadata(src)?;
    if md.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        symlink_at(&target, dst)
    } else {
        crate::backend::clone_one_file(src, dst)?;
        let _ = fs::set_permissions(dst, md.permissions());
        Ok(())
    }
}

fn create_run_delta_at(
    root: &Path,
    workspace: &Path,
    report: &crate::diff_engine::DiffReport,
    label: &str,
    id: &str,
) -> Result<Meta, String> {
    let key = workspace_key(workspace);
    if find_meta(root, &key, label).is_some() {
        return Err(format!(
            "checkpoint {label} already exists for this workspace"
        ));
    }
    let dir = root.join(id);
    let captured = (|| -> Result<(), String> {
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create checkpoint: {e}"))?;
        for rel in report.modified.iter().chain(&report.deleted) {
            let src = workspace.join(rel);
            let dst = dir.join(rel);
            let parent = dst.parent().unwrap_or(&dir);
            if let Err(e) = fs::create_dir_all(parent) {
                return Err(format!("cannot create checkpoint: {e}"));
            }
            if let Err(e) = capture_one(&src, &dst) {
                return Err(format!("cannot capture {}: {e}", rel.display()));
            }
        }
        Ok(())
    })();
    if let Err(e) = captured {
        remove_tree_guarded(&dir);
        return Err(e);
    }
    let meta = Meta {
        label: label.to_string(),
        workspace: key.clone(),
        created: now_secs(),
        origin: "run".to_string(),
        added: path_strings(&report.added),
        added_dirs: path_strings(&report.added_dirs),
        deleted_dirs: path_strings(&report.deleted_dirs),
    };
    let sidecar = root.join(format!("{id}.json"));
    if let Err(e) = fs::write(&sidecar, serde_json::to_string_pretty(&meta).unwrap()) {
        remove_tree_guarded(&dir);
        return Err(format!("cannot write {}: {e}", sidecar.display()));
    }
    let policy = retention_policy();
    prune_labeled_at(root, &key, "run-", policy.keep_run, "run");
    evict_to_budget(root, policy.budget_bytes);
    Ok(meta)
}

fn same_content(a: &Path, b: &Path) -> bool {
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => {
            ma.len() == mb.len()
                && matches!(
                    (crate::diff_engine::file_hash(a), crate::diff_engine::file_hash(b)),
                    (Some(x), Some(y)) if x == y
                )
        }
        _ => false,
    }
}

/// Status for delta checkpoints: compare retained pre-images
/// and the manifest against the current workspace (only the
/// paths the run touched — intervening edits elsewhere are
/// not this checkpoint's business).
fn status_delta(
    meta: &Meta,
    tree: &Path,
    workspace: &Path,
) -> Result<crate::diff_engine::DiffReport, String> {
    use crate::diff_engine::DiffReport;
    let mut report = DiffReport::default();
    let mut rels = Vec::new();
    walk_files(tree, tree, &mut rels);
    for rel in rels {
        let retained = tree.join(&rel);
        let current = workspace.join(&rel);
        let retained_link = fs::symlink_metadata(&retained)
            .map(|md| md.file_type().is_symlink())
            .unwrap_or(false);
        if retained_link {
            let same = fs::read_link(&current)
                .is_ok_and(|t| fs::read_link(&retained).is_ok_and(|rt| rt == t));
            if !same {
                if fs::symlink_metadata(&current).is_ok() {
                    report.modified.push(rel);
                } else {
                    report.deleted.push(rel);
                }
            }
        } else if fs::symlink_metadata(&current).is_err() {
            report.deleted.push(rel);
        } else if !same_content(&retained, &current) {
            report.modified.push(rel);
        }
    }
    for rel in &meta.added {
        if fs::symlink_metadata(workspace.join(rel)).is_ok() {
            report.added.push(PathBuf::from(rel));
        }
    }
    for rel in &meta.added_dirs {
        if fs::symlink_metadata(workspace.join(rel))
            .map(|md| md.is_dir())
            .unwrap_or(false)
        {
            report.added_dirs.push(PathBuf::from(rel));
        }
    }
    for rel in &meta.deleted_dirs {
        if fs::symlink_metadata(workspace.join(rel)).is_err() {
            report.deleted_dirs.push(PathBuf::from(rel));
        }
    }
    Ok(report)
}

/// Copy a retained symlink back over whatever sits at dst.
fn copy_link_back(src: &Path, dst: &Path) -> std::io::Result<()> {
    let target = fs::read_link(src)?;
    let _ = fs::remove_file(dst);
    symlink_at(&target, dst)
}

/// Restore a delta checkpoint: copy pre-images back, delete
/// what the run added, recreate what it removed. Paths the
/// run never touched (including intervening user edits) are
/// left alone. Returns the inverse of the pre-restore status
/// as the report (what the restore changed).
fn restore_delta(
    meta: &Meta,
    tree: &Path,
    workspace: &Path,
) -> Result<crate::diff_engine::DiffReport, String> {
    let before = status_delta(meta, tree, workspace)?;
    let mut rels = Vec::new();
    walk_files(tree, tree, &mut rels);
    for rel in &rels {
        let src = tree.join(rel);
        let dst = workspace.join(rel);
        let parent = dst.parent().unwrap_or(workspace);
        if let Err(e) = fs::create_dir_all(parent) {
            return Err(format!("cannot restore {}: {e}", rel.display()));
        }
        let result = if fs::symlink_metadata(&src)
            .map(|md| md.file_type().is_symlink())
            .unwrap_or(false)
        {
            copy_link_back(&src, &dst)
        } else {
            fs::copy(&src, &dst).map(|_| {
                let _ = fs::metadata(&src).map(|md| fs::set_permissions(&dst, md.permissions()));
            })
        };
        if let Err(e) = result {
            return Err(format!("cannot restore {}: {e}", rel.display()));
        }
    }
    for rel in &meta.added {
        let path = workspace.join(rel);
        if fs::symlink_metadata(&path).is_ok_and(|md| !md.is_dir()) {
            let _ = fs::remove_file(&path);
        }
    }
    for rel in &meta.deleted_dirs {
        if let Err(e) = fs::create_dir_all(workspace.join(rel)) {
            return Err(format!("cannot restore {rel}: {e}"));
        }
    }
    let mut added_dirs: Vec<PathBuf> = meta.added_dirs.iter().map(PathBuf::from).collect();
    added_dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for rel in added_dirs {
        let _ = fs::remove_dir(workspace.join(&rel));
    }
    Ok(crate::diff_engine::DiffReport {
        added: before.deleted,
        modified: before.modified,
        deleted: before.added,
        added_dirs: before.deleted_dirs,
        deleted_dirs: before.added_dirs,
    })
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
        let policy = retention_policy();
        prune_labeled_at(
            &root,
            &workspace_key(workspace),
            prefix,
            policy.keep_turn,
            "turn",
        );
        evict_to_budget(&root, policy.budget_bytes);
    }
    created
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
    let key = workspace_key(workspace);
    let (id, meta) = find_meta(root, &key, label)
        .ok_or_else(|| format!("no checkpoint named {label} for this workspace"))?;
    let tree = intact_tree(root, &id, label)?;
    if !assume_yes {
        let answer = crate::ui::prompt_line(&format!(
            "Restore checkpoint {label} over {}? previously taken state wins; current changes are lost [y/N] ",
            workspace.display()
        ));
        if answer.as_deref() != Some("y") {
            return Err("restore cancelled".to_string());
        }
    }
    if meta.origin == "run" {
        return restore_delta(&meta, &tree, workspace);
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
            added: Vec::new(),
            added_dirs: Vec::new(),
            deleted_dirs: Vec::new(),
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
        let tree = root.join("dene-9-42-0");
        assert_eq!(fs::read_to_string(tree.join("mod.txt")).unwrap(), "v1");
        assert_eq!(
            fs::read_to_string(tree.join("del.txt")).unwrap(),
            "gone-soon"
        );
        assert!(
            !tree.join("keep.txt").exists(),
            "unchanged files are not stored"
        );
        assert!(
            !tree.join("new.txt").exists(),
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
        // A fifo in the retained tree is skipped by both walkers.
        #[cfg(unix)]
        {
            let _ = std::process::Command::new("mkfifo")
                .arg(tree.join("pipe"))
                .status();
            let st = status_at(&root, &ws, "run-42").unwrap();
            assert!(st.added.is_empty() && st.deleted.is_empty(), "{st:?}");
            let _ = fs::remove_file(tree.join("pipe"));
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
            modified: vec![PathBuf::from("ghost.txt")],
            ..Default::default()
        };
        assert!(create_run_delta_at(&root, &ws, &report, "run-1", "dene-9-1-0").is_err());
        assert!(
            !root.join("dene-9-1-0").exists(),
            "partial delta tree removed"
        );
        // Duplicate label is rejected before any capture.
        fs::write(ws.join("real.txt"), "x").unwrap();
        let report2 = crate::diff_engine::DiffReport {
            modified: vec![PathBuf::from("real.txt")],
            ..Default::default()
        };
        create_run_delta_at(&root, &ws, &report2, "run-1", "dene-9-2-0").unwrap();
        assert!(create_run_delta_at(&root, &ws, &report2, "run-1", "dene-9-3-0").is_err());
        // Parent path blocked by a regular file inside the tree.
        let blocked_tree = root.join("dene-9-5-0");
        fs::create_dir_all(&blocked_tree).unwrap();
        fs::write(blocked_tree.join("blocker"), "file").unwrap();
        let report_blocked = crate::diff_engine::DiffReport {
            modified: vec![PathBuf::from("blocker/f.txt")],
            ..Default::default()
        };
        fs::create_dir_all(ws.join("blocker")).unwrap();
        fs::write(ws.join("blocker/f.txt"), "x").unwrap();
        assert!(create_run_delta_at(&root, &ws, &report_blocked, "run-5", "dene-9-5-0").is_err());
        // Sidecar path blocked by a directory: captured tree cleaned up.
        fs::create_dir_all(root.join("dene-9-4-0.json")).unwrap();
        assert!(create_run_delta_at(&root, &ws, &report2, "run-4", "dene-9-4-0").is_err());
        assert!(
            !root.join("dene-9-4-0").exists(),
            "dest cleaned on sidecar failure"
        );
        // walk_files on a missing dir is empty, not a panic.
        let mut walked = Vec::new();
        walk_files(&root.join("missing"), &root, &mut walked);
        assert!(walked.is_empty());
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
            modified: vec![PathBuf::from("link.txt")],
            ..Default::default()
        };
        create_run_delta_at(&root, &ws, &report, "run-7", "dene-9-7-0").unwrap();
        let retained_link = root.join("dene-9-7-0/link.txt");
        assert!(
            fs::symlink_metadata(&retained_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&retained_link).unwrap(), Path::new("mod.txt"));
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
        restore_core(&root, &ws, "run-7", true).unwrap();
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
        let root =
            std::env::temp_dir().join(format!("dene-ckpt-restoreerr-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("ws");
        fs::create_dir_all(ws.join("sub")).unwrap();
        fs::write(ws.join("sub/f.txt"), "v1").unwrap();
        let report = crate::diff_engine::DiffReport {
            modified: vec![PathBuf::from("sub/f.txt")],
            ..Default::default()
        };
        create_run_delta_at(&root, &ws, &report, "run-9", "dene-9-9-0").unwrap();
        // Parent dir replaced by a regular file: copy-back blocked.
        fs::remove_dir_all(ws.join("sub")).unwrap();
        fs::write(ws.join("sub"), "blocker").unwrap();
        let err = restore_core(&root, &ws, "run-9", true).unwrap_err();
        assert!(err.contains("cannot restore"), "{err}");
        // Destination replaced by a directory: copy blocked.
        fs::remove_file(ws.join("sub")).unwrap();
        fs::create_dir_all(ws.join("sub/f.txt")).unwrap();
        let err = restore_core(&root, &ws, "run-9", true).unwrap_err();
        assert!(err.contains("cannot restore"), "{err}");
        // Deleted-dir recreate blocked by a regular file.
        let report2 = crate::diff_engine::DiffReport {
            deleted_dirs: vec![PathBuf::from("blocked")],
            ..Default::default()
        };
        create_run_delta_at(&root, &ws, &report2, "run-10", "dene-9-10-0").unwrap();
        fs::write(ws.join("blocked"), "not a dir").unwrap();
        let err = restore_core(&root, &ws, "run-10", true).unwrap_err();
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
        assert_eq!(store_bytes(&root.join("missing-store")), 0);
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("ws");
        fs::create_dir_all(&ws).unwrap();
        craft(&root, &ws, "dene-1-100-0", "run-100", 100, "run");
        craft(&root, &ws, "dene-1-200-0", "run-200", 200, "run");
        craft(&root, &ws, "dene-1-300-0", "mine", 300, "");
        // ~2 MB of payload in the oldest run checkpoint.
        fs::write(root.join("dene-1-100-0/blob.bin"), vec![0u8; 2_000_000]).unwrap();
        evict_to_budget(&root, 1_000_000);
        assert!(!root.join("dene-1-100-0").exists(), "oldest auto evicted");
        assert!(root.join("dene-1-200-0").exists());
        assert!(root.join("dene-1-300-0").exists(), "manual never evicted");
        // Nothing left to evict: stops instead of looping.
        evict_to_budget(&root, 1);
        assert!(root.join("dene-1-300-0").exists());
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
}
