use egui::{Align2, CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Stroke, Ui, Vec2};
use egui_phosphor::regular as ph;
use serde::Deserialize;

use crate::{
    app::Page,
    core::{
        privacy_state::PrivacyState,
        source_list::SourceList,
        startup_state::{StartupState, StartupTab},
        state::CleanupState,
        tweaks_state::TweaksState,
    },
    i18n::tr,
    theme::*,
    ui::{common, format, widgets},
};

#[derive(Debug, Deserialize)]
struct LastBackground {
    ts: String,
    #[serde(default)]
    event: String,
    #[serde(default)]
    bytes: u64,
    #[serde(default)]
    files: u64,
    #[serde(default)]
    errors: u64,
    #[serde(default)]
    cancelled: bool,
    #[serde(default)]
    elapsed_ms: u64,
    #[serde(default)]
    message: String,
}

fn load_last_background() -> Option<LastBackground> {
    let path = crate::config::background_result_path();
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn background_summary_card(ui: &mut Ui, summary: &LastBackground) {
    Frame::new()
        .fill(ACCENT_SOFT)
        .stroke(Stroke::new(1.0, ACCENT))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(ph::CLOCK)
                        .font(FontId::new(17.0, FontFamily::Proportional))
                        .color(ACCENT),
                );
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    let headline = if summary.event == "background_failed" {
                        tr(
                            "Последняя фоновая очистка не удалась",
                            "Last background cleanup failed",
                        )
                        .to_owned()
                    } else if summary.cancelled {
                        tr(
                            "Последняя фоновая очистка была отменена",
                            "Last background cleanup cancelled",
                        )
                        .to_owned()
                    } else {
                        tr("Последняя фоновая очистка", "Last background cleanup").to_owned()
                    };
                    ui.label(
                        RichText::new(headline)
                            .font(font_semibold(12.5))
                            .color(TEXT),
                    );
                    let detail = if summary.event == "background_failed" {
                        summary.message.clone()
                    } else {
                        crate::trf!(
                            "Удалено {} · {} · ошибок: {} · {} · {}",
                            "Removed {} · {} · errors: {} · {} · {}",
                            format::bytes(summary.bytes),
                            format::files(summary.files),
                            summary.errors,
                            format::elapsed(std::time::Duration::from_millis(summary.elapsed_ms)),
                            summary.ts.replace('T', " ").trim_end_matches('Z'),
                        )
                    };
                    ui.label(RichText::new(detail).font(font(9.5)).color(TEXT_MUTED));
                });
            });
        });
}

pub fn show(
    ui: &mut Ui,
    cleanup: &mut CleanupState,
    privacy: &mut PrivacyState,
    startup: &mut StartupState,
    tweaks: &mut TweaksState,
    downloads_days: u32,
    page: &mut Page,
) {
    common::page_header(ui, Page::Express);

    let busy = cleanup.is_scanning()
        || cleanup.is_cleaning()
        || privacy.is_scanning()
        || privacy.is_cleaning()
        || startup.has_active_jobs()
        || startup.pending.is_some()
        || tweaks.busy;
    let pending = tweaks.pending_count() > 0 || tweaks.editing.is_some();

    ui.horizontal(|ui| {
        if widgets::primary_button(
            ui,
            tr("Все сканы", "Run all scans"),
            ph::LIGHTNING,
            !busy && !pending,
        )
        .clicked()
        {
            run_all(cleanup, privacy, startup, tweaks, downloads_days);
        }
        ui.vertical(|ui| {
            ui.label(
                RichText::new(tr(
                    "Одной кнопкой: скан системы, личные данные и автозагрузка.",
                    "Scan system files, privacy data and startup together.",
                ))
                .font(font(10.0))
                .color(TEXT_MUTED),
            );
        });
    });

    if pending {
        ui.label(tr(
            "Сначала примените или отмените изменения твиков.",
            "Apply or discard pending tweaks before scanning again.",
        ));
    }
    if busy {
        ui.spinner();
    }

    ui.add_space(18.0);

    egui::ScrollArea::vertical()
        .id_salt("express-results")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if let Some(summary) = load_last_background() {
                background_summary_card(ui, &summary);
                ui.add_space(10.0);
            }

            if card_cleanup(ui, cleanup) {
                *page = Page::Cleanup;
            }
            ui.add_space(10.0);
            if card_privacy(ui, privacy) {
                *page = Page::Privacy;
            }
            ui.add_space(10.0);
            if card_startup(ui, startup) {
                *page = Page::Startup;
            }
            ui.add_space(10.0);
            if card_tweaks(ui, tweaks) {
                *page = Page::Tweaks;
            }
        });
}

