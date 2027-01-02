use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, TryRecvError, unbounded};

use crate::core::job::{self, Job};

use super::traces::{
    self, QuarantinedTrace, TraceCategory, TraceCategoryId, TraceEntry, TraceScanEvent,
};

#[derive(Debug, Default)]
pub enum TraceScanState {
    #[default]
    Idle,
    Scanning {
        total: usize,
        done: usize,
        current: Option<TraceCategoryId>,
        started: Instant,
    },
    Done {
        findings: usize,
        elapsed: Duration,
        cancelled: bool,
    },
    Failed(String),
}

pub struct Message {
    pub text: String,
    pub is_error: bool,
}

pub struct TracesState {
    pub categories: Vec<TraceCategory>,
    pub selected: BTreeSet<TraceCategoryId>,
    pub scanned_categories: BTreeSet<TraceCategoryId>,
    pub entries: Vec<TraceEntry>,
    finished_categories: BTreeSet<TraceCategoryId>,
    pub scan_errors: Vec<String>,
    pub quarantined: Vec<QuarantinedTrace>,
    pub scan: TraceScanState,
    // Kept for the existing close-state interface. Ordinary traces cannot
    // produce a pending mutation (even a debug build).
    pub pending_action: Option<std::convert::Infallible>,
    pub quarantine_error: Option<String>,
    pub quarantine_loaded: bool,
    pub message: Option<Message>,
    pub mutation_message: Option<Message>,
    refresh_pending: bool,
    pub focus_program: Option<String>,
    loaded: bool,
    cancel: Arc<AtomicBool>,
    rx: Option<Receiver<TraceScanEvent>>,
    handle: Option<JoinHandle<()>>,
    mutation_job: Option<Job<Message>>,
}

impl TracesState {
    pub fn new() -> Self {
        let categories = traces::catalog();
        let selected = categories
            .iter()
            .filter(|category| category.default_enabled)
            .map(|category| category.id)
            .collect();

        Self {
            categories,
            selected,
            scanned_categories: BTreeSet::new(),
            entries: Vec::new(),
            finished_categories: BTreeSet::new(),
            scan_errors: Vec::new(),
            quarantined: Vec::new(),
            scan: TraceScanState::Idle,
            pending_action: None,
            quarantine_error: None,
            quarantine_loaded: false,
            message: None,
            mutation_message: None,
            refresh_pending: false,
            focus_program: None,
            loaded: false,
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            handle: None,
            mutation_job: None,
        }
    }

    pub fn ensure_loaded(&mut self) {
        if !self.loaded {
            self.loaded = true;
            self.start_scan();
        }
    }

    pub fn start_scan(&mut self) {
        if self.is_scanning() || self.is_mutating() || self.selected.is_empty() {
            return;
        }

        self.refresh_pending = false;
        self.entries.clear();
        self.finished_categories.clear();
        self.scan_errors.clear();
        self.scanned_categories = self.selected.clone();
        self.pending_action = None;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.scan = TraceScanState::Scanning {
            total: self.selected.len(),
            done: 0,
            current: None,
            started: Instant::now(),
        };

        self.quarantined.clear();
        self.quarantine_loaded = false;
        self.quarantine_error = None;
        match traces::load_quarantine() {
            Ok(store) => {
                self.quarantined = store.entries;
                self.quarantine_loaded = true;
            }
            Err(err) => self.quarantine_error = Some(format!("{err:#}")),
        }

        let categories: Vec<_> = self.selected.iter().copied().collect();
        let (tx, rx) = unbounded();
        self.rx = Some(rx);
        self.handle = Some(traces::spawn_scan(categories, Arc::clone(&self.cancel), tx));
    }

