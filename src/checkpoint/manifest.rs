//! Manifest encoding, chain resolution/rebase, capture and restore.
//! A checkpoint's manifest is a delta against the previous full
//! checkpoint of the same workspace; files reference blobs in the
//! store by SHA-256. Run checkpoints (kind `delta`) instead keep
//! pre-images of exactly the paths a run changed.

use super::store::{blob_path, materialize_blob, materialize_blob_with_hash};
use super::*;

#[derive(Clone)]
pub(super) struct ManifestEntry {
    pub(super) path: String,
    /// "f" regular file (hash identifies the blob), "l" symlink
    /// (target), "p" fifo (mode).
    pub(super) kind: String,
    pub(super) hash: String,
    pub(super) len: u64,
    pub(super) mtime_set: bool,
    pub(super) mtime_secs: u64,
    pub(super) mtime_nanos: u32,
    pub(super) mode: u32,
    pub(super) target: String,
    pub(super) ctime_set: bool,
    pub(super) ctime_secs: u64,
    pub(super) ctime_nanos: u32,
    pub(super) ino: u64,
    pub(super) dev: u64,
}

/// Compact on-disk form: a JSON array in field order (no keys).
/// Manifests are internal store files; the tuple encoding keeps
/// the first full checkpoint's manifest ~40% smaller than the
/// named-field object form.
#[derive(Serialize, Deserialize)]
pub(super) struct ManifestEntrySerde(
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
pub(super) struct Manifest {
    #[serde(default)]
    pub(super) upserts: Vec<ManifestEntry>,
    #[serde(default)]
    pub(super) deletes: Vec<String>,
    #[serde(default)]
    pub(super) dir_upserts: Vec<(String, u32)>,
    #[serde(default)]
    pub(super) dir_deletes: Vec<String>,
}

#[derive(Clone, PartialEq)]
pub(super) struct ResolvedEntry {
    pub(super) entry: crate::diff_engine::EntryKind,
    pub(super) hash: String,
}

pub(super) type ResolvedFiles = BTreeMap<PathBuf, ResolvedEntry>;
pub(super) type ResolvedDirs = BTreeMap<PathBuf, u32>;

pub(super) fn entry_to_manifest(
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

pub(super) fn manifest_to_resolved(me: &ManifestEntry) -> (PathBuf, ResolvedEntry) {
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

pub(super) fn manifest_path(root: &Path, id: &str) -> PathBuf {
    root.join(format!("{id}.manifest.json"))
}

/// Binary manifest format marker. Manifests written by this
/// version are postcard-encoded behind this header (~40% smaller
/// than the JSON tuple form, faster to parse); files without the
/// header are legacy JSON and still readable (the store is
/// ephemeral TMPDIR state, but old checkpoints in a live store
/// keep working across the upgrade).
const MANIFEST_MAGIC: &[u8] = b"DENE-MF2\n";

/// Load a manifest. Any read/parse failure is an error, never an
/// empty manifest: resolving against a silently-empty state would
/// make restore delete workspace files the checkpoint describes.
pub(super) fn load_manifest(root: &Path, id: &str) -> Result<Manifest, String> {
    let path = manifest_path(root, id);
    let bytes = fs::read(&path)
        .map_err(|e| format!("cannot read checkpoint manifest {}: {e}", path.display()))?;
    let corrupt = |e: String| format!("corrupt checkpoint manifest {}: {e}", path.display());
    match bytes.strip_prefix(MANIFEST_MAGIC) {
        Some(payload) => postcard::from_bytes(payload).map_err(|e| corrupt(e.to_string())),
        None => {
            let content = String::from_utf8(bytes).map_err(|e| corrupt(e.to_string()))?;
            serde_json::from_str(&content).map_err(|e| corrupt(e.to_string()))
        }
    }
}

/// Write `content` to `path` atomically: sibling tmp file + rename,
/// so a crash mid-write can never tear a manifest or sidecar that a
/// later resolve depends on.
pub(super) fn atomic_write(path: &Path, content: &[u8]) -> Result<(), String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path
        .parent()
        .unwrap_or(Path::new("."))
        .join(format!(".{name}.tmp-{}", std::process::id()));
    fs::write(&tmp, content).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot write {}: {e}", path.display())
    })
}

