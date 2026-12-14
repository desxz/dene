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

pub(crate) fn ensure_store() -> Result<PathBuf, String> {
    let workspaces = std::env::temp_dir().join("dene_workspaces");
    crate::backend::ensure_private_sandbox_root(&workspaces)
        .map_err(|e| format!("cannot create checkpoint store: {e}"))?;
    let root = workspaces.join("checkpoints");
    ensure_private_dir(&root)?;
    ensure_private_dir(&root.join("blobs"))?;
    Ok(root)
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(md) if md.is_dir() && !md.file_type().is_symlink() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
            }
            Ok(())
        }
        Ok(_) => Err(format!(
            "checkpoint store {} is not a usable directory",
            path.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(path).map_err(|e| format!("cannot create checkpoint store: {e}"))?;
            ensure_private_dir(path)
        }
        Err(e) => Err(format!("cannot create checkpoint store: {e}")),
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
        if meta.kind != "full" && meta.kind != "delta" {
            continue;
        }
        out.push((id, meta));
    }
    out
}

#[derive(Clone)]
struct ManifestEntry {
    path: String,
    /// "f" regular file (hash identifies the blob), "l" symlink
    /// (target), "p" fifo (mode).
    kind: String,
    hash: String,
    len: u64,
    mtime_set: bool,
    mtime_secs: u64,
    mtime_nanos: u32,
    mode: u32,
    target: String,
    ctime_set: bool,
    ctime_secs: u64,
    ctime_nanos: u32,
    ino: u64,
    dev: u64,
}

/// Compact on-disk form: a JSON array in field order (no keys).
/// Manifests are internal store files; the tuple encoding keeps
/// the first full checkpoint's manifest ~40% smaller than the
/// named-field object form.
#[derive(Serialize, Deserialize)]
struct ManifestEntrySerde(
    String,
    String,
    String,
    u64,
    bool,
    u64,
    u32,
    u32,
    String,
    bool,
    u64,
    u32,
    u64,
    u64,
);

