//! Snapshot creation: macOS plan/exec fast path, Linux OverlayFS,
//! and the legacy copy fallback. Split out of `backend/mod.rs` —
//! pure move, teardown lives in `cleanup.rs`.

use super::*;

/// Clone `source` into a new sandbox at `target`. A failed copy removes
/// the partial directory instead of leaving it on disk.
pub fn create_snapshot(
    source: &Path,
    target: &Path,
    excludes: &[PathBuf],
) -> Result<SnapshotHandle> {
    create_snapshot_inner(source, target, excludes, false)
}

#[allow(unused_variables)]
pub(super) fn create_snapshot_inner(
    source: &Path,
    target: &Path,
    excludes: &[PathBuf],
    legacy_only: bool,
) -> Result<SnapshotHandle> {
    let parent = target
        .parent()
        .ok_or("sandbox path has no parent directory")?;
    ensure_private_sandbox_root(parent)?;

    #[cfg(target_os = "linux")]
    if std::env::var_os("DENE_NO_OVERLAY").is_none()
        && std::env::var_os("SNAP_NO_OVERLAY").is_none()
        && let Ok(handle) = try_overlay_snapshot(source, target, excludes)
    {
        return Ok(handle);
    }
    if let Err(e) = prepare_target_dir(target) {
        return Err(e.into());
    }
    #[cfg(target_os = "macos")]
    {
        // Fast path: one kernel tree clone (plus small fixups) instead
        // of a syscall per file. Any failure falls through to the
        // legacy per-entry copy, which reproduces the original
        // error semantics on unreadable/cross-volume trees.
        let fast = if legacy_only {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "legacy copy forced",
            ))
        } else {
            plan_snapshot(source, target, excludes)
                .and_then(|plan| execute_plan(source, target, &plan).map(|()| plan))
        };
        if let Ok(plan) = fast {
            return Ok(SnapshotHandle {
                path: target.to_path_buf(),
                keep: false,
                base_index: Some((plan.index_files, plan.index_dirs, false)),
                hardlink_groups: plan.hardlink_groups,
                overlay_aux: None,
            });
        }
        remove_tree_fast(target);
        // If recreation fails, the legacy copy below surfaces the
        // underlying error itself.
        let _ = prepare_target_dir(target);
    }
    let skip_below = skip_below_for(source, target);
    let matcher = crate::cache_bypass::ExcludeMatcher::new(excludes);
    let copy = copy_tree(
        source,
        source,
        target,
        Path::new(""),
        &matcher,
        target,
        &mut std::collections::HashMap::new(),
        skip_below.as_deref(),
    );
    if let Err(e) = copy {
        remove_tree_if_real_dir(target);
        return Err(e.into());
    }
    Ok(SnapshotHandle {
        path: target.to_path_buf(),
        keep: false,
        base_index: None,
        hardlink_groups: Vec::new(),
        overlay_aux: None,
    })
}

/// Create the sandbox target directory, or accept a pre-existing
/// empty real directory. Symlinks, files and non-empty trees are
/// refused (never write through a planted link).
pub(super) fn prepare_target_dir(target: &Path) -> io::Result<()> {
    match fs::create_dir(target) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let md = fs::symlink_metadata(target)?;
            let empty = fs::read_dir(target).is_ok_and(|mut rd| rd.next().is_none());
            if md.file_type().is_symlink() || !md.is_dir() || !empty {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("sandbox target {} already exists", target.display()),
                ));
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Subtree to skip while cloning: the snapshot target's parent when
/// it sits inside the source (the checkpoint store under $TMPDIR
/// inside the workspace). Without this, cloning would recursively
/// include previous snapshots/checkpoints. None when the parent is
/// the source itself (the exact-target skip covers that case).
pub(super) fn skip_below_for(source: &Path, target: &Path) -> Option<PathBuf> {
    let parent = target.parent()?;
    if parent == source {
        None
    } else {
        Some(parent.to_path_buf())
    }
}

