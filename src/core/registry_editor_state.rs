use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

use crossbeam_channel::TryRecvError;

use crate::{
    config,
    core::{
        job::{self, Job},
        registry_editor::{
            self, EditorHive, KeyStats, REG_DWORD, REG_SZ, ReadOutcome, RegValueRow, ReplaceHit,
            ReplaceReport, SearchHit, join_path, split_parent,
        },
        registry_import::{self, ImportPreview, ImportReport},
        registry_monitor::{MonitorEvent, RegistryMonitor},
    },
};

pub struct Message {
    pub text: String,
    pub is_error: bool,
}

enum SearchEvent {
    Finished {
        hive: EditorHive,
        query: String,
        result: Result<ReadOutcome<SearchHit>, String>,
    },
}

enum ReplaceEvent {
    Found(Result<ReadOutcome<ReplaceHit>, String>),
    Replaced(Result<ReplaceReport, String>),
}

enum ImportEvent {
    Previewed(Result<ImportPreview, String>),
    Imported(Result<ImportReport, String>),
}

enum MutationEvent {
    Done(Result<Option<std::path::PathBuf>, String>),
}

enum ExportEvent {
    Finished(Result<std::path::PathBuf, String>),
}

enum StatsEvent {
    Finished {
        path: String,
        result: Result<KeyStats, String>,
    },
}

enum PendingMutation {
    CreateKey { parent: String, name: String },
    Value { name: String },
    DeleteValue,
    DeleteKey { path: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueMode {
    New,
    Edit,
}

#[derive(Clone)]
pub enum EditorDialog {
    CreateKey {
        name: String,
        error: Option<String>,
    },
    Value {
        mode: ValueMode,
        original_name: String,
        expected: Option<registry_editor::ValueSnapshot>,
        name: String,
        ty: u32,
        text: String,
        error: Option<String>,
    },
    DeleteValue {
        name: String,
        expected: registry_editor::ValueSnapshot,
    },
    DeleteKey {
        path: String,
        stats: Option<KeyStats>,
        error: Option<String>,
    },
    Import {
        preview: Option<Arc<ImportPreview>>,
        error: Option<String>,
    },
    Acl {
        path: String,
        sddl: String,
    },
}

pub struct EditorState {
    pub hive: EditorHive,
    pub view: registry_editor::RegistryView,
    pub selected: String,
    pub selected_value: Option<String>,
    pub expanded: HashSet<String>,
    pub children: HashMap<String, Vec<String>>,
    pub values: Vec<RegValueRow>,
    pub search_query: String,
    pub search_hits: Vec<SearchHit>,
    pub search_truncated: bool,
    pub search_open: bool,
    pub replace_open: bool,
    pub replace_find: String,
    pub replace_with: String,
    pub replace_ack: bool,
    pub replace_hits: Option<Vec<ReplaceHit>>,
    pub replace_truncated: bool,
    pub replace_message: Option<Message>,
    replace_find_used: Option<String>,
    replace_with_used: Option<String>,
    replace_scope_used: Option<(EditorHive, String)>,
    replace_applying: bool,
    pub import_ack: bool,
    pub dialog: Option<EditorDialog>,
    pub message: Option<Message>,
    loaded: bool,
    search_job: Option<Job<SearchEvent>>,
    replace_job: Option<Job<ReplaceEvent>>,
    import_job: Option<Job<ImportEvent>>,
    import_applying: bool,
    queued_imports: VecDeque<std::path::PathBuf>,
    previews_paused: bool,
    export_job: Option<Job<ExportEvent>>,
    mutation_job: Option<Job<MutationEvent>>,
    stats_job: Option<Job<StatsEvent>>,
    pending_mutation: Option<PendingMutation>,
    monitor: Option<RegistryMonitor>,
}

fn spawn_view_job<T: Send + 'static>(
    view: registry_editor::RegistryView,
    name: &str,
    run: impl FnOnce(std::sync::Arc<std::sync::atomic::AtomicBool>, crossbeam_channel::Sender<T>)
    + Send
    + 'static,
) -> Job<T> {
    Job::spawn(name, move |cancel, tx| {
        registry_editor::with_view(view, || run(cancel, tx))
    })
}

impl EditorState {
    pub fn new() -> Self {
        Self {
            hive: EditorHive::Hkcu,
            view: registry_editor::current_view(),
            selected: String::new(),
            selected_value: None,
            expanded: HashSet::new(),
            children: HashMap::new(),
            values: Vec::new(),
            search_query: String::new(),
            search_hits: Vec::new(),
            search_truncated: false,
            search_open: false,
            replace_open: false,
            replace_find: String::new(),
            replace_with: String::new(),
            replace_ack: false,
            replace_hits: None,
            replace_truncated: false,
            replace_message: None,
            replace_find_used: None,
            replace_with_used: None,
            replace_scope_used: None,
            replace_applying: false,
            import_ack: false,
            dialog: None,
            message: None,
            loaded: false,
            search_job: None,
            replace_job: None,
            import_job: None,
            import_applying: false,
            queued_imports: VecDeque::new(),
            previews_paused: false,
            export_job: None,
            mutation_job: None,
            stats_job: None,
            pending_mutation: None,
            monitor: None,
        }
    }

    pub fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.expanded.insert(String::new());
        self.load_children(String::new());
        self.load_values();
    }

    pub fn set_view(&mut self, view: registry_editor::RegistryView) {
        if self.view == view || self.dialog.is_some() || self.replace_applying || self.is_mutating()
        {
            return;
        }
        self.stop_monitor();
        self.view = view;
        registry_editor::set_view(view);
        self.clear_replace_results();
        self.refresh();
    }

    pub fn set_hive(&mut self, hive: EditorHive) {
        if self.hive == hive || self.dialog.is_some() || self.replace_applying || self.is_mutating()
        {
            return;
        }
        self.abort_search();
        self.abort_replace();
        self.stop_monitor();
        self.hive = hive;
        self.selected.clear();
        self.selected_value = None;
        self.children.clear();
        self.expanded.clear();
        self.search_hits.clear();
        self.search_truncated = false;
        self.search_open = false;
        self.replace_open = false;
        self.clear_replace_results();
        self.expanded.insert(String::new());
        self.load_children(String::new());
        self.load_values();
    }

    pub fn refresh(&mut self) {
        self.abort_search();
        self.children.clear();
        self.expanded.clear();
        self.expanded.insert(String::new());
        self.load_children(String::new());
        self.load_values();
    }

