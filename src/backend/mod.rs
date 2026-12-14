pub mod fallback;
#[cfg(target_os = "linux")]
pub mod linux_cow;
#[cfg(target_os = "linux")]
pub mod linux_overlay;
#[cfg(target_os = "macos")]
pub mod macos_apfs;

mod cleanup;
mod create;

pub use cleanup::ensure_private_sandbox_root;
pub(crate) use cleanup::reset_worker;
use cleanup::*;
pub use create::normalize_lexically;
#[cfg(unix)]
pub(crate) use create::symlink_escapes;
// Glob for the inline test module (super::* there picks these
// up); unused by mod.rs itself.
#[allow(unused_imports)]
use create::*;
pub use create::{clone_one_file, create_snapshot};

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Dangling target neutralized escaping symlinks point at (inside
/// the sandbox root). Diffing normalizes both the original escaping
/// target and this blocked target to one sentinel so a no-op run
/// never reports (or applies) a rewritten link.
#[cfg(unix)]
pub(crate) const BLOCKED_SYMLINK_TARGET: &str = ".dene-blocked-symlink-target";

#[cfg(unix)]
static FALLBACK_WARNED: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
static SYMLINK_WARNED: AtomicBool = AtomicBool::new(false);
static COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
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
    fn plan_index_skips_git_but_clone_and_fixups_cover_it() {
        let root = std::env::temp_dir().join(format!("dene-gitindex-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        fs::create_dir_all(src.join(".git/objects/pack")).unwrap();
        fs::write(src.join(".git/objects/pack/p.idx"), "git data").unwrap();
        make_fifo(&src.join(".git/pipe"), 0o644).unwrap();
        fs::write(src.join("main.rs"), "fn main(){}").unwrap();
        fs::write(root.join("outside.txt"), "out").unwrap();
        std::os::unix::fs::symlink("../../outside.txt", src.join(".git/escape")).unwrap();
        let dst = root.join("dst");
        let handle = create_snapshot(&src, &dst, &[]).unwrap();
        assert_eq!(
            fs::read_to_string(dst.join(".git/objects/pack/p.idx")).unwrap(),
            "git data",
            "whole-tree clone still includes .git"
        );
        let blocked = fs::read_link(dst.join(".git/escape")).unwrap();
        assert!(
            blocked.ends_with(".dene-blocked-symlink-target"),
            "escaping symlink inside .git is still neutralized: {blocked:?}"
        );
        let (files, dirs, _) = handle.base_index().unwrap();
        assert!(
            !files.keys().any(|p| p.to_string_lossy().contains(".git")),
            ".git files must not be indexed"
        );
        assert!(
            !dirs.keys().any(|p| p.to_string_lossy().contains(".git")),
            ".git dirs must not be indexed"
        );
        assert!(
            files.keys().any(|p| p == Path::new("main.rs")),
            "regular files still indexed"
        );
        drop(handle);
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
    fn overlay_declines_target_inside_source() {
        let root = std::env::temp_dir().join(format!("dene-tis-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("src");
        let inside = src.join("sandbox");
        let outside = root.join("other");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        assert!(
            target_inside_source(&src, &inside),
            "target inside source must decline overlay"
        );
        assert!(
            target_inside_source(&src, &src),
            "target directly in source must decline overlay"
        );
        assert!(
            !target_inside_source(&src, &outside),
            "sibling target is fine for overlay"
        );
        let _ = fs::remove_dir_all(&root);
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
    // macOS whole-tree clone fixups. On Linux an excluded entry puts
    // the snapshot on the OverlayFS path (fuse-overlayfs), where the
    // source's socket stays visible through the lower layer by design.
    #[cfg(target_os = "macos")]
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