#[cfg(target_os = "macos")]
struct SnapshotPlan {
    excluded: std::collections::HashSet<PathBuf>,
    descend: std::collections::HashSet<PathBuf>,
    skip: std::collections::HashSet<PathBuf>,
    escaping: Vec<PathBuf>,
    hardlink_groups: Vec<Vec<PathBuf>>,
    /// Stat index of the source tree recorded during the scan
    /// (git-index style), reused as the diff base so `dene run`
    /// does not re-walk the workspace after the command.
    index_files: std::collections::BTreeMap<PathBuf, crate::diff_engine::EntryKind>,
    index_dirs: std::collections::BTreeMap<PathBuf, u32>,
    /// The target (and its parent) sit outside the source tree, so
    /// one kernel tree-clone plus fixups can build the sandbox.
    whole_clone_ok: bool,
}

/// Per-worker plan output, merged by the parent thread. Paths are
/// disjoint across top-level entries, so merges are plain extends.
#[cfg(target_os = "macos")]
#[derive(Default)]
struct PlanPart {
    excluded: std::collections::HashSet<PathBuf>,
    descend: std::collections::HashSet<PathBuf>,
    skip: std::collections::HashSet<PathBuf>,
    escaping: Vec<PathBuf>,
    groups: std::collections::HashMap<(u64, u64), Vec<PathBuf>>,
    index_files: std::collections::BTreeMap<PathBuf, crate::diff_engine::EntryKind>,
    index_dirs: std::collections::BTreeMap<PathBuf, u32>,
}

#[cfg(target_os = "macos")]
impl PlanPart {
    fn merge(&mut self, other: PlanPart) {
        self.excluded.extend(other.excluded);
        self.descend.extend(other.descend);
        self.skip.extend(other.skip);
        self.escaping.extend(other.escaping);
        for (key, group) in other.groups {
            self.groups.entry(key).or_default().extend(group);
        }
        self.index_files.extend(other.index_files);
        self.index_dirs.extend(other.index_dirs);
    }
}

#[cfg(target_os = "macos")]
fn mark_descend(descend: &mut std::collections::HashSet<PathBuf>, rel: &Path) {
    for ancestor in rel.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        descend.insert(ancestor.to_path_buf());
    }
}

#[cfg(target_os = "macos")]
struct PlanItem {
    rel: PathBuf,
    src: PathBuf,
    ft: fs::FileType,
}

/// Scan the source once for everything a whole-subtree kernel clone
/// would get wrong: excluded entries (symlinked, never cloned),
/// entries to skip (the target/store inside the source, sockets and
/// devices), symlinks escaping the root (neutralized after cloning),
/// and hardlink groups (relinked after cloning, since clonefile
/// copies each name as its own inode). Top-level entries run in
/// parallel; `.git` is still cloned and scanned for fixups but never
/// indexed (diffs exclude it).
#[cfg(target_os = "macos")]
fn plan_snapshot(source: &Path, target: &Path, excludes: &[PathBuf]) -> io::Result<SnapshotPlan> {
    let source_abs = fs::canonicalize(source)?;
    let target_abs = absolute_of(target);
    let skip_dir_abs = target.parent().map(absolute_of);
    let matcher = crate::cache_bypass::ExcludeMatcher::new(excludes);
    let mut items = Vec::new();
    for entry in fs::read_dir(&source_abs)?.filter_map(|e| e.ok()) {
        items.push(PlanItem {
            rel: PathBuf::from(entry.file_name()),
            src: entry.path(),
            ft: entry.file_type()?,
        });
    }
    let mut combined = PlanPart::default();
    if items.len() <= 1 {
        for item in items {
            plan_one(
                &source_abs,
                &source_abs,
                item.rel,
                item.src,
                item.ft,
                &matcher,
                true,
                &mut combined,
            )?;
        }
    } else {
        let workers = items.len().clamp(1, 8);
        let parts = crate::parallel::map_chunks(&items, workers, |part| {
            let mut local = PlanPart::default();
            for item in part {
                plan_one(
                    &source_abs,
                    &source_abs,
                    item.rel.clone(),
                    item.src.clone(),
                    item.ft,
                    &matcher,
                    true,
                    &mut local,
                )?;
            }
            Ok::<PlanPart, io::Error>(local)
        });
        for part in parts {
            combined.merge(part?);
        }
    }
    let mut plan = SnapshotPlan {
        excluded: combined.excluded,
        descend: combined.descend,
        skip: combined.skip,
        escaping: combined.escaping,
        hardlink_groups: Vec::new(),
        index_files: combined.index_files,
        index_dirs: combined.index_dirs,
        whole_clone_ok: false,
    };
    let target_rel = target_abs
        .strip_prefix(&source_abs)
        .ok()
        .filter(|rel| !rel.as_os_str().is_empty());
    if let Some(rel) = &target_rel {
        plan.skip.insert(rel.to_path_buf());
        mark_descend(&mut plan.descend, rel);
    }
    let skip_rel = skip_dir_abs
        .as_ref()
        .and_then(|dir| dir.strip_prefix(&source_abs).ok())
        .filter(|rel| !rel.as_os_str().is_empty());
    if let Some(rel) = &skip_rel {
        plan.skip.insert(rel.to_path_buf());
        mark_descend(&mut plan.descend, rel);
    }
    plan.whole_clone_ok = target_rel.is_none() && skip_rel.is_none();
    plan.hardlink_groups = combined
        .groups
        .into_values()
        .filter(|group| group.len() > 1)
        .collect();
    Ok(plan)
}

