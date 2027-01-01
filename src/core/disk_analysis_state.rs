//! Состояние страницы «Анализ диска».

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, TryRecvError, bounded};

use super::disk_analysis::{self, DiskAnalysisEvent, DiskFileEntry};

pub struct DiskAnalysisState {
    pub roots: Vec<String>,
    pub selected_root: String,
    pub scanning: bool,
    pub cancelled: bool,
    pub cancel_requested: bool,
    pub completed: bool,
    pub failed: bool,
    pub root_unavailable: bool,
    pub read_errors: u64,
    pub result_root: Option<String>,
    pub progress_collected: u64,
    pub progress_current: String,
    pub top_files: Vec<DiskFileEntry>,
    pub total_bytes: u64,
    pub files_count: u64,
    pub elapsed: Duration,
    started: Instant,
    cancel: Arc<AtomicBool>,
    rx: Option<Receiver<DiskAnalysisEvent>>,
    handle: Option<JoinHandle<()>>,
}

impl DiskAnalysisState {
    pub fn new() -> Self {
        Self::with_roots(disk_analysis::list_drives())
    }

    fn with_roots(roots: Vec<String>) -> Self {
        let selected_root = roots.first().cloned().unwrap_or_else(|| "C:\\".to_owned());
        Self {
            roots,
            selected_root,
            scanning: false,
            cancelled: false,
            cancel_requested: false,
            completed: false,
            failed: false,
            root_unavailable: false,
            read_errors: 0,
            result_root: None,
            progress_collected: 0,
            progress_current: String::new(),
            top_files: Vec::new(),
            total_bytes: 0,
            files_count: 0,
            elapsed: Duration::default(),
            started: Instant::now(),
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            handle: None,
        }
    }

    pub fn start_scan(&mut self) {
        if self.scanning || !self.roots.contains(&self.selected_root) {
            return;
        }
        self.top_files.clear();
        self.total_bytes = 0;
        self.files_count = 0;
        self.elapsed = Duration::default();
        self.cancelled = false;
        self.cancel_requested = false;
        self.completed = false;
        self.failed = false;
        self.root_unavailable = false;
        self.read_errors = 0;
        self.result_root = Some(self.selected_root.clone());
        self.progress_collected = 0;
        self.progress_current.clear();
        self.started = Instant::now();
        self.scanning = true;

        let root = PathBuf::from(&self.selected_root);
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = Arc::clone(&self.cancel);
        // Progress is lossy; the terminal message is delivered reliably.
        let (tx, rx) = bounded(2);
        match disk_analysis::spawn(root, cancel, tx) {
            Ok(handle) => {
                self.rx = Some(rx);
                self.handle = Some(handle);
            }
            Err(err) => {
                tracing::warn!(%err, "could not start disk analysis worker");
                self.scanning = false;
                self.failed = true;
            }
        }
    }

