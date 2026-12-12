use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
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
enum EntryKind {
    File {
        len: u64,
        mtime: Option<SystemTime>,
        mode: u32,
    },
    Symlink(PathBuf),
}

fn collect(
    root: &Path,
    excludes: &[PathBuf],
) -> (BTreeMap<PathBuf, EntryKind>, BTreeMap<PathBuf, u32>) {
    let mut out = (BTreeMap::new(), BTreeMap::new());
    collect_into(root, Path::new(""), excludes, &mut out);
    out
}

fn collect_into(
    dir: &Path,
    rel_base: &Path,
    excludes: &[PathBuf],
    out: &mut (BTreeMap<PathBuf, EntryKind>, BTreeMap<PathBuf, u32>),
) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let rel = rel_base.join(&name);
        if crate::cache_bypass::is_excluded(&rel, excludes) {
            continue;
        }
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            if let Ok(target) = fs::read_link(entry.path()) {
                out.0.insert(rel, EntryKind::Symlink(target));
            }
        } else if ft.is_dir() {
            #[cfg(unix)]
            let dir_mode = entry
                .metadata()
                .map(|md| {
                    use std::os::unix::fs::PermissionsExt;
                    md.permissions().mode()
                })
                .unwrap_or(0);
            #[cfg(not(unix))]
            let dir_mode = 0;
            out.1.insert(rel.clone(), dir_mode);
            collect_into(&entry.path(), &rel, excludes, out);
        } else if ft.is_file() {
            let Ok(md) = entry.metadata() else { continue };
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                md.permissions().mode()
            };
            #[cfg(not(unix))]
            let mode = 0;
            out.0.insert(
                rel,
                EntryKind::File {
                    len: md.len(),
                    mtime: md.modified().ok(),
                    mode,
                },
            );
        }
    }
}

fn file_hash(path: &Path) -> Option<u64> {
    // Streamed hash: consulted only when len+mtime disagree, and never
    // holds a whole (possibly huge) file in memory. None on read error —
    // callers treat that as "changed", which is the safe direction.
    let mut file = fs::File::open(path).ok()?;
    let mut h = DefaultHasher::new();
    let mut buf = [0u8; 65536];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => buf[..n].hash(&mut h),
            Err(_) => return None,
        }
    }
    Some(h.finish())
}

/// Probe the modified tree's filesystem timestamp resolution: write a
/// probe file, set its mtime 1ns ahead, read it back. On filesystems
/// with coarse timestamps (FAT, some network/overlay setups) two
/// different writes can land on the same stored mtime, so mtime
/// equality must not be trusted there. Probe failure also means
/// "do not trust" — hashing is always the safe fallback.
fn mtime_trusted(root: &Path) -> bool {
    fn probe(root: &Path) -> Option<bool> {
        let probe = root.join(format!(".dene-probe-{}", std::process::id()));
        let file = fs::File::create(&probe).ok()?;
        // A fixed instant with a deliberately un-round nanosecond
        // fraction: probe-at-now can land luckily on a coarse tick
        // boundary and report false confidence. Any granularity above
        // 1ns perturbs this value, so trust requires an exact read-back.
        let target = SystemTime::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 123_456_789);
        file.set_times(std::fs::FileTimes::new().set_modified(target))
            .ok()?;
        drop(file);
        let read_back = fs::metadata(&probe).ok()?.modified().ok()?;
        let _ = fs::remove_file(&probe);
        Some(read_back == target)
    }
    probe(root).unwrap_or(false)
}

fn same_entry(
    a: &EntryKind,
    b: &EntryKind,
    a_path: &Path,
    b_path: &Path,
    trust_mtime: bool,
) -> bool {
    match (a, b) {
        (EntryKind::Symlink(x), EntryKind::Symlink(y)) => x == y,
        (
            EntryKind::File {
                len: la,
                mtime: ma,
                mode: oa,
            },
            EntryKind::File {
                len: lb,
                mtime: mb,
                mode: ob,
            },
        ) => {
            if la != lb || oa != ob {
                return false;
            }
            if ma == mb && trust_mtime {
                return true;
            }
            matches!(
                (file_hash(a_path), file_hash(b_path)),
                (Some(x), Some(y)) if x == y
            )
        }
        _ => false,
    }
}

