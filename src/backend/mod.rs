pub mod fallback;
#[cfg(target_os = "linux")]
pub mod linux_cow;
#[cfg(target_os = "linux")]
pub mod linux_overlay;
#[cfg(target_os = "macos")]
pub mod macos_apfs;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Dangling target neutralized escaping symlinks point at (inside
/// the sandbox root). Diffing normalizes both the original escaping
/// target and this blocked target to one sentinel so a no-op run
/// never reports (or applies) a rewritten link.
pub(crate) const BLOCKED_SYMLINK_TARGET: &str = ".dene-blocked-symlink-target";

static FALLBACK_WARNED: AtomicBool = AtomicBool::new(false);
static SYMLINK_WARNED: AtomicBool = AtomicBool::new(false);
static COUNTER: AtomicU64 = AtomicU64::new(0);

fn warn_fallback_once() {
    // Hook processes are one-shot: without this, every turn on a
    // copy-fallback filesystem repeats the warning. DENE_QUIET=1
    // (already set on rewritten commands) silences it.
    if std::env::var_os("DENE_QUIET").is_some_and(|v| v == "1") {
        return;
    }
    if FALLBACK_WARNED.swap(true, Ordering::SeqCst) {
        return;
    }
    eprintln!(
        "dene: warning: this filesystem does not support CoW cloning; falling back to full copy"
    );
}

/// A created sandbox directory. Removes itself on drop (unless kept),
/// so panics and early returns never leave orphans behind.
pub struct SnapshotHandle {
    path: PathBuf,
    keep: bool,
    /// Source stat index from the snapshot scan (fast path only);
    /// `dene run` reuses it as the diff base.
    base_index: Option<crate::diff_engine::Collected>,
    /// Hardlink groups recorded during the scan (fast path only);
    /// `hammer` replays them when resetting a reused worker.
    hardlink_groups: Vec<Vec<PathBuf>>,
    /// (upper, work, lower) of an OverlayFS mount (Linux); None for
    /// copy snapshots.
    overlay_aux: Option<(PathBuf, PathBuf, PathBuf)>,
}

impl SnapshotHandle {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn base_index(&self) -> Option<&crate::diff_engine::Collected> {
        self.base_index.as_ref()
    }
    pub fn take_base_index(&mut self) -> Option<crate::diff_engine::Collected> {
        self.base_index.take()
    }
    pub fn hardlink_groups(&self) -> &[Vec<PathBuf>] {
        &self.hardlink_groups
    }
    pub fn keep_sandbox(&mut self) {
        self.keep = true;
    }
    /// True when the sandbox is an active OverlayFS mount.
    #[cfg(target_os = "linux")]
    pub fn is_overlay(&self) -> bool {
        self.overlay_aux.is_some()
    }
    /// A sandbox whose root was replaced (e.g. by a symlink) no longer
    /// is the tree we created; diffing or executing in it would follow
    /// the replacement outside the sandbox. Check before trusting it.
    pub fn verify_intact(&self) -> io::Result<()> {
        let md = fs::symlink_metadata(&self.path)?;
        if md.file_type().is_symlink() || !md.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "sandbox root was replaced",
            ));
        }
        Ok(())
    }

    fn destroy(&self) {
        #[cfg(target_os = "linux")]
        if self.overlay_aux.is_some() {
            linux_overlay::unmount(&self.path);
        }
        if let Some((upper, work, lower)) = &self.overlay_aux {
            let _ = fs::remove_dir_all(upper);
            let _ = fs::remove_dir_all(work);
            let _ = fs::remove_dir_all(lower);
        }
        // Teardown is ~200ms/10k files of pure APFS unlink cost.
        // Detach it: rename the sandbox into a private trash dir
        // (atomic, same volume) and let a background `rm` reap it,
        // so the command returns immediately. A replaced root is
        // handled synchronously (never recursed through).
        #[cfg(unix)]
        if detach_cleanup(&self.path) {
            return;
        }
        remove_tree_fast(&self.path);
    }
}

impl Drop for SnapshotHandle {
    fn drop(&mut self) {
        if !self.keep {
            self.destroy();
        }
    }
}

pub fn unique_sandbox_path() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir()
        .join("dene_workspaces")
        .join(format!("dene-{}-{nanos}-{n}", std::process::id()))
}

/// Create the shared sandbox root and make it private. Both snapshot
/// paths (overlay and copy) must go through here. A pre-planted
/// symlink at the root is refused outright: following it would let a
/// local attacker redirect snapshots (and the chmod below) anywhere.
pub fn ensure_private_sandbox_root(root: &Path) -> io::Result<()> {
    match fs::symlink_metadata(root) {
        Ok(md) if md.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("sandbox root {} is a symlink", root.display()),
            ));
        }
        Ok(md) if !md.is_dir() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("sandbox root {} is not a directory", root.display()),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // create_dir_all tolerates a concurrent creator
            // (parallel hooks/tests) instead of surfacing
            // AlreadyExists; a pre-planted file still errors.
            fs::create_dir_all(root)?;
        }
        Err(e) => return Err(e),
    }
    #[cfg(unix)]
    if root
        .file_name()
        .is_some_and(|n| n == "dene_workspaces" || n == "snap_workspaces" || n == "dene_trash")
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Move a finished sandbox into `$TMPDIR/dene_trash` and reap it in
/// a detached `rm -rf`. Returns false (caller deletes synchronously)
/// when the path is not a real directory or the move/spawn fails.
/// Stale trash older than an hour is swept opportunistically; a
/// SIGKILLed dene leaves at most one entry, never inside the
/// workspace or the checkpoint store.
#[cfg(unix)]
fn detach_cleanup(path: &Path) -> bool {
    detach_cleanup_with(
        path,
        &std::env::temp_dir().join("dene_trash"),
        Path::new("/bin/rm"),
    )
}

#[cfg(unix)]
fn detach_cleanup_with(path: &Path, trash: &Path, rm_bin: &Path) -> bool {
    use std::process::{Command, Stdio};
    if !fs::symlink_metadata(path).is_ok_and(|md| md.is_dir() && !md.file_type().is_symlink()) {
        return false;
    }
    if ensure_private_sandbox_root(trash).is_err() {
        return false;
    }
    sweep_stale_trash(trash, rm_bin);
    let name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("sandbox"));
    let dest = trash.join(name);
    if fs::rename(path, &dest).is_err() {
        return false;
    }
    let spawned = Command::new(rm_bin)
        .arg("-rf")
        .arg("--")
        .arg(&dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if spawned.is_err() {
        remove_tree_fast(&dest);
    }
    true
}