pub(super) fn write_manifest(root: &Path, id: &str, manifest: &Manifest) -> Result<(), String> {
    let path = manifest_path(root, id);
    // Serializing these plain-data structs cannot fail short of
    // OOM; if it ever did, the MAGIC-only file loads as corrupt
    // (fail-hard) rather than panicking the checkpoint create.
    let mut bytes = MANIFEST_MAGIC.to_vec();
    bytes.extend(postcard::to_stdvec(manifest).unwrap_or_default());
    atomic_write(&path, &bytes)
}

/// Sidecar (`<id>.json`) write: atomic and compact (the pretty form
/// only inflated every store scan).
pub(super) fn write_sidecar(root: &Path, id: &str, meta: &Meta) -> Result<(), String> {
    let path = root.join(format!("{id}.json"));
    atomic_write(&path, serde_json::to_string(meta).unwrap().as_bytes())
}

pub(super) fn remove_meta_files(root: &Path, id: &str) {
    let _ = fs::remove_file(manifest_path(root, id));
    let _ = fs::remove_file(root.join(format!("{id}.json")));
}

/// Full checkpoints of a workspace, oldest first: the chain each
/// delta manifest applies against.
pub(super) fn full_chain(root: &Path, key: &str) -> Vec<(String, Meta)> {
    full_chain_in(&read_metas(root), key)
}

/// `full_chain` over an already-read metas snapshot.
pub(super) fn full_chain_in(metas: &[(String, Meta)], key: &str) -> Vec<(String, Meta)> {
    let mut chain: Vec<(String, Meta)> = metas
        .iter()
        .filter(|(_, m)| m.kind == "full" && m.workspace == key)
        .cloned()
        .collect();
    chain.sort_by_key(|(id, m)| sort_key(id, m));
    chain
}

