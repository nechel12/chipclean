//! Explicit schedule edits, separate persisted permission and observed task
//! state, and no Task Scheduler COM calls on the paint/event thread.
use crate::{
    config::{self, Settings},
    core::{
        job::{self, Job},
        schedule::{self, TaskStatus},
    },
    i18n::tr,
};
use anyhow::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Draft {
    pub(crate) daily: bool,
    pub(crate) logon: bool,
    pub(crate) hour: u32,
    pub(crate) minute: u32,
}
impl Draft {
    pub(crate) fn from_settings(settings: &Settings) -> Self {
        Self {
            daily: settings.background_cleanup_enabled,
            logon: settings.startup_check_enabled,
            hour: settings.background_cleanup_hour,
            minute: settings.background_cleanup_minute,
        }
    }
    fn write_to(self, settings: &mut Settings) {
        settings.background_cleanup_enabled = self.daily;
        settings.startup_check_enabled = self.logon;
        settings.background_cleanup_hour = self.hour;
        settings.background_cleanup_minute = self.minute;
    }
    pub(crate) fn matches(self, observation: &Observation) -> bool {
        matches_task(
            &observation.daily,
            self.daily,
            Some((self.hour, self.minute)),
        ) && matches_task(&observation.logon, self.logon, None)
    }
}

type StatusResult = std::result::Result<Option<TaskStatus>, String>;
pub(crate) struct Observation {
    pub(crate) daily: StatusResult,
    pub(crate) logon: StatusResult,
    pub(crate) time: String,
}

fn matches_task(actual: &StatusResult, enabled: bool, time: Option<(u32, u32)>) -> bool {
    match actual {
        Ok(Some(status)) => enabled && status.expected(time),
        Ok(None) => !enabled,
        Err(_) => false,
    }
}

fn read_tasks() -> Observation {
    if let Err(err) = crate::win::unelevated::verify_current_interactive_actor() {
        let detail = format!("{err:#}");
        return Observation {
            daily: Err(detail.clone()),
            logon: Err(detail),
            time: chrono::Local::now().format("%H:%M:%S").to_string(),
        };
    }
    let read = |name| schedule::task_status(name).map_err(|err| format!("{err:#}"));
    Observation {
        daily: read(schedule::TASK_NAME),
        logon: read(schedule::TASK_STARTUP_NAME),
        time: chrono::Local::now().format("%H:%M:%S").to_string(),
    }
}

struct Applied {
    observation: Observation,
    failures: Vec<String>,
}

fn verify_off_permission(
    expected_off: &Settings,
    read: impl FnOnce() -> Result<Settings>,
) -> Result<()> {
    let saved = read()?;
    if saved != *expected_off || saved.background_cleanup_enabled || saved.startup_check_enabled {
        anyhow::bail!("Accepted unattended-cleanup stop or settings snapshot changed");
    }
    Ok(())
}

fn checked_task_guard(expected_off: &Settings) -> Result<()> {
    crate::win::unelevated::verify_current_interactive_actor()?;
    if !crate::win::elevation::is_elevated() {
        anyhow::bail!(
            "{}",
            tr(
                "Нужны права администратора",
                "Administrator privileges are required"
            )
        );
    }
    // A missing file is not a real saved stop. This guard runs at the actual
    // external mutation, including after deletion and before registering anew.
    verify_off_permission(expected_off, config::load_existing_checked)
}

fn apply_tasks(draft: Draft, expected_off: &Settings) -> Applied {
    let mut failures = Vec::new();
    let guard = || checked_task_guard(expected_off);
    for (name, result) in [
        (
            schedule::TASK_NAME,
            guard().and_then(|_| {
                schedule::apply_enabled(draft.daily, draft.hour, draft.minute, &guard)
            }),
        ),
        (
            schedule::TASK_STARTUP_NAME,
            guard().and_then(|_| schedule::apply_startup_check_enabled(draft.logon, &guard)),
        ),
    ] {
        if let Err(err) = result {
            failures.push(format!("{name}: {err:#}"));
        }
    }
    Applied {
        observation: read_tasks(),
        failures,
    }
}

