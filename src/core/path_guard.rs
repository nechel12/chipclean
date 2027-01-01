use std::{
    fs::{self, File, Metadata, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
};

use anyhow::{Context, Result, bail};
use windows::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
            FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NTCREATEFILE_CREATE_DISPOSITION,
            NtCreateFile,
        },
    },
    Win32::{
        Foundation::{
            HANDLE, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, RtlNtStatusToDosError,
            STATUS_NOT_A_DIRECTORY, UNICODE_STRING,
        },
        Storage::FileSystem::{
            DELETE, FILE_ACCESS_RIGHTS, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_BASIC_INFO, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_WRITE,
            FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_MODE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FileBasicInfo, FileDispositionInfo,
            FileIdInfo, GetDriveTypeW, GetFileInformationByHandleEx, SYNCHRONIZE,
            SetFileInformationByHandle,
        },
        System::IO::IO_STATUS_BLOCK,
    },
    core::{PCWSTR, PWSTR},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FileIdentity {
    pub(crate) volume: u64,
    id: [u8; 16],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) identity: FileIdentity,
    pub(crate) size: u64,
    created: i64,
    modified: i64,
    changed: i64,
    attrs: u32,
}

/// The directory handles keep each ancestor in place until the operation ends.
/// No path is canonicalized before it has been checked for reparse points.
/// Access to an unsupported volume or a conflicting open handle fails closed.
pub(crate) struct GuardedPath {
    _parents: Vec<File>,
    file: File,
}

impl GuardedPath {
    /// A snapshot of a file. The leaf may change; compare its stamp on mutation.
    #[cfg(test)]
    pub(crate) fn observe(path: &Path) -> io::Result<Self> {
        Self::open(path, false, true)
    }

    /// Keep a directory (or other object) pinned during a read-only traversal.
    pub(crate) fn pin(path: &Path) -> io::Result<Self> {
        Self::open(path, false, false)
    }

    pub(crate) fn mutate(path: &Path) -> io::Result<Self> {
        Self::open(path, true, false)
    }

    fn open(path: &Path, delete: bool, share_leaf: bool) -> io::Result<Self> {
        let prefixes = checked_prefixes(path)?;
        if delete && prefixes.len() < 2 {
            return Err(invalid_path());
        }
        let mut iter = prefixes.iter();
        let root = iter.next().ok_or_else(invalid_path)?;
        let mut file = open_volume_root(root)?;
        let mut parents = Vec::new();
        for (index, child) in iter.enumerate() {
            let is_last = index + 2 == prefixes.len();
            // Every lookup after the local volume root is exactly one name
            // relative to the already opened directory. No path prefix can
            // be resolved again through a replacement junction.
            let name = child.file_name().ok_or_else(invalid_path)?;
            let next = if is_last {
                open_child(&file, name, true, delete, share_leaf).or_else(|err| {
                    if err.raw_os_error()
                        == Some(unsafe { RtlNtStatusToDosError(STATUS_NOT_A_DIRECTORY) } as i32)
                    {
                        open_child(&file, name, false, delete, share_leaf)
                    } else {
                        Err(err)
                    }
                })?
            } else {
                open_child(&file, name, true, false, false)?
            };
            parents.push(file);
            file = next;
        }
        let guard = Self {
            _parents: parents,
            file,
        };
        guard.validate_chain()?;
        Ok(guard)
    }

