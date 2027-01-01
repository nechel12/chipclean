use anyhow::{Context, Result, bail};
use std::{
    ffi::OsStr,
    fs::File,
    io,
    mem::size_of,
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    path::Path,
};
use windows::{
    Wdk::Storage::FileSystem::{
        FILE_RENAME_INFORMATION, FILE_RENAME_INFORMATION_0, FileRenameInformation,
        NtSetInformationFile,
    },
    Win32::{
        Foundation::{HANDLE, RtlNtStatusToDosError, STATUS_PENDING, WAIT_OBJECT_0},
        System::{
            IO::IO_STATUS_BLOCK,
            Threading::{INFINITE, WaitForSingleObject},
        },
    },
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

    // A native directory-relative rename targets the already verified
    // directory handle, not a second resolution of an absolute path.
    rename_handle_in_directory(source_guard.file(), &destination_guard, name, false).with_context(
        || {
            format!(
                "не удалось безопасно переместить {} в {}",
                source.display(),
                destination.display()
            )
        },
    )
}

/// The source is an owned synchronous file handle; the target is exactly a
/// single name relative to a held, verified destination directory. Callers
/// must validate source identity and scope and authorize replacement separately.
pub(crate) fn rename_handle_in_directory(
    source: &File,
    parent: &GuardedPath,
    name: &OsStr,
    replace: bool,
) -> Result<()> {
    if !parent.metadata()?.is_dir() {
        bail!("Назначение не является каталогом");
    }
    let source_meta = source.metadata()?;
    if path_guard::is_reparse(&source_meta)
        || !(source_meta.is_file() || source_meta.is_dir())
        || path_guard::file_identity(source)?.volume != parent.identity()?.volume
    {
        bail!("Недопустимый исходный объект или перенос между дисками");
    }
    let name: Vec<u16> = name.encode_wide().collect();
    if name.is_empty()
        || name
            .iter()
            .any(|unit| matches!(*unit, 0 | 42 | 47 | 58 | 63 | 92))
        || matches!(name.last(), Some(32 | 46))
    {
        bail!("Некорректное имя назначения");
    }
    let name_len = u32::try_from(name.len() * size_of::<u16>())?;
    let bytes = size_of::<FILE_RENAME_INFORMATION>() + name.len() * size_of::<u16>();
    let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
    let pointer = storage.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    let info = FILE_RENAME_INFORMATION {
        Anonymous: FILE_RENAME_INFORMATION_0 {
            Flags: u32::from(replace),
        },
        RootDirectory: parent.handle(),
        FileNameLength: name_len,
        ..Default::default()
    };
    let mut status_block = IO_STATUS_BLOCK::default();
    let source = HANDLE(source.as_raw_handle());
    // SAFETY: aligned buffer contains the header and full length-delimited
    // UTF-16 component; the synchronous source and verified target directory
    // handles, storage and status block remain live through the native call.
    let mut status = unsafe {
        pointer.write(info);
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*pointer).FileName).cast::<u16>(),
            name.len(),
        );
        NtSetInformationFile(
            source,
            &mut status_block,
            pointer.cast(),
            u32::try_from(bytes)?,
            FileRenameInformation,
        )
    };
    if status == STATUS_PENDING {
        if unsafe { WaitForSingleObject(source, INFINITE) } != WAIT_OBJECT_0 {
            bail!("Не удалось дождаться завершения перемещения");
        }
        status = unsafe { status_block.Anonymous.Status };
    }
    if status.0 < 0 {
        return Err(
            io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32).into(),
        );
    }
    Ok(())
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
