use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Context, Result, anyhow};
use serde::Serialize;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_TEMP_ATTEMPTS: usize = 64;

pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_atomic(path, &serde_json::to_vec_pretty(value)?)
}

pub fn write_json_atomic_compact<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_atomic(path, &serde_json::to_vec(value)?)
}

/// Атомарно заменяет файл произвольными байтами (например, скачанной базой).
pub fn write_bytes_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    write_atomic(path, contents)
}

/// The caller must choose a trusted destination directory. Atomic replacement
/// is not a privilege boundary for a path another principal can redirect.
fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    write_atomic_with(path, &TEMP_COUNTER, |f| f.write_all(contents))
}

// Keep the reservation, write/sync and final rename as separate steps: a
// failed reservation must never be treated as a temporary file we own.
fn write_atomic_with(
    path: &Path,
    counter: &AtomicU64,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("некорректный путь: {}", path.display()))?;

    fs::create_dir_all(parent)
        .with_context(|| format!("не удалось создать {}", parent.display()))?;

    let (temp, mut file) = reserve_temp(parent, name, counter)
        .with_context(|| format!("не удалось создать временный файл для {}", path.display()))?;

    let written = write(&mut file).and_then(|_| file.sync_all());
    if let Err(err) = written {
        drop(file);
        discard_reserved(&temp);
        return Err(err).with_context(|| format!("не удалось записать {}", path.display()));
    }
    // Keep the reservation handle open until the name has been published.
    // Rust's standard Windows file sharing flags allow this rename.
    if let Err(err) = fs::rename(&temp, path) {
        drop(file);
        discard_reserved(&temp);
        return Err(err).with_context(|| format!("не удалось заменить {}", path.display()));
    }
    Ok(())
}

fn reserve_temp(parent: &Path, name: &OsStr, counter: &AtomicU64) -> io::Result<(PathBuf, File)> {
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let nonce = counter.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(
            ".{}.{}.{}.tmp",
            name.to_string_lossy(),
            std::process::id(),
            nonce
        ));
        match File::create_new(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no unused temporary file name",
    ))
}

fn discard_reserved(temp: &Path) {
    if let Err(err) = fs::remove_file(temp)
        && err.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(%err, path = %temp.display(), "could not remove reserved temporary file");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn replaces_an_existing_file_without_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, b"{\"value\":1}").unwrap();

        write_json_atomic(&path, &json!({ "value": 2 })).unwrap();

        let parsed: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(parsed["value"], 2);
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from("state.json")]);
    }

    #[test]
    fn creates_missing_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("state.json");

        write_json_atomic(&path, &json!({ "ok": true })).unwrap();

        assert!(path.is_file());
    }

    #[test]
    fn rejects_a_path_without_a_file_name() {
        let dir = tempfile::tempdir().unwrap();
        assert!(write_json_atomic(dir.path(), &json!({})).is_err());
    }

    fn candidate(parent: &Path, nonce: usize) -> PathBuf {
        parent.join(format!(".state.json.{}.{nonce}.tmp", std::process::id()))
    }

    #[test]
    fn preexisting_temp_is_neither_overwritten_nor_removed() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("state.json");
        let other = candidate(dir.path(), 0);
        fs::write(&other, b"unrelated data").unwrap();
        let counter = AtomicU64::new(0);
        write_atomic_with(&dest, &counter, |file| file.write_all(b"new")).unwrap();
        assert_eq!(fs::read(&other).unwrap(), b"unrelated data");
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        assert!(!candidate(dir.path(), 1).exists());
    }

    #[test]
    fn exhausted_reservations_fail_without_touching_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("state.json");
        fs::write(&dest, b"original").unwrap();
        for n in 0..MAX_TEMP_ATTEMPTS {
            fs::write(candidate(dir.path(), n), b"existing").unwrap();
        }
        let counter = AtomicU64::new(0);
        assert!(write_atomic_with(&dest, &counter, |_| panic!("no file reserved")).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"original");
        for n in 0..MAX_TEMP_ATTEMPTS {
            assert_eq!(fs::read(candidate(dir.path(), n)).unwrap(), b"existing");
        }
    }

    #[test]
    fn failed_write_discards_partial_output_but_preserves_original_and_collision() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("state.json");
        fs::write(&dest, b"original").unwrap();
        fs::write(candidate(dir.path(), 0), b"other").unwrap();
        let counter = AtomicU64::new(0);
        assert!(
            write_atomic_with(&dest, &counter, |file| {
                file.write_all(b"partial")?;
                Err(io::Error::other("simulated write failure"))
            })
            .is_err()
        );
        assert_eq!(fs::read(&dest).unwrap(), b"original");
        assert_eq!(fs::read(candidate(dir.path(), 0)).unwrap(), b"other");
        assert!(!candidate(dir.path(), 1).exists());
    }

    #[test]
    fn failed_publish_leaves_destination_and_unrelated_entries_alone() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("state.json");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("keep"), b"keep").unwrap();
        let counter = AtomicU64::new(0);
        assert!(write_atomic_with(&dest, &counter, |file| file.write_all(b"new")).is_err());
        assert_eq!(fs::read(dest.join("keep")).unwrap(), b"keep");
        assert!(!candidate(dir.path(), 0).exists());
    }
}
