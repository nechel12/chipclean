use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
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

use super::path_guard::{self, FileStamp, GuardedPath};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_TEMP_ATTEMPTS: usize = 64;

pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_atomic(path, &serde_json::to_vec_pretty(value)?)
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
    if crate::config::app_directory_is_known(path) {
        return crate::config::verified_app_directory(path, create);
    }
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
    // Validate the entire relative path before creating even its first
    // missing component. An invalid suffix cannot leave a partial directory.
    let names = relative
        .components()
        .map(|component| {
            let Component::Normal(name) = component else {
                anyhow::bail!("invalid relative directory");
            };
            path_guard::validate_child_name(name)?;
            Ok(name)
        })
        .collect::<Result<Vec<_>>>()?;
    let mut parent = root.try_clone_guard()?;
    for name in names {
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

    path_guard::validate_child_name(name)?;
    let parent_guard = match crate::config::pinned_app_parent(parent)? {
        Some(guard) => guard,
        None => pin_directory(parent, true)?.context("destination parent unavailable")?,
    };
    // Capture the exact ordinary destination if one exists. Replacing an
    // existing name is authorized only if that object has not demonstrably
    // changed; a previously absent destination must never be replaced.
    let expected = destination_stamp(&parent_guard, name)?;
    write_checked_child(&parent_guard, path, expected, counter, write)
}

/// A caller that has already parsed a file must supply that exact version.
/// None means the leaf was absent in this same held parent, not "overwrite".
pub(crate) fn write_json_if_unchanged<T: Serialize>(
    parent: &GuardedPath,
    name: &OsStr,
    expected: Option<FileStamp>,
    value: &T,
) -> Result<()> {
    write_bytes_if_unchanged(parent, name, expected, &serde_json::to_vec_pretty(value)?)
}

/// Write to an already held directory. A newly generated backup must pass
/// None to refuse replacing any pre-existing name. Existing metadata may
/// pass the stamp captured with its exact original contents. As for the
/// ordinary atomic writer, this check is not an OS-level atomic CAS.
pub(crate) fn write_bytes_if_unchanged(
    parent: &GuardedPath,
    name: &OsStr,
    expected: Option<FileStamp>,
    bytes: &[u8],
) -> Result<()> {
    path_guard::validate_child_name(name)?;
    write_checked_child(parent, Path::new(name), expected, &TEMP_COUNTER, |f| {
        f.write_all(bytes)
    })
}

/// Confirm the published bytes and pin that exact ordinary file. Callers
/// may hold this guard until the corresponding registry mutation ends.
pub(crate) fn pin_written_bytes(
    parent: &GuardedPath,
    name: &OsStr,
    expected: &[u8],
) -> Result<GuardedPath> {
    path_guard::validate_child_name(name)?;
    let guard = parent.pin_child(name)?;
    path_guard::require_single_link_file(guard.file())
        .context("Published backup must be an ordinary single-link file")?;
    let stamp = guard.stamp()?;
    let metadata = guard.metadata()?;
    if !metadata.is_file() || metadata.len() != expected.len() as u64 {
        anyhow::bail!("Published file size changed");
    }
    let mut file = guard.file();
    let mut buffer = [0_u8; 8192];
    for chunk in expected.chunks(buffer.len()) {
        file.read_exact(&mut buffer[..chunk.len()])?;
        if &buffer[..chunk.len()] != chunk {
            anyhow::bail!("Published file contents changed");
        }
    }
    if file.read(&mut buffer[..1])? != 0 || guard.stamp()? != stamp {
        anyhow::bail!("Published file contents changed");
    }
    path_guard::require_single_link_file(guard.file())
        .context("Published backup acquired an additional link")?;
    Ok(guard)
}

