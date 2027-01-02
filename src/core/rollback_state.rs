use crate::core::{
    job::{self, Job},
    rollback::{self, Inventory, RegistryBackup},
    startup::StartupEntry,
    traces::QuarantinedTrace,
};

pub struct Message {
    pub text: String,
    pub is_error: bool,
}

#[derive(Clone)]
pub enum RestoreRequest {
    Registry(RegistryBackup),
    Trace(QuarantinedTrace),
    Startup(StartupEntry),
}

impl RestoreRequest {
    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Registry(_) => ".reg-бэкап",
            Self::Trace(_) => "карантин следов",
            Self::Startup(_) => "автозагрузка",
        }
    }

    pub fn title(&self) -> String {
        match self {
            Self::Registry(backup) => backup.label.clone(),
            Self::Trace(entry) => entry.title.clone(),
            Self::Startup(entry) => entry.title.clone(),
        }
    }

    pub fn details(&self) -> Vec<String> {
        match self {
            Self::Registry(backup) => {
                let mut lines = vec![
                    format!("Каталог: {}", backup.group),
                    format!("Разделов в файле: {}", backup.targets.len()),
                ];
                if backup.deletes > 0 {
                    lines.push(format!("Удаляет разделов: {}", backup.deletes));
                }
                if backup.value_deletes > 0 {
                    lines.push(format!("Удаляет значений: {}", backup.value_deletes));
                }
                if let Some(view) = backup.view {
                    lines.push(format!("Представление реестра: {}", view.label()));
                }
                if let Some(hash) = backup.hash {
                    lines.push(format!("SHA-256: {}", crate::core::hash::hex(&hash)));
                }
                for target in backup.targets.iter().take(500) {
                    lines.push(crate::core::rollback::target_display(target));
                }
                if backup.targets.len() > 500 {
                    lines.push(format!("… и ещё {}", backup.targets.len() - 500));
                }
                lines
            }
            Self::Trace(entry) => vec![
                format!("Исходный путь: {}", entry.original_path.display()),
                format!("Карантин: {}", entry.stored_path.display()),
                format!("Дата: {}", entry.quarantined_at),
            ],
            Self::Startup(entry) => vec![
                format!("Источник: {}", entry.source.label()),
                format!("Команда: {}", entry.command),
            ],
        }
    }

    pub fn needs_ack(&self) -> bool {
        matches!(self, Self::Registry(_))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Busy {
    Scan,
    Preview,
    Restore,
}

enum Event {
    Scanned(Result<Inventory, String>),
    Previewed(Result<RegistryBackup, String>),
    Restored(Result<String, String>),
}

pub struct RollbackState {
    pub show_restore_guide: bool,
    pub inventory: Inventory,
    pub loaded: bool,
    pub query: String,
    pub message: Option<Message>,
    pub pending: Option<RestoreRequest>,
    pub confirm_ack: bool,
    job: Option<Job<Event>>,
    busy: Option<Busy>,
}

impl RollbackState {
    pub fn new() -> Self {
        Self {
            show_restore_guide: false,
            inventory: Inventory::default(),
            loaded: false,
            query: String::new(),
            message: None,
            pending: None,
            confirm_ack: false,
            job: None,
            busy: None,
        }
    }

    pub fn ensure_loaded(&mut self) {
        if !self.loaded {
            self.loaded = true;
            self.start_scan();
        }
    }

    pub fn start_scan(&mut self) {
        self.start_scan_with(|| {
            Job::spawn("chipclean-rollback-scan", |_cancel, tx| {
                let _ = tx.send(Event::Scanned(Ok(rollback::scan_inventory())));
            })
        });
    }

    fn start_scan_with(&mut self, spawn: impl FnOnce() -> Job<Event>) {
        if self.is_busy() {
            return;
        }
        // Do not display or offer actions on old observations while a new
        // inventory is being loaded. Keep the separate operation report.
        self.cancel_restore();
        self.inventory = Inventory::default();
        self.busy = Some(Busy::Scan);
        self.job = Some(spawn());
    }

    pub fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    pub fn busy_label(&self) -> Option<&'static str> {
        self.busy.map(|busy| match busy {
            Busy::Scan => crate::i18n::tr("Сбор данных для отката…", "Loading recovery inventory…"),
            Busy::Preview => crate::i18n::tr(
                "Проверка выбранного .reg-бэкапа…",
                "Checking the selected .reg backup…",
            ),
            Busy::Restore => crate::i18n::tr("Восстановление…", "Restoring…"),
        })
    }

    pub fn poll(&mut self) {
        let (events, disconnected) = job::drain(&self.job);
        let mut finished = false;
        let mut rescan = false;

        for event in events {
            finished = true;
            match event {
                Event::Scanned(result) => match result {
                    Ok(inventory) => {
                        self.inventory = inventory;
                        self.loaded = true;
                    }
                    Err(err) => {
                        self.inventory = Inventory::unavailable(err);
                    }
                },
                Event::Previewed(result) => match result {
                    Ok(backup) => {
                        self.pending = Some(RestoreRequest::Registry(backup));
                        self.confirm_ack = false;
                    }
                    Err(err) => self.set_error(err),
                },
                Event::Restored(result) => {
                    match result {
                        Ok(text) => self.set_ok(text),
                        Err(err) => self.set_error(err),
                    }
                    rescan = true;
                }
            }
        }

        if !finished && !disconnected {
            return;
        }
        if let Some(mut job) = self.job.take() {
            job.finish();
        }
        let was_scanning = self.busy == Some(Busy::Scan);
        self.busy = None;
        if !finished {
            if was_scanning {
                self.inventory = Inventory::unavailable(
                    crate::i18n::tr(
                        "Не удалось получить данные для отката: поток завершился без результата.",
                        "Could not load recovery inventory: the worker ended without a result.",
                    )
                    .to_owned(),
                );
            } else {
                self.set_error("Операция прервана: поток завершился неожиданно.".to_owned());
            }
        }
        if rescan {
            self.start_scan();
        }
    }

    pub fn request_registry(&mut self, backup: &RegistryBackup) {
        if self.is_busy() {
            return;
        }
        if backup.cleanup_only {
            self.set_error(crate::core::reg_file::cleanup_backup_notice().to_owned());
            return;
        }
        let path = backup.path.clone();
        self.pending = None;
        self.confirm_ack = false;
        self.busy = Some(Busy::Preview);
        self.job = Some(Job::spawn(
            "chipclean-rollback-preview",
            move |_cancel, tx| {
                let result = rollback::inspect_backup(&path).map_err(|err| err.to_string());
                let _ = tx.send(Event::Previewed(result));
            },
        ));
    }

    pub fn request_trace(&mut self, entry: &QuarantinedTrace) {
        if self.is_busy() {
            return;
        }
        self.pending = Some(RestoreRequest::Trace(entry.clone()));
        self.confirm_ack = false;
    }

    pub fn request_startup(&mut self, entry: &StartupEntry) {
        if self.is_busy() {
            return;
        }
        self.pending = Some(RestoreRequest::Startup(entry.clone()));
        self.confirm_ack = false;
    }

    pub fn cancel_restore(&mut self) {
        self.pending = None;
        self.confirm_ack = false;
    }

    pub fn confirm_restore(&mut self) {
        let Some(request) = self.pending.clone() else {
            return;
        };
        if request.needs_ack() && !self.confirm_ack {
            self.set_error("Подтвердите восстановление из .reg-бэкапа.".to_owned());
            return;
        }
        if let RestoreRequest::Registry(backup) = &request {
            if backup.cleanup_only {
                self.set_error(crate::core::reg_file::cleanup_backup_notice().to_owned());
                return;
            }
            let Some(bound) = &backup.authority else {
                self.set_error(super::registry_policy::manual_blocked().to_owned());
                return;
            };
            if let Err(err) = bound.verify(
                super::registry_policy::Actor::current(),
                backup
                    .view
                    .unwrap_or(super::registry_editor::RegistryView::Native),
            ) {
                self.cancel_restore();
                self.set_error(err.to_string());
                return;
            }
        }
        if self.is_busy() {
            return;
        }

        self.pending = None;
        self.confirm_ack = false;
        self.busy = Some(Busy::Restore);

        self.job = Some(Job::spawn(
            "chipclean-rollback-restore",
            move |_cancel, tx| {
                let result = match request {
                    RestoreRequest::Registry(backup) => rollback::restore_registry(&backup)
                        .map(|report| {
                            if report.safety_backups.is_empty() {
                                "Реестр восстановлен. Страховые копии не потребовались.".to_owned()
                            } else {
                                format!(
                                    "Реестр восстановлен. Страховых копий: {}",
                                    report.safety_backups.len()
                                )
                            }
                        })
                        .map_err(|err| format!("Не удалось восстановить реестр: {err:#}")),
                    RestoreRequest::Trace(entry) => rollback::restore_trace(&entry)
                        .map_err(|err| format!("Не удалось вернуть объект: {err:#}")),
                    RestoreRequest::Startup(entry) => rollback::restore_startup(&entry)
                        .map_err(|err| format!("Не удалось включить автозагрузку: {err:#}")),
                };
                let _ = tx.send(Event::Restored(result));
            },
        ));
    }

    fn set_ok(&mut self, text: String) {
        self.message = Some(Message {
            text,
            is_error: false,
        });
    }

    fn set_error(&mut self, text: String) {
        self.message = Some(Message {
            text,
            is_error: true,
        });
    }
}