    /// Open a single child directly relative to this held directory. Returned
    /// guard owns duplicates of the entire existing ancestor chain.
    pub(crate) fn pin_child(&self, name: &std::ffi::OsStr) -> io::Result<Self> {
        let mut components = Path::new(name).components();
        if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
            return Err(invalid_path());
        }
        let child = open_child(&self.file, name, true, false, false).or_else(|err| {
            if err.raw_os_error()
                == Some(unsafe { RtlNtStatusToDosError(STATUS_NOT_A_DIRECTORY) } as i32)
            {
                open_child(&self.file, name, false, false, false)
            } else {
                Err(err)
            }
        })?;
        self.child_guard(child)
    }

    /// Create an ordinary direct child using this exact held directory handle.
    /// FILE_CREATE never opens an existing entry, even if it collides.
    pub(crate) fn create_directory_child(&self, name: &std::ffi::OsStr) -> io::Result<Self> {
        self.validate_chain()?;
        let child = open_relative(
            &self.file,
            name,
            true,
            FILE_READ_ATTRIBUTES | FILE_READ_DATA | FILE_TRAVERSE | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            FILE_CREATE,
        )?;
        self.child_guard(child)
    }

    /// A newly created regular file owned by the caller. Deny external
    /// write/delete sharing while its original write/DELETE handle is held.
    pub(crate) fn create_file_child(&self, name: &std::ffi::OsStr) -> io::Result<File> {
        self.validate_chain()?;
        open_relative(
            &self.file,
            name,
            false,
            FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | DELETE | SYNCHRONIZE,
            FILE_SHARE_READ,
            FILE_CREATE,
        )
    }

    pub(crate) fn try_clone_guard(&self) -> io::Result<Self> {
        self.validate_chain()?;
        Ok(Self {
            _parents: self
                ._parents
                .iter()
                .map(File::try_clone)
                .collect::<io::Result<Vec<_>>>()?,
            file: self.file.try_clone()?,
        })
    }

    fn child_guard(&self, child: File) -> io::Result<Self> {
        let mut parents = self
            ._parents
            .iter()
            .map(File::try_clone)
            .collect::<io::Result<Vec<_>>>()?;
        parents.push(self.file.try_clone()?);
        let guard = Self {
            _parents: parents,
            file: child,
        };
        guard.validate_chain()?;
        Ok(guard)
    }

    fn validate_chain(&self) -> io::Result<()> {
        for parent in &self._parents {
            let metadata = parent.metadata()?;
            if is_reparse(&metadata) || !metadata.is_dir() {
                return Err(invalid_path());
            }
        }
        let metadata = self.file.metadata()?;
        if is_reparse(&metadata) || !(metadata.is_file() || metadata.is_dir()) {
            return Err(invalid_path());
        }
        Ok(())
    }

    pub(crate) fn handle(&self) -> HANDLE {
        HANDLE(self.file.as_raw_handle())
    }

    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    pub(crate) fn metadata(&self) -> io::Result<Metadata> {
        self.validate_chain()?;
        self.file.metadata()
    }

    pub(crate) fn identity(&self) -> io::Result<FileIdentity> {
        self.validate_chain()?;
        file_identity(&self.file)
    }

    pub(crate) fn parent_in_scope(&self, root: FileIdentity, direct: bool) -> io::Result<bool> {
        self.validate_chain()?;
        if direct {
            return self
                ._parents
                .last()
                .map(file_identity)
                .transpose()
                .map(|id| id == Some(root));
        }
        for parent in &self._parents {
            if file_identity(parent)? == root {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn within_root(&self, root: FileIdentity) -> io::Result<bool> {
        Ok(self.identity()? == root || self.parent_in_scope(root, false)?)
    }

    pub(crate) fn stamp(&self) -> io::Result<FileStamp> {
        let mut basic = FILE_BASIC_INFO::default();
        unsafe {
            GetFileInformationByHandleEx(
                self.handle(),
                FileBasicInfo,
                (&mut basic as *mut FILE_BASIC_INFO).cast(),
                std::mem::size_of::<FILE_BASIC_INFO>() as u32,
            )
        }
        .map_err(io::Error::other)?;
        Ok(FileStamp {
            identity: self.identity()?,
            size: self.metadata()?.len(),
            created: basic.CreationTime,
            modified: basic.LastWriteTime,
            changed: basic.ChangeTime,
            attrs: basic.FileAttributes,
        })
    }

    pub(crate) fn remove(&self, directory: bool, expected: FileIdentity) -> io::Result<()> {
        let metadata = self.metadata()?;
        if self.identity()? != expected
            || is_reparse(&metadata)
            || (metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY.0 != 0) != directory
        {
            return Err(io::Error::other("Объект изменился после проверки"));
        }
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        unsafe {
            SetFileInformationByHandle(
                self.handle(),
                FileDispositionInfo,
                (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        }
        .map_err(io::Error::other)
    }
}

pub(crate) fn file_identity(file: &File) -> io::Result<FileIdentity> {
    let mut info = FILE_ID_INFO::default();
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .map_err(io::Error::other)?;
    if info.FileId.Identifier == [0; 16] {
        return Err(io::Error::other(
            "Файловая система не сообщает идентификатор объекта",
        ));
    }
    Ok(FileIdentity {
        volume: info.VolumeSerialNumber,
        id: info.FileId.Identifier,
    })
}

fn invalid_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "Поддерживаются только абсолютные локальные пути без перенаправлений",
    )
}

pub(crate) fn checked_prefixes(path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(invalid_path());
    };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        || !matches!(parts.next(), Some(Component::RootDir))
    {
        return Err(invalid_path());
    }
    let mut current = PathBuf::from(prefix.as_os_str());
    current.push(r"\");
    let mut paths = vec![current.clone()];
    for component in parts {
        let Component::Normal(name) = component else {
            return Err(invalid_path());
        };
        let wide: Vec<_> = name.encode_wide().collect();
        if wide.iter().any(|unit| matches!(*unit, 0 | 42 | 58 | 63))
            || matches!(wide.last(), Some(32 | 46))
        {
            return Err(invalid_path());
        }
        current.push(name);
        paths.push(current.clone());
    }
    Ok(paths)
}

fn open_volume_root(path: &Path) -> io::Result<File> {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Err(invalid_path());
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        return Err(invalid_path());
    };
    let wide = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
    // DRIVE_REMOVABLE=2, DRIVE_FIXED=3, DRIVE_CDROM=5, DRIVE_RAMDISK=6.
    // Reject mapped remote/unknown drives before opening them.
    let kind = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
    if !matches!(kind, 2 | 3 | 5 | 6) {
        return Err(invalid_path());
    }
    let file = OpenOptions::new()
        .access_mode((FILE_READ_DATA | FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)?;
    let metadata = file.metadata()?;
    if is_reparse(&metadata) || !metadata.is_dir() {
        return Err(invalid_path());
    }
    Ok(file)
}

fn open_child(
    parent: &File,
    name: &std::ffi::OsStr,
    directory: bool,
    delete: bool,
    observe: bool,
) -> io::Result<File> {
    // Directory identity pins allow child entry operations but never a
    // DELETE/share-delete open on the directory itself. A regular immutable
    // file pin uses real READ_DATA and refuses both writers and renames.
    let mut access = FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    if directory {
        access |= FILE_READ_DATA | FILE_TRAVERSE;
    } else if !observe {
        access |= FILE_READ_DATA;
    }
    if delete {
        access |= DELETE;
    }
    let mut share = FILE_SHARE_READ;
    if directory || observe {
        share |= FILE_SHARE_WRITE;
    }
    if observe {
        share |= FILE_SHARE_DELETE;
    }
    open_relative(parent, name, directory, access, share, FILE_OPEN)
}

pub(crate) fn validate_child_name(name: &std::ffi::OsStr) -> io::Result<()> {
    child_name_wide(name).map(|_| ())
}

fn child_name_wide(name: &std::ffi::OsStr) -> io::Result<Vec<u16>> {
    let name: Vec<u16> = name.encode_wide().collect();
    if name.is_empty()
        || name
            .iter()
            .any(|unit| matches!(*unit, 0 | 42 | 47 | 58 | 63 | 92))
        || matches!(name.last(), Some(32 | 46))
    {
        return Err(invalid_path());
    }
    u16::try_from(name.len().saturating_mul(2)).map_err(|_| invalid_path())?;
    Ok(name)
}

fn open_relative(
    parent: &File,
    name: &std::ffi::OsStr,
    directory: bool,
    access: FILE_ACCESS_RIGHTS,
    share: FILE_SHARE_MODE,
    disposition: NTCREATEFILE_CREATE_DISPOSITION,
) -> io::Result<File> {
    let parent_metadata = parent.metadata()?;
    if is_reparse(&parent_metadata) || !parent_metadata.is_dir() {
        return Err(invalid_path());
    }
    let mut name = child_name_wide(name)?;
    let length = u16::try_from(name.len().saturating_mul(2)).map_err(|_| invalid_path())?;
    let object_name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: PWSTR(name.as_mut_ptr()),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: HANDLE(parent.as_raw_handle()),
        ObjectName: &object_name,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        ..Default::default()
    };
    let mut status_block = IO_STATUS_BLOCK::default();
    let mut handle = HANDLE::default();
    let options = FILE_OPEN_REPARSE_POINT
        | FILE_SYNCHRONOUS_IO_NONALERT
        | if directory {
            FILE_DIRECTORY_FILE
        } else {
            FILE_NON_DIRECTORY_FILE
        };
    // SAFETY: name is a single component from checked_prefixes, and the
    // directory handle, UTF-16 storage and output structures all live through
    // the synchronous native call. No path fallback is used on any error.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            FILE_ACCESS_RIGHTS(access.0),
            &attributes,
            &mut status_block,
            None,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            share,
            disposition,
            options,
            None,
            0,
        )
    };
    if status.0 < 0 {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    if handle.is_invalid() {
        return Err(invalid_path());
    }
    // SAFETY: a successful NtCreateFile transfers an owned file handle.
    let file = unsafe { File::from_raw_handle(handle.0) };
    let metadata = file.metadata()?;
    if is_reparse(&metadata)
        || metadata.is_dir() != directory
        || (!directory && !metadata.is_file())
    {
        return Err(invalid_path());
    }
    Ok(file)
}

