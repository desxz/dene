//! Sandbox teardown: private roots, detached/async removal, and
//! hammer worker reset. Split out of `backend/mod.rs` — pure move,
//! creation lives in `create.rs`, handle lifecycle stays in `mod.rs`.

use super::*;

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
pub(super) fn detach_cleanup(path: &Path) -> bool {
    detach_cleanup_with(
        path,
        &std::env::temp_dir().join("dene_trash"),
        Path::new("/bin/rm"),
    )
}

#[cfg(unix)]
pub(super) fn detach_cleanup_with(path: &Path, trash: &Path, rm_bin: &Path) -> bool {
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
pub(super) fn detach_cleanup(path: &Path) -> bool {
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
pub(super) fn detach_cleanup(_path: &Path) -> bool {
    false
}

/// Best-effort reaper for trash left by a killed background rm.
#[cfg(unix)]
pub(super) fn sweep_stale_trash(trash: &Path, rm_bin: &Path) {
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

pub(super) fn remove_dir_fast(path: &Path) {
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
pub(super) fn remove_files(files: &mut [(PathBuf, std::ffi::OsString)]) {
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

pub(super) fn collect_delete_entries(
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
pub(super) fn remove_tree_if_real_dir(path: &Path) {
    let real =
        fs::symlink_metadata(path).is_ok_and(|md| md.is_dir() && !md.file_type().is_symlink());
    if real {
        remove_tree_fast(path);
    }
}
