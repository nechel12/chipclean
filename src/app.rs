use crate::{
    close_guard::{CloseGuard, Inventory},
    config::{self, Settings},
    core::community_state::CommunityState,
    core::disk_analysis_state::DiskAnalysisState,
    core::privacy_state::PrivacyState,
    core::registry_editor_state::EditorState,
    core::registry_snapshots_state::SnapshotState,
    core::registry_state::RegistryState,
    core::rollback_state::RollbackState,
    core::startup_state::StartupState,
    core::state::CleanupState,
    core::traces_state::TracesState,
    core::tweaks_state::TweaksState,
    core::uninstall_state::UninstallState,
    i18n, theme, ui, win,
};
use std::time::{Duration, Instant};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Cleanup,
    Registry,
    RegistryEditor,
    Snapshots,
    Rollback,
    Privacy,
    Community,
    Express,
    DiskAnalysis,
    Startup,
    Traces,
    Tweaks,
    Programs,
    Settings,
    Help,
}

fn initial_page() -> Page {
    #[cfg(debug_assertions)]
    if let Ok(page) = std::env::var("CHIPCLEAN_START_PAGE") {
        return match page.as_str() {
            "registry_editor" => Page::RegistryEditor,
            "snapshots" => Page::Snapshots,
            "rollback" => Page::Rollback,
            "privacy" => Page::Privacy,
            "community" => Page::Community,
            "express" => Page::Express,
            "disk_analysis" => Page::DiskAnalysis,
            "registry" => Page::Registry,
            "startup" => Page::Startup,
            "traces" => Page::Traces,
            "tweaks" => Page::Tweaks,
            "programs" => Page::Programs,
            "settings" => Page::Settings,
            _ => Page::Cleanup,
        };
    }
    Page::Cleanup
}

pub struct Toast {
    text: String,
    created: Instant,
    duration: Duration,
}

pub struct ChipCleanApp {
    pub page: Page,
    pub settings: Settings,
    pub cleanup: CleanupState,
    pub registry: RegistryState,
    pub registry_editor: EditorState,
    pub snapshots: SnapshotState,
    pub rollback: RollbackState,
    pub privacy: PrivacyState,
    pub community: CommunityState,
    pub disk_analysis: DiskAnalysisState,
    pub startup: StartupState,
    pub traces: TracesState,
    pub tweaks: TweaksState,
    pub programs: UninstallState,
    pub disk: Option<win::disk::DiskSpace>,
    disk_refreshed: Instant,
    pub elevated: bool,
    toast: Option<Toast>,
    schedule_warning: Option<String>,
    close: CloseGuard,
}

const DISK_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

impl ChipCleanApp {
    pub fn new(cc: &eframe::CreationContext<'_>, settings: Settings) -> Self {
        theme::install(&cc.egui_ctx);

        i18n::set_lang_force(i18n::Lang::from_code(&settings.lang));
        let cleanup = CleanupState::new(&settings);
        let registry = RegistryState::new();
        let registry_editor = EditorState::new();
        let snapshots = SnapshotState::new();
        let rollback = RollbackState::new();
        let privacy = PrivacyState::new();
        let community = CommunityState::new();
        let disk_analysis = DiskAnalysisState::new();
        let startup = StartupState::new();
        let traces = TracesState::new();
        let tweaks = TweaksState::new();
        let programs = UninstallState::new();

        let mut app = Self {
            page: initial_page(),
            settings,
            cleanup,
            registry,
            registry_editor,
            snapshots,
            rollback,
            privacy,
            community,
            disk_analysis,
            startup,
            traces,
            tweaks,
            programs,
            disk: win::disk::system_drive_space().ok(),
            disk_refreshed: Instant::now(),
            elevated: win::elevation::is_elevated(),
            toast: None,
            schedule_warning: None,
            close: CloseGuard::default(),
        };
        if app.elevated
            && let Err(err) = crate::core::schedule::migrate_legacy(&app.settings)
        {
            tracing::warn!(%err, "could not migrate scheduled tasks");
            let warning = "Не удалось подтвердить или обновить старую задачу. Проверьте владельца, действие и статус в Планировщике заданий; фоновая очистка может оставаться включённой.";
            app.schedule_warning = Some(warning.to_owned());
            app.toast(warning);
        }
        app.handle_preview_reg_arg();
        app
    }

