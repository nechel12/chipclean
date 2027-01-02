use anyhow::{Result, bail};
use std::sync::{Mutex, MutexGuard};

// A purge must not clear an index while a move or restore is updating it.
static MUTATION_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock_mutations() -> MutexGuard<'static, ()> {
    MUTATION_LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

/// A live recursive deletion is not an approved quarantine snapshot. Keep all
/// contents and indexes intact until the indexed, immutable purge plan exists.
pub fn purge() -> Result<()> {
    bail!(
        "Очистка карантина временно недоступна: требуется подтверждённый список объектов. Записи сохранены."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::path_guard::GuardedPath;
    use std::{fs, path::PathBuf};

    #[derive(Debug, Default)]
    struct QuarantineStats {
        bytes: u64,
        files: u64,
        errors: u64,
    }

    // Test-only diagnostic on explicitly provided synthetic roots. General
    // cleanup never enumerates the real disabled quarantine.
    fn stats_in(dirs: &[PathBuf]) -> QuarantineStats {
        let mut stats = QuarantineStats::default();
        fn count(guard: &GuardedPath, stats: &mut QuarantineStats, depth: usize) -> Result<()> {
            if depth > 128 {
                bail!("fixture too deep");
            }
            let metadata = guard.metadata()?;
            if metadata.is_file() {
                stats.files += 1;
                stats.bytes += metadata.len();
                return Ok(());
            }
            guard.for_each_child_name(|name| {
                let child = guard.pin_child(&name)?;
                count(&child, stats, depth + 1)?;
                Ok(true)
            })?;
            Ok(())
        }
        for dir in dirs {
            if GuardedPath::pin(dir)
                .map_err(anyhow::Error::from)
                .and_then(|guard| count(&guard, &mut stats, 0))
                .is_err()
            {
                stats.errors += 1;
            }
        }
        stats
    }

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