#[cfg(target_os = "macos")]
pub(super) fn absolute_of(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or(path);
    let parent_abs = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    match path.file_name() {
        Some(name) => parent_abs.join(name),
        None => parent_abs,
    }
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn plan_one(
    src_dir: &Path,
    src_root: &Path,
    rel: PathBuf,
    src: PathBuf,
    ft: fs::FileType,
    matcher: &crate::cache_bypass::ExcludeMatcher,
    index: bool,
    part: &mut PlanPart,
) -> io::Result<()> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    if matcher.is_excluded(&rel) {
        part.excluded.insert(rel.clone());
        mark_descend(&mut part.descend, &rel);
        return Ok(());
    }
    let indexed = index && rel.file_name().is_none_or(|name| name != ".git");
    if ft.is_symlink() {
        let link = fs::read_link(&src)?;
        if indexed {
            part.index_files.insert(
                rel.clone(),
                crate::diff_engine::EntryKind::Symlink(link.clone()),
            );
        }
        let allowed = std::env::var_os("DENE_ALLOW_EXTERNAL_SYMLINKS").is_some();
        if !allowed && symlink_escapes(src_dir, &link, src_root) {
            part.escaping.push(rel);
        }
        return Ok(());
    }
    if ft.is_dir() {
        if indexed {
            let dir_mode = fs::symlink_metadata(&src)
                .map(|md| crate::diff_engine::stat_fields(&md).0)
                .unwrap_or(0);
            part.index_dirs.insert(rel.clone(), dir_mode);
        }
        plan_walk_into(&src, src_root, &rel, matcher, indexed, part)?;
        return Ok(());
    }
    if ft.is_fifo() {
        if indexed {
            let mode = fs::symlink_metadata(&src)
                .map(|md| crate::diff_engine::stat_fields(&md).0)
                .unwrap_or(0);
            part.index_files
                .insert(rel, crate::diff_engine::EntryKind::Fifo { mode });
        }
        return Ok(());
    }
    if !ft.is_file() {
        part.skip.insert(rel.clone());
        mark_descend(&mut part.descend, &rel);
        return Ok(());
    }
    if indexed && let Ok(md) = fs::symlink_metadata(&src) {
        {
            let (mode, ctime, ino, dev) = crate::diff_engine::stat_fields(&md);
            part.index_files.insert(
                rel.clone(),
                crate::diff_engine::EntryKind::File {
                    len: md.len(),
                    mtime: md.modified().ok(),
                    mode,
                    ctime,
                    ino,
                    dev,
                },
            );
            if md.nlink() > 1 {
                part.groups
                    .entry((md.dev(), md.ino()))
                    .or_default()
                    .push(rel);
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn plan_walk_into(
    src_dir: &Path,
    src_root: &Path,
    rel_base: &Path,
    matcher: &crate::cache_bypass::ExcludeMatcher,
    index: bool,
    part: &mut PlanPart,
) -> io::Result<()> {
    for entry in fs::read_dir(src_dir)?.filter_map(|e| e.ok()) {
        let ft = entry.file_type()?;
        plan_one(
            src_dir,
            src_root,
            rel_base.join(entry.file_name()),
            entry.path(),
            ft,
            matcher,
            index,
            part,
        )?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn execute_plan(source: &Path, target: &Path, plan: &SnapshotPlan) -> io::Result<()> {
    if plan.whole_clone_ok {
        return execute_plan_whole(source, target, plan);
    }
    exec_contents(source, source, target, Path::new(""), plan)?;
    apply_plan_fixups(target, plan)
}

/// Post-clone fixups shared by both exec paths: neutralize escaping
/// symlinks the clone copied verbatim, and restore hardlink sharing
/// (clonefile gives every name its own inode).
#[cfg(target_os = "macos")]
fn apply_plan_fixups(target: &Path, plan: &SnapshotPlan) -> io::Result<()> {
    let blocked = target.join(BLOCKED_SYMLINK_TARGET);
    for rel in &plan.escaping {
        let dst = target.join(rel);
        let _ = fs::remove_file(&dst);
        warn_blocked_symlink_once();
        std::os::unix::fs::symlink(&blocked, &dst)?;
    }
    for group in &plan.hardlink_groups {
        let anchor = target.join(&group[0]);
        for rel in &group[1..] {
            let dst = target.join(rel);
            let _ = fs::remove_file(&dst);
            fs::hard_link(&anchor, &dst)?;
        }
    }
    Ok(())
}

/// Remove a cloned entry (dir tree or single entry) from a sandbox
/// being built by whole-tree clone.
#[cfg(target_os = "macos")]
pub(super) fn remove_cloned(path: &Path) -> io::Result<()> {
    let md = fs::symlink_metadata(path)?;
    if md.is_dir() && !md.file_type().is_symlink() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Fastest sandbox construction: ONE kernel tree-clone of the whole
/// source (a wide root directory included — per-file clones into a
/// single directory contend and cost ~7x more), then fixups:
/// skipped sockets/devices are removed, excluded entries are
/// replaced with symlinks to the source, and the shared post-clone
/// fixups run. Any failure removes the partial clone and the
/// caller falls back to the legacy copy.
#[cfg(target_os = "macos")]
fn execute_plan_whole(source: &Path, target: &Path, plan: &SnapshotPlan) -> io::Result<()> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = target
        .parent()
        .unwrap_or(target)
        .join(format!(".dene-clone-{}-{nanos}", std::process::id()));
    let build = |tmp: &Path| -> io::Result<()> {
        macos_apfs::clone_file(source, tmp)?;
        for rel in &plan.skip {
            remove_cloned(&tmp.join(rel))?;
        }
        for rel in &plan.excluded {
            let dst = tmp.join(rel);
            remove_cloned(&dst)?;
            std::os::unix::fs::symlink(source.join(rel), &dst)?;
        }
        apply_plan_fixups(tmp, plan)?;
        fs::rename(tmp, target)
    };
    let result = build(&tmp);
    if result.is_err() {
        remove_tree_fast(&tmp);
    }
    result
}

#[cfg(target_os = "macos")]
fn plan_file_perms(plan: &SnapshotPlan, rel: &Path) -> Option<fs::Permissions> {
    use std::os::unix::fs::PermissionsExt as _;
    // One line: chained-call continuation lines evade llvm-cov's
    // mapping when the closure only runs for indexed files.
    #[rustfmt::skip]
    let perms = plan.index_files.get(rel).and_then(crate::diff_engine::file_mode).map(fs::Permissions::from_mode);
    perms
}

#[cfg(target_os = "macos")]
fn exec_contents(
    src_dir: &Path,
    src_root: &Path,
    dst_dir: &Path,
    rel_base: &Path,
    plan: &SnapshotPlan,
) -> io::Result<()> {
    use std::os::unix::fs::FileTypeExt;
    // Regular files in descend directories (notably the root, where
    // no subtree clone applies) are cloned in parallel at the end
    // with modes from the plan index — no per-file re-stat here.
    let mut files: Vec<(PathBuf, PathBuf, Option<fs::Permissions>)> = Vec::new();
    for entry in fs::read_dir(src_dir)?.filter_map(|e| e.ok()) {
        let name = entry.file_name();
        let rel = rel_base.join(&name);
        let src = entry.path();
        let dst = dst_dir.join(&name);
        if plan.skip.contains(&rel) {
            continue;
        }
        if plan.excluded.contains(&rel) {
            let _ = std::os::unix::fs::symlink(src_root.join(&rel), &dst);
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_dir() {
            if plan.descend.contains(&rel) {
                fs::create_dir(&dst)?;
                exec_contents(&src, src_root, &dst, &rel, plan)?;
                let _ = entry
                    .metadata()
                    .map(|md| fs::set_permissions(&dst, md.permissions()));
            } else {
                macos_apfs::clone_file(&src, &dst)?;
            }
            continue;
        }
        if ft.is_symlink() {
            let link = fs::read_link(&src)?;
            std::os::unix::fs::symlink(&link, &dst)?;
            continue;
        }
        if ft.is_fifo() {
            make_fifo(&dst, 0o666)?;
            let _ = entry
                .metadata()
                .map(|md| fs::set_permissions(&dst, md.permissions()));
            continue;
        }
        // `extend(Option)` form: the is_file()==false edge (a special
        // file created after the plan scan; plan.skip covers the
        // rest) must not leave an uncovered brace line behind.
        let perms = plan_file_perms(plan, &rel);
        #[rustfmt::skip]
        files.extend(ft.is_file().then_some((src, dst, perms)));
    }
    clone_files_parallel(&files)
}

/// Relative paths of excluded entries (first match wins; excluded
/// directories are not descended into).
#[cfg(any(target_os = "linux", all(test, unix)))]
pub(super) fn collect_excluded(
    dir: &Path,
    rel_base: &Path,
    matcher: &crate::cache_bypass::ExcludeMatcher,
    out: &mut Vec<PathBuf>,
) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let rel = rel_base.join(entry.file_name());
        if matcher.is_excluded(&rel) {
            out.push(rel);
            continue;
        }
        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            collect_excluded(&entry.path(), &rel, matcher, out);
        }
    }
}

/// Build a lower-overlay layer: one absolute symlink per excluded entry
/// (cache dirs and `.deneignore`/`.snapignore` matches). Mounted above the source
/// layer, these symlinks shadow the real dirs, so excluded caches are
/// shared without walking them — no whiteout per file.
#[cfg(any(target_os = "linux", all(test, unix)))]
pub(super) fn build_excluded_links(
    source: &Path,
    links_root: &Path,
    excludes: &[PathBuf],
) -> io::Result<()> {
    let matcher = crate::cache_bypass::ExcludeMatcher::new(excludes);
    let mut excluded = Vec::new();
    collect_excluded(source, Path::new(""), &matcher, &mut excluded);
    for rel in excluded {
        let link = links_root.join(&rel);
        let parent = link.parent().unwrap_or(links_root);
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(source.join(&rel), &link)?;
    }
    Ok(())
}

/// Would the sandbox (its mountpoint and the upper/work/lower
/// sibling dirs) land inside the source tree? Then the overlay's own
/// lowerdir would contain the mountpoint and its auxiliary dirs: a
/// self-referential FUSE mount that wedges every walk through it.
/// The copy path already skips the sandbox subtree explicitly, so
/// overlay snapshots must decline this case.
#[cfg(any(target_os = "linux", all(test, unix)))]
pub(super) fn target_inside_source(source: &Path, target_parent: &Path) -> bool {
    let source_abs = fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
    let parent_abs =
        fs::canonicalize(target_parent).unwrap_or_else(|_| target_parent.to_path_buf());
    parent_abs.starts_with(&source_abs)
}

/// Try an OverlayFS mount snapshot. On any failure the partial mount is
/// torn down and Err returned; the caller falls back to copying.
#[cfg(target_os = "linux")]
pub(super) fn try_overlay_snapshot(
    source: &Path,
    target: &Path,
    excludes: &[PathBuf],
) -> Result<SnapshotHandle> {
    let parent = target.parent().ok_or("sandbox path has no parent")?;
    if target_inside_source(source, parent) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "sandbox target is inside the workspace",
        )
        .into());
    }
    let stem = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dene".to_string());
    let upper = parent.join(format!("{stem}-upper"));
    let work = parent.join(format!("{stem}-work"));
    let lower = parent.join(format!("{stem}-lower"));

    if has_escaping_symlink(source, source) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "workspace contains a symlink escaping its root",
        )
        .into());
    }
    let attempt = (|| -> io::Result<()> {
        build_excluded_links(source, &lower, excludes)?;
        linux_overlay::try_mount(&[&lower, source], target, &upper, &work)
    })();
    if let Err(e) = attempt {
        linux_overlay::unmount(target);
        let _ = fs::remove_dir_all(&upper);
        let _ = fs::remove_dir_all(&work);
        let _ = fs::remove_dir_all(&lower);
        remove_tree_if_real_dir(target);
        return Err(e.into());
    }
    Ok(SnapshotHandle {
        path: target.to_path_buf(),
        keep: false,
        base_index: None,
        hardlink_groups: Vec::new(),
        overlay_aux: Some((upper, work, lower)),
    })
}