    /// Обрабатывает запуск из контекстного меню Проводника
    /// (`chipclean.exe --preview-reg <файл>`).
    fn handle_preview_reg_arg(&mut self) {
        let args: Vec<String> = std::env::args().collect();
        let Some(position) = args.iter().position(|arg| arg == "--preview-reg") else {
            return;
        };
        let Some(path) = args.get(position + 1) else {
            return;
        };
        if self
            .registry_editor
            .enqueue_import_path(std::path::PathBuf::from(path))
        {
            self.page = Page::RegistryEditor;
        } else {
            self.toast(crate::i18n::tr(
                "Очередь предпросмотра .reg заполнена",
                ".reg preview queue is full",
            ));
        }
    }

    pub fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast {
            text: text.into(),
            created: Instant::now(),
            duration: Duration::from_secs(4),
        });
    }

    /// Includes background/off-tab jobs, not just controls on the visible page.
    fn close_inventory(&self) -> Inventory {
        Inventory::from_sections([
            (
                Page::Cleanup,
                self.cleanup.is_scanning() || self.cleanup.is_cleaning(),
                self.cleanup.pending_cleanup.is_some(),
            ),
            (
                Page::Registry,
                self.registry.is_scanning()
                    || self.registry.is_cleaning()
                    || self.registry.is_undoing(),
                self.registry.pending_confirmation,
            ),
            (
                Page::RegistryEditor,
                self.registry_editor.is_busy() || self.registry_editor.is_monitoring(),
                self.registry_editor.has_close_review(),
            ),
            (
                Page::Snapshots,
                self.snapshots.is_busy(),
                self.snapshots.pending_restore.is_some() || self.snapshots.pending_delete.is_some(),
            ),
            (
                Page::Rollback,
                self.rollback.is_busy(),
                self.rollback.pending.is_some(),
            ),
            (
                Page::Privacy,
                self.privacy.is_scanning() || self.privacy.is_cleaning(),
                self.privacy.pending_clean,
            ),
            (
                Page::Community,
                self.community.busy(),
                self.community.pending_clean,
            ),
            (Page::DiskAnalysis, self.disk_analysis.is_scanning(), false),
            (
                Page::Startup,
                self.startup.has_active_jobs(),
                self.startup.pending.is_some(),
            ),
            (
                Page::Traces,
                self.traces.is_scanning() || self.traces.is_mutating(),
                self.traces.pending_action.is_some(),
            ),
            (
                Page::Tweaks,
                self.tweaks.busy,
                self.tweaks.pending_count() > 0 || self.tweaks.editing.is_some(),
            ),
            (
                Page::Programs,
                self.programs.is_loading(),
                self.programs.has_close_review(),
            ),
        ])
    }

    fn stop_readers_for_close(&mut self) {
        self.cleanup.cancel_scan();
        self.registry.cancel_scan();
        self.registry_editor.pause_for_close();
        self.snapshots.cancel_comparison_for_close();
        self.privacy.cancel_scan();
        self.community.cancel_scan();
        self.disk_analysis.cancel_scan();
        self.traces.cancel_scan();
        // Non-cancellable readers (and all writers) drain normally.
    }

    fn draw_toast(&mut self, ctx: &egui::Context) {
        let expired = self
            .toast
            .as_ref()
            .is_some_and(|toast| toast.created.elapsed() > toast.duration);
        if expired {
            self.toast = None;
            return;
        }

        let Some(toast) = &self.toast else {
            return;
        };

        egui::Area::new(egui::Id::new("chipclean-toast"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-22.0, -22.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::SURFACE_3)
                    .stroke(egui::Stroke::new(1.0, theme::BORDER))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(16, 11))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(&toast.text)
                                .font(theme::font(12.0))
                                .color(theme::TEXT),
                        );
                    });
            });

        ctx.request_repaint_after(Duration::from_millis(120));
    }
}

