use std::{
    ffi::OsString,
    fs::{self, File, Metadata, OpenOptions},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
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
            FILE_CASE_SENSITIVE_INFORMATION, FILE_CREATE, FILE_DIRECTORY_FILE,
            FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF, FILE_OPEN_REPARSE_POINT,
            FILE_SYNCHRONOUS_IO_NONALERT, FileCaseSensitiveInformation,
            NTCREATEFILE_CREATE_DISPOSITION, NtCreateFile, NtQueryInformationFile,
        },
    },
    Win32::{
        Foundation::{
            ERROR_NO_MORE_FILES, HANDLE, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE,
            RtlNtStatusToDosError, STATUS_NOT_A_DIRECTORY, UNICODE_STRING,
        },
        Storage::FileSystem::{
            DELETE, FILE_ACCESS_RIGHTS, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_BASIC_INFO, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES, FILE_FULL_DIR_INFO,
            FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
            FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            FILE_STANDARD_INFO, FILE_TRAVERSE, FileBasicInfo, FileDispositionInfo,
            FileFullDirectoryInfo, FileFullDirectoryRestartInfo, FileIdInfo, FileStandardInfo,
            GetDriveTypeW, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
            GetVolumeNameForVolumeMountPointW, SYNCHRONIZE, SetFileInformationByHandle,
            VOLUME_NAME_GUID,
        },
        System::IO::IO_STATUS_BLOCK,
    },
    core::{PCWSTR, PWSTR},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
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

impl FileStamp {
    /// FILE_BASIC_INFO creation, last write and metadata change, as NT FILETIME ticks.
    pub(crate) fn basic_times(self) -> [i64; 3] {
        [self.created, self.modified, self.changed]
    }
}

