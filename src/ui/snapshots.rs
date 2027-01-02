use egui::{Color32, CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Stroke, Ui};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    config,
    core::{
        registry_editor::EditorHive,
        registry_snapshots::{SnapshotMeta, SnapshotRoot, SnapshotValue},
        registry_snapshots_state::SnapshotState,
    },
    i18n::{self, Lang, tr},
    theme::*,
    ui::{common, format, widgets},
};

pub fn show(ui: &mut Ui, state: &mut SnapshotState) {
    let was_delete_open = state.pending_delete.is_some();
    let was_restore_open = state.pending_restore.is_some();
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

    if widgets::modal_ready(
        ui.ctx(),
        "snapshot-delete",
        was_delete_open,
        state.pending_delete.is_some(),
    ) {
        delete_modal(ui.ctx(), state);
    }
    if widgets::modal_ready(
        ui.ctx(),
        "snapshot-restore",
        was_restore_open,
        state.pending_restore.is_some(),
    ) {
        restore_modal(ui.ctx(), state);
    }
}

fn info_card(ui: &mut Ui) {
    widgets::info_panel(
        ui,
        ph::CAMERA,
        crate::i18n::tr("Снимки реестра", "Registry snapshots"),
        crate::i18n::tr(
            "Снимки позволяют сравнивать значения и разделы. Восстановление возможно только из подготовленных совместимых резервных копий.",
            "Snapshots allow comparison of keys and values. Restoration requires compatible, prepared backups.",
        ),
        ACCENT,
        |ui| {
            if widgets::secondary_button(ui, crate::i18n::tr("Открыть папку", "Open folder"))
                .clicked()
                && let Err(err) = config::open_dir(&config::snapshots_dir())
            {
                tracing::warn!(%err,"failed to open snapshots directory");
            }
        },
    );
}

// Preserve persisted names and registry paths. Translate only built-in display labels.
fn root_label(lang: Lang, original: &str) -> &str {
    if lang == Lang::Ru {
        return original;
    }
    match original {
        "Настройки пользователя" => "User settings",
        "Настройки программ" => "Application settings",
        "Службы" => "Services",
        "Весь улей" => "Entire hive",
        "Своя ветка" => "Custom registry path",
        _ => original,
    }
}

