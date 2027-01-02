use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs::File,
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::{SecondsFormat, Utc};
use serde_json::json;

use super::{
    cleaner::CleanOutcome,
    fs_atomic, fs_move,
    model::{CategoryId, CleanupCategory},
    path_guard::{self, FileIdentity, GuardedPath},
};

const MAX_JOURNAL_BYTES: u64 = 10 * 1024 * 1024;

// Key writers by actual parent identity, not a path label. Multiple users
// of one held journal serialize complete JSONL records without re-opening it.
type SharedWriter = Arc<Mutex<Writer>>;
type JournalKey = (FileIdentity, OsString);
struct OpenEntry {
    writer: Weak<Mutex<Writer>>,
    failed: Arc<AtomicBool>,
}

static OPEN_JOURNALS: LazyLock<Mutex<HashMap<JournalKey, OpenEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct Writer {
    // Preserve the actual ancestor chain for the whole writer generation.
    _parent: GuardedPath,
    file: File,
    failed: Arc<AtomicBool>,
}

impl Writer {
    fn perform(&mut self, operation: impl FnOnce(&mut File) -> std::io::Result<()>) -> Result<()> {
        if self.failed.load(Ordering::Acquire) {
            bail!("The journal previously failed; restart after resolving the storage problem");
        }
        let result = path_guard::require_single_link_file(&self.file)
            .and_then(|()| operation(&mut self.file));
        if let Err(err) = result {
            // A partial or unsuccessfully flushed record must never look like
            // an available journal for the next mutation in this process.
            self.failed.store(true, Ordering::Release);
            return Err(err.into());
        }
        Ok(())
    }
}

pub struct Journal {
    writer: SharedWriter,
    path: PathBuf,
}

impl Journal {
    pub fn open() -> Result<Self> {
        Self::open_at(crate::config::journal_path())
    }

    pub(crate) fn open_at(path: PathBuf) -> Result<Self> {
        Self::open_at_with_limit(path, MAX_JOURNAL_BYTES)
    }

    fn open_at_with_limit(path: PathBuf, max_bytes: u64) -> Result<Self> {
        Self::open_at_with_operations(path, max_bytes, File::sync_all, |parent, name| {
            parent.open_journal_child(name, true)
        })
    }

    fn open_at_with_operations(
        path: PathBuf,
        max_bytes: u64,
        sync_before_rotation: impl FnOnce(&File) -> std::io::Result<()>,
        create_after_rotation: impl FnOnce(&GuardedPath, &OsStr) -> std::io::Result<File>,
    ) -> Result<Self> {
        let directory = path.parent().context("journal parent missing")?;
        let name = path.file_name().context("journal file name missing")?;
        path_guard::validate_child_name(name)?;
        let parent =
            fs_atomic::pin_directory(directory, true)?.context("journal parent unavailable")?;
        let key = (parent.identity()?, name.to_os_string());
        let mut open = OPEN_JOURNALS
            .lock()
            .map_err(|_| anyhow::anyhow!("journal map poisoned"))?;
        open.retain(|_, entry| {
            entry.writer.strong_count() > 0 || entry.failed.load(Ordering::Acquire)
        });
        if let Some(entry) = open.get(&key) {
            if entry.failed.load(Ordering::Acquire) {
                bail!("The journal previously failed; restart after resolving the storage problem");
            }
            if let Some(writer) = entry.writer.upgrade() {
                return Ok(Self { writer, path });
            }
        }

        // Retain a failure flag even if opening a new generation does not
        // produce a Writer. The map lock excludes another opener during the
        // rotation, including the interval after the original name is gone.
        let entry = open.entry(key).or_insert_with(|| OpenEntry {
            writer: Weak::new(),
            failed: Arc::new(AtomicBool::new(false)),
        });
        let failed = Arc::clone(&entry.failed);
        let mut file = parent
            .open_journal_child(name, false)
            .with_context(|| format!("не удалось открыть {}", path.display()))?;
        seek_complete_tail(&mut file)?;
        if file.metadata()?.len() >= max_bytes {
            let backup = rotated_name(name);
            let expected_archive = archive_stamp(&parent, &backup)?;
            // From the first sync through publication of the fresh handle,
            // any failure is significant. Do not retry on a new path occupant
            // in this process after an unsuccessful or indeterminate rotation.
            failed.store(true, Ordering::Release);
            sync_before_rotation(&file)?;
            if archive_stamp(&parent, &backup)? != expected_archive {
                bail!("Journal archive changed while preparing rotation");
            }
            // Never reopen the source by name or remove the previous archive.
            // If native rename reports failure, preserve both possible names
            // and stop, since the rename's final state may be indeterminate.
            fs_move::rename_handle_in_directory(
                &file,
                &parent,
                &backup,
                expected_archive.is_some(),
            )
            .context("could not rotate the held journal")?;
            drop(file);
            // If another process installed a new journal meanwhile, leave it
            // untouched. Do not silently append to that replacement.
            file = create_after_rotation(&parent, name)?;
        }
        let writer = Arc::new(Mutex::new(Writer {
            _parent: parent,
            file,
            failed: Arc::clone(&failed),
        }));
        entry.writer = Arc::downgrade(&writer);
        // Only a fully constructed, published generation clears the latch.
        failed.store(false, Ordering::Release);
        Ok(Self { writer, path })
    }

