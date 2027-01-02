use std::{
    collections::BTreeSet,
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, TryRecvError, unbounded};

use crate::config;

use super::{
    registry::{
        self, RegistryCategory, RegistryCategoryId, RegistryCleanEvent, RegistryFinding,
        RegistryScanEvent,
    },
    registry_policy::Actor,
    rollback,
};

#[derive(Debug, Default)]
pub enum RegistryScanState {
    #[default]
    Idle,
    Scanning {
        total: usize,
        done: usize,
        current: Option<RegistryCategoryId>,
        started: Instant,
    },
    Done {
        findings: usize,
        elapsed: Duration,
        cancelled: bool,
    },
    Failed(String),
}

#[derive(Debug, Default)]
pub enum RegistryCleanState {
    #[default]
    Idle,
    Cleaning {
        total: usize,
        done: usize,
        deleted: usize,
        errors: usize,
        current: String,
        backup_dir: Option<PathBuf>,
        started: Instant,
    },
    Done {
        deleted: usize,
        errors: usize,
        elapsed: Duration,
        cancelled: bool,
        backup_dir: PathBuf,
        receipt: registry::UndoReceipt,
    },
    Failed(String),
}

pub struct RegistryState {
    pub categories: Vec<RegistryCategory>,
    pub selected: BTreeSet<RegistryCategoryId>,
    pub scanned_categories: BTreeSet<RegistryCategoryId>,
    finished_categories: BTreeSet<RegistryCategoryId>,
    pub findings: Vec<RegistryFinding>,
    ignored: BTreeSet<String>,
    pub scan: RegistryScanState,
    pub clean: RegistryCleanState,
    pub pending_confirmation: bool,
    pub(crate) scan_actor: Option<Actor>,
    pending_plan: Option<registry::CleanupPlan>,
    pub confirm_ack: bool,
    pub undo_status: Option<String>,
    undo_rx: Option<Receiver<Result<(usize, usize), String>>>,
    undo_handle: Option<JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
    rx: Option<Receiver<RegistryScanEvent>>,
    handle: Option<JoinHandle<()>>,
    clean_cancel: Arc<AtomicBool>,
    clean_rx: Option<Receiver<RegistryCleanEvent>>,
    clean_handle: Option<JoinHandle<()>>,
}

impl RegistryState {
    pub fn new() -> Self {
        Self::with_ignored(load_ignored())
    }

    pub(crate) fn with_ignored(ignored: BTreeSet<String>) -> Self {
        let categories = registry::catalog();
        let selected = categories
            .iter()
            .filter(|category| category.default_enabled)
            .map(|category| category.id)
            .collect();

        Self {
            categories,
            selected,
            scanned_categories: BTreeSet::new(),
            finished_categories: BTreeSet::new(),
            findings: Vec::new(),
            ignored,
            scan: RegistryScanState::Idle,
            clean: RegistryCleanState::Idle,
            pending_confirmation: false,
            scan_actor: None,
            pending_plan: None,
            confirm_ack: false,
            undo_status: None,
            undo_rx: None,
            undo_handle: None,
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            handle: None,
            clean_cancel: Arc::new(AtomicBool::new(false)),
            clean_rx: None,
            clean_handle: None,
        }
    }

    pub fn start_scan(&mut self) {
        if self.is_scanning() || self.is_cleaning() || self.is_undoing() || self.selected.is_empty()
        {
            return;
        }

        self.findings.clear();
        self.scan_actor = None;
        self.pending_plan = None;
        self.scanned_categories = self.selected.clone();
        self.finished_categories.clear();
        self.undo_status = None;
        self.pending_confirmation = false;
        self.confirm_ack = false;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.scan = RegistryScanState::Scanning {
            total: self.selected.len(),
            done: 0,
            current: None,
            started: Instant::now(),
        };

        let categories: Vec<_> = self.selected.iter().copied().collect();
        let (tx, rx) = unbounded();
        self.rx = Some(rx);
        self.handle = Some(registry::spawn_scan(
            categories,
            Arc::clone(&self.cancel),
            tx,
        ));
    }