    pub fn reload(&mut self) {
        if registry_editor::open_key(self.hive, &self.selected).is_err() {
            self.selected = split_parent(&self.selected)
                .map(|(parent, _)| parent)
                .unwrap_or_default();
        }
        self.selected_value = None;
        let hive = self.hive;
        self.expanded
            .retain(|path| path.is_empty() || registry_editor::open_key(hive, path).is_ok());
        self.expanded.insert(String::new());
        self.children.clear();
        self.load_children(String::new());
        let mut paths: Vec<String> = self
            .expanded
            .iter()
            .filter(|path| !path.is_empty())
            .cloned()
            .collect();
        paths.sort();
        for path in paths {
            self.load_children(path);
        }
        self.load_values();
    }

    pub fn select(&mut self, path: String) {
        if self.dialog.is_some() || self.is_mutating() {
            return;
        }
        if self.selected != path {
            self.stop_monitor();
            self.clear_replace_results();
        }
        self.selected = path;
        self.selected_value = None;
        self.load_values();
    }

    pub fn select_value(&mut self, name: String) {
        self.selected_value = Some(name);
    }

    pub fn expand(&mut self, path: String) {
        if !self.expanded.insert(path.clone()) {
            return;
        }
        if !self.children.contains_key(&path) {
            self.load_children(path);
        }
    }

    pub fn collapse(&mut self, path: &str) {
        self.expanded.remove(path);
    }

    pub fn is_expanded(&self, path: &str) -> bool {
        self.expanded.contains(path)
    }

    fn load_children(&mut self, path: String) {
        match registry_editor::list_subkeys(self.hive, &path) {
            Ok(children) => {
                self.children.insert(path, children);
            }
            Err(err) => self.set_error(err.to_string()),
        }
    }

    fn load_values(&mut self) {
        match registry_editor::list_values(self.hive, &self.selected) {
            Ok(values) => {
                self.values = values;
                if self
                    .selected_value
                    .as_ref()
                    .is_some_and(|selected| !self.values.iter().any(|row| &row.name == selected))
                {
                    self.selected_value = None;
                }
            }
            Err(err) => {
                self.values.clear();
                self.set_error(err.to_string());
            }
        }
    }

    pub fn search(&mut self) {
        let query = self.search_query.trim().to_owned();
        if query.is_empty() {
            self.abort_search();
            self.search_hits.clear();
            self.search_truncated = false;
            self.search_open = false;
            return;
        }

        self.abort_search();
        self.search_hits.clear();
        self.search_open = false;
        self.search_truncated = false;
        let hive = self.hive;
        self.message = Some(Message {
            text: "Поиск…".to_owned(),
            is_error: false,
        });
        self.search_job = Some(spawn_view_job(
            self.view,
            "chipclean-registry-search",
            move |cancel, tx| {
                let result = registry_editor::search_cancellable(hive, "", &query, 200, &cancel)
                    .map_err(|err| err.to_string());
                let _ = tx.send(SearchEvent::Finished {
                    hive,
                    query,
                    result,
                });
            },
        ));
    }

    pub fn is_searching(&self) -> bool {
        self.search_job.is_some()
    }

    pub fn is_replace_busy(&self) -> bool {
        self.replace_job.is_some()
    }

    pub fn is_importing(&self) -> bool {
        self.import_job.is_some()
    }

    pub fn is_exporting(&self) -> bool {
        self.export_job.is_some()
    }

    pub fn is_mutating(&self) -> bool {
        self.mutation_job.is_some() || self.import_applying
    }

    pub fn is_monitoring(&self) -> bool {
        self.monitor.is_some()
    }

    pub fn toggle_monitor(&mut self) {
        if self.monitor.is_some() {
            self.stop_monitor();
            self.message = Some(Message {
                text: "Мониторинг раздела остановлен.".to_owned(),
                is_error: false,
            });
            return;
        }
        match RegistryMonitor::spawn(self.hive, &self.selected) {
            Ok(monitor) => {
                self.monitor = Some(monitor);
                self.message = Some(Message {
                    text: format!(
                        "Мониторинг: {}",
                        registry_editor::full_path(self.hive, &self.selected)
                    ),
                    is_error: false,
                });
            }
            Err(err) => self.set_error(format!("Не удалось запустить монитор: {err}")),
        }
    }

    pub fn stop_monitor(&mut self) {
        if let Some(mut monitor) = self.monitor.take() {
            monitor.stop();
        }
    }

    pub fn poll_monitor(&mut self) {
        let mut changed = 0_usize;
        let mut failed = None;
        let mut stopped = false;
        if let Some(monitor) = &self.monitor {
            loop {
                match monitor.try_recv() {
                    Ok(MonitorEvent::Changed) => changed += 1,
                    Ok(MonitorEvent::Failed(err)) => {
                        failed = Some(err);
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        if monitor.stopping() {
                            stopped = true;
                        } else {
                            failed = Some("поток монитора завершился".to_owned());
                        }
                        break;
                    }
                }
            }
        }
        if let Some(err) = failed {
            self.stop_monitor();
            self.set_error(format!("Монитор остановлен: {err}"));
            return;
        }
        if stopped {
            self.stop_monitor();
            return;
        }
        if changed > 0 && !self.previews_paused {
            if self.dialog.is_some() || self.is_mutating() {
                // A monitor reload may select a parent when the original key
                // vanished. Do not silently retarget an open mutation dialog.
                self.message = Some(Message {
                    text: "Раздел изменился; перед сохранением выполняется повторная проверка."
                        .to_owned(),
                    is_error: false,
                });
                return;
            }
            self.reload();
            self.message = Some(Message {
                text: format!("Обнаружены изменения в реестре ({changed}). Дерево обновлено."),
                is_error: false,
            });
        }
    }

    /// Keep every handle until its own poller consumes the terminal result.
    /// Never request cancellation of import/apply, replace/apply, export or mutation.
    pub fn pause_for_close(&mut self) {
        self.previews_paused = true;
        if let Some(job) = &self.search_job {
            job.cancel();
        }
        if let Some(job) = &self.stats_job {
            job.cancel();
        }
        if !self.replace_applying
            && let Some(job) = &self.replace_job
        {
            job.cancel();
        }
        if !self.import_applying
            && let Some(job) = &self.import_job
        {
            job.cancel();
        }
        if let Some(monitor) = &self.monitor {
            monitor.request_stop();
        }
    }

    pub fn resume_after_close(&mut self) {
        self.previews_paused = false;
    }

    pub fn has_close_review(&self) -> bool {
        !self.queued_imports.is_empty() || self.dialog.is_some() || self.replace_open
    }

    pub fn is_busy(&self) -> bool {
        self.is_searching()
            || self.is_replace_busy()
            || self.is_importing()
            || self.is_exporting()
            || self.is_mutating()
            || self.stats_job.is_some()
    }

