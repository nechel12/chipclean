use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Write},
    mem::size_of,
    os::windows::io::AsRawHandle,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle},
};

use super::path_guard::{self, GuardedPath};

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

/// The caller must still authorize the destination. The writer refuses
/// reparse paths and pins directory identities, but a normal absolute path
/// outside the caller's authorized storage is not automatically authorized.
fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    write_atomic_with(path, &TEMP_COUNTER, |f| f.write_all(contents))
}

/// Open or create a directory one component at a time, keeping a verified
/// parent alive when creating each child. Never create through a junction or
/// a relative path. A missing directory with create=false is not an error.
pub(crate) fn pin_directory(path: &Path, create: bool) -> Result<Option<GuardedPath>> {
    let prefixes = path_guard::checked_prefixes(path)?;
    let root = prefixes.first().context("missing volume root")?;
    let parent = GuardedPath::pin(root)?;
    let relative = path.strip_prefix(root)?;
    pin_directory_from(&parent, relative, create)
}

/// Resolve or create descendants of an already authorized actual directory.
/// A DOS drive mapping or path prefix is never resolved again.
pub(crate) fn pin_directory_from(
    root: &GuardedPath,
    relative: &Path,
    create: bool,
) -> Result<Option<GuardedPath>> {
    if !root.metadata()?.is_dir() {
        anyhow::bail!("root is not a directory");
    }
    let mut parent = root.try_clone_guard()?;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            anyhow::bail!("invalid relative directory");
        };
        let guard = match parent.pin_child(name) {
            Ok(guard) => guard,
            Err(err) if err.kind() == io::ErrorKind::NotFound && create => {
                match parent.create_directory_child(name) {
                    Ok(guard) => guard,
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                        parent.pin_child(name)?
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound && !create => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        if !guard.metadata()?.is_dir() || !guard.parent_in_scope(parent.identity()?, true)? {
            anyhow::bail!("Directory changed during verification");
        }
        parent = guard;
    }
    Ok(Some(parent))
}

// Keep the reservation and its actual parent handle alive through write/sync/
// rename. A failed operation may delete only the exclusively created object,
// never whatever happens to occupy its old name.
fn write_atomic_with(
    path: &Path,
    counter: &AtomicU64,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<()> {
    path_guard::checked_prefixes(path)?;
    let parent = path.parent().context("invalid destination parent")?;
    let name = path
        .file_name()
        .ok_or_else(|| anyhow!("некорректный путь: {}", path.display()))?;

    let parent_guard = pin_directory(parent, true)?.context("destination parent unavailable")?;
    // Check an existing destination as an ordinary file without following its
    // target. Final publication replaces the directory entry, not its contents.
    match parent_guard.pin_child(name) {
        Ok(existing) if !existing.metadata()?.is_file() => {
            anyhow::bail!("Destination is not a regular file");
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }

    let (temp, mut file) = reserve_temp(&parent_guard, name, counter)
        .with_context(|| format!("не удалось создать временный файл для {}", path.display()))?;

    let written = write(&mut file).and_then(|_| file.sync_all());
    if let Err(err) = written {
        discard_reserved(&file, &parent.join(&temp));
        return Err(err).with_context(|| format!("не удалось записать {}", path.display()));
    }
    if let Err(err) = super::fs_move::rename_handle_in_directory(&file, &parent_guard, name, true) {
        discard_reserved(&file, &parent.join(&temp));
        return Err(err).with_context(|| format!("не удалось заменить {}", path.display()));
    }
    Ok(())
}

fn reserve_temp(
    parent: &GuardedPath,
    name: &OsStr,
    counter: &AtomicU64,
) -> io::Result<(PathBuf, File)> {
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let nonce = counter.fetch_add(1, Ordering::Relaxed);
        let temp = PathBuf::from(format!(
            ".{}.{}.{}.tmp",
            name.to_string_lossy(),
            std::process::id(),
            nonce
        ));
        match parent.create_file_child(temp.as_os_str()) {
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

fn discard_reserved(file: &File, path: &Path) {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: this is the same exclusively created, DELETE-capable handle. No
    // path lookup is performed. If deletion is denied, leave the orphan rather
    // than risk deleting a substituted name.
    let deleted = unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if let Err(err) = deleted {
        tracing::warn!(%err, path = %path.display(), "could not remove owned temporary file");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{
        fs::{self, OpenOptions},
        os::windows::fs::OpenOptionsExt,
    };
    use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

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

    #[test]
    fn redirected_parent_is_refused_before_any_directory_or_file_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let link = dir.path().join("redirect");
        crate::core::path_guard::tests::create_test_junction(&link, &outside);
        let path = link.join("missing").join("state.json");
        assert!(write_json_atomic(&path, &json!({ "ok": true })).is_err());
        assert!(!outside.join("missing").exists());
        fs::remove_dir(&link).unwrap();
    }

    #[test]
    fn reservation_refuses_other_writers_and_renames_until_published() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("state.json");
        let temp = candidate(dir.path(), 0);
        let moved = dir.path().join("other-name");
        let counter = AtomicU64::new(0);
        write_atomic_with(&dest, &counter, |file| {
            assert!(fs::write(&temp, b"wrong").is_err());
            assert!(fs::rename(&temp, &moved).is_err());
            file.write_all(b"own")
        })
        .unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"own");
        assert!(!temp.exists() && !moved.exists());
    }

    #[test]
    fn occupied_destination_handles_fail_closed_without_removing_original() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("state.json");
        fs::write(&dest, b"original").unwrap();
        let _held = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(&dest)
            .unwrap();
        let counter = AtomicU64::new(0);
        assert!(write_atomic_with(&dest, &counter, |f| f.write_all(b"new")).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"original");
        assert!(!candidate(dir.path(), 0).exists());
    }

    #[test]
    fn relative_directory_creation_never_reaches_a_parent_or_outside_root() {
        let dir = tempfile::tempdir().unwrap();
        let root_path = dir.path().join("approved");
        fs::create_dir(&root_path).unwrap();
        let root = GuardedPath::pin(&root_path).unwrap();
        assert!(
            pin_directory_from(&root, Path::new("missing"), false)
                .unwrap()
                .is_none()
        );
        assert!(pin_directory_from(&root, Path::new(r"..\outside"), true).is_err());
        assert!(!dir.path().join("outside").exists());
        let nested = pin_directory_from(&root, Path::new(r"new\nested"), true)
            .unwrap()
            .unwrap();
        assert!(
            nested
                .parent_in_scope(root.identity().unwrap(), false)
                .unwrap()
        );
        assert!(root_path.join(r"new\nested").is_dir());
    }

    #[test]
    fn replacing_an_existing_hard_link_does_not_modify_its_other_name() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("state.json");
        let keep = dir.path().join("other");
        fs::write(&keep, b"old").unwrap();
        fs::hard_link(&keep, &dest).unwrap();
        write_bytes_atomic(&dest, b"new").unwrap();
        assert_eq!(fs::read(&keep).unwrap(), b"old");
        assert_eq!(fs::read(&dest).unwrap(), b"new");
    }
}