fn save_verified_settings(before: &Settings, after: &Settings) -> Result<()> {
    crate::win::unelevated::verify_current_interactive_actor()?;
    config::save_if_current(before, after)
}

fn save_verified_existing_settings(before: &Settings, after: &Settings) -> Result<()> {
    crate::win::unelevated::verify_current_interactive_actor()?;
    config::save_existing_if_current(before, after)
}

fn read_verified_existing_settings() -> Result<Settings> {
    crate::win::unelevated::verify_current_interactive_actor()?;
    config::load_existing_checked()
}

// Never treat an unsaved UI edit as the next confirmed snapshot. In
// particular, language edits must not restore stale unattended permissions.
fn persist_ui_edit(
    settings: &mut Settings,
    before: &Settings,
    applying: bool,
    verified: &mut bool,
    save: impl FnOnce(&Settings, &Settings) -> Result<()>,
    read: impl FnOnce() -> Result<Settings>,
) -> Result<()> {
    if applying || !*verified {
        *settings = before.clone();
        anyhow::bail!(
            "Settings cannot be changed while an accepted schedule is applying or the saved state is unknown"
        );
    }
    if let Err(err) = save(before, settings) {
        *settings = before.clone();
        match read() {
            Ok(actual) => {
                *settings = actual;
                *verified = true;
            }
            Err(_) => *verified = false,
        }
        // Even a successful recovery does not approve the attempted edit or
        // a schedule Apply submitted in the same frame.
        return Err(err);
    }
    Ok(())
}

// Durable off-intent is a precondition to touching the scheduler. A failure
// leaves the in-memory settings unchanged and prevents starting a worker.
fn disable_before_apply(
    current: &mut Settings,
    save: impl FnOnce(&Settings, &Settings) -> Result<()>,
) -> Result<()> {
    let mut off = current.clone();
    off.background_cleanup_enabled = false;
    off.startup_check_enabled = false;
    save(current, &off)?;
    *current = off;
    Ok(())
}

fn confirm_applied(
    settings: &mut Settings,
    expected_off: &Settings,
    desired: Draft,
    applied: &Applied,
    save: impl FnOnce(&Settings, &Settings) -> Result<()>,
) -> Result<()> {
    if !applied.failures.is_empty() || !desired.matches(&applied.observation) {
        anyhow::bail!("Task registration was not confirmed");
    }
    let off = Draft::from_settings(settings);
    if off.daily || off.logon || *settings != *expected_off {
        anyhow::bail!("Unattended cleanup settings changed during scheduling");
    }
    let mut next = settings.clone();
    desired.write_to(&mut next);
    save(settings, &next)?;
    *settings = next;
    Ok(())
}

enum Event {
    Read(Observation),
    Applied {
        desired: Draft,
        expected_off: Settings,
        result: Applied,
    },
}

pub(crate) struct ScheduleState {
    pub(crate) draft: Draft,
    pub(crate) observation: Option<Observation>,
    pub(crate) message: Option<String>,
    pub(crate) settings_verified: bool,
    job: Option<Job<Event>>,
    applying: bool,
    checked: bool,
}

