use std::collections::{HashMap, HashSet};

use crate::core::{
    job::{self, Job},
    reg_file,
    registry_editor::{self, EditorHive},
    registry_snapshots::{self, SnapshotDiff, SnapshotMeta, SnapshotRoot},
};

pub struct Message {
    pub text: String,
    pub is_error: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    Create,
    Compare,
    Restore,
}

enum Event {
    Created(Result<SnapshotMeta, String>),
    Compared(Result<SnapshotDiff, String>),
    Restored(Result<(usize, usize), String>),
}

pub struct SnapshotState {
    pub roots: Vec<SnapshotRoot>,
    pub custom_roots: Vec<SnapshotRoot>,
    pub custom_hive: EditorHive,
    pub custom_path: String,
    pub selected_roots: HashSet<String>,
    pub name: String,
    pub snapshots: Vec<SnapshotMeta>,
    sizes: HashMap<String, u64>,
    pub selected: Option<String>,
    pub diff: Option<SnapshotDiff>,
    pub pending_delete: Option<SnapshotMeta>,
    pub pending_restore: Option<SnapshotMeta>,
    restore_bound: Option<super::registry_policy::BoundView>,
    pub restore_ack: bool,
    pub message: Option<Message>,
    loaded: bool,
    job: Option<Job<Event>>,
    busy: Option<Busy>,
}

impl SnapshotState {
    pub fn new() -> Self {
        let roots = registry_snapshots::root_options();
        let selected_roots = roots
            .first()
            .map(|root| HashSet::from([root.display()]))
            .unwrap_or_default();
        Self {
            roots,
            custom_roots: Vec::new(),
            custom_hive: EditorHive::Hkcu,
            custom_path: String::new(),
            selected_roots,
            name: String::new(),
            snapshots: Vec::new(),
            sizes: HashMap::new(),
            selected: None,
            diff: None,
            pending_delete: None,
            pending_restore: None,
            restore_bound: None,
            restore_ack: false,
            message: None,
            loaded: false,
            job: None,
            busy: None,
        }
    }