impl eframe::App for ChipCleanApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        if self.close.intercept(input, &self.close_inventory()) {
            self.stop_readers_for_close();
            ctx.request_repaint();
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.close.apply_native_cancel(ctx);
        if self.close.exiting() {
            return;
        }
        let allow_followup = !self.close.holding();
        self.cleanup.poll();
        self.cleanup.poll_clean();
        self.registry.poll_scan();
        self.registry.poll_clean();
        self.registry.poll_undo();
        self.registry_editor.poll_search();
        self.registry_editor.poll_replace();
        self.registry_editor.poll_import();
        self.registry_editor.poll_export();
        self.registry_editor.poll_mutation();
        self.registry_editor.poll_stats();
        self.registry_editor.poll_monitor();
        self.snapshots.poll();
        self.rollback.poll();
        self.privacy.poll_scan();
        self.privacy.poll_clean();
        self.community.poll_scan();
        self.community.poll_clean();
        self.community.poll_update();
        self.disk_analysis.poll();
        self.startup.poll();
        self.traces.poll();
        self.traces.poll_mutation(allow_followup);
        self.programs.poll();

        if allow_followup && let Some(program) = self.programs.take_traces_request() {
            self.traces.scan_after_uninstall(&program);
            self.page = Page::Traces;
        }

        if allow_followup && self.disk_refreshed.elapsed() >= DISK_REFRESH_INTERVAL {
            if let Ok(disk) = win::disk::system_drive_space() {
                self.disk = Some(disk);
            }
            self.disk_refreshed = Instant::now();
        }
        ctx.request_repaint_after(DISK_REFRESH_INTERVAL);

        if self.close.holding()
            || self.cleanup.is_scanning()
            || self.cleanup.is_cleaning()
            || self.registry.is_scanning()
            || self.registry.is_cleaning()
            || self.registry.is_undoing()
            || self.registry_editor.is_busy()
            || self.snapshots.is_busy()
            || self.rollback.is_busy()
            || self.privacy.is_scanning()
            || self.privacy.is_cleaning()
            || self.community.is_scanning()
            || self.community.is_cleaning()
            || self.startup.has_active_jobs()
            || self.disk_analysis.is_scanning()
            || self.community.update_busy
            || self.programs.is_loading()
            || self.traces.is_scanning()
            || self.traces.is_mutating()
        {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.close.exiting() {
            return;
        }
        if self.close.holding() {
            let inventory = self.close_inventory();
            self.close.show(ui, &inventory);
            if !self.close.holding() {
                self.registry_editor.resume_after_close();
                ui.ctx().request_repaint();
            }
            return;
        }
        let settings_before = self.settings.clone();

        ui::sidebar::show(self, ui);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(egui::Margin::symmetric(26, 22)),
            )
            .show(ui, |ui| match self.page {
                Page::Cleanup => ui::cleanup::show(ui, &mut self.cleanup, &mut self.settings),
                Page::Registry => ui::registry::show(ui, &mut self.registry),
                Page::RegistryEditor => ui::registry_editor::show(ui, &mut self.registry_editor),
                Page::Snapshots => ui::snapshots::show(ui, &mut self.snapshots),
                Page::Rollback => ui::rollback::show(ui, &mut self.rollback),
                Page::Privacy => ui::privacy::show(ui, &mut self.privacy),
                Page::Community => ui::community::show(ui, &mut self.community),
                Page::Express => ui::express::show(
                    ui,
                    &mut self.cleanup,
                    &mut self.privacy,
                    &mut self.startup,
                    &mut self.tweaks,
                    self.settings.downloads_older_than_days,
                    &mut self.page,
                ),
                Page::DiskAnalysis => ui::disk_analysis::show(ui, &mut self.disk_analysis),
                Page::Startup => ui::startup::show(ui, &mut self.startup),
                Page::Traces => ui::traces::show(ui, &mut self.traces),
                Page::Tweaks => ui::tweaks::show(ui, &mut self.tweaks),
                Page::Programs => ui::uninstall::show(ui, &mut self.programs),
                Page::Settings => {
                    if let Some(warning) = &self.schedule_warning {
                        ui.label(egui::RichText::new(warning).color(theme::WARNING));
                        ui.add_space(8.0);
                    }
                    ui::settings::show(ui, &mut self.settings);
                }
                Page::Help => ui::help::show(ui),
            });

