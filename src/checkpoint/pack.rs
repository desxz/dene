//! Packed small-file blob store: many tiny files (the common repo
//! shape) would otherwise cost one inode/extent clone each in the
//! `blobs/` tree. Records are appended to a bounded `.pack` file per
//! worker; each record is either LZ4-compressed or raw, and manifest
//! entries locate a record by `(pack_id, offset)` + their own `len`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Files at or below this size are eligible for packing.
pub(super) const PACK_MAX_FILE: u64 = 512;
/// Minimum small files in one capture batch before packing is used;
/// tiny batches keep cheap CoW clonefile blobs.
pub(super) const PACK_MIN_SMALL_FILES: usize = 512;
/// Roll to a new pack file once a builder reaches this size.
const PACK_TARGET_BYTES: u64 = 512 * 1024;

static PACK_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn packs_dir(root: &Path) -> PathBuf {
    root.join("blobs").join("packs")
}

pub(crate) fn pack_path(root: &Path, id: u64) -> PathBuf {
    packs_dir(root).join(format!("{id:016x}.pack"))
}

pub(super) fn pack_files(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(packs_dir(root)) else {
        return Vec::new();
    };
    rd.filter_map(|e| e.ok())
        .filter(|e| !e.file_name().to_string_lossy().starts_with(".tmp-"))
        .map(|e| e.path())
        .collect()
}

fn new_pack_id() -> u64 {
    let n = PACK_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mixed =
        nanos ^ ((u64::from(std::process::id())) << 40) ^ n.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    mixed.max(1)
}

/// Encode one record: 4-byte header (high bit = LZ4, low 31 bits =
/// payload length) followed by the raw or LZ4 block payload.
pub(super) fn encode_record(data: &[u8]) -> Vec<u8> {
    let compressed = lz4_flex::block::compress_prepend_size(data);
    let (flag, payload): (u32, &[u8]) = if compressed.len() < data.len() {
        (1 << 31, &compressed)
    } else {
        (0, data)
    };
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(flag | payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Builds immutable pack files, rolling to a new pack id at the
/// target size. Temp files use the `.tmp-` prefix so concurrent GC
/// ignores them until the final rename.
pub(crate) struct PackBuilder {
    root: PathBuf,
    pack_id: u64,
    file: Option<File>,
    tmp: Option<PathBuf>,
    len: u64,
}

impl PackBuilder {
    pub(crate) fn new(root: &Path) -> Self {
        PackBuilder {
            root: root.to_path_buf(),
            pack_id: new_pack_id(),
            file: None,
            tmp: None,
            len: 0,
        }
    }

    fn open_new(&mut self) -> Result<(), String> {
        let dir = packs_dir(&self.root);
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create pack dir: {e}"))?;
        self.pack_id = new_pack_id();
        let tmp = dir.join(format!(".tmp-{}-{}", std::process::id(), self.pack_id));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("cannot create pack: {e}"))?;
        self.file = Some(file);
        self.tmp = Some(tmp);
        self.len = 0;
        Ok(())
    }

    fn finish_current(&mut self) -> Result<(), String> {
        let Some(file) = self.file.take() else {
            return Ok(());
        };
        drop(file);
        let tmp = self.tmp.take().expect("pack file has a temp path");
        let dst = pack_path(&self.root, self.pack_id);
        if let Err(e) = fs::rename(&tmp, &dst) {
            let _ = fs::remove_file(&tmp);
            return Err(format!("cannot finalize pack: {e}"));
        }
        Ok(())
    }

    /// Append one blob's bytes; returns its `(pack_id, offset)`.
    /// Callers serialize appends through the capture registry lock.
    pub(crate) fn append(&mut self, data: &[u8]) -> Result<(u64, u64), String> {
        let record = encode_record(data);
        if self.file.is_none()
            || (self.len > 0 && self.len + record.len() as u64 > PACK_TARGET_BYTES)
        {
            self.finish_current()?;
            self.open_new()?;
        }
        let offset = self.len;
        let file = self.file.as_mut().expect("pack file opened");
        file.write_all(&record)
            .map_err(|e| format!("cannot write pack: {e}"))?;
        self.len += record.len() as u64;
        Ok((self.pack_id, offset))
    }

    pub(crate) fn finish(mut self) -> Result<(), String> {
        self.finish_current()
    }
}

impl Drop for PackBuilder {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            drop(file);
        }
        if let Some(tmp) = self.tmp.take() {
            let _ = fs::remove_file(tmp);
        }
    }
}

/// Read and decode the record for a manifest entry from a pack file.
pub(crate) fn read_packed_path(path: &Path, offset: u64, len: u64) -> io::Result<Vec<u8>> {
    fn invalid(message: &str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }
    let md = fs::symlink_metadata(path)?;
    if md.file_type().is_symlink() || !md.is_file() {
        return Err(invalid("pack is not a regular file"));
    }
    if offset.checked_add(4).is_none_or(|end| end > md.len()) {
        return Err(invalid("pack record header out of bounds"));
    }
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut header = [0u8; 4];
    file.read_exact(&mut header)?;
    let word = u32::from_le_bytes(header);
    let compressed = word >> 31 == 1;
    let payload_len = u64::from(word & 0x7fff_ffff);
    if offset
        .checked_add(4)
        .and_then(|v| v.checked_add(payload_len))
        .is_none_or(|end| end > md.len())
    {
        return Err(invalid("pack record payload out of bounds"));
    }
    let mut payload = vec![0u8; payload_len as usize];
    file.read_exact(&mut payload)?;
    let bytes = if compressed {
        lz4_flex::block::decompress_size_prepended(&payload)
            .map_err(|e| invalid(&format!("corrupt packed blob: {e}")))?
    } else {
        payload
    };
    if bytes.len() as u64 != len {
        return Err(invalid("packed blob length mismatch"));
    }
    Ok(bytes)
}

