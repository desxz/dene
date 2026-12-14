use std::collections::BTreeMap;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Default)]
pub struct DiffReport {
    pub added: Vec<PathBuf>,
    pub modified: Vec<PathBuf>,
    pub deleted: Vec<PathBuf>,
    pub added_dirs: Vec<PathBuf>,
    pub deleted_dirs: Vec<PathBuf>,
    /// A lenient walk could not read part of a tree, so the report
    /// may be missing entries. Applying it could delete real files
    /// that were merely unreadable; `apply_diff` refuses instead.
    pub incomplete: bool,
}

impl DiffReport {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.modified.is_empty()
            && self.deleted.is_empty()
            && self.added_dirs.is_empty()
            && self.deleted_dirs.is_empty()
    }
    pub fn to_json(&self) -> serde_json::Value {
        let list = |v: &[PathBuf]| {
            serde_json::Value::Array(
                v.iter()
                    .map(|p| serde_json::Value::String(p.to_string_lossy().into_owned()))
                    .collect(),
            )
        };
        serde_json::json!({
            "added": list(&self.added),
            "modified": list(&self.modified),
            "deleted": list(&self.deleted),
            "added_dirs": list(&self.added_dirs),
            "deleted_dirs": list(&self.deleted_dirs),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum EntryKind {
    File {
        len: u64,
        mtime: Option<SystemTime>,
        mode: u32,
        /// Metadata-change time and identity (git index stat data):
        /// part of the capture fingerprint so a same-mtime content
        /// replacement (cp -p, tar, touch -d) cannot masquerade as
        /// unchanged. Diff equality (entry_eq_shallow) ignores these.
        ctime: Option<SystemTime>,
        ino: u64,
        dev: u64,
    },
    Symlink(PathBuf),
    Fifo {
        mode: u32,
    },
}

/// A collected tree snapshot: (files, dir modes by relative path,
/// incomplete). `incomplete` is set when a lenient walk had to skip
/// unreadable entries; strict walks always error instead.
pub(crate) type Collected = (BTreeMap<PathBuf, EntryKind>, BTreeMap<PathBuf, u32>, bool);

/// A readable content location: a real file or a record in a packed
/// checkpoint blob file.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FileRef {
    Path(PathBuf),
    Packed {
        path: PathBuf,
        offset: u64,
        len: u64,
    },
}

pub(crate) fn cap_ok<T>(r: std::io::Result<T>, what: &str, path: &Path) -> Result<T, String> {
    match r {
        Ok(v) => Ok(v),
        Err(e) => Err(format!("cannot {what} {}: {e}", path.display())),
    }
}

/// One `read_dir` iterator item under strict/lenient rules: strict
/// turns IO errors into `Err`; lenient records `incomplete` and
/// skips the item (a skipped entry must never look like a deletion
/// downstream, so callers must not apply an incomplete diff).
fn entry_or_flag<T>(
    item: Result<T, std::io::Error>,
    strict: bool,
    incomplete: &mut bool,
    what: &str,
    path: &Path,
) -> Result<Option<T>, String> {
    match item {
        Ok(v) => Ok(Some(v)),
        Err(e) if strict => Err(format!("cannot {what} {}: {e}", path.display())),
        Err(_) => {
            *incomplete = true;
            Ok(None)
        }
    }
}

/// (mode, ctime, ino, dev) fingerprint fields from metadata.
/// Single source of truth so collect, the snapshot scan index,
/// and checkpoint capture always agree on fingerprint values.
pub(crate) fn stat_fields(md: &fs::Metadata) -> (u32, Option<SystemTime>, u64, u64) {
    #[cfg(not(unix))]
    let _ = md;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        (
            md.permissions().mode(),
            Some(
                std::time::UNIX_EPOCH
                    + std::time::Duration::new(md.ctime() as u64, md.ctime_nsec() as u32),
            ),
            md.ino(),
            md.dev(),
        )
    }
    #[cfg(not(unix))]
    {
        (0, None, 0, 0)
    }
}

/// The `EntryKind::File` a metadata snapshot describes: the single
/// construction used by collect and checkpoint fingerprint checks.
pub(crate) fn file_entry_of(md: &fs::Metadata) -> EntryKind {
    let (mode, ctime, ino, dev) = stat_fields(md);
    EntryKind::File {
        len: md.len(),
        mtime: md.modified().ok(),
        mode,
        ctime,
        ino,
        dev,
    }
}

/// Permission bits of a file entry, `None` for other kinds.
/// macOS-only: the sole caller is the snapshot plan's perms lookup.
#[cfg(target_os = "macos")]
pub(crate) fn file_mode(entry: &EntryKind) -> Option<u32> {
    match entry {
        EntryKind::File { mode, .. } => Some(*mode),
        _ => None,
    }
}

pub(crate) fn collect(root: &Path, excludes: &[PathBuf]) -> Collected {
    collect_impl(root, excludes, false).unwrap_or_default()
}

/// Strict collect for checkpoint capture: any unreadable directory
/// or entry is an error (a checkpoint must never silently omit
/// files the way the lenient diff collect does).
pub(crate) fn collect_strict(root: &Path, excludes: &[PathBuf]) -> Result<Collected, String> {
    collect_impl(root, excludes, true)
}

fn collect_impl(root: &Path, excludes: &[PathBuf], strict: bool) -> Result<Collected, String> {
    let matcher = crate::cache_bypass::ExcludeMatcher::new(excludes);
    let rd = if strict {
        Some(cap_ok(fs::read_dir(root), "read", root)?)
    } else {
        fs::read_dir(root).ok()
    };
    let Some(rd) = rd else {
        return Ok((BTreeMap::new(), BTreeMap::new(), !strict));
    };
    let mut incomplete = false;
    let mut entries: Vec<fs::DirEntry> = Vec::new();
    for item in rd {
        entries.extend(entry_or_flag(item, strict, &mut incomplete, "list", root)?);
    }
    if entries.len() <= 1 {
        let mut out = (BTreeMap::new(), BTreeMap::new(), incomplete);
        collect_into(root, Path::new(""), &matcher, &mut out, strict)?;
        return Ok(out);
    }
    // Parallel top-level walk: non-directory entries are handled
    // inline; each top-level directory subtree is collected by a
    // worker (at most 8 threads) into its own maps, then merged.
    // Relative paths are disjoint across subtrees, so merging is
    // a plain extend and results are identical to the serial walk.
    let mut out = (BTreeMap::new(), BTreeMap::new(), incomplete);
    let mut dir_tasks: Vec<(PathBuf, PathBuf)> = Vec::new();
    for entry in &entries {
        let rel = PathBuf::from(entry.file_name());
        if matcher.is_excluded(&rel) {
            continue;
        }
        let ft = if strict {
            Some(cap_ok(entry.file_type(), "stat", &entry.path())?)
        } else {
            entry.file_type().ok()
        };
        out.2 |= ft.is_none() && !strict;
        let Some(ft) = ft else { continue };
        if ft.is_dir() {
            let (mode, ok) = dir_mode_of(entry, strict)?;
            out.2 |= !ok;
            out.1.insert(rel.clone(), mode);
            dir_tasks.push((rel, entry.path()));
        } else {
            collect_one(entry, rel, &matcher, &mut out, strict)?;
        }
    }
    if dir_tasks.len() <= 1 {
        for (rel, dir) in &dir_tasks {
            collect_into(dir, rel, &matcher, &mut out, strict)?;
        }
        return Ok(out);
    }
    let results = crate::parallel::map_chunks(&dir_tasks, 8, |group| {
        let mut local = (BTreeMap::new(), BTreeMap::new(), false);
        for (rel, dir) in group {
            collect_into(dir, rel, &matcher, &mut local, strict)?;
        }
        Ok::<Collected, String>(local)
    });
    for result in results {
        let local = result?;
        out.2 |= local.2;
        out.0.extend(local.0);
        out.1.extend(local.1);
    }
    Ok(out)
}

/// Directory mode plus whether it could be read: a lenient walk
/// that cannot stat a dir falls back to mode 0 but reports `false`
/// so the caller can flag the collect incomplete.
fn dir_mode_of(entry: &fs::DirEntry, strict: bool) -> Result<(u32, bool), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if strict {
            cap_ok(entry.metadata(), "stat", &entry.path())
                .map(|md| (md.permissions().mode(), true))
        } else {
            let md = entry.metadata();
            let ok = md.is_ok();
            Ok((md.map(|md| md.permissions().mode()).unwrap_or(0), ok))
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (entry, strict);
        Ok((0, true))
    }
}