    pub fn started(&mut self, categories: &[CleanupCategory], downloads_days: u32) -> Result<()> {
        let categories: Vec<_> = categories
            .iter()
            .map(|category| category.id.key())
            .collect();
        self.write(json!({
            "ts": timestamp(),
            "event": "cleanup_started",
            "categories": categories,
            "downloads_older_than_days": downloads_days,
        }))
    }

    pub fn delete(&mut self, category: CategoryId, path: &Path, bytes: u64) -> Result<()> {
        self.write(json!({
            "ts": timestamp(),
            "event": "delete",
            "category": category.key(),
            "path": path.to_string_lossy(),
            "bytes": bytes,
            "result": "ok",
        }))
    }

    pub fn failure(&mut self, category: CategoryId, path: &Path, error: &str) -> Result<()> {
        self.write(json!({
            "ts": timestamp(),
            "event": "delete",
            "category": category.key(),
            "path": path.to_string_lossy(),
            "bytes": 0,
            "result": "error",
            "error": error,
        }))
    }

    pub fn recycle_bin(&mut self, category: CategoryId, items: u64, bytes: u64) -> Result<()> {
        self.write(json!({
            "ts": timestamp(),
            "event": "empty_recycle_bin",
            "category": category.key(),
            "items": items,
            "bytes": bytes,
            "result": "ok",
        }))
    }

    pub fn finished(
        &mut self,
        outcome: &CleanOutcome,
        elapsed: Duration,
        cancelled: bool,
    ) -> Result<()> {
        self.write(json!({
            "ts": timestamp(),
            "event": "cleanup_finished",
            "bytes": outcome.bytes,
            "files": outcome.files,
            "errors": outcome.errors,
            "elapsed_ms": elapsed.as_millis(),
            "cancelled": cancelled,
        }))?;
        self.flush()
    }

    pub fn record(&mut self, value: serde_json::Value) -> Result<()> {
        self.write(value)
    }

    pub fn flush(&mut self) -> Result<()> {
        self.writer
            .lock()
            .map_err(|_| anyhow::anyhow!("journal writer poisoned"))?
            .perform(|file| file.sync_all())
            .with_context(|| format!("не удалось записать {}", self.path.display()))
    }

    fn write(&mut self, value: serde_json::Value) -> Result<()> {
        // Serialize a complete JSON line before acquiring the writer. Two
        // per-handle BufWriters can otherwise persist a prefix of one record,
        // a complete second record, then the remaining bytes of the first.
        let mut line = serde_json::to_vec(&value)
            .with_context(|| format!("не удалось сформировать запись {}", self.path.display()))?;
        line.push(b'\n');
        self.writer
            .lock()
            .map_err(|_| anyhow::anyhow!("journal writer poisoned"))?
            .perform(|file| file.write_all(&line))
            .with_context(|| format!("не удалось записать {}", self.path.display()))
    }
}