fn write_checked_child(
    parent_guard: &GuardedPath,
    path: &Path,
    expected: Option<FileStamp>,
    counter: &AtomicU64,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<()> {
    let name = path.file_name().context("missing destination name")?;
    let parent = path.parent().context("invalid destination parent")?;
    let (temp, mut file) = reserve_temp(parent_guard, name, counter)
        .with_context(|| format!("не удалось создать временный файл для {}", path.display()))?;

    let written = write(&mut file).and_then(|_| file.sync_all());
    if let Err(err) = written {
        discard_reserved(&file, &parent.join(&temp));
        return Err(err).with_context(|| format!("не удалось записать {}", path.display()));
    }
    let unchanged = destination_stamp(parent_guard, name).and_then(|current| {
        if current == expected {
            Ok(())
        } else {
            anyhow::bail!("Destination changed while saving")
        }
    });
    if let Err(err) = unchanged {
        // No publication was attempted, so the reserved object is still ours.
        discard_reserved(&file, &parent.join(&temp));
        return Err(err).with_context(|| format!("нельзя заменить {}", path.display()));
    }
    // With an existing target Win32 checks and renames separately; this is
    // not an atomic compare-and-swap against an independent concurrent writer.
    // For an absent target the native rename also forbids replacement.
    // A native rename might report an indeterminate failure after submitting
    // the operation. Never dispose the source handle after any such failure:
    // it might already be the published destination. Keep the reservation (or
    // completed destination) intact and surface the error instead.
    if let Err(err) =
        super::fs_move::rename_handle_in_directory(&file, parent_guard, name, expected.is_some())
    {
        return Err(err).with_context(|| {
            format!(
                "Не удалось подтвердить замену {}. Возможный временный файл {} сохранён.",
                path.display(),
                parent.join(&temp).display()
            )
        });
    }
    Ok(())
}

fn destination_stamp(parent: &GuardedPath, name: &OsStr) -> Result<Option<FileStamp>> {
    match parent.pin_child(name) {
        Ok(existing) if !existing.metadata()?.is_file() => {
            anyhow::bail!("Destination is not a regular file");
        }
        Ok(existing) => Ok(Some(existing.stamp()?)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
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
    #[test]
    fn held_backup_write_refuses_collision_and_verifies_exact_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let directory = GuardedPath::pin(temp.path()).unwrap();
        let name = OsStr::new("backup.reg");
        let path = temp.path().join(name);
        write_bytes_if_unchanged(&directory, name, None, b"original").unwrap();
        assert!(write_bytes_if_unchanged(&directory, name, None, b"replacement").is_err());
        assert!(pin_written_bytes(&directory, name, b"different").is_err());
        assert!(pin_written_bytes(&directory, name, b"Original").is_err());
        let alias = temp.path().join("alias.reg");
        std::fs::hard_link(&path, &alias).unwrap();
        assert!(pin_written_bytes(&directory, name, b"original").is_err());
        std::fs::remove_file(alias).unwrap();
        let pinned = pin_written_bytes(&directory, name, b"original").unwrap();
        // Another process must not truncate an inverse before its edit ends.
        assert!(std::fs::write(&path, b"external").is_err());
        drop(pinned);
        assert_eq!(std::fs::read(path).unwrap(), b"original");
    }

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
        // The native publication failed. Its reservation is deliberately
        // preserved rather than guessing whether the handle moved.
        assert_eq!(fs::read(candidate(dir.path(), 0)).unwrap(), b"new");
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
        assert!(pin_directory_from(&root, Path::new(r"prefix\..\outside"), true).is_err());
        assert!(pin_directory_from(&root, Path::new(r"prefix\bad*name"), true).is_err());
        assert!(!root_path.join("prefix").exists());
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

    #[test]
    fn does_not_overwrite_a_destination_created_during_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("state.json");
        let counter = AtomicU64::new(0);
        let result = write_atomic_with(&dest, &counter, |file| {
            fs::write(&dest, b"concurrent creation")?;
            file.write_all(b"new")
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"concurrent creation");
        assert!(!candidate(dir.path(), 0).exists());
    }

    #[test]
    fn does_not_overwrite_a_destination_changed_during_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("state.json");
        fs::write(&dest, b"old").unwrap();
        let counter = AtomicU64::new(0);
        let result = write_atomic_with(&dest, &counter, |file| {
            fs::write(&dest, b"different contents with a different length")?;
            file.write_all(b"new")
        });
        assert!(result.is_err());
        assert_eq!(
            fs::read(&dest).unwrap(),
            b"different contents with a different length"
        );
        assert!(!candidate(dir.path(), 0).exists());
    }
}
