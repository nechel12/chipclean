use egui::{CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Stroke, Ui};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    core::traces::{QuarantinedTrace, TraceCategoryId, TraceEntry, TraceKind},
    core::traces_state::{TraceScanState, TracesState},
    theme::*,
    ui::{common, format, widgets},
};

pub fn show(ui: &mut Ui, state: &mut TracesState) {
    state.ensure_loaded();
    common::page_header(ui, Page::Traces);

    egui::ScrollArea::vertical()
        .id_salt("traces-page")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            info_card(ui);
            ui.add_space(10.0);
            widgets::inline_hint(ui, ph::INFO, crate::i18n::tr(
                "Только диагностика. Здесь нельзя удалять, перемещать в карантин или восстанавливать. Старые записи сохранены; для восстановления нужен отдельный проверенный пользовательский режим или ручная проверка.",
                "Diagnostic only. This page cannot delete, quarantine or restore files. Existing records are preserved; recovery requires a separate verified user mode or manual review.",
            ), WARNING);
            if let Some(program) = &state.focus_program {
                ui.add_space(10.0);
                widgets::inline_hint(
                    ui,
                    ph::FOOTPRINTS,
                    &format!("Общая диагностика после удаления «{program}» · только просмотр"),
                    ACCENT,
                );
            }
            if state.focus_program.is_some()
                && widgets::secondary_button(ui, "Начать отдельную проверку").clicked()
            {
                state.start_independent_scan();
            }
            ui.add_space(14.0);
            summary(ui, state);
            ui.add_space(14.0);
            categories(ui, state);
            ui.add_space(14.0);
            findings(ui, state);
            ui.add_space(14.0);
            quarantine(ui, state);
        });
}

fn info_card(ui: &mut Ui) {
    widgets::info_panel(
        ui,
        ph::FOOTPRINTS,
        crate::i18n::tr("Следы программ", "Program traces"),
        crate::i18n::tr(
            "Это возможные следы по результатам эвристической проверки, а не доказательство ненужности. Проверяйте точные пути и доступный режим восстановления.",
            "These are heuristic matches, not proof that data is disposable. Review exact paths and available recovery options.",
        ),
        WARNING,
        |ui| {
            widgets::badge(
                ui,
                crate::i18n::tr("Требуется проверка", "Review required"),
                WARNING,
            );
        },
    );
}

fn summary(ui: &mut Ui, state: &mut TracesState) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "Выбрано {} из {}",
                            state.selected.len(),
                            state.categories.len()
                        ))
                        .font(font_semibold(15.0))
                        .color(TEXT),
                    );
                    ui.add_space(2.0);
                    status_line(ui, state);

                    for message in [&state.mutation_message, &state.message].into_iter().flatten() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(&message.text)
                                .font(font(9.5))
                                .color(if message.is_error { ACCENT } else { SUCCESS }),
                        );
                    }
                });

                ui.horizontal_wrapped(|ui| {
                    if state.is_scanning() {
                        if widgets::primary_button(ui, "Остановить", ph::X, true).clicked()
                        {
                            state.cancel_scan();
                        }
                    } else {
                        let enabled = !state.selected.is_empty() && !state.is_mutating();
                        if widgets::primary_button(
                            ui,
                            "Проверить следы",
                            ph::MAGNIFYING_GLASS,
                            enabled,
                        )
                        .clicked()
                            && enabled
                        {
                            state.start_scan();
                        }
                    }
                });
            });

            if state.is_scanning() {
                ui.add_space(14.0);
                let (done, total, current) = state.scan_progress();
                widgets::progress(ui, done as f32 / total.max(1) as f32, 5.0, ACCENT);
                ui.add_space(6.0);
                let current = current
                    .and_then(|id| {
                        state
                            .categories
                            .iter()
                            .find(|category| category.id == id)
                            .map(|category| category.title)
                    })
                    .unwrap_or("Подготовка…");
                ui.label(
                    RichText::new(format!("Поиск следов: {done} из {total} · {current}"))
                        .font(font(10.0))
                        .color(TEXT_MUTED),
                );
            }

            if state.is_mutating() {
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new("Обработка следов…")
                            .font(font(10.0))
                            .color(TEXT_MUTED),
                    );
                });
            }

            if !state.entries.is_empty()
                && state.selected != state.scanned_categories
                && !state.is_scanning()
            {
                ui.add_space(8.0);
                widgets::inline_hint(
                    ui,
                    ph::INFO,
                    "Выбор изменился. Запустите проверку заново, чтобы обновить список.",
                    TEXT_MUTED,
                );
            }

            if state
                .categories
                .iter()
                .any(|category| category.experimental && state.selected.contains(&category.id))
            {
                ui.add_space(8.0);
                widgets::inline_hint(
                    ui,
                    ph::WARNING,
                    "Глубокий поиск — тестовая эвристика AppData/ProgramData. Возможны ложные срабатывания; проверяйте каждый путь.",
                    WARNING,
                );
            }

        });
}

