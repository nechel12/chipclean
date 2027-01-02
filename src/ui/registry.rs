use std::path::Path;

use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Sense, Stroke, Ui,
    Vec2,
};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    config,
    core::{
        model::Risk,
        registry::{RegistryCategoryId, RegistryFinding},
        registry_state::{RegistryCleanState, RegistryScanState, RegistryState},
    },
    theme::*,
    ui::{common, format, widgets},
};

pub fn show(ui: &mut Ui, state: &mut RegistryState) {
    let was_open = state.pending_confirmation;
    common::page_header(ui, Page::Registry);

    egui::ScrollArea::vertical()
        .id_salt("registry-page")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            info_card(ui, state.categories.len());
            ui.add_space(14.0);
            summary(ui, state);
            ui.add_space(14.0);
            categories(ui, state);
            ui.add_space(14.0);
            findings(ui, state);
        });

    if widgets::modal_ready(ui.ctx(), "registry", was_open, state.pending_confirmation) {
        confirmation_modal(ui.ctx(), state);
    }
}

fn info_card(ui: &mut Ui, category_count: usize) {
    widgets::info_panel(
        ui,
        ph::SHIELD_CHECK,
        crate::i18n::tr("Проверка реестра", "Registry check"),
        crate::i18n::tr(
            "Проверка записей удаления, автозагрузки, App Paths, COM/ActiveX, SharedDLLs и других разделов. Перед изменениями проверьте найденную запись и возможность восстановления.",
            "Checks uninstall entries, startup, App Paths, COM/ActiveX, SharedDLLs and other sections. Review the entry and recovery options before making changes.",
        ),
        ACCENT,
        |ui| {
            widgets::badge(
                ui,
                &crate::trf!("{} проверок", "{} checks", category_count),
                TEXT_MUTED,
            );
        },
    );
}

fn summary(ui: &mut Ui, state: &mut RegistryState) {
    let backup_dir = match &state.clean {
        RegistryCleanState::Done { backup_dir, .. } => Some(backup_dir.clone()),
        RegistryCleanState::Cleaning {
            backup_dir: Some(dir),
            ..
        } => Some(dir.clone()),
        _ => None,
    };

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
                });

                ui.horizontal_wrapped(
                    |ui| {
                        let scanning = state.is_scanning();
                        let cleaning = state.is_cleaning();

                        if cleaning {
                            if widgets::primary_button(ui, "Остановить", ph::X, true).clicked() {
                                state.cancel_clean();
                            }
                        } else if scanning {
                            if widgets::primary_button(ui, "Остановить", ph::X, true).clicked() {
                                state.cancel_scan();
                            }
                        } else if state.can_clean() {
                            if widgets::primary_button(ui, "Удалить записи", ph::TRASH, true)
                                .clicked()
                            {
                                state.request_cleanup();
                            }
                            ui.add_space(8.0);
                            if widgets::secondary_button_icon(
                                ui,
                                "Проверить снова",
                                ph::MAGNIFYING_GLASS,
                            )
                            .clicked()
                            {
                                state.start_scan();
                            }
                        } else {
                            let enabled = !state.selected.is_empty();
                            let label = if matches!(state.scan, RegistryScanState::Done { .. }) {
                                "Проверить снова"
                            } else {
                                "Проверить реестр"
                            };
                            if widgets::primary_button(
                                ui,
                                label,
                                ph::MAGNIFYING_GLASS,
                                enabled,
                            )
                            .clicked()
                                && enabled
                            {
                                state.start_scan();
                            }
                        }
                    },
                );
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
                    RichText::new(format!("Проверка реестра: {done} из {total} · {current}"))
                        .font(font(10.0))
                        .color(TEXT_MUTED),
                );
            } else if state.is_cleaning() {
                ui.add_space(14.0);

                if let RegistryCleanState::Cleaning {
                    total,
                    done,
                    deleted,
                    errors,
                    current,
                    started,
                    ..
                } = &state.clean
                {
                    widgets::progress(ui, *done as f32 / (*total).max(1) as f32, 5.0, ACCENT);
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "Очистка реестра: {done} из {total} · {} · {}",
                            shorten(current, 70),
                            format::elapsed(started.elapsed())
                        ))
                        .font(font(10.0))
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(2.0);
                    let mut text = format!("Удалено: {deleted}");
                    if *errors > 0 {
                        text.push_str(&format!(" · ошибок: {errors}"));
                    }
                    ui.label(
                        RichText::new(text)
                            .font(font(10.0))
                            .color(if *errors > 0 { WARNING } else { TEXT_MUTED }),
                    );
                }
            }

            ui.add_space(10.0);

            if !state.is_cleaning() {
                widgets::inline_hint(
                    ui,
                    ph::SHIELD_CHECK,
                    "Перед изменением реестра создаётся .reg-бэкап в папке данных ChipClean.",
                    TEXT_DIM,
                );

                if !state.findings.is_empty()
                    && state.selected != state.scanned_categories
                    && !state.is_scanning()
                {
                    widgets::inline_hint(
                        ui,
                        ph::INFO,
                        "Выбор изменился. Запустите проверку заново, чтобы обновить список записей.",
                        TEXT_MUTED,
                    );
                }
            }

            if let Some(dir) = backup_dir {
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("Бэкап: {}", shorten(&dir.display().to_string(), 72)))
                            .font(font(9.0))
                            .color(TEXT_DIM),
                    )
                    .on_hover_text(dir.display().to_string());
                    if widgets::secondary_button(ui, "Открыть папку").clicked() {
                        open_dir(&dir);
                    }
                    if let RegistryCleanState::Done { deleted, receipt, .. } = &state.clean
                        && *deleted > 0 && !state.is_undoing()
                        && widgets::secondary_button(ui, crate::i18n::tr("Отменить очистку", "Undo cleanup")).on_hover_text(receipt.scope_label()).clicked()
                    {
                        state.start_undo();
                    }
                });
            }
            if let Some(status) = &state.undo_status {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(status)
                        .font(font(9.0))
                        .color(if status.contains("не удался") {
                            ACCENT
                        } else {
                            TEXT_MUTED
                        }),
                );
            }
        });
}