    pub fn cancel_scan(&mut self) {
        if self.is_scanning() {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn scan_after_uninstall(&mut self, program: &str) {
        self.loaded = true;
        self.focus_program = Some(program.to_owned());
        self.message = Some(Message {
            text: format!(
                "Общая диагностика после деинсталляции «{program}». Принадлежность найденных объектов программе не установлена; удаление отключено."
            ),
            is_error: false,
        });
        if self.selected.is_empty() {
            self.selected = self
                .categories
                .iter()
                .filter(|category| category.default_enabled)
                .map(|category| category.id)
                .collect();
        }
        // Drain the cancelled reader to terminal before requesting any new
        // scan. A close while draining must never launch a replacement worker.
        if self.is_scanning() || self.is_mutating() {
            self.refresh_pending = true;
            self.invalidate_consumed_results();
            return;
        }
        self.start_scan();
    }

    /// The user explicitly initiates an independent scan outside the diagnostic context.
    pub fn start_independent_scan(&mut self) {
        if self.is_scanning() || self.is_mutating() {
            return;
        }
        self.focus_program = None;
        self.message = None;
        self.entries.clear();
        self.scanned_categories.clear();
        self.finished_categories.clear();
        self.scan_errors.clear();
        self.scan = TraceScanState::Idle;
        self.start_scan();
    }

    pub fn is_scanning(&self) -> bool {
        matches!(self.scan, TraceScanState::Scanning { .. })
    }

    pub fn scan_progress(&self) -> (usize, usize, Option<TraceCategoryId>) {
        match &self.scan {
            TraceScanState::Scanning {
                total,
                done,
                current,
                ..
            } => (*done, *total, *current),
            _ => (0, 0, None),
        }
    }

    /// A complete worker report is not proof every filesystem entry was
    /// accessible. This only describes the returned categories and messages.
    pub fn scan_matches_selection(&self) -> bool {
        !self.scanned_categories.is_empty()
            && self.selected == self.scanned_categories
            && self.finished_categories == self.scanned_categories
            && self.scan_errors.is_empty()
            && matches!(self.scan, TraceScanState::Done { cancelled: false, findings, .. }
                if findings == self.entries.len())
    }

    pub fn is_mutating(&self) -> bool {
        self.mutation_job.is_some()
    }

    pub fn poll_mutation(&mut self, allow_followup: bool) {
        self.poll_mutation_with(allow_followup, Self::start_scan);
    }

    fn poll_mutation_with(&mut self, allow_followup: bool, refresh: impl FnOnce(&mut Self)) {
        let (events, disconnected) = job::drain(&self.mutation_job);
        let mut finished = false;
        for event in events {
            finished = true;
            self.mutation_message = Some(event);
        }

        if finished || disconnected {
            if let Some(mut job) = self.mutation_job.take() {
                job.finish();
            }
            if !finished {
                self.mutation_message = Some(Message {
                    text: "Операция прервана: поток завершился неожиданно.".to_owned(),
                    is_error: true,
                });
            }
            // Every attempted mutation (including a partial failure) consumes
            // the old observations. Never leave them actionable while waiting
            // for a deferred diagnostic refresh on Stay open.
            self.refresh_pending = true;
            self.invalidate_consumed_results();
        }
        if allow_followup
            && self.refresh_pending
            && !self.is_scanning()
            && !self.is_mutating()
            && !self.selected.is_empty()
        {
            refresh(self);
        }
    }

    fn invalidate_consumed_results(&mut self) {
        self.entries.clear();
        self.scanned_categories.clear();
        self.finished_categories.clear();
        self.scan_errors.clear();
        self.quarantined.clear();
        self.quarantine_loaded = false;
        self.quarantine_error = None;
        self.pending_action = None;
        if self.is_scanning() {
            // A concurrent pre-mutation scan may still be winding down. Drain
            // it to terminal without re-installing its now-stale observations.
            self.cancel_scan();
        } else {
            self.scan = TraceScanState::Idle;
        }
    }

    pub fn refresh_deferred(&self) -> bool {
        self.refresh_pending
    }

    pub fn poll(&mut self) {
        let Some(rx) = self.rx.take() else {
            return;
        };

        let mut terminal = false;

        loop {
            match rx.try_recv() {
                Ok(TraceScanEvent::Started { total }) => {
                    if let TraceScanState::Scanning {
                        total: current_total,
                        ..
                    } = &mut self.scan
                    {
                        *current_total = total;
                    }
                }
                Ok(TraceScanEvent::CategoryStarted { id }) => {
                    if let TraceScanState::Scanning { current, .. } = &mut self.scan {
                        *current = Some(id);
                    }
                }
                Ok(TraceScanEvent::CategoryFinished { entries, error }) => {
                    if self.refresh_pending {
                        continue;
                    }
                    if let TraceScanState::Scanning { done, current, .. } = &mut self.scan {
                        match current.take() {
                            Some(id)
                                if self.scanned_categories.contains(&id)
                                    && self.finished_categories.insert(id) =>
                            {
                                *done = self.finished_categories.len();
                                if entries.iter().all(|entry| entry.category == id) {
                                    self.entries.extend(entries);
                                } else {
                                    self.scan_errors.push(
                                        "Trace scan returned entries for the wrong category".into(),
                                    );
                                }
                            }
                            _ => self
                                .scan_errors
                                .push("Unexpected or duplicate trace category report".into()),
                        }
                    }
                    if let Some(error) = error {
                        self.scan_errors.push(error);
                    }
                }
                Ok(TraceScanEvent::Finished {
                    total,
                    elapsed,
                    cancelled,
                }) => {
                    if !self.refresh_pending
                        && !cancelled
                        && (self.finished_categories != self.scanned_categories
                            || total != self.entries.len())
                    {
                        self.scan_errors.push(
                            crate::i18n::tr(
                                "Отчёт поиска следов неполный.",
                                "The trace scan report is incomplete.",
                            )
                            .into(),
                        );
                    }
                    self.scan = TraceScanState::Done {
                        findings: total,
                        elapsed,
                        cancelled,
                    };
                    terminal = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.scan = TraceScanState::Failed("Поток поиска следов завершился".to_owned());
                    terminal = true;
                    break;
                }
            }
        }

        if terminal {
            self.rx = None;
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
            if self.refresh_pending {
                self.invalidate_consumed_results();
            }
        } else {
            self.rx = Some(rx);
        }
    }
}

impl Drop for TracesState {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn start_fixture(state: &mut TracesState) -> crossbeam_channel::Sender<TraceScanEvent> {
        state.selected = BTreeSet::from([TraceCategoryId::BrokenShortcuts]);
        state.scanned_categories = state.selected.clone();
        state.scan = TraceScanState::Scanning {
            total: 1,
            done: 0,
            current: None,
            started: Instant::now(),
        };
        let (tx, rx) = unbounded();
        state.rx = Some(rx);
        tx
    }

    fn send_completion(tx: &crossbeam_channel::Sender<TraceScanEvent>, cancelled: bool) {
        tx.send(TraceScanEvent::Finished {
            total: 0,
            elapsed: Duration::ZERO,
            cancelled,
        })
        .unwrap();
    }
    fn send_category(tx: &crossbeam_channel::Sender<TraceScanEvent>, error: Option<String>) {
        tx.send(TraceScanEvent::CategoryStarted {
            id: TraceCategoryId::BrokenShortcuts,
        })
        .unwrap();
        tx.send(TraceScanEvent::CategoryFinished {
            entries: vec![],
            error,
        })
        .unwrap();
    }

    #[test]
    fn only_a_complete_matching_report_gets_a_known_result() {
        let mut state = TracesState::new();
        let tx = start_fixture(&mut state);
        send_category(&tx, None);
        send_completion(&tx, false);
        state.poll();
        assert!(state.scan_matches_selection());
        state.selected.clear();
        assert!(!state.scan_matches_selection());
        assert!(state.pending_action.is_none() && !state.is_mutating());
    }

    #[test]
    fn failed_cancelled_incomplete_and_duplicate_reports_are_not_clean_results() {
        for scenario in 0..4 {
            let mut state = TracesState::new();
            let tx = start_fixture(&mut state);
            match scenario {
                0 => send_category(&tx, Some("denied fixture".into())),
                1 => send_category(&tx, None),
                2 => {}
                _ => {
                    send_category(&tx, None);
                    send_category(&tx, None);
                }
            }
            send_completion(&tx, scenario == 1);
            state.poll();
            assert!(!state.scan_matches_selection(), "scenario {scenario}");
            if scenario == 0 {
                assert!(state.scan_errors.iter().any(|e| e == "denied fixture"));
            }
            assert!(state.pending_action.is_none() && !state.is_mutating());
        }
    }

    #[test]
    fn deferred_uninstall_diagnostic_drains_original_reader_before_refresh() {
        let mut state = TracesState::new();
        let tx = start_fixture(&mut state);
        state.scan_after_uninstall("fixture program");
        assert!(state.cancel.load(Ordering::Relaxed) && state.rx.is_some());
        assert!(state.is_scanning() && state.refresh_deferred());
        state.poll_mutation_with(false, |_| panic!("refresh while holding"));
        send_category(&tx, None);
        send_completion(&tx, true);
        state.poll();
        assert!(!state.is_scanning() && state.refresh_deferred());
        assert!(state.entries.is_empty() && state.scanned_categories.is_empty());
        state.poll_mutation_with(false, |_| panic!("refresh while holding"));
        let mut refreshed = 0;
        state.poll_mutation_with(true, |s| {
            refreshed += 1;
            assert_eq!(s.focus_program.as_deref(), Some("fixture program"));
            s.refresh_pending = false;
        });
        state.poll_mutation_with(true, |_| panic!("duplicate refresh"));
        assert_eq!(refreshed, 1);
    }

    #[test]
    fn trace_mutation_consumes_old_plan_and_defers_refresh_until_stay_open() {
        // Preserve the reviewed close-state machinery independently of any
        // removed legacy dispatcher. Only an in-memory synthetic job exists.
        let mut state = TracesState::new();
        state.scanned_categories = state.selected.clone();
        state.entries.push(TraceEntry {
            observed_bytes: Some(12),
            category: TraceCategoryId::BrokenShortcuts,
            title: "fixture".into(),
            detail: "missing target fixture".into(),
            path: "fixture-old.lnk".into(),
            kind: traces::TraceKind::Shortcut {
                target: "fixture-missing.exe".into(),
            },
        });
        state.scan = TraceScanState::Done {
            findings: 1,
            elapsed: Duration::ZERO,
            cancelled: false,
        };
        state.quarantined.push(
            serde_json::from_value(serde_json::json!({
                "category": "BrokenShortcuts", "title": "fixture", "detail": "",
                "original_path": "fixture-old.lnk", "stored_path": "fixture-stored.lnk",
                "quarantined_at": "fixture"
            }))
            .unwrap(),
        );
        state.quarantine_loaded = true;
        let (done, ready) = channel();
        state.mutation_job = Some(Job::spawn("inert-trace-mutation", move |_, tx| {
            tx.send(Message {
                text: "fixture partial failure".into(),
                is_error: true,
            })
            .unwrap();
            done.send(()).unwrap();
        }));
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        state.poll_mutation_with(false, |_| panic!("refresh while holding"));
        assert!(!state.is_mutating() && state.refresh_deferred());
        assert!(matches!(state.scan, TraceScanState::Idle));
        assert!(
            state.entries.is_empty()
                && state.scanned_categories.is_empty()
                && state.quarantined.is_empty()
                && !state.quarantine_loaded
        );
        assert!(state.pending_action.is_none());
        assert!(
            state
                .mutation_message
                .as_ref()
                .is_some_and(|m| m.is_error && m.text == "fixture partial failure")
        );
        let mut refreshed = 0;
        state.poll_mutation_with(true, |s| {
            refreshed += 1;
            assert!(s.pending_action.is_none());
            s.refresh_pending = false;
        });
        state.poll_mutation_with(true, |_| panic!("refresh repeated"));
        assert_eq!(refreshed, 1);
        assert!(
            state
                .mutation_message
                .as_ref()
                .is_some_and(|m| m.is_error && m.text == "fixture partial failure")
        );
    }
}
