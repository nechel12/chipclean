use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Sense, Stroke, Ui,
    Vec2,
};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    config,
    core::{
        registry_editor::EditorHive,
        registry_snapshots::{SnapshotMeta, SnapshotRoot, SnapshotValue},
        registry_snapshots_state::SnapshotState,
    },
    theme::*,
    ui::{common, format, widgets},
};

pub fn show(ui: &mut Ui, state: &mut SnapshotState) {
    state.ensure_loaded();
    common::page_header(ui, Page::Snapshots);

    egui::ScrollArea::vertical()
        .id_salt("registry-snapshots-page")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            info_card(ui);
            ui.add_space(12.0);
            create_card(ui, state);
            ui.add_space(12.0);
            list_card(ui, state);
            if state.diff.is_some() {
                ui.add_space(12.0);
                diff_card(ui, state);
            }
        });

    if state.pending_delete.is_some() {
        delete_modal(ui.ctx(), state);
    }
    if state.pending_restore.is_some() {
        restore_modal(ui.ctx(), state);
    }
}

fn info_card(ui: &mut Ui) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(ph::CAMERA)
                        .font(FontId::new(19.0, FontFamily::Proportional))
                        .color(ACCENT),
                );
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Снимки реестра")
                            .font(font_semibold(13.0))
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new(
                            "Снимок сохраняет разделы, значения и хеши данных, а также полные .reg-копии выбранных веток, если они помещаются в лимит. Можно сравнить состояние и восстановить выбранные ветки из снимка.",
                        )
                        .font(font(10.0))
                        .color(TEXT_MUTED),
                    );
                });
                ui.with_layout(
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if widgets::secondary_button(ui, "Открыть папку").clicked()
                            && let Err(err) = config::open_dir(&config::snapshots_dir())
                        {
                            tracing::warn!(%err, "failed to open snapshots directory");
                        }
                    },
                );
            });
        });
}

fn create_card(ui: &mut Ui, state: &mut SnapshotState) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.label(
                RichText::new("Новый снимок")
                    .font(font_semibold(13.0))
                    .color(TEXT),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_enabled(
                    !state.is_busy(),
                    egui::TextEdit::singleline(&mut state.name)
                        .hint_text("Название снимка (необязательно)")
                        .desired_width(320.0),
                );
                ui.add_space(8.0);
                if widgets::primary_button(ui, "Создать снимок", ph::CAMERA, !state.is_busy())
                    .clicked()
                {
                    state.create();
                }
                if let Some(label) = state.busy_label() {
                    ui.add_space(8.0);
                    ui.spinner();
                    ui.label(RichText::new(label).font(font(9.5)).color(TEXT_MUTED));
                    if widgets::secondary_button(ui, "Отмена").clicked() {
                        state.cancel();
                    }
                }
            });
            ui.add_space(8.0);
            ui.label(
                RichText::new("Что включить")
                    .font(font(9.5))
                    .color(TEXT_DIM),
            );
            let roots = state.roots.clone();
            for root in &roots {
                let mut checked = state.is_root_selected(root);
                if widgets::confirmation_checkbox(
                    ui,
                    &mut checked,
                    &format!("{} · {}", root.label, root.display()),
                ) {
                    state.toggle_root(root);
                }
            }

            ui.add_space(6.0);
            widgets::line(ui);
            ui.add_space(6.0);
            ui.label(RichText::new("Своя ветка").font(font(9.5)).color(TEXT_DIM));
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("snapshot-custom-hive")
                    .selected_text(state.custom_hive.label())
                    .width(210.0)
                    .show_ui(ui, |ui| {
                        for hive in [
                            EditorHive::Hkcu,
                            EditorHive::Hklm,
                            EditorHive::Hkcr,
                            EditorHive::Hku,
                            EditorHive::Hkcc,
                        ] {
                            ui.selectable_value(
                                &mut state.custom_hive,
                                hive,
                                hive.label(),
                            );
                        }
                    });
                ui.add_space(6.0);
                ui.add_enabled(
                    !state.is_busy(),
                    egui::TextEdit::singleline(&mut state.custom_path)
                        .hint_text("Путь или полный путь; пусто — весь улей")
                        .desired_width(330.0),
                );
                if widgets::secondary_button_icon(ui, "Добавить", ph::PLUS).clicked() {
                    state.add_custom_root();
                }
            });
            for root in state.custom_roots.clone() {
                ui.horizontal(|ui| {
                    let mut checked = state.is_root_selected(&root);
                    if widgets::confirmation_checkbox(
                        ui,
                        &mut checked,
                        &format!("{} · {}", root.label, root.display()),
                    ) {
                        state.toggle_root(&root);
                    }
                    if widgets::secondary_button(ui, "Убрать").clicked() {
                        state.remove_custom_root(&root);
                    }
                });
            }
            ui.add_space(4.0);
            widgets::inline_hint(
                ui,
                ph::INFO,
                "Большие ветки могут создаваться несколько секунд; полный улей может занять минуты. Лимит — 120 000 разделов.",
                TEXT_DIM,
            );
            if let Some(message) = &state.message {
                ui.add_space(5.0);
                ui.label(
                    RichText::new(&message.text)
                        .font(font(9.5))
                        .color(if message.is_error { ACCENT } else { SUCCESS }),
                );
            }
        });
}