impl Serialize for ManifestEntry {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ManifestEntrySerde(
            self.path.clone(),
            self.kind.clone(),
            self.hash.clone(),
            self.len,
            self.mtime_set,
            self.mtime_secs,
            self.mtime_nanos,
            self.mode,
            self.target.clone(),
            self.ctime_set,
            self.ctime_secs,
            self.ctime_nanos,
            self.ino,
            self.dev,
        )
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ManifestEntry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let v = ManifestEntrySerde::deserialize(deserializer)?;
        Ok(ManifestEntry {
            path: v.0,
            kind: v.1,
            hash: v.2,
            len: v.3,
            mtime_set: v.4,
            mtime_secs: v.5,
            mtime_nanos: v.6,
            mode: v.7,
            target: v.8,
            ctime_set: v.9,
            ctime_secs: v.10,
            ctime_nanos: v.11,
            ino: v.12,
            dev: v.13,
        })
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Manifest {
    #[serde(default)]
    upserts: Vec<ManifestEntry>,
    #[serde(default)]
    deletes: Vec<String>,
    #[serde(default)]
    dir_upserts: Vec<(String, u32)>,
    #[serde(default)]
    dir_deletes: Vec<String>,
}

#[derive(Clone, PartialEq)]
struct ResolvedEntry {
    entry: crate::diff_engine::EntryKind,
    hash: String,
}

type ResolvedFiles = BTreeMap<PathBuf, ResolvedEntry>;
type ResolvedDirs = BTreeMap<PathBuf, u32>;

fn entry_to_manifest(
    path: &Path,
    entry: &crate::diff_engine::EntryKind,
    hash: &str,
) -> ManifestEntry {
    use crate::diff_engine::EntryKind;
    fn encode(t: &Option<SystemTime>) -> (bool, u64, u32) {
        match t.and_then(|t| t.duration_since(UNIX_EPOCH).ok()) {
            Some(d) => (true, d.as_secs(), d.subsec_nanos()),
            None => (false, 0, 0),
        }
    }
    let (kind, len, mtime, ctime, ino, dev, mode, target) = match entry {
        EntryKind::File {
            len,
            mtime,
            mode,
            ctime,
            ino,
            dev,
        } => (
            "f",
            *len,
            encode(mtime),
            encode(ctime),
            *ino,
            *dev,
            *mode,
            String::new(),
        ),
        EntryKind::Symlink(target) => (
            "l",
            0,
            (false, 0, 0),
            (false, 0, 0),
            0,
            0,
            0,
            target.to_string_lossy().into_owned(),
        ),
        EntryKind::Fifo { mode } => (
            "p",
            0,
            (false, 0, 0),
            (false, 0, 0),
            0,
            0,
            *mode,
            String::new(),
        ),
    };
    ManifestEntry {
        path: path.to_string_lossy().into_owned(),
        kind: kind.to_string(),
        hash: hash.to_string(),
        len,
        mtime_set: mtime.0,
        mtime_secs: mtime.1,
        mtime_nanos: mtime.2,
        mode,
        target,
        ctime_set: ctime.0,
        ctime_secs: ctime.1,
        ctime_nanos: ctime.2,
        ino,
        dev,
    }
}

fn manifest_to_resolved(me: &ManifestEntry) -> (PathBuf, ResolvedEntry) {
    use crate::diff_engine::EntryKind;
    let entry = match me.kind.as_str() {
        "l" => EntryKind::Symlink(PathBuf::from(&me.target)),
        "p" => EntryKind::Fifo { mode: me.mode },
        _ => EntryKind::File {
            len: me.len,
            mtime: me
                .mtime_set
                .then(|| UNIX_EPOCH + std::time::Duration::new(me.mtime_secs, me.mtime_nanos)),
            mode: me.mode,
            ctime: me
                .ctime_set
                .then(|| UNIX_EPOCH + std::time::Duration::new(me.ctime_secs, me.ctime_nanos)),
            ino: me.ino,
            dev: me.dev,
        },
    };
    (
        PathBuf::from(&me.path),
        ResolvedEntry {
            entry,
            hash: me.hash.clone(),
        },
    )
}

fn blob_path(root: &Path, hash: &str) -> PathBuf {
    let shard = hash.get(..2).unwrap_or("invalid");
    root.join("blobs").join(shard).join(hash)
}

/// Content-address a file into the blob store (CoW clone, never a
/// byte copy). Returns the SHA-256 identity, None when the file
/// cannot be read or cloned. Blob names are content hashes, so a
/// direct clone to the final path is atomic: a concurrent writer
/// surfaces EEXIST, which simply means the blob already exists.
fn materialize_blob(root: &Path, src: &Path) -> Option<String> {
    let hash = crate::sha256::hash_file_hex(src)?;
    let dst = blob_path(root, &hash);
    let parent = dst.parent()?;
    fs::create_dir_all(parent).ok()?;
    match crate::backend::clone_one_file(src, &dst) {
        Ok(()) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o444));
            }
            Some(hash)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => fs::symlink_metadata(&dst)
            .ok()
            .filter(|md| md.is_file())
            .map(|_| hash),
        Err(_) => None,
    }
}

fn manifest_path(root: &Path, id: &str) -> PathBuf {
    root.join(format!("{id}.manifest.json"))
}

fn load_manifest(root: &Path, id: &str) -> Manifest {
    fs::read_to_string(manifest_path(root, id))
        .ok()
        .and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or_default()
}

