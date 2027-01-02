use std::{collections::HashMap, sync::atomic::Ordering};

use crate::core::{
    job::{self, Job},
    privacy::{self, DataTarget, TargetScan},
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
}

enum ScanEvent {
    Started { total: usize },
    TargetStarted { id: String },
    Scanned { id: String, scan: TargetScan },
    Finished { cancelled: bool },
}

pub struct PrivacyState {
    pub targets: Vec<DataTarget>,
    pub scans: HashMap<String, TargetScan>,
    pub message: Option<Message>,
    scan_job: Option<Job<ScanEvent>>,
    scan_progress: Option<Progress>,
}
impl PrivacyState {
    pub fn new() -> Self {
        Self {
            targets: privacy::personal_targets(),
            scans: HashMap::new(),
            message: None,
            scan_job: None,
            scan_progress: None,
        }
    }
    pub fn scan(&mut self) {
        if self.is_scanning() {
            return;
        }
        if crate::win::unelevated::verify_current_interactive_actor().is_err() {
            self.scans.clear();
            self.message = Some(Message {
                text: crate::i18n::tr(
                    "Не удалось подтвердить пользователя Windows. Проверка не началась.",
                    "The Windows user could not be verified. No scan started.",
                )
                .into(),
                is_error: true,
            });
            return;
        }
        let targets = self.targets.clone();
        let total = targets.len();
        self.scans.clear();
        self.message = None;
        self.scan_progress = Some(Progress {
            total,
            done: 0,
            current: None,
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
                if crate::win::unelevated::verify_current_interactive_actor().is_err() {
                    return;
                }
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

    pub fn scan_progress(&self) -> Option<Progress> {
        self.scan_progress.clone()
    }

    pub fn cancel_scan(&mut self) {
        if let Some(job) = &self.scan_job {
            job.cancel();
        }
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
            scans: HashMap::new(),
            message: None,
            scan_job: None,
            scan_progress: None,
        }
    }

    #[test]
    fn read_only_results_cannot_authorize_even_file_only_catalogue_entry() {
        let mut state = fixture_state();
        for (index, target) in state.targets.iter().enumerate() {
            state.scans.insert(
                target.id.clone(),
                TargetScan {
                    files: 1,
                    bytes: 42,
                    history: index as u64,
                    ..Default::default()
                },
            );
            assert!(target.read_only_reason().is_some());
            // No selection or confirmation exists in the state. Even a direct call with
            // a real catalogue entry refuses; successful scan data is never authority.
            let report = privacy::clean_target(target);
            assert_eq!(report.files, 0);
            assert_eq!(report.bytes, 0);
            assert!(!report.errors.is_empty());
        }
        assert_eq!(state.scans.len(), 3);
    }

    #[test]
    fn partial_scan_progress_and_cooperative_cancellation_keep_observed_results() {
        let mut state = fixture_state();
        state.scan_progress = Some(Progress {
            total: 0,
            done: 0,
            current: None,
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
        assert!(state.is_scanning());
        assert_eq!(state.scans["history"].history, 9);
        // The entire administrative model is read-only throughout the worker.
        assert!(
            state
                .targets
                .iter()
                .all(|target| target.read_only_reason().is_some())
        );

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