    pub fn poll_search(&mut self) {
        let (events, disconnected) = job::drain(&self.search_job);
        let mut finished = false;
        for event in events {
            match event {
                SearchEvent::Finished {
                    hive,
                    query,
                    result,
                } => {
                    finished = true;
                    if hive != self.hive || query != self.search_query.trim() {
                        continue;
                    }
                    // A close request may arrive after the worker queued a
                    // result, but before we consume it. Discard that result too.
                    let result = if self.search_job.as_ref().is_some_and(Job::cancel_requested)
                        && result.is_ok()
                    {
                        Ok(ReadOutcome::Cancelled)
                    } else {
                        result
                    };
                    match result {
                        Ok(ReadOutcome::Complete { hits, truncated }) => {
                            self.search_open = true;
                            self.search_truncated = truncated;
                            self.message = Some(Message {
                                text: if hits.is_empty() {
                                    "Ничего не найдено.".to_owned()
                                } else if truncated {
                                    format!(
                                        "Найдено: {} (результат неполный: достигнут лимит поиска)",
                                        hits.len()
                                    )
                                } else {
                                    format!("Найдено: {}", hits.len())
                                },
                                is_error: false,
                            });
                            self.search_hits = hits;
                        }
                        Ok(ReadOutcome::Cancelled) => {
                            self.search_hits.clear();
                            self.search_truncated = false;
                            self.search_open = false;
                            self.message = Some(Message {
                                text: crate::i18n::tr(
                                    "Поиск отменён. Неполные результаты отброшены.",
                                    "Search cancelled. Partial results were discarded.",
                                )
                                .to_owned(),
                                is_error: true,
                            });
                        }
                        Err(err) => {
                            self.search_hits.clear();
                            self.search_truncated = false;
                            self.search_open = false;
                            self.set_error(err);
                        }
                    }
                }
            }
        }

        if !finished && !disconnected {
            return;
        }
        if let Some(mut job) = self.search_job.take() {
            job.finish();
        }
        if !finished {
            self.search_hits.clear();
            self.search_truncated = false;
            self.search_open = false;
            self.set_error("Поиск прерван: поток завершился неожиданно.".to_owned());
        }
    }

    fn abort_search(&mut self) {
        if let Some(job) = self.search_job.take() {
            job.cancel();
        }
    }

    pub fn open_replace(&mut self) {
        self.replace_open = true;
        self.clear_replace_results();
    }

    pub fn close_replace(&mut self) {
        if self.replace_applying {
            return;
        }
        self.replace_open = false;
        self.clear_replace_results();
        self.abort_replace();
    }

    pub fn is_replace_applying(&self) -> bool {
        self.replace_applying
    }

    pub fn clear_replace_results(&mut self) {
        self.replace_hits = None;
        self.replace_truncated = false;
        self.replace_ack = false;
        self.replace_message = None;
        self.replace_find_used = None;
        self.replace_with_used = None;
        self.replace_scope_used = None;
    }

    pub fn replace_params_changed(&self) -> bool {
        if self.replace_hits.is_none() {
            return false;
        }
        self.replace_find_used.as_deref() != Some(self.replace_find.trim())
            || self.replace_with_used.as_deref() != Some(self.replace_with.as_str())
            || self.replace_scope_used.as_ref() != Some(&(self.hive, self.selected.clone()))
    }

    pub fn find_replacements(&mut self) {
        if self.replace_applying {
            return;
        }
        let find = self.replace_find.trim().to_owned();
        if find.is_empty() {
            self.replace_hits = None;
            self.replace_message = Some(Message {
                text: "Укажите строку поиска.".to_owned(),
                is_error: true,
            });
            return;
        }

        self.abort_replace();
        self.replace_hits = None;
        self.replace_truncated = false;
        self.replace_ack = false;
        self.replace_find_used = Some(find.clone());
        self.replace_with_used = Some(self.replace_with.clone());
        self.replace_scope_used = Some((self.hive, self.selected.clone()));
        self.replace_message = Some(Message {
            text: "Поиск совпадений…".to_owned(),
            is_error: false,
        });

        let hive = self.hive;
        let root = self.selected.clone();
        let replacement = self.replace_with.clone();
        self.replace_job = Some(spawn_view_job(
            self.view,
            "chipclean-registry-replace-scan",
            move |cancel, tx| {
                let result = registry_editor::find_replacements_cancellable(
                    hive,
                    &root,
                    &find,
                    &replacement,
                    500,
                    &cancel,
                )
                .map_err(|err| err.to_string());
                let _ = tx.send(ReplaceEvent::Found(result));
            },
        ));
    }

    pub fn replace_all(&mut self) {
        if self.replace_params_changed() {
            self.replace_message = Some(Message {
                text: "Параметры поиска изменились; нажмите «Найти» заново.".to_owned(),
                is_error: true,
            });
            return;
        }
        let Some(hits) = self.replace_hits.clone() else {
            return;
        };
        if hits.is_empty() || self.replace_job.is_some() {
            return;
        }
        if self.replace_truncated {
            self.replace_message = Some(Message {
                text: "Список совпадений неполный; сузьте область поиска, чтобы не заменить только часть значений."
                    .to_owned(),
                is_error: true,
            });
            return;
        }
        if !self.replace_ack {
            self.replace_message = Some(Message {
                text: "Подтвердите замену: без .reg-бэкапа изменения не откатить.".to_owned(),
                is_error: true,
            });
            return;
        }

        self.replace_message = Some(Message {
            text: "Замена значений…".to_owned(),
            is_error: false,
        });
        self.replace_applying = true;
        self.replace_job = Some(spawn_view_job(
            self.view,
            "chipclean-registry-replace",
            move |_cancel, tx| {
                let result = registry_editor::replace_values(&hits, &config::backups_dir())
                    .map_err(|err| err.to_string());
                let _ = tx.send(ReplaceEvent::Replaced(result));
            },
        ));
    }