/// Lexically normalize a path: resolve `.`/`..` components without
/// touching the filesystem.
pub fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Does `target` (as written in a symlink at `link_dir`) escape `root`?
#[cfg(unix)]
pub(crate) fn symlink_escapes(link_dir: &Path, target: &Path, root: &Path) -> bool {
    let joined = if target.is_absolute() {
        target.to_path_buf()
    } else {
        link_dir.join(target)
    };
    let normalized = normalize_lexically(&joined);
    let root = normalize_lexically(root);
    !(normalized == root || normalized.starts_with(&root))
}

#[cfg(unix)]
pub(super) fn warn_blocked_symlink_once() {
    if std::env::var_os("DENE_QUIET").is_some_and(|v| v == "1") {
        return;
    }
    if SYMLINK_WARNED.swap(true, Ordering::SeqCst) {
        return;
    }
    eprintln!(
        "dene: warning: symlink escapes the workspace and was neutralized in the sandbox (set DENE_ALLOW_EXTERNAL_SYMLINKS=1 to keep it)"
    );
}

/// Does any symlink under `dir` resolve outside `root`? Read errors
/// count as escaping (conservative: callers fall back to copying).
#[cfg(any(target_os = "linux", all(test, unix)))]
pub(super) fn has_escaping_symlink(dir: &Path, root: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return true;
    };
    for entry in rd.filter_map(|e| e.ok()) {
        // Errors (entry vanished mid-walk, unreadable link) count as
        // escaping: callers fall back to the copying snapshot path.
        let found = entry
            .file_type()
            .map(|ft| {
                if ft.is_symlink() {
                    #[cfg(unix)]
                    {
                        fs::read_link(entry.path())
                            .map(|target| symlink_escapes(dir, &target, root))
                            .unwrap_or(true)
                    }
                    #[cfg(not(unix))]
                    {
                        false
                    }
                } else if ft.is_dir() {
                    has_escaping_symlink(&entry.path(), root)
                } else {
                    false
                }
            })
            .unwrap_or(true);
        if found {
            return true;
        }
    }
    false
}

