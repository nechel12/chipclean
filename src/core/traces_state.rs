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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceAction {
    Quarantine,
    Delete,
}

enum TraceMutationEvent {
    Done { text: String, is_error: bool },
}

pub struct TracesState {
    pub categories: Vec<TraceCategory>,
    pub selected: BTreeSet<TraceCategoryId>,
    pub scanned_categories: BTreeSet<TraceCategoryId>,
    pub entries: Vec<TraceEntry>,
    pub selected_rows: BTreeSet<usize>,
    pub quarantined: Vec<QuarantinedTrace>,
    pub scan: TraceScanState,
    pub pending_action: Option<TraceAction>,
    pub confirm_ack: bool,
    pub message: Option<Message>,
    pub mutation_message: Option<Message>,
    refresh_pending: bool,
    pub focus_program: Option<String>,
    loaded: bool,
    mutations_enabled: bool,
    cancel: Arc<AtomicBool>,
    rx: Option<Receiver<TraceScanEvent>>,
    handle: Option<JoinHandle<()>>,
    mutation_job: Option<Job<TraceMutationEvent>>,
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
            selected_rows: BTreeSet::new(),
            quarantined: Vec::new(),
            scan: TraceScanState::Idle,
            pending_action: None,
            confirm_ack: false,
            message: None,
            mutation_message: None,
            refresh_pending: false,
            focus_program: None,
            loaded: false,
            mutations_enabled: !crate::win::elevation::is_elevated(),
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
        self.selected_rows.clear();
        self.scanned_categories = self.selected.clone();
        self.pending_action = None;
        self.confirm_ack = false;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.scan = TraceScanState::Scanning {
            total: self.selected.len(),
            done: 0,
            current: None,
            started: Instant::now(),
        };

        match traces::load_quarantine() {
            Ok(store) => self.quarantined = store.entries,
            Err(err) => {
                self.message = Some(Message {
                    text: format!("Не удалось загрузить карантин: {err}"),
                    is_error: true,
                });
            }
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
        if self.is_scanning() {
            self.cancel.store(true, Ordering::Relaxed);
            self.scan = TraceScanState::Idle;
            self.rx = None;
            self.handle = None;
        }
        self.cancel_action();
        self.start_scan();
    }