fn collect_into(
    dir: &Path,
    rel_base: &Path,
    matcher: &crate::cache_bypass::ExcludeMatcher,
    out: &mut Collected,
    strict: bool,
) -> Result<(), String> {
    let rd = if strict {
        Some(cap_ok(fs::read_dir(dir), "read", dir)?)
    } else {
        fs::read_dir(dir).ok()
    };
    let Some(rd) = rd else {
        out.2 |= !strict;
        return Ok(());
    };
    let mut entries: Vec<fs::DirEntry> = Vec::new();
    for item in rd {
        entries.extend(entry_or_flag(item, strict, &mut out.2, "list", dir)?);
    }
    for entry in &entries {
        let rel = rel_base.join(entry.file_name());
        if matcher.is_excluded(&rel) {
            continue;
        }
        collect_one(entry, rel, matcher, out, strict)?;
    }
    Ok(())
}

fn collect_one(
    entry: &fs::DirEntry,
    rel: PathBuf,
    matcher: &crate::cache_bypass::ExcludeMatcher,
    out: &mut Collected,
    strict: bool,
) -> Result<(), String> {
    let ft = if strict {
        Some(cap_ok(entry.file_type(), "stat", &entry.path())?)
    } else {
        entry.file_type().ok()
    };
    out.2 |= ft.is_none() && !strict;
    let Some(ft) = ft else { return Ok(()) };
    if ft.is_symlink() {
        let target = if strict {
            Some(cap_ok(
                fs::read_link(entry.path()),
                "read link",
                &entry.path(),
            )?)
        } else {
            fs::read_link(entry.path()).ok()
        };
        out.2 |= target.is_none() && !strict;
        out.0.extend(target.map(|t| (rel, EntryKind::Symlink(t))));
        return Ok(());
    }
    if ft.is_dir() {
        let (mode, ok) = dir_mode_of(entry, strict)?;
        out.2 |= !ok;
        out.1.insert(rel.clone(), mode);
        collect_into(&entry.path(), &rel, matcher, out, strict)?;
        return Ok(());
    }
    #[cfg(unix)]
    use std::os::unix::fs::FileTypeExt as _;
    #[cfg(unix)]
    if ft.is_fifo() {
        use std::os::unix::fs::PermissionsExt;
        let mode = if strict {
            cap_ok(entry.metadata(), "stat", &entry.path())?
                .permissions()
                .mode()
        } else {
            let md = entry.metadata();
            out.2 |= md.is_err();
            md.map(|md| md.permissions().mode()).unwrap_or(0)
        };
        out.0.insert(rel, EntryKind::Fifo { mode });
        return Ok(());
    }
    if !ft.is_file() {
        return Ok(());
    }
    let md = if strict {
        Some(cap_ok(entry.metadata(), "stat", &entry.path())?)
    } else {
        entry.metadata().ok()
    };
    out.2 |= md.is_none() && !strict;
    let Some(md) = md else { return Ok(()) };
    out.0.insert(rel, file_entry_of(&md));
    Ok(())
}

/// Byte-wise equality with early exit: stops at the first differing
/// chunk instead of reading both files to completion (the common
/// case for same-size different content). Any IO error counts as
/// "changed", which is the safe direction for a diff.
pub(crate) fn files_equal(a_path: &Path, b_path: &Path) -> bool {
    let (fa, fb) = (fs::File::open(a_path), fs::File::open(b_path));
    let (Ok(mut fa), Ok(mut fb)) = (fa, fb) else {
        return false;
    };
    let mut bufa = [0u8; 65536];
    let mut bufb = [0u8; 65536];
    loop {
        match (fa.read(&mut bufa), fb.read(&mut bufb)) {
            (Ok(0), Ok(0)) => return true,
            (Ok(na), Ok(nb)) if na == nb && bufa[..na] == bufb[..nb] => {}
            _ => return false,
        }
    }
}

/// Probe the modified tree's filesystem timestamp resolution: write a
/// probe file, set its mtime 1ns ahead, read it back. On filesystems
/// with coarse timestamps (FAT, some network/overlay setups) two
/// different writes can land on the same stored mtime, so mtime
/// equality must not be trusted there. Probe failure also means
/// "do not trust" — hashing is always the safe fallback.
pub(crate) fn mtime_trusted(root: &Path) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    // The answer is a property of the filesystem at `root`, stable
    // for the process lifetime: probe once per root per process
    // (hammer resets and status/restore would otherwise pay 8
    // writes + 8 stats + 8 unlinks on every call).
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = root.to_path_buf();
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&hit) = guard.get(&key) {
            return hit;
        }
    }
    let result = probe_mtime(root).unwrap_or(false);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(key, result);
    result
}

fn probe_mtime(root: &Path) -> Option<bool> {
    // Measure with real, back-to-back writes (no metadata calls in
    // between): some filesystems stamp writes from a coarse cached
    // clock (identical tv_nsec for writes microseconds apart) while
    // slower probe loops straddle tick boundaries and look precise.
    // Eight fast writes must land on eight distinct mtimes. Probe
    // files are always removed, even on failure: they live in the
    // user's workspace root and must never be left behind.
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut complete = true;
    for i in 0..8 {
        let path = root.join(format!(".dene-probe-{}-{i}", std::process::id()));
        complete &= fs::write(&path, b"x").is_ok();
        paths.push(path);
    }
    let mut seen: Vec<SystemTime> = Vec::new();
    for path in &paths {
        match fs::metadata(path).ok().and_then(|md| md.modified().ok()) {
            Some(t) => seen.push(t),
            None => complete = false,
        }
    }
    for path in &paths {
        let _ = fs::remove_file(path);
    }
    if !complete {
        return None;
    }
    seen.sort();
    seen.dedup();
    Some(seen.len() == 8)
}

/// Shallow entry equality: decides without reading file bytes when
/// it can. `None` means "both files, same len+mode, fingerprint not
/// trusted — the caller must compare bytes (`files_equal`)".
pub(crate) fn entry_eq_shallow(
    a: &EntryKind,
    b: &EntryKind,
    trust_mtime: bool,
    strict_fp: bool,
) -> Option<bool> {
    match (a, b) {
        (EntryKind::Symlink(x), EntryKind::Symlink(y)) => Some(x == y),
        (EntryKind::Fifo { mode: a }, EntryKind::Fifo { mode: b }) => Some(a == b),
        (
            EntryKind::File {
                len: la,
                mtime: ma,
                mode: oa,
                ctime: ca,
                ino: ia,
                dev: da,
            },
            EntryKind::File {
                len: lb,
                mtime: mb,
                mode: ob,
                ctime: cb,
                ino: ib,
                dev: db,
            },
        ) => {
            if la != lb || oa != ob {
                return Some(false);
            }
            // With strict_fp (manifest comparisons against the same
            // workspace files), a forged mtime alone is not enough:
            // ctime/ino/dev must also match for the no-hash shortcut.
            // Tree-vs-tree diffs (sandbox clones get fresh inodes)
            // pass strict_fp=false and ignore identity fields.
            let fp_ok = !strict_fp || (ca == cb && ia == ib && da == db);
            if ma.is_some() && ma == mb && trust_mtime && fp_ok {
                return Some(true);
            }
            None
        }
        _ => Some(false),
    }
}