    pub fn cancel_scan(&mut self) {
        if self.scanning {
            self.cancel_requested = true;
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn poll(&mut self) {
        let Some(rx) = &self.rx else {
            return;
        };
        let mut finished = false;
        loop {
            match rx.try_recv() {
                Ok(DiskAnalysisEvent::Started) => {}
                Ok(DiskAnalysisEvent::Progress { collected, current }) => {
                    self.progress_collected = collected;
                    self.progress_current = current;
                }
                Ok(DiskAnalysisEvent::RootUnavailable) => {
                    self.root_unavailable = true;
                    self.failed = true;
                    finished = true;
                    break;
                }
                Ok(DiskAnalysisEvent::Finished {
                    top_files,
                    total_bytes,
                    files_count,
                    elapsed,
                    cancelled,
                    read_errors,
                }) => {
                    self.top_files = top_files;
                    self.total_bytes = total_bytes;
                    self.files_count = files_count;
                    self.elapsed = elapsed;
                    self.cancelled = cancelled;
                    self.read_errors = read_errors;
                    self.completed = true;
                    finished = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.failed = true;
                    finished = true;
                    break;
                }
            }
        }
        if finished {
            self.scanning = false;
            self.cancel_requested = false;
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
            self.rx = None;
        }
    }

    pub fn is_scanning(&self) -> bool {
        self.scanning
    }

    /// The drive selector is not allowed to change a scan's target while it runs.
    pub fn select_root(&mut self, root: String) {
        if !self.scanning && self.roots.contains(&root) {
            self.selected_root = root;
        }
    }

    /// Keep a previous result associated with the actual volume, not the
    /// currently highlighted drive. The UI can hide stale results.
    pub fn result_matches_selection(&self) -> bool {
        self.result_root.as_deref() == Some(self.selected_root.as_str())
    }
}

impl Drop for DiskAnalysisState {
    fn drop(&mut self) {
        // Do not wait on a mapped drive or removable device during shutdown.
        // Dropping the receiver also releases a worker sending its final event.
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running_state() -> (
        DiskAnalysisState,
        crossbeam_channel::Sender<DiskAnalysisEvent>,
    ) {
        let mut state = DiskAnalysisState::with_roots(vec!["C:\\".into(), "D:\\".into()]);
        let (tx, rx) = bounded(2);
        state.scanning = true;
        state.result_root = Some(state.selected_root.clone());
        state.rx = Some(rx);
        (state, tx)
    }

    fn finish(tx: &crossbeam_channel::Sender<DiskAnalysisEvent>, cancelled: bool) {
        tx.send(DiskAnalysisEvent::Finished {
            top_files: vec![],
            total_bytes: 0,
            files_count: 0,
            elapsed: Duration::from_secs(2),
            read_errors: 0,
            cancelled,
        })
        .unwrap();
    }

    #[test]
    fn result_root_survives_selection_and_empty_scan_is_complete() {
        let (mut state, tx) = running_state();
        state.select_root("D:\\".into());
        assert_eq!(state.selected_root, "C:\\");
        finish(&tx, false);
        state.poll();
        assert!(state.completed);
        assert!(state.result_matches_selection());
        assert_eq!(state.total_bytes, 0);
        state.select_root("D:\\".into());
        assert!(!state.result_matches_selection());
        state.select_root("C:\\".into());
        assert!(state.result_matches_selection());
    }

    #[test]
    fn cancel_request_is_not_terminal_and_cancelled_result_is_partial() {
        let (mut state, tx) = running_state();
        state.cancel_scan();
        assert!(state.scanning && state.cancel_requested);
        assert!(!state.completed && !state.cancelled);
        finish(&tx, true);
        state.poll();
        assert!(state.completed && state.cancelled);
        assert!(!state.scanning && !state.cancel_requested && !state.failed);
    }

    #[test]
    fn dropped_worker_is_not_reported_as_empty_success() {
        let (mut state, tx) = running_state();
        drop(tx);
        state.poll();
        assert!(state.failed);
        assert!(!state.completed && !state.scanning);
    }

    #[test]
    fn unavailable_root_is_not_a_completed_scan() {
        let (mut state, tx) = running_state();
        tx.send(DiskAnalysisEvent::RootUnavailable).unwrap();
        state.poll();
        assert!(state.failed && state.root_unavailable);
        assert!(!state.completed && !state.scanning);
    }

    #[test]
    fn partially_read_scan_keeps_readable_files_and_its_error_count() {
        let (mut state, tx) = running_state();
        tx.send(DiskAnalysisEvent::Finished {
            top_files: vec![DiskFileEntry {
                path: "ok".into(),
                size: 12,
            }],
            total_bytes: 12,
            files_count: 1,
            elapsed: Duration::ZERO,
            read_errors: 4,
            cancelled: false,
        })
        .unwrap();
        state.poll();
        assert!(state.completed && !state.failed && !state.cancelled);
        assert_eq!(
            (state.read_errors, state.files_count, state.total_bytes),
            (4, 1, 12)
        );
        assert_eq!(state.top_files.len(), 1);
    }

    #[test]
    fn closing_state_signals_worker_without_joining_on_ui_thread() {
        let (state, _tx) = running_state();
        let cancel = Arc::clone(&state.cancel);
        drop(state);
        assert!(cancel.load(Ordering::Relaxed));
    }
}