#[cfg(test)]
mod inventory_outcome_tests {
    use super::*;
    use crate::core::rollback::{InventoryRead, JournalEvent};
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn refresh_revokes_old_records_and_failed_worker_is_not_empty_success() {
        let mut state = RollbackState::new();
        state.confirm_ack = true;
        state.inventory.traces_read = InventoryRead::Available;
        state.inventory.journal_read = InventoryRead::Available;
        state.inventory.journal.push(JournalEvent {
            timestamp: None,
            summary: "old fixture".into(),
            detail: None,
            backup: None,
        });
        let (release, wait) = mpsc::channel();
        let (done, ready) = mpsc::channel();
        state.start_scan_with(|| {
            Job::spawn("inert-rollback-inventory", move |_, tx| {
                wait.recv_timeout(Duration::from_secs(8)).unwrap();
                tx.send(Event::Scanned(Err("fixture read error".into())))
                    .unwrap();
                done.send(()).unwrap();
            })
        });
        assert!(state.inventory.journal.is_empty());
        assert!(!state.confirm_ack && state.pending.is_none());
        assert_eq!(state.inventory.traces_read, InventoryRead::NotRead);
        assert!(state.is_busy());
        release.send(()).unwrap();
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        state.poll();
        assert!(!state.is_busy());
        assert_eq!(state.inventory.traces_read, InventoryRead::Unavailable);
        assert_eq!(state.inventory.traces_read.count(0), None);
        assert_eq!(state.inventory.journal_read, InventoryRead::Unavailable);
        assert_eq!(state.inventory.errors, ["fixture read error"]);
        assert!(state.message.is_none());
    }