fn list_card(ui: &mut Ui, state: &mut SnapshotState) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Сохранённые снимки")
                        .font(font_semibold(13.0))
                        .color(TEXT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    widgets::badge(ui, &state.snapshots.len().to_string(), TEXT_DIM);
                    ui.add_space(8.0);
                    if widgets::secondary_button(ui, "Сравнить").clicked() {
                        state.compare();
                    }
                    ui.add_space(8.0);
                    let selected = state.selected_meta().cloned();
                    let can_restore = selected.as_ref().is_some_and(|meta| {
                        !meta.backups.is_empty()
                            && meta.backup_hashes.len() == meta.backups.len()
                            && meta.view.is_some()
                            && meta.data_hash.is_some()
                    }) && !state.is_busy();
                    if widgets::secondary_button(ui, "Восстановить").clicked()
                        && can_restore
                        && let Some(meta) = selected
                    {
                        state.request_restore(&meta);
                    }
                });
            });
            ui.add_space(8.0);

            if state.snapshots.is_empty() {
                ui.label(
                    RichText::new("Снимков пока нет. Создайте первый снимок перед изменениями.")
                        .font(font(10.0))
                        .color(TEXT_DIM),
                );
                return;
            }

            let mut select = None;
            let mut delete = None;
            let interactive = !state.is_busy();
            let snapshots = state.snapshots.clone();
            for meta in &snapshots {
                let selected = state.selected.as_deref() == Some(&meta.id);
                let (clicked, delete_clicked) = snapshot_row(ui, state, meta, selected);
                if interactive && delete_clicked {
                    delete = Some(meta.clone());
                } else if interactive && clicked {
                    select = Some(meta.id.clone());
                }
                ui.add_space(5.0);
            }
            if let Some(meta) = delete {
                if !state.is_busy() {
                    state.selected = Some(meta.id);
                    state.request_delete();
                }
            } else if let Some(id) = select {
                state.select(id);
            }
        });
}

fn snapshot_row(
    ui: &mut Ui,
    state: &SnapshotState,
    meta: &SnapshotMeta,
    selected: bool,
) -> (bool, bool) {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 64.0), Sense::click());
    if selected {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), ACCENT_SOFT);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), SURFACE_2);
    }
    ui.painter().text(
        rect.left_center() + Vec2::new(12.0, -10.0),
        Align2::LEFT_CENTER,
        &meta.name,
        font_semibold(11.5),
        if selected { TEXT } else { TEXT_MUTED },
    );
    ui.painter().text(
        rect.left_center() + Vec2::new(12.0, 9.0),
        Align2::LEFT_CENTER,
        format!(
            "{} · {} разделов · {} значений · {}",
            format_date(&meta.created_at),
            meta.keys,
            meta.values,
            format::bytes(state.snapshot_size(meta))
        ),
        font(9.0),
        TEXT_DIM,
    );
    let (status, status_color) = if meta.incomplete {
        ("неполный", WARNING)
    } else if meta.truncated {
        ("обрезан", WARNING)
    } else if meta.backups.is_empty() {
        ("без копии", WARNING)
    } else {
        ("снимок", TEXT_DIM)
    };
    ui.painter().text(
        egui::pos2(rect.right() - 66.0, rect.center().y),
        Align2::RIGHT_CENTER,
        status,
        font(9.0),
        status_color,
    );

    let delete_rect = egui::Rect::from_center_size(
        egui::pos2(rect.right() - 28.0, rect.center().y),
        Vec2::new(34.0, 24.0),
    );
    let delete_response = ui.interact(
        delete_rect,
        ui.id().with(("snapshot-delete", &meta.id)),
        Sense::click(),
    );
    ui.painter().text(
        delete_rect.center(),
        Align2::CENTER_CENTER,
        ph::TRASH,
        FontId::new(13.0, FontFamily::Proportional),
        if delete_response.hovered() {
            ACCENT
        } else {
            TEXT_DIM
        },
    );

    let response = response.on_hover_text(format!(
        "{}\n{}",
        meta.name,
        meta.roots
            .iter()
            .map(SnapshotRoot::display)
            .collect::<Vec<_>>()
            .join("\n")
    ));
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            true,
            selected,
            format!(
                "{} · {} · {} разделов · {} значений",
                meta.name,
                format_date(&meta.created_at),
                meta.keys,
                meta.values
            ),
        )
    });
    widgets::focus_ring(ui, &response, rect, 8);

    delete_response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            true,
            format!("Удалить снимок {}", meta.name),
        )
    });
    widgets::focus_ring(ui, &delete_response, delete_rect, 6);

    (
        response.clicked() && !delete_response.clicked(),
        delete_response.clicked(),
    )
}