fn create_card(ui: &mut Ui, state: &mut SnapshotState) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.label(
                RichText::new(tr("Новый снимок", "New snapshot"))
                    .font(font_semibold(13.0))
                    .color(TEXT),
            );
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled(
                    !state.is_busy(),
                    egui::TextEdit::singleline(&mut state.name)
                        .hint_text(tr("Название снимка (необязательно)", "Snapshot name (optional)"))
                        .desired_width(320.0),
                );
                ui.add_space(8.0);
                if widgets::primary_button(ui, tr("Создать снимок", "Create snapshot"), ph::CAMERA, !state.is_busy())
                    .clicked()
                {
                    state.create();
                }
                if let Some(label) = state.busy_label() {
                    ui.add_space(8.0);
                    ui.spinner();
                    ui.label(RichText::new(label).font(font(9.5)).color(TEXT_MUTED));
                    if widgets::secondary_button(ui, tr("Отмена", "Cancel")).clicked() {
                        state.cancel();
                    }
                }
            });
            ui.add_space(8.0);
            ui.label(
                RichText::new(tr("Что включить", "Roots to include"))
                    .font(font(9.5))
                    .color(TEXT_DIM),
            );
            let roots = state.roots.clone();
            for root in &roots {
                let mut checked = state.is_root_selected(root);
                if widgets::confirmation_checkbox(
                    ui,
                    &mut checked,
                    &format!("{} · {}", root_label(i18n::current(), root.label.as_str()), root.display()),
                ) {
                    state.toggle_root(root);
                }
            }

            ui.add_space(6.0);
            widgets::line(ui);
            ui.add_space(6.0);
            ui.label(RichText::new(tr("Своя ветка", "Custom registry path")).font(font(9.5)).color(TEXT_DIM));
            ui.horizontal_wrapped(|ui| {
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
                        .hint_text(tr("Путь или полный путь; пусто — весь улей", "Key path or full path; blank = entire hive"))
                        .desired_width(330.0),
                );
                if widgets::secondary_button_icon(ui, tr("Добавить", "Add"), ph::PLUS).clicked() {
                    state.add_custom_root();
                }
            });
            for root in state.custom_roots.clone() {
                ui.horizontal_wrapped(|ui| {
                    let mut checked = state.is_root_selected(&root);
                    if widgets::confirmation_checkbox(
                        ui,
                        &mut checked,
                        &format!("{} · {}", root_label(i18n::current(), root.label.as_str()), root.display()),
                    ) {
                        state.toggle_root(&root);
                    }
                    if widgets::secondary_button(ui, tr("Убрать", "Remove")).clicked() {
                        state.remove_custom_root(&root);
                    }
                });
            }
            ui.add_space(4.0);
            widgets::inline_hint(
                ui,
                ph::INFO,
                tr("Большие ветки могут создаваться несколько секунд; полный улей может занять минуты. Лимит — 120 000 разделов.", "Large branches may take seconds to capture; a full hive may take minutes. Limit: 120,000 keys."),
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
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(tr("Сохранённые снимки", "Saved snapshots"))
                        .font(font_semibold(13.0))
                        .color(TEXT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    widgets::badge(ui, &state.snapshots.len().to_string(), TEXT_DIM);
                    ui.add_space(8.0);
                    if widgets::secondary_button(ui, tr("Сравнить", "Compare")).clicked() {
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
                    if ui
                        .add_enabled(
                            can_restore,
                            egui::Button::new(crate::i18n::tr("Восстановить", "Restore")),
                        )
                        .clicked()
                        && can_restore
                        && let Some(meta) = selected.as_ref()
                    {
                        state.request_restore(meta);
                    }
                    if selected.is_some() && !can_restore && !state.is_busy() {
                        ui.label(
                            RichText::new(crate::i18n::tr(
                                "Нет проверенной совместимой копии",
                                "No verified compatible backup",
                            ))
                            .color(WARNING),
                        );
                    }
                });
            });
            ui.add_space(8.0);

            if state.snapshots.is_empty() {
                ui.label(
                    RichText::new(tr(
                        "Снимков пока нет. Создайте первый снимок перед изменениями.",
                        "No saved snapshots. Create one before making changes.",
                    ))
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
    let details = crate::trf!(
        "{} · {} разделов · {} значений · {}",
        "{} · {} keys · {} values · {}",
        format_date(&meta.created_at),
        meta.keys,
        meta.values,
        format::bytes(state.snapshot_size(meta))
    );
    let (status, status_color) = if meta.incomplete {
        (crate::i18n::tr("неполный", "incomplete"), WARNING)
    } else if meta.truncated {
        (crate::i18n::tr("обрезан", "truncated"), WARNING)
    } else if meta.backups.is_empty() {
        (crate::i18n::tr("без копии", "no backup"), WARNING)
    } else {
        (crate::i18n::tr("снимок", "snapshot"), TEXT_MUTED)
    };
    ui.push_id(&meta.id, |ui| {
        let response = ui
            .add(
                egui::Button::selectable(
                    selected,
                    RichText::new(&meta.name)
                        .font(font_semibold(12.0))
                        .color(TEXT),
                )
                .wrap()
                .min_size(egui::vec2(ui.available_width(), 30.0)),
            )
            .on_hover_text(
                meta.roots
                    .iter()
                    .map(SnapshotRoot::display)
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                true,
                selected,
                format!("{} · {}", meta.name, details),
            )
        });
        widgets::focus_ring(ui, &response, response.rect, 7);
        let delete_response = ui
            .horizontal_wrapped(|ui| {
                ui.label(RichText::new(&details).font(font(11.0)).color(TEXT_MUTED));
                widgets::badge(ui, status, status_color);
                let response = ui.add_enabled(
                    !state.is_busy(),
                    egui::Button::new(crate::i18n::tr("Удалить снимок", "Delete snapshot")),
                );
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        !state.is_busy(),
                        format!(
                            "{} {}",
                            crate::i18n::tr("Удалить снимок", "Delete snapshot"),
                            meta.name
                        ),
                    )
                });
                response
            })
            .inner;
        (response.clicked(), delete_response.clicked())
    })
    .inner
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
                    RichText::new(tr("Изменения после снимка", "Changes since snapshot"))
                        .font(font_semibold(13.0))
                        .color(TEXT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::secondary_button(ui, tr("Закрыть", "Close")).clicked() {
                        state.diff = None;
                    }
                });
            });
            if diff.is_empty() {
                ui.add_space(8.0);
                let (message, color) =
                    empty_comparison_copy(i18n::current(), diff.truncated || diff.lists_truncated);
                ui.label(RichText::new(message).font(font(10.5)).color(color));
                return;
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                diff_stat(
                    ui,
                    tr("Разделы +", "Keys +"),
                    diff.added_keys.len(),
                    SUCCESS,
                );
                diff_stat(
                    ui,
                    tr("Разделы −", "Keys −"),
                    diff.removed_keys.len(),
                    ACCENT,
                );
                diff_stat(
                    ui,
                    tr("Значения +", "Values +"),
                    diff.added_values.len(),
                    SUCCESS,
                );
                diff_stat(
                    ui,
                    tr("Значения −", "Values −"),
                    diff.removed_values.len(),
                    ACCENT,
                );
                diff_stat(
                    ui,
                    tr("Изменено", "Changed"),
                    diff.changed_values.len(),
                    WARNING,
                );
            });
            if diff.truncated {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(tr(
                        "Результат сравнения неполный: возможны ошибки чтения или достигнут лимит.",
                        "The comparison is incomplete: some data may be unreadable or a limit was reached.",
                    ))
                    .font(font(9.0))
                    .color(WARNING),
                );
            }
            if diff.lists_truncated {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(tr(
                        "Списки изменений сокращены до 5000 в категории.",
                        "Change lists are limited to 5,000 per category.",
                    ))
                    .font(font(9.0))
                    .color(WARNING),
                );
            }

            ui.add_space(8.0);
            diff_section(
                ui,
                "added-keys",
                tr("Добавленные разделы", "Added keys"),
                &diff.added_keys,
            );
            diff_section(
                ui,
                "removed-keys",
                tr("Удалённые разделы", "Removed keys"),
                &diff.removed_keys,
            );
            diff_values_section(
                ui,
                "added-values",
                tr("Добавленные значения", "Added values"),
                &diff.added_values,
            );
            diff_values_section(
                ui,
                "removed-values",
                tr("Удалённые значения", "Removed values"),
                &diff.removed_values,
            );
            diff_values_section(
                ui,
                "changed-values",
                tr("Изменённые значения", "Changed values"),
                &diff.changed_values,
            );
        });
}