fn archive_stamp(parent: &GuardedPath, name: &OsStr) -> Result<Option<path_guard::FileStamp>> {
    match parent.pin_child(name) {
        Ok(existing) => {
            path_guard::require_single_link_file(existing.file())?;
            Ok(Some(existing.stamp()?))
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn seek_complete_tail(file: &mut File) -> Result<()> {
    if file.metadata()?.len() != 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            bail!("The existing journal has an incomplete last record; preserve it for recovery");
        }
    }
    file.seek(SeekFrom::End(0))?;
    Ok(())
}

fn rotated_name(name: &OsStr) -> OsString {
    let mut name = name.to_os_string();
    name.push(".1");
    name
}

#[cfg(test)]
fn rotated_path(path: &Path) -> PathBuf {
    path.with_file_name(rotated_name(path.file_name().unwrap()))
}

fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn rejects_hardlinked_journal_without_appending_to_other_file() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("unrelated.jsonl");
        let path = dir.path().join("operations.jsonl");
        fs::write(&other, b"preserve\n").unwrap();
        fs::hard_link(&other, &path).unwrap();
        assert!(Journal::open_at(path.clone()).is_err());
        assert_eq!(fs::read(&other).unwrap(), b"preserve\n");
    }

    #[test]
    fn redirected_parent_cannot_create_a_journal_outside() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let link = dir.path().join("redirect");
        path_guard::tests::create_test_junction(&link, other.path());
        assert!(Journal::open_at(link.join("operations.jsonl")).is_err());
        assert!(fs::read_dir(other.path()).unwrap().next().is_none());
        fs::remove_dir(&link).unwrap();
    }

    #[test]
    fn partial_tail_is_preserved_instead_of_appending_or_rotating() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operations.jsonl");
        let raw = br#"{"event":"unfinished"#;
        fs::write(&path, raw).unwrap();
        assert!(Journal::open_at_with_limit(path.clone(), 4).is_err());
        assert_eq!(fs::read(&path).unwrap(), raw);
        assert!(!rotated_path(&path).exists());
    }

    #[test]
    fn failed_write_is_latched_after_all_handles_are_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operations.jsonl");
        let mut journal = Journal::open_at(path.clone()).unwrap();
        let mut second = Journal::open_at(path.clone()).unwrap();
        journal.record(json!({"event":"valid"})).unwrap();
        let failure = journal
            .writer
            .lock()
            .unwrap()
            .perform(|_| Err(std::io::Error::other("fixture storage failure")));
        assert!(failure.is_err());
        assert!(second.record(json!({"event":"must not append"})).is_err());
        assert!(second.flush().is_err());
        drop(journal);
        drop(second);
        assert!(Journal::open_at(path.clone()).is_err());
        let raw = fs::read_to_string(path).unwrap();
        assert_eq!(raw.lines().count(), 1);
        assert!(raw.contains("valid"));
    }

    #[test]
    fn writes_json_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operations.jsonl");
        let mut journal = Journal::open_at(path.clone()).unwrap();

        journal.started(&[], 7).unwrap();
        journal
            .delete(CategoryId::TempUser, Path::new(r"C:\Temp\a.tmp"), 12)
            .unwrap();
        journal
            .finished(
                &CleanOutcome {
                    bytes: 12,
                    files: 1,
                    errors: 0,
                },
                Duration::from_millis(5),
                false,
            )
            .unwrap();

        let text = fs::read_to_string(path).unwrap();
        assert!(text.contains("\"event\":\"cleanup_started\""));
        assert!(text.contains("\"path\":\"C:\\\\Temp\\\\a.tmp\""));
        assert!(text.contains("\"event\":\"cleanup_finished\""));
    }

    #[test]
    fn rotates_an_oversized_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operations.jsonl");
        let backup = rotated_path(&path);
        fs::write(&path, b"old\n").unwrap();
        fs::write(&backup, b"stale\n").unwrap();

        let mut journal = Journal::open_at_with_limit(path.clone(), 4).unwrap();
        journal
            .record(json!({ "event": "after_rotation" }))
            .unwrap();
        journal.flush().unwrap();

        assert_eq!(fs::read(&backup).unwrap(), b"old\n");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("after_rotation"));
        assert!(!text.contains("stale"));
    }

    #[test]
    fn concurrent_writers_keep_json_lines_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operations.jsonl");
        let mut handles = Vec::new();

        for worker in 0..4 {
            let path = path.clone();
            handles.push(std::thread::spawn(move || {
                let mut journal = Journal::open_at(path).unwrap();
                for index in 0..50 {
                    journal
                        .record(json!({
                            "worker": worker,
                            "index": index,
                            "message": "x".repeat(64),
                        }))
                        .unwrap();
                    journal.flush().unwrap();
                }
            }));
        }

        for handle in handles {
            handle.join().unwrap();
        }

        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 200);
        for line in lines {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            assert!(value.get("worker").is_some());
            assert!(value.get("index").is_some());
        }
    }

    #[test]
    fn keeps_a_small_journal_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operations.jsonl");
        fs::write(&path, b"old\n").unwrap();

        let mut journal = Journal::open_at_with_limit(path.clone(), 1024).unwrap();
        journal.record(json!({ "event": "appended" })).unwrap();
        journal.flush().unwrap();

        assert!(!rotated_path(&path).exists());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("old"));
        assert!(text.contains("appended"));
    }

    #[test]
    fn large_records_from_two_open_handles_keep_complete_json_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operations.jsonl");
        let mut a = Journal::open_at(path.clone()).unwrap();
        let mut b = Journal::open_at(path.clone()).unwrap();
        a.record(json!({"event": "A", "payload": "a".repeat(20_000)}))
            .unwrap();
        b.record(json!({"event": "B"})).unwrap();
        b.flush().unwrap();
        a.flush().unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        let records = raw
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["event"], "A");
        assert_eq!(records[0]["payload"].as_str().unwrap().len(), 20_000);
        assert_eq!(records[1]["event"], "B");
    }

    #[test]
    fn rotation_waits_until_previous_writer_generation_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operations.jsonl");
        let backup = rotated_path(&path);
        let mut a = Journal::open_at_with_limit(path.clone(), 4).unwrap();
        a.record(json!({"event":"A"})).unwrap();
        a.flush().unwrap();
        let mut b = Journal::open_at_with_limit(path.clone(), 4).unwrap();
        b.record(json!({"event":"B"})).unwrap();
        a.record(json!({"event":"C"})).unwrap();
        drop(a);
        b.flush().unwrap();
        assert!(!backup.exists());
        drop(b);
        let mut fresh = Journal::open_at_with_limit(path.clone(), 4).unwrap();
        fresh.record(json!({"event":"D"})).unwrap();
        fresh.flush().unwrap();
        let old = fs::read_to_string(&backup).unwrap();
        let active = fs::read_to_string(&path).unwrap();
        assert_eq!(old.lines().count(), 3);
        assert!(old.contains("\"C\""));
        assert_eq!(active.lines().count(), 1);
        assert!(active.contains("\"D\""));
    }

    #[test]
    fn pre_rotation_sync_failure_is_latched_and_preserves_both_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operations.jsonl");
        let archive = rotated_path(&path);
        let old = b"{\"event\":\"old\"}\n";
        let previous = b"{\"event\":\"previous\"}\n";
        fs::write(&path, old).unwrap();
        fs::write(&archive, previous).unwrap();

        let failed = Journal::open_at_with_operations(
            path.clone(),
            4,
            |_| Err(std::io::Error::other("fixture rotation sync failure")),
            |_, _| panic!("must not create a replacement"),
        );
        assert!(failed.is_err());
        assert_eq!(fs::read(&path).unwrap(), old);
        assert_eq!(fs::read(&archive).unwrap(), previous);
        // The default larger limit would otherwise append successfully.
        assert!(Journal::open_at(path.clone()).is_err());
    }

    #[test]
    fn collision_after_rotation_is_latched_and_preserves_both_generations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operations.jsonl");
        let archive = rotated_path(&path);
        let old = b"{\"event\":\"old\"}\n";
        let newcomer = b"{\"event\":\"externally replaced\"}\n";
        fs::write(&path, old).unwrap();

        let failed =
            Journal::open_at_with_operations(path.clone(), 4, File::sync_all, |parent, name| {
                // Model a separate creator after the held source was renamed.
                // All writes here are to our isolated temporary fixture.
                let mut competing = parent.create_file_child(name)?;
                competing.write_all(newcomer)?;
                competing.sync_all()?;
                drop(competing);
                parent.open_journal_child(name, true)
            });
        assert!(failed.is_err());
        assert_eq!(fs::read(&archive).unwrap(), old);
        assert_eq!(fs::read(&path).unwrap(), newcomer);
        assert!(Journal::open_at(path.clone()).is_err());
        assert_eq!(fs::read(&archive).unwrap(), old);
        assert_eq!(fs::read(&path).unwrap(), newcomer);
    }

    #[test]
    fn failed_rotation_preserves_both_existing_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operations.jsonl");
        let backup = rotated_path(&path);
        fs::write(&path, b"old\n").unwrap();
        fs::create_dir(&backup).unwrap();
        fs::write(backup.join("keep"), b"keep").unwrap();
        assert!(Journal::open_at_with_limit(path.clone(), 4).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old\n");
        assert_eq!(fs::read(backup.join("keep")).unwrap(), b"keep");
    }
}
