use std::fs::OpenOptions;
use std::io;
use std::os::unix::io::AsRawFd;
use std::path::Path;

/// FICLONE reflink ioctl (Btrfs/XFS/bcachefs). The caller decides whether
/// the error means "no reflink support" and a plain copy is needed.
/// shortcut: no OverlayFS/fuse-overlayfs path; upgrade if ext4 snapshots
/// prove too slow in practice.
pub fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    const FICLONE: libc::c_ulong = 0x4004_9409;
    let s = OpenOptions::new().read(true).open(src)?;
    let d = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(dst)?;
    let rc = unsafe { libc::ioctl(d.as_raw_fd(), FICLONE, s.as_raw_fd()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
