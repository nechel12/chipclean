use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};

use anyhow::{Context, Result};
use chrono::{SecondsFormat, Utc};
use serde_json::json;

use super::{
    cleaner::CleanOutcome,
    model::{CategoryId, CleanupCategory},
};

const MAX_JOURNAL_BYTES: u64 = 10 * 1024 * 1024;

// One shared file per path. Rotation happens only when opening a new
// generation, not while another worker can still write to its old handle.
// The application's single-instance contract governs other processes.
type SharedWriter = Arc<Mutex<File>>;
static OPEN_JOURNALS: LazyLock<Mutex<HashMap<PathBuf, Weak<Mutex<File>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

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
        let parent = path.parent().context("journal parent missing")?;
        fs::create_dir_all(parent)
            .with_context(|| format!("не удалось создать {}", parent.display()))?;
        let key =
            fs::canonicalize(parent)?.join(path.file_name().context("journal file name missing")?);
        let mut open = OPEN_JOURNALS.lock().unwrap_or_else(|err| err.into_inner());
        open.retain(|_, writer| writer.strong_count() > 0);
        if let Some(writer) = open.get(&key).and_then(Weak::upgrade) {
            return Ok(Self { writer, path });
        }

        // If rotation fails, do not report an available journal for a mutation
        // or delete the previous archive in the hope that the rename succeeds.
        rotate_if_needed(&path, max_bytes)
            .with_context(|| format!("не удалось обновить журнал {}", path.display()))?;

        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("не удалось открыть {}", path.display()))?;
        let writer = Arc::new(Mutex::new(file));
        open.insert(key, Arc::downgrade(&writer));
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
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .sync_data()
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
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .write_all(&line)
            .with_context(|| format!("не удалось записать {}", self.path.display()))
    }
}

fn rotate_if_needed(path: &Path, max_bytes: u64) -> Result<()> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(err).with_context(|| format!("не удалось проверить {}", path.display()));
        }
    };
    if metadata.len() < max_bytes {
        return Ok(());
    }

    let backup = rotated_path(path);
    // Rename replaces the old archive in one same-directory operation. Do
    // not unlink it first: a failed rename must preserve both generations.
    fs::rename(path, &backup).with_context(|| {
        format!(
            "не удалось переместить {} в {}",
            path.display(),
            backup.display()
        )
    })
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;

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