impl ScheduleState {
    pub(crate) fn new(settings: &Settings) -> Self {
        Self {
            draft: Draft::from_settings(settings),
            observation: None,
            message: None,
            settings_verified: true,
            job: None,
            applying: false,
            checked: false,
        }
    }
    pub(crate) fn is_busy(&self) -> bool {
        self.job.is_some()
    }
    pub(crate) fn is_applying(&self) -> bool {
        self.applying
    }
    pub(crate) fn has_close_review(&self, settings: &Settings) -> bool {
        self.draft != Draft::from_settings(settings)
    }
    pub(crate) fn ensure_checked(&mut self) {
        if !self.checked {
            self.refresh();
        }
    }
    pub(crate) fn refresh(&mut self) {
        if self.is_busy() {
            return;
        }
        self.checked = true;
        self.job = Some(Job::spawn("chipclean-schedule-read", |_, tx| {
            let _ = tx.send(Event::Read(read_tasks()));
        }));
    }
    fn recover_saved_settings(&mut self, settings: &mut Settings) {
        let actual = read_verified_existing_settings();
        match actual {
            Ok(actual) => {
                if settings.lang != actual.lang {
                    crate::i18n::set_lang_force(crate::i18n::Lang::from_code(&actual.lang));
                }
                *settings = actual;
                self.settings_verified = true;
            }
            Err(_) => self.settings_verified = false,
        }
    }

    pub(crate) fn save_ui_edit(
        &mut self,
        settings: &mut Settings,
        before: &Settings,
    ) -> Result<()> {
        persist_ui_edit(
            settings,
            before,
            self.applying,
            &mut self.settings_verified,
            save_verified_settings,
            read_verified_existing_settings,
        )
    }

    pub(crate) fn apply(&mut self, settings: &mut Settings) {
        if self.is_busy() || !self.settings_verified {
            return;
        }
        let desired = self.draft;
        if desired.hour > 23 || desired.minute > 59 {
            return;
        }
        if !crate::win::elevation::is_elevated() {
            self.message = Some(
                tr(
                    "Нужны права администратора",
                    "Administrator privileges are required",
                )
                .to_owned(),
            );
            return;
        }
        if let Err(err) = crate::win::unelevated::verify_current_interactive_actor() {
            self.message = Some(format!("{err:#}"));
            return;
        }
        let result = disable_before_apply(settings, save_verified_settings);
        if let Err(err) = result {
            self.recover_saved_settings(settings);
            self.message = Some(format!(
                "{}\n{err:#}",
                tr(
                    "Не удалось подтвердить сохранение запрета фоновой очистки; задачи не изменялись. Проверьте настройки.",
                    "Could not confirm saving the unattended-cleanup stop; tasks were not changed. Check settings.",
                )
            ));
            return;
        }
        self.settings_verified = true;
        self.applying = true;
        self.checked = true;
        self.message = None;
        self.observation = None;
        let expected_off = settings.clone();
        self.job = Some(Job::spawn("chipclean-schedule-apply", move |_, tx| {
            let result = apply_tasks(desired, &expected_off);
            let _ = tx.send(Event::Applied {
                desired,
                expected_off,
                result,
            });
        }));
    }

