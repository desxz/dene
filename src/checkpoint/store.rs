//! Checkpoint store: private roots, content-addressed blobs, budget
//! eviction and garbage collection.

use super::manifest::{drop_full, load_manifest, remove_meta_files};
use super::*;

pub(crate) fn ensure_store() -> Result<PathBuf, String> {
    let workspaces = std::env::temp_dir().join("dene_workspaces");
    crate::backend::ensure_private_sandbox_root(&workspaces)
        .map_err(|e| format!("cannot create checkpoint store: {e}"))?;
    let root = workspaces.join("checkpoints");
    ensure_private_dir(&root)?;
    ensure_private_dir(&root.join("blobs"))?;
    Ok(root)
}

pub(super) fn ensure_private_dir(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(md) if md.is_dir() && !md.file_type().is_symlink() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if md.permissions().mode() & 0o777 != 0o700 {
                    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
                }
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
pub(super) fn blob_path(root: &Path, hash: &str) -> PathBuf {
    let shard = hash.get(..2).unwrap_or("invalid");
    root.join("blobs").join(shard).join(hash)
}

/// Content-address a file into the blob store (CoW clone, never a
/// byte copy). Returns the SHA-256 identity, None when the file
/// cannot be read or cloned.
pub(super) fn materialize_blob(
    root: &Path,
    src: &Path,
    shards: &mut HashSet<PathBuf>,
) -> Option<String> {
    let hash = crate::sha256::hash_file_hex(src)?;
    materialize_blob_with_hash(root, src, &hash, shards)
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// After a failed rename: on Windows a rename onto an existing
/// file fails, so an identical blob landed by a concurrent writer
/// still counts as captured (a non-file squatter is refused). On
/// unix the rename itself replaces atomically, so a failure here
/// means the capture genuinely failed.
#[cfg(windows)]
fn fallback_existing_blob(dst: &Path, hash: &str) -> Option<String> {
    fs::symlink_metadata(dst)
        .ok()
        .filter(|md| md.is_file())
        .map(|_| hash.to_string())
}

#[cfg(not(windows))]
fn fallback_existing_blob(_dst: &Path, _hash: &str) -> Option<String> {
    None
}

/// Clone `src` to the blob path for an already-known content hash
/// (capture probed the hash against the previous manifest entry).
/// The clone lands on a unique `.tmp-` name in the shard first and
/// is renamed into place: GC (which ignores `.tmp-` names) can
/// never delete an in-flight blob, and concurrent writers of the
/// same content rename identical bytes over each other harmlessly.
pub(super) fn materialize_blob_with_hash(
    root: &Path,
    src: &Path,
    hash: &str,
    shards: &mut HashSet<PathBuf>,
) -> Option<String> {
    let dst = blob_path(root, hash);
    let shard = dst.parent()?;
    ensure_shard(shard, shards).ok()?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let tmp = shard.join(format!(".tmp-{hash}-{}-{seq}", std::process::id()));
    if crate::backend::clone_one_file(src, &tmp).is_err() {
        let _ = fs::remove_file(&tmp);
        return None;
    }
    match fs::rename(&tmp, &dst) {
        Ok(()) => Some(hash.to_string()),
        Err(_) => {
            let _ = fs::remove_file(&tmp);
            fallback_existing_blob(&dst, hash)
        }
    }
}

/// Create a blob shard directory at most once per capture worker.
/// Per-file `create_dir_all` was one syscall in every captured
/// file's path; a 10k first checkpoint repeats the same 256 shards.
/// The 0700 store root already protects blobs, so blobs are not
/// chmodded read-only (another per-file syscall).
pub(super) fn ensure_shard(parent: &Path, shards: &mut HashSet<PathBuf>) -> std::io::Result<()> {
    if !shards.insert(parent.to_path_buf()) {
        return Ok(());
    }
    if let Err(e) = fs::create_dir_all(parent) {
        shards.remove(parent);
        return Err(e);
    }
    Ok(())
}

/// Blob files currently in the store (in-flight `.tmp-` clones
/// excluded: another process may be writing them).
pub(super) fn blob_files(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(root.join("blobs")) else {
        return Vec::new();
    };
    rd.filter_map(|e| e.ok())
        .filter(|e| e.file_name() != "packs")
        .filter_map(|e| fs::read_dir(e.path()).ok())
        .flat_map(|rd| rd.filter_map(|e| e.ok()))
        .filter(|e| !e.file_name().to_string_lossy().starts_with(".tmp-"))
        .map(|e| e.path())
        .collect()
}

pub(super) fn pack_files(root: &Path) -> Vec<PathBuf> {
    crate::checkpoint::pack::pack_files(root)
}

pub(super) fn blob_bytes(root: &Path) -> u64 {
    let files: Vec<PathBuf> = blob_files(root)
        .into_iter()
        .chain(pack_files(root))
        .collect();
    if files.len() <= 256 {
        return files
            .iter()
            .filter_map(|path| fs::metadata(path).ok())
            .map(|md| md.len())
            .sum();
    }
    let workers = files.len().div_ceil(256).clamp(1, 8);
    let parts = crate::parallel::map_chunks(&files, workers, |part| {
        part.iter()
            .filter_map(|path| fs::metadata(path).ok())
            .map(|md| md.len())
            .sum::<u64>()
    });
    parts.iter().sum()
}

/// Delete blobs no manifest references (superseded contents whose
/// checkpoints were dropped). Referenced-by-any-upsert is the safe
/// approximation: a blob only becomes unreachable once every
/// manifest that ever upserted it is gone.
pub(super) fn gc_blobs(root: &Path) {
    let mut reachable: HashSet<String> = HashSet::new();
    let mut reachable_packs: HashSet<u64> = HashSet::new();
    for (id, _) in read_metas(root) {
        // Fail-safe: an unreadable manifest might reference any
        // blob, so collecting with partial reachability could
        // delete blobs a checkpoint still needs. Delete nothing.
        let manifest = match load_manifest(root, &id) {
            Ok(manifest) => manifest,
            Err(_) => return,
        };
        for entry in manifest.upserts {
            if !entry.hash.is_empty() {
                reachable.insert(entry.hash);
            }
            if entry.pack != 0 {
                reachable_packs.insert(entry.pack);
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
    for path in pack_files(root) {
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| u64::from_str_radix(s, 16).ok());
        if !id.is_some_and(|id| reachable_packs.contains(&id)) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Run `gc_blobs` at most once per interval, tracked by a marker
/// in the store root. Automatic pruning can fire on every turn; a
/// full manifest scan each time would tax the hook path, while
/// explicit drops and budget eviction always collect immediately.
pub(super) fn gc_throttled(root: &Path, min_interval: std::time::Duration) {
    gc_throttled_at(root, min_interval, now_secs());
}

pub(super) fn gc_throttled_at(root: &Path, min_interval: std::time::Duration, now: u64) {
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

/// Evict oldest automatic checkpoints (run/turn origins) until the
/// blob store fits the budget, garbage-collecting unreachable blobs
/// after each drop. Manual checkpoints are never evicted; with
/// nothing left to evict this stops.
pub(super) fn evict_to_budget(root: &Path, budget: u64) {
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
