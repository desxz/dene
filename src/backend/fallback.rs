use std::fs;
use std::io;
use std::path::Path;

/// Plain copy for filesystems without CoW support. Permissions (incl.
/// the executable bit) are preserved.
pub fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    fs::copy(src, dst)?;
    if let Ok(md) = fs::metadata(src) {
        let _ = fs::set_permissions(dst, md.permissions());
    }
    Ok(())
}
