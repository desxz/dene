//! SHA-256 hex digests for content-addressed blob identity, via
//! the `sha2` crate (hardware-accelerated where available).
//! Integrity/dedup only, not a security boundary; digests are
//! identical to the scalar implementation this replaced.

use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::Path;

/// Streamed file hash; None on any read error (callers treat that as
/// "cannot capture", never as a usable identity).
pub(crate) fn hash_file_hex(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return None,
        }
    }
    Some(hex(&hasher.finalize()))
}

pub(crate) fn hash_bytes_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex(&hasher.finalize())
}

fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0xf)] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn hash_of(data: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(data);
        hex(&hasher.finalize())
    }

    fn temp_file(tag: &str, data: &[u8]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("dene-sha-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let file = root.join("f.bin");
        fs::write(&file, data).unwrap();
        file
    }

    #[test]
    fn standard_test_vectors() {
        let cases: Vec<(Vec<u8>, &str)> = vec![
            (
                Vec::new(),
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc".to_vec(),
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq".to_vec(),
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
            (
                vec![b'a'; 64],
                "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
            ),
            (
                vec![b'a'; 1_000_000],
                "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
            ),
        ];
        for (data, expected) in cases {
            let file = temp_file("vec", &data);
            assert_eq!(hash_file_hex(&file).as_deref(), Some(expected));
            let _ = fs::remove_dir_all(file.parent().unwrap());
        }
    }

    #[test]
    fn hash_file_errors_are_none() {
        let file = temp_file("errs", b"payload");
        let root = file.parent().unwrap().to_path_buf();
        assert_eq!(hash_file_hex(&file), Some(hash_of(b"payload")));
        assert_eq!(hash_file_hex(&root.join("missing")), None);
        assert_eq!(hash_file_hex(&root), None, "directory read fails");
        let _ = fs::remove_dir_all(&root);
    }
}
