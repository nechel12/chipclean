use egui::{CornerRadius, Frame, Margin, RichText, Stroke, Ui};

use crate::{
    app::Page,
    core::disk_analysis_state::DiskAnalysisState,
    i18n::tr,
    theme::*,
    ui::{common, format},
};

pub fn show(ui: &mut Ui, state: &mut DiskAnalysisState) {
    common::page_header(ui, Page::DiskAnalysis);
    toolbar(ui, state);
    ui.add_space(12.0);
    summary(ui, state);
    ui.add_space(10.0);

    if state.failed && state.result_matches_selection() {
        ui.colored_label(
            ERROR_TEXT,
            if state.root_unavailable {
                tr(
                    "Не удалось открыть выбранный том. Проверьте, что он подключён и доступен.",
                    "The selected volume could not be opened. Check that it is connected and accessible.",
                )
            } else {
                tr(
                    "Сканирование завершилось неожиданно. Полных результатов нет.",
                    "The scan ended unexpectedly. No complete results are available.",
                )
            },
        );
    }
    if !state.completed || !state.result_matches_selection() {
        return;
    }
    egui::ScrollArea::vertical()
        .id_salt("disk-analysis-page")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if state.top_files.is_empty() {
                ui.label(if state.cancelled {
                    tr(
                        "До отмены файлы не прочитаны.",
                        "No files were read before cancellation.",
                    )
                } else {
                    tr(
                        "Доступные для чтения файлы не найдены.",
                        "No readable files found.",
                    )
                });
            } else {
                for entry in state.top_files.iter().take(150) {
                    file_row(ui, entry);
                    ui.separator();
                }
            }
        });
}

fn toolbar(ui: &mut Ui, state: &mut DiskAnalysisState) {
    let scanning = state.is_scanning();
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(tr("Том", "Volume"))
                .font(font(11.0))
                .color(TEXT_MUTED),
        );
        ui.add_enabled_ui(!scanning, |ui| {
            for drive in state.roots.clone() {
                let selected = drive == state.selected_root;
                if ui
                    .selectable_label(selected, &drive)
                    .on_hover_text(crate::trf!("Выбрать том {}", "Select volume {}", drive))
                    .clicked()
                {
                    state.select_root(drive);
                }
            }
        });
    });
    ui.horizontal(|ui| {
        if scanning {
            if ui
                .add_enabled(
                    !state.cancel_requested,
                    egui::Button::new(if state.cancel_requested {
                        tr("Отмена…", "Cancelling…")
                    } else {
                        tr("Отмена", "Cancel")
                    }),
                )
                .clicked()
            {
                state.cancel_scan();
            }
            ui.spinner();
        } else if ui
            .add_enabled(
                state.roots.contains(&state.selected_root),
                egui::Button::new(tr("Сканировать", "Scan")),
            )
            .clicked()
        {
            state.start_scan();
        }
    });

    if scanning {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
        ui.add_space(8.0);
        if state.progress_current.is_empty() {
            ui.label(tr("Сбор данных…", "Collecting data…"));
        } else {
            ui.label(crate::trf!(
                "Собрано файлов: {}",
                "Files collected: {}",
                state.progress_collected
            ));
            ui.label(
                RichText::new(&state.progress_current)
                    .font(font(9.0))
                    .color(TEXT_MUTED),
            )
            .on_hover_text(&state.progress_current);
        }
    }
}

fn summary(ui: &mut Ui, state: &DiskAnalysisState) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            let headline = if !state.result_matches_selection() {
                if let Some(root) = &state.result_root {
                    crate::trf!(
                        "Последние данные относятся к {}. Запустите сканирование {}.",
                        "The last scan targeted {}. Scan {} to see its results.",
                        root,
                        state.selected_root
                    )
                } else {
                    tr("Сканирование не запускалось", "Scan not started").to_owned()
                }
            } else if state.is_scanning() {
                crate::trf!("Сканирование {}…", "Scanning {}…", state.selected_root)
            } else if state.failed {
                tr("Ошибка сканирования", "Scan failed").to_owned()
            } else if state.completed {
                let totals = crate::trf!(
                    "{}: просканировано {} · {}",
                    "{}: scanned {} · {}",
                    state.selected_root,
                    format::bytes(state.total_bytes),
                    format::files(state.files_count)
                );
                if state.cancelled {
                    crate::trf!(
                        "Частичный результат после отмены. {}",
                        "Partial result after cancellation. {}",
                        totals
                    )
                } else {
                    totals
                }
            } else {
                tr("Сканирование не запускалось", "Scan not started").to_owned()
            };
            ui.label(
                RichText::new(headline)
                    .font(font_semibold(13.0))
                    .color(TEXT),
            );
            if state.completed && state.result_matches_selection() {
                if state.read_errors > 0 {
                    ui.colored_label(
                        WARNING,
                        crate::trf!(
                            "Неполный результат: ошибок чтения — {}. Недоступные данные не включены.",
                            "Partial result: {} read errors. Inaccessible data is not included.",
                            state.read_errors
                        ),
                    );
                }
                ui.label(
                    RichText::new(crate::trf!(
                        "Затрачено: {} · показано крупнейших: {}",
                        "Elapsed: {} · largest files shown: {}",
                        format::elapsed(state.elapsed),
                        state.top_files.len().min(150)
                    ))
                    .font(font(9.5))
                    .color(TEXT_MUTED),
                );
                ui.label(RichText::new(tr(
                    "Сумма размеров прочитанных файлов, а не занятое место: жёсткие ссылки считаются отдельно.",
                    "This sums readable file lengths, not space used on the drive. Hard links are counted separately.",
                )).font(font(9.5)).color(TEXT_DIM));
            }
        });
}

fn file_row(ui: &mut Ui, entry: &crate::core::disk_analysis::DiskFileEntry) {
    let path = entry.path.display().to_string();
    let name = entry
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());
    let parent = entry
        .path
        .parent()
        .map(|parent| parent.display().to_string())
        .unwrap_or_default();
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
        ui.label(
            RichText::new(format::bytes(entry.size))
                .font(font_semibold(12.0))
                .color(TEXT),
        );
        ui.vertical(|ui| {
            ui.add(
                egui::Label::new(RichText::new(&name).font(font_semibold(12.0)).color(TEXT))
                    .wrap()
                    .selectable(true),
            )
            .on_hover_text(&path);
            ui.add(
                egui::Label::new(RichText::new(&parent).font(font(11.0)).color(TEXT_MUTED))
                    .wrap()
                    .selectable(true),
            )
            .on_hover_text(&path);
        });
    });
}
