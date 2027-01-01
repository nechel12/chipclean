//! Read-only logical file sizes for a volume. The ranking retains at most 300 paths.

use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::{Sender, TrySendError};
use walkdir::WalkDir;

const TOP_LIMIT: usize = 300;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskFileEntry {
    pub path: PathBuf,
    pub size: u64,
}

#[derive(Debug)]
pub enum DiskAnalysisEvent {
    Started,
    Progress {
        collected: u64,
        current: String,
    },
    RootUnavailable,
    Finished {
        top_files: Vec<DiskFileEntry>,
        total_bytes: u64,
        files_count: u64,
        read_errors: u64,
        elapsed: Duration,
        cancelled: bool,
    },
}

#[derive(Default)]
struct ScanTotals {
    // The worst retained candidate (smallest size, largest path for a tie)
    // is at the top. into_sorted_vec therefore yields the display order.
    largest: BinaryHeap<(Reverse<u64>, PathBuf)>,
    total_bytes: u64,
    files_count: u64,
    read_errors: u64,
}

impl ScanTotals {
    fn record_size(&mut self, path: &Path, size: u64) {
        self.total_bytes = self.total_bytes.saturating_add(size);
        self.files_count = self.files_count.saturating_add(1);

        if self.largest.len() < TOP_LIMIT {
            self.largest.push((Reverse(size), path.to_owned()));
        } else if let Some(mut worst) = self.largest.peek_mut()
            && (size > worst.0.0 || (size == worst.0.0 && path < worst.1.as_path()))
        {
            // Do not allocate an owned path for a discarded file.
            *worst = (Reverse(size), path.to_owned());
        }
    }

    fn finish(self, started: Instant, cancelled: bool) -> DiskAnalysisEvent {
        DiskAnalysisEvent::Finished {
            top_files: self
                .largest
                .into_sorted_vec()
                .into_iter()
                .map(|(Reverse(size), path)| DiskFileEntry { path, size })
                .collect(),
            total_bytes: self.total_bytes,
            files_count: self.files_count,
            read_errors: self.read_errors,
            elapsed: started.elapsed(),
            cancelled,
        }
    }
}

fn scan_root(
    root: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64, &Path),
    // Windows directory entries already carry their metadata; do not reopen
    // each path. The injected reader lets fixtures simulate a file going away.
    file_size: impl Fn(&walkdir::DirEntry) -> Option<u64>,
) -> DiskAnalysisEvent {
    let started = Instant::now();
    let mut totals = ScanTotals::default();
    let mut entries = WalkDir::new(root)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return totals.finish(started, true);
        }
        let Some(entry) = entries.next() else {
            return totals.finish(started, false);
        };
        match entry {
            Err(error) if error.depth() == 0 => return DiskAnalysisEvent::RootUnavailable,
            Err(_) => totals.read_errors = totals.read_errors.saturating_add(1),
            Ok(entry) if entry.depth() == 0 && !entry.file_type().is_dir() => {
                return DiskAnalysisEvent::RootUnavailable;
            }
            Ok(entry) if entry.file_type().is_file() => {
                if let Some(size) = file_size(&entry) {
                    totals.record_size(entry.path(), size);
                    progress(totals.files_count, entry.path());
                } else {
                    totals.read_errors = totals.read_errors.saturating_add(1);
                }
            }
            Ok(_) => {}
        }
    }
}

pub fn spawn(
    root: PathBuf,
    cancel: Arc<AtomicBool>,
    tx: Sender<DiskAnalysisEvent>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("chipclean-disk-analysis".to_owned())
        .spawn(move || {
            if tx.send(DiskAnalysisEvent::Started).is_err() {
                return;
            }
            let mut last_update = Instant::now();
            let result = scan_root(
                &root,
                &cancel,
                |collected, path| {
                    if last_update.elapsed() >= PROGRESS_INTERVAL {
                        if let Err(TrySendError::Disconnected(_)) =
                            tx.try_send(DiskAnalysisEvent::Progress {
                                collected,
                                current: path.display().to_string(),
                            })
                        {
                            cancel.store(true, Ordering::Relaxed);
                        }
                        last_update = Instant::now();
                    }
                },
                |entry| entry.metadata().ok().map(|meta| meta.len()),
            );
            // Unlike progress, the terminal result must never be dropped.
            let _ = tx.send(result);
        })
}

