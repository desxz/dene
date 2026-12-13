use std::fs;
use std::io;
use std::path::Path;

/// Plain copy for filesystems without CoW support. Permissions (incl.
/// the executable bit) are preserved.
pub fn clone_file(src: &Path, dst: &Path) -> io::Result<()> {
    fs::copy(src, dst)?;
    let _ = fs::metadata(src).map(|md| fs::set_permissions(dst, md.permissions()));
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn copies_content_and_permissions() {
        let root = std::env::temp_dir().join(format!("dene-fallback-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let src = root.join("src.bin");
        let dst = root.join("dst.bin");
        fs::write(&src, b"payload").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o640)).unwrap();

        clone_file(&src, &dst).unwrap();

        assert_eq!(fs::read(&dst).unwrap(), b"payload");
        assert_eq!(
            fs::metadata(&dst).unwrap().permissions().mode() & 0o777,
            0o640
        );
        let _ = fs::remove_dir_all(&root);
    }
}