    pub fn poll_replace(&mut self) {
        let (events, disconnected) = job::drain(&self.replace_job);
        let mut finished = false;
        for event in events {
            finished = true;
            match event {
                ReplaceEvent::Found(result) => {
                    let result = if self.replace_job.as_ref().is_some_and(Job::cancel_requested)
                        && result.is_ok()
                    {
                        Ok(ReadOutcome::Cancelled)
                    } else {
                        result
                    };
                    match result {
                        Ok(ReadOutcome::Complete { hits, truncated }) => {
                            self.replace_ack = false;
                            self.replace_truncated = truncated;
                            self.replace_message = Some(Message {
                                text: if hits.is_empty() {
                                    "Совпадений не найдено.".to_owned()
                                } else if truncated {
                                    format!(
                                        "Найдено значений: {} (список неполный: достигнут лимит)",
                                        hits.len()
                                    )
                                } else {
                                    format!("Найдено значений: {}", hits.len())
                                },
                                is_error: false,
                            });
                            self.replace_hits = Some(hits);
                        }
                        Ok(ReadOutcome::Cancelled) => {
                            self.clear_replace_results();
                            self.replace_message = Some(Message {
                                text: crate::i18n::tr(
                                    "Поиск для замены отменён. Неполные результаты отброшены.",
                                    "Replacement search cancelled. Partial results were discarded.",
                                )
                                .to_owned(),
                                is_error: true,
                            });
                        }
                        Err(err) => {
                            self.clear_replace_results();
                            self.replace_message = Some(Message {
                                text: err,
                                is_error: true,
                            });
                        }
                    }
                }
                ReplaceEvent::Replaced(result) => {
                    self.replace_applying = false;
                    match result {
                        Ok(report) => {
                            self.replace_hits = None;
                            self.replace_truncated = false;
                            self.replace_ack = false;
                            self.replace_message = Some(Message {
                                text: format!(
                                    "Заменено значений: {}. Бэкапов: {}.",
                                    report.replaced, report.backups
                                ),
                                is_error: false,
                            });
                            self.load_values();
                        }
                        Err(err) => {
                            self.replace_message = Some(Message {
                                text: err,
                                is_error: true,
                            });
                        }
                    }
                }
            }
        }

        if !finished && !disconnected {
            return;
        }
        if let Some(mut job) = self.replace_job.take() {
            job.finish();
        }
        self.replace_applying = false;
        if !finished {
            self.clear_replace_results();
            self.replace_message = Some(Message {
                text: "Операция прервана: поток завершился неожиданно.".to_owned(),
                is_error: true,
            });
        }
    }

    fn abort_replace(&mut self) {
        if self.replace_applying {
            return;
        }
        if let Some(job) = self.replace_job.take() {
            job.cancel();
        }
    }

    pub fn export_selected(&mut self) {
        if self.export_job.is_some() {
            return;
        }
        let default_name = if self.selected.is_empty() {
            format!("{}-root.reg", self.hive.short())
        } else {
            let name = self
                .selected
                .rsplit('\\')
                .next()
                .unwrap_or("branch")
                .replace(['/', ':', '*', '?', '"', '<', '>', '|'], "_");
            format!("{name}.reg")
        };
        let Some(destination) = crate::win::file_dialog::save_reg_file(&default_name) else {
            return;
        };
        let hive = self.hive;
        let path = self.selected.clone();
        self.message = Some(Message {
            text: "Экспорт ветки…".to_owned(),
            is_error: false,
        });
        self.export_job = Some(spawn_view_job(
            self.view,
            "chipclean-registry-export",
            move |_cancel, tx| {
                let result = registry_editor::export_key_to_file(hive, &path, &destination, true)
                    .map(|_| destination)
                    .map_err(|err| err.to_string());
                let _ = tx.send(ExportEvent::Finished(result));
            },
        ));
    }

    pub fn poll_export(&mut self) {
        let (events, disconnected) = job::drain(&self.export_job);
        let mut finished = false;
        for event in events {
            finished = true;
            match event {
                ExportEvent::Finished(result) => match result {
                    Ok(path) => {
                        self.message = Some(Message {
                            text: format!("Ветка экспортирована: {}", path.display()),
                            is_error: false,
                        });
                    }
                    Err(err) => self.set_error(err),
                },
            }
        }
        if !finished && !disconnected {
            return;
        }
        if let Some(mut job) = self.export_job.take() {
            job.finish();
        }
        if !finished {
            self.set_error("Экспорт прерван: поток завершился неожиданно.".to_owned());
        }
    }

    pub fn open_import_dialog(&mut self) {
        let Some(path) = crate::win::file_dialog::open_reg_file() else {
            return;
        };
        self.open_import_path(path);
    }

    /// Открывает предпросмотр импорта конкретного `.reg` файла
    /// (используется контекстным меню Проводника).
    /// Returns true only when the bounded UI queue accepts the request.
    pub fn enqueue_import_path(&mut self, path: std::path::PathBuf) -> bool {
        const MAX_QUEUED_IMPORTS: usize = 32;
        if self.previews_paused || self.queued_imports.len() >= MAX_QUEUED_IMPORTS {
            return false;
        }
        self.queued_imports.push_back(path);
        true
    }

    pub fn open_import_path(&mut self, path: std::path::PathBuf) {
        if self.previews_paused {
            return;
        }
        // An IPC request can arrive while a different import is writing.
        // Never detach that worker or discard its completion.
        if self.import_job.is_some()
            || self.dialog.is_some()
            || self.is_mutating()
            || self.replace_applying
        {
            if !self.enqueue_import_path(path) {
                self.set_error("Очередь предпросмотра .reg заполнена; повторите позже.".to_owned());
            }
            return;
        }
        self.begin_import_preview(path);
    }

    fn begin_import_preview(&mut self, path: std::path::PathBuf) {
        self.import_ack = false;
        self.dialog = Some(EditorDialog::Import {
            preview: None,
            error: None,
        });
        self.import_job = Some(spawn_view_job(
            self.view,
            "chipclean-registry-import-preview",
            move |_cancel, tx| {
                let result = registry_import::preview(&path).map_err(|err| err.to_string());
                let _ = tx.send(ImportEvent::Previewed(result));
            },
        ));
    }