fn write_manifest(root: &Path, id: &str, manifest: &Manifest) -> Result<(), String> {
    let path = manifest_path(root, id);
    fs::write(&path, serde_json::to_string(manifest).unwrap())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn remove_meta_files(root: &Path, id: &str) {
    let _ = fs::remove_file(manifest_path(root, id));
    let _ = fs::remove_file(root.join(format!("{id}.json")));
}

/// Full checkpoints of a workspace, oldest first: the chain each
/// delta manifest applies against.
fn full_chain(root: &Path, key: &str) -> Vec<(String, Meta)> {
    let mut chain: Vec<(String, Meta)> = read_metas(root)
        .into_iter()
        .filter(|(_, m)| m.kind == "full" && m.workspace == key)
        .collect();
    chain.sort_by_key(|(id, m)| sort_key(id, m));
    chain
}

fn apply_manifest(files: &mut ResolvedFiles, dirs: &mut ResolvedDirs, manifest: &Manifest) {
    for entry in &manifest.upserts {
        let (path, resolved) = manifest_to_resolved(entry);
        files.insert(path, resolved);
    }
    for rel in &manifest.deletes {
        files.remove(Path::new(rel));
    }
    for (rel, mode) in &manifest.dir_upserts {
        dirs.insert(PathBuf::from(rel), *mode);
    }
    for rel in &manifest.dir_deletes {
        dirs.remove(Path::new(rel));
    }
}

/// Fold a chain prefix into the resolved state it describes.
fn resolve_chain(root: &Path, chain: &[(String, Meta)]) -> (ResolvedFiles, ResolvedDirs) {
    let mut files = ResolvedFiles::new();
    let mut dirs = ResolvedDirs::new();
    for (id, _) in chain {
        let manifest = load_manifest(root, id);
        apply_manifest(&mut files, &mut dirs, &manifest);
    }
    (files, dirs)
}

fn delta_map(root: &Path, id: &str) -> ResolvedFiles {
    let manifest = load_manifest(root, id);
    let mut files = ResolvedFiles::new();
    apply_manifest(&mut files, &mut ResolvedDirs::new(), &manifest);
    files
}

/// The delta that turns resolved state `a` into `b` (rebase step
/// when a mid-chain checkpoint is dropped).
fn diff_resolved(a: &(ResolvedFiles, ResolvedDirs), b: &(ResolvedFiles, ResolvedDirs)) -> Manifest {
    let mut manifest = Manifest::default();
    for (path, entry) in &b.0 {
        if a.0.get(path) != Some(entry) {
            manifest
                .upserts
                .push(entry_to_manifest(path, &entry.entry, &entry.hash));
        }
    }
    for path in a.0.keys() {
        if !b.0.contains_key(path) {
            manifest.deletes.push(path.to_string_lossy().into_owned());
        }
    }
    for (path, mode) in &b.1 {
        if a.1.get(path) != Some(mode) {
            manifest
                .dir_upserts
                .push((path.to_string_lossy().into_owned(), *mode));
        }
    }
    for path in a.1.keys() {
        if !b.1.contains_key(path) {
            manifest
                .dir_deletes
                .push(path.to_string_lossy().into_owned());
        }
    }
    manifest
}

/// Drop a full checkpoint, rebasing its successor's delta onto the
/// state before it so the chain stays resolvable.
fn drop_full(root: &Path, key: &str, id: &str) -> Result<(), String> {
    let chain = full_chain(root, key);
    if let Some(pos) = chain.iter().position(|(cid, _)| cid == id)
        && pos + 1 < chain.len()
    {
        let succ_id = chain[pos + 1].0.clone();
        let before = resolve_chain(root, &chain[..pos]);
        let through = resolve_chain(root, &chain[..pos + 2]);
        write_manifest(root, &succ_id, &diff_resolved(&before, &through))?;
    }
    remove_meta_files(root, id);
    Ok(())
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

/// Resolved state of the full checkpoint `id` in its chain.
fn resolved_for(root: &Path, key: &str, id: &str) -> (ResolvedFiles, ResolvedDirs) {
    let chain = full_chain(root, key);
    let upto = chain
        .iter()
        .position(|(cid, _)| cid == id)
        .map(|pos| pos + 1)
        .unwrap_or(chain.len());
    resolve_chain(root, &chain[..upto])
}

fn resolved_entry_map(files: &ResolvedFiles) -> BTreeMap<PathBuf, crate::diff_engine::EntryKind> {
    files
        .iter()
        .map(|(path, entry)| (path.clone(), entry.entry.clone()))
        .collect()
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
    if meta.kind == "delta" {
        let pre = delta_map(root, &id);
        return status_delta(&meta, &pre, root, workspace);
    }
    let (resolved_files, resolved_dirs) = resolved_for(root, &key, &id);
    let excludes = crate::cache_bypass::diff_excludes(workspace, true);
    let (ws_files, ws_dirs) = crate::diff_engine::collect(workspace, &excludes);
    let trust = crate::diff_engine::mtime_trusted(workspace);
    Ok(crate::diff_engine::diff_collected(
        &(resolved_entry_map(&resolved_files), resolved_dirs),
        &(ws_files, ws_dirs),
        &|rel| match resolved_files.get(rel) {
            Some(entry) if !entry.hash.is_empty() => blob_path(root, &entry.hash),
            _ => workspace.join(rel),
        },
        &|rel| workspace.join(rel),
        trust,
        true,
    ))
}

/// Hash+clone pending entries (new/changed paths) with up to 8
/// workers; callers sort the manifest afterwards for determinism.
fn capture_entries_parallel(
    root: &Path,
    workspace: &Path,
    pending: Vec<(PathBuf, crate::diff_engine::EntryKind)>,
) -> Result<Vec<ManifestEntry>, String> {
    use crate::diff_engine::EntryKind;
    if pending.len() <= 1 {
        return pending
            .iter()
            .map(|(rel, entry)| {
                let hash = match entry {
                    EntryKind::File { .. } => materialize_blob(root, &workspace.join(rel))
                        .ok_or_else(|| format!("cannot capture {}: unreadable", rel.display()))?,
                    _ => String::new(),
                };
                Ok(entry_to_manifest(rel, entry, &hash))
            })
            .collect();
    }
    let workers = pending.len().div_ceil(2048).clamp(1, 8);
    let chunk = pending.len().div_ceil(workers).max(1);
    let results: Vec<Result<Vec<ManifestEntry>, String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = pending
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .map(|(rel, entry)| {
                            let hash = match entry {
                                EntryKind::File { .. } => {
                                    materialize_blob(root, &workspace.join(rel)).ok_or_else(
                                        || format!("cannot capture {}: unreadable", rel.display()),
                                    )?
                                }
                                _ => String::new(),
                            };
                            Ok(entry_to_manifest(rel, entry, &hash))
                        })
                        .collect()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("capture worker panicked"))
            .collect()
    });
    let mut out = Vec::with_capacity(pending.len());
    for result in results {
        out.extend(result?);
    }
    Ok(out)
}

