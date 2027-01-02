use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};

use crossbeam_channel::{Receiver, TryRecvError, unbounded};

use crate::config::Settings;

use super::{
    catalog,
    cleaner::{self, CleanEvent},
    model::{CategoryId, CleanupCategory},
    scanner::{self, CategoryPlan, ScanEvent, ScanOutcome},
};

#[derive(Debug, Default)]
pub enum ScanState {
    #[default]
    Idle,
    Scanning {
        total: usize,
        done: usize,
        current: Option<CategoryId>,
        started: Instant,
    },
    Done {
        bytes: u64,
        files: u64,
        errors: u64,
        elapsed: Duration,
        cancelled: bool,
    },
    Failed(String),
}

#[derive(Debug, Default)]
pub enum CleanState {
    #[default]
    Idle,
    Cleaning {
        total_categories: usize,
        done_categories: usize,
        current: Option<CategoryId>,
        bytes: u64,
        files: u64,
        errors: u64,
        started: Instant,
    },
    Done {
        bytes: u64,
        files: u64,
        errors: u64,
        elapsed: Duration,
        cancelled: bool,
    },
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmStage {
    Review,
    Sensitive,
    Advanced,
    Bulk,
}

#[derive(Debug)]
struct ApprovalSnapshot {
    selected: BTreeSet<CategoryId>,
    downloads_days: u32,
}

pub struct CleanupState {
    pub categories: Vec<CleanupCategory>,
    pub selected: BTreeSet<CategoryId>,
    pub results: BTreeMap<CategoryId, ScanOutcome>,
    pub scan: ScanState,
    pub clean: CleanState,
    pub cancel_requested: bool,
    pub clean_cancel_requested: bool,
    pub pending_cleanup: Option<ConfirmStage>,
    pub sensitive_ack: bool,
    pub advanced_ack: bool,
    pub bulk_ack: bool,
    selection_before_max: Option<BTreeSet<CategoryId>>,
    plans: BTreeMap<CategoryId, Arc<CategoryPlan>>,
    scanned_downloads_days: Option<u32>,
    approval: Option<ApprovalSnapshot>,
    cancel: Arc<AtomicBool>,
    rx: Option<Receiver<ScanEvent>>,
    handle: Option<JoinHandle<()>>,
    clean_cancel: Arc<AtomicBool>,
    clean_rx: Option<Receiver<CleanEvent>>,
    clean_handle: Option<JoinHandle<()>>,
}

impl CleanupState {
    pub fn new(settings: &Settings) -> Self {
        let categories = catalog::catalog();
        let defaults: BTreeSet<_> = categories
            .iter()
            .filter(|category| category.default_enabled)
            .map(|category| category.id)
            .collect();

        let (selected, selection_before_max) = if settings.max_cleanup {
            let all = categories
                .iter()
                .map(|category| category.id)
                .collect::<BTreeSet<_>>();
            (all, Some(defaults))
        } else {
            (defaults, None)
        };

        Self {
            categories,
            selected,
            results: BTreeMap::new(),
            scan: ScanState::Idle,
            clean: CleanState::Idle,
            cancel_requested: false,
            clean_cancel_requested: false,
            pending_cleanup: None,
            sensitive_ack: false,
            advanced_ack: false,
            bulk_ack: false,
            selection_before_max,
            plans: BTreeMap::new(),
            scanned_downloads_days: None,
            approval: None,
            cancel: Arc::new(AtomicBool::new(false)),
            rx: None,
            handle: None,
            clean_cancel: Arc::new(AtomicBool::new(false)),
            clean_rx: None,
            clean_handle: None,
        }
    }

    pub fn set_max_cleanup(&mut self, enabled: bool) {
        if enabled {
            if self.selection_before_max.is_none() {
                self.selection_before_max = Some(self.selected.clone());
            }
            self.selected = self.categories.iter().map(|category| category.id).collect();
        } else if let Some(previous) = self.selection_before_max.take() {
            self.selected = previous;
        } else {
            self.selected = self
                .categories
                .iter()
                .filter(|category| category.default_enabled)
                .map(|category| category.id)
                .collect();
        }
    }

