//! Workspace checkpoints: named rollback points for agent edits
//! (`Edit`, `Write`, `apply_patch`, …) that bypass `dene run`'s shell
//! wrapping. Take one before the agent starts (`dene checkpoint
//! create`, automatically via the SessionStart hook), restore it
//! when the result is wrong.
//!
//! Storage (under `$TMPDIR/dene_workspaces/checkpoints/`):
//! - `blobs/ab/<sha256>`: unique file contents, cloned in once and
//!   shared by every checkpoint that references them (read-only).
//! - `<id>.json` sidecar `{label, workspace, created, origin, kind}`.
//! - `<id>.manifest.json`: for `kind="full"`, the delta against the
//!   previous full checkpoint of the same workspace (chain); for
//!   `kind="delta"` (run retention), the pre-images of exactly the
//!   paths a run changed. Capturing costs O(changed bytes): unchanged
//!   files keep their previous blob reference via a metadata
//!   fingerprint, so turn checkpoints of a 10k-file tree are ~stat
//!   walks, not copies. `.git` and cache dirs are never captured.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::cli::CheckpointArgs;
use crate::runner::{current_workspace, report_error};

mod manifest;
pub(crate) mod pack;
mod retention;
mod store;

use manifest::{
    create_at, delta_map, drop_full, remove_meta_files, resolved_entry_map, resolved_for,
    restore_delta, restore_manifest, status_delta,
};
use retention::prune_and_gc;
use retention::retention_policy;
use store::{evict_to_budget, gc_blobs};

pub(crate) use retention::try_retain_delta;
pub(crate) use store::ensure_store;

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
    /// Storage kind: "full" (manifest chain) or "delta" (run
    /// pre-images). Anything else (legacy tree checkpoints) is
    /// ignored when reading the store.
    #[serde(default)]
    kind: String,
    /// Delta checkpoints only: paths the run created (deleted
    /// again on restore). Empty for full-tree checkpoints.
    #[serde(default)]
    pub(crate) added: Vec<String>,
    #[serde(default)]
    pub(crate) added_dirs: Vec<String>,
    #[serde(default)]
    pub(crate) deleted_dirs: Vec<String>,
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
        if meta.kind != "full" && meta.kind != "delta" {
            continue;
        }
        out.push((id, meta));
    }
    out
}

/// Newest checkpoint with this label for the workspace
/// (duplicate labels can exist after concurrent creates;
/// newest by `(created, id nanos)` wins deterministically
/// instead of depending on directory enumeration order).
fn find_meta(root: &Path, workspace_key: &str, label: &str) -> Option<(String, Meta)> {
    find_meta_in(&read_metas(root), workspace_key, label)
}

