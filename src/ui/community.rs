use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Margin, Rect, RichText,
    Sense, Stroke, Ui, Vec2,
};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    config,
    core::{
        community_state::{CAN_APPLY_RULES, CommunityState},
        privacy::{DataTarget, TargetScan},
    },
    i18n::tr,
    theme::*,
    ui::{common, format, widgets},
};

pub fn show(ui: &mut Ui, state: &mut CommunityState) {
    state.ensure_loaded();
    common::page_header(ui, Page::Community);

    egui::ScrollArea::vertical()
        .id_salt("community-page")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            warning_card(ui);
            ui.add_space(12.0);
            database_card(ui, state);
            ui.add_space(12.0);
            if !state.targets.is_empty() {
                summary(ui, state);
                ui.add_space(12.0);
                sections(ui, state);
            }
        });

    if CAN_APPLY_RULES && state.pending_clean {
        confirmation_modal(ui.ctx(), state);
    }
}

fn warning_card(ui: &mut Ui) {
    Frame::new()
        .fill(Color32::from_rgb(52, 37, 18))
        .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(232, 163, 61, 90)))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(ph::WARNING)
                        .font(FontId::new(18.0, FontFamily::Proportional))
                        .color(WARNING),
                );
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Чистка сообществом · winapp2.ini")
                            .font(font_semibold(13.0))
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new(
                            "Режим «Только проверка» показывает число найденных файлов, их общий размер и число значений реестра. Данные не удаляются.",
                        )
                        .font(font(10.0))
                        .color(TEXT_MUTED),
                    );
                });
            });
        });
}

fn database_card(ui: &mut Ui, state: &mut CommunityState) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("База winapp2.ini")
                        .font(font_semibold(13.0))
                        .color(TEXT),
                );
                ui.with_layout(
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if state.update_busy {
                            widgets::badge(ui, "Скачивание…", WARNING);
                        } else if widgets::secondary_button(ui, "Скачать базу из интернета").clicked() {
                            state.start_update();
                        }
                        if widgets::secondary_button(ui, tr("Скопировать ссылку на базу", "Copy database URL")).clicked() {
                            ui.ctx().copy_text("https://github.com/MoscaDotTo/Winapp2".to_owned());
                            ui.ctx().data_mut(|data| data.insert_temp(egui::Id::new("database-url-copied"), true));
                        }
                        if widgets::secondary_button(ui, "Открыть папку").clicked()
                            && let Err(err) = config::open_dir(&config::log_dir())
                        {
                            tracing::warn!(%err, "failed to open community folder");
                        }
                    },
                );
            });
            if ui.ctx().data(|data| data.get_temp::<bool>(egui::Id::new("database-url-copied"))).unwrap_or(false) {
                ui.label(tr("Ссылка скопирована. Вставьте её в браузер.", "URL copied. Paste it into your browser."));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let editable=!state.busy();
                let changed=ui.add_enabled(editable,
                    egui::TextEdit::singleline(&mut state.db_path)
                        .desired_width(520.0)
                        .font(FontId::new(9.0, FontFamily::Monospace)),
                ).changed();
                if changed {state.source_edited();}
                ui.add_space(8.0);
                if widgets::primary_button(ui, "Загрузить базу", ph::UPLOAD_SIMPLE, editable).clicked()
                {
                    state.load();
                }
            });
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Поддерживаются маски файлов, RECURSE, исключения FILE/PATH/REG и отдельные значения HKCU/HKLM. Секции с непонятным условием или удалением каталогов и разделов пропускаются целиком.",
                )
                .font(font(9.0))
                .color(TEXT_DIM),
            );
            if let Some(message) = &state.message {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(&message.text)
                        .font(font(9.0))
                        .color(if message.is_error { ACCENT } else { SUCCESS }),
                );
            }
            if let Some(update) = &state.update_result {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(&update.text)
                        .font(font(9.0))
                        .color(if update.is_error { ACCENT } else { SUCCESS }),
                );
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(ph::CLOUD_ARROW_DOWN)
                        .font(FontId::new(13.0, FontFamily::Proportional))
                        .color(TEXT_DIM),
                );
                ui.label(
                    RichText::new("База скачивается с официального репозитория сообщества (GitHub) и обновляется локально. Файлы с компьютера никуда не отправляются.")
                        .font(font(9.0))
                        .color(TEXT_DIM),
                );
            });
        });
}

