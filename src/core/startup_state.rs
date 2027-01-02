use super::{
    job::{self, Job},
    services::{self, ServiceEntry},
    source_list::SourceList,
    startup::{self, StartupEntry},
    tasks::{self, TaskEntry},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupTab {
    Run,
    Tasks,
    Services,
}

pub struct Message {
    pub text: String,
    pub is_error: bool,
}

enum ToggleEvent {
    Done {
        tab: StartupTab,
        result: Result<String, String>,
    },
}

#[derive(Clone)]
pub struct PendingToggle {
    pub tab: StartupTab,
    pub index: usize,
    pub identifier: String,
    pub title: String,
    pub command: String,
    pub enabling: bool,
    pub manual_restore: bool,
    pub system: bool,
    task_snapshot: Option<TaskEntry>,
    service_snapshot: Option<ServiceEntry>,
}

pub struct StartupState {
    pub tab: StartupTab,
    pub run: SourceList<StartupEntry>,
    pub tasks: SourceList<TaskEntry>,
    pub services: SourceList<ServiceEntry>,
    pub message: Option<Message>,
    pub pending: Option<PendingToggle>,
    run_job: Option<Job<Result<Vec<StartupEntry>, String>>>,
    tasks_job: Option<Job<Result<Vec<TaskEntry>, String>>>,
    services_job: Option<Job<Result<Vec<ServiceEntry>, String>>>,
    toggle_job: Option<Job<ToggleEvent>>,
}

impl StartupState {
    pub fn new() -> Self {
        Self {
            tab: StartupTab::Run,
            run: SourceList::NotRead,
            tasks: SourceList::NotRead,
            services: SourceList::NotRead,
            message: None,
            pending: None,
            run_job: None,
            tasks_job: None,
            services_job: None,
            toggle_job: None,
        }
    }

    pub fn ensure_loaded(&mut self) {
        if matches!(self.run, SourceList::NotRead) {
            self.reload_run();
        }
        if matches!(self.tasks, SourceList::NotRead) {
            self.reload_tasks();
        }
        if matches!(self.services, SourceList::NotRead) {
            self.reload_services();
        }
    }

    pub fn refresh(&mut self) {
        if self.toggle_job.is_some() {
            return;
        }
        self.reload_run();
        self.reload_tasks();
        self.reload_services();
    }

    pub fn set_tab(&mut self, tab: StartupTab) {
        if self
            .message
            .as_ref()
            .is_some_and(|message| !message.is_error)
        {
            self.message = None;
        }
        self.tab = tab;
    }

    fn reload_run(&mut self) {
        if self.run_job.is_some() {
            return;
        }
        self.run = SourceList::Loading;
        self.pending = None;
        self.run_job = Some(Job::spawn("chipclean-startup-run", |_cancel, tx| {
            let _ = tx.send(startup::scan_entries().map_err(|err| format!("{err:#}")));
        }));
    }

    fn reload_tasks(&mut self) {
        if self.tasks_job.is_some() {
            return;
        }
        self.tasks = SourceList::Loading;
        self.pending = None;
        self.tasks_job = Some(Job::spawn("chipclean-startup-tasks", |_cancel, tx| {
            let _ = tx.send(tasks::scan_tasks().map_err(|err| format!("{err:#}")));
        }));
    }

    fn reload_services(&mut self) {
        if self.services_job.is_some() {
            return;
        }
        self.services = SourceList::Loading;
        self.pending = None;
        self.services_job = Some(Job::spawn("chipclean-startup-services", |_cancel, tx| {
            let _ = tx.send(services::scan_services().map_err(|err| format!("{err:#}")));
        }));
    }

    pub fn poll(&mut self) {
        self.run.poll(&mut self.run_job);
        self.tasks.poll(&mut self.tasks_job);
        self.services.poll(&mut self.services_job);
        self.poll_toggle();
    }

    pub fn unavailable_message(&self, tab: StartupTab) -> Option<String> {
        match tab {
            StartupTab::Run => self.run.unavailable_message(),
            StartupTab::Tasks => self.tasks.unavailable_message(),
            StartupTab::Services => self.services.unavailable_message(),
        }
    }

    pub fn is_loading(&self) -> bool {
        self.toggle_job.is_some()
            || match self.tab {
                StartupTab::Run => self.run_job.is_some(),
                StartupTab::Tasks => self.tasks_job.is_some(),
                StartupTab::Services => self.services_job.is_some(),
            }
    }

    pub fn has_active_jobs(&self) -> bool {
        self.run_job.is_some()
            || self.tasks_job.is_some()
            || self.services_job.is_some()
            || self.toggle_job.is_some()
    }

    pub fn request_toggle(&mut self, index: usize) {
        if self.has_active_jobs() || self.pending.is_some() {
            return;
        }
        let pending = match self.tab {
            StartupTab::Run => self
                .run
                .rows()
                .and_then(|rows| rows.get(index))
                .map(|entry| PendingToggle {
                    tab: StartupTab::Run,
                    index,
                    identifier: entry.title.clone(),
                    title: entry.title.clone(),
                    command: entry.command.clone(),
                    enabling: !entry.enabled,
                    manual_restore: false,
                    system: false,
                    task_snapshot: None,
                    service_snapshot: None,
                }),
            StartupTab::Tasks => self
                .tasks
                .rows()
                .and_then(|rows| rows.get(index))
                .filter(|entry| entry.can_toggle())
                .map(|entry| PendingToggle {
                    tab: StartupTab::Tasks,
                    index,
                    identifier: entry.path.clone(),
                    title: entry.title.clone(),
                    command: format!("{}\n{}", entry.path, entry.command),
                    enabling: !entry.enabled,
                    manual_restore: false,
                    system: entry.system,
                    task_snapshot: Some(entry.clone()),
                    service_snapshot: None,
                }),
            StartupTab::Services => self
                .services
                .rows()
                .and_then(|rows| rows.get(index))
                .filter(|entry| entry.can_toggle())
                .map(|entry| PendingToggle {
                    tab: StartupTab::Services,
                    index,
                    identifier: entry.name.clone(),
                    title: entry.title.clone(),
                    command: entry.confirmation_command(),
                    enabling: !entry.enabled,
                    manual_restore: !entry.enabled && !entry.managed,
                    system: entry.system,
                    task_snapshot: None,
                    service_snapshot: Some(entry.clone()),
                }),
        };
        self.pending = pending;
    }

    pub fn cancel_toggle(&mut self) {
        self.pending = None;
    }

    pub fn confirm_toggle(&mut self) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        if self.has_active_jobs() {
            self.set_error(
                "Дождитесь завершения текущей операции и подтвердите заново.".to_owned(),
            );
            return;
        }
        let matched = match pending.tab {
            StartupTab::Run => {
                let unchanged = self
                    .run
                    .rows()
                    .and_then(|rows| rows.get(pending.index))
                    .is_some_and(|entry| {
                        entry.title == pending.title
                            && entry.command == pending.command
                            && entry.enabled != pending.enabling
                    });
                if unchanged {
                    self.toggle_run(pending.index);
                }
                unchanged
            }
            StartupTab::Tasks => {
                if let Some(expected) = pending.task_snapshot
                    && self
                        .tasks
                        .rows()
                        .into_iter()
                        .flatten()
                        .any(|entry| expected.same_reviewed_action(entry, pending.enabling))
                {
                    self.toggle_task(expected, pending.enabling);
                    true
                } else {
                    false
                }
            }
            StartupTab::Services => {
                if let Some(expected) = pending.service_snapshot
                    && self
                        .services
                        .rows()
                        .into_iter()
                        .flatten()
                        .any(|entry| expected.same_reviewed_action(entry, pending.enabling))
                {
                    self.toggle_service(expected, pending.enabling);
                    true
                } else {
                    false
                }
            }
        };
        if !matched {
            self.set_error("Запись изменилась; обновите список и подтвердите заново.".to_owned());
        }
    }

    fn toggle_run(&mut self, index: usize) {
        let Some(entry) = self.run.rows().and_then(|rows| rows.get(index)).cloned() else {
            return;
        };
        self.toggle_job = Some(Job::spawn(
            "chipclean-startup-toggle",
            move |_cancel, tx| {
                let result = startup::toggle_entry(&entry).map_err(|err| err.to_string());
                let _ = tx.send(ToggleEvent::Done {
                    tab: StartupTab::Run,
                    result,
                });
            },
        ));
    }

    fn toggle_task(&mut self, expected: TaskEntry, desired: bool) {
        self.toggle_job = Some(Job::spawn(
            "chipclean-startup-toggle",
            move |_cancel, tx| {
                let result =
                    tasks::set_task_enabled(&expected, desired).map_err(|err| err.to_string());
                let _ = tx.send(ToggleEvent::Done {
                    tab: StartupTab::Tasks,
                    result,
                });
            },
        ));
    }

    fn toggle_service(&mut self, expected: ServiceEntry, desired: bool) {
        self.toggle_job = Some(Job::spawn(
            "chipclean-startup-toggle",
            move |_cancel, tx| {
                let result =
                    services::toggle_service(&expected, desired).map_err(|err| err.to_string());
                let _ = tx.send(ToggleEvent::Done {
                    tab: StartupTab::Services,
                    result,
                });
            },
        ));
    }

    fn poll_toggle(&mut self) {
        let (events, disconnected) = job::drain(&self.toggle_job);
        let mut finished = false;
        let mut reload_tab = None;
        for event in events {
            finished = true;
            match event {
                ToggleEvent::Done { tab, result } => {
                    match result {
                        Ok(message) => self.set_ok(message),
                        Err(err) => self.set_error(err),
                    }
                    reload_tab = Some(tab);
                }
            }
        }
        if !finished && !disconnected {
            return;
        }
        if let Some(mut job) = self.toggle_job.take() {
            job.finish();
        }
        if !finished {
            self.set_error("Операция прервана: поток завершился неожиданно.".to_owned());
        }
        match reload_tab {
            Some(StartupTab::Run) => self.reload_run(),
            Some(StartupTab::Tasks) => self.reload_tasks(),
            Some(StartupTab::Services) => self.reload_services(),
            None => {}
        }
    }

    pub fn total_count(&self, tab: StartupTab) -> Option<usize> {
        match tab {
            StartupTab::Run => self.run.rows().map(<[_]>::len),
            StartupTab::Tasks => self.tasks.rows().map(<[_]>::len),
            StartupTab::Services => self.services.rows().map(<[_]>::len),
        }
    }

    pub fn counts(&self, tab: StartupTab) -> Option<(usize, usize)> {
        let active = match tab {
            StartupTab::Run => self.run.rows()?.iter().filter(|e| e.enabled).count(),
            StartupTab::Tasks => self.tasks.rows()?.iter().filter(|e| e.enabled).count(),
            StartupTab::Services => self.services.rows()?.iter().filter(|e| e.enabled).count(),
        };
        Some((active, self.total_count(tab)? - active))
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
mod tests {
    use super::*;
    use crate::core::{
        registry::RegistryHive,
        startup::{StartupEntry, StartupEntryKind, StartupSource},
    };

    fn run_entry() -> StartupEntry {
        StartupEntry {
            title: "Test App".to_owned(),
            command: r"C:\Test\app.exe".to_owned(),
            source: StartupSource::HkcuRun,
            enabled: true,
            kind: StartupEntryKind::Registry {
                hive: RegistryHive::CurrentUser,
                key_path: r"Software\Microsoft\Windows\CurrentVersion\Run".to_owned(),
                value_name: "Test App".to_owned(),
            },
        }
    }

    #[test]
    fn run_toggle_requires_confirmation() {
        let mut state = StartupState::new();
        state.run = SourceList::Ready(vec![run_entry()]);

        state.request_toggle(0);

        let pending = state.pending.as_ref().expect("pending toggle");
        assert_eq!(pending.tab, StartupTab::Run);
        assert!(!pending.enabling);
        assert!(state.message.is_none());
    }

    #[test]
    fn run_toggle_is_dropped_when_the_entry_changed() {
        let mut state = StartupState::new();
        state.run = SourceList::Ready(vec![run_entry()]);
        state.request_toggle(0);
        let mut changed = run_entry();
        changed.title = "Other".to_owned();
        state.run = SourceList::Ready(vec![changed]);

        state.confirm_toggle();

        assert!(state.pending.is_none());
        assert!(
            state
                .message
                .as_ref()
                .is_some_and(|message| message.is_error)
        );
    }
    #[test]
    fn replaced_task_definition_never_starts_a_toggle_worker() {
        let mut state = StartupState::new();
        state.tab = StartupTab::Tasks;
        let mut task = TaskEntry {
            title: "Fixture".into(),
            path: r"\Fixture".into(),
            command: "fixture.exe /old".into(),
            status: "Ready".into(),
            enabled: true,
            system: false,
            definition: Some([1; 32]),
        };
        state.tasks = SourceList::Ready(vec![task.clone()]);
        state.request_toggle(0);
        assert!(
            state
                .pending
                .as_ref()
                .is_some_and(|pending| !pending.enabling && pending.command.contains("/old"))
        );
        task.definition = Some([2; 32]);
        state.tasks = SourceList::Ready(vec![task.clone()]);
        state.confirm_toggle();
        assert!(!state.has_active_jobs());
        assert!(state.message.as_ref().is_some_and(|msg| msg.is_error));
        state.request_toggle(0);
        task.enabled = false;
        state.tasks = SourceList::Ready(vec![task]);
        state.confirm_toggle();
        assert!(!state.has_active_jobs());
        assert!(state.message.as_ref().is_some_and(|msg| msg.is_error));
    }
}
