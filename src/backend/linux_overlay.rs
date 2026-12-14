//! Rootless OverlayFS snapshots via fuse-overlayfs (Linux only).
//!
//! Best-effort by design: every failure is an `Err` and the caller falls
//! back to the plain CoW/copy snapshot. Disable with `SNAP_NO_OVERLAY=1`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Find `name` in `path_var` (PATH-style list), or as a direct path.
pub fn find_binary_in(name: &str, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let direct = Path::new(name);
    if direct.is_absolute() {
        return direct.exists().then(|| direct.to_path_buf());
    }
    let dirs = path_var?;
    std::env::split_paths(dirs)
        .map(|dir| dir.join(name))
        .find(|cand| cand.exists())
}

fn from_path(name: &str) -> Option<PathBuf> {
    find_binary_in(name, std::env::var_os("PATH").as_deref())
}

pub fn fuse_overlayfs() -> Option<PathBuf> {
    from_path("fuse-overlayfs")
}

fn unmount_binary() -> Option<PathBuf> {
    ["fusermount3", "fusermount", "umount"]
        .iter()
        .find_map(|name| from_path(name))
}

/// Layer paths are interpolated into fuse-overlayfs `-o` options:
/// commas, colons or whitespace would corrupt the option list (or
/// inject extra options), so refuse and let the caller fall back.
fn overlay_paths_safe(paths: &[&Path]) -> bool {
    paths.iter().all(|p| {
        let s = p.to_string_lossy();
        !s.contains(',') && !s.contains(':') && !s.chars().any(|c| c.is_whitespace())
    })
}

fn unsupported(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message.to_string())
}

fn mountinfo_contains(info: &str, mountpoint: &str) -> bool {
    // Field 5 (index 4) is the mountpoint; exact match avoids false
    // positives from paths that merely contain the needle.
    info.lines()
        .any(|line| line.split_whitespace().nth(4) == Some(mountpoint))
}

fn is_mounted(mountpoint: &Path) -> bool {
    let needle = mountpoint.display().to_string();
    fs::read_to_string("/proc/self/mountinfo")
        .map(|info| mountinfo_contains(&info, &needle))
        .unwrap_or(false)
}

/// Mount `lower_dirs` (highest priority first) under `mountpoint`.
/// fuse-overlayfs daemonises itself; success is confirmed via mountinfo.
/// shortcut: layer paths containing ':' break option parsing; the
/// sandbox root is our own temp path, so this is not a real case.
pub fn try_mount(
    lower_dirs: &[&Path],
    mountpoint: &Path,
    upper: &Path,
    work: &Path,
) -> io::Result<()> {
    let bin = fuse_overlayfs().ok_or_else(|| unsupported("fuse-overlayfs not found"))?;
    if !Path::new("/dev/fuse").exists() {
        return Err(unsupported("no /dev/fuse"));
    }
    if lower_dirs.is_empty() {
        return Err(unsupported("no lower layers"));
    }
    let mut all_paths: Vec<&Path> = lower_dirs.to_vec();
    all_paths.extend([upper, work, mountpoint]);
    if !overlay_paths_safe(&all_paths) {
        return Err(unsupported("unsafe overlay path"));
    }
    match fs::symlink_metadata(mountpoint) {
        Ok(md) if md.file_type().is_symlink() || !md.is_dir() => {
            return Err(unsupported("mountpoint is not a real directory"));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(mountpoint)?;
        }
        Err(e) => return Err(e),
    }
    // Only upper/work are created here. A lower layer root exists
    // only when the caller built excluded-link entries into it: with
    // no exclusions the mount fails and the copy fallback is used.
    // (Do not create lower roots unconditionally: fuse-overlayfs
    // diverges from copy snapshots on read-only lower dirs and
    // special files, so broad activation needs Linux-side work.)
    fs::create_dir_all(upper)?;
    fs::create_dir_all(work)?;
    let lower = lower_dirs
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(":");
    let opts = format!(
        "lowerdir={lower},upperdir={},workdir={}",
        upper.display(),
        work.display()
    );
    let mut child = Command::new(&bin)
        .arg("-o")
        .arg(opts)
        .arg(mountpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if is_mounted(mountpoint) {
            return Ok(());
        }
        match child.try_wait()? {
            Some(status) => {
                return Err(io::Error::other(format!(
                    "fuse-overlayfs exited with {status}"
                )));
            }
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                unmount(mountpoint);
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "fuse-overlayfs mount timed out",
                ));
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}

pub fn unmount(mountpoint: &Path) {
    if let Some(bin) = unmount_binary() {
        let is_umount = bin.file_name().is_some_and(|n| n == "umount");
        let mut cmd = Command::new(&bin);
        if !is_umount {
            cmd.arg("-u");
        }
        // Best-effort teardown (possibly of a mount that never
        // succeeded): never inherit stderr noise like fusermount's
        // "not found in /etc/mtab" complaint.
        cmd.arg(mountpoint)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = cmd.status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;

    fn fake_tool(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn overlay_paths_safe_rejects_option_breakers() {
        assert!(overlay_paths_safe(&[Path::new("/tmp/a/b")]));
        assert!(!overlay_paths_safe(&[Path::new("/tmp/a,b")]));
        assert!(!overlay_paths_safe(&[Path::new("/tmp/a:b")]));
        assert!(!overlay_paths_safe(&[Path::new("/tmp/a b")]));
        assert!(!overlay_paths_safe(&[
            Path::new("/tmp/ok"),
            Path::new("/tmp/bad\npath")
        ]));
    }

    #[test]
    fn mountinfo_matches_exact_mountpoint_field() {
        let info = "36 35 98:0 / /mnt/slhower rw\n37 36 0:32 / /mnt/slhower/sub rw\n";
        assert!(mountinfo_contains(info, "/mnt/slhower"));
        assert!(!mountinfo_contains(info, "/mnt/slhowe"));
        assert!(!mountinfo_contains(info, "/mnt"));
        assert!(!mountinfo_contains("", "/mnt/slhower"));
    }

    #[test]
    fn find_binary_searches_path_and_absolute() {
        let root = std::env::temp_dir().join(format!("dene-overlay-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        let tool = fake_tool(&root.join("b"), "fuse-overlayfs");

        let path = std::env::join_paths([root.join("a"), root.join("b")]).unwrap();
        assert_eq!(
            find_binary_in("fuse-overlayfs", Some(path.as_os_str())),
            Some(tool.clone())
        );
        // Absolute path is used directly.
        assert_eq!(
            find_binary_in(tool.to_str().unwrap(), None),
            Some(tool.clone())
        );
        // Missing tool in an empty PATH.
        let empty = std::env::join_paths([root.join("a")]).unwrap();
        assert_eq!(
            find_binary_in("fuse-overlayfs", Some(empty.as_os_str())),
            None
        );
        assert_eq!(
            find_binary_in("fuse-overlayfs", Some(OsString::new().as_os_str())),
            None
        );
        let _ = fs::remove_dir_all(&root);
    }
}