fn status_line(ui: &mut Ui, state: &RegistryState) {
    // Cleanup recovery and the latest scan have independent lifetimes.
    // Keeping a valid undo record must never suppress a new read failure.
    scan_status(ui, state);
    match &state.clean {
        RegistryCleanState::Cleaning { done, total, .. } => {
            ui.label(
                RichText::new(format!("Идёт очистка реестра · {done} из {total}"))
                    .font(font(10.5))
                    .color(ACCENT),
            );
        }
        RegistryCleanState::Done {
            deleted,
            errors,
            elapsed,
            cancelled,
            ..
        } => {
            let mut text = if *cancelled {
                format!(
                    "Последняя очистка остановлена · удалено {} · {}",
                    format::records(*deleted as u64),
                    format::elapsed(*elapsed)
                )
            } else {
                format!(
                    "Последняя очистка: удалено {} · {}",
                    format::records(*deleted as u64),
                    format::elapsed(*elapsed)
                )
            };
            if *errors > 0 {
                text.push_str(&format!(" · ошибок: {errors}"));
            }
            ui.label(RichText::new(text).font(font(10.5)).color(if *cancelled {
                WARNING
            } else {
                TEXT_MUTED
            }));
        }
        RegistryCleanState::Failed(message) => {
            ui.label(
                RichText::new(crate::trf!(
                    "Последняя очистка: {}",
                    "Last cleanup: {}",
                    message
                ))
                .font(font(10.5))
                .color(ACCENT),
            );
        }
        RegistryCleanState::Idle => {}
    }
}

fn scan_status(ui: &mut Ui, state: &RegistryState) {
    match &state.scan {
        RegistryScanState::Idle => {
            ui.label(
                RichText::new("Проверка ещё не запускалась")
                    .font(font(10.5))
                    .color(TEXT_DIM),
            );
        }
        RegistryScanState::Scanning {
            done,
            total,
            started,
            ..
        } => {
            ui.label(
                RichText::new(format!(
                    "Идёт проверка реестра · {done} из {total} · {}",
                    format::elapsed(started.elapsed())
                ))
                .font(font(10.5))
                .color(TEXT_MUTED),
            );
        }
        RegistryScanState::Done {
            findings,
            elapsed,
            cancelled,
        } => {
            let text = if *cancelled {
                format!(
                    "Проверка остановлена · найдено {} · {}",
                    format::records(*findings as u64),
                    format::elapsed(*elapsed)
                )
            } else if !state.scan_matches_selection() {
                crate::i18n::tr(
                    "Набор проверок изменён. Проверьте текущий выбор.",
                    "The selection has changed. Scan the current selection.",
                )
                .to_owned()
            } else if *findings == 0 {
                crate::trf!(
                    "Среди доступных записей находок нет · {}",
                    "No findings among the readable entries · {}",
                    format::elapsed(*elapsed)
                )
            } else {
                format!(
                    "Найдено {} · {}",
                    format::records(*findings as u64),
                    format::elapsed(*elapsed)
                )
            };
            ui.label(RichText::new(text).font(font(10.5)).color(if *cancelled {
                WARNING
            } else {
                TEXT_MUTED
            }));
        }
        RegistryScanState::Failed(message) => {
            ui.label(RichText::new(message).font(font(10.5)).color(ACCENT));
        }
    }
}