fn run_all(
    cleanup: &mut CleanupState,
    privacy: &mut PrivacyState,
    startup: &mut StartupState,
    tweaks: &mut TweaksState,
    downloads_days: u32,
) {
    cleanup.start_scan(downloads_days);
    privacy.scan();
    startup.refresh();
    if crate::core::tweaks::legacy_edit_enabled() {
        tweaks.scan();
    }
}

fn card_cleanup(ui: &mut Ui, cleanup: &CleanupState) -> bool {
    let (bytes, files) = cleanup
        .results
        .values()
        .fold((0u64, 0u64), |(b, f), outcome| {
            (b + outcome.bytes, f + outcome.files)
        });
    let status = if cleanup.is_cleaning() {
        tr("Идёт очистка…", "Cleaning…")
    } else if cleanup.is_scanning() {
        tr("Идёт сканирование…", "Scanning…")
    } else if cleanup.results.is_empty() {
        tr("Нет результатов сканирования", "No scan results")
    } else {
        tr("Есть результаты сканирования", "Scan results available")
    };

    summary_card(
        ui,
        ph::BROOM,
        tr("Очистка системы", "System cleanup"),
        &crate::trf!(
            "Просканировано категорий: {}",
            "Categories scanned: {}",
            cleanup.results.len()
        ),
        status,
        bytes,
        files,
    )
}

fn card_privacy(ui: &mut Ui, privacy: &PrivacyState) -> bool {
    let (bytes, files) = privacy.scans.values().fold((0u64, 0u64), |(b, f), scan| {
        (b + scan.bytes, f + scan.files)
    });
    let status = if privacy.is_cleaning() {
        tr("Идёт очистка…", "Cleaning…")
    } else if privacy.is_scanning() {
        tr("Идёт сканирование…", "Scanning…")
    } else if privacy.scans.is_empty() {
        tr("Нет результатов сканирования", "No scan results")
    } else {
        tr("Есть результаты сканирования", "Scan results available")
    };

    summary_card(
        ui,
        ph::FINGERPRINT,
        tr("Личные данные", "Privacy"),
        &crate::trf!(
            "Просканировано целей: {}",
            "Targets scanned: {}",
            privacy.scans.len()
        ),
        status,
        bytes,
        files,
    )
}

fn card_startup(ui: &mut Ui, startup: &StartupState) -> bool {
    let counts = [StartupTab::Run, StartupTab::Tasks, StartupTab::Services]
        .map(|tab| startup.total_count(tab));
    let total: Option<usize> = counts.iter().copied().sum();
    let status = if startup.run.failed() || startup.tasks.failed() || startup.services.failed() {
        tr("Часть списков недоступна", "Some lists are unavailable")
    } else if matches!(startup.run, SourceList::Loading)
        || matches!(startup.tasks, SourceList::Loading)
        || matches!(startup.services, SourceList::Loading)
    {
        tr("Загрузка…", "Loading…")
    } else if total.is_some() {
        tr("Списки прочитаны", "Lists read")
    } else {
        tr("Нет полных результатов", "Incomplete results")
    };
    let display = |n: Option<usize>| n.map_or_else(|| "—".into(), |n| n.to_string());
    let [run, tasks, services] = counts.map(display);
    summary_card(
        ui,
        ph::ROCKET_LAUNCH,
        tr("Автозагрузка", "Startup"),
        &crate::trf!(
            "Записи: {} · Задачи: {} · Службы: {} · Всего: {}",
            "Entries: {} · Tasks: {} · Services: {} · Total: {}",
            run,
            tasks,
            services,
            display(total)
        ),
        status,
        0,
        0,
    )
}

