use std::{
    collections::{HashMap, HashSet},
    sync::atomic::Ordering,
};

use crate::core::{
    job::{self, Job},
    privacy::{self, CleanReport, DataTarget, TargetScan},
};

pub struct Message {
    pub text: String,
    pub is_error: bool,
}

#[derive(Clone)]
pub struct Progress {
    pub total: usize,
    pub done: usize,
    pub current: Option<String>,
    pub rescan: bool,
}

enum ScanEvent {
    Started { total: usize },
    TargetStarted { id: String },
    Scanned { id: String, scan: TargetScan },
    Finished { cancelled: bool },
}

enum CleanEvent {
    TargetStarted {
        id: String,
    },
    RescanStarted {
        total: usize,
    },
    RescanTargetStarted {
        id: String,
    },
    Scanned {
        id: String,
        scan: TargetScan,
    },
    Finished {
        report: CleanReport,
        cancelled: bool,
    },
}

pub struct PrivacyState {
    pub targets: Vec<DataTarget>,
    pub selected: HashSet<String>,
    pub scans: HashMap<String, TargetScan>,
    pub pending_clean: bool,
    pub confirm_ack: bool,
    pub last_report: Option<CleanReport>,
    pub message: Option<Message>,
    loaded: bool,
    scan_job: Option<Job<ScanEvent>>,
    scan_progress: Option<Progress>,
    clean_job: Option<Job<CleanEvent>>,
    clean_progress: Option<Progress>,
}

impl PrivacyState {
    pub fn new() -> Self {
        let targets = privacy::personal_targets();
        let selected = targets
            .iter()
            .filter(|target| target.default_enabled && target.supports_cleanup())
            .map(|target| target.id.clone())
            .collect();
        Self {
            targets,
            selected,
            scans: HashMap::new(),
            pending_clean: false,
            confirm_ack: false,
            last_report: None,
            message: None,
            loaded: false,
            scan_job: None,
            scan_progress: None,
            clean_job: None,
            clean_progress: None,
        }
    }