    pub fn submit_import(&mut self) {
        if self.import_job.is_some() {
            return;
        }
        let Some(EditorDialog::Import {
            preview: Some(preview),
            ..
        }) = &self.dialog
        else {
            return;
        };
        let preview = Arc::clone(preview);
        if preview.cleanup_candidate_backup {
            if let Some(EditorDialog::Import { error, .. }) = &mut self.dialog {
                *error = Some(crate::core::reg_file::cleanup_backup_notice().to_owned());
            }
            return;
        }
        if preview.delete_count() > 0 {
            if let Some(EditorDialog::Import { error, .. }) = &mut self.dialog {
                *error = Some(
                    "Импорт с удалением целых разделов отключён: .reg не сохраняет права доступа."
                        .to_owned(),
                );
            }
            return;
        }
        if (preview.deleted_value_count() > 0
            || crate::core::reg_file::legacy_cleanup_filename(&preview.path))
            && !self.import_ack
        {
            if let Some(EditorDialog::Import { error, .. }) = &mut self.dialog {
                *error = Some(
                    crate::i18n::tr(
                        "Подтвердите явный импорт и возможную перезапись или удаление значений.",
                        "Confirm explicit import and possible overwrite or deletion of values.",
                    )
                    .to_owned(),
                );
            }
            return;
        }
        let checked = preview
            .authority
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!(crate::core::registry_policy::manual_blocked()))
            .and_then(|bound| {
                bound.verify(
                    crate::core::registry_policy::Actor::current(),
                    preview.provenance.unwrap_or(self.view.concrete()),
                )
            });
        if let Err(err) = checked {
            if let Some(EditorDialog::Import { error, .. }) = &mut self.dialog {
                *error = Some(err.to_string());
            }
            return;
        }
        if let Some(EditorDialog::Import { error, .. }) = &mut self.dialog {
            *error = None;
        }
        self.import_applying = true;
        self.import_job = Some(spawn_view_job(
            self.view,
            "chipclean-registry-import",
            move |_cancel, tx| {
                let result = registry_import::import(&preview).map_err(|err| err.to_string());
                let _ = tx.send(ImportEvent::Imported(result));
            },
        ));
    }

    pub fn poll_import(&mut self) {
        if !self.previews_paused
            && self.import_job.is_none()
            && self.dialog.is_none()
            && !self.is_mutating()
            && !self.replace_applying
            && let Some(path) = self.queued_imports.pop_front()
        {
            self.begin_import_preview(path);
        }
        let (events, disconnected) = job::drain(&self.import_job);
        let mut finished = false;
        for event in events {
            finished = true;
            match event {
                ImportEvent::Previewed(result) => match result {
                    Ok(preview) => {
                        self.import_ack = false;
                        self.dialog = Some(EditorDialog::Import {
                            preview: Some(Arc::new(preview)),
                            error: None,
                        });
                    }
                    Err(err) => {
                        self.dialog = Some(EditorDialog::Import {
                            preview: None,
                            error: Some(err),
                        });
                    }
                },
                ImportEvent::Imported(result) => {
                    self.import_applying = false;
                    match result {
                        Ok(report) => {
                            let (keys, values) = match &self.dialog {
                                Some(EditorDialog::Import {
                                    preview: Some(preview),
                                    ..
                                }) => (preview.key_count(), preview.value_count),
                                _ => (0, 0),
                            };
                            self.dialog = None;
                            self.reload();
                            self.set_ok(format!(
                            "Импорт завершён: разделов {keys}, значений {values}; применено {}, удалено значений {}, удалено разделов {}. Бэкапов: {}.",
                            report.applied_values,
                            report.deleted_values,
                            report.deleted_keys,
                            report.backups
                        ));
                        }
                        Err(err) => {
                            if let Some(EditorDialog::Import { error, .. }) = &mut self.dialog {
                                *error = Some(err);
                            } else {
                                self.dialog = Some(EditorDialog::Import {
                                    preview: None,
                                    error: Some(err),
                                });
                            }
                        }
                    }
                }
            }
        }

        if !finished && !disconnected {
            return;
        }
        if let Some(mut job) = self.import_job.take() {
            job.finish();
        }
        self.import_applying = false;
        if !finished {
            let text = "Импорт прерван: поток завершился неожиданно.".to_owned();
            if let Some(EditorDialog::Import { error, .. }) = &mut self.dialog {
                *error = Some(text);
            } else {
                self.set_error(text);
            }
        }
    }

    fn abort_import(&mut self) {
        if self.import_applying {
            return;
        }
        if let Some(job) = self.import_job.take() {
            job.cancel();
        }
    }

    pub fn open_search_hit(&mut self, hit: SearchHit) {
        if self.dialog.is_some() || self.is_mutating() {
            return;
        }
        self.expand_ancestors(&hit.path);
        self.selected = hit.path;
        self.selected_value = hit.value_name;
        self.load_values();
        self.search_open = false;
    }

    fn expand_ancestors(&mut self, path: &str) {
        self.expanded.insert(String::new());
        if !self.children.contains_key("") {
            self.load_children(String::new());
        }
        let parts: Vec<&str> = path.split('\\').filter(|part| !part.is_empty()).collect();
        let mut current = String::new();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            current = join_path(&current, part);
            self.expanded.insert(current.clone());
            if !self.children.contains_key(&current) {
                self.load_children(current.clone());
            }
        }
    }

    pub fn open_acl(&mut self) {
        match crate::win::acl::describe_key(self.hive, &self.selected) {
            Ok(sddl) => {
                self.dialog = Some(EditorDialog::Acl {
                    path: registry_editor::full_path(self.hive, &self.selected),
                    sddl,
                });
            }
            Err(err) => self.set_error(err.to_string()),
        }
    }

    pub fn open_create_key(&mut self) {
        self.dialog = Some(EditorDialog::CreateKey {
            name: String::new(),
            error: None,
        });
    }

    pub fn open_new_value(&mut self) {
        self.dialog = Some(EditorDialog::Value {
            mode: ValueMode::New,
            original_name: String::new(),
            expected: None,
            name: String::new(),
            ty: REG_SZ,
            text: String::new(),
            error: None,
        });
    }

    pub fn open_edit_value(&mut self, name: String) {
        match registry_editor::read_value_for_edit(self.hive, &self.selected, &name) {
            Ok((raw, text)) => {
                let ty = u32::from(raw.ty());
                self.dialog = Some(EditorDialog::Value {
                    mode: ValueMode::Edit,
                    original_name: name.clone(),
                    expected: Some(registry_editor::ValueSnapshot::from_value(&raw)),
                    name,
                    ty,
                    text,
                    error: None,
                });
            }
            Err(err) => self.set_error(err.to_string()),
        }
    }

    pub fn open_delete_value(&mut self, name: String) {
        let expected = registry_editor::open_key(self.hive, &self.selected)
            .and_then(|key| registry_editor::checked_value(&key, &name));
        match expected {
            Ok(Some(raw)) => {
                if !self
                    .values
                    .iter()
                    .any(|row| row.name == name && row.matches_raw(&raw))
                {
                    self.load_values();
                    self.set_error(
                        crate::i18n::tr(
                            "Значение изменилось после отображения; повторите удаление.",
                            "The displayed value changed; retry deletion.",
                        )
                        .to_owned(),
                    );
                    return;
                }
                self.dialog = Some(EditorDialog::DeleteValue {
                    name,
                    expected: registry_editor::ValueSnapshot::from_value(&raw),
                })
            }
            Ok(None) => self.set_error(
                crate::i18n::tr("Значение уже отсутствует.", "The value no longer exists.")
                    .to_owned(),
            ),
            Err(err) => self.set_error(err.to_string()),
        }
    }

    pub fn open_delete_key(&mut self) {
        if self.selected.is_empty() {
            self.set_error("Корневой раздел удалить нельзя.".to_owned());
            return;
        }
        let path = self.selected.clone();
        if let Some(job) = self.stats_job.take() {
            job.cancel();
        }
        self.dialog = Some(EditorDialog::DeleteKey {
            path: path.clone(),
            stats: None,
            error: None,
        });
        let hive = self.hive;
        self.stats_job = Some(spawn_view_job(
            self.view,
            "chipclean-registry-key-stats",
            move |_cancel, tx| {
                let result =
                    registry_editor::key_stats(hive, &path, registry_editor::KEY_STATS_LIMIT)
                        .map_err(|err| err.to_string());
                let _ = tx.send(StatsEvent::Finished { path, result });
            },
        ));
    }

    pub fn poll_stats(&mut self) {
        let (events, disconnected) = job::drain(&self.stats_job);
        let mut finished = false;
        for event in events {
            finished = true;
            match event {
                StatsEvent::Finished { path, result } => {
                    if let Some(EditorDialog::DeleteKey {
                        path: current,
                        stats,
                        error,
                    }) = &mut self.dialog
                        && *current == path
                    {
                        match result {
                            Ok(value) => {
                                *stats = Some(value);
                                *error = None;
                            }
                            Err(err) => *error = Some(err),
                        }
                    }
                }
            }
        }

        if !finished && !disconnected {
            return;
        }
        if let Some(mut job) = self.stats_job.take() {
            job.finish();
        }
        if !finished && let Some(EditorDialog::DeleteKey { error, .. }) = &mut self.dialog {
            *error = Some("Не удалось подсчитать разделы; закройте диалог и повторите.".to_owned());
        }
    }

    pub fn close_dialog(&mut self) {
        if self.is_mutating() {
            return;
        }
        self.abort_import();
        if let Some(job) = self.stats_job.take() {
            job.cancel();
        }
        self.dialog = None;
    }

    pub fn submit_dialog(&mut self) {
        if self.is_mutating() {
            return;
        }
        let Some(dialog) = self.dialog.clone() else {
            return;
        };
        let hive = self.hive;
        let selected = self.selected.clone();
        let backup_dir = config::backups_dir();

        match dialog {
            EditorDialog::CreateKey { name, .. } => {
                let trimmed = name.trim().to_owned();
                self.pending_mutation = Some(PendingMutation::CreateKey {
                    parent: selected.clone(),
                    name: trimmed.clone(),
                });
                self.mutation_job = Some(spawn_view_job(
                    self.view,
                    "chipclean-registry-mutation",
                    move |_cancel, tx| {
                        let result =
                            registry_editor::create_key(hive, &selected, &trimmed, &backup_dir)
                                .map(|_| None)
                                .map_err(|err| err.to_string());
                        let _ = tx.send(MutationEvent::Done(result));
                    },
                ));
            }
            EditorDialog::Value {
                mode,
                original_name,
                expected,
                name,
                ty,
                text,
                ..
            } => {
                let value_name = match mode {
                    ValueMode::New => name.clone(),
                    ValueMode::Edit => original_name,
                };
                self.pending_mutation = Some(PendingMutation::Value {
                    name: value_name.clone(),
                });
                self.mutation_job = Some(spawn_view_job(
                    self.view,
                    "chipclean-registry-mutation",
                    move |_cancel, tx| {
                        let result = registry_editor::write_value(
                            hive,
                            &selected,
                            &value_name,
                            ty,
                            &text,
                            expected.as_ref(),
                            &backup_dir,
                        )
                        .map(Some)
                        .map_err(|err| err.to_string());
                        let _ = tx.send(MutationEvent::Done(result));
                    },
                ));
            }
            EditorDialog::DeleteValue { name, expected } => {
                self.pending_mutation = Some(PendingMutation::DeleteValue);
                self.mutation_job = Some(spawn_view_job(
                    self.view,
                    "chipclean-registry-mutation",
                    move |_cancel, tx| {
                        let result = registry_editor::delete_value(
                            hive,
                            &selected,
                            &name,
                            &expected,
                            &backup_dir,
                        )
                        .map(Some)
                        .map_err(|err| err.to_string());
                        let _ = tx.send(MutationEvent::Done(result));
                    },
                ));
            }
            EditorDialog::DeleteKey { path, stats, .. } => {
                if stats.is_none() {
                    if let Some(EditorDialog::DeleteKey { error, .. }) = &mut self.dialog {
                        *error = Some("Дождитесь завершения подсчёта разделов.".to_owned());
                    }
                    return;
                }
                self.pending_mutation = Some(PendingMutation::DeleteKey { path: path.clone() });
                self.mutation_job = Some(spawn_view_job(
                    self.view,
                    "chipclean-registry-mutation",
                    move |_cancel, tx| {
                        let result = registry_editor::delete_key(hive, &path, &backup_dir)
                            .map(Some)
                            .map_err(|err| err.to_string());
                        let _ = tx.send(MutationEvent::Done(result));
                    },
                ));
            }
            EditorDialog::Import { .. } => self.submit_import(),
            EditorDialog::Acl { .. } => {
                self.dialog = None;
            }
        }
    }

    pub fn poll_mutation(&mut self) {
        let (events, disconnected) = job::drain(&self.mutation_job);
        let mut finished = false;
        for event in events {
            finished = true;
            match event {
                MutationEvent::Done(result) => {
                    let pending = self.pending_mutation.take();
                    match result {
                        Ok(backup) => {
                            self.dialog = None;
                            self.apply_mutation_success(pending, backup.as_deref());
                        }
                        Err(err) => self.set_dialog_error(err),
                    }
                }
            }
        }

        if !finished && !disconnected {
            return;
        }
        if let Some(mut job) = self.mutation_job.take() {
            job.finish();
        }
        if !finished {
            self.pending_mutation = None;
            self.set_dialog_error("Операция прервана: поток завершился неожиданно.".to_owned());
        }
    }

    fn apply_mutation_success(
        &mut self,
        pending: Option<PendingMutation>,
        backup: Option<&std::path::Path>,
    ) {
        match pending {
            Some(PendingMutation::CreateKey { parent, name }) => {
                let path = join_path(&parent, &name);
                self.children.remove(&parent);
                self.load_children(parent.clone());
                self.expand(parent);
                self.selected = path;
                self.selected_value = None;
                self.load_values();
                self.set_ok("Раздел создан.".to_owned());
            }
            Some(PendingMutation::Value { name }) => {
                self.selected_value = Some(name);
                self.load_values();
                self.set_ok(backup_message("Сохранено", backup));
            }
            Some(PendingMutation::DeleteValue) => {
                self.selected_value = None;
                self.load_values();
                self.set_ok(backup_message("Значение удалено", backup));
            }
            Some(PendingMutation::DeleteKey { path }) => {
                let parent = split_parent(&path)
                    .map(|(parent, _)| parent)
                    .unwrap_or_default();
                self.children.remove(&parent);
                self.select(parent);
                self.children.remove(&self.selected);
                self.load_children(self.selected.clone());
                self.expand(self.selected.clone());
                self.set_ok(backup_message("Раздел удалён", backup));
            }
            None => {}
        }
    }

    fn set_dialog_error(&mut self, err: String) {
        let has_error_field = matches!(
            self.dialog,
            Some(EditorDialog::CreateKey { .. })
                | Some(EditorDialog::Value { .. })
                | Some(EditorDialog::DeleteKey { .. })
        );
        if has_error_field {
            if let Some(EditorDialog::CreateKey { error, .. })
            | Some(EditorDialog::Value { error, .. })
            | Some(EditorDialog::DeleteKey { error, .. }) = &mut self.dialog
            {
                *error = Some(err);
            }
        } else {
            self.dialog = None;
            self.set_error(err);
        }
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

fn backup_message(action: &str, backup: Option<&std::path::Path>) -> String {
    match backup {
        Some(path) => format!("{action}. Бэкап: {}", path.display()),
        None => action.to_owned(),
    }
}

pub fn value_types() -> [(u32, &'static str); 6] {
    [
        (REG_SZ, "REG_SZ"),
        (registry_editor::REG_EXPAND_SZ, "REG_EXPAND_SZ"),
        (REG_DWORD, "REG_DWORD"),
        (registry_editor::REG_QWORD, "REG_QWORD"),
        (registry_editor::REG_MULTI_SZ, "REG_MULTI_SZ"),
        (registry_editor::REG_BINARY, "REG_BINARY"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::registry_editor::{EditorHive, REG_SZ, ReplaceHit};

    fn sample_hit() -> ReplaceHit {
        ReplaceHit {
            hive: EditorHive::Hkcu,
            path: r"Software\ChipCleanReplaceState".to_owned(),
            value_name: "Value".to_owned(),
            ty: REG_SZ,
            before: "a".to_owned(),
            after: "b".to_owned(),
        }
    }

    fn armed_state() -> EditorState {
        let mut state = EditorState::new();
        state.replace_find = "a".to_owned();
        state.replace_with = "b".to_owned();
        state.selected = r"Software\ChipCleanReplaceState".to_owned();
        state.replace_hits = Some(vec![sample_hit()]);
        state.replace_find_used = Some("a".to_owned());
        state.replace_with_used = Some("b".to_owned());
        state.replace_scope_used = Some((EditorHive::Hkcu, state.selected.clone()));
        state
    }

    /// Inject worker results rather than opening a registry key. Never call the
    /// real replacement writer; success requires no plan to have survived.
    #[test]
    fn close_cancellation_discards_editor_previews_even_if_results_were_queued() {
        use std::{sync::mpsc::channel, time::Duration};
        for (replacement, searched, request_cancel) in [
            (ReadOutcome::Cancelled, ReadOutcome::Cancelled, false),
            (
                ReadOutcome::Complete {
                    hits: vec![sample_hit()],
                    truncated: false,
                },
                ReadOutcome::Complete {
                    hits: vec![],
                    truncated: false,
                },
                true,
            ),
        ] {
            let mut state = armed_state();
            state.replace_ack = true;
            state.search_query = "query".into();
            state.search_open = true;
            let sample = SearchHit {
                path: "fixture".into(),
                value_name: None,
                detail: "fixture".into(),
            };
            state.search_hits.push(sample);
            let (done_r, ready_r) = channel();
            state.replace_job = Some(Job::spawn("inert-replace-preview", move |_, tx| {
                tx.send(ReplaceEvent::Found(Ok(replacement))).unwrap();
                done_r.send(()).unwrap();
            }));
            let hive = state.hive;
            let (done_s, ready_s) = channel();
            state.search_job = Some(Job::spawn("inert-search-preview", move |_, tx| {
                tx.send(SearchEvent::Finished {
                    hive,
                    query: "query".into(),
                    result: Ok(searched),
                })
                .unwrap();
                done_s.send(()).unwrap();
            }));
            ready_r.recv_timeout(Duration::from_secs(5)).unwrap();
            ready_s.recv_timeout(Duration::from_secs(5)).unwrap();
            if request_cancel {
                state.pause_for_close();
            }
            state.poll_replace();
            state.poll_search();
            state.resume_after_close();
            assert!(!state.is_busy() && state.replace_hits.is_none() && !state.replace_ack);
            assert!(
                state.replace_find_used.is_none()
                    && state.replace_with_used.is_none()
                    && state.replace_scope_used.is_none()
            );
            assert!(
                !state.replace_truncated
                    && !state.search_open
                    && state.search_hits.is_empty()
                    && !state.search_truncated
            );
            let replace_message = state.replace_message.as_ref().unwrap();
            let search_message = state.message.as_ref().unwrap();
            // No global language mutation: parallel tests may independently set it.
            assert!(
                replace_message.is_error
                    && (replace_message.text.contains("отменён")
                        || replace_message.text.contains("cancelled"))
            );
            assert!(
                search_message.is_error
                    && (search_message.text.contains("отменён")
                        || search_message.text.contains("cancelled"))
            );
        }
    }

    #[test]
    fn replace_params_match_right_after_search() {
        let state = armed_state();
        assert!(!state.replace_params_changed());
    }

    #[test]
    fn changing_replacement_invalidates_hits() {
        let mut state = armed_state();
        state.replace_with = "c".to_owned();
        assert!(state.replace_params_changed());
    }

    #[test]
    fn changing_find_invalidates_hits() {
        let mut state = armed_state();
        state.replace_find = "a ".to_owned();
        assert!(!state.replace_params_changed());
        state.replace_find = "z".to_owned();
        assert!(state.replace_params_changed());
    }

    #[test]
    fn replace_all_refuses_stale_params() {
        let mut state = armed_state();
        state.replace_ack = true;
        state.replace_with = "c".to_owned();
        state.replace_all();
        assert!(state.replace_job.is_none());
        assert!(
            state
                .replace_message
                .as_ref()
                .is_some_and(|message| message.is_error)
        );
        assert!(state.replace_hits.is_some());
    }

    #[test]
    fn selecting_another_branch_clears_hits() {
        let mut state = armed_state();
        state.select(r"Software\ChipCleanReplaceStateOther".to_owned());
        assert!(state.replace_hits.is_none());
        assert!(!state.replace_params_changed());
    }

    #[test]
    fn import_requires_ack_for_value_deletions() {
        use crate::core::registry_import::{ImportData, ImportKey, ImportValue};

        let mut state = EditorState::new();
        let preview = ImportPreview {
            path: std::path::PathBuf::from("noop.reg"),
            file_name: "noop.reg".to_owned(),
            size: 0,
            encoding: "UTF-8",
            hash: [0_u8; 32],
            view: registry_editor::RegistryView::Wow64,
            provenance: None,
            cleanup_candidate_backup: false,
            authority: None,
            keys: vec![ImportKey {
                hive: EditorHive::Hkcu,
                path: r"Software\ChipCleanImportAck".to_owned(),
                delete: false,
                values: vec![ImportValue {
                    name: "Gone".to_owned(),
                    ty: 0,
                    preview: "(удалить значение)".to_owned(),
                    data: ImportData::Delete,
                }],
            }],
            value_count: 1,
            skipped_keys: 0,
            skipped_values: 0,
            preview_truncated: false,
        };
        state.dialog = Some(EditorDialog::Import {
            preview: Some(Arc::new(preview)),
            error: None,
        });
        state.import_ack = false;
        state.submit_import();
        assert!(state.import_job.is_none());
        assert!(matches!(
            &state.dialog,
            Some(EditorDialog::Import { error: Some(_), .. })
        ));
    }

    #[test]
    fn ipc_import_queue_is_bounded_and_preserves_accepted_paths() {
        let mut state = EditorState::new();
        for i in 0..32 {
            assert!(state.enqueue_import_path(format!("{i}.reg").into()));
        }
        assert!(!state.enqueue_import_path("overflow.reg".into()));
        assert_eq!(state.queued_imports.len(), 32);
        assert_eq!(
            state.queued_imports.front().unwrap(),
            &std::path::PathBuf::from("0.reg")
        );
    }

    #[test]
    fn ipc_import_waits_for_active_mutation() {
        let mut state = EditorState::new();
        state.import_applying = true;
        state.dialog = Some(EditorDialog::Import {
            preview: None,
            error: Some("current".to_owned()),
        });
        let path = std::path::PathBuf::from("next.reg");
        state.open_import_path(path.clone());
        assert_eq!(state.queued_imports.front(), Some(&path));
        state.close_dialog();
        assert!(
            matches!(&state.dialog, Some(EditorDialog::Import { error: Some(text), .. }) if text == "current")
        );
        assert!(state.import_applying);
    }

    #[test]
    fn import_blocks_whole_key_deletions_even_if_acknowledged() {
        use crate::core::registry_import::ImportKey;

        let mut state = EditorState::new();
        let preview = ImportPreview {
            path: std::path::PathBuf::from("noop.reg"),
            file_name: "noop.reg".to_owned(),
            size: 0,
            encoding: "UTF-8",
            hash: [0_u8; 32],
            view: registry_editor::RegistryView::Wow64,
            provenance: None,
            cleanup_candidate_backup: false,
            authority: None,
            keys: vec![ImportKey {
                hive: EditorHive::Hkcu,
                path: r"Software\ChipCleanImportAck".to_owned(),
                delete: true,
                values: Vec::new(),
            }],
            value_count: 0,
            skipped_keys: 0,
            skipped_values: 0,
            preview_truncated: false,
        };
        state.dialog = Some(EditorDialog::Import {
            preview: Some(Arc::new(preview)),
            error: None,
        });
        state.import_ack = true;
        state.submit_import();
        assert!(state.import_job.is_none());
        assert!(matches!(
            &state.dialog,
            Some(EditorDialog::Import { error: Some(_), .. })
        ));
    }
}

#[cfg(test)]
mod close_guard_tests {
    use super::*;
    use std::{
        sync::mpsc::{self, Receiver, Sender},
        time::Duration,
    };

    /// Terminal errors prevent any registry reload in these fixture jobs.
    fn held<T: Send + 'static>(event: T) -> (Job<T>, Sender<()>, Receiver<bool>) {
        let (open, wait) = mpsc::channel();
        let (done, result) = mpsc::channel();
        let job = Job::spawn("test-close-fixture", move |cancel, tx| {
            wait.recv_timeout(Duration::from_secs(8))
                .expect("fixture did not release worker");
            tx.send(event).expect("worker handle was detached early");
            done.send(cancel.load(std::sync::atomic::Ordering::Relaxed))
                .unwrap();
        });
        (job, open, result)
    }
    #[test]
    fn close_retains_apply_handles_and_results_and_never_starts_queued_preview() {
        let mut e = EditorState::new();
        let (imp, release_i, cancel_i) =
            held(ImportEvent::Imported(Err("fixture import outcome".into())));
        let (rep, release_r, cancel_r) = held(ReplaceEvent::Replaced(Err(
            "fixture replace outcome".into(),
        )));
        let (read, release_s, cancel_s) = held(SearchEvent::Finished {
            hive: e.hive,
            query: String::new(),
            result: Err("fixture search outcome".into()),
        });
        e.import_applying = true;
        e.replace_applying = true;
        e.import_job = Some(imp);
        e.replace_job = Some(rep);
        e.search_job = Some(read);
        assert!(e.enqueue_import_path("queued-fixture.reg".into()));
        e.pause_for_close();
        assert!(
            e.has_close_review()
                && e.is_busy()
                && e.is_importing()
                && e.is_replace_busy()
                && e.is_searching()
        );
        assert!(!e.enqueue_import_path("second-fixture.reg".into()));
        e.poll_import();
        e.poll_replace();
        e.poll_search();
        assert_eq!(e.queued_imports.len(), 1);
        assert!(e.is_importing() && e.is_replace_busy() && e.is_searching());
        for release in [release_i, release_r, release_s] {
            release.send(()).unwrap();
        }
        assert!(!cancel_i.recv_timeout(Duration::from_secs(5)).unwrap());
        assert!(!cancel_r.recv_timeout(Duration::from_secs(5)).unwrap());
        assert!(cancel_s.recv_timeout(Duration::from_secs(5)).unwrap());
        e.poll_import();
        e.poll_replace();
        e.poll_search();
        assert!(!e.is_busy());
        assert!(
            matches!(e.dialog,Some(EditorDialog::Import{error:Some(ref s),..}) if s=="fixture import outcome")
        );
        assert!(
            e.replace_message
                .as_ref()
                .is_some_and(|m| m.is_error && m.text == "fixture replace outcome")
        );
        e.dialog = None;
        e.poll_import();
        assert!(!e.is_importing() && e.queued_imports.len() == 1);
        e.resume_after_close();
        assert!(e.enqueue_import_path("second-fixture.reg".into()));
        // No real preview was issued; both paths are inert queue entries.
        assert_eq!(e.queued_imports.len(), 2);
    }
}