fn diff_card(ui: &mut Ui, state: &mut SnapshotState) {
    let Some(diff) = state.diff.clone() else {
        return;
    };
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Изменения после снимка")
                        .font(font_semibold(13.0))
                        .color(TEXT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::secondary_button(ui, "Закрыть").clicked() {
                        state.diff = None;
                    }
                });
            });
            if diff.is_empty() {
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Реестр не изменился с момента снимка.")
                        .font(font(10.5))
                        .color(SUCCESS),
                );
                return;
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                diff_stat(ui, "Разделы +", diff.added_keys.len(), SUCCESS);
                diff_stat(ui, "Разделы −", diff.removed_keys.len(), ACCENT);
                diff_stat(ui, "Значения +", diff.added_values.len(), SUCCESS);
                diff_stat(ui, "Значения −", diff.removed_values.len(), ACCENT);
                diff_stat(ui, "Изменено", diff.changed_values.len(), WARNING);
            });
            if diff.truncated {
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Снимок или сравнение обрезаны лимитом.")
                        .font(font(9.0))
                        .color(WARNING),
                );
            }
            if diff.lists_truncated {
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Списки изменений сокращены до 5000 в категории.")
                        .font(font(9.0))
                        .color(WARNING),
                );
            }

            ui.add_space(8.0);
            diff_section(ui, "Добавленные разделы", &diff.added_keys);
            diff_section(ui, "Удалённые разделы", &diff.removed_keys);
            diff_values_section(ui, "Добавленные значения", &diff.added_values);
            diff_values_section(ui, "Удалённые значения", &diff.removed_values);
            diff_values_section(ui, "Изменённые значения", &diff.changed_values);
        });
}

fn diff_stat(ui: &mut Ui, label: &str, count: usize, color: Color32) {
    ui.vertical(|ui| {
        ui.label(RichText::new(label).font(font(9.0)).color(TEXT_DIM));
        ui.label(
            RichText::new(count.to_string())
                .font(font_semibold(15.0))
                .color(color),
        );
    });
    ui.add_space(18.0);
}

fn diff_section(ui: &mut Ui, title: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(format!("{title} · {}", items.len()))
        .id_salt(title)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(format!("{title}-list"))
                .max_height(150.0)
                .show(ui, |ui| {
                    for item in items.iter().take(500) {
                        ui.label(
                            RichText::new(item)
                                .font(FontId::new(8.5, FontFamily::Monospace))
                                .color(TEXT_MUTED),
                        );
                    }
                });
        });
}

fn diff_values_section(
    ui: &mut Ui,
    title: &str,
    items: &[crate::core::registry_snapshots::ValueDiff],
) {
    if items.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(format!("{title} · {}", items.len()))
        .id_salt(title)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(format!("{title}-list"))
                .max_height(180.0)
                .show(ui, |ui| {
                    for item in items.iter().take(400) {
                        ui.label(
                            RichText::new(format!(
                                "{}\\{}",
                                item.path,
                                if item.name.is_empty() {
                                    "(По умолчанию)"
                                } else {
                                    &item.name
                                }
                            ))
                            .font(FontId::new(8.5, FontFamily::Monospace))
                            .color(TEXT),
                        );
                        if let Some(before) = &item.before {
                            ui.label(
                                RichText::new(format!("было: {}", value_preview(before)))
                                    .font(font(8.0))
                                    .color(TEXT_DIM),
                            );
                        }
                        if let Some(after) = &item.after {
                            ui.label(
                                RichText::new(format!("стало: {}", value_preview(after)))
                                    .font(font(8.0))
                                    .color(SUCCESS),
                            );
                        }
                        ui.add_space(3.0);
                    }
                });
        });
}