pub fn compute_diff(base: &Path, modified: &Path, excludes: &[PathBuf]) -> DiffReport {
    // The two sides are independent walks; run them concurrently
    // (a panicked worker re-collects inline rather than failing).
    let ((base_files, base_dirs, base_inc), (mod_files, mod_dirs, mod_inc)) =
        std::thread::scope(|scope| {
            let handle = scope.spawn(|| collect(modified, excludes));
            let base_side = collect(base, excludes);
            let mod_side = handle.join().expect("collect worker thread panicked");
            (base_side, mod_side)
        });
    let trust_mtime = mtime_trusted(modified);
    let (mut base_files, base_dirs) = (base_files, base_dirs);
    let (mut mod_files, mod_dirs) = (mod_files, mod_dirs);
    normalize_for_diff(&mut base_files, base);
    normalize_for_diff(&mut mod_files, modified);
    let mut report = diff_collected(
        &(base_files, base_dirs),
        &(mod_files, mod_dirs),
        &|rel| FileRef::Path(base.join(rel)),
        &|rel| FileRef::Path(modified.join(rel)),
        trust_mtime,
        false,
    );
    report.incomplete = base_inc || mod_inc;
    report
}

/// Diff a live tree against an index recorded at snapshot time
/// (git-index style): the base side is not re-walked. Paths absent
/// by diff excludes are filtered out of the index first.
pub fn compute_diff_indexed(
    mut base: Collected,
    base_root: &Path,
    modified: &Path,
    excludes: &[PathBuf],
) -> DiffReport {
    let matcher = crate::cache_bypass::ExcludeMatcher::new(excludes);
    base.0.retain(|rel, _| !matcher.is_excluded(rel));
    base.1.retain(|rel, _| !matcher.is_excluded(rel));
    let (mod_files, mod_dirs, mod_inc) = collect(modified, excludes);
    let trust_mtime = mtime_trusted(modified);
    let mut mod_files = mod_files;
    normalize_for_diff(&mut base.0, base_root);
    normalize_for_diff(&mut mod_files, modified);
    let mut report = diff_collected(
        &(base.0, base.1),
        &(mod_files, mod_dirs),
        &|rel| FileRef::Path(base_root.join(rel)),
        &|rel| FileRef::Path(modified.join(rel)),
        trust_mtime,
        false,
    );
    report.incomplete = base.2 || mod_inc;
    report
}

/// Neutralized escaping symlinks (sandbox side: the blocked
/// target; source side: the original escaping target) both map to
/// one sentinel so they compare equal and are never applied.
#[cfg(unix)]
fn normalize_for_diff(files: &mut BTreeMap<PathBuf, EntryKind>, root: &Path) {
    let blocked = root.join(crate::backend::BLOCKED_SYMLINK_TARGET);
    for (rel, entry) in files.iter_mut() {
        if let EntryKind::Symlink(target) = entry {
            let link_dir = root.join(rel).parent().unwrap_or(root).to_path_buf();
            if *target == blocked || crate::backend::symlink_escapes(&link_dir, target, root) {
                *target = PathBuf::from(crate::backend::BLOCKED_SYMLINK_TARGET);
            }
        }
    }
}

#[cfg(not(unix))]
fn normalize_for_diff(_files: &mut BTreeMap<PathBuf, EntryKind>, _root: &Path) {}

/// Diff two collected snapshots. `base_path_of`/`mod_path_of` resolve a
/// relative path to the file to hash on each side (a tree join for
/// tree snapshots, a blob-store path for manifest checkpoints).
#[allow(clippy::type_complexity)]
pub(crate) fn diff_collected(
    base: &(BTreeMap<PathBuf, EntryKind>, BTreeMap<PathBuf, u32>),
    modified: &(BTreeMap<PathBuf, EntryKind>, BTreeMap<PathBuf, u32>),
    base_path_of: &(dyn Fn(&Path) -> FileRef + Sync),
    mod_path_of: &(dyn Fn(&Path) -> FileRef + Sync),
    trust_mtime: bool,
    strict_fp: bool,
) -> DiffReport {
    let (base_files, base_dirs) = base;
    let (mod_files, mod_dirs) = modified;
    let mut report = DiffReport::default();
    // First pass: shallow verdicts. Same-len+mode files whose
    // fingerprint cannot be trusted become byte-compare candidates,
    // resolved in parallel below; the report keeps `mod_files`
    // iteration order regardless of resolution order.
    let mut shallow_modified: std::collections::HashSet<&PathBuf> =
        std::collections::HashSet::new();
    let mut candidates: Vec<&PathBuf> = Vec::new();
    for (rel, new) in mod_files {
        match base_files.get(rel) {
            None => report.added.push(rel.clone()),
            Some(old) => match entry_eq_shallow(old, new, trust_mtime, strict_fp) {
                Some(true) => {}
                Some(false) => {
                    shallow_modified.insert(rel);
                }
                None => candidates.push(rel),
            },
        }
    }
    let changed = hash_changed_candidates(candidates, base_path_of, mod_path_of);
    for rel in mod_files.keys() {
        if shallow_modified.contains(rel) || changed.contains(rel) {
            report.modified.push(rel.clone());
        }
    }
    for rel in base_files.keys() {
        if !mod_files.contains_key(rel) {
            report.deleted.push(rel.clone());
        }
    }
    // Directory changes matter too: a path that only changed type
    // (dir <-> file) or a purely empty directory must round-trip.
    for (rel, mode) in mod_dirs {
        match base_dirs.get(rel) {
            None => report.added_dirs.push(rel.clone()),
            Some(old_mode) if old_mode != mode => report.added_dirs.push(rel.clone()),
            _ => {}
        }
    }
    report.deleted_dirs = base_dirs
        .keys()
        .filter(|rel| !mod_dirs.contains_key(*rel))
        .cloned()
        .collect();
    report
}

/// Byte-compare same-len+mode candidates (fingerprint untrusted)
/// across up to 8 scoped workers; returns the changed subset.
fn hash_changed_candidates(
    candidates: Vec<&PathBuf>,
    base_path_of: &(dyn Fn(&Path) -> FileRef + Sync),
    mod_path_of: &(dyn Fn(&Path) -> FileRef + Sync),
) -> std::collections::HashSet<PathBuf> {
    fn is_changed(
        rel: &Path,
        base_path_of: &(dyn Fn(&Path) -> FileRef + Sync),
        mod_path_of: &(dyn Fn(&Path) -> FileRef + Sync),
    ) -> Option<PathBuf> {
        (!files_refs_equal(&base_path_of(rel), &mod_path_of(rel))).then(|| rel.to_path_buf())
    }
    let workers = candidates.len().div_ceil(256).clamp(1, 8);
    let results = crate::parallel::map_chunks(&candidates, workers, |part| {
        part.iter()
            .filter_map(|rel| is_changed(rel, base_path_of, mod_path_of))
            .collect::<HashSet<PathBuf>>()
    });
    results.into_iter().fold(HashSet::new(), |mut acc, part| {
        acc.extend(part);
        acc
    })
}

/// Equality across file/packed sources: two loose paths stream-compare
/// with early exit; a packed record (always <= pack threshold) is read
/// and compared against the other side; two packed records are decoded
/// and compared directly.
fn files_refs_equal(a: &FileRef, b: &FileRef) -> bool {
    match (a, b) {
        (FileRef::Path(a), FileRef::Path(b)) => files_equal(a, b),
        (FileRef::Packed { path, offset, len }, FileRef::Path(file))
        | (FileRef::Path(file), FileRef::Packed { path, offset, len }) => {
            packed_matches_file(path, *offset, *len, file)
        }
        (
            FileRef::Packed {
                path: pa,
                offset: oa,
                len: la,
            },
            FileRef::Packed {
                path: pb,
                offset: ob,
                len: lb,
            },
        ) => {
            if la != lb {
                return false;
            }
            match (
                crate::checkpoint::pack::read_packed_path(pa, *oa, *la),
                crate::checkpoint::pack::read_packed_path(pb, *ob, *lb),
            ) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            }
        }
    }
}