    pub(crate) fn poll(&mut self, settings: &mut Settings) {
        let (events, disconnected) = job::drain(&self.job);
        if events.is_empty() && !disconnected {
            return;
        }
        let received = !events.is_empty();
        for event in events {
            match event {
                Event::Read(observation) => self.observation = Some(observation),
                Event::Applied {
                    desired,
                    expected_off,
                    result,
                } => {
                    match confirm_applied(
                        settings,
                        &expected_off,
                        desired,
                        &result,
                        save_verified_existing_settings,
                    ) {
                        Ok(()) => {
                            self.message = Some(
                                tr(
                                    "Расписание подтверждено и сохранено.",
                                    "The schedule was verified and saved.",
                                )
                                .to_owned(),
                            )
                        }
                        Err(err) => {
                            self.recover_saved_settings(settings);
                            let mut details = result.failures.join("\n");
                            if !details.is_empty() {
                                details.push('\n');
                            }
                            details.push_str(&format!("{err:#}"));
                            self.message = Some(format!(
                                "{}\n{details}",
                                tr(
                                    "Расписание не подтверждено. Перед изменением задач был сохранён запрет на фоновую очистку; окончательное состояние проверьте в настройках и Планировщике заданий.",
                                    "The schedule was not verified. Permission for unattended cleanup was saved as off before changing tasks; check settings and Task Scheduler for the final state.",
                                )
                            ));
                        }
                    }
                    self.observation = Some(result.observation);
                }
            }
        }
        if !received {
            if self.applying {
                self.recover_saved_settings(settings);
            }
            self.observation = None;
            self.message = Some(
                tr(
                    "Проверка расписания прервана. Статус задач неизвестен.",
                    "Schedule check interrupted. Task status is unknown.",
                )
                .to_owned(),
            );
        }
        if let Some(mut job) = self.job.take() {
            job.finish();
        }
        self.applying = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    fn requested() -> Draft {
        Draft {
            daily: true,
            logon: false,
            hour: 3,
            minute: 45,
        }
    }
    fn valid_observation() -> Observation {
        Observation {
            daily: Ok(Some(TaskStatus {
                enabled: true,
                legacy: false,
                daily_time: Some((3, 45)),
            })),
            logon: Ok(None),
            time: "fixture".into(),
        }
    }

    #[test]
    fn unapplied_draft_is_a_close_review_item_not_an_active_worker() {
        let settings = Settings::default();
        let mut state = ScheduleState::new(&settings);
        assert!(!state.is_busy());
        assert!(!state.has_close_review(&settings));
        state.draft.daily = true;
        assert!(state.has_close_review(&settings));
        assert!(!state.is_busy());
        state.draft = Draft::from_settings(&settings);
        assert!(!state.has_close_review(&settings));
    }

    #[test]
    fn worker_refuses_task_changes_if_durable_off_permission_is_missing_or_stale() {
        let expected = Settings::default();
        for saved in [
            Settings {
                background_cleanup_enabled: true,
                ..expected.clone()
            },
            Settings {
                startup_check_enabled: true,
                ..expected.clone()
            },
            Settings {
                downloads_older_than_days: 85,
                ..expected.clone()
            },
        ] {
            assert!(verify_off_permission(&expected, || Ok(saved)).is_err());
        }
        assert!(
            verify_off_permission(&expected, || anyhow::bail!("fixture: missing settings"))
                .is_err()
        );
        assert!(verify_off_permission(&expected, || Ok(expected.clone())).is_ok());
    }

    #[test]
    fn failed_ui_edit_recovers_confirmed_state_but_never_approves_same_frame_apply() {
        let before = Settings {
            background_cleanup_enabled: true,
            ..Default::default()
        };
        let mut attempted = Settings {
            lang: "en".into(),
            ..before.clone()
        };
        let external = Settings {
            background_cleanup_enabled: false,
            ..before.clone()
        };
        let mut verified = true;
        let result = persist_ui_edit(
            &mut attempted,
            &before,
            false,
            &mut verified,
            |old, new| {
                assert_eq!(old, &before);
                assert_eq!(new.lang, "en");
                anyhow::bail!("stale")
            },
            || Ok(external.clone()),
        );
        assert!(result.is_err() && verified);
        assert_eq!(attempted, external);
        let mut unconfirmed = Settings {
            lang: "en".into(),
            ..external.clone()
        };
        let result = persist_ui_edit(
            &mut unconfirmed,
            &external,
            false,
            &mut verified,
            |_, _| anyhow::bail!("write failed"),
            || anyhow::bail!("read failed"),
        );
        assert!(result.is_err() && !verified);
        assert_eq!(unconfirmed, external);
        let result = persist_ui_edit(
            &mut unconfirmed,
            &external,
            false,
            &mut verified,
            |_, _| panic!("unknown state must not save"),
            || panic!("unknown state must not reload"),
        );
        assert!(result.is_err());
    }

    #[test]
    fn ordinary_ui_save_cannot_modify_accepted_off_snapshot_while_worker_is_running() {
        let before = Settings::default();
        let mut edited = Settings {
            lang: "en".into(),
            ..before.clone()
        };
        let mut verified = true;
        assert!(
            persist_ui_edit(
                &mut edited,
                &before,
                true,
                &mut verified,
                |_, _| panic!("pending schedule worker must not be overwritten"),
                || panic!("do not change accepted snapshot during apply")
            )
            .is_err()
        );
        assert_eq!(edited, before);
        assert!(verified);
    }
    #[test]
    fn off_intent_must_be_saved_before_worker_and_never_appears_unsaved() {
        let mut current = Settings {
            background_cleanup_enabled: true,
            startup_check_enabled: true,
            ..Default::default()
        };
        let before = current.clone();
        let calls = Cell::new(0);
        assert!(
            disable_before_apply(&mut current, |old, next| {
                assert_eq!(old, &before);
                assert!(!next.background_cleanup_enabled && !next.startup_check_enabled);
                calls.set(calls.get() + 1);
                anyhow::bail!("fixture: write failed")
            })
            .is_err()
        );
        assert_eq!(current, before);
        assert_eq!(calls.get(), 1);
        assert!(disable_before_apply(&mut current, |_, _| Ok(())).is_ok());
        assert!(!current.background_cleanup_enabled && !current.startup_check_enabled);
    }

    #[test]
    fn incorrect_or_unknown_readback_cannot_enable_unattended_cleanup() {
        let desired = requested();
        let mut current = Settings::default();
        for bad in [
            Observation {
                daily: Ok(None),
                ..valid_observation()
            },
            Observation {
                daily: Err("access denied".into()),
                ..valid_observation()
            },
            Observation {
                daily: Ok(Some(TaskStatus {
                    enabled: true,
                    legacy: true,
                    daily_time: Some((3, 45)),
                })),
                ..valid_observation()
            },
            Observation {
                daily: Ok(Some(TaskStatus {
                    enabled: true,
                    legacy: false,
                    daily_time: Some((4, 45)),
                })),
                ..valid_observation()
            },
            Observation {
                logon: Ok(Some(TaskStatus {
                    enabled: false,
                    legacy: false,
                    daily_time: None,
                })),
                ..valid_observation()
            },
        ] {
            let result = Applied {
                observation: bad,
                failures: vec![],
            };
            assert!(
                confirm_applied(
                    &mut current,
                    &Settings::default(),
                    desired,
                    &result,
                    |_, _| panic!("must not save")
                )
                .is_err()
            );
        }
        let good = Applied {
            observation: valid_observation(),
            failures: vec![],
        };
        assert!(
            confirm_applied(
                &mut current,
                &Settings::default(),
                desired,
                &good,
                |_, _| anyhow::bail!("write failure")
            )
            .is_err()
        );
        assert!(!current.background_cleanup_enabled);
        assert!(
            confirm_applied(
                &mut current,
                &Settings::default(),
                desired,
                &good,
                |_, _| Ok(())
            )
            .is_ok()
        );
        assert_eq!(Draft::from_settings(&current), desired);
    }

    #[test]
    fn externally_changed_confirmed_snapshot_cannot_enable_even_with_matching_tasks() {
        let mut changed = Settings {
            lang: "en".into(),
            ..Default::default()
        };
        let expected_off = Settings::default();
        let result = Applied {
            observation: valid_observation(),
            failures: vec![],
        };
        assert!(
            confirm_applied(
                &mut changed,
                &expected_off,
                requested(),
                &result,
                |_, _| panic!("stale accepted intent")
            )
            .is_err()
        );
        assert!(!changed.background_cleanup_enabled);
    }

    #[test]
    fn no_success_based_only_on_matching_readback_after_an_operation_error() {
        let result = Applied {
            observation: valid_observation(),
            failures: vec!["operation failed".into()],
        };
        assert!(
            confirm_applied(
                &mut Settings::default(),
                &Settings::default(),
                requested(),
                &result,
                |_, _| panic!("must not save")
            )
            .is_err()
        );
    }
}