    /// The user explicitly initiates an independent scan outside the diagnostic context.
    pub fn start_independent_scan(&mut self) {
        if self.is_scanning() || self.is_mutating() {
            return;
        }
        self.focus_program = None;
        self.entries.clear();
        self.selected_rows.clear();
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

    pub fn mutations_enabled(&self) -> bool {
        self.mutations_enabled
    }

    pub fn can_process(&self) -> bool {
        self.mutations_enabled()
            && !self.refresh_pending
            && self.focus_program.is_none()
            && matches!(
                self.scan,
                TraceScanState::Done {
                    cancelled: false,
                    ..
                }
            )
            && !self.is_mutating()
            && self.selected == self.scanned_categories
            && !self.selected_entries().is_empty()
    }

    pub fn selected_entries(&self) -> Vec<TraceEntry> {
        self.selected_rows
            .iter()
            .filter_map(|index| self.entries.get(*index))
            .filter(|entry| self.selected.contains(&entry.category))
            .cloned()
            .collect()
    }

    pub fn needs_ack(&self, action: TraceAction) -> bool {
        match action {
            TraceAction::Delete => true,
            TraceAction::Quarantine => self.selected_entries().iter().any(|entry| {
                matches!(
                    entry.category,
                    TraceCategoryId::OrphanedFolders | TraceCategoryId::DeepLeftovers
                )
            }),
        }
    }

    pub fn request_action(&mut self, action: TraceAction) -> bool {
        if !self.can_process() {
            return false;
        }

        self.pending_action = Some(action);
        self.confirm_ack = false;
        true
    }

    pub fn cancel_action(&mut self) {
        self.pending_action = None;
        self.confirm_ack = false;
    }

    pub fn confirm_action(&mut self) {
        let Some(action) = self.pending_action else {
            return;
        };
        if !self.can_process() {
            self.cancel_action();
            return;
        }

        let entries = self.selected_entries();
        if entries.is_empty() {
            self.cancel_action();
            return;
        }
        if self.needs_ack(action) && !self.confirm_ack {
            self.message = Some(Message {
                text: "Подтвердите выбранное действие.".to_owned(),
                is_error: true,
            });
            return;
        }

        self.pending_action = None;
        self.confirm_ack = false;
        self.mutation_message = None;
        self.mutation_job = Some(Job::spawn(
            "chipclean-traces-mutation",
            move |_cancel, tx| {
                let (text, is_error) = match action {
                    TraceAction::Quarantine => match traces::quarantine_entries(&entries) {
                        Ok(count) => (format!("Перемещено в карантин: {count}"), false),
                        Err(err) => (format!("Не удалось переместить в карантин: {err}"), true),
                    },
                    TraceAction::Delete => {
                        let outcome = traces::delete_entries(&entries);
                        let mut text = format!("Удалено безвозвратно: {}", outcome.deleted);
                        if !outcome.errors.is_empty() {
                            text.push_str(&format!(" · ошибок: {}", outcome.errors.len()));
                        }
                        (text, !outcome.errors.is_empty())
                    }
                };
                let _ = tx.send(TraceMutationEvent::Done { text, is_error });
            },
        ));
    }

    pub fn restore(&mut self, index: usize) {
        if !self.mutations_enabled()
            || self.refresh_pending
            || self.focus_program.is_some()
            || self.is_mutating()
        {
            return;
        }
        let Some(entry) = self.quarantined.get(index).cloned() else {
            return;
        };

        self.mutation_message = None;
        self.mutation_job = Some(Job::spawn(
            "chipclean-traces-restore",
            move |_cancel, tx| {
                let (text, is_error) = match traces::restore_quarantined(&entry) {
                    Ok(()) => ("Объект возвращён на место.".to_owned(), false),
                    Err(err) => (format!("Не удалось вернуть объект: {err}"), true),
                };
                let _ = tx.send(TraceMutationEvent::Done { text, is_error });
            },
        ));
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
            match event {
                TraceMutationEvent::Done { text, is_error } => {
                    self.mutation_message = Some(Message { text, is_error });
                }
            }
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
        self.selected_rows.clear();
        self.scanned_categories.clear();
        self.quarantined.clear();
        self.cancel_action();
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
                Ok(TraceScanEvent::CategoryFinished { entries, error, .. }) => {
                    if !self.refresh_pending {
                        self.entries.extend(entries);
                    }
                    if let TraceScanState::Scanning { done, .. } = &mut self.scan {
                        *done += 1;
                    }
                    if let Some(error) = error {
                        self.message = Some(Message {
                            text: error,
                            is_error: true,
                        });
                    }
                }
                Ok(TraceScanEvent::Finished {
                    total,
                    elapsed,
                    cancelled,
                }) => {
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
    #[test]
    fn diagnostic_and_cancelled_scans_cannot_mutate() {
        let mut state = TracesState::new();
        state.mutations_enabled = true;
        state.scanned_categories = state.selected.clone();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("example.lnk");
        std::fs::write(&path, b"fixture").unwrap();
        let stamp = crate::core::path_guard::GuardedPath::observe(&path)
            .unwrap()
            .stamp()
            .unwrap();
        let sample = TraceEntry {
            category: TraceCategoryId::BrokenShortcuts,
            title: "Test shortcut".to_owned(),
            detail: String::new(),
            path,
            stamp,
            kind: traces::TraceKind::Shortcut {
                target: "missing.exe".into(),
            },
        };
        state.entries.extend([sample.clone(), sample]);
        state.scan = TraceScanState::Done {
            findings: 2,
            elapsed: Duration::ZERO,
            cancelled: false,
        };
        assert!(!state.can_process()); // Nothing is selected by default.
        state.selected_rows.insert(0);
        assert!(state.can_process());
        assert_eq!(state.selected_entries().len(), 1);
        state.focus_program = Some("Example".to_owned());
        state.scan = TraceScanState::Done {
            findings: 1,
            elapsed: Duration::ZERO,
            cancelled: false,
        };
        assert!(!state.can_process());
        state.focus_program = None;
        state.scan = TraceScanState::Done {
            findings: 1,
            elapsed: Duration::ZERO,
            cancelled: true,
        };
        assert!(!state.can_process());
    }
    #[test]
    fn trace_mutation_consumes_old_plan_and_defers_refresh_until_stay_open() {
        use std::{path::PathBuf, sync::mpsc::channel};
        let mut state = TracesState::new();
        state.mutations_enabled = true;
        state.scanned_categories = state.selected.clone();
        state.selected_rows.insert(0);
        state.pending_action = Some(TraceAction::Delete);
        state.confirm_ack = true;
        state.scan = TraceScanState::Done {
            findings: 1,
            elapsed: Duration::ZERO,
            cancelled: false,
        };
        // Temporary fixture only. Mutation events and refreshes are synthetic.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old-fixture.lnk");
        std::fs::write(&path, b"fixture").unwrap();
        let stamp = crate::core::path_guard::GuardedPath::observe(&path)
            .unwrap()
            .stamp()
            .unwrap();
        state.entries.push(TraceEntry {
            category: TraceCategoryId::BrokenShortcuts,
            title: "fixture".into(),
            detail: "".into(),
            path,
            stamp,
            kind: traces::TraceKind::Shortcut {
                target: PathBuf::from("fixture-missing.exe"),
            },
        });
        assert!(state.can_process());
        state.quarantined.push(
            serde_json::from_value(serde_json::json!({
                "category": "BrokenShortcuts", "title": "fixture", "detail": "",
                "original_path": "fixture-old.lnk", "stored_path": "fixture-stored.lnk",
                "quarantined_at": "fixture"
            }))
            .unwrap(),
        );
        let (done, ready) = channel();
        state.mutation_job = Some(Job::spawn("inert-trace-mutation", move |_, tx| {
            tx.send(TraceMutationEvent::Done {
                text: "fixture partial failure".into(),
                is_error: true,
            })
            .unwrap();
            done.send(()).unwrap();
        }));
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        state.poll_mutation_with(false, |_| panic!("refresh while holding"));
        assert!(!state.is_mutating() && !state.can_process() && state.refresh_deferred());
        assert!(matches!(state.scan, TraceScanState::Idle));
        assert!(
            state.entries.is_empty()
                && state.selected_rows.is_empty()
                && state.scanned_categories.is_empty()
                && state.quarantined.is_empty()
        );
        assert!(state.pending_action.is_none() && !state.confirm_ack);
        assert!(
            state
                .mutation_message
                .as_ref()
                .is_some_and(|m| m.is_error && m.text == "fixture partial failure")
        );
        let mut refreshed = 0;
        state.poll_mutation_with(true, |s| {
            refreshed += 1;
            assert!(!s.can_process());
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