fn card_tweaks(ui: &mut Ui, tweaks: &TweaksState) -> bool {
    let active = tweaks
        .entries
        .iter()
        .filter(|entry| entry.current == Some(true))
        .count();
    let changed = tweaks.pending_count();
    let status = if !crate::core::tweaks::legacy_edit_enabled() {
        tr(
            "Старый каталог: только просмотр",
            "Legacy catalogue: read-only",
        )
    } else if tweaks.error.is_some() {
        tr("Ошибка сканирования", "Scan error")
    } else if !tweaks.scanned {
        tr("Нет результатов сканирования", "No scan results")
    } else if changed > 0 {
        tr("Есть ожидающие изменения", "Pending changes")
    } else {
        tr("Есть результаты сканирования", "Scan results available")
    };

    summary_card(
        ui,
        ph::SLIDERS_HORIZONTAL,
        tr("Твики", "Tweaks"),
        &crate::trf!(
            "Всего: {} · Включено: {}",
            "Total: {} · Enabled: {}",
            tweaks.entries.len(),
            active
        ),
        status,
        0,
        0,
    )
}

#[allow(clippy::too_many_arguments)]
fn summary_card(
    ui: &mut Ui,
    icon: &str,
    title: &str,
    detail: &str,
    status: &str,
    bytes: u64,
    files: u64,
) -> bool {
    let mut open = false;
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(42.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(10), ACCENT_SOFT);
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    icon,
                    FontId::new(20.0, FontFamily::Proportional),
                    ACCENT,
                );
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).font(font_semibold(13.5)).color(TEXT));
                    ui.add_space(2.0);
                    ui.label(RichText::new(detail).font(font(10.0)).color(TEXT_MUTED));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.vertical(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::secondary_button(ui, tr("Открыть", "Open")).clicked()
                            {
                                open = true;
                            }
                            ui.add_space(8.0);
                            widgets::badge(ui, status, TEXT_MUTED);
                        });
                        if bytes > 0 {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · {}",
                                            format::bytes(bytes),
                                            format::files(files)
                                        ))
                                        .font(font(9.5))
                                        .color(TEXT_DIM),
                                    );
                                },
                            );
                        }
                    });
                });
            });
        });
    open
}

#[cfg(test)]
mod source_status_tests {
    use super::*;
    use crate::core::startup_state::Message;
    #[test]
    fn startup_card_requires_three_ready_sources_and_ignores_action_reports() {
        let mut startup = StartupState::new();
        startup.run = SourceList::Ready(vec![]);
        startup.tasks = SourceList::Failed("fixture".into());
        startup.services = SourceList::Loading;
        startup.message = Some(Message {
            is_error: false,
            text: "unrelated operation succeeded".into(),
        });
        let labels = crate::ui::painted_labels(|ui| {
            card_startup(ui, &startup);
        });
        assert!(
            labels.contains("Часть списков недоступна")
                || labels.contains("Some lists are unavailable")
        );
        assert!(labels.contains("Всего: —") || labels.contains("Total: —"));
        startup.tasks = SourceList::Ready(vec![]);
        let labels = crate::ui::painted_labels(|ui| {
            card_startup(ui, &startup);
        });
        assert!(labels.contains("Загрузка…") || labels.contains("Loading…"));
        startup.services = SourceList::Ready(vec![]);
        startup.message = Some(Message {
            is_error: true,
            text: "unrelated action failed".into(),
        });
        let labels = crate::ui::painted_labels(|ui| {
            card_startup(ui, &startup);
        });
        assert!(labels.contains("Списки прочитаны") || labels.contains("Lists read"));
        assert!(labels.contains("Всего: 0") || labels.contains("Total: 0"));
    }
}