pub fn compute_diff(base: &Path, modified: &Path, excludes: &[PathBuf]) -> DiffReport {
    let (base_files, base_dirs) = collect(base, excludes);
    let (mod_files, mod_dirs) = collect(modified, excludes);
    let mut report = DiffReport::default();
    let trust_mtime = mtime_trusted(modified);
    for (rel, new) in &mod_files {
        match base_files.get(rel) {
            None => report.added.push(rel.clone()),
            Some(old) => {
                if !same_entry(old, new, &base.join(rel), &modified.join(rel), trust_mtime) {
                    report.modified.push(rel.clone());
                }
            }
        }
    }
    for rel in base_files.keys() {
        if !mod_files.contains_key(rel) {
            report.deleted.push(rel.clone());
        }
    }
    // Directory changes matter too: a path that only changed type
    // (dir <-> file) or a purely empty directory must round-trip.
    for (rel, mode) in &mod_dirs {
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

/// Copy one entry (file or symlink) from `src_root` onto `dst_root`,
/// atomically via a sibling temp name + rename.
fn place_entry(src_root: &Path, dst_root: &Path, rel: &Path) -> Result<(), String> {
    let src = src_root.join(rel);
    let dst = dst_root.join(rel);
    let parent = dst
        .parent()
        .ok_or_else(|| "destination has no parent directory".to_string())?;
    fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    let tmp_name = format!(
        ".dene-tmp-{}-{}",
        std::process::id(),
        rel.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    );
    let tmp = parent.join(&tmp_name);
    let _ = fs::remove_file(&tmp);
    let placed = match fs::symlink_metadata(&src) {
        Ok(md) if md.file_type().is_symlink() => fs::read_link(&src)
            .and_then(|target| symlink_entry(&target, &tmp))
            .map_err(|e| format!("cannot read symlink: {e}")),
        Ok(_) => {
            crate::backend::clone_one_file(&src, &tmp).map_err(|e| format!("cannot copy: {e}"))
        }
        Err(e) => Err(format!("cannot read: {e}")),
    };
    if let Err(e) = placed {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Ok(md) = fs::symlink_metadata(&dst)
        && md.is_dir()
        && !md.file_type().is_symlink()
        && let Err(e) = fs::remove_dir_all(&dst)
    {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot replace directory {}: {e}", dst.display()));
    }
    fs::rename(&tmp, &dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot write {}: {e}", dst.display())
    })
}

#[cfg(unix)]
fn symlink_entry(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}
#[cfg(not(unix))]
fn symlink_entry(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Apply `report` (computed with `modified` as the new state) onto `target`.
/// Best-effort per file: one bad entry never aborts the rest, but every
/// failure is returned so the caller can report it and exit non-zero.
pub fn apply_diff(modified: &Path, target: &Path, report: &DiffReport) -> Vec<(PathBuf, String)> {
    let mut failures = Vec::new();
    for rel in &report.deleted {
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
    let mut deleted_dirs: Vec<&PathBuf> = report.deleted_dirs.iter().collect();
    deleted_dirs.sort_by_key(|rel| std::cmp::Reverse(rel.components().count()));
    for rel in deleted_dirs {
        let p = target.join(rel);
        if let Err(e) = fs::remove_dir(&p)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            failures.push((rel.clone(), format!("cannot remove directory: {e}")));
        }
    }
    for rel in report.added.iter().chain(&report.modified) {
        if let Err(e) = place_entry(modified, target, rel) {
            failures.push((rel.clone(), e));
        }
    }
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
        if let Ok(md) = fs::metadata(modified.join(rel)) {
            let _ = fs::set_permissions(&dst, md.permissions());
        }
    }
    failures
}

/// Make `dst` match `src` (used for CI checkpoint rollback).
pub fn sync_dir(src: &Path, dst: &Path, excludes: &[PathBuf]) -> Vec<(PathBuf, String)> {
    let report = compute_diff(dst, src, excludes);
    apply_diff(src, dst, &report)
}

/// (added_lines, removed_lines) for a text file; `None` for binary/oversized.
pub fn line_stats(base_root: &Path, modified_root: &Path, rel: &Path) -> Option<(usize, usize)> {
    let old = read_text(&base_root.join(rel));
    let new = read_text(&modified_root.join(rel));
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

fn read_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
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
        assert_eq!(report.modified, vec![PathBuf::from("mod.txt")]);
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
}