fn packed_matches_file(pack: &Path, offset: u64, len: u64, file_path: &Path) -> bool {
    let Ok(expected) = crate::checkpoint::pack::read_packed_path(pack, offset, len) else {
        return false;
    };
    let Ok(mut file) = fs::File::open(file_path) else {
        return false;
    };
    let mut actual = vec![0u8; expected.len()];
    if file.read_exact(&mut actual).is_err() {
        return false;
    }
    let mut extra = [0u8; 1];
    file.read(&mut extra).is_ok_and(|n| n == 0) && expected == actual
}

/// Write raw bytes (a packed blob record) onto `dst_root/rel` via a
/// sibling temp file + rename, restoring the manifest mode on unix.
pub(crate) fn place_bytes_at(
    dst_root: &Path,
    rel: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<(), String> {
    let dst = dst_root.join(rel);
    let parent = dst
        .parent()
        .ok_or_else(|| "destination has no parent directory".to_string())?;
    let tmp = tmp_for(parent, rel);
    let _ = fs::remove_file(&tmp);
    let written = (|| -> std::io::Result<()> {
        fs::write(&tmp, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot write: {e}"));
    }
    commit_tmp(&tmp, &dst)
}

/// Copy the entry at `src` onto `dst_root/rel`, atomically via a
/// sibling temp name + rename. The destination parent must already
/// exist (serial callers use `prepare_parent` first; parallel
/// placement pre-creates all parents in `place_parallel`).
pub(crate) fn place_entry_from(src: &Path, dst_root: &Path, rel: &Path) -> Result<(), String> {
    let dst = dst_root.join(rel);
    let parent = dst
        .parent()
        .ok_or_else(|| "destination has no parent directory".to_string())?;
    let tmp = tmp_for(parent, rel);
    let _ = fs::remove_file(&tmp);
    let placed = match fs::symlink_metadata(src) {
        Ok(md) if md.file_type().is_symlink() => fs::read_link(src)
            .and_then(|target| symlink_entry(&target, &tmp))
            .map_err(|e| format!("cannot read symlink: {e}")),
        Ok(md) if is_fifo_md(&md) => {
            fifo_entry(&tmp, fifo_mode_of(src)).map_err(|e| format!("cannot create fifo: {e}"))
        }
        Ok(_) => crate::backend::clone_one_file(src, &tmp).map_err(|e| format!("cannot copy: {e}")),
        Err(e) => Err(format!("cannot read: {e}")),
    };
    if let Err(e) = placed {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    commit_tmp(&tmp, &dst)
}

/// Place a manifest-carried special entry (symlink target or fifo
/// mode) with the same atomic tmp+rename discipline. `err_label`
/// names the creation step ("create symlink" / "create fifo").
pub(crate) fn place_special_entry(
    dst_root: &Path,
    rel: &Path,
    err_label: &str,
    make: &dyn Fn(&Path) -> std::io::Result<()>,
) -> Result<(), String> {
    let dst = dst_root.join(rel);
    let parent = dst
        .parent()
        .ok_or_else(|| "destination has no parent directory".to_string())?;
    let tmp = tmp_for(parent, rel);
    let _ = fs::remove_file(&tmp);
    if let Err(e) = make(&tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot {err_label}: {e}"));
    }
    commit_tmp(&tmp, &dst)
}

pub(crate) fn prepare_parent(
    dst: &Path,
    created_dirs: &mut std::collections::HashSet<PathBuf>,
) -> Result<PathBuf, String> {
    let parent = dst
        .parent()
        .ok_or_else(|| "destination has no parent directory".to_string())?;
    if !created_dirs.contains(parent) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        created_dirs.insert(parent.to_path_buf());
    }
    Ok(parent.to_path_buf())
}

fn tmp_for(parent: &Path, rel: &Path) -> PathBuf {
    let tmp_name = format!(
        ".dene-tmp-{}-{}",
        std::process::id(),
        rel.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    );
    parent.join(&tmp_name)
}

fn commit_tmp(tmp: &Path, dst: &Path) -> Result<(), String> {
    // Fast path: rename replaces files/symlinks/missing paths without
    // a prior lstat per file. Only an existing real directory needs
    // the explicit remove_dir_all fallback.
    match fs::rename(tmp, dst) {
        Ok(()) => Ok(()),
        Err(e) => {
            let is_dir = fs::symlink_metadata(dst)
                .is_ok_and(|md| md.is_dir() && !md.file_type().is_symlink());
            if !is_dir {
                let _ = fs::remove_file(tmp);
                return Err(format!("cannot write {}: {e}", dst.display()));
            }
            if let Err(remove_err) = fs::remove_dir_all(dst) {
                let _ = fs::remove_file(tmp);
                return Err(format!(
                    "cannot replace directory {}: {remove_err}",
                    dst.display()
                ));
            }
            rename_into_place(tmp, dst)
        }
    }
}

fn rename_into_place(tmp: &Path, dst: &Path) -> Result<(), String> {
    fs::rename(tmp, dst).map_err(|e| {
        let _ = fs::remove_file(tmp);
        format!("cannot write {}: {e}", dst.display())
    })
}

#[cfg(unix)]
fn is_fifo_md(md: &fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    md.file_type().is_fifo()
}
#[cfg(not(unix))]
fn is_fifo_md(_md: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn fifo_mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|md| md.permissions().mode())
        .unwrap_or(0o666)
}
#[cfg(not(unix))]
fn fifo_mode_of(_path: &Path) -> u32 {
    0o666
}

#[cfg(unix)]
fn fifo_entry(path: &Path, mode: u32) -> std::io::Result<()> {
    crate::backend::make_fifo(path, mode)
}
#[cfg(not(unix))]
fn fifo_entry(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "fifos require unix",
    ))
}

#[cfg(unix)]
fn symlink_entry(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}
#[cfg(not(unix))]
fn symlink_entry(_target: &Path, _link: &Path) -> std::io::Result<()> {
    // Honest failure instead of silent success: applying a symlink
    // change on Windows must not report it as written.
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "symlinks require unix",
    ))
}

/// Delete files, then deepest dirs, collecting per-entry failures.
/// Shared by `apply_diff` and checkpoint restore so ordering and
/// failure strings stay identical.
pub(crate) fn apply_deletions(
    target: &Path,
    deleted: &[PathBuf],
    deleted_dirs: &[PathBuf],
) -> Vec<(PathBuf, String)> {
    let mut failures = Vec::new();
    for rel in deleted {
        let p = target.join(rel);
        let result = if p.is_dir() && !p.is_symlink() {
            fs::remove_dir_all(&p)
        } else {
            fs::remove_file(&p)
        };
        if let Err(e) = result
            && e.kind() != std::io::ErrorKind::NotFound
        {
            failures.push((rel.clone(), format!("cannot delete: {e}")));
        }
    }
    // Deepest directories first: a deleted parent goes away only once
    // everything inside it (files above, subdirs here) is gone.
    let mut deepest: Vec<&PathBuf> = deleted_dirs.iter().collect();
    deepest.sort_by_key(|rel| std::cmp::Reverse(rel.components().count()));
    for rel in deepest {
        let p = target.join(rel);
        if let Err(e) = fs::remove_dir(&p)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            failures.push((rel.clone(), format!("cannot remove directory: {e}")));
        }
    }
    failures
}