fn status_line(ui: &mut Ui, state: &TracesState) {
    match &state.scan {
        TraceScanState::Idle => {
            ui.label(
                RichText::new(if state.refresh_deferred() {
                    crate::i18n::tr("Требуется новая проверка", "A new scan is required")
                } else {
                    crate::i18n::tr(
                        "Нет текущего результата проверки",
                        "No current scan results",
                    )
                })
                .font(font(10.5))
                .color(TEXT_DIM),
            );
        }
        TraceScanState::Scanning {
            done,
            total,
            started,
            ..
        } => {
            ui.label(
                RichText::new(format!(
                    "Идёт поиск следов · {done} из {total} · {}",
                    format::elapsed(started.elapsed())
                ))
                .font(font(10.5))
                .color(TEXT_MUTED),
            );
        }
        TraceScanState::Done {
            findings,
            elapsed,
            cancelled,
        } => {
            let current = state.scan_matches_selection();
            let text = if *cancelled {
                crate::i18n::tr(
                    "Проверка остановлена. Полного результата нет.",
                    "Scan stopped. No complete result.",
                )
                .into()
            } else if state.selected != state.scanned_categories {
                crate::i18n::tr(
                    "Набор проверок изменён. Проверьте текущий выбор.",
                    "The selection has changed. Scan the current selection.",
                )
                .into()
            } else if !current {
                crate::i18n::tr(
                    "Отчёт поиска неполный.",
                    "The trace scan report is incomplete.",
                )
                .into()
            } else {
                crate::trf!(
                    "Среди прочитанных записей находок: {} · {}",
                    "Findings among readable entries: {} · {}",
                    findings,
                    format::elapsed(*elapsed)
                )
            };
            ui.label(RichText::new(text).font(font(10.5)).color(if current {
                TEXT_MUTED
            } else {
                WARNING
            }));
        }
        TraceScanState::Failed(message) => {
            ui.label(RichText::new(message).font(font(10.5)).color(ACCENT));
        }
    }
    for error in &state.scan_errors {
        ui.label(RichText::new(error).font(font(9.5)).color(WARNING));
    }
}

fn categories(ui: &mut Ui, state: &mut TracesState) {
    ui.label(
        RichText::new("Разделы поиска")
            .font(font_semibold(12.0))
            .color(TEXT),
    );
    ui.add_space(3.0);
    ui.label(
        RichText::new("Отключённые разделы не сканируются.")
            .font(font(9.5))
            .color(TEXT_DIM),
    );
    ui.add_space(6.0);

    let busy = state.is_scanning() || state.is_mutating();
    let scanned = state.scan_matches_selection();
    let categories = &state.categories;
    let selected = &mut state.selected;
    let entries = &state.entries;

    for category in categories {
        let checked = selected.contains(&category.id);
        let count = if scanned && state.scanned_categories.contains(&category.id) {
            Some(
                entries
                    .iter()
                    .filter(|entry| entry.category == category.id)
                    .count()
                    .to_string(),
            )
        } else {
            None
        };

        let response = widgets::selectable_row(
            ui,
            category.icon,
            category.title,
            category.summary,
            checked,
            !busy,
            widgets::risk_color(category.risk),
            count.as_deref(),
        );

        if response.clicked() && !busy {
            if checked {
                selected.remove(&category.id);
            } else {
                selected.insert(category.id);
            }
        }
        ui.add_space(2.0);
    }
}

fn findings(ui: &mut Ui, state: &mut TracesState) {
    if !matches!(state.scan, TraceScanState::Done { .. }) {
        return;
    }

    let current = state.scan_matches_selection();
    if state.selected != state.scanned_categories {
        return;
    }
    if state.entries.is_empty() {
        if current {
            ui.label(RichText::new(crate::i18n::tr(
                "Среди доступных записей следов не найдено. Недоступные записи могли быть пропущены.",
                "No traces found among readable entries. Inaccessible entries may have been skipped.",
            )).color(TEXT_MUTED));
        }
        return;
    }
    ui.label(
        RichText::new(crate::trf!(
            "Диагностические находки: {}",
            "Diagnostic matches: {}",
            state.entries.len(),
        ))
        .font(font_semibold(12.0))
        .color(TEXT),
    );
    if !current {
        ui.label(
            RichText::new(crate::i18n::tr(
                "Неполный результат, только для просмотра.",
                "Partial results, for reference only.",
            ))
            .color(WARNING),
        );
    }
    ui.add_space(6.0);

    for category in &state.categories {
        let items: Vec<_> = state
            .entries
            .iter()
            .filter(|entry| entry.category == category.id)
            .collect();
        if items.is_empty() {
            continue;
        }

        ui.label(
            RichText::new(format!("{} · {}", category.title, items.len()))
                .font(font_semibold(10.5))
                .color(widgets::risk_color(category.risk)),
        );
        ui.add_space(4.0);

        for entry in items {
            trace_row(ui, entry);
            ui.add_space(5.0);
        }
        ui.add_space(8.0);
    }
}