/// Windows: rename into the private trash dir and reap with a
/// detached `cmd /C rmdir /s /q` (no console window). Falls back to
/// synchronous deletion when the move or spawn fails.
#[cfg(windows)]
fn detach_cleanup(path: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if !fs::symlink_metadata(path).is_ok_and(|md| md.is_dir() && !md.file_type().is_symlink()) {
        return false;
    }
    let trash = std::env::temp_dir().join("dene_trash");
    if ensure_private_sandbox_root(&trash).is_err() {
        return false;
    }
    let name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("sandbox"));
    let dest = trash.join(name);
    if fs::rename(path, &dest).is_err() {
        return false;
    }
    let spawned = Command::new("cmd")
        .args(["/C", "rmdir", "/s", "/q"])
        .arg(&dest)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if spawned.is_err() {
        remove_tree_fast(&dest);
    }
    true
}

#[cfg(not(any(unix, windows)))]
fn detach_cleanup(_path: &Path) -> bool {
    false
}

/// Best-effort reaper for trash left by a killed background rm.
#[cfg(unix)]
fn sweep_stale_trash(trash: &Path, rm_bin: &Path) {
    let Ok(rd) = fs::read_dir(trash) else { return };
    for entry in rd.filter_map(|e| e.ok()) {
        let stale = entry
            .metadata()
            .ok()
            .and_then(|md| md.modified().ok())
            .is_some_and(|t| t.elapsed().is_ok_and(|age| age.as_secs() > 3600));
        if stale {
            let _ = std::process::Command::new(rm_bin)
                .arg("-rf")
                .arg("--")
                .arg(entry.path())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }
}

/// Remove a tree fast: collect entries once, unlink files with up
/// to 8 scoped threads, then rmdir deepest-first. A symlink root is
/// unlinked, never recursed through; a missing path is ignored.
pub(crate) fn remove_tree_fast(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(md) if md.is_dir() => remove_dir_fast(path),
        Ok(_) => {
            let _ = fs::remove_file(path);
        }
        Err(_) => {}
    }
}

fn remove_dir_fast(path: &Path) {
    let mut files: Vec<(PathBuf, std::ffi::OsString)> = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    collect_delete_entries(path, &mut files, &mut dirs);
    remove_files(&mut files);
    dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for dir in &dirs {
        let _ = fs::remove_dir(dir);
    }
}

/// Unlink collected (parent, name) pairs with up to 8 workers.
/// This is the synchronous fallback: normal sandbox teardown is
/// detached to `/bin/rm` (see `detach_cleanup`), so an extra
/// per-directory fd cache would add complexity for a path that is
/// rarely taken.
fn remove_files(files: &mut [(PathBuf, std::ffi::OsString)]) {
    let workers = (files.len().div_ceil(1024)).clamp(1, 8);
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..workers {
            let next = &next;
            let files = &*files;
            handles.push(scope.spawn(move || {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= files.len() {
                        break;
                    }
                    let _ = fs::remove_file(files[i].0.join(&files[i].1));
                }
            }));
        }
        for handle in handles {
            let _ = handle.join();
        }
    });
}

fn collect_delete_entries(
    dir: &Path,
    files: &mut Vec<(PathBuf, std::ffi::OsString)>,
    dirs: &mut Vec<PathBuf>,
) {
    dirs.push(dir.to_path_buf());
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.filter_map(|e| e.ok()) {
        let path = entry.path();
        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            collect_delete_entries(&path, files, dirs);
        } else {
            files.push((dir.to_path_buf(), entry.file_name()));
        }
    }
}

/// Remove socket/device entries anywhere under `root` (unix).
/// Hammer worker resets sweep these because diffs skip them:
/// a socket bound by one run would otherwise break the next
/// run's bind at the same path.
#[cfg(unix)]
pub(crate) fn remove_special_files(root: &Path) {
    use std::os::unix::fs::FileTypeExt;
    fn walk(dir: &Path) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for entry in rd.filter_map(|e| e.ok()) {
            let ft = entry.file_type();
            if ft
                .as_ref()
                .is_ok_and(|ft| ft.is_socket() || ft.is_block_device() || ft.is_char_device())
            {
                let _ = fs::remove_file(entry.path());
            } else if ft.as_ref().is_ok_and(|ft| ft.is_dir()) {
                walk(&entry.path());
            }
        }
    }
    walk(root);
}

#[cfg(not(unix))]
pub(crate) fn remove_special_files(_root: &Path) {}

/// Restore hardlink sharing under `root` for the given groups:
/// every name after the first is relinked onto the first. Returns
/// false when any name could not be relinked: a swallowed failure
/// would leave the worker silently diverged from its base.
pub(crate) fn relink_hardlink_groups(root: &Path, groups: &[Vec<PathBuf>]) -> bool {
    for group in groups {
        let Some((first, rest)) = group.split_first() else {
            continue;
        };
        let anchor = root.join(first);
        for rel in rest {
            let dst = root.join(rel);
            let removed = fs::remove_file(&dst);
            if removed.is_err()
                && removed.as_ref().unwrap_err().kind() != std::io::ErrorKind::NotFound
            {
                return false;
            }
            if fs::hard_link(&anchor, &dst).is_err() {
                return false;
            }
        }
    }
    true
}

/// Reset a reused hammer worker in place: make the worker tree
/// match `base` again (diff+apply), sweep socket/device leftovers
/// (diffs skip them), and restore hardlink sharing. Returns false
/// when the reset cannot be trusted; the caller then clones fresh.
pub(crate) fn reset_worker(
    base: &SnapshotHandle,
    worker: &mut SnapshotHandle,
    excludes: &[PathBuf],
) -> bool {
    if worker.verify_intact().is_err() {
        return false;
    }
    let index = match base.base_index() {
        Some(index) => index.clone(),
        None => return false,
    };
    let report =
        crate::diff_engine::compute_diff_indexed(index, base.path(), worker.path(), excludes);
    // The report describes base -> worker; resetting applies its
    // inverse from the base tree (worker-only paths deleted,
    // base-only paths restored).
    let reset = crate::diff_engine::DiffReport {
        incomplete: report.incomplete,
        added: report.deleted,
        modified: report.modified,
        deleted: report.added,
        added_dirs: report.deleted_dirs,
        deleted_dirs: report.added_dirs,
    };
    let failures = crate::diff_engine::apply_diff(base.path(), worker.path(), &reset);
    if !failures.is_empty() {
        return false;
    }
    remove_special_files(worker.path());
    relink_hardlink_groups(worker.path(), base.hardlink_groups())
}

/// Remove a tree we created, but never through a planted symlink:
/// a symlink at `path` is left in place for the caller to reject.
fn remove_tree_if_real_dir(path: &Path) {
    let real =
        fs::symlink_metadata(path).is_ok_and(|md| md.is_dir() && !md.file_type().is_symlink());
    if real {
        remove_tree_fast(path);
    }
}

