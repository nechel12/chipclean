use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use anyhow::{Context, Result, bail};
use serde_json::json;

use crate::{
    config,
    core::{
        journal::Journal,
        path_guard::{self, FileStamp, GuardedPath},
        startup, traces,
    },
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

pub fn purge() -> Result<PurgeOutcome> {
    let _lock = lock_mutations();
    let mut outcome = PurgeOutcome::default();
    // The metadata callback belongs to one root only. A missing, redirected,
    // inaccessible, or partially cleaned root must never clear its index.
    for (dir, clear_metadata) in [
        (
            config::startup_quarantine_dir(),
            startup::purge_folder_quarantine_metadata as fn() -> Result<()>,
        ),
        (
            config::traces_quarantine_dir(),
            traces::clear_quarantine_metadata as fn() -> Result<()>,
        ),
    ] {
        let result = purge_dir(&dir, clear_metadata);
        outcome.bytes = outcome.bytes.saturating_add(result.bytes);
        outcome.files = outcome.files.saturating_add(result.files);
        outcome.errors = outcome.errors.saturating_add(result.errors);
    }

    journal(json!({
        "ts": chrono::Utc::now().to_rfc3339(),
        "event": "chipclean_quarantine_purged",
        "bytes": outcome.bytes,
        "files": outcome.files,
        "errors": outcome.errors,
    }));
    Ok(outcome)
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

fn purge_dir(dir: &Path, clear_metadata: impl FnOnce() -> Result<()>) -> PurgeOutcome {
    let mut result = PurgeOutcome::default();
    let root = match GuardedPath::pin(dir) {
        Ok(root) => root,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return result,
        Err(err) => {
            tracing::warn!(%err, path=%dir.display(), "quarantine root rejected");
            result.errors += 1;
            return result;
        }
    };
    let deleted = (|| -> Result<()> {
        if !root.metadata()?.is_dir() {
            bail!("Каталог карантина не найден: {}", dir.display());
        }
        for entry in fs::read_dir(dir)? {
            let item = (|| -> Result<QuarantineStats> {
                let path = entry?.path();
                let (stamp, stats) = stats_item(&path)?;
                path_guard::delete_tree_checked(&path, Some(stamp))?;
                Ok(stats)
            })();
            match item {
                Ok(stats) => {
                    result.bytes = result.bytes.saturating_add(stats.bytes);
                    result.files = result.files.saturating_add(stats.files);
                }
                Err(err) => {
                    tracing::warn!(%err, "failed to delete quarantine item");
                    result.errors += 1;
                }
            }
        }
        if result.errors == 0 {
            if fs::read_dir(dir)?.next().transpose()?.is_some() {
                bail!("Карантин изменился во время очистки");
            }
            clear_metadata().context("не удалось очистить индекс карантина")?;
        }
        Ok(())
    })();
    if let Err(err) = deleted {
        tracing::warn!(%err, path=%dir.display(), "quarantine purge incomplete");
        result.errors += 1;
    }
    result
}

fn journal(event: serde_json::Value) {
    match Journal::open() {
        Ok(mut journal) => {
            if let Err(err) = journal.record(event) {
                tracing::warn!(%err, "failed to write quarantine journal event");
            } else {
                let _ = journal.flush();
            }
        }
        Err(err) => tracing::warn!(%err, "failed to open operations journal"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_purges_quarantine_dirs() {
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

        let outcome = purge_dir(&quarantine, || Ok(()));
        assert_eq!(outcome.errors, 0);
        assert_eq!(outcome.files, 2);
        assert_eq!(outcome.bytes, 10);
        assert!(fs::read_dir(&quarantine).unwrap().next().is_none());
    }

    #[test]
    fn redirected_or_missing_quarantine_root_preserves_metadata() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"keep").unwrap();
        let link = dir.path().join("quarantine");
        path_guard::tests::create_test_junction(&link, &outside);
        let cleared = Cell::new(false);
        let result = purge_dir(&link, || {
            cleared.set(true);
            Ok(())
        });
        assert!(result.errors > 0);
        assert!(!cleared.get());
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"keep");
        fs::remove_dir(&link).unwrap();
        let _ = purge_dir(&link, || {
            cleared.set(true);
            Ok(())
        });
        assert!(!cleared.get());
    }
}