/// Список доступных томов (буквы дисков) через GetLogicalDrives.
pub fn list_drives() -> Vec<String> {
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;
    let mask = unsafe { GetLogicalDrives() };
    let mut drives = Vec::new();
    for index in 0..26 {
        if mask & (1 << index) != 0 {
            drives.push(format!("{}:\\", (b'A' + index as u8) as char));
        }
    }
    drives
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking_stays_bounded_and_matches_a_full_sort_including_ties() {
        let n = 20_000usize;
        let mut reference = Vec::with_capacity(n);
        let mut totals = ScanTotals::default();
        for i in (0..n).rev() {
            let path = PathBuf::from(format!("fixture-{i:05}"));
            let size = (i % 19) as u64;
            reference.push((Reverse(size), path.clone()));
            totals.record_size(&path, size);
            assert!(totals.largest.len() <= TOP_LIMIT);
        }
        let sum: u64 = reference.iter().map(|(size, _)| size.0).sum();
        reference.sort_unstable();
        let DiskAnalysisEvent::Finished {
            top_files,
            total_bytes,
            files_count,
            ..
        } = totals.finish(Instant::now(), false)
        else {
            panic!("no result");
        };
        assert_eq!((files_count, total_bytes), (n as u64, sum));
        assert_eq!(top_files.len(), TOP_LIMIT);
        for (result, (Reverse(expected_size), expected_path)) in top_files.iter().zip(reference) {
            assert_eq!(result.path, expected_path);
            assert_eq!(result.size, expected_size);
        }
    }

    fn length(entry: &walkdir::DirEntry) -> Option<u64> {
        entry.metadata().ok().map(|metadata| metadata.len())
    }

    #[test]
    fn empty_directory_is_valid_but_missing_and_non_directory_roots_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        assert!(matches!(
            scan_root(dir.path(), &cancel, |_, _| {}, length),
            DiskAnalysisEvent::Finished {
                files_count: 0,
                read_errors: 0,
                cancelled: false,
                ..
            }
        ));
        let missing = dir.path().join("not-a-volume");
        assert!(matches!(
            scan_root(&missing, &cancel, |_, _| {}, length),
            DiskAnalysisEvent::RootUnavailable
        ));
        std::fs::write(&missing, []).unwrap();
        assert!(matches!(
            scan_root(&missing, &cancel, |_, _| {}, length),
            DiskAnalysisEvent::RootUnavailable
        ));
    }

    #[test]
    fn unreadable_file_does_not_hide_readable_siblings_or_count_fake_bytes() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["good", "unreadable"] {
            std::fs::write(dir.path().join(name), b"abc").unwrap();
        }
        let result = scan_root(
            dir.path(),
            &AtomicBool::new(false),
            |_, _| {},
            |entry| {
                if entry.file_name() == "unreadable" {
                    None
                } else {
                    length(entry)
                }
            },
        );
        let DiskAnalysisEvent::Finished {
            top_files,
            total_bytes,
            files_count,
            read_errors,
            cancelled,
            ..
        } = result
        else {
            panic!("no result");
        };
        assert_eq!(
            (total_bytes, files_count, read_errors, cancelled),
            (3, 1, 1, false)
        );
        assert_eq!(top_files[0].path, dir.path().join("good"));
    }

    #[test]
    fn cancellation_keeps_only_files_already_counted() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one"), b"a").unwrap();
        std::fs::write(dir.path().join("two"), b"b").unwrap();
        let cancel = AtomicBool::new(false);
        let result = scan_root(
            dir.path(),
            &cancel,
            |_, _| cancel.store(true, Ordering::Relaxed),
            length,
        );
        assert!(matches!(
            result,
            DiskAnalysisEvent::Finished {
                total_bytes: 1,
                files_count: 1,
                read_errors: 0,
                cancelled: true,
                ..
            }
        ));
    }

    #[test]
    fn worker_delivers_terminal_result_on_bounded_channel() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("empty"), []).unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let worker = spawn(dir.path().into(), Arc::new(AtomicBool::new(false)), tx).unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(10)).unwrap(),
            DiskAnalysisEvent::Started
        ));
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                DiskAnalysisEvent::Progress { .. } => {}
                DiskAnalysisEvent::Finished {
                    files_count: 1,
                    total_bytes: 0,
                    read_errors: 0,
                    cancelled: false,
                    ..
                } => break,
                other => panic!("unexpected worker event: {other:?}"),
            }
        }
        worker.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn drive_list_has_c_drive_on_windows() {
        let drives = list_drives();
        assert!(!drives.is_empty(), "не найдено ни одного тома");
        assert!(drives.iter().any(|drive| drive.starts_with('C')));
    }
}