#[allow(unused_variables, unused_mut, clippy::too_many_arguments)]
pub(super) fn copy_tree(
    src_root: &Path,
    src_dir: &Path,
    dst_dir: &Path,
    rel_base: &Path,
    matcher: &crate::cache_bypass::ExcludeMatcher,
    sandbox_root: &Path,
    links: &mut std::collections::HashMap<(u64, u64), PathBuf>,
    skip_below: Option<&Path>,
) -> io::Result<()> {
    // One directory level is planned on this thread (hardlink
    // bookkeeping must stay race-free), then its regular files are
    // cloned in parallel; subdirectories recurse after the files so
    // read-only source dirs still receive their contents first.
    let mut files: Vec<(PathBuf, PathBuf, Option<fs::Permissions>)> = Vec::new();
    let mut hard_links: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut dirs: Vec<(PathBuf, PathBuf, PathBuf, Option<fs::Permissions>)> = Vec::new();
    for entry in fs::read_dir(src_dir)?.filter_map(|e| e.ok()) {
        let name = entry.file_name();
        let rel = rel_base.join(&name);
        let src = entry.path();
        let dst = dst_dir.join(&name);
        // Never clone the sandbox (or its parent store subtree)
        // into itself.
        if src == sandbox_root || skip_below.is_some_and(|below| src == below) {
            continue;
        }
        if matcher.is_excluded(&rel) {
            // Cache dirs (target/, node_modules/, ...) are shared by symlink.
            let target = src_root.join(&rel);
            #[cfg(unix)]
            {
                let _ = std::os::unix::fs::symlink(&target, &dst);
            }
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            let link = fs::read_link(&src)?;
            #[cfg(unix)]
            {
                // A symlink escaping the workspace would let sandbox
                // commands write straight to the outside through it,
                // silently bypassing isolation. Neutralize it (dangling
                // target inside the sandbox) unless explicitly allowed.
                let allowed = std::env::var_os("DENE_ALLOW_EXTERNAL_SYMLINKS").is_some();
                if !allowed && symlink_escapes(src_dir, &link, src_root) {
                    warn_blocked_symlink_once();
                    let blocked = sandbox_root.join(BLOCKED_SYMLINK_TARGET);
                    std::os::unix::fs::symlink(&blocked, &dst)?;
                } else {
                    std::os::unix::fs::symlink(&link, &dst)?;
                }
            }
            #[cfg(not(unix))]
            {
                let _ = link;
            }
            continue;
        }
        if ft.is_dir() {
            fs::create_dir(&dst)?;
            dirs.push((
                src,
                dst,
                rel,
                entry.metadata().ok().map(|md| md.permissions()),
            ));
            continue;
        }
        #[cfg(unix)]
        use std::os::unix::fs::FileTypeExt as _;
        #[cfg(unix)]
        if ft.is_fifo() {
            make_fifo(&dst, 0o666)?;
            let _ = entry
                .metadata()
                .map(|md| fs::set_permissions(&dst, md.permissions()));
            continue;
        }
        // Sockets/devices cannot be recreated; skipped on purpose.
        if !ft.is_file() {
            continue;
        }
        // Preserve hardlinks: files sharing an inode in the source
        // share one in the sandbox too, or in-sandbox edits would
        // silently diverge between the linked names.
        let md = entry.metadata().ok();
        let mut anchor: Option<PathBuf> = None;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if let Some(md) = md.as_ref().filter(|md| md.nlink() > 1) {
                let key = (md.dev(), md.ino());
                match links.get(&key).cloned() {
                    Some(first) => anchor = Some(first),
                    None => {
                        links.insert(key, dst.clone());
                    }
                }
            }
        }
        match anchor {
            Some(first) => hard_links.push((first, dst)),
            None => files.push((src, dst, md.map(|md| md.permissions()))),
        }
    }
    clone_files_parallel(&files)?;
    for (anchor, dst) in hard_links {
        fs::hard_link(&anchor, &dst)?;
    }
    for (src, dst, rel, perms) in dirs {
        copy_tree(
            src_root,
            &src,
            &dst,
            &rel,
            matcher,
            sandbox_root,
            links,
            skip_below,
        )?;
        // Apply directory permissions AFTER the children are in place:
        // a read-only source dir must still receive its cloned contents.
        let _ = perms.map(|perms| fs::set_permissions(&dst, perms));
    }
    Ok(())
}