    pub fn cancel_scan(&mut self) {
        if self.is_scanning() {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn is_scanning(&self) -> bool {
        matches!(self.scan, RegistryScanState::Scanning { .. })
    }

    pub fn scan_progress(&self) -> (usize, usize, Option<RegistryCategoryId>) {
        match &self.scan {
            RegistryScanState::Scanning {
                total,
                done,
                current,
                ..
            } => (*done, *total, *current),
            _ => (0, 0, None),
        }
    }

    pub fn scan_matches_selection(&self) -> bool {
        !self.scanned_categories.is_empty()
            && self.selected == self.scanned_categories
            && matches!(
                self.scan,
                RegistryScanState::Done {
                    cancelled: false,
                    ..
                }
            )
    }

    pub fn can_clean(&self) -> bool {
        !self.is_scanning()
            && !self.is_cleaning()
            && self
                .findings
                .iter()
                .any(|finding| finding.cleanup_selected())
            && self
                .findings
                .iter()
                .filter(|f| f.selected && !f.ignored)
                .all(|f| registry::selection_issue(self.scan_actor.as_ref(), f).is_none())
            && self.scan_matches_selection()
    }

    pub fn selected_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|finding| {
                finding.cleanup_selected()
                    && registry::selection_issue(self.scan_actor.as_ref(), finding).is_none()
            })
            .count()
    }