    pub fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.reload();
    }

    pub fn reload(&mut self) {
        match registry_snapshots::list_snapshots() {
            Ok(snapshots) => {
                if self
                    .selected
                    .as_ref()
                    .is_some_and(|selected| !snapshots.iter().any(|meta| &meta.id == selected))
                {
                    self.selected = None;
                }
                self.snapshots = snapshots;
                self.sizes = self
                    .snapshots
                    .iter()
                    .map(|meta| {
                        (
                            meta.id.clone(),
                            registry_snapshots::snapshot_size(meta).unwrap_or(0),
                        )
                    })
                    .collect();
            }
            Err(err) => self.set_error(err.to_string()),
        }
    }

    pub fn toggle_root(&mut self, root: &SnapshotRoot) {
        let key = root.display();
        if !self.selected_roots.remove(&key) {
            self.selected_roots.insert(key);
        }
    }

    pub fn is_root_selected(&self, root: &SnapshotRoot) -> bool {
        self.selected_roots.contains(&root.display())
    }

    pub fn add_custom_root(&mut self) {
        if self.is_busy() {
            return;
        }
        let typed = self.custom_path.trim().trim_matches('\\');
        let (hive, path) = if typed.is_empty() {
            (self.custom_hive, String::new())
        } else if let Some(hive) = reg_file::parse_hive(typed) {
            (hive, String::new())
        } else if let Some((hive, path)) = reg_file::parse_key_path(typed) {
            (hive, path)
        } else {
            (self.custom_hive, typed.to_owned())
        };

        if !path.is_empty()
            && registry_editor::with_view(registry_editor::RegistryView::Native, || {
                registry_editor::open_key(hive, &path)
            })
            .is_err()
        {
            self.set_error(format!(
                "Раздел {} не найден.",
                registry_editor::full_path(hive, &path)
            ));
            return;
        }

        let label = if path.is_empty() {
            "Весь улей".to_owned()
        } else {
            "Своя ветка".to_owned()
        };
        let root = SnapshotRoot {
            hive: hive.short().to_owned(),
            path,
            label,
        };
        let identity = root.display();
        if self
            .roots
            .iter()
            .chain(self.custom_roots.iter())
            .any(|existing| existing.display() == identity)
        {
            self.selected_roots.insert(identity);
            self.custom_path.clear();
            self.set_ok("Эта ветка уже в списке и отмечена.".to_owned());
            return;
        }

        self.selected_roots.insert(identity);
        self.custom_roots.push(root);
        self.custom_path.clear();
        self.message = None;
    }

    pub fn remove_custom_root(&mut self, root: &SnapshotRoot) {
        if self.is_busy() {
            return;
        }
        let identity = root.display();
        self.custom_roots
            .retain(|existing| existing.display() != identity);
        self.selected_roots.remove(&identity);
    }

    pub fn create(&mut self) {
        if self.is_busy() {
            return;
        }
        let mut seen = HashSet::new();
        let roots: Vec<SnapshotRoot> = self
            .roots
            .iter()
            .chain(self.custom_roots.iter())
            .filter(|root| self.is_root_selected(root))
            .filter(|root| seen.insert(root.display()))
            .cloned()
            .collect();
        if roots.is_empty() {
            self.set_error("Выберите хотя бы один раздел для снимка.".to_owned());
            return;
        }

        let name = self.name.clone();
        self.busy = Some(Busy::Create);
        self.job = Some(Job::spawn(
            "chipclean-snapshot-create",
            move |cancel, tx| {
                let result = registry_snapshots::create_snapshot(&name, &roots, &cancel)
                    .map_err(|err| err.to_string());
                let _ = tx.send(Event::Created(result));
            },
        ));
    }

    pub fn can_cancel(&self) -> bool {
        matches!(self.busy, Some(Busy::Create | Busy::Compare))
    }

    pub fn cancel(&mut self) {
        // Restoration has already accepted the write operation. Its worker
        // does not support cancellation; never send a misleading request.
        if !self.can_cancel() {
            return;
        }
        if let Some(job) = &self.job {
            job.cancel();
            if self.busy == Some(Busy::Compare) {
                self.diff = None;
                self.message = None;
            }
        }
    }

    pub fn cancel_comparison_for_close(&mut self) {
        if self.busy == Some(Busy::Compare) {
            self.cancel();
        }
    }

    pub fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    pub fn busy_label(&self) -> Option<&'static str> {
        self.busy.map(|busy| match busy {
            Busy::Create => crate::i18n::tr("Создание снимка…", "Creating snapshot…"),
            Busy::Compare if self.job.as_ref().is_some_and(Job::cancel_requested) => {
                crate::i18n::tr("Отмена сравнения…", "Cancelling comparison…")
            }
            Busy::Compare => crate::i18n::tr(
                "Сравнение снимка с реестром…",
                "Comparing snapshot with the registry…",
            ),
            Busy::Restore => {
                crate::i18n::tr("Восстановление из снимка…", "Restoring from snapshot…")
            }
        })
    }

    pub fn poll(&mut self) {
        let (events, disconnected) = job::drain(&self.job);
        // A result queued before a cancellation request must not be presented
        // as a current comparison after cancellation.
        let comparison_cancelled = self.busy == Some(Busy::Compare)
            && self.job.as_ref().is_some_and(Job::cancel_requested);
        let mut finished = false;
        for event in events {
            match event {
                Event::Created(result) => {
                    self.created(result);
                    finished = true;
                }
                Event::Compared(result) => {
                    if comparison_cancelled {
                        self.comparison_cancelled();
                    } else {
                        self.compared(result);
                    }
                    finished = true;
                }
                Event::Restored(result) => {
                    self.restored(result);
                    finished = true;
                }
            }
        }

        if !finished && !disconnected {
            return;
        }
        if let Some(mut job) = self.job.take() {
            job.finish();
        }
        let was_comparing = self.busy == Some(Busy::Compare);
        self.busy = None;
        if !finished {
            if was_comparing {
                self.diff = None;
                self.set_error(
                    crate::i18n::tr(
                        "Сравнение прервано: поток завершился без результата.",
                        "Comparison stopped: the worker ended without a result.",
                    )
                    .to_owned(),
                );
            } else {
                self.set_error("Операция прервана: поток завершился неожиданно.".to_owned());
            }
        }
    }

    fn created(&mut self, result: Result<SnapshotMeta, String>) {
        match result {
            Ok(meta) => {
                let label = meta.name.clone();
                self.name.clear();
                self.diff = None;
                self.reload();
                self.selected = Some(meta.id);
                self.set_ok(format!("Снимок создан: {label}"));
            }
            Err(err) => self.set_error(err),
        }
    }

    pub fn select(&mut self, id: String) {
        if self.is_busy() {
            return;
        }
        if self.selected.as_deref() != Some(id.as_str()) {
            self.message = None;
        }
        self.selected = Some(id);
        self.diff = None;
    }

    pub fn compare(&mut self) {
        self.compare_with(|meta| {
            Job::spawn("chipclean-snapshot-compare", move |cancel, tx| {
                let result =
                    registry_snapshots::compare(&meta, &cancel).map_err(|err| err.to_string());
                let _ = tx.send(Event::Compared(result));
            })
        });
    }

    fn compare_with(&mut self, spawn: impl FnOnce(SnapshotMeta) -> Job<Event>) {
        if self.is_busy() {
            return;
        }
        // Old observations no longer describe the comparison being requested.
        // Clear the card and its previous status before even checking selection.
        self.diff = None;
        self.message = None;
        let Some(meta) = self.selected_meta().cloned() else {
            self.set_error(crate::i18n::tr("Выберите снимок.", "Select a snapshot.").to_owned());
            return;
        };
        self.busy = Some(Busy::Compare);
        self.job = Some(spawn(meta));
    }

    fn compared(&mut self, result: Result<SnapshotDiff, String>) {
        self.diff = None;
        match result {
            Ok(diff) => {
                // There is one result display, the comparison card. It can
                // distinguish complete, incomplete, and truncated reports.
                self.message = None;
                self.diff = Some(diff);
            }
            Err(err) => self.set_error(crate::trf!(
                "Не удалось завершить сравнение: {}",
                "Could not finish the comparison: {}",
                err
            )),
        }
    }

    fn comparison_cancelled(&mut self) {
        self.diff = None;
        self.set_error(
            crate::i18n::tr(
                "Сравнение отменено. Результат не сохранён.",
                "Comparison cancelled. No result was retained.",
            )
            .to_owned(),
        );
    }

    pub fn request_restore(&mut self, meta: &SnapshotMeta) {
        if self.is_busy() {
            return;
        }
        if meta.backups.is_empty() {
            self.set_error(
                "В этом снимке нет полной .reg-копии; восстановление недоступно.".to_owned(),
            );
            return;
        }
        self.cancel_restore();
        let authority = super::registry_policy::Actor::current()
            .and_then(|actor| registry_snapshots::snapshot_restore_bound(meta, actor));
        let bound = match authority {
            Ok(bound) => bound,
            Err(err) => {
                self.set_error(err.to_string());
                return;
            }
        };
        self.restore_bound = Some(bound);
        self.pending_restore = Some(meta.clone());
        self.restore_ack = false;
    }

    pub fn cancel_restore(&mut self) {
        self.pending_restore = None;
        self.restore_bound = None;
        self.restore_ack = false;
    }

    pub fn confirm_restore(&mut self) {
        if !self.restore_ack || self.is_busy() {
            return;
        }
        let Some(meta) = self.pending_restore.take() else {
            return;
        };
        let Some(bound) = self.restore_bound.take() else {
            self.set_error(super::registry_policy::manual_blocked().to_owned());
            return;
        };
        self.restore_ack = false;
        self.busy = Some(Busy::Restore);
        self.job = Some(Job::spawn(
            "chipclean-snapshot-restore",
            move |_cancel, tx| {
                let result = registry_snapshots::restore_snapshot(&meta, &bound)
                    .map_err(|err| err.to_string());
                let _ = tx.send(Event::Restored(result));
            },
        ));
    }

    fn restored(&mut self, result: Result<(usize, usize), String>) {
        match result {
            Ok((restored, errors)) => {
                self.diff = None;
                self.reload();
                self.set_ok(format!(
                    "Снимок восстановлен: разделов {restored}, ошибок {errors}."
                ));
            }
            Err(err) => self.set_error(err),
        }
    }

    pub fn request_delete(&mut self) {
        if self.is_busy() {
            return;
        }
        if let Some(meta) = self.selected_meta().cloned() {
            self.pending_delete = Some(meta);
        }
    }

    pub fn cancel_delete(&mut self) {
        self.pending_delete = None;
    }

    pub fn confirm_delete(&mut self) {
        let Some(meta) = self.pending_delete.take() else {
            return;
        };
        if self.is_busy() {
            return;
        }
        match registry_snapshots::delete_snapshot(&meta) {
            Ok(()) => {
                self.diff = None;
                self.selected = None;
                self.reload();
                self.set_ok("Снимок удалён.".to_owned());
            }
            Err(err) => self.set_error(err.to_string()),
        }
    }

    pub fn selected_meta(&self) -> Option<&SnapshotMeta> {
        let id = self.selected.as_ref()?;
        self.snapshots.iter().find(|meta| &meta.id == id)
    }

    pub fn snapshot_size(&self, meta: &SnapshotMeta) -> u64 {
        self.sizes.get(&meta.id).copied().unwrap_or(0)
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

    #[test]
    fn full_hive_custom_root_uses_an_empty_path() {
        let mut state = SnapshotState::new();
        state.custom_hive = EditorHive::Hklm;
        state.add_custom_root();

        assert_eq!(state.custom_roots.len(), 1);
        assert_eq!(state.custom_roots[0].display(), "HKLM");
        assert!(state.is_root_selected(&state.custom_roots[0]));
    }

    #[test]
    fn typed_hive_name_means_the_whole_hive() {
        let mut state = SnapshotState::new();
        state.custom_hive = EditorHive::Hklm;
        state.custom_path = "HKEY_CURRENT_USER".to_owned();
        state.add_custom_root();

        assert_eq!(state.custom_roots.len(), 1);
        assert_eq!(state.custom_roots[0].display(), "HKCU");
        assert_eq!(state.custom_roots[0].label, "Весь улей");
    }

    #[test]
    fn custom_root_accepts_a_full_path_and_deduplicates() {
        let _guard = crate::core::registry_test_guard();
        use windows_registry::CURRENT_USER;

        let unique = format!(
            "ChipCleanSnapshotRoot-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        );
        let path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&path).unwrap();
        drop(key);

        let mut state = SnapshotState::new();
        state.custom_hive = EditorHive::Hklm;
        state.custom_path = format!("HKCU\\{path}");
        state.add_custom_root();
        assert_eq!(state.custom_roots.len(), 1);
        assert_eq!(state.custom_roots[0].hive, "HKCU");
        assert_eq!(state.custom_roots[0].path, path);

        state.custom_path = format!("HKCU\\{path}");
        state.add_custom_root();
        assert_eq!(state.custom_roots.len(), 1);

        let root = state.custom_roots[0].clone();
        state.remove_custom_root(&root);
        assert!(state.custom_roots.is_empty());
        assert!(!state.is_root_selected(&root));

        let _ = CURRENT_USER.remove_tree(&path);
    }

    #[test]
    fn rejects_a_missing_custom_root() {
        let mut state = SnapshotState::new();
        state.custom_path = r"Software\ChipCleanMissingRoot-xyz".to_owned();
        state.add_custom_root();

        assert!(state.custom_roots.is_empty());
        assert!(
            state
                .message
                .as_ref()
                .is_some_and(|message| message.is_error)
        );
    }
}