    pub fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.scan();
    }

    pub fn scan(&mut self) {
        if self.is_scanning() || self.is_cleaning() {
            return;
        }
        let targets = self.targets.clone();
        let total = targets.len();
        self.scans.clear();
        self.last_report = None;
        self.message = None;
        self.scan_progress = Some(Progress {
            total,
            done: 0,
            current: None,
            rescan: false,
        });
        self.scan_job = Some(Job::spawn("chipclean-privacy-scan", move |cancel, tx| {
            let _ = tx.send(ScanEvent::Started { total });
            for target in &targets {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let _ = tx.send(ScanEvent::TargetStarted {
                    id: target.id.clone(),
                });
                let scan = privacy::scan_target(target);
                if tx
                    .send(ScanEvent::Scanned {
                        id: target.id.clone(),
                        scan,
                    })
                    .is_err()
                {
                    return;
                }
            }
            let _ = tx.send(ScanEvent::Finished {
                cancelled: cancel.load(Ordering::Relaxed),
            });
        }));
    }

    pub fn poll_scan(&mut self) {
        let (events, disconnected) = job::drain(&self.scan_job);
        let mut finished = false;
        let mut cancelled = false;
        for event in events {
            match event {
                ScanEvent::Started { total } => {
                    if let Some(progress) = &mut self.scan_progress {
                        progress.total = total;
                    }
                }
                ScanEvent::TargetStarted { id } => {
                    if let Some(progress) = &mut self.scan_progress {
                        progress.current = Some(id);
                    }
                }
                ScanEvent::Scanned { id, scan } => {
                    self.scans.insert(id, scan);
                    if let Some(progress) = &mut self.scan_progress {
                        progress.done += 1;
                    }
                }
                ScanEvent::Finished {
                    cancelled: was_cancelled,
                } => {
                    cancelled = was_cancelled;
                    finished = true;
                }
            }
        }

        if !finished && !disconnected {
            return;
        }
        if let Some(mut job) = self.scan_job.take() {
            job.finish();
        }
        let progress = self.scan_progress.take();
        if !finished {
            self.message = Some(Message {
                text: "Проверка прервана: поток сканирования завершился неожиданно.".to_owned(),
                is_error: true,
            });
            return;
        }

        let errors: u64 = self.scans.values().map(|scan| scan.errors).sum();
        let done = self.scans.len();
        let total = progress.map(|progress| progress.total).unwrap_or(done);
        let text = if cancelled {
            format!("Проверка отменена: {done} из {total}.")
        } else if errors > 0 {
            format!("Проверка завершена; ошибок доступа: {errors}")
        } else {
            "Проверка завершена.".to_owned()
        };
        self.message = Some(Message {
            text,
            is_error: errors > 0,
        });
    }

    pub fn is_scanning(&self) -> bool {
        self.scan_job.is_some()
    }

    pub fn is_cleaning(&self) -> bool {
        self.clean_job.is_some()
    }

    pub fn scan_progress(&self) -> Option<Progress> {
        self.scan_progress.clone()
    }

    pub fn clean_progress(&self) -> Option<Progress> {
        self.clean_progress.clone()
    }

    pub fn cancel_scan(&mut self) {
        if let Some(job) = &self.scan_job {
            job.cancel();
        }
    }

    pub fn cancel_cleaning(&mut self) {
        if let Some(job) = &self.clean_job {
            job.cancel();
        }
    }

    pub fn toggle(&mut self, id: &str) {
        if self.is_scanning() || self.is_cleaning() {
            return;
        }
        if let Some(reason) = self
            .targets
            .iter()
            .find(|t| t.id == id)
            .and_then(DataTarget::read_only_reason)
        {
            self.message = Some(Message {
                text: reason.into(),
                is_error: false,
            });
            return;
        }
        if !self.selected.remove(id) {
            self.selected.insert(id.to_owned());
        }
    }

    pub fn is_selected(&self, target: &DataTarget) -> bool {
        self.selected.contains(&target.id)
    }

    pub fn selected_targets(&self) -> Vec<DataTarget> {
        self.targets
            .iter()
            .filter(|target| self.selected.contains(&target.id) && target.supports_cleanup())
            .cloned()
            .collect()
    }

    pub fn selected_stats(&self) -> (u64, u64, u64, u64) {
        let mut files = 0;
        let mut bytes = 0;
        let mut history = 0;
        let mut registry = 0;
        for target in self
            .targets
            .iter()
            .filter(|target| self.selected.contains(&target.id) && target.supports_cleanup())
        {
            if let Some(scan) = self.scans.get(&target.id) {
                files += scan.files;
                bytes += scan.bytes;
                history += scan.history;
                registry += scan.registry;
            }
        }
        (files, bytes, history, registry)
    }

    pub fn request_clean(&mut self) {
        if self.is_scanning() || self.is_cleaning() {
            return;
        }
        let unscanned = self
            .selected_targets()
            .iter()
            .filter(|target| !self.scans.contains_key(&target.id))
            .count();
        if unscanned > 0 {
            self.message = Some(Message {
                text: format!("Сначала проверьте выбранные разделы: без проверки {unscanned}."),
                is_error: true,
            });
            return;
        }
        let (files, bytes, history, registry) = self.selected_stats();
        if files == 0 && bytes == 0 && history == 0 && registry == 0 {
            self.message = Some(Message {
                text: "Выбранные разделы пусты.".to_owned(),
                is_error: false,
            });
            return;
        }
        self.pending_clean = true;
        self.confirm_ack = false;
    }

    pub fn cancel_clean(&mut self) {
        self.pending_clean = false;
        self.confirm_ack = false;
    }

    pub fn confirm_clean(&mut self) {
        if self.is_scanning() || self.is_cleaning() {
            return;
        }
        if !self.confirm_ack {
            self.message = Some(Message {
                text: "Подтвердите, что понимаете необратимость удаления.".to_owned(),
                is_error: true,
            });
            return;
        }
        self.pending_clean = false;
        self.confirm_ack = false;

        let targets = self.selected_targets();
        let total = targets.len();
        self.clean_progress = Some(Progress {
            total,
            done: 0,
            current: None,
            rescan: false,
        });
        self.clean_job = Some(Job::spawn("chipclean-privacy-clean", move |cancel, tx| {
            let mut report = CleanReport::default();
            let mut cleaned = Vec::new();
            for target in &targets {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let _ = tx.send(CleanEvent::TargetStarted {
                    id: target.id.clone(),
                });
                report.merge(privacy::clean_target(target));
                cleaned.push(target.clone());
            }
            if !cleaned.is_empty() {
                let _ = tx.send(CleanEvent::RescanStarted {
                    total: cleaned.len(),
                });
                for target in &cleaned {
                    let _ = tx.send(CleanEvent::RescanTargetStarted {
                        id: target.id.clone(),
                    });
                    let scan = privacy::scan_target(target);
                    if tx
                        .send(CleanEvent::Scanned {
                            id: target.id.clone(),
                            scan,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }
            let _ = tx.send(CleanEvent::Finished {
                report,
                cancelled: cancel.load(Ordering::Relaxed),
            });
        }));
    }

    pub fn poll_clean(&mut self) {
        let (events, disconnected) = job::drain(&self.clean_job);
        let mut finished = false;
        for event in events {
            match event {
                CleanEvent::TargetStarted { id } => {
                    if let Some(progress) = &mut self.clean_progress {
                        progress.current = Some(id);
                    }
                }
                CleanEvent::RescanStarted { total } => {
                    if let Some(progress) = &mut self.clean_progress {
                        progress.rescan = true;
                        progress.total = total;
                        progress.done = 0;
                        progress.current = None;
                    }
                }
                CleanEvent::RescanTargetStarted { id } => {
                    if let Some(progress) = &mut self.clean_progress {
                        progress.current = Some(id);
                    }
                }
                CleanEvent::Scanned { id, scan } => {
                    self.scans.insert(id, scan);
                    if let Some(progress) = &mut self.clean_progress {
                        progress.done += 1;
                    }
                }
                CleanEvent::Finished { report, cancelled } => {
                    self.last_report = Some(report);
                    self.clean_finished(cancelled);
                    finished = true;
                }
            }
        }

        if !finished && !disconnected {
            return;
        }
        if let Some(mut job) = self.clean_job.take() {
            job.finish();
        }
        self.clean_progress = None;
        if !finished {
            self.message = Some(Message {
                text: "Очистка прервана: поток завершился неожиданно.".to_owned(),
                is_error: true,
            });
        }
    }

    fn clean_finished(&mut self, cancelled: bool) {
        if let Some(progress) = &mut self.clean_progress {
            progress.done = progress.total;
        }
        let report = match &self.last_report {
            Some(report) => report,
            None => return,
        };
        let text = if report.errors.is_empty() {
            format!(
                "{}Удалено файлов: {} · записей реестра: {} · посещений: {}",
                if cancelled {
                    "Очистка отменена. "
                } else {
                    ""
                },
                report.files,
                report.registry,
                report.history
            )
        } else {
            format!(
                "Удалено файлов: {} · посещений: {}; ошибок: {}",
                report.files,
                report.history,
                report.errors.len()
            )
        };
        self.message = Some(Message {
            text,
            is_error: !report.errors.is_empty(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        privacy::{FileSpec, HistorySpec, RegSpec},
        registry_editor::EditorHive,
    };
    use std::{sync::mpsc, time::Duration};

    const WAIT: Duration = Duration::from_secs(10);

    fn target(id: &str) -> DataTarget {
        DataTarget {
            id: id.into(),
            title: id.into(),
            summary: String::new(),
            group: "Fixture".into(),
            warning: None,
            default_enabled: false,
            files: Vec::new(),
            history: Vec::new(),
            registry: Vec::new(),
            exclude_files: Vec::new(),
            exclude_registry: Vec::new(),
        }
    }

    fn fixture_state() -> PrivacyState {
        let mut files = target("files");
        files.files.push(FileSpec {
            pattern: "never-opened-fixture-file".into(),
            masks: None,
            recurse: false,
        });
        let mut history = target("history");
        history.history.push(HistorySpec {
            pattern: "never-opened-fixture-db".into(),
        });
        let mut registry = target("registry");
        registry.registry.push(RegSpec {
            hive: EditorHive::Hkcu,
            path: "NeverOpenedFixture".into(),
            value: None,
            recurse: false,
            remove_self: false,
        });
        // Construct the state directly: no scan_target, no real paths, no registry.
        PrivacyState {
            targets: vec![files, history, registry],
            selected: HashSet::new(),
            scans: HashMap::new(),
            pending_clean: false,
            confirm_ack: false,
            last_report: None,
            message: None,
            loaded: true,
            scan_job: None,
            scan_progress: None,
            clean_job: None,
            clean_progress: None,
        }
    }

    #[test]
    fn read_only_results_cannot_enter_action_totals_even_if_selected() {
        let mut state = fixture_state();
        state.scans.insert(
            "files".into(),
            TargetScan {
                files: 1,
                bytes: 42,
                ..Default::default()
            },
        );
        state.scans.insert(
            "history".into(),
            TargetScan {
                history: 9,
                bytes: 500,
                ..Default::default()
            },
        );
        state.scans.insert(
            "registry".into(),
            TargetScan {
                registry: 12,
                ..Default::default()
            },
        );

        // A click on a read-only row may explain the policy but never select it.
        for id in ["history", "registry"] {
            state.toggle(id);
            assert!(!state.selected.contains(id));
            assert!(
                state
                    .message
                    .as_ref()
                    .is_some_and(|message| !message.text.is_empty())
            );
        }
        state.toggle("files");
        // Even a manually injected selection cannot enter the action summary.
        state.selected.extend(["history".into(), "registry".into()]);
        let selected = state.selected_targets();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id, "files");
        assert_eq!(state.selected_stats(), (1, 42, 0, 0));
        assert_eq!(state.scans["history"].history, 9);
        assert_eq!(state.scans["registry"].registry, 12);
    }

    #[test]
    fn partial_scan_progress_and_cooperative_cancellation_keep_observed_results() {
        let mut state = fixture_state();
        state.scan_progress = Some(Progress {
            total: 0,
            done: 0,
            current: None,
            rescan: false,
        });
        let (ready, wait_ready) = mpsc::channel();
        let (release, wait_release) = mpsc::channel();
        let (done, wait_done) = mpsc::channel();

        state.scan_job = Some(Job::spawn("fixture-privacy-cancel", move |cancel, tx| {
            tx.send(ScanEvent::Started { total: 3 }).unwrap();
            tx.send(ScanEvent::TargetStarted {
                id: "history".into(),
            })
            .unwrap();
            tx.send(ScanEvent::Scanned {
                id: "history".into(),
                scan: TargetScan {
                    history: 9,
                    ..Default::default()
                },
            })
            .unwrap();
            ready.send(()).unwrap();
            if wait_release.recv_timeout(WAIT).is_ok() {
                tx.send(ScanEvent::Finished {
                    cancelled: cancel.load(Ordering::Relaxed),
                })
                .unwrap();
            }
            drop(tx);
            done.send(()).unwrap();
        }));

        wait_ready
            .recv_timeout(WAIT)
            .expect("fixture did not deliver progress");
        state.poll_scan();
        let progress = state
            .scan_progress()
            .expect("scan must remain active before the terminal event");
        assert_eq!((progress.done, progress.total), (1, 3));
        assert_eq!(progress.current.as_deref(), Some("history"));
        assert!(!progress.rescan);
        assert!(state.is_scanning());
        assert_eq!(state.scans["history"].history, 9);
        // Selection changes are blocked while a scan owns the plan.
        state.toggle("files");
        assert!(state.selected.is_empty());

        state.cancel_scan();
        release.send(()).unwrap();
        wait_done
            .recv_timeout(WAIT)
            .expect("fixture did not finish");
        state.poll_scan();
        assert!(!state.is_scanning());
        assert!(state.scan_progress().is_none());
        assert_eq!(state.scans.len(), 1);
        assert_eq!(state.scans["history"].history, 9);
        let message = state.message.as_ref().unwrap();
        assert!(message.text.contains('1') && message.text.contains('3'));
    }

    #[test]
    fn disconnected_worker_after_partial_result_is_not_a_completed_scan() {
        let mut state = fixture_state();
        state.scan_progress = Some(Progress {
            total: 3,
            done: 0,
            current: None,
            rescan: false,
        });
        let (done, wait_done) = mpsc::channel();
        state.scan_job = Some(Job::spawn(
            "fixture-privacy-disconnect",
            move |_cancel, tx| {
                tx.send(ScanEvent::Scanned {
                    id: "registry".into(),
                    scan: TargetScan {
                        registry: 12,
                        ..Default::default()
                    },
                })
                .unwrap();
                // The producer exits without the required terminal event.
                drop(tx);
                done.send(()).unwrap();
            },
        ));

        wait_done
            .recv_timeout(WAIT)
            .expect("fixture did not disconnect");
        state.poll_scan();
        assert!(!state.is_scanning());
        assert!(state.scan_progress().is_none());
        assert_eq!(state.scans.len(), 1);
        assert_eq!(state.scans["registry"].registry, 12);
        assert!(
            state
                .message
                .as_ref()
                .is_some_and(|message| message.is_error)
        );
    }

    #[test]
    fn terminal_scan_failures_do_not_masquerade_as_empty_success() {
        for errors in [0, 4] {
            let mut state = fixture_state();
            state.scan_progress = Some(Progress {
                total: 1,
                done: 0,
                current: None,
                rescan: false,
            });
            let (done, wait_done) = mpsc::channel();
            state.scan_job = Some(Job::spawn("fixture-privacy-result", move |_cancel, tx| {
                tx.send(ScanEvent::Scanned {
                    id: "history".into(),
                    scan: TargetScan {
                        errors,
                        ..Default::default()
                    },
                })
                .unwrap();
                tx.send(ScanEvent::Finished { cancelled: false }).unwrap();
                drop(tx);
                done.send(()).unwrap();
            }));

            wait_done
                .recv_timeout(WAIT)
                .expect("fixture did not finish");
            state.poll_scan();
            assert!(!state.is_scanning());
            assert!(state.scan_progress().is_none());
            assert_eq!(state.scans["history"].errors, errors);
            assert_eq!(state.message.as_ref().unwrap().is_error, errors > 0);
        }
    }
}