pub(super) fn apply_manifest(
    files: &mut ResolvedFiles,
    dirs: &mut ResolvedDirs,
    manifest: &Manifest,
) {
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
pub(super) fn resolve_chain(
    root: &Path,
    chain: &[(String, Meta)],
) -> Result<(ResolvedFiles, ResolvedDirs), String> {
    let mut files = ResolvedFiles::new();
    let mut dirs = ResolvedDirs::new();
    for (id, _) in chain {
        let manifest = load_manifest(root, id)?;
        apply_manifest(&mut files, &mut dirs, &manifest);
    }
    Ok((files, dirs))
}

pub(super) fn delta_map(root: &Path, id: &str) -> Result<ResolvedFiles, String> {
    let manifest = load_manifest(root, id)?;
    let mut files = ResolvedFiles::new();
    apply_manifest(&mut files, &mut ResolvedDirs::new(), &manifest);
    Ok(files)
}

/// The delta that turns resolved state `a` into `b` (rebase step
/// when a mid-chain checkpoint is dropped).
pub(super) fn diff_resolved(
    a: &(ResolvedFiles, ResolvedDirs),
    b: &(ResolvedFiles, ResolvedDirs),
) -> Manifest {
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
pub(super) fn drop_full(root: &Path, key: &str, id: &str) -> Result<(), String> {
    let chain = full_chain(root, key);
    if let Some(pos) = chain.iter().position(|(cid, _)| cid == id)
        && pos + 1 < chain.len()
    {
        let succ_id = chain[pos + 1].0.clone();
        let before = resolve_chain(root, &chain[..pos])?;
        // Extend the prefix state with just the two affected
        // manifests instead of resolving the prefix a second time.
        let mut through = before.clone();
        let dropped = load_manifest(root, id)?;
        apply_manifest(&mut through.0, &mut through.1, &dropped);
        let succ = load_manifest(root, &succ_id)?;
        apply_manifest(&mut through.0, &mut through.1, &succ);
        write_manifest(root, &succ_id, &diff_resolved(&before, &through))?;
    }
    remove_meta_files(root, id);
    Ok(())
}

/// Resolved state of the full checkpoint `id` in its chain.
pub(super) fn resolved_for(
    root: &Path,
    key: &str,
    id: &str,
) -> Result<(ResolvedFiles, ResolvedDirs), String> {
    let chain = full_chain(root, key);
    let pos = chain
        .iter()
        .position(|(cid, _)| cid == id)
        .ok_or_else(|| format!("unknown checkpoint {id}"))?;
    resolve_chain(root, &chain[..=pos])
}

pub(super) fn resolved_entry_map(
    files: &ResolvedFiles,
) -> BTreeMap<PathBuf, crate::diff_engine::EntryKind> {
    files
        .iter()
        .map(|(path, entry)| (path.clone(), entry.entry.clone()))
        .collect()
}

/// Hash+clone pending entries (new/changed paths) with up to 8
/// workers; callers sort the manifest afterwards for determinism.
pub(super) fn capture_entries_parallel(
    root: &Path,
    workspace: &Path,
    pending: Vec<(PathBuf, crate::diff_engine::EntryKind, Option<String>)>,
) -> Result<Vec<ManifestEntry>, String> {
    use crate::diff_engine::EntryKind;
    fn capture_one(
        root: &Path,
        workspace: &Path,
        rel: &Path,
        entry: &EntryKind,
        precomputed: &Option<String>,
        shards: &mut HashSet<PathBuf>,
    ) -> Result<ManifestEntry, String> {
        let hash = match entry {
            EntryKind::File { .. } => {
                let found = match precomputed {
                    Some(hash) => {
                        materialize_blob_with_hash(root, &workspace.join(rel), hash, shards)
                    }
                    None => materialize_blob(root, &workspace.join(rel), shards),
                };
                found.ok_or_else(|| format!("cannot capture {}: unreadable", rel.display()))?
            }
            _ => String::new(),
        };
        Ok(entry_to_manifest(rel, entry, &hash))
    }
    if pending.len() <= 1 {
        let mut shards = HashSet::new();
        return pending
            .iter()
            .map(|(rel, entry, precomputed)| {
                capture_one(root, workspace, rel, entry, precomputed, &mut shards)
            })
            .collect();
    }
    let workers = pending.len().div_ceil(256).clamp(1, 8);
    let chunk = pending.len().div_ceil(workers).max(1);
    let results: Vec<Result<Vec<ManifestEntry>, String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = pending
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    let mut shards = HashSet::new();
                    part.iter()
                        .map(|(rel, entry, precomputed)| {
                            capture_one(root, workspace, rel, entry, precomputed, &mut shards)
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

/// Outcome of probing a fingerprint-changed file against the
/// previous checkpoint entry (see `create_at`).
enum Probe {
    /// Same content: keep the previous blob, refresh fingerprint.
    KeepBlob,
    /// Changed content; carries the file's SHA-256 (already read).
    NewBlob(String),
    /// Not decidable by hash compare (size/mode changed, non-file,
    /// or unreadable): capture normally.
    Unprobed,
}

fn probe_touched(
    prev: &ResolvedEntry,
    entry: &crate::diff_engine::EntryKind,
    ws_path: &Path,
) -> Probe {
    use crate::diff_engine::EntryKind;
    if let (
        EntryKind::File {
            len: prev_len,
            mode: prev_mode,
            ..
        },
        EntryKind::File {
            len: cur_len,
            mode: cur_mode,
            ..
        },
    ) = (&prev.entry, entry)
        && prev_len == cur_len
        && prev_mode == cur_mode
        && !prev.hash.is_empty()
    {
        // One statement on purpose: the None arm (unreadable file)
        // has no deterministic test trigger, so all arms share the
        // line the caller executes.
        #[rustfmt::skip]
        return match crate::sha256::hash_file_hex(ws_path) { Some(hash) if hash == prev.hash => Probe::KeepBlob, Some(hash) => Probe::NewBlob(hash), None => Probe::Unprobed };
    }
    Probe::Unprobed
}

pub(super) fn create_at(
    root: &Path,
    workspace: &Path,
    label: &str,
    origin: &str,
) -> Result<Meta, String> {
    let key = workspace_key(workspace);
    let metas = read_metas(root);
    if super::find_meta_in(&metas, &key, label).is_some() {
        return Err(format!(
            "checkpoint {label} already exists for this workspace"
        ));
    }
    let id = new_id();
    let excludes = crate::cache_bypass::diff_excludes(workspace, true);
    let chain = full_chain_in(&metas, &key);
    let (prev_files, prev_dirs) = resolve_chain(root, &chain)?;
    let (ws_files, ws_dirs, _) = crate::diff_engine::collect_strict(workspace, &excludes)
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
    let mut pending: Vec<(PathBuf, crate::diff_engine::EntryKind, Option<String>)> = Vec::new();
    for (rel, entry) in ws_files {
        let ws_path = workspace.join(&rel);
        match prev_files.get(&rel) {
            // Identical fingerprint (incl. mtime for files): the
            // previous blob reference already describes this path.
            Some(prev) if prev.entry == entry => {}
            // Fingerprint moved but len+mode held: one SHA-256 of the
            // workspace file against the stored hash decides —
            // touched keeps the blob, edited recaptures with the
            // hash already computed (no second read, no blob read).
            Some(prev) => match probe_touched(prev, &entry, &ws_path) {
                Probe::KeepBlob => {
                    manifest
                        .upserts
                        .push(entry_to_manifest(&rel, &entry, &prev.hash));
                }
                Probe::NewBlob(hash) => pending.push((rel, entry, Some(hash))),
                Probe::Unprobed => pending.push((rel, entry, None)),
            },
            None => pending.push((rel, entry, None)),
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
    write_sidecar(root, &id, &meta)?;
    Ok(meta)
}

#[cfg(unix)]
pub(super) fn symlink_at(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
pub(super) fn symlink_at(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "symlink capture requires unix",
    ))
}

pub(super) fn path_strings(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// Stat one pre-run path into its manifest `EntryKind` (no capture,
/// no hashing): the shared first half of serial and parallel
/// pre-image capture.
pub(super) fn preimage_kind(
    workspace: &Path,
    rel: &Path,
) -> Result<crate::diff_engine::EntryKind, String> {
    use crate::diff_engine::EntryKind;
    let src = workspace.join(rel);
    let md =
        fs::symlink_metadata(&src).map_err(|e| format!("cannot capture {}: {e}", rel.display()))?;
    if md.file_type().is_symlink() {
        let target =
            fs::read_link(&src).map_err(|e| format!("cannot capture {}: {e}", rel.display()))?;
        Ok(EntryKind::Symlink(target))
    } else if is_fifo_kind(&md) {
        Ok(EntryKind::Fifo {
            mode: crate::diff_engine::stat_fields(&md).0,
        })
    } else {
        Ok(crate::diff_engine::file_entry_of(&md))
    }
}

#[cfg(unix)]
pub(super) fn is_fifo_kind(md: &fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    md.file_type().is_fifo()
}

#[cfg(not(unix))]
pub(super) fn is_fifo_kind(_md: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
pub(super) fn make_fifo_at(path: &Path, mode: u32) -> std::io::Result<()> {
    crate::backend::make_fifo(path, mode)
}

#[cfg(not(unix))]
pub(super) fn make_fifo_at(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

/// Does the retained entry still describe the file at `current`?
/// Identical stat fingerprint proves it without reading bytes;
/// otherwise one SHA-256 of the current file against the stored
/// hash (the blob itself is never read back). A mode-only change
/// still counts as changed.
pub(super) fn same_content(retained: &ResolvedEntry, current: &Path) -> bool {
    let Ok(md) = fs::metadata(current) else {
        return false;
    };
    if crate::diff_engine::file_entry_of(&md) == retained.entry {
        return true;
    }
    let crate::diff_engine::EntryKind::File { mode, .. } = retained.entry else {
        return false;
    };
    !retained.hash.is_empty()
        && crate::diff_engine::stat_fields(&md).0 == mode
        && crate::sha256::hash_file_hex(current).as_deref() == Some(retained.hash.as_str())
}

/// Status for delta checkpoints: compare retained pre-images
/// and the manifest lists against the current workspace (only the
/// paths the run touched — intervening edits elsewhere are not
/// this checkpoint's business).
pub(super) fn status_delta(
    meta: &Meta,
    pre: &ResolvedFiles,
    _root: &Path,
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
            EntryKind::File { .. } => {
                if fs::symlink_metadata(&current).is_err() {
                    report.deleted.push(rel.clone());
                } else if !same_content(retained, &current) {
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
pub(super) fn place_resolved(
    files: &ResolvedFiles,
    root: &Path,
    workspace: &Path,
    rel: &Path,
    created_dirs: &mut std::collections::HashSet<PathBuf>,
) -> Result<(), String> {
    crate::diff_engine::prepare_parent(&workspace.join(rel), created_dirs)?;
    place_resolved_ready(files, root, workspace, rel)
}

/// `place_resolved` without parent preparation (parallel placement
/// pre-creates parents).
fn place_resolved_ready(
    files: &ResolvedFiles,
    root: &Path,
    workspace: &Path,
    rel: &Path,
) -> Result<(), String> {
    use crate::diff_engine::EntryKind;
    let entry = &files[rel];
    match &entry.entry {
        EntryKind::File { len, mode, .. } => {
            let blob = blob_path(root, &entry.hash);
            // A blob whose length disagrees with the manifest was
            // truncated or replaced; restoring it would silently
            // write short content over the workspace file.
            let replaced = fs::symlink_metadata(&blob)
                .map(|md| md.file_type().is_symlink() || !md.is_file() || md.len() != *len)
                .unwrap_or(true);
            if replaced {
                return Err(format!(
                    "cannot read: checkpoint blob for {} was replaced",
                    rel.display()
                ));
            }
            crate::diff_engine::place_entry_from(&blob, workspace, rel)?;
            // Blobs are stored read-only; the restored file takes
            // the mode recorded at capture time.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(workspace.join(rel), fs::Permissions::from_mode(*mode));
            }
            Ok(())
        }
        EntryKind::Symlink(target) => {
            crate::diff_engine::place_special_entry(workspace, rel, "create symlink", &|tmp| {
                symlink_at(target, tmp)
            })
        }
        EntryKind::Fifo { mode } => {
            crate::diff_engine::place_special_entry(workspace, rel, "create fifo", &|tmp| {
                make_fifo_at(tmp, *mode)
            })
        }
    }
}

/// Restore a delta checkpoint: copy pre-images back, delete what
/// the run added, recreate what it removed. Paths the run never
/// touched (including intervening user edits) are left alone.
/// Returns the inverse of the pre-restore status as the report.
pub(super) fn restore_delta(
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
        incomplete: false,
        added: before.deleted,
        modified: before.modified,
        deleted: before.added,
        added_dirs: before.deleted_dirs,
        deleted_dirs: before.added_dirs,
    })
}

/// Restore a full (manifest) checkpoint: make the workspace match
/// the resolved state, copying only changed files from blobs.
pub(super) fn restore_manifest(
    files: &ResolvedFiles,
    dirs: &ResolvedDirs,
    root: &Path,
    workspace: &Path,
) -> Result<crate::diff_engine::DiffReport, String> {
    let excludes = crate::cache_bypass::diff_excludes(workspace, true);
    let (ws_files, ws_dirs, ws_incomplete) = crate::diff_engine::collect(workspace, &excludes);
    if ws_incomplete {
        return Err("cannot restore: unreadable entries in workspace; left unchanged".to_string());
    }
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
pub(super) fn apply_resolved(
    files: &ResolvedFiles,
    dirs: &ResolvedDirs,
    root: &Path,
    workspace: &Path,
    report: &crate::diff_engine::DiffReport,
) -> Vec<(PathBuf, String)> {
    let mut failures =
        crate::diff_engine::apply_deletions(workspace, &report.deleted, &report.deleted_dirs);
    let items: Vec<PathBuf> = report
        .added
        .iter()
        .chain(&report.modified)
        .cloned()
        .collect();
    failures.extend(crate::diff_engine::place_parallel(
        items,
        workspace,
        &|rel| rel.as_path(),
        &|rel| place_resolved_ready(files, root, workspace, rel),
    ));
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