#[cfg(test)]
pub(crate) fn delete_regular_file(path: &Path, expected: FileStamp) -> io::Result<()> {
    delete_file_scoped(path, expected, None)
}

pub(crate) fn delete_file_scoped(
    path: &Path,
    expected: FileStamp,
    scope: Option<FileIdentity>,
) -> io::Result<()> {
    let file = GuardedPath::mutate(path)?;
    if let Some(root) = scope
        && !file.within_root(root)?
    {
        return Err(io::Error::other("Корень объекта изменился после проверки"));
    }
    if file.stamp()? != expected || !file.metadata()?.is_file() {
        return Err(io::Error::other("Файл изменился после проверки"));
    }
    file.remove(false, expected.identity)
}

pub fn canonical_existing(path: &Path) -> Result<PathBuf> {
    let _guard = GuardedPath::pin(path)
        .with_context(|| format!("не удалось проверить {}", path.display()))?;
    fs::canonicalize(path).with_context(|| format!("не удалось проверить {}", path.display()))
}

pub fn canonical_destination(path: &Path) -> Result<PathBuf> {
    checked_prefixes(path)?;
    let name = path.file_name().ok_or_else(invalid_path)?;
    let parent = path.parent().ok_or_else(invalid_path)?;
    Ok(canonical_existing(parent)?.join(name))
}