fn categories(ui: &mut Ui, state: &mut RegistryState) {
    ui.label(
        RichText::new("Разделы проверки")
            .font(font_semibold(12.0))
            .color(TEXT),
    );
    ui.add_space(3.0);
    ui.label(
        RichText::new("Только безопасное подмножество, без агрессивного поиска по всему реестру.")
            .font(font(9.5))
            .color(TEXT_DIM),
    );
    ui.add_space(6.0);

    let busy = state.is_scanning() || state.is_cleaning();
    let scanned = state.scan_matches_selection();
    let categories = &state.categories;
    let selected = &mut state.selected;
    let findings = &state.findings;

    for category in categories {
        let checked = selected.contains(&category.id);
        let count = if scanned && state.scanned_categories.contains(&category.id) {
            Some(
                findings
                    .iter()
                    .filter(|finding| finding.category == category.id)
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

    ui.add_space(4.0);
    ui.label(
        RichText::new("32/64-битные ветки (WOW6432Node) проверяются отдельными категориями; опасные категории выключены по умолчанию.")
            .font(font(9.0))
            .color(TEXT_DIM),
    );
}

fn findings(ui: &mut Ui, state: &mut RegistryState) {
    if !matches!(state.scan, RegistryScanState::Done { .. }) {
        return;
    }

    if !state.scan_matches_selection() {
        ui.label(
            RichText::new(
                if matches!(
                    state.scan,
                    RegistryScanState::Done {
                        cancelled: true,
                        ..
                    }
                ) {
                    crate::i18n::tr(
                        "Проверка остановлена. Полного результата нет.",
                        "Scan stopped. No complete result is available.",
                    )
                } else {
                    crate::i18n::tr(
                        "Результат не относится к текущему выбору. Запустите проверку снова.",
                        "This result does not cover the current selection. Scan again.",
                    )
                },
            )
            .color(WARNING),
        );
        return;
    }
    if state.findings.is_empty() {
        Frame::new()
            .fill(SURFACE)
            .stroke(Stroke::new(1.0, BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(ph::INFO)
                            .font(FontId::new(18.0, FontFamily::Proportional))
                            .color(TEXT_MUTED),
                    );
                    ui.label(
                        RichText::new(crate::i18n::tr(
                            "Среди доступных записей находок нет. Недоступные ветви могли быть пропущены.",
                            "No findings among the readable entries. Inaccessible keys may have been skipped.",
                        ))
                        .font(font(11.0))
                        .color(TEXT_MUTED),
                    );
                });
            });
        return;
    }

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!(
                "Найденные записи · {} · выбрано {}",
                state.findings.len(),
                state.selected_count()
            ))
            .font(font_semibold(12.0))
            .color(TEXT),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Снять все").clicked() {
                state.set_all_selected(false);
            }
            if ui.small_button("Выбрать все").clicked() {
                state.set_all_selected(true);
            }
            if state.ignored_count() > 0 && ui.small_button("Сбросить игнор").clicked()
            {
                state.reset_ignored();
            }
        });
    });
    ui.add_space(6.0);

    let mut selection_changes = Vec::new();
    let mut ignore_requests = Vec::new();
    egui::ScrollArea::vertical()
        .id_salt("registry-findings")
        .max_height(300.0)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (index, finding) in state.findings.iter().enumerate() {
                let mut selected = finding.selected;
                let reason =
                    crate::core::registry::selection_issue(state.scan_actor.as_ref(), finding);
                let ignore = finding_row(ui, finding, &mut selected, reason);
                if selected != finding.selected {
                    selection_changes.push((index, selected));
                }
                if ignore {
                    ignore_requests.push(index);
                }
                ui.add_space(6.0);
            }
        });
    for (index, selected) in selection_changes {
        if let Some(finding) = state.findings.get_mut(index)
            && !finding.ignored
            && crate::core::registry::selection_issue(state.scan_actor.as_ref(), finding).is_none()
        {
            finding.selected = selected;
        }
    }
    for index in ignore_requests {
        state.toggle_ignore(index);
    }
}