        let settings_saved = if self.settings != settings_before {
            match config::save(&self.settings) {
                Ok(()) => true,
                Err(err) => {
                    tracing::warn!(%err, "failed to save settings");
                    self.toast("Не удалось сохранить настройки");
                    false
                }
            }
        } else {
            true
        };

        // Синхронизация языка интерфейса.
        if self.settings.lang != settings_before.lang {
            i18n::set_lang_force(i18n::Lang::from_code(&self.settings.lang));
        }

        // Синхронизация фоновой очистки с Планировщиком заданий.
        let schedule_changed = self.settings.background_cleanup_enabled
            != settings_before.background_cleanup_enabled
            || self.settings.background_cleanup_hour != settings_before.background_cleanup_hour
            || self.settings.background_cleanup_minute != settings_before.background_cleanup_minute;
        let startup_check_changed =
            self.settings.startup_check_enabled != settings_before.startup_check_enabled;
        if schedule_changed || startup_check_changed {
            let mut warnings = Vec::new();
            if !settings_saved {
                warnings.push("Настройки не сохранены. Отображается последнее известное сохранённое состояние; изменения необходимо повторить.".to_owned());
            }

            if schedule_changed
                && (settings_saved || !self.settings.background_cleanup_enabled)
                && let Err(err) = crate::core::schedule::apply_enabled(
                    self.settings.background_cleanup_enabled,
                    self.settings.background_cleanup_hour,
                    self.settings.background_cleanup_minute,
                )
            {
                tracing::warn!(%err, "failed to sync background cleanup task");
                warnings.push(format!("Не подтверждено изменение ежедневной задачи: {err:#}. Фоновая очистка может оставаться включённой; проверьте Планировщик заданий."));
            }
            if startup_check_changed
                && (settings_saved || !self.settings.startup_check_enabled)
                && let Err(err) = crate::core::schedule::apply_startup_check_enabled(
                    self.settings.startup_check_enabled,
                )
            {
                tracing::warn!(%err, "failed to sync startup check task");
                warnings.push(format!("Не подтверждено изменение задачи при входе: {err:#}. Фоновая очистка может оставаться включённой; проверьте Планировщик заданий."));
            }

            if !settings_saved {
                // In particular, never show an unsaved toggle as disabled after
                // deletion also failed. Without a trusted write or confirmed
                // task deletion, disabling cannot be guaranteed.
                self.settings.background_cleanup_enabled =
                    settings_before.background_cleanup_enabled;
                self.settings.background_cleanup_hour = settings_before.background_cleanup_hour;
                self.settings.background_cleanup_minute = settings_before.background_cleanup_minute;
                self.settings.startup_check_enabled = settings_before.startup_check_enabled;
            }
            if !warnings.is_empty() {
                let warning = warnings.join("\n");
                self.schedule_warning = Some(warning.clone());
                self.toast(warning);
            } else if let Some(warning) = &self.schedule_warning {
                // Keep a previous warning until both task states can be read.
                if crate::core::schedule::is_registered().is_ok()
                    && crate::core::schedule::is_startup_check_registered().is_ok()
                {
                    self.schedule_warning = None;
                } else {
                    tracing::debug!(%warning, "scheduled task status remains unconfirmed");
                }
            }
        }

        self.draw_toast(ui.ctx());
    }
}
