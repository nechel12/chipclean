use std::{
    fs::File,
    io::{BufReader, Read},
    path::Path,
};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

pub type Sha256Digest = [u8; 32];

pub fn sha256_bytes(bytes: &[u8]) -> Sha256Digest {
    Sha256::digest(bytes).into()
}

/// Streams the file through SHA-256 so large `.reg` backups do not have to be
/// held in memory just to verify that they did not change after preview.
pub fn sha256_file(path: &Path) -> Result<Sha256Digest> {
    let file =
        File::open(path).with_context(|| format!("не удалось открыть {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];

    loop {
        let read = reader
            .read(&mut buffer)
            .with_context(|| format!("не удалось прочитать {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }

    Ok(hasher.finalize().into())
}

pub fn hex(digest: &Sha256Digest) -> String {
    let mut text = String::with_capacity(64);
    for byte in digest {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_sha256_matches_independent_vectors_across_buffer_boundaries() {
        // Vectors generated independently with Python hashlib using byte i % 251.
        let fixtures = [
            (
                0,
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                65_535,
                "dda402a2c028f0cbbdbc5c6ebae965eed9c75f71236e7022b0386d3455d5ae2f",
            ),
            (
                65_536,
                "4b640d85ab3ba30fd02c9fc9db4a8928f416322ad27022ea58a65aaee68a4df2",
            ),
            (
                65_537,
                "237356e18b503616912abb8ffaed3a72591e397d4ac294c4637917d48a3f529d",
            ),
            (
                131_091,
                "6643bff77e820ad90f273b4032c095c459f32b2cb0fa3446e3d721d06797c5bb",
            ),
        ];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-backup");
        for (len, expected) in fixtures {
            let bytes: Vec<_> = (0..len).map(|i| (i % 251) as u8).collect();
            std::fs::write(&path, &bytes).unwrap();
            assert_eq!(hex(&sha256_bytes(&bytes)), expected, "buffer length {len}");
            assert_eq!(
                hex(&sha256_file(&path).unwrap()),
                expected,
                "file length {len}"
            );
        }
    }

    #[test]
    fn same_length_change_after_full_buffer_is_detected_and_missing_file_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synthetic-backup");
        let mut bytes: Vec<_> = (0..65_537).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let approved = sha256_file(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 0x80;
        std::fs::write(&path, &bytes).unwrap();
        let changed = sha256_file(&path).unwrap();
        assert_ne!(changed, approved);
        assert_eq!(
            hex(&changed),
            "e017b5f680769976c9d0eb73721bcefc49f786426cbeaba57932e42ff61a55c4"
        );
        assert!(sha256_file(&dir.path().join("absent")).is_err());
    }
}
