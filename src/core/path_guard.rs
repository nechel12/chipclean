use std::{
    fs::{self, File, Metadata, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
};

use anyhow::{Context, Result, bail};
use windows::Win32::{
    Foundation::HANDLE,
    Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO,
        FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileBasicInfo, FileDispositionInfo, FileIdInfo,
        GetFileInformationByHandleEx, SetFileInformationByHandle,
    },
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
        let mut prefixes = checked_prefixes(path)?;
        if delete && prefixes.len() < 2 {
            return Err(invalid_path());
        }
        let leaf = prefixes.pop().ok_or_else(invalid_path)?;
        let mut parents = Vec::new();
        for parent in prefixes {
            let file = open_plain(&parent, false, false)?;
            if !file.metadata()?.is_dir() {
                return Err(invalid_path());
            }
            parents.push(file);
        }
        let file = open_plain(&leaf, delete, share_leaf)?;
        Ok(Self {
            _parents: parents,
            file,
        })
    }

    pub(crate) fn handle(&self) -> HANDLE {
        HANDLE(self.file.as_raw_handle())
    }

    pub(crate) fn metadata(&self) -> io::Result<Metadata> {
        self.file.metadata()
    }

    pub(crate) fn identity(&self) -> io::Result<FileIdentity> {
        file_identity(&self.file)
    }

    pub(crate) fn parent_in_scope(&self, root: FileIdentity, direct: bool) -> io::Result<bool> {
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

fn file_identity(file: &File) -> io::Result<FileIdentity> {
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
        if wide.iter().any(|unit| matches!(*unit, 0 | 58)) || matches!(wide.last(), Some(32 | 46)) {
            return Err(invalid_path());
        }
        current.push(name);
        paths.push(current.clone());
    }
    Ok(paths)
}

fn open_plain(path: &Path, delete: bool, share_leaf: bool) -> io::Result<File> {
    let mut access = FILE_READ_ATTRIBUTES.0;
    if delete {
        access |= DELETE.0;
    } else if !share_leaf {
        // Metadata-only access does not reliably participate in Windows share
        // access accounting. Actual READ_DATA (LIST_DIRECTORY for directories)
        // makes the no-write/no-delete share contract meaningful.
        access |= FILE_READ_DATA.0;
    }
    let mut share = FILE_SHARE_READ.0;
    if share_leaf {
        share |= FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0;
    }
    let file = OpenOptions::new()
        .access_mode(access)
        .share_mode(share)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)?;
    let metadata = file.metadata()?;
    if is_reparse(&metadata) || !(metadata.is_file() || metadata.is_dir()) {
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

fn is_reparse(metadata: &Metadata) -> bool {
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