fn trace_row(ui: &mut Ui, entry: &TraceEntry) {
    let tooltip = match &entry.kind {
        TraceKind::Shortcut { target } => format!("Цель: {}", target.display()),
        TraceKind::OrphanFolder { evidence } => {
            format!("Деинсталлятор: {}", evidence.display())
        }
        TraceKind::DataFolder { reason } => format!("Эвристика: {reason}"),
    };

    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(category_icon(entry.category))
                        .font(FontId::new(16.0, FontFamily::Proportional))
                        .color(widgets::risk_color(category_risk(entry.category))),
                );
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(&entry.title)
                            .font(font_semibold(11.0))
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new(&entry.detail)
                            .font(font(9.5))
                            .color(TEXT_MUTED),
                    );
                    if let Some(bytes) = entry.observed_bytes {
                        ui.label(
                            RichText::new(crate::trf!(
                                "Размер при проверке: {}",
                                "Size at scan: {}",
                                format::bytes(bytes),
                            ))
                            .font(font(9.5))
                            .color(TEXT_DIM),
                        );
                    }
                    ui.add(
                        egui::Label::new(
                            RichText::new(entry.path.display().to_string())
                                .font(FontId::new(8.5, FontFamily::Monospace))
                                .color(TEXT_DIM),
                        )
                        .truncate(),
                    )
                    .on_hover_text(entry.path.display().to_string());
                });
            });
        })
        .response
        .on_hover_text(tooltip);
}

fn quarantine(ui: &mut Ui, state: &TracesState) {
    if let Some(error) = &state.quarantine_error {
        ui.label(
            RichText::new(crate::trf!(
                "Не удалось прочитать записи восстановления: {}",
                "Could not read recovery records: {}",
                error,
            ))
            .color(WARNING),
        );
        return;
    }
    if !state.quarantine_loaded {
        return;
    }
    ui.label(
        RichText::new(crate::trf!(
            "Сохранённые записи карантина: {} (только просмотр)",
            "Preserved quarantine records: {} (read-only)",
            state.quarantined.len(),
        ))
        .font(font_semibold(12.0))
        .color(TEXT),
    );
    for entry in &state.quarantined {
        quarantine_row(ui, entry);
        ui.add_space(5.0);
    }
}

fn quarantine_row(ui: &mut Ui, entry: &QuarantinedTrace) {
    Frame::new()
        .fill(SURFACE)
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                RichText::new(&entry.title)
                    .font(font_semibold(12.0))
                    .color(TEXT),
            );
            for (label, path) in [
                (
                    crate::i18n::tr("Исходный путь", "Original path"),
                    &entry.original_path,
                ),
                (
                    crate::i18n::tr("Сохранённый путь", "Stored path"),
                    &entry.stored_path,
                ),
            ] {
                ui.label(label);
                ui.add(
                    egui::Label::new(
                        RichText::new(path.display().to_string())
                            .monospace()
                            .color(TEXT_MUTED),
                    )
                    .wrap()
                    .selectable(true),
                );
            }
            ui.label(RichText::new(&entry.quarantined_at).color(TEXT_DIM));
        });
}

fn category_icon(id: TraceCategoryId) -> &'static str {
    match id {
        TraceCategoryId::BrokenShortcuts => ph::LINK_SIMPLE_BREAK,
        TraceCategoryId::OrphanedFolders => ph::FOLDER_SIMPLE,
        TraceCategoryId::DeepLeftovers => ph::MAGNIFYING_GLASS_PLUS,
    }
}

fn category_risk(id: TraceCategoryId) -> crate::core::model::Risk {
    match id {
        TraceCategoryId::BrokenShortcuts => crate::core::model::Risk::Caution,
        TraceCategoryId::OrphanedFolders | TraceCategoryId::DeepLeftovers => {
            crate::core::model::Risk::Advanced
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancelled_scan_and_index_error_do_not_paint_a_clean_inventory() {
        let mut state = TracesState::new();
        state.scanned_categories = state.selected.clone();
        state.scan = TraceScanState::Done {
            findings: 0,
            elapsed: Default::default(),
            cancelled: true,
        };
        state.quarantine_error = Some("fixture recovery index denied".into());
        let labels = crate::ui::painted_labels(|ui| {
            status_line(ui, &state);
            findings(ui, &mut state);
            quarantine(ui, &state);
        });
        assert!(labels.contains("fixture recovery index denied"));
        assert!(labels.contains("Полного результата нет") || labels.contains("No complete result"));
        assert!(!labels.contains("No traces found") && !labels.contains("следов не найдено"));
        assert!(
            !labels.contains("Preserved quarantine records: 0")
                && !labels.contains("Сохранённые записи карантина: 0")
        );
    }
}
