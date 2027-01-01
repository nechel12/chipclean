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

use crossbeam_channel::{Receiver, TryRecvError, unbounded};

use super::disk_analysis::{self, DiskAnalysisEvent, DiskFileEntry};

pub struct DiskAnalysisState {
    pub roots: Vec<String>,
    pub selected_root: String,
    pub scanning: bool,
    pub cancelled: bool,
    pub cancel_requested: bool,
    pub completed: bool,
    pub failed: bool,
    pub result_root: Option<String>,
    pub progress_collected: usize,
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
        self.result_root = Some(self.selected_root.clone());
        self.progress_collected = 0;
        self.progress_current.clear();
        self.started = Instant::now();
        self.scanning = true;

        let root = PathBuf::from(&self.selected_root);
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = Arc::clone(&self.cancel);
        let (tx, rx) = unbounded();
        self.rx = Some(rx);
        self.handle = Some(disk_analysis::spawn(root, cancel, tx));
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
                Ok(DiskAnalysisEvent::Finished {
                    top_files,
                    total_bytes,
                    files_count,
                    elapsed,
                    cancelled,
                }) => {
                    self.top_files = top_files;
                    self.total_bytes = total_bytes;
                    self.files_count = files_count;
                    self.elapsed = elapsed;
                    self.cancelled = cancelled;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn running_state() -> (
        DiskAnalysisState,
        crossbeam_channel::Sender<DiskAnalysisEvent>,
    ) {
        let mut state = DiskAnalysisState::with_roots(vec!["C:\\".into(), "D:\\".into()]);
        let (tx, rx) = unbounded();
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
}