fn finding_row(
    ui: &mut Ui,
    finding: &RegistryFinding,
    selected: &mut bool,
    reason: Option<&str>,
) -> bool {
    let risk = category_risk(finding.category);
    let mut ignore_clicked = false;
    let text_color = if finding.ignored { TEXT_DIM } else { TEXT };

    Frame::new()
        .fill(if finding.ignored { SURFACE_2 } else { SURFACE })
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::same(11))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!finding.ignored && reason.is_none(), |ui| {
                    let checkbox = ui.checkbox(selected, "");
                    checkbox.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::WidgetType::Checkbox,
                            !finding.ignored && reason.is_none(),
                            *selected,
                            &finding.key_display,
                        )
                    });
                    // The caller commits the changed selection after the immutable loop.
                });
                ui.label(
                    RichText::new(category_icon(finding.category))
                        .font(FontId::new(16.0, FontFamily::Proportional))
                        .color(widgets::risk_color(risk)),
                );
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&finding.title)
                                .font(font_semibold(11.0))
                                .color(text_color),
                        );
                        widgets::badge(
                            ui,
                            category_label(finding.category),
                            widgets::risk_color(risk),
                        );
                        widgets::badge(ui, finding.hive.short(), TEXT_DIM);
                        if finding.ignored {
                            widgets::badge(ui, "игнорируется", TEXT_DIM);
                        }
                        if reason.is_some() {
                            widgets::badge(
                                ui,
                                crate::i18n::tr("только проверка", "Scan only"),
                                WARNING,
                            );
                        }
                    });
                    if let Some(reason) = reason {
                        ui.label(RichText::new(reason).font(font(9.5)).color(WARNING));
                    }
                    ui.label(
                        RichText::new(&finding.detail)
                            .font(font(9.5))
                            .color(TEXT_MUTED),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(&finding.key_display)
                                .font(FontId::new(8.5, FontFamily::Monospace))
                                .color(TEXT_DIM),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&finding.key_display);
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button(if finding.ignored {
                            "Вернуть"
                        } else {
                            "Игнор."
                        })
                        .clicked()
                    {
                        ignore_clicked = true;
                    }
                });
            });
        });
    ignore_clicked
}