fn create_at(root: &Path, workspace: &Path, label: &str, origin: &str) -> Result<Meta, String> {
    let key = workspace_key(workspace);
    if find_meta(root, &key, label).is_some() {
        return Err(format!(
            "checkpoint {label} already exists for this workspace"
        ));
    }
    let id = new_id();
    let excludes = crate::cache_bypass::diff_excludes(workspace, true);
    let chain = full_chain(root, &key);
    let (prev_files, prev_dirs) = resolve_chain(root, &chain);
    let (ws_files, ws_dirs) = crate::diff_engine::collect_strict(workspace, &excludes)
        .map_err(|e| format!("cannot create checkpoint: {e}"))?;
    let mut manifest = Manifest::default();
    for (rel, mode) in &ws_dirs {
        if prev_dirs.get(rel) != Some(mode) {
            manifest
                .dir_upserts
                .push((rel.to_string_lossy().into_owned(), *mode));
        }
    }
    for rel in prev_dirs.keys() {
        if !ws_dirs.contains_key(rel) {
            manifest
                .dir_deletes
                .push(rel.to_string_lossy().into_owned());
        }
    }
    // Entries needing a new blob (new/changed files) are hashed
    // and cloned in parallel: the first checkpoint of a large tree
    // would otherwise pay a serial open+read+clonefile per file.
    let ws_keys: std::collections::BTreeSet<PathBuf> = ws_files.keys().cloned().collect();
    let mut pending: Vec<(PathBuf, crate::diff_engine::EntryKind)> = Vec::new();
    for (rel, entry) in ws_files {
        let ws_path = workspace.join(&rel);
        match prev_files.get(&rel) {
            // Identical fingerprint (incl. mtime for files): the
            // previous blob reference already describes this path.
            Some(prev) if prev.entry == entry => {}
            // Same content, touched mtime: refresh the fingerprint,
            // keep the blob.
            Some(prev)
                if crate::diff_engine::same_entry(
                    &prev.entry,
                    &entry,
                    &blob_path(root, &prev.hash),
                    &ws_path,
                    false,
                    true,
                ) =>
            {
                manifest
                    .upserts
                    .push(entry_to_manifest(&rel, &entry, &prev.hash));
            }
            _ => pending.push((rel, entry)),
        }
    }
    let captured = capture_entries_parallel(root, workspace, pending)?;
    manifest.upserts.extend(captured);
    manifest.upserts.sort_by(|a, b| a.path.cmp(&b.path));
    for rel in prev_files.keys() {
        if !ws_keys.contains(rel) {
            manifest.deletes.push(rel.to_string_lossy().into_owned());
        }
    }
    // A turn checkpoint identical to the previous full checkpoint
    // stores nothing new: skip it (storage and prune slots are
    // for turns that actually changed the tree). The previous
    // checkpoint already describes this exact state, so `undo`
    // semantics are unchanged.
    if origin == "turn"
        && !chain.is_empty()
        && manifest.upserts.is_empty()
        && manifest.deletes.is_empty()
        && manifest.dir_upserts.is_empty()
        && manifest.dir_deletes.is_empty()
    {
        return Err("turn checkpoint unchanged".to_string());
    }
    write_manifest(root, &id, &manifest)?;
    let meta = Meta {
        label: label.to_string(),
        workspace: key,
        created: now_secs(),
        origin: origin.to_string(),
        kind: "full".to_string(),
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
fn prune_labeled_at(root: &Path, key: &str, prefix: &str, keep: usize, origin: &str) -> usize {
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

/// Blob files currently in the store (in-flight `.tmp-` clones
/// excluded: another process may be writing them).
fn blob_files(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(root.join("blobs")) else {
        return Vec::new();
    };
    rd.filter_map(|e| e.ok())
        .filter_map(|e| fs::read_dir(e.path()).ok())
        .flat_map(|rd| rd.filter_map(|e| e.ok()))
        .filter(|e| !e.file_name().to_string_lossy().starts_with(".tmp-"))
        .map(|e| e.path())
        .collect()
}

fn blob_bytes(root: &Path) -> u64 {
    blob_files(root)
        .iter()
        .filter_map(|path| fs::metadata(path).ok())
        .map(|md| md.len())
        .sum()
}

/// Delete blobs no manifest references (superseded contents whose
/// checkpoints were dropped). Referenced-by-any-upsert is the safe
/// approximation: a blob only becomes unreachable once every
/// manifest that ever upserted it is gone.
fn gc_blobs(root: &Path) {
    let mut reachable: HashSet<String> = HashSet::new();
    for (id, _) in read_metas(root) {
        for entry in load_manifest(root, &id).upserts {
            if !entry.hash.is_empty() {
                reachable.insert(entry.hash);
            }
        }
    }
    for path in blob_files(root) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !reachable.contains(&name) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Run `gc_blobs` at most once per interval, tracked by a marker
/// in the store root. Automatic pruning can fire on every turn; a
/// full manifest scan each time would tax the hook path, while
/// explicit drops and budget eviction always collect immediately.
fn gc_throttled(root: &Path, min_interval: std::time::Duration) {
    gc_throttled_at(root, min_interval, now_secs());
}

fn gc_throttled_at(root: &Path, min_interval: std::time::Duration, now: u64) {
    let marker = root.join(".gc-ts");
    let fresh = fs::read_to_string(&marker)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .is_some_and(|ts| now.saturating_sub(ts) < min_interval.as_secs());
    if fresh {
        return;
    }
    gc_blobs(root);
    // Best-effort marker update: a failed write only means the next
    // prune pays for another GC.
    let tmp = root.join(format!(".gc-ts.tmp-{}", std::process::id()));
    let _ = fs::write(&tmp, now.to_string());
    let _ = fs::rename(&tmp, &marker);
}

/// Prune automatic checkpoints, then reclaim their blobs (throttled).
fn prune_and_gc(root: &Path, key: &str, prefix: &str, keep: usize, origin: &str) {
    if prune_labeled_at(root, key, prefix, keep, origin) > 0 {
        gc_throttled(root, std::time::Duration::from_secs(600));
    }
}

/// Evict oldest automatic checkpoints (run/turn origins) until the
/// blob store fits the budget, garbage-collecting unreachable blobs
/// after each drop. Manual checkpoints are never evicted; with
/// nothing left to evict this stops.
fn evict_to_budget(root: &Path, budget: u64) {
    while blob_bytes(root) > budget {
        let oldest = read_metas(root)
            .into_iter()
            .filter(|(_, m)| m.origin == "run" || m.origin == "turn")
            .min_by_key(|(id, m)| sort_key(id, m));
        match oldest {
            Some((id, meta)) => {
                let dropped = if meta.kind == "full" {
                    drop_full(root, &meta.workspace, &id)
                } else {
                    remove_meta_files(root, &id);
                    Ok(())
                };
                if dropped.is_err() {
                    break;
                }
                gc_blobs(root);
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

/// Capture one pre-run path into the blob store / manifest.
fn capture_preimage(root: &Path, workspace: &Path, rel: &Path) -> Result<ManifestEntry, String> {
    use crate::diff_engine::EntryKind;
    let src = workspace.join(rel);
    let md =
        fs::symlink_metadata(&src).map_err(|e| format!("cannot capture {}: {e}", rel.display()))?;
    if md.file_type().is_symlink() {
        let target =
            fs::read_link(&src).map_err(|e| format!("cannot capture {}: {e}", rel.display()))?;
        Ok(entry_to_manifest(rel, &EntryKind::Symlink(target), ""))
    } else if is_fifo_kind(&md) {
        Ok(entry_to_manifest(
            rel,
            &EntryKind::Fifo {
                mode: crate::diff_engine::stat_fields(&md).0,
            },
            "",
        ))
    } else {
        let sf = crate::diff_engine::stat_fields(&md);
        let hash = materialize_blob(root, &src)
            .ok_or_else(|| format!("cannot capture {}: unreadable", rel.display()))?;
        Ok(entry_to_manifest(
            rel,
            &crate::diff_engine::EntryKind::File {
                len: md.len(),
                mtime: md.modified().ok(),
                mode: sf.0,
                ctime: sf.1,
                ino: sf.2,
                dev: sf.3,
            },
            &hash,
        ))
    }
}

#[cfg(unix)]
fn is_fifo_kind(md: &fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    md.file_type().is_fifo()
}

#[cfg(not(unix))]
fn is_fifo_kind(_md: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn make_fifo_at(path: &Path, mode: u32) -> std::io::Result<()> {
    crate::backend::make_fifo(path, mode)
}

#[cfg(not(unix))]
fn make_fifo_at(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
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
    let mut manifest = Manifest::default();
    for rel in report.modified.iter().chain(&report.deleted) {
        manifest
            .upserts
            .push(capture_preimage(root, workspace, rel)?);
    }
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
    let sidecar = root.join(format!("{id}.json"));
    fs::write(&sidecar, serde_json::to_string_pretty(&meta).unwrap())
        .map_err(|e| format!("cannot write {}: {e}", sidecar.display()))?;
    let policy = retention_policy();
    prune_and_gc(root, &key, "run-", policy.keep_run, "run");
    evict_to_budget(root, policy.budget_bytes);
    Ok(meta)
}

fn same_content(blob: &Path, current: &Path, len: u64, mode: u32) -> bool {
    match (fs::metadata(blob), fs::metadata(current)) {
        (Ok(ma), Ok(mb)) => {
            ma.len() == len
                && mb.len() == len
                && crate::diff_engine::stat_fields(&mb).0 == mode
                && matches!(
                    (
                        crate::diff_engine::file_hash(blob),
                        crate::diff_engine::file_hash(current)
                    ),
                    (Some(x), Some(y)) if x == y
                )
        }
        _ => false,
    }
}

/// Status for delta checkpoints: compare retained pre-images
/// and the manifest lists against the current workspace (only the
/// paths the run touched — intervening edits elsewhere are not
/// this checkpoint's business).
fn status_delta(
    meta: &Meta,
    pre: &ResolvedFiles,
    root: &Path,
    workspace: &Path,
) -> Result<crate::diff_engine::DiffReport, String> {
    use crate::diff_engine::EntryKind;
    let mut report = crate::diff_engine::DiffReport::default();
    for (rel, retained) in pre {
        let current = workspace.join(rel);
        match &retained.entry {
            EntryKind::Symlink(target) => {
                let same = fs::read_link(&current).is_ok_and(|t| t == *target);
                if !same {
                    if fs::symlink_metadata(&current).is_ok() {
                        report.modified.push(rel.clone());
                    } else {
                        report.deleted.push(rel.clone());
                    }
                }
            }
            EntryKind::Fifo { mode } => match fs::symlink_metadata(&current) {
                Err(_) => report.deleted.push(rel.clone()),
                Ok(md) if is_fifo_kind(&md) && crate::diff_engine::stat_fields(&md).0 == *mode => {}
                Ok(_) => report.modified.push(rel.clone()),
            },
            EntryKind::File { len, mode, .. } => {
                if fs::symlink_metadata(&current).is_err() {
                    report.deleted.push(rel.clone());
                } else if !same_content(&blob_path(root, &retained.hash), &current, *len, *mode) {
                    report.modified.push(rel.clone());
                }
            }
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

/// Place one resolved entry (blob clone, symlink, or fifo) onto
/// `workspace/rel`, atomically via tmp+rename.
fn place_resolved(
    files: &ResolvedFiles,
    root: &Path,
    workspace: &Path,
    rel: &Path,
    created_dirs: &mut std::collections::HashSet<PathBuf>,
) -> Result<(), String> {
    use crate::diff_engine::EntryKind;
    let entry = &files[rel];
    match &entry.entry {
        EntryKind::File { mode, .. } => {
            let blob = blob_path(root, &entry.hash);
            let replaced = fs::symlink_metadata(&blob)
                .map(|md| md.file_type().is_symlink() || !md.is_file())
                .unwrap_or(true);
            if replaced {
                return Err(format!(
                    "cannot read: checkpoint blob for {} was replaced",
                    rel.display()
                ));
            }
            crate::diff_engine::place_entry_from(&blob, workspace, rel, created_dirs)?;
            // Blobs are stored read-only; the restored file takes
            // the mode recorded at capture time.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(workspace.join(rel), fs::Permissions::from_mode(*mode));
            }
            Ok(())
        }
        EntryKind::Symlink(target) => crate::diff_engine::place_special_entry(
            workspace,
            rel,
            created_dirs,
            "create symlink",
            &|tmp| symlink_at(target, tmp),
        ),
        EntryKind::Fifo { mode } => crate::diff_engine::place_special_entry(
            workspace,
            rel,
            created_dirs,
            "create fifo",
            &|tmp| make_fifo_at(tmp, *mode),
        ),
    }
}

/// Restore a delta checkpoint: copy pre-images back, delete what
/// the run added, recreate what it removed. Paths the run never
/// touched (including intervening user edits) are left alone.
/// Returns the inverse of the pre-restore status as the report.
fn restore_delta(
    meta: &Meta,
    pre: &ResolvedFiles,
    root: &Path,
    workspace: &Path,
) -> Result<crate::diff_engine::DiffReport, String> {
    let before = status_delta(meta, pre, root, workspace)?;
    let mut created_dirs = std::collections::HashSet::new();
    let rels: Vec<PathBuf> = pre.keys().cloned().collect();
    for rel in &rels {
        place_resolved(pre, root, workspace, rel, &mut created_dirs)
            .map_err(|e| format!("cannot restore {}: {e}", rel.display()))?;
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

/// Restore a full (manifest) checkpoint: make the workspace match
/// the resolved state, copying only changed files from blobs.
fn restore_manifest(
    files: &ResolvedFiles,
    dirs: &ResolvedDirs,
    root: &Path,
    workspace: &Path,
) -> Result<crate::diff_engine::DiffReport, String> {
    let excludes = crate::cache_bypass::diff_excludes(workspace, true);
    let (ws_files, ws_dirs) = crate::diff_engine::collect(workspace, &excludes);
    let trust = crate::diff_engine::mtime_trusted(workspace);
    let report = crate::diff_engine::diff_collected(
        &(ws_files, ws_dirs),
        &(resolved_entry_map(files), dirs.clone()),
        &|rel| workspace.join(rel),
        &|rel| match files.get(rel) {
            Some(entry) if !entry.hash.is_empty() => blob_path(root, &entry.hash),
            _ => workspace.join(rel),
        },
        trust,
        true,
    );
    let failures = apply_resolved(files, dirs, root, workspace, &report);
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

/// `apply_diff` for resolved (blob-backed) sources, same ordering
/// and failure reporting.
fn apply_resolved(
    files: &ResolvedFiles,
    dirs: &ResolvedDirs,
    root: &Path,
    workspace: &Path,
    report: &crate::diff_engine::DiffReport,
) -> Vec<(PathBuf, String)> {
    let mut failures = Vec::new();
    for rel in &report.deleted {
        let path = workspace.join(rel);
        let result = if path.is_dir() && !path.is_symlink() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        if let Err(e) = result
            && e.kind() != std::io::ErrorKind::NotFound
        {
            failures.push((rel.clone(), format!("cannot delete: {e}")));
        }
    }
    let mut deleted_dirs: Vec<&PathBuf> = report.deleted_dirs.iter().collect();
    deleted_dirs.sort_by_key(|rel| std::cmp::Reverse(rel.components().count()));
    for rel in deleted_dirs {
        let path = workspace.join(rel);
        if let Err(e) = fs::remove_dir(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            failures.push((rel.clone(), format!("cannot remove directory: {e}")));
        }
    }
    let mut created_dirs = std::collections::HashSet::new();
    for rel in report.added.iter().chain(&report.modified) {
        if let Err(e) = place_resolved(files, root, workspace, rel, &mut created_dirs) {
            failures.push((rel.clone(), e));
        }
    }
    let mut added_dirs: Vec<&PathBuf> = report.added_dirs.iter().collect();
    added_dirs.sort_by_key(|rel| rel.components().count());
    for rel in added_dirs {
        let dst = workspace.join(rel);
        if let Err(e) = fs::create_dir_all(&dst) {
            failures.push((rel.clone(), format!("cannot create directory: {e}")));
            continue;
        }
        let mode = dirs.get(rel).copied().unwrap_or(0o755);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(mode));
        }
        #[cfg(not(unix))]
        let _ = mode;
    }
    failures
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

/// Resolve a checkpoint's files to readable paths for display
/// (blob paths for files, workspace paths otherwise).
type PathResolver = Box<dyn Fn(&Path) -> PathBuf>;

fn checkpoint_resolver(root: &Path, workspace: &Path, label: &str) -> Result<PathResolver, String> {
    let key = workspace_key(workspace);
    let (id, meta) = find_meta(root, &key, label)
        .ok_or_else(|| format!("no checkpoint named {label} for this workspace"))?;
    let root = root.to_path_buf();
    let workspace = workspace.to_path_buf();
    if meta.kind == "delta" {
        let pre = delta_map(&root, &id);
        return Ok(Box::new(move |rel: &Path| match pre.get(rel) {
            Some(entry) if !entry.hash.is_empty() => blob_path(&root, &entry.hash),
            _ => workspace.join(rel),
        }));
    }
    let (files, _) = resolved_for(&root, &key, &id);
    Ok(Box::new(move |rel: &Path| match files.get(rel) {
        Some(entry) if !entry.hash.is_empty() => blob_path(&root, &entry.hash),
        _ => workspace.join(rel),
    }))
}

pub(crate) fn restore_at(
    root: &Path,
    workspace: &Path,
    label: &str,
    assume_yes: bool,
) -> Result<(), String> {
    let report = restore_core(root, workspace, label, assume_yes)?;
    let resolver = checkpoint_resolver(root, workspace, label)?;
    crate::ui::print_change_list_with(&report, &|rel| workspace.join(rel), &*resolver);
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
        let pre = delta_map(root, &id);
        return restore_delta(&meta, &pre, root, workspace);
    }
    let (files, dirs) = resolved_for(root, &key, &id);
    restore_manifest(&files, &dirs, root, workspace)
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
                let resolver = checkpoint_resolver(&root, &workspace, &label)?;
                let report = status_at(&root, &workspace, &label)?;
                Ok((label, resolver, report))
            });
            match result {
                Ok((label, resolver, report)) => {
                    if report.is_empty() {
                        println!("dene: no changes since checkpoint {label}");
                    } else {
                        crate::ui::print_change_list_with(&report, &*resolver, &|rel| {
                            workspace.join(rel)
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
        let pre = delta_map(&root, "dene-9-42-0");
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
            modified: vec![PathBuf::from("link.txt")],
            ..Default::default()
        };
        create_run_delta_at(&root, &ws, &report, "run-7", "dene-9-7-0").unwrap();
        let pre = delta_map(&root, "dene-9-7-0");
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
        // Destination replaced by an empty directory: the atomic
        // place replaces it wholesale.
        fs::remove_file(ws.join("sub")).unwrap();
        fs::create_dir_all(ws.join("sub/f.txt")).unwrap();
        restore_core(&root, &ws, "run-9", true).unwrap();
        assert_eq!(fs::read_to_string(ws.join("sub/f.txt")).unwrap(), "v1");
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
                }],
                ..Default::default()
            },
        )
        .unwrap();
        // Successor's manifest path blocked: rebasing it fails, and
        // eviction must stop rather than spin.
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
            let root =
                std::env::temp_dir().join(format!("dene-ckpt-unread-{}", std::process::id()));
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
        let err = write_manifest(&root, "dene-1-1-0", &Manifest::default()).unwrap_err();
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
            let root =
                std::env::temp_dir().join(format!("dene-ckpt-privdir-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let locked = root.join("locked");
            fs::create_dir_all(&locked).unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
            let err = ensure_private_dir(&locked.join("sub")).unwrap_err();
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
            let err = restore_core(&root, &ws, "base", true).unwrap_err();
            fs::set_permissions(ws.join("ro"), fs::Permissions::from_mode(0o755)).unwrap();
            assert!(err.contains("cannot delete"), "{err}");
            let _ = fs::remove_dir_all(&root);
        });
    }

    #[test]
    fn restore_apply_cannot_remove_nonempty_dir() {
        let root =
            std::env::temp_dir().join(format!("dene-ckpt-applyfail-b-{}", std::process::id()));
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
            let err = restore_core(&root, &ws, "base", true).unwrap_err();
            fs::set_permissions(ws.join("ro"), fs::Permissions::from_mode(0o755)).unwrap();
            assert!(err.contains("cannot create directory"), "{err}");
            let _ = fs::remove_dir_all(&root);
        });
    }

    #[test]
    fn restore_apply_deleted_dir_removed_wholesale() {
        let root =
            std::env::temp_dir().join(format!("dene-ckpt-applyfail-e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("ws");
        fs::create_dir_all(ws.join("tree/sub")).unwrap();
        fs::write(ws.join("tree/sub/f.txt"), "x").unwrap();
        let report = crate::diff_engine::DiffReport {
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
            let err = restore_core(&root, &ws, "base", true).unwrap_err();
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
        assert_eq!(materialize_blob(&root, &src), None);
        // A missing source cannot be hashed.
        assert_eq!(materialize_blob(&root, &root.join("missing")), None);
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
            assert_eq!(materialize_blob(&root, &src), None, "clone EACCES -> None");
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
}