pub(super) fn read_packed(root: &Path, pack: u64, offset: u64, len: u64) -> io::Result<Vec<u8>> {
    read_packed_path(&pack_path(root, pack), offset, len)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("dene-pack-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn records_roundtrip_compressed_and_raw_and_roll_packs() {
        let root = temp_root("rt");
        let mut b = PackBuilder::new(&root);
        let compressible = vec![b'a'; 400];
        let (p1, o1) = b.append(&compressible).unwrap();
        let raw: Vec<u8> = (0..=255u8).cycle().take(400).collect();
        let (p1b, o1b) = b.append(&raw).unwrap();
        assert_eq!(p1, p1b);
        assert_eq!(o1, 0);
        assert!(o1b > 0);
        // Force a roll past the 512 KiB pack target with raw records.
        let mut x = 0x1234_5678u32;
        for _ in 0..1400 {
            let data: Vec<u8> = (0..400)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    (x & 0xff) as u8
                })
                .collect();
            b.append(&data).unwrap();
        }
        b.finish().unwrap();
        let packs = pack_files(&root);
        assert!(packs.len() >= 2, "{packs:?}");
        assert_eq!(
            read_packed(&root, p1, o1, 400).unwrap(),
            compressible,
            "compressed record"
        );
        assert_eq!(read_packed(&root, p1, o1b, 400).unwrap(), raw, "raw record");
        // Finish with no records creates no pack.
        let empty = PackBuilder::new(&root);
        empty.finish().unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_errors_cover_missing_nonregular_bounds_and_corruption() {
        let root = temp_root("err");
        let mut b = PackBuilder::new(&root);
        let data = b"compressible compressible compressible compressible";
        let (pid, off) = b.append(data).unwrap();
        b.finish().unwrap();
        let pack = pack_path(&root, pid);
        assert_eq!(
            read_packed(&root, pid, off, data.len() as u64).unwrap(),
            data
        );
        assert!(read_packed(&root, uid_missing(), 0, 0).is_err());
        #[cfg(unix)]
        {
            let link = packs_dir(&root).join("link.pack");
            std::os::unix::fs::symlink(&pack, &link).unwrap();
            assert!(read_packed_path(&link, off, data.len() as u64).is_err());
        }
        assert!(read_packed_path(&root, off, 1).is_err());
        assert!(read_packed(&root, pid, 1_000_000, 0).is_err());
        let bytes = fs::read(&pack).unwrap();
        // Payload length header claims more bytes than the file holds.
        let mut bad = bytes.clone();
        let word = u32::from_le_bytes(bad[0..4].try_into().unwrap()) & 0x8000_0000 | 0x1000;
        bad[0..4].copy_from_slice(&word.to_le_bytes());
        fs::write(&pack, &bad).unwrap();
        assert!(read_packed(&root, pid, off, data.len() as u64).is_err());
        // Malformed compressed block with a valid size prefix.
        let mut corrupt = bytes;
        let word = u32::from_le_bytes(corrupt[0..4].try_into().unwrap());
        corrupt[0..4].copy_from_slice(&((word & 0x8000_0000) | 8).to_le_bytes());
        corrupt.truncate(4);
        corrupt.extend_from_slice(&(data.len() as u32).to_le_bytes());
        corrupt.extend_from_slice(&[0xff, 0xff, 0xff, 0xff]);
        fs::write(&pack, &corrupt).unwrap();
        assert!(read_packed(&root, pid, off, data.len() as u64).is_err());
        // Valid record but wrong expected length.
        let mut raw_b = PackBuilder::new(&root);
        let (p2, o2) = raw_b.append(&[1u8, 2, 3]).unwrap();
        raw_b.finish().unwrap();
        assert!(read_packed(&root, p2, o2, 4).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    fn uid_missing() -> u64 {
        0xffff_ffff_ffff_ffff
    }

    #[test]
    fn builder_drop_cleans_unfinished_temp() {
        let root = temp_root("drop");
        let mut b = PackBuilder::new(&root);
        b.append(b"data").unwrap();
        let tmp = b.tmp.clone().unwrap();
        assert!(tmp.exists());
        drop(b);
        assert!(!tmp.exists());
        assert!(pack_files(&root).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn builder_io_errors_surface_and_clean_up() {
        use std::os::unix::fs::PermissionsExt;
        (unsafe { libc::geteuid() } != 0).then(|| {
            let root = temp_root("io-create");
            let dir = packs_dir(&root);
            fs::create_dir_all(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
            let mut b = PackBuilder::new(&root);
            let err = b.append(b"x").unwrap_err();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(err.contains("cannot create pack"), "{err}");
            let _ = fs::remove_dir_all(&root);
        });
        let root = temp_root("io-write");
        let mut b = PackBuilder::new(&root);
        b.append(b"first").unwrap();
        let tmp = b.tmp.clone().unwrap();
        drop(b.file.take());
        b.file = Some(File::open(&tmp).unwrap());
        let err = b.append(b"more").unwrap_err();
        assert!(err.contains("cannot write pack"), "{err}");
        drop(b);
        assert!(!tmp.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn finish_rename_failure_removes_temp() {
        let root = temp_root("rename-fail");
        let mut b = PackBuilder::new(&root);
        b.append(b"data").unwrap();
        let dst = pack_path(&root, b.pack_id);
        fs::create_dir_all(&dst).unwrap();
        let tmp = b.tmp.clone().unwrap();
        let err = b.finish().unwrap_err();
        assert!(err.contains("cannot finalize pack"), "{err}");
        assert!(!tmp.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