fn confirmation_modal(ctx: &egui::Context, state: &mut RegistryState) {
    let findings = state.confirmation_rows().to_vec();
    let finding_categories = findings
        .iter()
        .map(|finding| finding.category)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let backups_base = config::backups_dir();
    let mut action = Action::None;

    let modal = egui::Modal::new(egui::Id::new("chipclean-registry-confirm")).show(
        ctx,
        |ui| {
            ui.set_min_width(580.0);
            ui.set_max_width(660.0);

            modal_header(
                ui,
                ph::SHIELD_CHECK,
                "Очистка реестра",
                "Перед удалением будет создан .reg-бэкап.",
                ACCENT,
            );

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if let Some(actor) = state.scan_actor.as_ref() {
                    let view = crate::core::registry_editor::RegistryView::Native.concrete();
                    modal_stat(ui, crate::i18n::tr("Область", "Scope"), &format!("{} · {}", actor.auto_hive().short(), view.label()), TEXT);
                }
                modal_stat(ui, "Записей", &findings.len().to_string(), TEXT);
                ui.add_space(24.0);
                modal_stat(ui, "Разделов", &finding_categories.to_string(), TEXT);
            });

            ui.add_space(10.0);
            Frame::new()
                .fill(SURFACE_2)
                .corner_radius(CornerRadius::same(9))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("Бэкап будет создан в:")
                            .font(font(9.0))
                            .color(TEXT_DIM),
                    );
                    ui.label(
                        RichText::new(
                            backups_base
                                .join("registry-<дата>-<время>")
                                .display()
                                .to_string(),
                        )
                        .font(FontId::new(9.0, FontFamily::Monospace))
                        .color(TEXT_MUTED),
                    );
                });

            ui.add_space(10.0);
            Frame::new()
                .fill(BG)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("registry-confirm-list")
                        .max_height(200.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for finding in &findings {
                                modal_finding_row(ui, finding);
                            }
                        });
                });

            ui.add_space(10.0);
            warning_box(
                ui,
                ACCENT,
                "Изменения реестра могут повлиять на приложения. Удаляйте только если уверены; бэкап можно импортировать обратно.",
            );

            ui.add_space(10.0);
            widgets::confirmation_checkbox(
                ui,
                &mut state.confirm_ack,
                "Я понимаю и подтверждаю изменение реестра",
            );

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.horizontal_wrapped(|ui| {
if widgets::secondary_button(ui, "Отмена").clicked() {
                            action = Action::Cancel;
                        }
if widgets::primary_button(
                            ui,
                            "Удалить записи",
                            ph::TRASH,
                            state.confirm_ack,
                        )
                        .clicked()
                            && state.confirm_ack
                        {
                            action = Action::Start;
                        }
});
            });
        },
    );

    if action == Action::None && modal.should_close() {
        state.cancel_confirmation();
        return;
    }

    match action {
        Action::None => {}
        Action::Cancel => state.cancel_confirmation(),
        Action::Start => {
            if let Err(err) = state.start_clean() {
                state.cancel_confirmation();
                state.clean = RegistryCleanState::Failed(err);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    None,
    Cancel,
    Start,
}

fn modal_header(ui: &mut Ui, icon: &str, title: &str, subtitle: &str, color: Color32) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(42.0), Sense::hover());
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(11),
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 30),
        );
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            icon,
            FontId::new(21.0, FontFamily::Proportional),
            color,
        );

        ui.add_space(12.0);
        ui.vertical(|ui| {
            ui.label(RichText::new(title).font(font_semibold(17.0)).color(TEXT));
            ui.add_space(2.0);
            ui.label(RichText::new(subtitle).font(font(10.5)).color(TEXT_MUTED));
        });
    });
}

fn modal_stat(ui: &mut Ui, label: &str, value: &str, color: Color32) {
    ui.vertical(|ui| {
        ui.label(RichText::new(label).font(font(9.0)).color(TEXT_DIM));
        ui.label(RichText::new(value).font(font_semibold(15.0)).color(color));
    });
}

fn modal_finding_row(ui: &mut Ui, finding: &RegistryFinding) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(&finding.title)
                .font(font_semibold(12.0))
                .color(TEXT),
        );
        widgets::badge(
            ui,
            category_label(finding.category),
            widgets::risk_color(category_risk(finding.category)),
        );
        widgets::badge(ui, finding.hive.short(), TEXT_MUTED);
    });
    ui.add(
        egui::Label::new(
            RichText::new(&finding.key_display)
                .font(FontId::new(11.0, FontFamily::Monospace))
                .color(TEXT_MUTED),
        )
        .wrap()
        .selectable(true),
    );
    ui.separator();
}

fn warning_box(ui: &mut Ui, color: Color32, text: &str) {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            color.r(),
            color.g(),
            color.b(),
            20,
        ))
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(ph::WARNING)
                        .font(FontId::new(13.0, FontFamily::Proportional))
                        .color(color),
                );
                ui.add(egui::Label::new(RichText::new(text).font(font(11.0)).color(color)).wrap());
            });
        });
}

fn category_icon(id: RegistryCategoryId) -> &'static str {
    match id {
        RegistryCategoryId::Uninstall => ph::PACKAGE,
        RegistryCategoryId::Startup => ph::ROCKET_LAUNCH,
        RegistryCategoryId::AppPaths => ph::APP_WINDOW,
        RegistryCategoryId::ComServers => ph::PUZZLE_PIECE,
        RegistryCategoryId::SharedDlls => ph::SHARE_NETWORK,
        RegistryCategoryId::FileAssociations => ph::FILE,
        RegistryCategoryId::InstallerFolders => ph::PACKAGE,
        RegistryCategoryId::Fonts => ph::TEXT_T,
        RegistryCategoryId::HelpFiles => ph::QUESTION,
        RegistryCategoryId::AppEvents => ph::SPEAKER_HIGH,
    }
}