    #[test]
    fn failed_inventory_retry_clears_only_scan_error_and_keeps_restore_report() {
        let mut state = RollbackState::new();
        state.set_ok("previous restore report".into());
        let (done, ready) = mpsc::channel();
        state.start_scan_with(|| {
            Job::spawn("inert-rollback-failed-refresh", move |_, tx| {
                tx.send(Event::Scanned(Err("refresh failed".into())))
                    .unwrap();
                done.send(()).unwrap();
            })
        });
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        state.poll();
        assert_eq!(state.inventory.errors, ["refresh failed"]);
        assert_eq!(state.inventory.registry_read.count(0), None);
        let report = state.message.as_ref().unwrap();
        assert_eq!(report.text, "previous restore report");
        assert!(!report.is_error);

        let (done, ready) = mpsc::channel();
        state.start_scan_with(|| {
            Job::spawn("inert-rollback-successful-refresh", move |_, tx| {
                let inventory = Inventory {
                    registry_read: InventoryRead::Available,
                    ..Inventory::default()
                };
                tx.send(Event::Scanned(Ok(inventory))).unwrap();
                done.send(()).unwrap();
            })
        });
        assert!(state.inventory.errors.is_empty());
        assert_eq!(state.inventory.registry_read, InventoryRead::NotRead);
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        state.poll();
        assert_eq!(state.inventory.registry_read.count(0), Some(0));
        assert!(state.inventory.errors.is_empty());
        let report = state.message.as_ref().unwrap();
        assert_eq!(report.text, "previous restore report");
        assert!(!report.is_error);
    }

    #[test]
    fn disconnected_inventory_worker_is_unavailable_not_empty() {
        let mut state = RollbackState::new();
        state.set_error("previous restore failure".into());
        let (done, ready) = mpsc::channel();
        state.start_scan_with(|| {
            Job::spawn("inert-rollback-disconnect", move |_, tx| {
                drop(tx);
                done.send(()).unwrap();
            })
        });
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        state.poll();
        assert!(!state.is_busy());
        assert_eq!(state.inventory.traces_read, InventoryRead::Unavailable);
        assert_eq!(state.inventory.traces_read.count(0), None);
        assert_eq!(state.inventory.errors.len(), 1);
        let report = state.message.as_ref().unwrap();
        assert_eq!(report.text, "previous restore failure");
        assert!(report.is_error);
    }
}