    pub fn start_scan(&mut self, downloads_days: u32) {
        if self.is_scanning() || self.is_cleaning() {
            return;
        }

        let categories: Vec<_> = self
            .categories
            .iter()
            .filter(|category| self.selected.contains(&category.id))
            .cloned()
            .collect();

        if categories.is_empty() {
            return;
        }

        self.results.clear();
        self.plans.clear();
        self.scanned_downloads_days = Some(downloads_days);
        let cutoff = SystemTime::now();
        self.clean = CleanState::Idle;
        self.cancel_cleanup_confirmation();
        self.cancel_requested = false;
        self.clean_cancel_requested = false;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.scan = ScanState::Scanning {
            total: categories.len(),
            done: 0,
            current: None,
            started: Instant::now(),
        };

        let (tx, rx) = unbounded();
        self.rx = Some(rx);
        self.handle = Some(scanner::spawn(
            categories,
            downloads_days,
            cutoff,
            Arc::clone(&self.cancel),
            tx,
        ));
    }

    pub fn cancel_scan(&mut self) {
        if self.is_scanning() {
            self.cancel_requested = true;
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn is_scanning(&self) -> bool {
        matches!(self.scan, ScanState::Scanning { .. })
    }

    pub fn progress(&self) -> (usize, usize, Option<CategoryId>) {
        match &self.scan {
            ScanState::Scanning {
                total,
                done,
                current,
                ..
            } => (*done, *total, *current),
            _ => (0, 0, None),
        }
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    pub fn selected_bytes(&self) -> u64 {
        self.selected
            .iter()
            .filter_map(|id| self.results.get(id))
            .map(|outcome| outcome.bytes)
            .sum()
    }

    pub fn selected_has_extra_confirmation(&self) -> bool {
        self.categories
            .iter()
            .any(|category| self.selected.contains(&category.id) && category.extra_confirmation)
    }

    pub fn selected_has_max_only(&self) -> bool {
        self.categories
            .iter()
            .any(|category| self.selected.contains(&category.id) && category.max_only)
    }

    pub fn category(&self, id: CategoryId) -> Option<&CleanupCategory> {
        self.categories.iter().find(|category| category.id == id)
    }

    pub fn can_clean(&self) -> bool {
        if self.is_scanning() || self.is_cleaning() {
            return false;
        }
        if !matches!(
            self.scan,
            ScanState::Done {
                cancelled: false,
                ..
            }
        ) {
            return false;
        }
        if self.selected.is_empty() {
            return false;
        }

        let all_scanned = self
            .selected
            .iter()
            .all(|id| self.results.contains_key(id) && self.plans.contains_key(id));
        let any_data = self.selected.iter().any(|id| {
            self.results
                .get(id)
                .is_some_and(|outcome| outcome.bytes > 0 || outcome.files > 0)
        });

        all_scanned && any_data
    }

    pub fn needs_rescan(&self, downloads_days: u32) -> bool {
        !self.plans.is_empty()
            && (self.selected.iter().any(|id| !self.plans.contains_key(id))
                || (self.selected.contains(&CategoryId::Downloads)
                    && self.scanned_downloads_days != Some(downloads_days)))
    }

    pub fn can_clean_for(&self, downloads_days: u32) -> bool {
        self.can_clean() && !self.needs_rescan(downloads_days)
    }

    pub fn confirmation_matches(&self, downloads_days: u32) -> bool {
        self.approval.as_ref().is_some_and(|approval| {
            approval.selected == self.selected
                && approval.downloads_days == downloads_days
                && self.can_clean_for(downloads_days)
        })
    }

    pub fn cleanable_has_bulk(&self) -> bool {
        self.selected.iter().any(|id| {
            self.plans.get(id).is_some_and(|plan| {
                plan.recycle_bin
                    .is_some_and(|bin| bin.items > 0 || bin.bytes > 0)
            })
        })
    }

    pub fn selected_plan_warnings(&self) -> Vec<&str> {
        self.selected
            .iter()
            .filter_map(|id| self.plans.get(id))
            .flat_map(|plan| plan.warnings.iter().map(String::as_str))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn cleanable_categories(&self) -> Vec<CleanupCategory> {
        self.categories
            .iter()
            .filter(|category| {
                self.selected.contains(&category.id)
                    && self
                        .results
                        .get(&category.id)
                        .is_some_and(|outcome| outcome.bytes > 0 || outcome.files > 0)
            })
            .cloned()
            .collect()
    }

    pub fn cleanable_totals(&self) -> (u64, u64, u64) {
        let mut bytes = 0_u64;
        let mut files = 0_u64;
        let mut errors = 0_u64;

        for category in &self.categories {
            if !self.selected.contains(&category.id) {
                continue;
            }
            if let Some(outcome) = self.results.get(&category.id) {
                bytes = bytes.saturating_add(outcome.bytes);
                files = files.saturating_add(outcome.files);
                errors = errors.saturating_add(outcome.errors);
            }
        }

        (bytes, files, errors)
    }

    pub fn cleanable_has_extra_confirmation(&self) -> bool {
        self.cleanable_categories()
            .iter()
            .any(|category| category.extra_confirmation)
    }

    pub fn cleanable_has_max_only(&self) -> bool {
        self.cleanable_categories()
            .iter()
            .any(|category| category.max_only)
    }

    pub fn request_cleanup(&mut self, downloads_days: u32) -> bool {
        if !self.can_clean_for(downloads_days) {
            return false;
        }
        self.cancel_cleanup_confirmation();
        self.approval = Some(ApprovalSnapshot {
            selected: self.selected.clone(),
            downloads_days,
        });
        self.pending_cleanup = Some(ConfirmStage::Review);
        true
    }

    pub fn cancel_cleanup_confirmation(&mut self) {
        self.pending_cleanup = None;
        self.approval = None;
        self.sensitive_ack = false;
        self.advanced_ack = false;
        self.bulk_ack = false;
    }

    fn validate_cleanup_confirmation(
        &self,
        downloads_days: u32,
        allow_sensitive: bool,
        allow_max_only: bool,
    ) -> Result<bool, String> {
        if !self.can_clean_for(downloads_days) || !self.confirmation_matches(downloads_days) {
            return Err(crate::i18n::tr(
                "План очистки или настройки изменились. Повторите сканирование и подтверждение.",
                "The cleanup plan or settings changed. Scan again and confirm.",
            )
            .to_owned());
        }

        if self.cleanable_has_extra_confirmation() && (!allow_sensitive || !self.sensitive_ack) {
            return Err(crate::i18n::tr(
                "Для «Загрузок» и корзины требуется дополнительное подтверждение.",
                "Downloads and the Recycle Bin require additional confirmation.",
            )
            .to_owned());
        }

        if self.cleanable_has_max_only() && (!allow_max_only || !self.advanced_ack) {
            return Err(crate::i18n::tr(
                "Для расширенного раздела требуется отдельное подтверждение.",
                "An advanced category requires separate confirmation.",
            )
            .to_owned());
        }

        let has_bulk = self.cleanable_has_bulk();
        if has_bulk && !self.bulk_ack {
            return Err(crate::i18n::tr(
                "Требуется отдельное подтверждение полной очистки текущей корзины.",
                "Emptying the current Recycle Bin requires separate confirmation.",
            )
            .to_owned());
        }
        let final_stage = if has_bulk {
            ConfirmStage::Bulk
        } else if self.cleanable_has_max_only() {
            ConfirmStage::Advanced
        } else if self.cleanable_has_extra_confirmation() {
            ConfirmStage::Sensitive
        } else {
            ConfirmStage::Review
        };
        if self.pending_cleanup != Some(final_stage) {
            return Err(crate::i18n::tr(
                "Не завершено подтверждение очистки.",
                "Cleanup confirmation is incomplete.",
            )
            .to_owned());
        }
        Ok(has_bulk && self.bulk_ack)
    }

    pub fn start_clean(
        &mut self,
        downloads_days: u32,
        allow_sensitive: bool,
        allow_max_only: bool,
    ) -> Result<(), String> {
        let bulk_confirmed = match self.validate_cleanup_confirmation(
            downloads_days,
            allow_sensitive,
            allow_max_only,
        ) {
            Ok(confirmed) => confirmed,
            Err(err) => {
                self.cancel_cleanup_confirmation();
                return Err(err);
            }
        };
        let categories = self
            .cleanable_categories()
            .into_iter()
            .map(|category| {
                let plan = self.plans.get(&category.id).ok_or_else(|| {
                    crate::i18n::tr("План раздела отсутствует", "The category plan is missing.")
                        .to_owned()
                })?;
                Ok((category, Arc::clone(plan)))
            })
            .collect::<Result<Vec<_>, String>>()?;
        if categories.is_empty() {
            return Err(
                crate::i18n::tr("Нет файлов для очистки.", "No files to clean.").to_owned(),
            );
        }

        let scan_errors = self.cleanable_totals().2;
        self.cancel_cleanup_confirmation();
        self.clean_cancel_requested = false;
        self.clean_cancel = Arc::new(AtomicBool::new(false));
        self.clean = CleanState::Cleaning {
            total_categories: categories.len(),
            done_categories: 0,
            current: None,
            bytes: 0,
            files: 0,
            errors: scan_errors,
            started: Instant::now(),
        };

        let (tx, rx) = unbounded();
        self.clean_rx = Some(rx);
        self.clean_handle = Some(cleaner::spawn_approved(
            categories,
            downloads_days,
            bulk_confirmed,
            scan_errors,
            Arc::clone(&self.clean_cancel),
            tx,
        ));

        Ok(())
    }

    pub fn cancel_clean(&mut self) {
        if self.is_cleaning() {
            self.clean_cancel_requested = true;
            self.clean_cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn is_cleaning(&self) -> bool {
        matches!(self.clean, CleanState::Cleaning { .. })
    }

    pub fn poll(&mut self) {
        let Some(rx) = self.rx.take() else {
            return;
        };

        let mut terminal = false;

        loop {
            match rx.try_recv() {
                Ok(ScanEvent::Started { total }) => {
                    if let ScanState::Scanning {
                        total: current_total,
                        ..
                    } = &mut self.scan
                    {
                        *current_total = total;
                    }
                }
                Ok(ScanEvent::CategoryStarted { id }) => {
                    if let ScanState::Scanning { current, .. } = &mut self.scan {
                        *current = Some(id);
                    }
                }
                Ok(ScanEvent::CategoryFinished { id, plan }) => {
                    self.results.insert(id, plan.outcome);
                    self.plans.insert(id, Arc::new(plan));
                    if let ScanState::Scanning { done, .. } = &mut self.scan {
                        *done += 1;
                    }
                }
                Ok(ScanEvent::Failed(message)) => {
                    self.scan = ScanState::Failed(message);
                    self.plans.clear();
                    self.results.clear();
                    terminal = true;
                    break;
                }
                Ok(ScanEvent::Finished {
                    total_bytes,
                    total_files,
                    total_errors,
                    elapsed,
                    cancelled,
                }) => {
                    self.scan = ScanState::Done {
                        bytes: total_bytes,
                        files: total_files,
                        errors: total_errors,
                        elapsed,
                        cancelled,
                    };
                    if cancelled {
                        self.plans.clear();
                    }
                    terminal = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.plans.clear();
                    self.scan =
                        ScanState::Failed("Поток сканирования завершился неожиданно".to_owned());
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
                Ok(CleanEvent::Started { total_categories }) => {
                    if let CleanState::Cleaning {
                        total_categories: current_total,
                        ..
                    } = &mut self.clean
                    {
                        *current_total = total_categories;
                    }
                }
                Ok(CleanEvent::CategoryStarted { id }) => {
                    if let CleanState::Cleaning { current, .. } = &mut self.clean {
                        *current = Some(id);
                    }
                }
                Ok(CleanEvent::Progress {
                    bytes,
                    files,
                    errors,
                    done_categories,
                    total_categories,
                    current,
                }) => {
                    if let CleanState::Cleaning {
                        bytes: current_bytes,
                        files: current_files,
                        errors: current_errors,
                        done_categories: current_done,
                        total_categories: current_total,
                        current: current_category,
                        ..
                    } = &mut self.clean
                    {
                        *current_bytes = bytes;
                        *current_files = files;
                        *current_errors = errors;
                        *current_done = done_categories;
                        *current_total = total_categories;
                        *current_category = current;
                    }
                }
                Ok(CleanEvent::Finished {
                    bytes,
                    files,
                    errors,
                    elapsed,
                    cancelled,
                }) => {
                    self.clean = CleanState::Done {
                        bytes,
                        files,
                        errors,
                        elapsed,
                        cancelled,
                    };
                    self.scan = ScanState::Idle;
                    self.results.clear();
                    self.plans.clear();
                    self.scanned_downloads_days = None;
                    terminal = true;
                    break;
                }
                Ok(CleanEvent::Failed(message)) => {
                    self.clean = CleanState::Failed(message);
                    self.scan = ScanState::Idle;
                    self.results.clear();
                    self.plans.clear();
                    self.scanned_downloads_days = None;
                    terminal = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if self.is_cleaning() {
                        self.clean =
                            CleanState::Failed("Поток очистки завершился неожиданно".to_owned());
                        self.scan = ScanState::Idle;
                        self.results.clear();
                        self.plans.clear();
                        self.scanned_downloads_days = None;
                    }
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

impl Drop for CleanupState {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.clean_cancel.store(true, Ordering::Relaxed);

        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.clean_handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_cleanup_selects_every_section_and_restores_selection() {
        let settings = Settings::default();
        let mut state = CleanupState::new(&settings);
        let defaults = state
            .categories
            .iter()
            .filter(|category| category.default_enabled)
            .count();
        let total = state.categories.len();

        assert_eq!(state.selected_count(), defaults);
        assert!(!state.selected.contains(&CategoryId::UpdateCache));
        assert!(!state.selected.contains(&CategoryId::WindowsOld));
        assert!(!state.selected.contains(&CategoryId::Downloads));
        assert!(!state.selected.contains(&CategoryId::RecycleBin));

        state.set_max_cleanup(true);
        assert_eq!(state.selected_count(), total);
        for id in CategoryId::WINDOWS_MANAGED
            .into_iter()
            .chain([CategoryId::Quarantine])
        {
            assert!(!state.selected.contains(&id));
            assert!(state.category(id).is_none());
        }
        assert!(state.selected.contains(&CategoryId::Downloads));
        assert!(state.selected.contains(&CategoryId::RecycleBin));

        state.set_max_cleanup(false);
        assert_eq!(state.selected_count(), defaults);
        assert!(!state.selected.contains(&CategoryId::Downloads));
        assert!(!state.selected.contains(&CategoryId::RecycleBin));
    }

    #[test]
    fn max_cleanup_from_settings_selects_every_section() {
        let settings = Settings {
            max_cleanup: true,
            downloads_older_than_days: 7,
            background_cleanup_enabled: false,
            background_cleanup_hour: 12,
            background_cleanup_minute: 0,
            startup_check_enabled: false,
            lang: "ru".to_owned(),
        };
        let state = CleanupState::new(&settings);

        assert_eq!(state.selected_count(), state.categories.len());
    }

    #[test]
    fn max_only_sections_need_a_separate_acknowledgement() {
        let settings = Settings::default();
        let mut state = CleanupState::new(&settings);
        // The gate still applies if a future selectable category requires it.
        state
            .categories
            .iter_mut()
            .find(|c| c.id == CategoryId::CrashDumps)
            .unwrap()
            .max_only = true;
        state.selected = [CategoryId::CrashDumps].into_iter().collect();
        state.results.insert(
            CategoryId::CrashDumps,
            ScanOutcome {
                bytes: 10,
                files: 1,
                errors: 0,
            },
        );
        state.scan = ScanState::Done {
            bytes: 10,
            files: 1,
            errors: 0,
            elapsed: Duration::ZERO,
            cancelled: false,
        };

        assert!(state.cleanable_has_max_only());

        let mut plan = CategoryPlan::empty(CategoryId::CrashDumps);
        plan.outcome = *state.results.get(&CategoryId::CrashDumps).unwrap();
        state.plans.insert(CategoryId::CrashDumps, Arc::new(plan));
        state.scanned_downloads_days = Some(7);
        state.advanced_ack = true;
        assert!(state.request_cleanup(7));
        assert!(!state.advanced_ack);

        assert!(state.validate_cleanup_confirmation(7, false, true).is_err());
        state.advanced_ack = true;
        // Acknowledgement alone cannot bypass the actual Advanced stage.
        assert!(state.validate_cleanup_confirmation(7, false, true).is_err());
        state.pending_cleanup = Some(ConfirmStage::Advanced);
        state.advanced_ack = false;
        assert!(state.validate_cleanup_confirmation(7, false, true).is_err());
        state.advanced_ack = true;
        assert!(
            state
                .validate_cleanup_confirmation(7, false, false)
                .is_err()
        );
        assert_eq!(
            state.validate_cleanup_confirmation(7, false, true),
            Ok(false)
        );
    }

    fn simulated_scan(ids: &[CategoryId], days: u32) -> CleanupState {
        let mut state = CleanupState::new(&Settings::default());
        state.selected = ids.iter().copied().collect();
        for id in ids {
            let mut plan = CategoryPlan::empty(*id);
            plan.outcome = ScanOutcome {
                bytes: 42,
                files: 1,
                errors: 0,
            };
            state.results.insert(*id, plan.outcome);
            state.plans.insert(*id, Arc::new(plan));
        }
        state.scanned_downloads_days = Some(days);
        state.scan = ScanState::Done {
            bytes: 42,
            files: 1,
            errors: 0,
            elapsed: Duration::ZERO,
            cancelled: false,
        };
        state
    }

    #[test]
    fn selected_empty_but_inaccessible_category_counts_as_partial_scan() {
        let mut state = simulated_scan(&[CategoryId::TempUser, CategoryId::ChromeCache], 7);
        let mut failed = CategoryPlan::empty(CategoryId::ChromeCache);
        failed.outcome.errors = 3;
        state
            .results
            .insert(CategoryId::ChromeCache, failed.outcome);
        state
            .plans
            .insert(CategoryId::ChromeCache, Arc::new(failed));
        assert_eq!(state.cleanable_totals(), (42, 1, 3));
        assert_eq!(state.cleanable_categories().len(), 1);
        assert!(state.request_cleanup(7));
    }

    #[test]
    fn changed_downloads_age_rejects_stale_confirmation() {
        let mut state = simulated_scan(&[CategoryId::Downloads], 30);
        assert!(state.request_cleanup(30));
        assert!(state.needs_rescan(7));
        assert!(state.validate_cleanup_confirmation(7, true, true).is_err());
        assert!(!state.is_cleaning());
        assert!(!state.confirmation_matches(7));
    }

    #[test]
    fn selection_change_requires_a_new_confirmation_even_when_both_were_scanned() {
        let mut state = simulated_scan(&[CategoryId::TempUser, CategoryId::EdgeCache], 7);
        assert!(state.request_cleanup(7));
        state.selected.remove(&CategoryId::EdgeCache);
        assert!(state.can_clean_for(7));
        assert!(!state.confirmation_matches(7));
        assert!(
            state
                .validate_cleanup_confirmation(7, false, false)
                .is_err()
        );
        assert!(!state.is_cleaning());
    }

    #[test]
    fn recycle_bin_cannot_start_without_separate_bulk_stage_and_ack() {
        let mut state = simulated_scan(&[CategoryId::RecycleBin], 7);
        let mut plan = CategoryPlan::empty(CategoryId::RecycleBin);
        plan.outcome = *state.results.get(&CategoryId::RecycleBin).unwrap();
        plan.recycle_bin = Some(crate::win::recycle_bin::RecycleBinInfo {
            items: 1,
            bytes: 42,
        });
        state.plans.insert(CategoryId::RecycleBin, Arc::new(plan));
        assert!(state.request_cleanup(7));
        state.sensitive_ack = true;
        assert!(state.validate_cleanup_confirmation(7, true, false).is_err());
        assert!(!state.is_cleaning());
        state.bulk_ack = true;
        assert!(state.validate_cleanup_confirmation(7, true, false).is_err());
        assert!(!state.is_cleaning());
    }
}
