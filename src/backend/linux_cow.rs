use std::fs;
use std::fs::OpenOptions;
use std::io;
use std::os::unix::io::AsRawFd;
use std::path::Path;

/// FICLONE reflink ioctl (Btrfs/XFS/bcachefs). The caller decides whether
/// the error means "no reflink support" and a plain copy is needed.
/// Reflinking data does not copy metadata: the destination would keep
/// the mode it was created with (0644 under the usual umask), losing
/// executable bits and every other permission. Copy the mode from the
/// source after a successful clone, like the plain-copy fallback does.
pub fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    const FICLONE: libc::c_ulong = 0x4004_9409;
    let s = OpenOptions::new().read(true).open(src)?;
    let d = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(dst)?;
    let rc = unsafe { libc::ioctl(d.as_raw_fd(), FICLONE, s.as_raw_fd()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    drop(d);
    fs::set_permissions(dst, fs::metadata(src)?.permissions())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Runs on Linux CI (reflink-capable or not): whichever branch
    /// handles the file, the mode must survive the clone.
    #[test]
    fn cloned_file_keeps_source_permissions() {
        let root = std::env::temp_dir().join(format!("dene-lcow-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let src = root.join("tool.sh");
        let dst = root.join("copy.sh");
        fs::write(&src, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o751)).unwrap();
        match clone_file(&src, &dst) {
            // Reflink unsupported on this filesystem: the caller falls
            // back to a plain copy. Nothing to assert about dst here.
            Err(e)
                if e.raw_os_error() == Some(libc::EOPNOTSUPP)
                    || e.raw_os_error() == Some(libc::ENOTTY) => {}
            Ok(()) => {
                assert_eq!(
                    fs::metadata(&dst).unwrap().permissions().mode() & 0o777,
                    0o751,
                    "FICLONE must not drop the executable bit"
                );
            }
            Err(e) => panic!("unexpected clone error: {e}"),
        }
        let _ = fs::remove_dir_all(&root);
    }
}