fn summary(ui: &mut Ui, state: &mut CommunityState) {
    let (files, bytes, registry) = state.selected_stats();
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "Загружено секций: {} · выбрано: {}",
                            state.targets.len(),
                            state.selected.len()
                        ))
                        .font(font_semibold(13.0))
                        .color(TEXT),
                    );
                    ui.label(
                        RichText::new(format!(
                            "{} · {} · записей реестра: {registry}",
                            format::files(files),
                            format::bytes(bytes)
                        ))
                        .font(font(9.5))
                        .color(TEXT_MUTED),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if state.is_scanning() || state.is_cleaning() {
                        if widgets::secondary_button(ui, "Отмена").clicked() {
                            if state.is_scanning() {
                                state.cancel_scan();
                            } else {
                                state.cancel_cleaning();
                            }
                        }
                    } else {
                        if widgets::danger_button(
                            ui,
                            if CAN_APPLY_RULES {
                                "Очистить выбранное"
                            } else {
                                "Только проверка"
                            },
                            CAN_APPLY_RULES && (files > 0 || registry > 0),
                        )
                        .clicked()
                        {
                            state.request_clean();
                        }
                        ui.add_space(8.0);
                        if widgets::secondary_button_icon(ui, "Проверить", ph::MAGNIFYING_GLASS)
                            .clicked()
                        {
                            state.scan();
                        }
                    }
                });
            });
            if let Some(progress) = state.scan_progress() {
                ui.add_space(10.0);
                widgets::progress(
                    ui,
                    progress.done as f32 / progress.total.max(1) as f32,
                    5.0,
                    ACCENT,
                );
                ui.add_space(6.0);
                let current = progress
                    .current
                    .as_deref()
                    .and_then(|id| state.targets.iter().find(|target| target.id == id))
                    .map(|target| target.title.as_str())
                    .unwrap_or("Подготовка…");
                ui.label(
                    RichText::new(format!(
                        "Проверка: {} из {} · {current}",
                        progress.done, progress.total
                    ))
                    .font(font(10.0))
                    .color(TEXT_MUTED),
                );
            } else if let Some(progress) = state.clean_progress() {
                ui.add_space(10.0);
                widgets::progress(
                    ui,
                    progress.done as f32 / progress.total.max(1) as f32,
                    5.0,
                    ACCENT,
                );
                ui.add_space(6.0);
                let current = progress
                    .current
                    .as_deref()
                    .and_then(|id| state.targets.iter().find(|target| target.id == id))
                    .map(|target| target.title.as_str())
                    .unwrap_or("Подготовка…");
                let label = if progress.rescan {
                    "Обновление"
                } else {
                    "Очистка"
                };
                ui.label(
                    RichText::new(format!(
                        "{label}: {} из {} · {current}",
                        progress.done, progress.total
                    ))
                    .font(font(10.0))
                    .color(TEXT_MUTED),
                );
            }
            ui.add_space(8.0);
            widgets::inline_hint(
                ui,
                ph::INFO,
                "Вы можете отменить проверку. Она не изменяет файлы или реестр.",
                TEXT_DIM,
            );
        });
}

fn sections(ui: &mut Ui, state: &mut CommunityState) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.filter)
                        .hint_text("Фильтр по названию или группе")
                        .desired_width(360.0),
                );
                ui.add_space(8.0);
                if widgets::secondary_button(ui, "Выбрать рекомендуемые").clicked()
                {
                    state.select_defaults();
                }
                if widgets::secondary_button(ui, "Снять выбор").clicked() {
                    state.clear_selection();
                }
            });
            ui.add_space(8.0);

            let filter = state.filter.to_lowercase();
            let targets: Vec<DataTarget> = state
                .targets
                .iter()
                .filter(|target| {
                    filter.is_empty()
                        || target.title.to_lowercase().contains(&filter)
                        || target.group.to_lowercase().contains(&filter)
                })
                .cloned()
                .collect();
            let shown = targets.len().min(400);
            ui.label(
                RichText::new(format!("Показано: {shown} из {}", targets.len()))
                    .font(font(8.5))
                    .color(TEXT_DIM),
            );
            ui.add_space(4.0);

            egui::ScrollArea::vertical()
                .id_salt("community-sections")
                .max_height(440.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let mut current_group = String::new();
                    for target in targets.iter().take(shown) {
                        if target.group != current_group {
                            ui.add_space(5.0);
                            ui.label(
                                RichText::new(&target.group)
                                    .font(font_semibold(11.0))
                                    .color(TEXT),
                            );
                            ui.add_space(2.0);
                            current_group = target.group.clone();
                        }
                        let scan = state.scans.get(&target.id);
                        if target_row(ui, target, scan, state.is_selected(target)) {
                            state.toggle(&target.id);
                        }
                    }
                });
        });
}

