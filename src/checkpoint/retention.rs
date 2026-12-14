//! Retention policy: how many run/turn checkpoints to keep, store
//! budget eviction, and the delta checkpoint retained before a run
//! applies its changes.

use super::manifest::{
    Manifest, capture_entries_parallel, entry_to_manifest, path_strings, preimage_kind,
    write_manifest, write_sidecar,
};
use super::store::{ensure_store, evict_to_budget, gc_throttled};
use super::*;

pub(super) fn remove_tree_guarded(path: &Path) {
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
pub(super) fn prune_labeled_at(
    root: &Path,
    key: &str,
    prefix: &str,
    keep: usize,
    origin: &str,
) -> usize {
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
    let mut pruned = 0;
    for (id, meta) in turns.into_iter().take(excess) {
        if meta.kind == "full" {
            let _ = drop_full(root, key, &id);
        } else {
            remove_meta_files(root, &id);
        }
        pruned += 1;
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
    pruned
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

pub(super) fn env_num<T: std::str::FromStr>(name: &str) -> Option<T> {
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
        .and_then(|m| {
            ensure_store()
                .ok()
                .and_then(|root| surviving_label(&root, &m))
        })
}

/// The meta's label if that checkpoint still exists in the store,
/// else None: budget eviction inside create may already have
/// dropped the just-kept delta, and callers must not announce a
/// checkpoint that is already gone.
pub(super) fn surviving_label(root: &Path, meta: &Meta) -> Option<String> {
    find_meta(root, &meta.workspace, &meta.label).map(|_| meta.label.clone())
}

/// Prune automatic checkpoints, then reclaim their blobs (throttled).
pub(super) fn prune_and_gc(root: &Path, key: &str, prefix: &str, keep: usize, origin: &str) {
    if prune_labeled_at(root, key, prefix, keep, origin) > 0 {
        gc_throttled(root, std::time::Duration::from_secs(600));
    }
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

pub(super) fn create_run_delta_at(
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
    let mut manifest = Manifest::default();
    // Files capture in parallel (hash+clone); symlinks/fifos are
    // metadata-only and stay inline. Order inside the manifest is
    // irrelevant (deltas apply into a map); errors keep the same
    // "cannot capture {rel}: ..." strings as the serial path.
    let mut pending: Vec<(PathBuf, crate::diff_engine::EntryKind, Option<String>)> = Vec::new();
    for rel in report.modified.iter().chain(&report.deleted) {
        match preimage_kind(workspace, rel)? {
            kind @ crate::diff_engine::EntryKind::File { .. } => {
                pending.push((rel.clone(), kind, None));
            }
            other => manifest.upserts.push(entry_to_manifest(rel, &other, "")),
        }
    }
    manifest
        .upserts
        .extend(capture_entries_parallel(root, workspace, pending)?);
    write_manifest(root, id, &manifest)?;
    let meta = Meta {
        label: label.to_string(),
        workspace: key.clone(),
        created: now_secs(),
        origin: "run".to_string(),
        kind: "delta".to_string(),
        added: path_strings(&report.added),
        added_dirs: path_strings(&report.added_dirs),
        deleted_dirs: path_strings(&report.deleted_dirs),
    };
    write_sidecar(root, id, &meta)?;
    let policy = retention_policy();
    prune_and_gc(root, &key, "run-", policy.keep_run, "run");
    evict_to_budget(root, policy.budget_bytes);
    Ok(meta)
}