/// `find_meta` over an already-read metas snapshot (one store scan
/// serving several lookups in a single operation).
pub(super) fn find_meta_in(
    metas: &[(String, Meta)],
    workspace_key: &str,
    label: &str,
) -> Option<(String, Meta)> {
    metas
        .iter()
        .filter(|(_, m)| m.workspace == workspace_key && m.label == label)
        .max_by_key(|(id, m)| sort_key(id, m))
        .cloned()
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

/// What changed since a checkpoint, from the workspace's point
/// of view: added = exists now but not in the checkpoint.
pub(crate) fn status_at(
    root: &Path,
    workspace: &Path,
    label: &str,
) -> Result<crate::diff_engine::DiffReport, String> {
    Ok(status_with_resolver(root, workspace, label)?.0)
}

/// `status_at` plus the path resolver for display, sharing the one
/// chain resolution (the CLI used to resolve twice).
fn status_with_resolver(
    root: &Path,
    workspace: &Path,
    label: &str,
) -> Result<(crate::diff_engine::DiffReport, PathResolver), String> {
    let key = workspace_key(workspace);
    let (id, meta) = find_meta(root, &key, label)
        .ok_or_else(|| format!("no checkpoint named {label} for this workspace"))?;
    if meta.kind == "delta" {
        let pre = delta_map(root, &id)?;
        let report = status_delta(&meta, &pre, root, workspace)?;
        let resolver = files_resolver(root.to_path_buf(), workspace.to_path_buf(), pre);
        return Ok((report, resolver));
    }
    let (resolved_files, resolved_dirs) = resolved_for(root, &key, &id)?;
    let excludes = crate::cache_bypass::diff_excludes(workspace, true);
    let (ws_files, ws_dirs, ws_incomplete) = crate::diff_engine::collect(workspace, &excludes);
    let trust = crate::diff_engine::mtime_trusted(workspace);
    let mut report = crate::diff_engine::diff_collected(
        &(resolved_entry_map(&resolved_files), resolved_dirs),
        &(ws_files, ws_dirs),
        &|rel| match resolved_files.get(rel) {
            Some(entry) if !entry.hash.is_empty() => {
                manifest::resolved_file_ref(root, workspace, rel, entry)
            }
            _ => crate::diff_engine::FileRef::Path(workspace.join(rel)),
        },
        &|rel| crate::diff_engine::FileRef::Path(workspace.join(rel)),
        trust,
        true,
    );
    report.incomplete = ws_incomplete;
    let resolver = files_resolver(root.to_path_buf(), workspace.to_path_buf(), resolved_files);
    Ok((report, resolver))
}

/// Resolve a checkpoint's files to readable content for display
/// (blob paths/packed records for files, workspace paths otherwise).
type PathResolver = Box<dyn Fn(&Path) -> crate::diff_engine::FileRef + Sync>;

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
        prune_and_gc(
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
    let (id, meta) = find_meta(root, &key, label)
        .ok_or_else(|| format!("no checkpoint named {label} for this workspace"))?;
    if meta.kind == "full" {
        drop_full(root, &key, &id)?;
    } else {
        remove_meta_files(root, &id);
    }
    // Explicit drops reclaim unreferenced blobs immediately;
    // automatic pruning leaves them to the next budget eviction
    // (GC walks every manifest, too costly for a per-turn hook).
    gc_blobs(root);
    Ok(())
}

/// Resolver over an already-resolved file map (loose blobs/packed
/// records for files, workspace paths otherwise).
fn files_resolver(
    root: PathBuf,
    workspace: PathBuf,
    files: manifest::ResolvedFiles,
) -> PathResolver {
    Box::new(move |rel: &Path| match files.get(rel) {
        Some(entry) if !entry.hash.is_empty() => {
            manifest::resolved_file_ref(&root, &workspace, rel, entry)
        }
        _ => crate::diff_engine::FileRef::Path(workspace.join(rel)),
    })
}

pub(crate) fn restore_at(
    root: &Path,
    workspace: &Path,
    label: &str,
    assume_yes: bool,
) -> Result<(), String> {
    let (report, resolver) = restore_core_with_resolver(root, workspace, label, assume_yes)?;
    crate::ui::print_change_list_with(
        &report,
        &|rel| crate::diff_engine::FileRef::Path(workspace.join(rel)),
        &*resolver,
    );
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
    Ok(restore_core_with_resolver(root, workspace, label, assume_yes)?.0)
}

/// `restore_core` plus the display resolver, sharing the one chain
/// resolution (the CLI used to resolve twice).
fn restore_core_with_resolver(
    root: &Path,
    workspace: &Path,
    label: &str,
    assume_yes: bool,
) -> Result<(crate::diff_engine::DiffReport, PathResolver), String> {
    let key = workspace_key(workspace);
    let (id, meta) = find_meta(root, &key, label)
        .ok_or_else(|| format!("no checkpoint named {label} for this workspace"))?;
    if !assume_yes {
        let answer = crate::ui::prompt_line(&format!(
            "Restore checkpoint {label} over {}? previously taken state wins; current changes are lost [y/N] ",
            workspace.display()
        ));
        if answer.as_deref() != Some("y") {
            return Err("restore cancelled".to_string());
        }
    }
    if meta.kind == "delta" {
        let pre = delta_map(root, &id)?;
        let report = restore_delta(&meta, &pre, root, workspace)?;
        let resolver = files_resolver(root.to_path_buf(), workspace.to_path_buf(), pre);
        return Ok((report, resolver));
    }
    let (files, dirs) = resolved_for(root, &key, &id)?;
    let report = restore_manifest(&files, &dirs, root, workspace)?;
    let resolver = files_resolver(root.to_path_buf(), workspace.to_path_buf(), files);
    Ok((report, resolver))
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
                let (report, resolver) = status_with_resolver(&root, &workspace, &label)?;
                Ok((label, resolver, report))
            });
            match result {
                Ok((label, resolver, report)) => {
                    if report.incomplete {
                        eprintln!(
                            "dene: warning: some workspace entries could not be read; status may be incomplete"
                        );
                    }
                    if report.is_empty() {
                        println!("dene: no changes since checkpoint {label}");
                    } else {
                        crate::ui::print_change_list_with(&report, &*resolver, &|rel| {
                            crate::diff_engine::FileRef::Path(workspace.join(rel))
                        });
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
#[path = "tests.rs"]
mod tests;