/// A successful disposition call may still leave a delete-pending name or
/// an object held by a reader. Report only a confirmed old-name removal.
#[derive(Debug)]
pub(crate) enum RemovalOutcome {
    Confirmed,
    Unconfirmed(io::Error),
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
                open_leaf(&file, name, delete, share_leaf)?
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
        self.open_direct_child(name, false)
    }

    /// Take DELETE access only to a single name relative to this pinned
    /// directory. There is deliberately no absolute-path fallback.
    pub(crate) fn mutate_child(&self, name: &std::ffi::OsStr) -> io::Result<Self> {
        self.open_direct_child(name, true)
    }

    fn open_direct_child(&self, name: &std::ffi::OsStr, delete: bool) -> io::Result<Self> {
        self.validate_chain()?;
        // open_relative validates the raw UTF-16 component, not a normalized Path.
        let child = open_leaf(&self.file, name, delete, false)?;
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

    /// Open the journal relative to its actual directory, for append/rotation.
    /// No other writer or renamer is admitted while this handle is owned.
    pub(crate) fn open_journal_child(
        &self,
        name: &std::ffi::OsStr,
        create_only: bool,
    ) -> io::Result<File> {
        self.validate_chain()?;
        let file = open_relative(
            &self.file,
            name,
            false,
            FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE | SYNCHRONIZE,
            FILE_SHARE_READ,
            if create_only {
                FILE_CREATE
            } else {
                FILE_OPEN_IF
            },
        )?;
        require_single_link_file(&file)?;
        Ok(file)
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

    /// Enumerate exactly this held directory file object, never a pathname
    /// that might be reprobed through a new reparse point. Returning false
    /// from the visitor stops enumeration. The callback must not re-enumerate
    /// this same file object concurrently (its search cursor is shared).
    pub(crate) fn for_each_child_name(
        &self,
        mut visit: impl FnMut(OsString) -> Result<bool>,
    ) -> Result<bool> {
        if !self.metadata()?.is_dir() {
            return Err(invalid_path().into());
        }
        const BUFFER_BYTES: usize = 64 * 1024;
        let mut buffer = vec![0u64; BUFFER_BYTES / std::mem::size_of::<u64>()];
        let mut class = FileFullDirectoryRestartInfo;
        loop {
            self.validate_chain()?;
            buffer.fill(0);
            // SAFETY: the aligned writable buffer holds BUFFER_BYTES bytes,
            // the directory handle is alive, and the query is synchronous.
            let result = unsafe {
                GetFileInformationByHandleEx(
                    self.handle(),
                    class,
                    buffer.as_mut_ptr().cast(),
                    BUFFER_BYTES as u32,
                )
            };
            match result {
                Ok(()) => {}
                Err(err) if err.code() == ERROR_NO_MORE_FILES.to_hresult() => return Ok(true),
                Err(err) => return Err(io::Error::other(err).into()),
            }
            class = FileFullDirectoryInfo;
            // SAFETY: the integer storage is fully initialized, aligned, and
            // remains alive for the borrowed byte view below.
            let bytes =
                unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), BUFFER_BYTES) };
            if !decode_directory_batch(bytes, &mut visit)? {
                return Ok(false);
            }
        }
    }

    fn validate_chain(&self) -> io::Result<()> {
        for parent in &self._parents {
            let metadata = parent.metadata()?;
            if is_reparse(&metadata) || !metadata.is_dir() {
                return Err(invalid_path());
            }
            require_case_insensitive_directory(parent)?;
        }
        let metadata = self.file.metadata()?;
        if is_reparse(&metadata) || !(metadata.is_file() || metadata.is_dir()) {
            return Err(invalid_path());
        }
        if metadata.is_dir() {
            require_case_insensitive_directory(&self.file)?;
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

    fn parent_guard(&self) -> io::Result<Self> {
        self.validate_chain()?;
        let (parent, ancestors) = self._parents.split_last().ok_or_else(invalid_path)?;
        let guard = Self {
            _parents: ancestors
                .iter()
                .map(File::try_clone)
                .collect::<io::Result<Vec<_>>>()?,
            file: parent.try_clone()?,
        };
        guard.validate_chain()?;
        Ok(guard)
    }

    /// Issue disposition on the exact selected handle, close it, then check
    /// the old name relative to its original held parent. Err means no
    /// successful disposition; Unconfirmed means it was issued but absence
    /// cannot yet be established. A replacement object is never removed.
    pub(crate) fn remove_and_confirm_absence(
        self,
        directory: bool,
        expected: FileIdentity,
        leaf_name: &std::ffi::OsStr,
    ) -> io::Result<RemovalOutcome> {
        self.remove_and_confirm_absence_checked(directory, expected, leaf_name, |_| Ok(()))
    }

    fn remove_and_confirm_absence_checked(
        self,
        directory: bool,
        expected: FileIdentity,
        leaf_name: &std::ffi::OsStr,
        validate: impl FnOnce(&Self) -> io::Result<()>,
    ) -> io::Result<RemovalOutcome> {
        let parent = self.parent_guard()?;
        self.remove_checked(directory, expected, validate)?;
        drop(self);
        Ok(confirm_old_name_absence(&parent, leaf_name, expected))
    }

    pub(crate) fn remove(&self, directory: bool, expected: FileIdentity) -> io::Result<()> {
        self.remove_checked(directory, expected, |_| Ok(()))
    }

    fn remove_checked(
        &self,
        directory: bool,
        expected: FileIdentity,
        validate: impl FnOnce(&Self) -> io::Result<()>,
    ) -> io::Result<()> {
        let metadata = self.metadata()?;
        if self.identity()? != expected
            || is_reparse(&metadata)
            || (metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY.0 != 0) != directory
        {
            return Err(io::Error::other("Объект изменился после проверки"));
        }
        // The extra predicate sees the actual held DELETE object. No further
        // path or object queries are needed before issuing disposition.
        validate(self)?;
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

fn confirm_old_name_absence(
    parent: &GuardedPath,
    name: &std::ffi::OsStr,
    expected: FileIdentity,
) -> RemovalOutcome {
    match parent.pin_child(name) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => RemovalOutcome::Confirmed,
        Err(err) => RemovalOutcome::Unconfirmed(err),
        Ok(current) => match current.identity() {
            Ok(actual) if actual != expected => RemovalOutcome::Confirmed,
            Ok(_) => {
                RemovalOutcome::Unconfirmed(io::Error::other("Исходный объект ещё существует"))
            }
            Err(err) => RemovalOutcome::Unconfirmed(err),
        },
    }
}

fn decode_directory_batch(
    bytes: &[u8],
    visit: &mut impl FnMut(OsString) -> Result<bool>,
) -> Result<bool> {
    const NAME_LENGTH: usize = std::mem::offset_of!(FILE_FULL_DIR_INFO, FileNameLength);
    const NAME: usize = std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName);
    let mut entry = bytes;
    loop {
        let next = entry
            .get(..4)
            .and_then(|value| value.try_into().ok())
            .map(u32::from_le_bytes)
            .ok_or_else(invalid_path)? as usize;
        let length = entry
            .get(NAME_LENGTH..NAME_LENGTH + 4)
            .and_then(|value| value.try_into().ok())
            .map(u32::from_le_bytes)
            .ok_or_else(invalid_path)? as usize;
        let end = NAME.checked_add(length).ok_or_else(invalid_path)?;
        if length == 0
            || !length.is_multiple_of(2)
            || end > entry.len()
            || (next != 0 && (next < end || next > entry.len() || !next.is_multiple_of(8)))
        {
            return Err(invalid_path().into());
        }
        let wide: Vec<_> = entry[NAME..end]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        let name = OsString::from_wide(&wide);
        if name != "." && name != ".." && !visit(name)? {
            return Ok(false);
        }
        if next == 0 {
            return Ok(true);
        }
        entry = &entry[next..];
    }
}

/// Refuse app-owned append targets which are alternate names for other
/// files. Opening a hard link with write access is not permission to append.
pub(crate) fn require_single_link_file(file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || is_reparse(&metadata) {
        return Err(invalid_path());
    }
    let mut info = FILE_STANDARD_INFO::default();
    // SAFETY: the live file handle and exact writable information structure
    // are valid for the duration of this synchronous metadata query.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileStandardInfo,
            (&mut info as *mut FILE_STANDARD_INFO).cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    }
    .map_err(io::Error::other)?;
    if info.NumberOfLinks != 1 {
        return Err(io::Error::other(
            "Journal must be a regular file with one link",
        ));
    }
    Ok(())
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
    let expected = mount_volume_guid(&wide)?;
    let file = OpenOptions::new()
        .access_mode((FILE_READ_DATA | FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)?;
    let metadata = file.metadata()?;
    if is_reparse(&metadata) || !metadata.is_dir() {
        return Err(invalid_path());
    }
    verify_held_volume_root(&file, &expected)?;
    Ok(file)
}

// A volume GUID alone (with optional single trailing separator) designates
// the root. A directory on the same volume must never pass this comparison.
fn guid_of_root(path: &[u16]) -> io::Result<[u8; 36]> {
    const PREFIX: &[u8] = br"\\?\Volume{";
    let name = String::from_utf16(path).map_err(|_| invalid_path())?;
    let bytes = name.as_bytes();
    let bytes = bytes.strip_suffix(b"\\").unwrap_or(bytes);
    let (prefix, rest) = bytes
        .split_at_checked(PREFIX.len())
        .ok_or_else(invalid_path)?;
    if !prefix.eq_ignore_ascii_case(PREFIX) {
        return Err(invalid_path());
    }
    let mut guid: [u8; 36] = rest
        .strip_suffix(b"}")
        .and_then(|body| body.try_into().ok())
        .ok_or_else(invalid_path)?;
    for (i, ch) in guid.iter_mut().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if *ch != b'-' {
                return Err(invalid_path());
            }
        } else if ch.is_ascii_hexdigit() {
            ch.make_ascii_lowercase();
        } else {
            return Err(invalid_path());
        }
    }
    Ok(guid)
}