fn empty_comparison_copy(lang: Lang, incomplete: bool) -> (&'static str, Color32) {
    if incomplete {
        (
            lang.pick(
                "Среди просмотренных данных изменений не найдено. Сравнение неполное.",
                "No changes were found in the data examined. The comparison is incomplete.",
            ),
            WARNING,
        )
    } else {
        (
            lang.pick(
                "Изменений с момента снимка не обнаружено.",
                "No changes detected since the snapshot.",
            ),
            SUCCESS,
        )
    }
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

fn diff_section(ui: &mut Ui, id: &str, title: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(format!("{title} · {}", items.len()))
        .id_salt(id)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(format!("{id}-list"))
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
    id: &str,
    title: &str,
    items: &[crate::core::registry_snapshots::ValueDiff],
) {
    if items.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(format!("{title} · {}", items.len()))
        .id_salt(id)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(format!("{id}-list"))
                .max_height(180.0)
                .show(ui, |ui| {
                    for item in items.iter().take(400) {
                        ui.label(
                            RichText::new(format!(
                                "{}\\{}",
                                item.path,
                                if item.name.is_empty() {
                                    tr("(По умолчанию)", "(Default)")
                                } else {
                                    &item.name
                                }
                            ))
                            .font(FontId::new(8.5, FontFamily::Monospace))
                            .color(TEXT),
                        );
                        if let Some(before) = &item.before {
                            ui.label(
                                RichText::new(crate::trf!(
                                    "было: {}",
                                    "before: {}",
                                    value_preview(before)
                                ))
                                .font(font(8.0))
                                .color(TEXT_DIM),
                            );
                        }
                        if let Some(after) = &item.after {
                            ui.label(
                                RichText::new(crate::trf!(
                                    "стало: {}",
                                    "after: {}",
                                    value_preview(after)
                                ))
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
    crate::trf!(
        "{} · {} байт · {}",
        "{} · {} bytes · {}",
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

/// A named snapshot is not a unique identifier. Show the exact metadata and
/// root context, not merely a potentially duplicated user-provided title.
fn snapshot_review_target(ui: &mut Ui, meta: &SnapshotMeta) {
    ui.add(
        egui::Label::new(
            RichText::new(&meta.name)
                .font(font_semibold(13.0))
                .color(TEXT),
        )
        .wrap()
        .selectable(true),
    );
    ui.label(crate::trf!("Создан: {}", "Created: {}", meta.created_at));
    ui.add(
        egui::Label::new(
            RichText::new(format!("ID: {}", meta.id))
                .monospace()
                .color(TEXT_MUTED),
        )
        .wrap()
        .selectable(true),
    );
    ui.add(
        egui::Label::new(
            RichText::new(crate::trf!(
                "Файл снимка: {}",
                "Snapshot file: {}",
                meta.file
            ))
            .monospace()
            .color(TEXT_MUTED),
        )
        .wrap()
        .selectable(true),
    );
    ui.label(crate::trf!(
        "Разделов: {} · значений: {}",
        "Keys: {} · values: {}",
        meta.keys,
        meta.values
    ));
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
                RichText::new(tr("Удалить снимок?", "Delete snapshot?"))
                    .font(font_semibold(16.0))
                    .color(TEXT),
            );
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .id_salt("snapshot-delete-target")
                .max_height((ctx.content_rect().height() - 230.0).clamp(100.0, 230.0))
                .show(ui, |ui| snapshot_review_target(ui, &meta));
            ui.add_space(10.0);
            widgets::inline_hint(
                ui,
                ph::WARNING,
                tr("Файл снимка будет удалён. Сравнение с ним станет недоступно.", "The snapshot file will be deleted. You will no longer be able to compare against it."),
                WARNING,
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.horizontal_wrapped(|ui| {
                    if widgets::secondary_button(ui, tr("Отмена", "Cancel")).clicked() {
                        action = DeleteAction::Cancel;
                    }
                    if widgets::danger_button(ui, tr("Удалить снимок", "Delete snapshot"), true).clicked() {
                        action = DeleteAction::Confirm;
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
                RichText::new(tr("Восстановить из снимка?", "Restore from snapshot?"))
                    .font(font_semibold(16.0))
                    .color(TEXT),
            );
            ui.add_space(6.0);
            egui::ScrollArea::vertical().id_salt("snapshot-restore-target").max_height((ctx.content_rect().height()-290.0).clamp(100.0,260.0)).show(ui,|ui|{
                snapshot_review_target(ui,&meta);
            ui.add_space(8.0);
            if !meta.backup_error.as_deref().unwrap_or_default().is_empty() {
                widgets::inline_hint(
                    ui,
                    ph::WARNING,
                    &crate::trf!(
                        "Полная копия не была создана: {}", "A full backup was not created: {}",
                        meta.backup_error.as_deref().unwrap_or_default()
                    ),
                    WARNING,
                );
            } else {
                for root in &meta.roots {
                    ui.add(egui::Label::new(
                        RichText::new(format!(
                            "{} · {}",
                            root_label(i18n::current(), root.label.as_str()),
                            root.display()
                        ))
                        .font(FontId::new(11.0, FontFamily::Monospace))
                        .color(TEXT_MUTED)).wrap().selectable(true));
                }
            }
            });
            ui.add_space(8.0);
            widgets::inline_hint(
                ui,
                ph::WARNING,
                tr("Текущие значения выбранных веток будут заменены данными снимка. Перед импортом создаются страховые .reg-копии.", "Current values in the selected branches will be replaced with snapshot data. Safety .reg backups are created before import."),
                WARNING,
            );
            ui.add_space(8.0);
            widgets::confirmation_checkbox(
                ui,
                &mut state.restore_ack,
                tr("Я понимаю, что реестр будет изменён", "I understand that the registry will be modified"),
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.horizontal_wrapped(|ui| {
if widgets::secondary_button(ui, tr("Отмена", "Cancel")).clicked() {
                        action = RestoreAction::Cancel;
                    }
let ready = state.restore_ack && !state.is_busy();
                    if widgets::primary_button(ui, tr("Восстановить", "Restore"), ph::CLOCK_COUNTER_CLOCKWISE, ready)
                        .clicked()
                        && ready
                    {
                        action = RestoreAction::Confirm;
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

#[cfg(test)]
mod localization_tests {
    use super::*;

    #[test]
    fn built_in_snapshot_labels_translate_without_changing_paths_or_user_labels() {
        for root in crate::core::registry_snapshots::root_options() {
            let path = root.display();
            assert_eq!(root_label(Lang::Ru, &root.label), root.label);
            assert!(
                !root_label(Lang::En, &root.label)
                    .chars()
                    .any(|c| ('А'..='я').contains(&c) || matches!(c, 'ё' | 'Ё'))
            );
            assert_eq!(root.display(), path);
        }
        let custom = "Мой собственный раздел";
        assert_eq!(root_label(Lang::En, custom), custom);
        assert_eq!(root_label(Lang::En, "Своя ветка"), "Custom registry path");
        assert_eq!(root_label(Lang::En, "Весь улей"), "Entire hive");
    }

    #[test]
    fn incomplete_empty_comparison_is_not_success_in_either_language() {
        for lang in [Lang::Ru, Lang::En] {
            let (complete, complete_color) = empty_comparison_copy(lang, false);
            let (incomplete, incomplete_color) = empty_comparison_copy(lang, true);
            assert_ne!(complete, incomplete);
            assert_eq!(complete_color, SUCCESS);
            assert_eq!(incomplete_color, WARNING);
            assert!(incomplete.contains(lang.pick("неполное", "incomplete")));
        }
    }
}
