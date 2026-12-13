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
static COUNTER: AtomicU64 = AtomicU64::new(0);

fn warn_fallback_once() {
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
        let _ = fs::remove_dir_all(&self.path);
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
/// paths (overlay and copy) must go through here.
pub fn ensure_private_sandbox_root(root: &Path) -> io::Result<()> {
    fs::create_dir_all(root)?;
    // Other users must not be able to peek into (or pre-plant entries
    // in) the shared sandbox root.
    #[cfg(unix)]
    if root.file_name().is_some_and(|n| n == "dene_workspaces") {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Clone `source` into a new sandbox at `target`. A failed copy removes
/// the partial directory instead of leaving it on disk.
pub fn create_snapshot(
    source: &Path,
    target: &Path,
    excludes: &[PathBuf],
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
    let copy = (|| -> io::Result<()> {
        fs::create_dir_all(target)?;
        copy_tree(source, source, target, Path::new(""), excludes, target)
    })();
    if let Err(e) = copy {
        let _ = fs::remove_dir_all(target);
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

    let attempt = (|| -> io::Result<()> {
        build_excluded_links(source, &lower, excludes)?;
        linux_overlay::try_mount(&[&lower, source], target, &upper, &work)
    })();
    if let Err(e) = attempt {
        linux_overlay::unmount(target);
        let _ = fs::remove_dir_all(&upper);
        let _ = fs::remove_dir_all(&work);
        let _ = fs::remove_dir_all(&lower);
        let _ = fs::remove_dir_all(target);
        return Err(e.into());
    }
    Ok(SnapshotHandle {
        path: target.to_path_buf(),
        keep: false,
        overlay_aux: Some((upper, work, lower)),
    })
}

fn copy_tree(
    src_root: &Path,
    src_dir: &Path,
    dst_dir: &Path,
    rel_base: &Path,
    excludes: &[PathBuf],
    sandbox_root: &Path,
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
            std::os::unix::fs::symlink(&link, &dst)?;
            #[cfg(not(unix))]
            {
                let _ = link;
            }
            continue;
        }
        if ft.is_dir() {
            fs::create_dir(&dst)?;
            copy_tree(src_root, &src, &dst, &rel, excludes, sandbox_root)?;
            // Apply directory permissions AFTER the children are in place:
            // a read-only source dir must still receive its cloned contents.
            let _ = entry
                .metadata()
                .map(|md| fs::set_permissions(&dst, md.permissions()));
            continue;
        }
        // FIFOs/sockets/devices are skipped on purpose.
        if !ft.is_file() {
            continue;
        }
        clone_one_file(&src, &dst)?;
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
            clone_one_file(src, &dst).unwrap();
            assert_eq!(fs::read(&dst).unwrap(), fs::read(src).unwrap());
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
}