fn mount_volume_guid(dos_root: &[u16; 4]) -> io::Result<[u8; 36]> {
    // MAX volume GUID root is 49 characters plus the NUL. No path
    // retrieval or reparsing is attempted for a non-root/surrogate target.
    let mut mount = [0u16; 64];
    // SAFETY: the caller passes [letter, ':', '\\', 0]; output is writable.
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(dos_root.as_ptr()), &mut mount) }
        .map_err(io::Error::other)?;
    let end = mount
        .iter()
        .position(|&c| c == 0)
        .ok_or_else(invalid_path)?;
    guid_of_root(&mount[..end])
}

fn verify_held_volume_root(file: &File, expected: &[u8; 36]) -> io::Result<()> {
    let mut normalized = [0u16; 64];
    // SAFETY: only read this open file's normalized volume path. A name
    // longer than this bounded buffer cannot possibly be a volume root.
    let count = unsafe {
        GetFinalPathNameByHandleW(
            HANDLE(file.as_raw_handle()),
            &mut normalized,
            VOLUME_NAME_GUID, // FILE_NAME_NORMALIZED is the zero/default naming mode.
        )
    } as usize;
    if count == 0 {
        return Err(io::Error::last_os_error());
    }
    if count >= normalized.len() || &guid_of_root(&normalized[..count])? != expected {
        return Err(invalid_path());
    }
    Ok(())
}