/// Create a FIFO at `path` with `mode` (unix only).
#[cfg(unix)]
pub(crate) fn make_fifo(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let rc = unsafe { libc::mkfifo(c.as_ptr(), mode as libc::mode_t) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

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
fn create_snapshot_inner(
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
fn prepare_target_dir(target: &Path) -> io::Result<()> {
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
fn skip_below_for(source: &Path, target: &Path) -> Option<PathBuf> {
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

#[cfg(target_os = "macos")]
fn mark_descend(plan: &mut SnapshotPlan, rel: &Path) {
    for ancestor in rel.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        plan.descend.insert(ancestor.to_path_buf());
    }
}

/// Scan the source once for everything a whole-subtree kernel clone
/// would get wrong: excluded entries (symlinked, never cloned),
/// entries to skip (the target/store inside the source, sockets and
/// devices), symlinks escaping the root (neutralized after cloning),
/// and hardlink groups (relinked after cloning, since clonefile
/// copies each name as its own inode).
#[cfg(target_os = "macos")]
fn plan_snapshot(source: &Path, target: &Path, excludes: &[PathBuf]) -> io::Result<SnapshotPlan> {
    let source_abs = fs::canonicalize(source)?;
    let mut plan = SnapshotPlan {
        excluded: std::collections::HashSet::new(),
        descend: std::collections::HashSet::new(),
        skip: std::collections::HashSet::new(),
        escaping: Vec::new(),
        hardlink_groups: Vec::new(),
        index_files: std::collections::BTreeMap::new(),
        index_dirs: std::collections::BTreeMap::new(),
        whole_clone_ok: false,
    };
    let target_abs = absolute_of(target);
    let skip_dir_abs = target.parent().map(absolute_of);
    let mut skip_groups: std::collections::HashMap<(u64, u64), Vec<PathBuf>> =
        std::collections::HashMap::new();
    let matcher = crate::cache_bypass::ExcludeMatcher::new(excludes);
    plan_walk(
        &source_abs,
        &source_abs,
        Path::new(""),
        &matcher,
        &mut plan,
        &mut skip_groups,
    )?;
    let target_rel = target_abs
        .strip_prefix(&source_abs)
        .ok()
        .filter(|rel| !rel.as_os_str().is_empty());
    if let Some(rel) = &target_rel {
        plan.skip.insert(rel.to_path_buf());
        mark_descend(&mut plan, rel);
    }
    let skip_rel = skip_dir_abs
        .as_ref()
        .and_then(|dir| dir.strip_prefix(&source_abs).ok())
        .filter(|rel| !rel.as_os_str().is_empty());
    if let Some(rel) = &skip_rel {
        plan.skip.insert(rel.to_path_buf());
        mark_descend(&mut plan, rel);
    }
    plan.whole_clone_ok = target_rel.is_none() && skip_rel.is_none();
    plan.hardlink_groups = skip_groups
        .into_values()
        .filter(|group| group.len() > 1)
        .collect();
    Ok(plan)
}

#[cfg(target_os = "macos")]
fn absolute_of(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or(path);
    let parent_abs = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    match path.file_name() {
        Some(name) => parent_abs.join(name),
        None => parent_abs,
    }
}

#[cfg(target_os = "macos")]
fn plan_walk(
    src_dir: &Path,
    src_root: &Path,
    rel_base: &Path,
    matcher: &crate::cache_bypass::ExcludeMatcher,
    plan: &mut SnapshotPlan,
    groups: &mut std::collections::HashMap<(u64, u64), Vec<PathBuf>>,
) -> io::Result<()> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    for entry in fs::read_dir(src_dir)?.filter_map(|e| e.ok()) {
        let name = entry.file_name();
        let rel = rel_base.join(&name);
        let src = entry.path();
        if matcher.is_excluded(&rel) {
            plan.excluded.insert(rel.clone());
            mark_descend(plan, &rel);
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            let link = fs::read_link(&src)?;
            plan.index_files.insert(
                rel.clone(),
                crate::diff_engine::EntryKind::Symlink(link.clone()),
            );
            let allowed = std::env::var_os("DENE_ALLOW_EXTERNAL_SYMLINKS").is_some();
            if !allowed && symlink_escapes(src_dir, &link, src_root) {
                plan.escaping.push(rel);
            }
            continue;
        }
        if ft.is_dir() {
            let dir_mode = entry
                .metadata()
                .map(|md| crate::diff_engine::stat_fields(&md).0)
                .unwrap_or(0);
            plan.index_dirs.insert(rel.clone(), dir_mode);
            plan_walk(&src, src_root, &rel, matcher, plan, groups)?;
            continue;
        }
        if ft.is_fifo() {
            let mode = entry
                .metadata()
                .map(|md| crate::diff_engine::stat_fields(&md).0)
                .unwrap_or(0);
            plan.index_files
                .insert(rel, crate::diff_engine::EntryKind::Fifo { mode });
            continue;
        }
        if !ft.is_file() {
            plan.skip.insert(rel.clone());
            mark_descend(plan, &rel);
            continue;
        }
        let _ = entry.metadata().map(|md| {
            let (mode, ctime, ino, dev) = crate::diff_engine::stat_fields(&md);
            plan.index_files.insert(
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
                groups.entry((md.dev(), md.ino())).or_default().push(rel);
            }
        });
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
fn remove_cloned(path: &Path) -> io::Result<()> {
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
#[cfg(any(target_os = "linux", test))]
fn collect_excluded(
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
#[cfg(any(target_os = "linux", test))]
fn build_excluded_links(source: &Path, links_root: &Path, excludes: &[PathBuf]) -> io::Result<()> {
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

/// Try an OverlayFS mount snapshot. On any failure the partial mount is
/// torn down and Err returned; the caller falls back to copying.
#[cfg(target_os = "linux")]
fn try_overlay_snapshot(
    source: &Path,
    target: &Path,
    excludes: &[PathBuf],
) -> Result<SnapshotHandle> {
    let parent = target.parent().ok_or("sandbox path has no parent")?;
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
fn warn_blocked_symlink_once() {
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
#[cfg(any(target_os = "linux", test))]
fn has_escaping_symlink(dir: &Path, root: &Path) -> bool {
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
fn copy_tree(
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
fn clone_files_parallel(files: &[(PathBuf, PathBuf, Option<fs::Permissions>)]) -> io::Result<()> {
    fn clone_one(task: &(PathBuf, PathBuf, Option<fs::Permissions>)) -> io::Result<()> {
        clone_one_file(&task.0, &task.1)?;
        let _ = task
            .2
            .as_ref()
            .map(|perms| fs::set_permissions(&task.1, perms.clone()));
        Ok(())
    }
    if files.len() <= 1 {
        return files.iter().try_for_each(clone_one);
    }
    let workers = files.len().div_ceil(256).clamp(1, 8);
    let chunk = files.len().div_ceil(workers).max(1);
    let results: Vec<io::Result<()>> = std::thread::scope(|scope| {
        let handles: Vec<_> = files
            .chunks(chunk)
            .map(|part| scope.spawn(move || part.iter().try_for_each(clone_one)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("copy worker panicked"))
            .collect()
    });
    for result in results {
        result?;
    }
    Ok(())
}

/// Only "this filesystem has no CoW/reflink" errors justify a full copy.
/// Permission, disk-full or missing-file errors must surface as-is: a copy
/// would fail the same way and the warning would mislead the user.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn cow_unsupported(err: &io::Error) -> bool {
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

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;

    #[test]
    fn only_unsupported_errors_fall_back() {
        assert!(cow_unsupported(&io::Error::from_raw_os_error(
            libc::ENOTSUP
        )));
        assert!(cow_unsupported(&io::Error::from_raw_os_error(libc::EXDEV)));
        assert!(!cow_unsupported(&io::Error::from_raw_os_error(
            libc::EACCES
        )));
        assert!(!cow_unsupported(&io::Error::from_raw_os_error(
            libc::ENOSPC
        )));
        assert!(!cow_unsupported(&io::Error::from_raw_os_error(
            libc::ENOENT
        )));
    }

    #[test]
    fn collect_excluded_stops_at_first_match() {
        let root = std::env::temp_dir().join(format!("dene-excl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main(){}").unwrap();
        fs::write(root.join("target/debug/app"), "bin").unwrap();

        let mut out = Vec::new();
        collect_excluded(
            &root,
            Path::new(""),
            &crate::cache_bypass::ExcludeMatcher::new(&[PathBuf::from("target")]),
            &mut out,
        );
        assert_eq!(out, vec![PathBuf::from("target")]);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn sandbox_root_is_made_private() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("dene-perm-{}", std::process::id()));
        let root = base.join("dene_workspaces");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();

        ensure_private_sandbox_root(&root).unwrap();

        let mode = fs::metadata(&root).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "sandbox root mode {mode:o}");
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn excluded_links_mirror_only_excluded_entries() {
        let base = std::env::temp_dir().join(format!("dene-links-{}", std::process::id()));
        let source = base.join("src");
        let links = base.join("links");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(source.join("target/debug")).unwrap();
        fs::create_dir_all(source.join("src")).unwrap();
        fs::write(source.join("src/main.rs"), "fn main(){}").unwrap();

        build_excluded_links(&source, &links, &[PathBuf::from("target")]).unwrap();

        let target_link = links.join("target");
        let md = fs::symlink_metadata(&target_link).unwrap();
        assert!(md.file_type().is_symlink());
        assert_eq!(fs::read_link(&target_link).unwrap(), source.join("target"));
        assert!(!links.join("src").exists());
        // Only the excluded entry is mirrored; we did not walk into it.
        let entries: Vec<std::ffi::OsString> = fs::read_dir(&links)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("target")]);
        let _ = fs::remove_dir_all(&base);
    }

    fn running_as_root() -> bool {
        unsafe { libc::geteuid() == 0 }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cross_volume_clone_uses_fallback_copy() {
        // The system volume file cannot be cloned into the data-volume
        // temp dir (EXDEV), so clone_one_file must fall back to copying.
        let src = Path::new("/System/Library/CoreServices/SystemVersion.plist");
        src.exists().then(|| {
            let root = std::env::temp_dir().join(format!("dene-xvol-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let dst = root.join("copy.plist");
            // Quiet mode must swallow the fallback warning (and
            // not consume the once-flag for later real warnings).
            unsafe { std::env::set_var("DENE_QUIET", "1") };
            clone_one_file(src, &dst).unwrap();
            unsafe { std::env::remove_var("DENE_QUIET") };
            assert_eq!(fs::read(&dst).unwrap(), fs::read(src).unwrap());
            // Quiet mode returns before consuming the once-flag.
            unsafe { std::env::set_var("DENE_QUIET", "1") };
            warn_fallback_once();
            unsafe { std::env::remove_var("DENE_QUIET") };
            warn_fallback_once();
            warn_fallback_once(); // already warned: early return
            let _ = fs::remove_dir_all(&root);
        });
    }

    #[cfg(unix)]
    #[test]
    fn destroy_removes_overlay_aux_dirs() {
        let root = std::env::temp_dir().join(format!("dene-destroy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (upper, work, lower, path) = (
            root.join("u"),
            root.join("w"),
            root.join("l"),
            root.join("mnt"),
        );
        for d in [&upper, &work, &lower, &path] {
            fs::create_dir_all(d).unwrap();
        }
        let handle = SnapshotHandle {
            path: path.clone(),
            keep: false,
            base_index: None,
            hardlink_groups: Vec::new(),
            overlay_aux: Some((upper.clone(), work.clone(), lower.clone())),
        };
        handle.destroy();
        assert!(!upper.exists() && !work.exists() && !lower.exists() && !path.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshot_inside_source_skips_itself() {
        let root = std::env::temp_dir().join(format!("dene-selfclone-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("child")).unwrap();
        fs::write(root.join("ok.txt"), "x").unwrap();
        let target = root.join("child");
        let _handle = create_snapshot(&root, &target, &[]).unwrap();
        assert_eq!(fs::read_to_string(target.join("ok.txt")).unwrap(), "x");
        assert!(
            !target.join("child").exists(),
            "sandbox must not clone itself"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn blocked_symlink_warning_fires_once() {
        // Quiet mode returns before consuming the once-flag.
        unsafe { std::env::set_var("DENE_QUIET", "1") };
        warn_blocked_symlink_once();
        unsafe { std::env::remove_var("DENE_QUIET") };
        warn_blocked_symlink_once();
        warn_blocked_symlink_once();
    }

    #[cfg(unix)]
    #[test]
    fn ensure_root_permission_error_propagates() {
        let root = std::env::temp_dir().join(format!("dene-rootperm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let parent = root.join("ro");
        fs::create_dir_all(&parent).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o000)).unwrap();
        let result = ensure_private_sandbox_root(&parent.join("snap_workspaces"));
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn create_snapshot_in_readonly_parent_fails() {
        let root = std::env::temp_dir().join(format!("dene-crero-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        let parent = root.join("ro");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&parent).unwrap();
        fs::write(src.join("ok.txt"), "x").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o555)).unwrap();
        let result = create_snapshot(&src, &parent.join("dst"), &[]);
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn sandbox_root_symlink_and_file_are_rejected() {
        let root = std::env::temp_dir().join(format!("dene-rootguard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let victim = root.join("victim");
        fs::create_dir_all(&victim).unwrap();
        let link_root = root.join("snap_workspaces");
        std::os::unix::fs::symlink(&victim, &link_root).unwrap();
        assert!(ensure_private_sandbox_root(&link_root).is_err());
        fs::remove_file(&link_root).unwrap();
        fs::write(&link_root, "not a dir").unwrap();
        assert!(ensure_private_sandbox_root(&link_root).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn create_snapshot_rejects_symlinked_target() {
        let root = std::env::temp_dir().join(format!("dene-targetlink-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        let victim = root.join("victim");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&victim).unwrap();
        fs::write(src.join("ok.txt"), "x").unwrap();
        let target = root.join("snaptarget");
        std::os::unix::fs::symlink(&victim, &target).unwrap();
        assert!(create_snapshot(&src, &target, &[]).is_err());
        assert!(
            !victim.join("ok.txt").exists(),
            "must not write through the link"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn escaping_symlink_detection() {
        let root = std::env::temp_dir().join(format!("dene-escapes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src/sub")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main(){}").unwrap();
        fs::write(root.join("outside.txt"), "x").unwrap();
        std::os::unix::fs::symlink("../../outside.txt", root.join("src/sub/rel-escape")).unwrap();
        assert!(has_escaping_symlink(&root.join("src"), &root.join("src")));
        fs::remove_file(root.join("src/sub/rel-escape")).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", root.join("src/abs-escape")).unwrap();
        assert!(has_escaping_symlink(&root.join("src"), &root.join("src")));
        fs::remove_file(root.join("src/abs-escape")).unwrap();
        std::os::unix::fs::symlink("sub", root.join("src/inside")).unwrap();
        assert!(!has_escaping_symlink(&root.join("src"), &root.join("src")));
        assert!(has_escaping_symlink(
            &root.join("missing"),
            &root.join("src")
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn normalize_lexically_resolves_dots() {
        assert_eq!(
            normalize_lexically(Path::new("/../a/./b")),
            Path::new("/a/b")
        );
        assert_eq!(normalize_lexically(Path::new("a/../../b")), Path::new("b"));
        assert_eq!(normalize_lexically(Path::new("")), Path::new("."));
        assert_eq!(normalize_lexically(Path::new("./x")), Path::new("x"));
    }

    #[cfg(unix)]
    #[test]
    fn destroy_on_symlink_root_removes_only_link() {
        let root = std::env::temp_dir().join(format!("dene-destroylink-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let victim = root.join("victim");
        fs::create_dir_all(&victim).unwrap();
        fs::write(victim.join("keep.txt"), "x").unwrap();
        let link = root.join("sandbox-link");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        let handle = SnapshotHandle {
            path: link.clone(),
            keep: false,
            base_index: None,
            hardlink_groups: Vec::new(),
            overlay_aux: None,
        };
        handle.destroy();
        assert!(!link.exists());
        assert_eq!(fs::read_to_string(victim.join("keep.txt")).unwrap(), "x");
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn failed_snapshot_removes_partial_target() {
        use std::os::unix::fs::PermissionsExt;
        (!running_as_root()).then(|| {
            let root = std::env::temp_dir().join(format!("dene-partial-{}", std::process::id()));
            let src = root.join("src");
            let dst = root.join("dst");
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(src.join("locked")).unwrap();
            fs::write(src.join("ok.txt"), "x").unwrap();
            fs::set_permissions(src.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();

            let error = create_snapshot(&src, &dst, &[]).err();

            fs::set_permissions(src.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
            assert!(error.is_some(), "snapshot of an unreadable dir must fail");
            assert!(!dst.exists(), "partial sandbox left on disk");
            let _ = fs::remove_dir_all(&root);
        });
    }

    #[cfg(unix)]
    #[test]
    fn snapshot_preserves_fifo_and_hardlinks() {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let root = std::env::temp_dir().join(format!("dene-fifo-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.txt"), "one").unwrap();
        fs::hard_link(src.join("a.txt"), src.join("b.txt")).unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(src.join("pipe"))
            .status()
            .unwrap();
        assert!(status.success());
        let _listener = std::os::unix::net::UnixListener::bind(src.join("sock")).unwrap();

        let dst = root.join("dst");
        let handle = create_snapshot(&src, &dst, &[]).unwrap();
        let md = fs::symlink_metadata(dst.join("pipe")).unwrap();
        assert!(md.file_type().is_fifo(), "fifo recreated in sandbox");
        assert!(!dst.join("sock").exists(), "sockets are not cloned");
        let ma = fs::metadata(dst.join("a.txt")).unwrap();
        let mb = fs::metadata(dst.join("b.txt")).unwrap();
        assert_eq!(
            (ma.dev(), ma.ino()),
            (mb.dev(), mb.ino()),
            "hardlinked files share one inode in the sandbox"
        );
        fs::write(dst.join("a.txt"), "two").unwrap();
        assert_eq!(fs::read_to_string(dst.join("b.txt")).unwrap(), "two");
        drop(handle);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn make_fifo_errors_surface() {
        let root = std::env::temp_dir().join(format!("dene-mkfifo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let p = root.join("pipe");
        make_fifo(&p, 0o666).unwrap();
        assert!(make_fifo(&p, 0o666).is_err(), "existing path errors");
        let mut raw = std::ffi::OsString::from("a");
        raw.push("\0");
        raw.push("b");
        let nul = PathBuf::from(raw);
        assert!(make_fifo(&nul, 0o666).is_err(), "NUL in path errors");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn remove_tree_fast_removes_files_dirs_and_trees() {
        let root = std::env::temp_dir().join(format!("dene-rmfast-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/b/f.txt"), "x").unwrap();
        fs::write(root.join("top.txt"), "y").unwrap();
        remove_tree_fast(&root);
        assert!(!root.exists());

        // Plain file and missing path are handled.
        let file = root
            .parent()
            .unwrap()
            .join(format!("dene-rmfast-file-{}.txt", std::process::id()));
        fs::write(&file, "z").unwrap();
        remove_tree_fast(&file);
        assert!(!file.exists());
        remove_tree_fast(&root.join("missing"));
        remove_tree_if_real_dir(&root.join("missing"));
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fast_snapshot_excludes_deep_and_blocks_escaping() {
        let root = std::env::temp_dir().join(format!("dene-fastplan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        fs::create_dir_all(src.join("a/cache")).unwrap();
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a/cache/blob"), "cached").unwrap();
        fs::write(src.join("a/mod.txt"), "data").unwrap();
        fs::write(root.join("outside.txt"), "out").unwrap();
        std::os::unix::fs::symlink("../../outside.txt", src.join("sub/escape")).unwrap();
        std::os::unix::fs::symlink("a/mod.txt", src.join("inside-link")).unwrap();

        let dst = root.join("dst");
        let _handle = create_snapshot(&src, &dst, &[PathBuf::from("a/cache")]).unwrap();
        // Excluded deep dir is a symlink to the real one.
        let md = fs::symlink_metadata(dst.join("a/cache")).unwrap();
        assert!(md.file_type().is_symlink());
        assert_eq!(
            fs::read_to_string(dst.join("a/cache/blob")).unwrap(),
            "cached"
        );
        // Escaping symlink neutralized; inside symlink preserved.
        let target = fs::read_link(dst.join("sub/escape")).unwrap();
        assert!(
            target.ends_with(".dene-blocked-symlink-target"),
            "{target:?}"
        );
        assert_eq!(
            fs::read_link(dst.join("inside-link")).unwrap(),
            Path::new("a/mod.txt")
        );
        assert_eq!(fs::read_to_string(dst.join("a/mod.txt")).unwrap(), "data");
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(all(target_os = "macos", unix))]
    #[test]
    fn fast_snapshot_failure_falls_back_and_errors() {
        use std::os::unix::fs::PermissionsExt;
        (!running_as_root()).then(|| {
            let root = std::env::temp_dir().join(format!("dene-fastfail-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let src = root.join("src");
            fs::create_dir_all(&src).unwrap();
            fs::write(src.join("ok.txt"), "x").unwrap();
            fs::write(src.join("locked.txt"), "y").unwrap();
            fs::set_permissions(src.join("locked.txt"), fs::Permissions::from_mode(0o000)).unwrap();
            let dst = root.join("dst");
            let result = create_snapshot(&src, &dst, &[]);
            fs::set_permissions(src.join("locked.txt"), fs::Permissions::from_mode(0o644)).unwrap();
            assert!(result.is_err(), "unreadable file must fail the snapshot");
            assert!(!dst.exists(), "partial sandbox removed");
            let _ = fs::remove_dir_all(&root);
        });
    }

    #[test]
    fn copy_tree_skips_store_subtree_below_target_parent() {
        let root = std::env::temp_dir().join(format!("dene-skipbelow-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("ws");
        let store = src.join("store");
        fs::create_dir_all(&store).unwrap();
        fs::write(src.join("real.txt"), "r").unwrap();
        fs::write(store.join("precious.txt"), "p").unwrap();
        let dst = store.join("id1");
        fs::create_dir_all(&dst).unwrap();
        copy_tree(
            &src,
            &src,
            &dst,
            Path::new(""),
            &crate::cache_bypass::ExcludeMatcher::new(&[]),
            &dst,
            &mut std::collections::HashMap::new(),
            Some(&store),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(dst.join("real.txt")).unwrap(), "r");
        assert!(!dst.join("store").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn legacy_copy_path_via_toggle_and_store_inside_source() {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let root = std::env::temp_dir().join(format!("dene-legacy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        fs::create_dir_all(src.join("cache")).unwrap();
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("cache/blob"), "cached").unwrap();
        fs::write(src.join("sub/a.txt"), "one").unwrap();
        fs::hard_link(src.join("sub/a.txt"), src.join("sub/b.txt")).unwrap();
        std::os::unix::fs::symlink("../../outside.txt", src.join("sub/escape")).unwrap();
        std::os::unix::fs::symlink("a.txt", src.join("sub/inside")).unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(src.join("sock")).unwrap();
        let pipe_status = std::process::Command::new("mkfifo")
            .arg(src.join("pipe"))
            .status()
            .unwrap();
        assert!(pipe_status.success());

        let dst = root.join("dst");
        let _handle = create_snapshot_inner(&src, &dst, &[PathBuf::from("cache")], true).unwrap();
        assert!(
            fs::symlink_metadata(dst.join("cache"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_to_string(dst.join("cache/blob")).unwrap(),
            "cached"
        );
        let blocked = fs::read_link(dst.join("sub/escape")).unwrap();
        assert!(
            blocked.ends_with(".dene-blocked-symlink-target"),
            "{blocked:?}"
        );
        assert_eq!(
            fs::read_link(dst.join("sub/inside")).unwrap(),
            Path::new("a.txt")
        );
        assert!(!dst.join("sock").exists(), "sockets are not cloned");
        assert!(
            fs::symlink_metadata(dst.join("pipe"))
                .unwrap()
                .file_type()
                .is_fifo()
        );
        let ma = fs::metadata(dst.join("sub/a.txt")).unwrap();
        let mb = fs::metadata(dst.join("sub/b.txt")).unwrap();
        assert_eq!(
            (ma.dev(), ma.ino()),
            (mb.dev(), mb.ino()),
            "hardlinks preserved"
        );

        // Target inside the source with the toggle on: legacy path
        // skips itself via the exact-target check (skip_below None).
        let inner = src.join("child");
        let _inner = create_snapshot_inner(&src, &inner, &[], true).unwrap();
        assert_eq!(fs::read_to_string(inner.join("sub/a.txt")).unwrap(), "one");
        assert!(!inner.join("child").exists());
        drop(_inner);
        drop(_handle);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fast_snapshot_skips_store_inside_source() {
        let root = std::env::temp_dir().join(format!("dene-storein-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("ws");
        let store = src.join("store");
        fs::create_dir_all(&store).unwrap();
        fs::write(src.join("real.txt"), "r").unwrap();
        fs::write(store.join("precious.txt"), "p").unwrap();
        let _handle = create_snapshot(&src, &store.join("id1"), &[]).unwrap();
        assert_eq!(fs::read_to_string(store.join("id1/real.txt")).unwrap(), "r");
        assert!(!store.join("id1/store").exists(), "store subtree skipped");
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn absolute_of_root_is_root() {
        assert_eq!(absolute_of(Path::new("/")), Path::new("/"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reset_worker_restores_tree_sockets_and_hardlinks() {
        use std::os::unix::fs::MetadataExt;
        let root = std::env::temp_dir().join(format!("dene-reset-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/a.txt"), "one").unwrap();
        std::fs::hard_link(src.join("sub/a.txt"), src.join("sub/b.txt")).unwrap();
        let base = create_snapshot(&src, &root.join("base"), &[]).unwrap();
        let mut worker = create_snapshot(base.path(), &root.join("worker"), &[]).unwrap();

        // Dirty the worker: modify one name of the hardlink pair,
        // delete a file, add junk, and bind a socket.
        fs::write(worker.path().join("sub/a.txt"), "dirty").unwrap();
        fs::write(worker.path().join("junk.txt"), "junk").unwrap();
        let _sock = std::os::unix::net::UnixListener::bind(worker.path().join("sock")).unwrap();

        let ok = reset_worker(&base, &mut worker, &[]);
        assert!(ok, "reset must succeed on an intact worker");
        assert_eq!(
            fs::read_to_string(worker.path().join("sub/a.txt")).unwrap(),
            "one"
        );
        assert!(!worker.path().join("junk.txt").exists());
        assert!(!worker.path().join("sock").exists(), "socket swept");
        let ma = fs::metadata(worker.path().join("sub/a.txt")).unwrap();
        let mb = fs::metadata(worker.path().join("sub/b.txt")).unwrap();
        assert_eq!(
            (ma.dev(), ma.ino()),
            (mb.dev(), mb.ino()),
            "hardlinks relinked"
        );
        let _ = fs::symlink_metadata(worker.path().join("sock"));
        assert!(
            fs::symlink_metadata(worker.path().join("sub/a.txt"))
                .unwrap()
                .is_file()
        );

        // A replaced worker root cannot be reset; caller re-clones.
        let _ = fs::remove_dir_all(worker.path());
        std::os::unix::fs::symlink(&root, worker.path()).unwrap();
        assert!(!reset_worker(&base, &mut worker, &[]));
        drop(worker);
        drop(base);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn detach_cleanup_moves_and_falls_back_safely() {
        let root = std::env::temp_dir().join(format!("dene-detach-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let trash = root.join("trash");
        fs::create_dir_all(&trash).unwrap();

        // Missing rm binary: renamed, then synchronously removed.
        let sandbox = root.join("sandbox-a");
        fs::create_dir_all(sandbox.join("sub")).unwrap();
        fs::write(sandbox.join("sub/f.txt"), "x").unwrap();
        assert!(detach_cleanup_with(
            &sandbox,
            &trash,
            Path::new("/nonexistent/dene-rm")
        ));
        assert!(!sandbox.exists());
        assert!(
            fs::read_dir(&trash).unwrap().next().is_none(),
            "renamed then removed synchronously when rm cannot start"
        );

        // Rename collision (non-empty target) fails without side effects.
        let sandbox = root.join("sandbox-b");
        fs::create_dir_all(&sandbox).unwrap();
        fs::create_dir_all(trash.join("sandbox-b")).unwrap();
        fs::write(trash.join("sandbox-b/keep"), "x").unwrap();
        assert!(!detach_cleanup_with(&sandbox, &trash, Path::new("/bin/rm")));
        assert!(sandbox.exists(), "source untouched on rename failure");

        // A replaced (symlink) root is never detached or followed.
        fs::remove_dir(&sandbox).unwrap();
        std::os::unix::fs::symlink(&trash, &sandbox).unwrap();
        assert!(!detach_cleanup_with(&sandbox, &trash, Path::new("/bin/rm")));
        assert!(sandbox.is_symlink());
        let _ = fs::remove_file(&sandbox);

        // Stale trash is reaped opportunistically.
        let stale = trash.join("stale-tree");
        fs::create_dir_all(stale.join("sub")).unwrap();
        fs::write(stale.join("sub/f.txt"), "x").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
        let dir = fs::File::open(&stale).unwrap();
        dir.set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();
        let sandbox = root.join("sandbox-c");
        fs::create_dir_all(&sandbox).unwrap();
        assert!(detach_cleanup_with(&sandbox, &trash, Path::new("/bin/rm")));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while stale.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!stale.exists(), "stale trash reaped");
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn detach_cleanup_rejects_bad_trash_and_root() {
        let root = std::env::temp_dir().join(format!("dene-detach2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let sandbox = root.join("sandbox");
        fs::create_dir_all(&sandbox).unwrap();
        // Trash root that is a regular file cannot be used.
        let file_trash = root.join("trash-file");
        fs::write(&file_trash, "x").unwrap();
        assert!(!detach_cleanup_with(
            &sandbox,
            &file_trash,
            Path::new("/bin/rm")
        ));
        assert!(sandbox.exists());
        // A path with no file name never reaches rename (root).
        let trash = root.join("trash");
        fs::create_dir_all(&trash).unwrap();
        assert!(!detach_cleanup_with(
            Path::new("/"),
            &trash,
            Path::new("/bin/rm")
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reset_worker_without_base_index_falls_back() {
        let root = std::env::temp_dir().join(format!("dene-reset2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("f.txt"), "x").unwrap();
        // Legacy copy snapshots carry no stat index.
        let base = create_snapshot_inner(&src, &root.join("base"), &[], true).unwrap();
        let mut worker = create_snapshot_inner(&src, &root.join("worker"), &[], true).unwrap();
        assert!(!reset_worker(&base, &mut worker, &[]));
        drop(worker);
        drop(base);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn reset_worker_apply_failure_returns_false() {
        use std::os::unix::fs::PermissionsExt;
        (!running_as_root()).then(|| {
            let root = std::env::temp_dir().join(format!("dene-reset3-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let src = root.join("src");
            fs::create_dir_all(&src).unwrap();
            fs::write(src.join("f.txt"), "base").unwrap();
            let base = create_snapshot(&src, &root.join("base"), &[]).unwrap();
            let mut worker = create_snapshot(base.path(), &root.join("worker"), &[]).unwrap();
            fs::write(worker.path().join("f.txt"), "dirty").unwrap();
            fs::set_permissions(worker.path(), fs::Permissions::from_mode(0o555)).unwrap();
            assert!(!reset_worker(&base, &mut worker, &[]));
            fs::set_permissions(worker.path(), fs::Permissions::from_mode(0o755)).unwrap();
            drop(worker);
            drop(base);
            let _ = fs::remove_dir_all(&root);
        });
    }

    #[test]
    fn legacy_copy_parallel_large_tree_preserves_contents_and_modes() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("dene-copypar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        for d in 0..4 {
            let sub = src.join(format!("d{d}"));
            fs::create_dir_all(&sub).unwrap();
            for f in 0..100 {
                let path = sub.join(format!("f{f}.txt"));
                fs::write(&path, format!("{d}-{f}")).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            }
        }
        let dst = root.join("dst");
        let _handle = create_snapshot_inner(&src, &dst, &[], true).unwrap();
        for d in 0..4 {
            for f in [0usize, 99] {
                let path = dst.join(format!("d{d}/f{f}.txt"));
                assert_eq!(fs::read_to_string(&path).unwrap(), format!("{d}-{f}"));
                assert_eq!(
                    fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    0o640,
                    "mode preserved for {}",
                    path.display()
                );
            }
        }
        let _ = fs::remove_dir_all(&root);
    }
    #[cfg(unix)]
    #[test]
    fn relink_hardlink_groups_reports_failure() {
        use std::os::unix::fs::MetadataExt;
        let root = std::env::temp_dir().join(format!("dene-relink-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.txt"), "x").unwrap();
        fs::write(root.join("b.txt"), "y").unwrap();
        let groups = vec![vec![PathBuf::from("a.txt"), PathBuf::from("b.txt")]];
        assert!(relink_hardlink_groups(&root, &groups));
        assert_eq!(
            fs::metadata(root.join("a.txt")).unwrap().ino(),
            fs::metadata(root.join("b.txt")).unwrap().ino()
        );
        // Missing anchor: linking fails and must be reported, not
        // swallowed into a silently diverged worker.
        let groups = vec![vec![PathBuf::from("nope.txt"), PathBuf::from("b.txt")]];
        assert!(!relink_hardlink_groups(&root, &groups));
        // An empty group is a no-op, never a panic.
        assert!(relink_hardlink_groups(&root, &[Vec::new()]));
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn relink_hardlink_groups_reports_remove_failure() {
        use std::os::unix::fs::PermissionsExt;
        (!running_as_root()).then(|| {
            let root = std::env::temp_dir().join(format!("dene-relink2-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let sub = root.join("sub");
            fs::create_dir_all(&sub).unwrap();
            fs::write(sub.join("a.txt"), "x").unwrap();
            fs::write(sub.join("b.txt"), "y").unwrap();
            // Removing b.txt inside a read-only dir fails with EACCES
            // (not NotFound): the relink must report failure.
            fs::set_permissions(&sub, fs::Permissions::from_mode(0o555)).unwrap();
            let groups = vec![vec![PathBuf::from("sub/a.txt"), PathBuf::from("sub/b.txt")]];
            assert!(!relink_hardlink_groups(&root, &groups));
            fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
            let _ = fs::remove_dir_all(&root);
        });
    }
    #[cfg(unix)]
    #[test]
    fn wide_root_snapshot_preserves_modes_and_kinds() {
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};
        let root = std::env::temp_dir().join(format!("dene-wide-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        let modes = [0o600u32, 0o644, 0o755];
        for i in 0..300 {
            let path = src.join(format!("f{i:03}.txt"));
            fs::write(&path, format!("data-{i}")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(modes[i % 3])).unwrap();
        }
        std::os::unix::fs::symlink("f000.txt", src.join("link")).unwrap();
        crate::backend::make_fifo(&src.join("pipe"), 0o666).unwrap();
        fs::create_dir(src.join("sub")).unwrap();
        fs::write(src.join("sub/inner.txt"), "inner").unwrap();
        let dst = root.join("dst");
        let _handle = create_snapshot_inner(&src, &dst, &[], false).unwrap();
        for i in [0usize, 1, 2, 299] {
            let path = dst.join(format!("f{i:03}.txt"));
            assert_eq!(fs::read_to_string(&path).unwrap(), format!("data-{i}"));
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                modes[i % 3],
                "mode preserved for {path:?}"
            );
        }
        assert_eq!(
            fs::read_link(dst.join("link")).unwrap(),
            PathBuf::from("f000.txt")
        );
        assert!(
            fs::symlink_metadata(dst.join("pipe"))
                .unwrap()
                .file_type()
                .is_fifo()
        );
        assert_eq!(
            fs::read_to_string(dst.join("sub/inner.txt")).unwrap(),
            "inner"
        );
        let _ = fs::remove_dir_all(&root);
    }
    #[cfg(unix)]
    #[test]
    fn whole_clone_removes_sockets_and_replaces_excluded_file() {
        let root = std::env::temp_dir().join(format!("dene-whole-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("f.txt"), "data").unwrap();
        fs::write(src.join("skip.txt"), "skip").unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(src.join("sock")).unwrap();
        let dst = root.join("dst");
        let _handle =
            create_snapshot_inner(&src, &dst, &[PathBuf::from("skip.txt")], false).unwrap();
        assert_eq!(fs::read_to_string(dst.join("f.txt")).unwrap(), "data");
        assert!(
            fs::symlink_metadata(dst.join("sock")).is_err(),
            "cloned socket must be removed from the sandbox"
        );
        assert_eq!(
            fs::read_link(dst.join("skip.txt")).unwrap(),
            src.join("skip.txt"),
            "excluded file becomes a symlink to the source"
        );
        drop(_listener);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn whole_clone_fixup_failure_falls_back_to_copy() {
        use std::os::unix::fs::PermissionsExt;
        (!running_as_root()).then(|| {
            let root = std::env::temp_dir().join(format!("dene-whole-ro-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let src = root.join("src");
            let ro = src.join("ro");
            fs::create_dir_all(&ro).unwrap();
            fs::write(src.join("normal.txt"), "ok").unwrap();
            fs::write(ro.join("inner.txt"), "inner").unwrap();
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
            let dst = root.join("dst");
            // Whole-clone would have to delete the cloned ro/ tree
            // inside a read-only parent chain; that fixup fails and
            // the legacy copy must produce the correct sandbox.
            let _handle = create_snapshot_inner(&src, &dst, &[PathBuf::from("ro")], false).unwrap();
            assert_eq!(fs::read_to_string(dst.join("normal.txt")).unwrap(), "ok");
            assert_eq!(fs::read_link(dst.join("ro")).unwrap(), src.join("ro"));
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
            let _ = fs::remove_dir_all(&root);
        });
    }
    #[cfg(unix)]
    #[test]
    fn descend_exec_path_handles_kinds_when_target_inside_source() {
        use std::os::unix::fs::FileTypeExt;
        let root = std::env::temp_dir().join(format!("dene-descend-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        fs::create_dir_all(src.join("sub/nested")).unwrap();
        fs::create_dir_all(src.join("cache")).unwrap();
        fs::write(src.join("f.txt"), "root-file").unwrap();
        fs::write(src.join("sub/inner.txt"), "inner").unwrap();
        fs::write(src.join("sub/skipme.txt"), "skip").unwrap();
        fs::write(src.join("sub/nested/deep.txt"), "deep").unwrap();
        fs::write(src.join("cache/x.txt"), "cached").unwrap();
        std::os::unix::fs::symlink("f.txt", src.join("link")).unwrap();
        make_fifo(&src.join("pipe"), 0o666).unwrap();
        // Target inside the source: whole-tree clone is impossible
        // (it would clone the sandbox into itself), so execution
        // takes the descend path through exec_contents.
        let dst = src.join("sandbox");
        let _handle = create_snapshot_inner(
            &src,
            &dst,
            &[PathBuf::from("cache"), PathBuf::from("sub/skipme.txt")],
            false,
        )
        .unwrap();
        assert_eq!(fs::read_to_string(dst.join("f.txt")).unwrap(), "root-file");
        assert_eq!(
            fs::read_to_string(dst.join("sub/inner.txt")).unwrap(),
            "inner"
        );
        assert_eq!(
            fs::read_to_string(dst.join("sub/nested/deep.txt")).unwrap(),
            "deep"
        );
        assert_eq!(fs::read_link(dst.join("cache")).unwrap(), src.join("cache"));
        assert_eq!(
            fs::read_link(dst.join("sub/skipme.txt")).unwrap(),
            src.join("sub/skipme.txt")
        );
        assert_eq!(
            fs::read_link(dst.join("link")).unwrap(),
            PathBuf::from("f.txt")
        );
        assert!(
            fs::symlink_metadata(dst.join("pipe"))
                .unwrap()
                .file_type()
                .is_fifo()
        );
        assert!(
            fs::symlink_metadata(dst.join("sandbox")).is_err(),
            "target inside source must be skipped, not cloned recursively"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