#[cfg(test)]
mod close_guard_tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};
    #[test]
    fn close_cancels_snapshot_comparison_but_not_creation_or_restore() {
        for kind in [Busy::Compare, Busy::Create, Busy::Restore] {
            let mut s = SnapshotState::new();
            let (go, wait) = mpsc::channel();
            let (ack, result) = mpsc::channel();
            s.busy = Some(kind);
            s.job = Some(Job::spawn("test-snapshot-close", move |cancel, tx| {
                wait.recv_timeout(Duration::from_secs(8)).unwrap();
                let event = match kind {
                    Busy::Compare => Event::Compared(Err("compare fixture".into())),
                    Busy::Create => Event::Created(Err("write fixture".into())),
                    Busy::Restore => Event::Restored(Err("restore fixture".into())),
                };
                tx.send(event).unwrap();
                ack.send(cancel.load(std::sync::atomic::Ordering::Relaxed))
                    .unwrap();
            }));
            s.cancel_comparison_for_close();
            assert!(s.is_busy() && s.job.is_some());
            go.send(()).unwrap();
            assert_eq!(
                result.recv_timeout(Duration::from_secs(5)).unwrap(),
                kind == Busy::Compare
            );
            s.poll();
            assert!(!s.is_busy() && s.job.is_none());
            assert!(s.message.as_ref().is_some_and(|m| m.is_error));
        }
    }
}

