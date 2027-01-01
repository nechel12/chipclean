use std::{mem::size_of, os::windows::ffi::OsStrExt, path::Path};

use anyhow::{Context, Result, bail};
use windows::Win32::Storage::FileSystem::{
    FILE_RENAME_INFO, FileRenameInfo, SetFileInformationByHandle,
};

use super::path_guard::{self, FileIdentity, FileStamp, GuardedPath};

pub fn move_path(source: &Path, destination: &Path) -> Result<()> {
    move_path_checked(source, destination, None)
}

/// A quarantine move must not copy and then recursively delete the source.
/// If Windows cannot do one same-volume rename, both locations are left alone.
/// No fallback: recursively deleting a source can partially succeed and neither
/// a metadata-only verification nor a second deletion is a safe rollback.
pub(crate) fn move_path_checked(
    source: &Path,
    destination: &Path,
    expected: Option<FileStamp>,
) -> Result<()> {
    move_path_scoped(source, destination, expected, None, None)
}

pub(crate) fn move_path_scoped(
    source: &Path,
    destination: &Path,
    expected: Option<FileStamp>,
    source_scope: Option<FileIdentity>,
    destination_scope: Option<FileIdentity>,
) -> Result<()> {
    path_guard::checked_prefixes(destination)?;
    let name = destination
        .file_name()
        .context("Некорректное имя назначения")?;
    let source_guard = GuardedPath::mutate(source)
        .with_context(|| format!("не удалось открыть {}", source.display()))?;
    if let Some(root) = source_scope
        && !source_guard.within_root(root)?
    {
        bail!("Исходный каталог изменился после проверки");
    }
    if expected.is_some_and(|stamp| source_guard.stamp().ok() != Some(stamp)) {
        bail!("Объект изменился после проверки: {}", source.display());
    }
    let parent = destination
        .parent()
        .context("Некорректный каталог назначения")?;
    let destination_guard = GuardedPath::pin(parent)?;
    if let Some(root) = destination_scope
        && !destination_guard.within_root(root)?
    {
        bail!("Каталог назначения изменился после проверки");
    }
    if !destination_guard.metadata()?.is_dir() {
        bail!("Назначение не является каталогом: {}", parent.display());
    }
    if source_guard.identity()?.volume != destination_guard.identity()?.volume {
        bail!("Перенос между дисками недоступен: исходный объект сохранён");
    }

    // The full path form is supported by Windows runners that reject the
    // relative RootDirectory form. Keep both the lexical and canonical parent
    // paths pinned and verify they name the same directory before renaming.
    let canonical_parent = path_guard::canonical_existing(parent)?;
    let canonical_guard = GuardedPath::pin(&canonical_parent)?;
    if canonical_guard.identity()? != destination_guard.identity()? {
        bail!("Каталог назначения изменился после проверки");
    }
    let full_name = canonical_parent.join(name);
    let mut name: Vec<u16> = full_name.as_os_str().encode_wide().collect();
    let name_len = u32::try_from(name.len() * size_of::<u16>())?;
    name.push(0);
    // Use sizeof(header) plus the complete name (including the NUL) to cover
    // the C structure's trailing padding as well as the variable array.
    let bytes = size_of::<FILE_RENAME_INFO>() + name.len() * size_of::<u16>();
    let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
    let pointer = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    let info = FILE_RENAME_INFO {
        FileNameLength: name_len,
        ..Default::default()
    };
    // SAFETY: the aligned buffer contains the header and the full UTF-16 name,
    // and the source and both verified destination parent handles outlive the syscall.
    unsafe {
        pointer.write(info);
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*pointer).FileName).cast::<u16>(),
            name.len(),
        );
        SetFileInformationByHandle(
            source_guard.handle(),
            FileRenameInfo,
            pointer.cast(),
            u32::try_from(bytes)?,
        )
    }
    .with_context(|| {
        format!(
            "не удалось безопасно переместить {} в {}",
            source.display(),
            destination.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn moves_a_file_without_copying() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.bin");
        let destination = dir.path().join("moved.bin");
        fs::write(&source, b"payload").unwrap();
        let source_id = GuardedPath::observe(&source).unwrap().identity().unwrap();
        move_path(&source, &destination).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&destination).unwrap(), b"payload");
        assert_eq!(
            GuardedPath::observe(&destination)
                .unwrap()
                .identity()
                .unwrap(),
            source_id
        );
    }

    #[test]
    fn moves_a_directory_without_copying() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("nested").join("a.bin"), b"payload").unwrap();
        move_path(&source, &destination).unwrap();
        assert!(!source.exists());
        assert_eq!(
            fs::read(destination.join("nested").join("a.bin")).unwrap(),
            b"payload"
        );
    }

    #[test]
    fn never_replaces_an_existing_destination() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.bin");
        let destination = dir.path().join("destination.bin");
        fs::write(&source, b"source").unwrap();
        fs::write(&destination, b"destination").unwrap();
        assert!(move_path(&source, &destination).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"source");
        assert_eq!(fs::read(&destination).unwrap(), b"destination");
    }

    #[test]
    fn refuses_redirected_destination_parent_and_preserves_source() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.bin");
        fs::write(&source, b"payload").unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        let link = dir.path().join("link");
        path_guard::tests::create_test_junction(&link, &target);
        assert!(move_path(&source, &link.join("file")).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"payload");
        assert!(fs::read_dir(&target).unwrap().next().is_none());
        fs::remove_dir(&link).unwrap();
    }
}