/// Create destination parents for every item, then run `place` over
/// them — in parallel chunks for large batches — returning failures
/// in item order. Items whose parent cannot be created report the
/// `prepare_parent` failure without being placed.
pub(crate) fn place_parallel<T: Sync + Send>(
    items: Vec<T>,
    dst_root: &Path,
    rel_of: &(dyn Fn(&T) -> &Path + Sync),
    place: &(dyn Fn(&T) -> Result<(), String> + Sync),
) -> Vec<(PathBuf, String)> {
    let mut results: Vec<Option<Result<(), String>>> = items.iter().map(|_| None).collect();
    let mut created_dirs = std::collections::HashSet::new();
    let mut runnable: Vec<usize> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let dst = dst_root.join(rel_of(item));
        match prepare_parent(&dst, &mut created_dirs) {
            Ok(_) => runnable.push(idx),
            Err(msg) => results[idx] = Some(Err(msg)),
        }
    }
    if runnable.len() <= 1 {
        for &idx in &runnable {
            results[idx] = Some(place(&items[idx]));
        }
    } else {
        // 4 workers, not 8: measured optimum for clone-into-
        // populated-dirs placement (APFS contention past 4:
        // 1->4.2s, 2->3.3s, 4->2.9s, 8->3.2s touch-all apply).
        let workers = runnable.len().div_ceil(256).clamp(1, 4);
        let parts = crate::parallel::map_chunks(&runnable, workers, |part| {
            part.iter()
                .map(|&idx| (idx, place(&items[idx])))
                .collect::<Vec<_>>()
        });
        for part in parts {
            for (idx, result) in part {
                results[idx] = Some(result);
            }
        }
    }
    let mut failures = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        if let Some(Err(msg)) = &results[idx] {
            failures.push((rel_of(item).to_path_buf(), msg.clone()));
        }
    }
    failures
}

/// Apply `report` (computed with `modified` as the new state) onto `target`.
/// Best-effort per file: one bad entry never aborts the rest, but every
/// failure is returned so the caller can report it and exit non-zero.
pub fn apply_diff(modified: &Path, target: &Path, report: &DiffReport) -> Vec<(PathBuf, String)> {
    // An incomplete report may list files as deleted merely because
    // they were unreadable during the walk. Applying it would delete
    // real workspace files, so refuse wholesale.
    if report.incomplete {
        return vec![(
            PathBuf::from("."),
            "cannot apply: unreadable entries during diff; workspace left unchanged".to_string(),
        )];
    }
    let mut failures = apply_deletions(target, &report.deleted, &report.deleted_dirs);
    let items: Vec<(PathBuf, PathBuf)> = report
        .added
        .iter()
        .chain(&report.modified)
        .map(|rel| (modified.join(rel), rel.clone()))
        .collect();
    failures.extend(place_parallel(
        items,
        target,
        &|item| item.1.as_path(),
        &|item| place_entry_from(&item.0, target, &item.1),
    ));
    // Shallowest first; create_dir_all is idempotent for nested paths and
    // place_entry may already have created these as file parents.
    let mut added_dirs: Vec<&PathBuf> = report.added_dirs.iter().collect();
    added_dirs.sort_by_key(|rel| rel.components().count());
    for rel in added_dirs {
        let dst = target.join(rel);
        if let Err(e) = fs::create_dir_all(&dst) {
            failures.push((rel.clone(), format!("cannot create directory: {e}")));
            continue;
        }
        let _ =
            fs::metadata(modified.join(rel)).map(|md| fs::set_permissions(&dst, md.permissions()));
    }
    failures
}

/// Make `dst` match `src` (used for CI checkpoint rollback).
pub fn sync_dir(src: &Path, dst: &Path, excludes: &[PathBuf]) -> Vec<(PathBuf, String)> {
    let report = compute_diff(dst, src, excludes);
    apply_diff(src, dst, &report)
}

/// (added_lines, removed_lines) for a text file; `None` for binary/oversized.
#[cfg(test)]
pub(crate) fn line_stats_paths(base: &Path, modified: &Path) -> Option<(usize, usize)> {
    line_stats_sources(
        &FileRef::Path(base.to_path_buf()),
        &FileRef::Path(modified.to_path_buf()),
    )
}

pub(crate) fn line_stats_sources(base: &FileRef, modified: &FileRef) -> Option<(usize, usize)> {
    let old = read_text_ref(base);
    let new = read_text_ref(modified);
    if old.is_none() && new.is_none() {
        return None;
    }
    let old = old.unwrap_or_default();
    let new = new.unwrap_or_default();
    let diff = similar::TextDiff::from_lines(&old, &new);
    let mut added = 0usize;
    let mut removed = 0usize;
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => added += 1,
            similar::ChangeTag::Delete => removed += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    Some((added, removed))
}

fn read_text_ref(source: &FileRef) -> Option<String> {
    match source {
        FileRef::Path(path) => read_text(path),
        FileRef::Packed { path, offset, len } => {
            let bytes = crate::checkpoint::pack::read_packed_path(path, *offset, *len).ok()?;
            String::from_utf8(bytes).ok()
        }
    }
}