pub fn is_within(path: &Path, root: &Path) -> bool {
    let path = normalize(path);
    let root = normalize(root);
    path == root || path.starts_with(&format!("{root}\\"))
}

/// Check against actual directory identities, not case-folded string prefixes.
/// The destination need not exist but its parent and all ancestors must exist.
pub fn ensure_within(path: &Path, roots: &[PathBuf]) -> Result<()> {
    let mut parent_paths = checked_prefixes(path)?;
    parent_paths.pop();
    let ancestors = parent_paths
        .iter()
        .map(|p| {
            let guard = GuardedPath::pin(p)?;
            if !guard.metadata()?.is_dir() {
                return Err(invalid_path());
            }
            guard.identity()
        })
        .collect::<io::Result<Vec<_>>>()?;
    for root in roots {
        if let Ok(guard) = GuardedPath::pin(root)
            && guard.metadata()?.is_dir()
            && ancestors.contains(&guard.identity()?)
        {
            return Ok(());
        }
    }
    bail!("Путь вне разрешённых каталогов: {}", path.display())
}

pub fn ensure_direct_child(path: &Path, roots: &[PathBuf]) -> Result<()> {
    checked_prefixes(path)?;
    let parent = GuardedPath::pin(path.parent().ok_or_else(invalid_path)?)?;
    let identity = parent.identity()?;
    if parent.metadata()?.is_dir() {
        for root in roots {
            if let Ok(guard) = GuardedPath::pin(root)
                && guard.metadata()?.is_dir()
                && guard.identity()? == identity
            {
                return Ok(());
            }
        }
    }
    bail!("Путь вне разрешённых каталогов: {}", path.display())
}

pub fn ensure_existing_within(path: &Path, roots: &[PathBuf]) -> Result<()> {
    let _guard = GuardedPath::pin(path)?;
    ensure_within(path, roots)
}

pub fn ensure_not_reparse(path: &Path) -> Result<()> {
    GuardedPath::pin(path)?;
    Ok(())
}