fn target_row(ui: &mut Ui, target: &DataTarget, scan: Option<&TargetScan>, selected: bool) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 40.0), Sense::click());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(7), SURFACE_2);
    }

    let checkbox =
        Rect::from_center_size(rect.left_center() + Vec2::new(16.0, 0.0), Vec2::splat(17.0));
    if selected {
        ui.painter()
            .rect_filled(checkbox, CornerRadius::same(5), ACCENT);
        ui.painter().text(
            checkbox.center(),
            Align2::CENTER_CENTER,
            ph::CHECK,
            FontId::new(10.0, FontFamily::Proportional),
            Color32::WHITE,
        );
    } else {
        ui.painter()
            .rect_filled(checkbox, CornerRadius::same(5), BORDER);
        ui.painter()
            .rect_filled(checkbox.shrink(1.0), CornerRadius::same(4), BG);
    }

    let scan_risk = scan.is_some_and(|scan| scan.risky_count > 0 || scan.blocked_count > 0);
    let warning = target.warning.is_some() || scan_risk;
    ui.painter().text(
        rect.left_center() + Vec2::new(42.0, 0.0),
        Align2::LEFT_CENTER,
        if warning { ph::WARNING } else { ph::BROOM },
        FontId::new(14.0, FontFamily::Proportional),
        if warning { WARNING } else { TEXT_DIM },
    );
    ui.painter().text(
        egui::pos2(rect.left() + 62.0, rect.center().y - 7.0),
        Align2::LEFT_CENTER,
        shorten(&target.title, 86),
        font(10.0),
        TEXT,
    );
    ui.painter().text(
        egui::pos2(rect.left() + 62.0, rect.center().y + 7.0),
        Align2::LEFT_CENTER,
        &target.summary,
        font(8.0),
        TEXT_DIM,
    );

    let size = scan
        .map(|scan| {
            if scan.bytes > 0 || scan.registry > 0 {
                format!(
                    "{}{}",
                    format::bytes(scan.bytes),
                    if scan.registry > 0 {
                        format!(" · {}", scan.registry)
                    } else {
                        String::new()
                    }
                )
            } else {
                "—".to_owned()
            }
        })
        .unwrap_or_else(|| "не проверено".to_owned());
    ui.painter().text(
        egui::pos2(rect.right() - 12.0, rect.center().y),
        Align2::RIGHT_CENTER,
        size,
        font(9.0),
        TEXT_DIM,
    );

    let response = response
        .on_hover_text(format!(
            "{}\n{}{}{}",
            target.title,
            target.summary,
            target
                .warning
                .as_ref()
                .map(|warning| format!("\nВнимание: {warning}"))
                .unwrap_or_default(),
            if scan_risk {
                "\nЕсть пути вне безопасных каталогов или защищённые пути."
            } else {
                ""
            }
        ))
        .on_hover_cursor(CursorIcon::PointingHand);
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Checkbox,
            true,
            selected,
            format!("{} — {}", target.title, target.summary),
        )
    });
    widgets::focus_ring(ui, &response, rect, 7);
    response.clicked()
}