#[cfg(test)]
mod comparison_outcome_tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    fn selected_fixture() -> SnapshotState {
        let mut state = SnapshotState::new();
        // Metadata and workers are synthetic. No registry or snapshot storage
        // calls are made by these tests.
        let meta: SnapshotMeta = serde_json::from_value(serde_json::json!({
            "id": "snapshot-fixture", "name": "fixture",
            "created_at": "2027-01-02T00:00:00Z", "roots": [],
            "file": "snapshot-fixture.json", "keys": 0, "values": 0,
            "truncated": false
        }))
        .unwrap();
        state.selected = Some(meta.id.clone());
        state.snapshots.push(meta);
        state.diff = Some(SnapshotDiff {
            removed_keys: vec!["old fixture".into()],
            ..Default::default()
        });
        state.set_ok("old fixture message".into());
        state
    }

    #[test]
    fn new_comparison_revokes_old_card_and_failure_cannot_restore_it() {
        let mut state = selected_fixture();
        let (release, wait) = mpsc::channel();
        let (done, ready) = mpsc::channel();
        state.compare_with(|_| {
            Job::spawn("inert-compare-error", move |_, tx| {
                wait.recv_timeout(Duration::from_secs(8)).unwrap();
                tx.send(Event::Compared(Err("fixture read error".into())))
                    .unwrap();
                done.send(()).unwrap();
            })
        });
        assert!(state.is_busy());
        assert!(state.diff.is_none() && state.message.is_none());
        release.send(()).unwrap();
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        state.poll();
        assert!(!state.is_busy() && state.diff.is_none());
        assert!(
            state
                .message
                .as_ref()
                .is_some_and(|m| m.is_error && m.text.contains("fixture read error"))
        );
    }

    #[test]
    fn queued_success_after_cancel_is_not_presented_as_current() {
        for close in [false, true] {
            let mut state = selected_fixture();
            let (done, ready) = mpsc::channel();
            state.compare_with(|_| {
                Job::spawn("inert-compare-success", move |_, tx| {
                    tx.send(Event::Compared(Ok(SnapshotDiff::default())))
                        .unwrap();
                    done.send(()).unwrap();
                })
            });
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
            if close {
                state.cancel_comparison_for_close();
            } else {
                state.cancel();
            }
            state.poll();
            assert!(!state.is_busy() && state.diff.is_none());
            assert!(state.message.as_ref().is_some_and(
                |m| m.is_error && (m.text.contains("отменено") || m.text.contains("cancelled"))
            ));
        }
    }

    #[test]
    fn incomplete_comparison_has_one_result_card_and_no_separate_success_message() {
        for truncated in [false, true] {
            let mut state = selected_fixture();
            state.compared(Ok(SnapshotDiff {
                truncated,
                ..Default::default()
            }));
            assert!(
                state
                    .diff
                    .as_ref()
                    .is_some_and(|d| d.truncated == truncated && d.is_empty())
            );
            assert!(state.message.is_none());
        }
    }

    #[test]
    fn disconnected_comparison_leaves_no_current_card() {
        let mut state = selected_fixture();
        let (done, ready) = mpsc::channel();
        state.compare_with(|_| {
            Job::spawn("inert-compare-disconnect", move |_, tx| {
                drop(tx);
                done.send(()).unwrap();
            })
        });
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        state.poll();
        assert!(!state.is_busy() && state.diff.is_none());
        assert!(state.message.as_ref().is_some_and(|m| m.is_error));
    }

    #[test]
    fn no_selection_revokes_old_result_without_spawning() {
        let mut state = selected_fixture();
        state.selected = None;
        state.compare_with(|_| panic!("no snapshot selected"));
        assert!(!state.is_busy() && state.diff.is_none());
        assert!(state.message.as_ref().is_some_and(|m| m.is_error));
    }

    #[test]
    fn cancellation_control_only_signals_supported_snapshot_operations() {
        assert!(!SnapshotState::new().can_cancel());
        for kind in [Busy::Create, Busy::Compare, Busy::Restore] {
            let mut state = SnapshotState::new();
            let (release, wait) = mpsc::channel();
            let (report, seen) = mpsc::channel();
            state.busy = Some(kind);
            state.job = Some(Job::spawn("inert-snapshot-cancel", move |cancel, _| {
                wait.recv_timeout(Duration::from_secs(8)).unwrap();
                report
                    .send(cancel.load(std::sync::atomic::Ordering::Relaxed))
                    .unwrap();
            }));
            let supported = kind != Busy::Restore;
            assert_eq!(state.can_cancel(), supported);
            state.cancel();
            assert!(state.is_busy());
            assert_eq!(state.job.as_ref().unwrap().cancel_requested(), supported);
            release.send(()).unwrap();
            assert_eq!(
                seen.recv_timeout(Duration::from_secs(5)).unwrap(),
                supported
            );
            state.job.take().unwrap().finish();
        }
    }
}