fn normalize(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

pub(crate) fn is_reparse(metadata: &Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn containment_is_case_insensitive() {
        assert!(is_within(
            Path::new(r"C:\Users\Test\AppData\Local\Temp\file"),
            Path::new(r"c:\users\test\appdata\local\temp")
        ));
        assert!(!is_within(
            Path::new(r"C:\Users\Test\AppData\Local\Temp2\file"),
            Path::new(r"c:\users\test\appdata\local\temp")
        ));
    }

    #[test]
    fn destination_requires_existing_parent() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("Startup");
        fs::create_dir_all(&parent).unwrap();
        let destination = canonical_destination(&parent.join("item.lnk")).unwrap();
        assert!(destination.ends_with("item.lnk"));
        assert!(canonical_destination(&dir.path().join("missing").join("item.lnk")).is_err());
    }

    #[test]
    fn direct_child_requires_known_parent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Startup");
        let nested = root.join("nested");
        fs::create_dir_all(&nested).unwrap();
        let file = root.join("item.lnk");
        fs::write(&file, b"test").unwrap();
        assert!(ensure_direct_child(&file, std::slice::from_ref(&root)).is_ok());
        assert!(ensure_direct_child(&nested.join("item.lnk"), &[root]).is_err());
    }

    #[test]
    fn parent_junction_is_never_followed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep.txt"), b"keep").unwrap();
        let link = dir.path().join("link");
        create_test_junction(&link, &target);
        assert!(GuardedPath::observe(&link.join("keep.txt")).is_err());
        assert!(GuardedPath::mutate(&link).is_err());
        assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"keep");
        fs::remove_dir(&link).unwrap();
    }

    #[test]
    fn file_replaced_after_observation_is_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        fs::write(&path, b"old").unwrap();
        let stamp = GuardedPath::observe(&path).unwrap().stamp().unwrap();
        fs::rename(&path, dir.path().join("old")).unwrap();
        fs::write(&path, b"new").unwrap();
        assert!(delete_regular_file(&path, stamp).is_err());
        assert_eq!(fs::read(path).unwrap(), b"new");
    }

    #[test]
    fn mismatched_approved_scope_refuses_the_delete() {
        let dir = tempfile::tempdir().unwrap();
        let approved = dir.path().join("approved");
        fs::create_dir(&approved).unwrap();
        let file = dir.path().join("keep.txt");
        fs::write(&file, b"keep").unwrap();
        let stamp = GuardedPath::observe(&file).unwrap().stamp().unwrap();
        let scope = GuardedPath::pin(&approved).unwrap().identity().unwrap();
        assert!(delete_file_scoped(&file, stamp, Some(scope)).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"keep");
    }

    #[test]
    fn pin_denies_writers_and_renames_until_closed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("keep.txt");
        fs::write(&file, b"keep").unwrap();
        let guard = GuardedPath::pin(&file).unwrap();
        assert!(OpenOptions::new().write(true).open(&file).is_err());
        assert!(fs::rename(&file, folder.join("other.txt")).is_err());
        assert!(fs::rename(&folder, dir.path().join("other-folder")).is_err());
        drop(guard);
        assert!(OpenOptions::new().write(true).open(&file).is_ok());
        let folder_guard = GuardedPath::pin(&folder).unwrap();
        assert!(
            folder_guard
                .pin_child(std::ffi::OsStr::new("keep.txt"))
                .is_ok()
        );
        assert!(
            folder_guard
                .pin_child(std::ffi::OsStr::new("..\\other.txt"))
                .is_err()
        );
        // Child create/rename is allowed; renaming the pinned directory itself is not.
        fs::write(folder.join("new.txt"), b"new").unwrap();
        fs::rename(folder.join("new.txt"), folder.join("renamed.txt")).unwrap();
        assert!(fs::rename(&folder, dir.path().join("other-folder")).is_err());
        drop(folder_guard);
        fs::rename(&folder, dir.path().join("other-folder")).unwrap();
        assert_eq!(
            fs::read(dir.path().join("other-folder/keep.txt")).unwrap(),
            b"keep"
        );
    }

    pub(crate) fn create_test_junction(link: &Path, target: &Path) {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(output.status.success(), "fixture junction: {:?}", output);
    }
}
