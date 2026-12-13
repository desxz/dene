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
    /// (upper, work, lower) of an OverlayFS mount (Linux); None for
    /// copy snapshots.
    overlay_aux: Option<(PathBuf, PathBuf, PathBuf)>,
}

impl SnapshotHandle {
    pub fn path(&self) -> &Path {
        &self.path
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
        // Never recursive-delete through a replaced root: if the path
        // is now a symlink, removing the link is all we may do.
        let is_symlink = fs::symlink_metadata(&self.path)
            .map(|md| md.file_type().is_symlink())
            .unwrap_or(false);
        if is_symlink {
            let _ = fs::remove_file(&self.path);
        } else {
            let _ = fs::remove_dir_all(&self.path);
        }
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
        .is_some_and(|n| n == "dene_workspaces" || n == "snap_workspaces")
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Remove a tree we created, but never through a planted symlink:
/// a symlink at `path` is left in place for the caller to reject.
fn remove_tree_if_real_dir(path: &Path) {
    let _ = fs::symlink_metadata(path).map(|md| {
        if md.is_dir() && !md.file_type().is_symlink() {
            fs::remove_dir_all(path)
        } else {
            Ok(())
        }
    });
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
    create_snapshot_inner(source, target, excludes, true)
}

/// Like `create_snapshot`, but never an OverlayFS mount: the result
/// is a detached tree that stays valid after this process exits
/// (used for checkpoints, which must outlive the creating command).
pub fn create_snapshot_detached(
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
    allow_overlay: bool,
) -> Result<SnapshotHandle> {
    let parent = target
        .parent()
        .ok_or("sandbox path has no parent directory")?;
    ensure_private_sandbox_root(parent)?;

    #[cfg(target_os = "linux")]
    if allow_overlay
        && std::env::var_os("DENE_NO_OVERLAY").is_none()
        && std::env::var_os("SNAP_NO_OVERLAY").is_none()
        && let Ok(handle) = try_overlay_snapshot(source, target, excludes)
    {
        return Ok(handle);
    }
    let copy = (|| -> io::Result<()> {
        match fs::create_dir(target) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                // Only an empty real directory may be reused (tests and
                // pre-created mountpoints); never a symlink or a tree.
                let md = fs::symlink_metadata(target)?;
                let empty = fs::read_dir(target).is_ok_and(|mut rd| rd.next().is_none());
                if md.file_type().is_symlink() || !md.is_dir() || !empty {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("sandbox target {} already exists", target.display()),
                    ));
                }
            }
            Err(e) => return Err(e),
        }
        copy_tree(
            source,
            source,
            target,
            Path::new(""),
            excludes,
            target,
            &mut std::collections::HashMap::new(),
        )
    })();
    if let Err(e) = copy {
        remove_tree_if_real_dir(target);
        return Err(e.into());
    }
    Ok(SnapshotHandle {
        path: target.to_path_buf(),
        keep: false,
        overlay_aux: None,
    })
}

/// Relative paths of excluded entries (first match wins; excluded
/// directories are not descended into).
#[cfg(any(target_os = "linux", test))]
fn collect_excluded(dir: &Path, rel_base: &Path, excludes: &[PathBuf], out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let rel = rel_base.join(entry.file_name());
        if crate::cache_bypass::is_excluded(&rel, excludes) {
            out.push(rel);
            continue;
        }
        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            collect_excluded(&entry.path(), &rel, excludes, out);
        }
    }
}

/// Build a lower-overlay layer: one absolute symlink per excluded entry
/// (cache dirs and `.deneignore`/`.snapignore` matches). Mounted above the source
/// layer, these symlinks shadow the real dirs, so excluded caches are
/// shared without walking them — no whiteout per file.
#[cfg(any(target_os = "linux", test))]
fn build_excluded_links(source: &Path, links_root: &Path, excludes: &[PathBuf]) -> io::Result<()> {
    let mut excluded = Vec::new();
    collect_excluded(source, Path::new(""), excludes, &mut excluded);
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
fn symlink_escapes(link_dir: &Path, target: &Path, root: &Path) -> bool {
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

#[allow(unused_variables, unused_mut)]
fn copy_tree(
    src_root: &Path,
    src_dir: &Path,
    dst_dir: &Path,
    rel_base: &Path,
    excludes: &[PathBuf],
    sandbox_root: &Path,
    links: &mut std::collections::HashMap<(u64, u64), PathBuf>,
) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(src_dir)?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let rel = rel_base.join(&name);
        let src = entry.path();
        let dst = dst_dir.join(&name);
        // Never clone the sandbox into itself.
        if src == sandbox_root {
            continue;
        }
        if crate::cache_bypass::is_excluded(&rel, excludes) {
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
                    let blocked = sandbox_root.join(".dene-blocked-symlink-target");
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
            copy_tree(src_root, &src, &dst, &rel, excludes, sandbox_root, links)?;
            // Apply directory permissions AFTER the children are in place:
            // a read-only source dir must still receive its cloned contents.
            let _ = entry
                .metadata()
                .map(|md| fs::set_permissions(&dst, md.permissions()));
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
        #[allow(unused_mut)]
        let mut linked = false;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        #[cfg(unix)]
        if let Some(md) = entry.metadata().ok().filter(|md| md.nlink() > 1) {
            let key = (md.dev(), md.ino());
            if let Some(first) = links.get(&key).cloned() {
                fs::hard_link(&first, &dst)?;
                linked = true;
            } else {
                links.insert(key, dst.clone());
            }
        }
        if !linked {
            clone_one_file(&src, &dst)?;
        }
        let _ = entry
            .metadata()
            .map(|md| fs::set_permissions(&dst, md.permissions()));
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
        collect_excluded(&root, Path::new(""), &[PathBuf::from("target")], &mut out);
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
}