fn category_risk(id: RegistryCategoryId) -> Risk {
    match id {
        RegistryCategoryId::ComServers | RegistryCategoryId::FileAssociations => Risk::Advanced,
        RegistryCategoryId::Uninstall
        | RegistryCategoryId::Startup
        | RegistryCategoryId::AppPaths
        | RegistryCategoryId::SharedDlls
        | RegistryCategoryId::InstallerFolders
        | RegistryCategoryId::Fonts
        | RegistryCategoryId::HelpFiles
        | RegistryCategoryId::AppEvents => Risk::Caution,
    }
}

fn category_label(id: RegistryCategoryId) -> &'static str {
    match id {
        RegistryCategoryId::Uninstall => "Uninstall",
        RegistryCategoryId::Startup => "Автозагрузка",
        RegistryCategoryId::AppPaths => "App Paths",
        RegistryCategoryId::ComServers => "COM/ActiveX",
        RegistryCategoryId::SharedDlls => "SharedDLLs",
        RegistryCategoryId::FileAssociations => "Ассоциации",
        RegistryCategoryId::InstallerFolders => "Installer",
        RegistryCategoryId::Fonts => "Шрифты",
        RegistryCategoryId::HelpFiles => "Справка",
        RegistryCategoryId::AppEvents => "Звуки",
    }
}

fn shorten(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }

    let mut shortened: String = text.chars().take(max_chars).collect();
    shortened.push('…');
    shortened
}

fn open_dir(path: &Path) {
    if let Err(err) = config::open_dir(path) {
        tracing::warn!(%err, path = %path.display(), "failed to open directory");
    }
}

#[cfg(test)]
mod source_status_tests {
    use super::*;
    #[test]
    fn only_a_completed_matching_scan_gets_the_no_findings_message() {
        let mut state = RegistryState::with_ignored(Default::default());
        state.scanned_categories = state.selected.clone();
        let set_done = |s: &mut RegistryState, cancelled| {
            s.scan = RegistryScanState::Done {
                findings: 0,
                elapsed: Default::default(),
                cancelled,
            };
        };
        let no_findings = |s: &str| {
            s.contains("Среди доступных записей находок нет")
                || s.contains("No findings among the readable entries")
        };
        let render = |s: &mut RegistryState| {
            crate::ui::painted_labels(|ui| {
                status_line(ui, s);
                findings(ui, s);
            })
        };
        set_done(&mut state, true);
        let labels = render(&mut state);
        assert!(labels.contains("Полного результата нет") || labels.contains("No complete result"));
        assert!(!no_findings(&labels));
        set_done(&mut state, false);
        assert!(no_findings(&render(&mut state)));
        state.selected.clear();
        let labels = render(&mut state);
        assert!(
            labels.contains("не относится к текущему")
                || labels.contains("does not cover the current")
        );
        assert!(!no_findings(&labels));
    }
    #[test]
    fn new_scan_failure_is_visible_while_earlier_cleanup_remains_recoverable() {
        let mut state = RegistryState::with_ignored(Default::default());
        let backup = std::path::PathBuf::from("fixture-backup-do-not-open");
        let receipt = crate::core::registry::UndoReceipt::fixture([0xa5; 32]);
        state.clean = RegistryCleanState::Done {
            deleted: 1,
            errors: 0,
            elapsed: Default::default(),
            cancelled: false,
            backup_dir: backup.clone(),
            receipt: receipt.clone(),
        };
        state.scan = RegistryScanState::Failed("second-scan-incomplete-fixture".into());
        let labels = crate::ui::painted_labels(|ui| summary(ui, &mut state));
        assert!(labels.contains("second-scan-incomplete-fixture"));
        assert!(labels.contains("fixture-backup-do-not-open"));
        assert!(
            matches!(&state.clean,RegistryCleanState::Done{backup_dir,receipt: actual,..} if backup_dir==&backup && actual==&receipt)
        );
        state.clean = RegistryCleanState::Failed("previous-cleanup-failed-fixture".into());
        let labels = crate::ui::painted_labels(|ui| status_line(ui, &state));
        assert!(
            labels.contains("second-scan-incomplete-fixture")
                && labels.contains("previous-cleanup-failed-fixture")
        );
    }
}