fn confirmation_modal(ctx: &egui::Context, state: &mut CommunityState) {
    let (files, bytes, registry) = state.pending_stats();
    let (risky, risky_items) = state.pending_risky();
    let blocked = state.pending_blocked();
    let selected: Vec<(DataTarget, Vec<String>, u64)> = state
        .pending_targets()
        .into_iter()
        .map(|target| {
            let (items, count) = state
                .scans
                .get(&target.id)
                .map(|scan| (scan.registry_items.clone(), scan.registry))
                .unwrap_or_default();
            (target, items, count)
        })
        .collect();
    let mut action = ModalAction::None;
    let modal = egui::Modal::new(egui::Id::new("community-confirm"))
        .frame(
            Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, BORDER))
                .corner_radius(CornerRadius::same(13))
                .inner_margin(Margin::same(18)),
        )
        .show(ctx, |ui| {
            ui.set_min_width(600.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(ph::WARNING)
                        .font(FontId::new(22.0, FontFamily::Proportional))
                        .color(ACCENT),
                );
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Очистка по базе сообщества")
                            .font(font_semibold(16.0))
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new(
                            "Правила не проверены разработчиками ChipClean. Очистка необратима.",
                        )
                        .font(font(10.0))
                        .color(TEXT_MUTED),
                    );
                });
            });
            ui.add_space(10.0);
            ui.label(
                RichText::new(format!(
                    "{} · {} · записей реестра: {registry}",
                    format::files(files),
                    format::bytes(bytes)
                ))
                .font(font(10.0))
                .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            Frame::new()
                .fill(BG)
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("community-confirm-list")
                        .max_height(160.0)
                        .show(ui, |ui| {
                            for (target, items, count) in selected.iter().take(30) {
                                ui.label(
                                    RichText::new(&target.title)
                                        .font(font(9.0))
                                        .color(TEXT_MUTED),
                                );
                                for item in items.iter().take(8) {
                                    ui.label(RichText::new(item).font(font(7.5)).color(TEXT_DIM));
                                }
                                if *count > 8 {
                                    ui.label(
                                        RichText::new(format!("… ещё {}", count - 8))
                                            .font(font(7.5))
                                            .color(TEXT_DIM),
                                    );
                                }
                            }
                        });
                });
            if risky > 0 {
                ui.add_space(8.0);
                Frame::new()
                    .fill(ACCENT_SOFT)
                    .stroke(Stroke::new(1.0, ACCENT))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("Вне безопасных каталогов: {risky}"))
                                .font(font_semibold(10.0))
                                .color(ACCENT),
                        );
                        for item in risky_items.iter().take(10) {
                            ui.label(RichText::new(item).font(font(7.5)).color(TEXT_MUTED));
                        }
                        if risky > 10 {
                            ui.label(
                                RichText::new(format!("… ещё {}", risky - 10))
                                    .font(font(7.5))
                                    .color(TEXT_MUTED),
                            );
                        }
                    });
                ui.add_space(8.0);
                widgets::confirmation_checkbox(
                    ui,
                    &mut state.risk_ack,
                    "Я проверил(а) пути вне безопасных каталогов и разрешаю их очистку",
                );
            }
            if blocked > 0 {
                ui.add_space(6.0);
                widgets::inline_hint(
                    ui,
                    ph::WARNING,
                    &format!("Заблокировано системных путей: {blocked}. Они не будут очищены."),
                    WARNING,
                );
            }
            ui.add_space(10.0);
            widgets::confirmation_checkbox(
                ui,
                &mut state.confirm_ack,
                "Я понимаю, что база сообщества может удалить нужные данные",
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can_clean = state.confirm_ack && (risky == 0 || state.risk_ack);
                    if widgets::danger_button(ui, "Очистить по базе", can_clean).clicked()
                    {
                        action = ModalAction::Confirm;
                    }
                    ui.add_space(8.0);
                    if widgets::secondary_button(ui, "Отмена").clicked() {
                        action = ModalAction::Cancel;
                    }
                });
            });
        });

    if action == ModalAction::None && modal.should_close() {
        action = ModalAction::Cancel;
    }
    match action {
        ModalAction::None => {}
        ModalAction::Cancel => state.cancel_clean(),
        ModalAction::Confirm => state.confirm_clean(),
    }
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut shortened: String = text.chars().take(max).collect();
    shortened.push('…');
    shortened
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModalAction {
    None,
    Cancel,
    Confirm,
}