fn require_case_insensitive_directory(file: &File) -> io::Result<()> {
    let mut iosb = IO_STATUS_BLOCK::default();
    let mut mode = FILE_CASE_SENSITIVE_INFORMATION { Flags: u32::MAX };
    let size = std::mem::size_of_val(&mode);
    // SAFETY: all directory handles are opened synchronously. Inspect the
    // held directory itself, never a pathname resolved up front.
    let status = unsafe {
        NtQueryInformationFile(
            HANDLE(file.as_raw_handle()),
            &mut iosb,
            (&mut mode as *mut FILE_CASE_SENSITIVE_INFORMATION).cast(),
            size as u32,
            FileCaseSensitiveInformation,
        )
    };
    if status.0 != 0 {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    check_case_report(mode.Flags, iosb.Information)
}

fn check_case_report(flags: u32, length: usize) -> io::Result<()> {
    // Unknown flags and a truncated/unsupported response do not authorize
    // a case-insensitive child lookup, even if an apparent flag value is 0.
    if flags != 0 || length != std::mem::size_of::<FILE_CASE_SENSITIVE_INFORMATION>() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(())
}

fn open_leaf(
    parent: &File,
    name: &std::ffi::OsStr,
    delete: bool,
    observe: bool,
) -> io::Result<File> {
    open_child(parent, name, true, delete, observe).or_else(|err| {
        if err.raw_os_error()
            == Some(unsafe { RtlNtStatusToDosError(STATUS_NOT_A_DIRECTORY) } as i32)
        {
            open_child(parent, name, false, delete, observe)
        } else {
            Err(err)
        }
    })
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
    require_case_insensitive_directory(parent)?;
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
    delete_file_scoped_with(path, expected, scope, None)
}

/// The supplied predicate runs on a freshly verified held stamp immediately
/// before disposition. It may veto the removal, e.g. if wall time rolled back.
pub(crate) fn delete_file_scoped_checked(
    path: &Path,
    expected: FileStamp,
    scope: Option<FileIdentity>,
    validate: impl Fn(FileStamp) -> io::Result<()>,
) -> io::Result<()> {
    delete_file_scoped_with(path, expected, scope, Some(&validate))
}

fn delete_file_scoped_with(
    path: &Path,
    expected: FileStamp,
    scope: Option<FileIdentity>,
    validate: Option<&dyn Fn(FileStamp) -> io::Result<()>>,
) -> io::Result<()> {
    let name = path.file_name().ok_or_else(invalid_path)?;
    let parent = GuardedPath::pin(path.parent().ok_or_else(invalid_path)?)?;
    // A catalog entry can designate either a directory tree or one file.
    // In the latter case the file's held stamp must still match in full;
    // its parent and siblings are not promoted to approved targets.
    if let Some(root) = scope
        && root != expected.identity
        && !parent.within_root(root)?
    {
        return Err(io::Error::other("Корень объекта изменился после проверки"));
    }
    let file = parent.mutate_child(name)?;
    if file.stamp()? != expected || !file.metadata()?.is_file() {
        return Err(io::Error::other("Файл изменился после проверки"));
    }
    if scope == Some(expected.identity) {
        // A single-file root identifies an object, not which of its hard-link
        // names was approved. Do not select any name of a multiply linked
        // object. Query the actual held DELETE handle; uncertainty is a veto.
        use windows::Win32::Storage::FileSystem::{FILE_STANDARD_INFO, FileStandardInfo};
        let mut info = FILE_STANDARD_INFO::default();
        // SAFETY: this live handle is the exact file whose stamp was checked.
        unsafe {
            GetFileInformationByHandleEx(
                file.handle(),
                FileStandardInfo,
                (&mut info as *mut FILE_STANDARD_INFO).cast(),
                std::mem::size_of_val(&info) as u32,
            )
        }
        .map_err(io::Error::other)?;
        if info.NumberOfLinks != 1 || info.DeletePending || info.Directory {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                crate::i18n::tr(
                    "У файла нет подтверждённого единственного имени. Файл пропущен.",
                    "Could not confirm a single name for this file. It was skipped.",
                ),
            ));
        }
    }
    let removal = match validate {
        Some(check) => {
            file.remove_and_confirm_absence_checked(false, expected.identity, name, |held| {
                let actual = held.stamp()?;
                if actual != expected {
                    return Err(io::Error::other("Файл изменился после проверки"));
                }
                check(actual)
            })
        }
        None => file.remove_and_confirm_absence(false, expected.identity, name),
    }?;
    match removal {
        RemovalOutcome::Confirmed => Ok(()),
        RemovalOutcome::Unconfirmed(err) => Err(io::Error::other(format!(
            "Удаление запрошено, но отсутствие файла не подтверждено: {err}"
        ))),
    }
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
    fn lexical_prefixes_require_a_local_root_and_unambiguous_names() {
        let prefixes = checked_prefixes(Path::new(r"C:\Etudes\Данные\result.tmp")).unwrap();
        assert_eq!(
            prefixes,
            [
                r"C:\",
                r"C:\Etudes",
                r"C:\Etudes\Данные",
                r"C:\Etudes\Данные\result.tmp"
            ]
            .map(PathBuf::from)
        );
        // Pure path decomposition: no drive, network endpoint, or file is opened.
        for value in [
            r"relative\file",
            r"C:relative",
            r"\rooted",
            r"\\server\share\file",
            r"\\?\UNC\server\share\file",
            r"\\.\pipe\fixture",
            r"C:\Etudes\..\other",
            r"C:\Etudes\name:stream",
            r"C:\Etudes\one?.tmp",
            r"C:\Etudes\*.tmp",
            r"C:\trailing.\child",
            r"C:\trailing \child",
            "C:\\nul\0unit",
        ] {
            let result = checked_prefixes(Path::new(value));
            assert_eq!(
                result.as_ref().err().map(io::Error::kind),
                Some(io::ErrorKind::InvalidInput),
                "{value:?}: {result:?}"
            );
        }
    }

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
    fn exact_single_file_scope_does_not_authorize_its_sibling() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("approved.log");
        let sibling = temp.path().join("other.log");
        fs::write(&file, b"old").unwrap();
        fs::write(&sibling, b"other").unwrap();
        let stamp = GuardedPath::observe(&file).unwrap().stamp().unwrap();
        let other = GuardedPath::observe(&sibling).unwrap().stamp().unwrap();
        assert!(delete_file_scoped(&sibling, other, Some(stamp.identity)).is_err());
        assert!(delete_file_scoped(&sibling, stamp, Some(stamp.identity)).is_err());
        delete_file_scoped(&file, stamp, Some(stamp.identity)).unwrap();
        assert_eq!(fs::read(&sibling).unwrap(), b"other");
        assert!(!file.exists());
    }

    #[test]
    fn exact_single_file_scope_refuses_both_names_of_one_hard_linked_file() {
        let temp = tempfile::tempdir().unwrap();
        let other_dir = temp.path().join("other");
        fs::create_dir(&other_dir).unwrap();
        let approved = temp.path().join("approved.txt");
        let alias = other_dir.join("alias.txt");
        fs::write(&approved, b"preserve").unwrap();
        fs::hard_link(&approved, &alias).unwrap();
        // Observe after link creation so a stamp difference cannot do the refusing.
        let stamp = GuardedPath::observe(&approved).unwrap().stamp().unwrap();
        assert_eq!(
            stamp,
            GuardedPath::observe(&alias).unwrap().stamp().unwrap()
        );
        for path in [&alias, &approved] {
            let err = delete_file_scoped(path, stamp, Some(stamp.identity)).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        }
        assert_eq!(fs::read(&approved).unwrap(), b"preserve");
        assert_eq!(fs::read(&alias).unwrap(), b"preserve");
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

    #[test]
    fn volume_root_parser_accepts_only_an_exact_guid_root() {
        let guid = "9F7D6E91-6A8C-4DEA-8B1A-00761E287B93";
        let root = format!(r"\\?\Volume{{{guid}}}");
        let parse = |name: &str| guid_of_root(&name.encode_utf16().collect::<Vec<_>>());
        let expected = *b"9f7d6e91-6a8c-4dea-8b1a-00761e287b93";
        assert_eq!(parse(&root).unwrap(), expected);
        assert_eq!(
            parse(&format!("{}\\", root.to_ascii_lowercase())).unwrap(),
            expected
        );
        for bad in [
            format!(r"{root}\folder"),
            format!(r"{root}\\"),
            format!(r"{root}\."),
            format!(r"{root}\.."),
            format!("{root}\0"),
            root.replace("-", ""),
            root.replacen('-', "a", 1),
            root.replacen('9', "Ж", 1),
            root.replace("Volume", "GLOBALROOT"),
            format!(r"\\server\Volume{{{guid}}}\"),
            r"C:\".into(),
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
        assert!(guid_of_root(&[0xdc00]).is_err());
    }

    #[test]
    fn actual_volume_handle_must_be_the_root_of_the_expected_volume() {
        let temp = tempfile::tempdir().unwrap();
        let root = checked_prefixes(temp.path()).unwrap().remove(0);
        let Some(Component::Prefix(prefix)) = root.components().next() else {
            panic!("local temp volume expected")
        };
        let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
            panic!("drive-letter temp volume expected")
        };
        let wide = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
        let expected = mount_volume_guid(&wide).unwrap();
        let root_file = open_volume_root(&root).unwrap();
        verify_held_volume_root(&root_file, &expected).unwrap();
        let mut other_volume = expected;
        other_volume[0] = if expected[0] == b'a' { b'b' } else { b'a' };
        assert!(verify_held_volume_root(&root_file, &other_volume).is_err());
        let child = GuardedPath::pin(temp.path()).unwrap();
        assert!(verify_held_volume_root(child.file(), &expected).is_err());
    }

    #[test]
    fn directory_flags_must_be_complete_and_explicitly_case_insensitive() {
        let len = std::mem::size_of::<FILE_CASE_SENSITIVE_INFORMATION>();
        assert!(check_case_report(0, len).is_ok());
        for flags in [1, 2, 0x80000000, u32::MAX] {
            assert!(check_case_report(flags, len).is_err(), "{flags}");
        }
        for reported in [0, len - 1, len + 1] {
            assert!(check_case_report(0, reported).is_err(), "{reported}");
        }
    }

    #[test]
    #[ignore = "requires permission to enable NTFS per-directory case sensitivity on a fresh temporary directory"]
    fn case_sensitive_directory_is_refused_even_as_a_leaf() {
        use windows::Wdk::Storage::FileSystem::NtSetInformationFile;
        use windows::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES;
        let temp = tempfile::tempdir().unwrap();
        let test_dir = temp.path().join("case-sensitive");
        fs::create_dir(&test_dir).unwrap();
        let file = OpenOptions::new()
            .access_mode((FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE).0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
            .open(&test_dir)
            .unwrap();
        let mut iosb = IO_STATUS_BLOCK::default();
        let mode = FILE_CASE_SENSITIVE_INFORMATION { Flags: 1 };
        // SAFETY: this is a fresh empty fixture, not an existing user directory.
        let status = unsafe {
            NtSetInformationFile(
                HANDLE(file.as_raw_handle()),
                &mut iosb,
                (&mode as *const FILE_CASE_SENSITIVE_INFORMATION).cast(),
                std::mem::size_of_val(&mode) as u32,
                FileCaseSensitiveInformation,
            )
        };
        assert_eq!(
            status.0, 0,
            "runner could not enable the temporary case-sensitive fixture: NTSTATUS {status:?}"
        );
        assert_eq!(
            require_case_insensitive_directory(&file)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
        drop(file);
        assert!(GuardedPath::pin(&test_dir).is_err());
        let parent = GuardedPath::pin(temp.path()).unwrap();
        assert!(
            parent
                .pin_child(std::ffi::OsStr::new("case-sensitive"))
                .is_err()
        );
        assert!(
            parent
                .mutate_child(std::ffi::OsStr::new("case-sensitive"))
                .is_err()
        );
    }

    #[test]
    fn child_mutation_is_relative_to_the_held_parent_and_cannot_reach_a_sibling() {
        use std::ffi::OsStr;
        let temp = tempfile::tempdir().unwrap();
        let selected = temp.path().join("selected");
        let outside = temp.path().join("outside");
        fs::create_dir(&selected).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(selected.join("same.txt"), b"remove").unwrap();
        fs::write(outside.join("same.txt"), b"keep").unwrap();
        let parent = GuardedPath::pin(&selected).unwrap();
        let selected_id = parent.identity().unwrap();
        let outside_id = GuardedPath::pin(&outside).unwrap().identity().unwrap();
        let name = OsStr::new("same.txt");
        let stamp = parent.pin_child(name).unwrap().stamp().unwrap();
        for invalid in [
            r"..\outside\same.txt",
            "same.txt:stream",
            "same.txt.",
            "same.txt\\",
        ] {
            assert!(
                parent.mutate_child(OsStr::new(invalid)).is_err(),
                "{invalid:?}"
            );
        }
        let target = parent.mutate_child(name).unwrap();
        assert!(target.parent_in_scope(selected_id, true).unwrap());
        assert!(!target.parent_in_scope(outside_id, false).unwrap());
        assert_eq!(target.stamp().unwrap(), stamp);
        assert!(matches!(
            target
                .remove_and_confirm_absence(false, stamp.identity, name)
                .unwrap(),
            RemovalOutcome::Confirmed
        ));
        assert_eq!(fs::read(outside.join("same.txt")).unwrap(), b"keep");
        assert!(!selected.join("same.txt").exists());
    }

    #[test]
    fn postcondition_accepts_removed_old_name_without_touching_a_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        fs::write(&path, b"old").unwrap();
        let old = GuardedPath::pin(&path).unwrap().identity().unwrap();
        let parent = GuardedPath::pin(dir.path()).unwrap();
        assert!(matches!(
            confirm_old_name_absence(&parent, std::ffi::OsStr::new("file"), old),
            RemovalOutcome::Unconfirmed(_)
        ));
        // Keep the original in a different name so its ID cannot be reused.
        fs::rename(&path, dir.path().join("saved")).unwrap();
        fs::write(&path, b"new").unwrap();
        assert!(matches!(
            confirm_old_name_absence(&parent, std::ffi::OsStr::new("file"), old),
            RemovalOutcome::Confirmed
        ));
        assert_eq!(fs::read(path).unwrap(), b"new");
    }

    #[test]
    fn handle_directory_enumeration_is_complete_and_restartable() {
        let dir = tempfile::tempdir().unwrap();
        let mut expected = std::collections::BTreeSet::new();
        let guard = GuardedPath::pin(dir.path()).unwrap();
        let mut empty = 0;
        assert!(
            guard
                .for_each_child_name(|_| {
                    empty += 1;
                    Ok(true)
                })
                .unwrap()
        );
        assert_eq!(empty, 0);
        for i in 0..600 {
            let name = format!("entry-{i:04}-{}-[я].bin", "x".repeat(80));
            fs::write(dir.path().join(&name), b"x").unwrap();
            expected.insert(OsString::from(name));
        }
        let mut one = 0;
        assert!(
            !guard
                .for_each_child_name(|_| {
                    one += 1;
                    Ok(false)
                })
                .unwrap()
        );
        assert_eq!(one, 1);
        let mut seen = std::collections::BTreeSet::new();
        assert!(
            guard
                .for_each_child_name(|name| {
                    assert!(seen.insert(name));
                    Ok(true)
                })
                .unwrap()
        );
        assert_eq!(seen, expected);
    }

    #[test]
    fn directory_batch_rejects_truncation_and_invalid_offsets() {
        const NAME: usize = std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName);
        const LEN: usize = std::mem::offset_of!(FILE_FULL_DIR_INFO, FileNameLength);
        let mut buffer = vec![0u8; NAME + 8];
        buffer[LEN..LEN + 4].copy_from_slice(&2u32.to_le_bytes());
        buffer[NAME..NAME + 2].copy_from_slice(&u16::from(b'x').to_le_bytes());
        let mut seen = Vec::new();
        assert!(
            decode_directory_batch(&buffer, &mut |name| {
                seen.push(name);
                Ok(true)
            })
            .unwrap()
        );
        assert_eq!(seen, [OsString::from("x")]);
        assert!(decode_directory_batch(&buffer[..NAME], &mut |_| Ok(true)).is_err());
        buffer[..4].copy_from_slice(&8u32.to_le_bytes());
        assert!(decode_directory_batch(&buffer, &mut |_| Ok(true)).is_err());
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
