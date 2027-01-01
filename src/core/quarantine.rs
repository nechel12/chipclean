use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use anyhow::{Result, bail};

use crate::{
    config,
    core::path_guard::{FileStamp, GuardedPath},
};

#[derive(Debug, Clone, Copy, Default)]
pub struct QuarantineStats {
    pub bytes: u64,
    pub files: u64,
    pub errors: u64,
}

#[derive(Debug, Default)]
pub struct PurgeOutcome {
    pub bytes: u64,
    pub files: u64,
    pub errors: u64,
}

// A purge must not clear an index while a move or restore is updating it.
static MUTATION_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock_mutations() -> MutexGuard<'static, ()> {
    MUTATION_LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

pub fn stats() -> QuarantineStats {
    stats_in(&[
        config::startup_quarantine_dir(),
        config::traces_quarantine_dir(),
    ])
}

/// A live recursive deletion is not an approved quarantine snapshot. Keep all
/// contents and indexes intact until the indexed, immutable purge plan exists.
pub fn purge() -> Result<PurgeOutcome> {
    bail!(
        "Очистка карантина временно недоступна: требуется подтверждённый список объектов. Записи сохранены."
    )
}

fn stats_in(dirs: &[PathBuf]) -> QuarantineStats {
    let mut stats = QuarantineStats::default();
    for dir in dirs {
        // A missing root is normal before the first quarantine operation.
        // Missing children during a scan are failures, not missing roots.
        let root = match GuardedPath::pin(dir) {
            Ok(root) => root,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                tracing::warn!(%err, path=%dir.display(), "quarantine scan failed");
                stats.errors += 1;
                continue;
            }
        };
        if !root.metadata().is_ok_and(|metadata| metadata.is_dir()) {
            stats.errors += 1;
            continue;
        }
        match stats_item(dir) {
            Ok((_, entry_stats)) => {
                stats.bytes = stats.bytes.saturating_add(entry_stats.bytes);
                stats.files = stats.files.saturating_add(entry_stats.files);
            }
            Err(err) => {
                tracing::warn!(%err, path=%dir.display(), "quarantine scan failed");
                stats.errors += 1;
            }
        }
    }
    stats
}

fn stats_item(path: &Path) -> io::Result<(FileStamp, QuarantineStats)> {
    let guard = GuardedPath::pin(path)?;
    let stamp = guard.stamp()?;
    if !guard.metadata()?.is_dir() {
        return Ok((
            stamp,
            QuarantineStats {
                bytes: stamp.size,
                files: 1,
                errors: 0,
            },
        ));
    }
    let mut stats = QuarantineStats::default();
    for item in fs::read_dir(path)? {
        let (_, child) = stats_item(&item?.path())?;
        stats.bytes = stats.bytes.saturating_add(child.bytes);
        stats.files = stats.files.saturating_add(child.files);
    }
    Ok((stamp, stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_quarantine_without_deleting_it() {
        let dir = tempfile::tempdir().unwrap();
        let quarantine = dir.path().join("quarantine");
        fs::create_dir_all(&quarantine).unwrap();
        fs::write(quarantine.join("a.tmp"), b"1234").unwrap();
        let nested = quarantine.join("folder");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("b.tmp"), b"123456").unwrap();

        let stats = stats_in(std::slice::from_ref(&quarantine));
        assert_eq!(stats.files, 2);
        assert_eq!(stats.bytes, 10);

        assert!(purge().is_err());
        assert_eq!(fs::read(quarantine.join("a.tmp")).unwrap(), b"1234");
        assert_eq!(fs::read(nested.join("b.tmp")).unwrap(), b"123456");
    }

    #[test]
    fn redirected_quarantine_root_is_not_counted() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"keep").unwrap();
        let link = dir.path().join("quarantine");
        crate::core::path_guard::tests::create_test_junction(&link, &outside);
        let result = stats_in(std::slice::from_ref(&link));
        assert!(result.errors > 0);
        assert_eq!(result.files, 0);
        assert!(purge().is_err());
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"keep");
        fs::remove_dir(&link).unwrap();
    }
}