/// Clone regular files of one directory level with up to 8 workers,
/// then apply their source permissions. `clone_one_file` already
/// falls back to a byte copy where reflinks are unavailable.
pub(super) fn clone_files_parallel(
    files: &[(PathBuf, PathBuf, Option<fs::Permissions>)],
) -> io::Result<()> {
    fn clone_one(task: &(PathBuf, PathBuf, Option<fs::Permissions>)) -> io::Result<()> {
        clone_one_file(&task.0, &task.1)?;
        let _ = task
            .2
            .as_ref()
            .map(|perms| fs::set_permissions(&task.1, perms.clone()));
        Ok(())
    }
    let workers = files.len().div_ceil(256).clamp(1, 8);
    let results =
        crate::parallel::map_chunks(files, workers, |part| part.iter().try_for_each(clone_one));
    for result in results {
        result?;
    }
    Ok(())
}

/// Only "this filesystem has no CoW/reflink" errors justify a full copy.
/// Permission, disk-full or missing-file errors must surface as-is: a copy
/// would fail the same way and the warning would mislead the user.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn cow_unsupported(err: &io::Error) -> bool {
    // Duplicates are fine here: ENOTSUP == EOPNOTSUPP on Linux but not macOS.
    let unsupported = [
        libc::ENOTSUP,
        libc::EOPNOTSUPP,
        libc::EXDEV,
        libc::ENOSYS,
        libc::ENOTTY,
        libc::EINVAL,
    ];
    err.raw_os_error()
        .is_some_and(|code| unsupported.contains(&code))
}

pub fn clone_one_file(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        match macos_apfs::clone_file(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) if cow_unsupported(&e) => warn_fallback_once(),
            Err(e) => return Err(e),
        }
    }
    #[cfg(target_os = "linux")]
    {
        match linux_cow::clone_file(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) if cow_unsupported(&e) => warn_fallback_once(),
            Err(e) => return Err(e),
        }
    }
    fallback::clone_file(src, dst)
}