fn read_text(path: &Path) -> Option<String> {
    // Read at most 1 MiB + 1: a huge binary changed file must not be
    // slurped whole just to be classified as non-text.
    let mut bytes = Vec::new();
    let file = fs::File::open(path).ok()?;
    file.take(1_048_577).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 1_048_576 {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Unified diff of all added/modified/deleted text files.
pub fn unified_diff(base: &Path, modified: &Path, report: &DiffReport) -> String {
    let mut out = String::new();
    let render = |rel: &Path, old: String, new: String, out: &mut String| {
        let diff = similar::TextDiff::from_lines(&old, &new);
        let mut ud = diff.unified_diff();
        ud.header(
            &format!("a/{}", rel.display()),
            &format!("b/{}", rel.display()),
        );
        out.push_str(&ud.to_string());
    };
    for rel in report.modified.iter().chain(&report.added) {
        let old = read_text(&base.join(rel)).unwrap_or_default();
        let new = read_text(&modified.join(rel)).unwrap_or_default();
        render(rel, old, new, &mut out);
    }
    for rel in &report.deleted {
        let old = read_text(&base.join(rel)).unwrap_or_default();
        render(rel, old, String::new(), &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn setup(tag: &str) -> (PathBuf, PathBuf) {
        let base_root =
            std::env::temp_dir().join(format!("denediff-{}-{tag}-base", std::process::id()));
        let mod_root =
            std::env::temp_dir().join(format!("denediff-{}-{tag}-mod", std::process::id()));
        for p in [&base_root, &mod_root] {
            let _ = fs::remove_dir_all(p);
            fs::create_dir_all(p).unwrap();
        }
        (base_root, mod_root)
    }

    #[test]
    fn detects_added_modified_deleted_and_applies() {
        let (base, modified) = setup("basic");
        fs::write(base.join("keep.txt"), "same\n").unwrap();
        fs::write(base.join("mod.txt"), "old\n").unwrap();
        fs::write(base.join("del.txt"), "gone\n").unwrap();
        fs::write(modified.join("keep.txt"), "same\n").unwrap();
        fs::write(modified.join("mod.txt"), "new\n").unwrap();
        fs::write(modified.join("add.txt"), "fresh\n").unwrap();

        let report = compute_diff(&base, &modified, &[]);
        assert_eq!(report.added, vec![PathBuf::from("add.txt")]);
        let base_mtime = fs::metadata(base.join("mod.txt"))
            .and_then(|md| md.modified())
            .ok();
        let mod_mtime = fs::metadata(modified.join("mod.txt"))
            .and_then(|md| md.modified())
            .ok();
        let trusted = mtime_trusted(&modified);
        assert_eq!(
            report.modified,
            vec![PathBuf::from("mod.txt")],
            "base_mtime={base_mtime:?} mod_mtime={mod_mtime:?} trusted={trusted}"
        );
        assert_eq!(report.deleted, vec![PathBuf::from("del.txt")]);

        apply_diff(&modified, &base, &report);
        assert_eq!(fs::read_to_string(base.join("mod.txt")).unwrap(), "new\n");
        assert_eq!(fs::read_to_string(base.join("add.txt")).unwrap(), "fresh\n");
        assert!(!base.join("del.txt").exists());

        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[test]
    fn mode_only_change_counts_as_modified() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let (base, modified) = setup("mode");
            fs::write(base.join("s.sh"), "echo hi\n").unwrap();
            fs::write(modified.join("s.sh"), "echo hi\n").unwrap();
            fs::set_permissions(modified.join("s.sh"), fs::Permissions::from_mode(0o755)).unwrap();
            let report = compute_diff(&base, &modified, &[]);
            assert_eq!(report.modified, vec![PathBuf::from("s.sh")]);
            let _ = fs::remove_dir_all(&base);
            let _ = fs::remove_dir_all(&modified);
        }
    }

    #[test]
    fn touch_only_is_not_modified() {
        let (base, modified) = setup("touch");
        let mut f = fs::File::create(base.join("a.txt")).unwrap();
        f.write_all(b"data\n").unwrap();
        drop(f);
        fs::write(modified.join("a.txt"), "data\n").unwrap();
        // force different mtime on the copy
        let report = compute_diff(&base, &modified, &[]);
        assert!(report.is_empty(), "{report:?}");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[test]
    fn apply_diff_reports_blocked_paths() {
        let (base, modified) = setup("blocked");
        // The target has a file where the change needs a directory.
        fs::write(base.join("blocked"), "i am a file\n").unwrap();
        fs::create_dir_all(modified.join("blocked")).unwrap();
        fs::write(modified.join("blocked/x.txt"), "x\n").unwrap();
        let report = DiffReport {
            added: vec![PathBuf::from("blocked/x.txt")],
            ..Default::default()
        };
        let failures = apply_diff(&modified, &base, &report);
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert_eq!(failures[0].0, PathBuf::from("blocked/x.txt"));
        assert!(!base.join("blocked/x.txt").exists());
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[test]
    fn detects_added_and_deleted_dirs_and_applies() {
        let (base, modified) = setup("dirs");
        fs::create_dir_all(base.join("gone/sub")).unwrap();
        fs::create_dir_all(modified.join("fresh/inner")).unwrap();

        let report = compute_diff(&base, &modified, &[]);
        assert_eq!(
            report.added_dirs,
            vec![PathBuf::from("fresh"), PathBuf::from("fresh/inner")]
        );
        assert_eq!(
            report.deleted_dirs,
            vec![PathBuf::from("gone"), PathBuf::from("gone/sub")]
        );

        let failures = apply_diff(&modified, &base, &report);
        assert!(failures.is_empty(), "{failures:?}");
        assert!(base.join("fresh/inner").is_dir());
        assert!(!base.join("gone").exists());

        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[cfg(unix)]
    #[test]
    fn file_replaced_by_symlink_counts_as_modified() {
        let (base, modified) = setup("swaplink");
        fs::write(base.join("x"), "data\n").unwrap();
        fs::write(modified.join("target.txt"), "data\n").unwrap();
        std::os::unix::fs::symlink("target.txt", modified.join("x")).unwrap();
        let report = compute_diff(&base, &modified, &[]);
        assert!(report.modified.contains(&PathBuf::from("x")), "{report:?}");
        let failures = apply_diff(&modified, &base, &report);
        assert!(failures.is_empty(), "{failures:?}");
        assert!(base.join("x").is_symlink());
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[test]
    fn apply_reports_missing_source_and_parentless_dst() {
        let (base, modified) = setup("applyerr");
        let report = DiffReport {
            added: vec![PathBuf::from("nope.txt")],
            ..Default::default()
        };
        let failures = apply_diff(&modified, &base, &report);
        assert_eq!(failures.len(), 1);
        assert!(failures[0].1.contains("cannot read"), "{failures:?}");

        let report = DiffReport {
            added: vec![PathBuf::from("")],
            ..Default::default()
        };
        let failures = apply_diff(&modified, Path::new(""), &report);
        assert_eq!(failures.len(), 1);
        assert!(failures[0].1.contains("no parent"), "{failures:?}");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[test]
    fn rename_into_place_failure_removes_tmp() {
        let (base, _modified) = setup("renamefail");
        let tmp = base.join("tmpfile");
        let dst_dir = base.join("occupied");
        fs::write(&tmp, "x").unwrap();
        fs::create_dir_all(dst_dir.join("inner")).unwrap();
        let err = rename_into_place(&tmp, &dst_dir).unwrap_err();
        assert!(err.contains("cannot write"), "{err}");
        assert!(!tmp.exists(), "tmp must be cleaned up");
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn apply_reports_blocked_delete_and_dir_operations() {
        use std::os::unix::fs::PermissionsExt;
        let (base, modified) = setup("blockedops");
        // deleted file inside a read-only dir: removal must be reported
        let ro = base.join("ro");
        fs::create_dir_all(&ro).unwrap();
        fs::write(ro.join("f.txt"), "x").unwrap();
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
        let report = DiffReport {
            deleted: vec![PathBuf::from("ro/f.txt")],
            ..Default::default()
        };
        let failures = apply_diff(&modified, &base, &report);
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].1.contains("cannot delete"), "{failures:?}");

        // deleted_dirs on a non-empty dir, added_dirs under a file:
        fs::write(base.join("blocker"), "i am a file").unwrap();
        fs::create_dir_all(base.join("nonempty")).unwrap();
        fs::write(base.join("nonempty/keep"), "x").unwrap();
        let report = DiffReport {
            deleted_dirs: vec![PathBuf::from("nonempty")],
            added_dirs: vec![PathBuf::from("blocker/sub")],
            ..Default::default()
        };
        let failures = apply_diff(&modified, &base, &report);
        assert_eq!(failures.len(), 2, "{failures:?}");
        assert!(
            failures
                .iter()
                .any(|(_, r)| r.contains("cannot remove directory"))
        );
        assert!(
            failures
                .iter()
                .any(|(_, r)| r.contains("cannot create directory"))
        );
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_tmp_collision_is_reported() {
        let (base, modified) = setup("tmpcollide");
        fs::create_dir_all(modified.join("sub")).unwrap();
        fs::write(modified.join("real.txt"), "x").unwrap();
        std::os::unix::fs::symlink("../real.txt", modified.join("sub/x.txt")).unwrap();
        // Pre-create the deterministic tmp name as a directory so the
        // symlink creation collides.
        let tmp_name = format!(".dene-tmp-{}-x.txt", std::process::id());
        fs::create_dir_all(base.join("sub").join(&tmp_name)).unwrap();
        let report = DiffReport {
            added: vec![PathBuf::from("sub/x.txt")],
            ..Default::default()
        };
        let failures = apply_diff(&modified, &base, &report);
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(
            failures[0].1.contains("cannot read symlink"),
            "{failures:?}"
        );
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[cfg(unix)]
    #[test]
    fn dir_replace_failure_is_reported_and_tmp_cleaned() {
        use std::os::unix::fs::PermissionsExt;
        let (base, modified) = setup("dirreplace");
        fs::create_dir_all(base.join("thing")).unwrap();
        fs::write(base.join("thing/inner"), "x").unwrap();
        fs::set_permissions(base.join("thing"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::write(modified.join("thing"), "now a file\n").unwrap();
        let report = DiffReport {
            added: vec![PathBuf::from("thing")],
            ..Default::default()
        };
        let failures = apply_diff(&modified, &base, &report);
        fs::set_permissions(base.join("thing"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(
            failures[0].1.contains("cannot replace directory"),
            "{failures:?}"
        );
        assert!(base.join("thing").is_dir());
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_file_hashes_as_changed() {
        use std::os::unix::fs::PermissionsExt;
        (unsafe { libc::geteuid() } != 0).then(|| {
            let (base, modified) = setup("hashnone");
            let content = "same-content\n";
            fs::write(base.join("a.txt"), content).unwrap();
            fs::write(modified.join("a.txt"), content).unwrap();
            // Same len/mode, different mtime, unreadable in the copy:
            // hash fails -> treated as changed (safe direction).
            let later = std::time::SystemTime::now() + std::time::Duration::from_secs(10);
            let f = fs::OpenOptions::new()
                .write(true)
                .open(modified.join("a.txt"))
                .unwrap();
            f.set_times(std::fs::FileTimes::new().set_modified(later))
                .unwrap();
            drop(f);
            fs::set_permissions(modified.join("a.txt"), fs::Permissions::from_mode(0o000)).unwrap();
            let report = compute_diff(&base, &modified, &[]);
            fs::set_permissions(modified.join("a.txt"), fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(report.modified, vec![PathBuf::from("a.txt")]);
            let _ = fs::remove_dir_all(&base);
            let _ = fs::remove_dir_all(&modified);
        });
    }

    #[test]
    fn line_stats_binary_and_oversized_are_none() {
        let (base, modified) = setup("linestats");
        fs::write(base.join("bin.dat"), [0xff, 0xfe, 0x00]).unwrap();
        fs::write(modified.join("bin.dat"), [0xff, 0xfe, 0x01]).unwrap();
        assert_eq!(
            line_stats_paths(&base.join("bin.dat"), &modified.join("bin.dat")),
            None
        );

        let big = vec![b'a'; 1_048_577];
        fs::write(modified.join("big.txt"), &big).unwrap();
        assert_eq!(
            line_stats_paths(&base.join("big.txt"), &modified.join("big.txt")),
            None
        );
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[test]
    fn unified_diff_renders_deleted_files() {
        let (base, modified) = setup("udel");
        fs::write(base.join("gone.txt"), "removed line\n").unwrap();
        let report = compute_diff(&base, &modified, &[]);
        assert_eq!(report.deleted, vec![PathBuf::from("gone.txt")]);
        let ud = unified_diff(&base, &modified, &report);
        assert!(ud.contains("-removed line"), "{ud}");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[test]
    fn hash_of_directory_is_none() {
        let (base, _modified) = setup("hashdir");
        assert!(
            !files_equal(&base, &base),
            "directories never compare equal"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn manual_deleted_dir_report_removes_tree() {
        let (base, modified) = setup("deldir");
        fs::create_dir_all(base.join("tree/sub")).unwrap();
        fs::write(base.join("tree/sub/f.txt"), "x").unwrap();
        let report = DiffReport {
            deleted: vec![PathBuf::from("tree")],
            ..Default::default()
        };
        let failures = apply_diff(&modified, &base, &report);
        assert!(failures.is_empty(), "{failures:?}");
        assert!(!base.join("tree").exists());
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[cfg(unix)]
    fn mkfifo_at(path: &Path) {
        let status = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success(), "mkfifo {path:?}");
    }

    #[cfg(unix)]
    #[test]
    fn fifo_add_delete_and_type_change_roundtrip() {
        use std::os::unix::fs::FileTypeExt;
        let (base, modified) = setup("fifo");
        mkfifo_at(&base.join("pipe"));
        mkfifo_at(&base.join("swap"));
        mkfifo_at(&modified.join("newpipe"));
        fs::write(modified.join("swap"), "now a file").unwrap();
        let report = compute_diff(&base, &modified, &[]);
        assert_eq!(report.added, vec![PathBuf::from("newpipe")]);
        assert_eq!(report.deleted, vec![PathBuf::from("pipe")]);
        assert_eq!(report.modified, vec![PathBuf::from("swap")]);
        let failures = apply_diff(&modified, &base, &report);
        assert!(failures.is_empty(), "{failures:?}");
        assert!(!base.join("pipe").exists());
        let md = fs::symlink_metadata(base.join("newpipe")).unwrap();
        assert!(md.file_type().is_fifo(), "newpipe recreated as fifo");
        assert_eq!(fs::read_to_string(base.join("swap")).unwrap(), "now a file");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[cfg(unix)]
    #[test]
    fn socket_entries_are_skipped() {
        let (base, modified) = setup("sock");
        let _a = std::os::unix::net::UnixListener::bind(base.join("s")).unwrap();
        let _b = std::os::unix::net::UnixListener::bind(modified.join("s")).unwrap();
        let report = compute_diff(&base, &modified, &[]);
        assert!(report.is_empty(), "{report:?}");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[test]
    fn unified_diff_renders_changes() {
        let (base, modified) = setup("udiff");
        fs::write(base.join("a.txt"), "hello\n").unwrap();
        fs::write(modified.join("a.txt"), "changed\n").unwrap();
        let report = compute_diff(&base, &modified, &[]);
        let ud = unified_diff(&base, &modified, &report);
        assert!(ud.contains("-hello"), "{ud}");
        assert!(ud.contains("+changed"), "{ud}");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[test]
    fn collect_missing_root_is_empty() {
        let missing = std::env::temp_dir().join(format!("dene-missing-{}", std::process::id()));
        let (files, dirs, incomplete) = collect(&missing, &[]);
        assert!(files.is_empty() && dirs.is_empty());
        assert!(incomplete, "missing root must not look like an empty tree");
    }
    #[cfg(unix)]
    #[test]
    fn compute_diff_incomplete_on_unreadable_dir() {
        use std::os::unix::fs::PermissionsExt;
        (unsafe { libc::geteuid() } != 0).then(|| {
            let (base, modified) = setup("incomplete");
            fs::create_dir_all(base.join("sub")).unwrap();
            fs::create_dir_all(modified.join("sub")).unwrap();
            fs::write(base.join("sub/keep.txt"), "important\n").unwrap();
            fs::write(modified.join("sub/keep.txt"), "important\n").unwrap();
            fs::write(base.join("top.txt"), "top\n").unwrap();
            fs::write(modified.join("top.txt"), "top\n").unwrap();
            fs::set_permissions(modified.join("sub"), fs::Permissions::from_mode(0o000)).unwrap();
            let report = compute_diff(&base, &modified, &[]);
            fs::set_permissions(modified.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
            assert!(
                report.incomplete,
                "unreadable dir must mark diff incomplete: {report:?}"
            );
            let _ = fs::remove_dir_all(&base);
            let _ = fs::remove_dir_all(&modified);
        });
    }

    #[test]
    fn apply_diff_refuses_incomplete_report() {
        let (base, modified) = setup("incomplete-apply");
        fs::write(base.join("a.txt"), "new\n").unwrap();
        fs::write(modified.join("a.txt"), "old\n").unwrap();
        let mut report = DiffReport {
            incomplete: true,
            ..Default::default()
        };
        report.modified.push(PathBuf::from("a.txt"));
        let failures = apply_diff(&base, &modified, &report);
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].1.contains("unreadable"), "{failures:?}");
        assert_eq!(fs::read_to_string(modified.join("a.txt")).unwrap(), "old\n");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[test]
    fn entry_or_flag_covers_strict_and_lenient_errors() {
        let mut incomplete = false;
        let err = std::io::Error::other("boom");
        let got: Option<u32> =
            entry_or_flag(Err(err), false, &mut incomplete, "list", Path::new("d")).unwrap();
        assert_eq!(got, None);
        assert!(incomplete);
        let err = std::io::Error::other("boom");
        assert!(
            entry_or_flag::<u32>(Err(err), true, &mut incomplete, "list", Path::new("d")).is_err()
        );
        let ok: Option<u32> =
            entry_or_flag(Ok(7), false, &mut incomplete, "list", Path::new("d")).unwrap();
        assert_eq!(ok, Some(7));
    }
    #[test]
    fn files_equal_cases() {
        let root = std::env::temp_dir().join(format!("dene-eq-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let a = root.join("a.bin");
        let b = root.join("b.bin");
        fs::write(&a, vec![b'x'; 200_000]).unwrap();
        fs::write(&b, vec![b'x'; 200_000]).unwrap();
        assert!(files_equal(&a, &b));
        // Differ at the last byte.
        let mut data = vec![b'x'; 200_000];
        data[199_999] = b'y';
        fs::write(&b, &data).unwrap();
        assert!(!files_equal(&a, &b));
        // Common prefix, different length.
        fs::write(&b, vec![b'x'; 100_000]).unwrap();
        assert!(!files_equal(&a, &b));
        // Missing and directory paths are never equal.
        assert!(!files_equal(&a, &root.join("missing")));
        assert!(
            !files_equal(&root, &a),
            "reading a directory fails -> changed"
        );
        // Empty files are equal.
        fs::write(&a, b"").unwrap();
        fs::write(&b, b"").unwrap();
        assert!(files_equal(&a, &b));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn diff_collected_parallel_hash_candidates_keep_order() {
        let (base, modified) = setup("parhash");
        for i in 0..300 {
            let name = format!("f{i:03}.txt");
            fs::write(base.join(&name), format!("value-{i:03}\n")).unwrap();
            // Same len; even indexes changed byte 0, odd unchanged but
            // with a differing mtime so they reach the byte compare.
            let content = if i % 2 == 0 {
                format!("Value-{i:03}\n")
            } else {
                format!("value-{i:03}\n")
            };
            let path = modified.join(&name);
            fs::write(&path, content).unwrap();
            let later = base.join(&name).metadata().unwrap().modified().unwrap()
                + std::time::Duration::from_secs(60);
            let f = fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.set_times(std::fs::FileTimes::new().set_modified(later))
                .unwrap();
            drop(f);
        }
        let report = compute_diff(&base, &modified, &[]);
        let expected: Vec<PathBuf> = (0..300)
            .step_by(2)
            .map(|i| PathBuf::from(format!("f{i:03}.txt")))
            .collect();
        assert_eq!(report.modified, expected);
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn file_mode_extracts_only_files() {
        assert_eq!(
            file_mode(&EntryKind::File {
                len: 1,
                mtime: None,
                mode: 0o640,
                ctime: None,
                ino: 0,
                dev: 0,
            }),
            Some(0o640)
        );
        assert_eq!(file_mode(&EntryKind::Symlink(PathBuf::from("x"))), None);
        assert_eq!(file_mode(&EntryKind::Fifo { mode: 0o644 }), None);
    }
    #[test]
    fn apply_failure_order_matches_report_order() {
        let (base, modified) = setup("failorder");
        fs::write(modified.join("good.txt"), "good\n").unwrap();
        let report = DiffReport {
            added: vec![
                PathBuf::from("block1/a.txt"),
                PathBuf::from("good.txt"),
                PathBuf::from("block2/b.txt"),
            ],
            ..Default::default()
        };
        let failures = apply_diff(&modified, &base, &report);
        let rels: Vec<&PathBuf> = failures.iter().map(|(rel, _)| rel).collect();
        assert_eq!(
            rels,
            vec![
                &PathBuf::from("block1/a.txt"),
                &PathBuf::from("block2/b.txt")
            ],
            "{failures:?}"
        );
        assert_eq!(fs::read_to_string(base.join("good.txt")).unwrap(), "good\n");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }

    #[test]
    fn apply_many_files_parallel_contents_and_modes() {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        let (base, modified) = setup("applymany");
        let mut added = Vec::new();
        for i in 0..300 {
            let rel = PathBuf::from(format!("d{i:03}/f.txt"));
            fs::create_dir_all(modified.join(format!("d{i:03}"))).unwrap();
            let path = modified.join(&rel);
            fs::write(&path, format!("data-{i}")).unwrap();
            #[cfg(unix)]
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            added.push(rel);
        }
        let report = DiffReport {
            added,
            ..Default::default()
        };
        let failures = apply_diff(&modified, &base, &report);
        assert!(failures.is_empty(), "{failures:?}");
        for i in [0usize, 7, 299] {
            let path = base.join(format!("d{i:03}/f.txt"));
            assert_eq!(fs::read_to_string(&path).unwrap(), format!("data-{i}"));
            #[cfg(unix)]
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&modified);
    }
    #[test]
    fn place_ready_parentless_dst_errors() {
        let err = place_entry_from(Path::new("src"), Path::new(""), Path::new(""))
            .err()
            .unwrap();
        assert!(err.contains("no parent"), "{err}");
        let err = place_special_entry(Path::new(""), Path::new(""), "create symlink", &|_| Ok(()))
            .err()
            .unwrap();
        assert!(err.contains("no parent"), "{err}");
        let err = place_bytes_at(Path::new(""), Path::new(""), b"x", 0o644)
            .err()
            .unwrap();
        assert!(err.contains("no parent"), "{err}");
    }

    #[test]
    fn file_refs_compare_packed_and_loose_sources() {
        let root = std::env::temp_dir().join(format!("dene-fref-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let file = root.join("a.txt");
        fs::write(&file, b"abc").unwrap();
        let short = root.join("short.txt");
        fs::write(&short, b"ab").unwrap();
        let long = root.join("long.txt");
        fs::write(&long, b"abcd").unwrap();
        let mut builder = crate::checkpoint::pack::PackBuilder::new(&root);
        let (pid, off_a) = builder.append(b"abc").unwrap();
        let (_, off_b) = builder.append(b"abd").unwrap();
        builder.finish().unwrap();
        let pack = crate::checkpoint::pack::pack_path(&root, pid);
        let a = FileRef::Packed {
            path: pack.clone(),
            offset: off_a,
            len: 3,
        };
        let b = FileRef::Packed {
            path: pack.clone(),
            offset: off_b,
            len: 3,
        };
        let path = FileRef::Path(file.clone());
        assert!(files_refs_equal(&a, &path));
        assert!(files_refs_equal(&path, &a));
        assert!(!files_refs_equal(&b, &path));
        assert!(!files_refs_equal(&a, &FileRef::Path(root.join("missing"))));
        assert!(!files_refs_equal(&a, &FileRef::Path(short)));
        assert!(!files_refs_equal(
            &FileRef::Packed {
                path: root.join("missing.pack"),
                offset: 0,
                len: 3,
            },
            &path
        ));
        assert!(!files_refs_equal(&a, &FileRef::Path(long)));
        assert!(files_refs_equal(&a, &a.clone()));
        assert!(!files_refs_equal(&a, &b));
        let wrong_len = FileRef::Packed {
            path: pack.clone(),
            offset: off_a,
            len: 2,
        };
        assert!(!files_refs_equal(&a, &wrong_len));
        let missing = FileRef::Packed {
            path: root.join("missing.pack"),
            offset: 0,
            len: 3,
        };
        assert!(!files_refs_equal(&a, &missing));
        assert!(!files_refs_equal(&missing, &a));
        assert!(!files_refs_equal(&missing, &missing));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn place_bytes_at_roundtrips_and_reports_errors() {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("dene-pbytes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        place_bytes_at(&root, Path::new("f.txt"), b"hello", 0o640).unwrap();
        assert_eq!(fs::read(root.join("f.txt")).unwrap(), b"hello");
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(root.join("f.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
        #[cfg(unix)]
        (unsafe { libc::geteuid() } != 0).then(|| {
            let ro = root.join("ro");
            fs::create_dir_all(&ro).unwrap();
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
            let err = place_bytes_at(&ro, Path::new("x"), b"x", 0o644).unwrap_err();
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(err.contains("cannot write"), "{err}");
            assert!(fs::read_dir(&ro).unwrap().next().is_none());
        });
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn commit_tmp_reports_non_dir_rename_failure() {
        let root = std::env::temp_dir().join(format!("dene-committmp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let tmp = root.join("missing-tmp");
        let dst = root.join("file");
        fs::write(&dst, "keep").unwrap();
        let err = commit_tmp(&tmp, &dst).unwrap_err();
        assert!(err.contains("cannot write"), "{err}");
        assert_eq!(fs::read_to_string(&dst).unwrap(), "keep");
        let _ = fs::remove_dir_all(&root);
    }
    #[cfg(not(unix))]
    #[test]
    fn symlink_and_fifo_entries_error_on_non_unix() {
        assert!(symlink_entry(Path::new("t"), Path::new("l")).is_err());
        assert!(fifo_entry(Path::new("l"), 0o666).is_err());
    }
}