fn value_preview(value: &SnapshotValue) -> String {
    format!(
        "{} · {} байт · {}",
        crate::core::registry_editor::type_label(value.ty),
        value.size,
        value.preview
    )
}

fn format_date(value: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|date| date.format("%d.%m.%Y %H:%M").to_string())
        .unwrap_or_else(|_| value.to_owned())
}

fn delete_modal(ctx: &egui::Context, state: &mut SnapshotState) {
    let Some(meta) = state.pending_delete.clone() else {
        return;
    };
    let mut action = DeleteAction::None;
    let modal = egui::Modal::new(egui::Id::new("snapshot-delete"))
        .frame(
            Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, BORDER))
                .corner_radius(CornerRadius::same(13))
                .inner_margin(Margin::same(18)),
        )
        .show(ctx, |ui| {
            ui.set_min_width(460.0);
            ui.label(
                RichText::new("Удалить снимок?")
                    .font(font_semibold(16.0))
                    .color(TEXT),
            );
            ui.add_space(6.0);
            ui.label(RichText::new(&meta.name).font(font(11.0)).color(TEXT_MUTED));
            ui.add_space(10.0);
            widgets::inline_hint(
                ui,
                ph::WARNING,
                "Файл снимка будет удалён. Сравнение с ним станет недоступно.",
                WARNING,
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::danger_button(ui, "Удалить снимок", true).clicked() {
                        action = DeleteAction::Confirm;
                    }
                    ui.add_space(8.0);
                    if widgets::secondary_button(ui, "Отмена").clicked() {
                        action = DeleteAction::Cancel;
                    }
                });
            });
        });

    if action == DeleteAction::None && modal.should_close() {
        action = DeleteAction::Cancel;
    }
    match action {
        DeleteAction::None => {}
        DeleteAction::Cancel => state.cancel_delete(),
        DeleteAction::Confirm => state.confirm_delete(),
    }
}

fn restore_modal(ctx: &egui::Context, state: &mut SnapshotState) {
    let Some(meta) = state.pending_restore.clone() else {
        return;
    };
    let mut action = RestoreAction::None;
    let modal = egui::Modal::new(egui::Id::new("snapshot-restore"))
        .frame(
            Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, BORDER))
                .corner_radius(CornerRadius::same(13))
                .inner_margin(Margin::same(18)),
        )
        .show(ctx, |ui| {
            ui.set_min_width(560.0);
            ui.label(
                RichText::new("Восстановить из снимка?")
                    .font(font_semibold(16.0))
                    .color(TEXT),
            );
            ui.add_space(6.0);
            ui.label(RichText::new(&meta.name).font(font(11.0)).color(TEXT_MUTED));
            ui.add_space(8.0);
            if !meta.backup_error.as_deref().unwrap_or_default().is_empty() {
                widgets::inline_hint(
                    ui,
                    ph::WARNING,
                    &format!(
                        "Полная копия не была создана: {}",
                        meta.backup_error.as_deref().unwrap_or_default()
                    ),
                    WARNING,
                );
            } else {
                for root in &meta.roots {
                    ui.label(
                        RichText::new(format!(
                            "{} · {}",
                            root.label,
                            root.display()
                        ))
                        .font(FontId::new(9.0, FontFamily::Monospace))
                        .color(TEXT_MUTED),
                    );
                }
            }
            ui.add_space(8.0);
            widgets::inline_hint(
                ui,
                ph::WARNING,
                "Текущие значения выбранных веток будут заменены данными снимка. Перед импортом создаются страховые .reg-копии.",
                WARNING,
            );
            ui.add_space(8.0);
            widgets::confirmation_checkbox(
                ui,
                &mut state.restore_ack,
                "Я понимаю, что реестр будет изменён",
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready = state.restore_ack && !state.is_busy();
                    if widgets::primary_button(ui, "Восстановить", ph::CLOCK_COUNTER_CLOCKWISE, ready)
                        .clicked()
                        && ready
                    {
                        action = RestoreAction::Confirm;
                    }
                    ui.add_space(8.0);
                    if widgets::secondary_button(ui, "Отмена").clicked() {
                        action = RestoreAction::Cancel;
                    }
                });
            });
        });

    if action == RestoreAction::None && modal.should_close() {
        state.cancel_restore();
        return;
    }
    match action {
        RestoreAction::None => {}
        RestoreAction::Cancel => state.cancel_restore(),
        RestoreAction::Confirm => state.confirm_restore(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RestoreAction {
    None,
    Cancel,
    Confirm,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeleteAction {
    None,
    Cancel,
    Confirm,
}