    pub fn ignored_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.ignored)
            .count()
    }

    pub fn set_all_selected(&mut self, selected: bool) {
        for finding in &mut self.findings {
            if !finding.ignored
                && registry::selection_issue(self.scan_actor.as_ref(), finding).is_none()
            {
                finding.selected = selected;
            }
        }
    }

    pub fn toggle_ignore(&mut self, index: usize) {
        let Some(finding) = self.findings.get_mut(index) else {
            return;
        };
        finding.ignored = !finding.ignored;
        finding.selected = !finding.ignored
            && registry::selection_issue(self.scan_actor.as_ref(), finding).is_none();
        let identity = finding.identity();
        if finding.ignored {
            self.ignored.insert(identity);
        } else {
            self.ignored.remove(&identity);
        }
        if let Err(err) = save_ignored(&self.ignored) {
            tracing::warn!(%err, "failed to save registry ignore list");
        }
    }

    pub fn reset_ignored(&mut self) {
        self.ignored.clear();
        for finding in &mut self.findings {
            finding.ignored = false;
            finding.selected =
                registry::selection_issue(self.scan_actor.as_ref(), finding).is_none();
        }
        if let Err(err) = save_ignored(&self.ignored) {
            tracing::warn!(%err, "failed to save registry ignore list");
        }
    }

    pub fn is_cleaning(&self) -> bool {
        matches!(self.clean, RegistryCleanState::Cleaning { .. })
    }

    pub fn is_undoing(&self) -> bool {
        self.undo_rx.is_some()
    }

    pub fn start_undo(&mut self) {
        if self.is_scanning() || self.is_cleaning() || self.is_undoing() {
            return;
        }
        let Some((dir, receipt)) = (match &self.clean {
            RegistryCleanState::Done {
                backup_dir,
                receipt,
                deleted,
                ..
            } if *deleted > 0 => Some((backup_dir.clone(), receipt.clone())),
            _ => None,
        }) else {
            return;
        };
        if let Err(err) = receipt.verify_current() {
            self.undo_status = Some(err.to_string());
            return;
        }
        self.undo_status = Some("Откат очистки реестра…".to_owned());
        let (tx, rx) = unbounded();
        self.undo_rx = Some(rx);
        self.undo_handle = Some(
            std::thread::Builder::new()
                .name("chipclean-registry-undo".to_owned())
                .spawn(move || {
                    let result = rollback::restore_backup_directory(&dir, &receipt)
                        .map_err(|err| err.to_string());
                    let _ = tx.send(result);
                })
                .expect("не удалось создать поток отката реестра"),
        );
    }

    pub fn poll_undo(&mut self) {
        let Some(rx) = self.undo_rx.take() else {
            return;
        };
        let mut terminal = false;
        match rx.try_recv() {
            Ok(Ok((restored, errors))) => {
                self.undo_status = Some(format!(
                    "Откат завершён: восстановлено файлов {restored}, ошибок {errors}."
                ));
                terminal = true;
            }
            Ok(Err(err)) => {
                self.undo_status = Some(format!("Откат не удался: {err}"));
                terminal = true;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.undo_status = Some("Поток отката завершился неожиданно.".to_owned());
                terminal = true;
            }
        }
        if terminal {
            if let Some(handle) = self.undo_handle.take() {
                let _ = handle.join();
            }
        } else {
            self.undo_rx = Some(rx);
        }
    }

    pub fn request_cleanup(&mut self) -> bool {
        if !self.can_clean() {
            return false;
        }

        let Some(actor) = self.scan_actor.as_ref() else {
            return false;
        };
        let rows = self
            .findings
            .iter()
            .filter(|f| f.selected && !f.ignored)
            .cloned()
            .collect();
        let plan = registry::CleanupPlan::bind(actor, rows).and_then(|plan| {
            plan.recheck()?;
            Ok(plan)
        });
        match plan {
            Ok(plan) => self.pending_plan = Some(plan),
            Err(err) => {
                self.pending_plan = None;
                self.scan_actor = None;
                self.clean = RegistryCleanState::Failed(err.to_string());
                return false;
            }
        }
        self.pending_confirmation = true;
        self.confirm_ack = false;
        true
    }

    pub(crate) fn confirmation_rows(&self) -> &[RegistryFinding] {
        self.pending_plan
            .as_ref()
            .map_or(&[], registry::CleanupPlan::selected)
    }

    pub fn cancel_confirmation(&mut self) {
        self.pending_plan = None;
        self.pending_confirmation = false;
        self.confirm_ack = false;
    }

    pub fn start_clean(&mut self) -> Result<(), String> {
        if self.is_undoing() {
            return Err("Дождитесь завершения отката.".to_owned());
        }
        if !self.can_clean() {
            return Err("Сначала завершите проверку выбранных разделов.".to_owned());
        }
        if !self.confirm_ack {
            return Err("Подтвердите изменение реестра.".to_owned());
        }

        let plan = self
            .pending_plan
            .take()
            .ok_or("Откройте подтверждение заново.")?;
        let same_targets = plan
            .selected()
            .iter()
            .eq(self.findings.iter().filter(|f| f.selected && !f.ignored));
        let total = plan.selected().len();
        let was_presented = self.pending_confirmation;
        self.cancel_confirmation();
        if !was_presented || !same_targets {
            return Err(crate::i18n::tr(
                "Список записей изменился. Подтвердите новый список.",
                "The selected values changed. Review the new list.",
            )
            .to_owned());
        }
        if let Err(err) = plan.recheck() {
            self.scan_actor = None;
            return Err(err.to_string());
        }
        self.undo_status = None;
        self.clean_cancel = Arc::new(AtomicBool::new(false));
        self.clean = RegistryCleanState::Cleaning {
            total,
            done: 0,
            deleted: 0,
            errors: 0,
            current: String::new(),
            backup_dir: None,
            started: Instant::now(),
        };

        let (tx, rx) = unbounded();
        self.clean_rx = Some(rx);
        self.clean_handle = Some(registry::spawn_clean(
            plan,
            Arc::clone(&self.clean_cancel),
            tx,
        ));

        Ok(())
    }

    pub fn cancel_clean(&mut self) {
        if self.is_cleaning() {
            self.clean_cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn poll_scan(&mut self) {
        let Some(rx) = self.rx.take() else {
            return;
        };

        let mut terminal = false;

        loop {
            match rx.try_recv() {
                Ok(RegistryScanEvent::Started { total, actor }) => {
                    self.scan_actor = actor;
                    if let RegistryScanState::Scanning {
                        total: current_total,
                        ..
                    } = &mut self.scan
                    {
                        *current_total = total;
                    }
                }
                Ok(RegistryScanEvent::CategoryStarted { id }) => {
                    if let RegistryScanState::Scanning { current, .. } = &mut self.scan {
                        *current = Some(id);
                    }
                }
                Ok(RegistryScanEvent::CategoryFinished { findings }) => {
                    let mut findings = findings;
                    for finding in &mut findings {
                        finding.ignored = self.ignored.contains(&finding.identity());
                        finding.selected = !finding.ignored
                            && registry::selection_issue(self.scan_actor.as_ref(), finding)
                                .is_none();
                    }
                    self.findings.extend(findings);
                    if let RegistryScanState::Scanning { done, current, .. } = &mut self.scan
                        && let Some(id) = current.take()
                    {
                        self.finished_categories.insert(id);
                        *done = self.finished_categories.len();
                    }
                }
                Ok(RegistryScanEvent::Finished {
                    actor,
                    total_findings,
                    elapsed,
                    cancelled,
                }) => {
                    if self.scan_actor != actor {
                        self.scan_actor = None;
                        for f in &mut self.findings {
                            f.selected = false;
                        }
                    }
                    let complete = matches!(self.scan, RegistryScanState::Scanning { total, done, .. }
                        if done == total && total == self.scanned_categories.len())
                        && self.finished_categories == self.scanned_categories
                        && total_findings == self.findings.len();
                    self.scan = if !cancelled && !complete {
                        RegistryScanState::Failed(
                            crate::i18n::tr(
                                "Проверка завершилась без полного отчёта. Повторите проверку.",
                                "The scan ended without a complete report. Scan again.",
                            )
                            .into(),
                        )
                    } else {
                        RegistryScanState::Done {
                            findings: total_findings,
                            elapsed,
                            cancelled,
                        }
                    };
                    terminal = true;
                    break;
                }
                Ok(RegistryScanEvent::Failed(message)) => {
                    self.scan = RegistryScanState::Failed(message);
                    terminal = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.scan =
                        RegistryScanState::Failed("Поток проверки реестра завершился".to_owned());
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
        } else {
            self.rx = Some(rx);
        }
    }

    pub fn poll_clean(&mut self) {
        let Some(rx) = self.clean_rx.take() else {
            return;
        };

        let mut terminal = false;

        loop {
            match rx.try_recv() {
                Ok(RegistryCleanEvent::Started { total }) => {
                    if let RegistryCleanState::Cleaning {
                        total: current_total,
                        ..
                    } = &mut self.clean
                    {
                        *current_total = total;
                    }
                }
                Ok(RegistryCleanEvent::BackupCreated { dir }) => {
                    if let RegistryCleanState::Cleaning { backup_dir, .. } = &mut self.clean {
                        *backup_dir = Some(dir);
                    }
                }
                Ok(RegistryCleanEvent::Progress {
                    done,
                    total,
                    deleted,
                    errors,
                    current,
                    backup_dir,
                }) => {
                    if let RegistryCleanState::Cleaning {
                        done: current_done,
                        total: current_total,
                        deleted: current_deleted,
                        errors: current_errors,
                        current: current_text,
                        backup_dir: current_backup,
                        ..
                    } = &mut self.clean
                    {
                        *current_done = done;
                        *current_total = total;
                        *current_deleted = deleted;
                        *current_errors = errors;
                        *current_text = current;
                        *current_backup = Some(backup_dir);
                    }
                }
                Ok(RegistryCleanEvent::Finished {
                    deleted,
                    errors,
                    elapsed,
                    cancelled,
                    backup_dir,
                    receipt,
                }) => {
                    self.clean = RegistryCleanState::Done {
                        deleted,
                        errors,
                        elapsed,
                        cancelled,
                        backup_dir,
                        receipt,
                    };
                    self.findings.clear();
                    self.scanned_categories.clear();
                    self.scan = RegistryScanState::Idle;
                    terminal = true;
                    break;
                }
                Ok(RegistryCleanEvent::Failed(message)) => {
                    self.clean = RegistryCleanState::Failed(message);
                    self.findings.clear();
                    self.scanned_categories.clear();
                    self.scan = RegistryScanState::Idle;
                    terminal = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.clean =
                        RegistryCleanState::Failed("Поток очистки реестра завершился".to_owned());
                    self.findings.clear();
                    self.scanned_categories.clear();
                    self.scan = RegistryScanState::Idle;
                    terminal = true;
                    break;
                }
            }
        }

        if terminal {
            self.clean_rx = None;
            if let Some(handle) = self.clean_handle.take() {
                let _ = handle.join();
            }
        } else {
            self.clean_rx = Some(rx);
        }
    }
}

fn load_ignored() -> BTreeSet<String> {
    let Ok(raw) = fs::read_to_string(config::registry_ignore_path()) else {
        return BTreeSet::new();
    };
    serde_json::from_str::<Vec<String>>(raw.trim_start_matches('\u{feff}'))
        .unwrap_or_default()
        .into_iter()
        .collect()
}

fn save_ignored(ignored: &BTreeSet<String>) -> anyhow::Result<()> {
    let values: Vec<&String> = ignored.iter().collect();
    crate::core::fs_atomic::write_json_atomic(&config::registry_ignore_path(), &values)
}

impl Drop for RegistryState {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.clean_cancel.store(true, Ordering::Relaxed);

        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.clean_handle.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.undo_handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod completeness_tests {
    use super::*;
    #[test]
    fn terminal_message_without_all_category_replies_is_not_success() {
        let mut state = RegistryState::with_ignored(BTreeSet::new());
        state.scanned_categories = state.selected.clone();
        state.scan = RegistryScanState::Scanning {
            total: state.selected.len(),
            done: 0,
            current: None,
            started: Instant::now(),
        };
        let (tx, rx) = unbounded();
        state.rx = Some(rx);
        tx.send(RegistryScanEvent::Finished {
            actor: None,
            total_findings: 0,
            elapsed: Duration::ZERO,
            cancelled: false,
        })
        .unwrap();
        state.poll_scan();
        assert!(matches!(state.scan, RegistryScanState::Failed(_)));
        assert!(!state.scan_matches_selection());
        assert!(!state.can_clean());
    }
    #[test]
    fn duplicate_category_replies_do_not_complete_two_different_categories() {
        let mut state = RegistryState::with_ignored(BTreeSet::new());
        state.selected =
            BTreeSet::from([RegistryCategoryId::Startup, RegistryCategoryId::AppPaths]);
        state.scanned_categories = state.selected.clone();
        state.scan = RegistryScanState::Scanning {
            total: 2,
            done: 0,
            current: None,
            started: Instant::now(),
        };
        let (tx, rx) = unbounded();
        state.rx = Some(rx);
        for _ in 0..2 {
            tx.send(RegistryScanEvent::CategoryStarted {
                id: RegistryCategoryId::Startup,
            })
            .unwrap();
            tx.send(RegistryScanEvent::CategoryFinished { findings: vec![] })
                .unwrap();
        }
        tx.send(RegistryScanEvent::Finished {
            actor: None,
            total_findings: 0,
            elapsed: Duration::ZERO,
            cancelled: false,
        })
        .unwrap();
        state.poll_scan();
        assert!(matches!(state.scan, RegistryScanState::Failed(_)));
        assert!(!state.can_clean());
    }
}
