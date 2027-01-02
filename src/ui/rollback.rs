use chrono::{DateTime, Local, Utc};
use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Sense, Stroke, Ui,
    Vec2,
};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    config,
    core::{
        rollback::{InventoryRead, JournalEvent, RegistryBackup},
        rollback_state::{RestoreRequest, RollbackState},
        startup::StartupEntry,
        traces::QuarantinedTrace,
    },
    i18n::{self, Lang, tr},
    theme::*,
    ui::{common, format, widgets},
};

pub fn show(ui: &mut Ui, state: &mut RollbackState) {
    let was_open = state.pending.is_some();
    state.ensure_loaded();
    common::page_header(ui, Page::Rollback);

    egui::ScrollArea::vertical()
        .id_salt("rollback-page")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            info_card(ui, state);
            if state.show_restore_guide {
                ui.add_space(8.0);
                ui.add(egui::Label::new(crate::core::restore_point::guidance()).wrap());
                if widgets::secondary_button(
                    ui,
                    crate::i18n::tr(
                        "Скопировать ссылку на справку Microsoft",
                        "Copy Microsoft support link",
                    ),
                )
                .clicked()
                {
                    ui.ctx()
                        .copy_text(crate::core::restore_point::SUPPORT_URL.to_owned());
                }
            }
            ui.add_space(14.0);
            summary(ui, state);
            ui.add_space(14.0);

            if !state.inventory.errors.is_empty() {
                errors(ui, state);
                ui.add_space(14.0);
            }

            registry_section(ui, state);
            ui.add_space(16.0);
            traces_section(ui, state);
            ui.add_space(16.0);
            startup_section(ui, state);
            ui.add_space(16.0);
            journal_section(ui, state);
        });

    if widgets::modal_ready(ui.ctx(), "rollback", was_open, state.pending.is_some()) {
        confirmation_modal(ui.ctx(), state);
    }
}

fn info_card(ui: &mut Ui, state: &mut RollbackState) {
    widgets::info_panel(
        ui,
        ph::CLOCK_COUNTER_CLOCKWISE,
        crate::i18n::tr("Единый центр отката", "Rollback center"),
        crate::i18n::tr(
            "Проверьте доступные резервные копии, карантин и отключённые записи автозагрузки. Некоторые объекты могут требовать ручного восстановления.",
            "Review available backups, quarantined items and disabled startup entries. Some items may require manual recovery.",
        ),
        ACCENT,
        |ui| {
            if widgets::secondary_button_icon(
                ui,
                crate::i18n::tr(
                    "Как создать точку восстановления",
                    "How to create a restore point",
                ),
                ph::SHIELD_CHECK,
            )
            .clicked()
            {
                state.show_restore_guide = !state.show_restore_guide;
            }
            if let Some(message) = &state.message {
                ui.add(
                    egui::Label::new(
                        RichText::new(&message.text)
                            .font(font(11.0))
                            .color(if message.is_error { ERROR } else { SUCCESS }),
                    )
                    .wrap(),
                );
            }
        },
    );
}

fn summary(ui: &mut Ui, state: &mut RollbackState) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(crate::trf!(
                            "{} .reg-бэкапов · {} в карантине · {} отключено",
                            ".reg backups: {} · quarantined: {} · disabled startup: {}",
                            count_text(state.inventory.registry_read.count(state.inventory.registry.len())),
                            count_text(state.inventory.traces_read.count(state.inventory.traces.len())),
                            count_text(state.inventory.startup_read.count(state.inventory.startup.len()))
                        ))
                        .font(font_semibold(15.0))
                        .color(TEXT),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(crate::trf!(
                            "Записей журнала: {}",
                            "Journal records: {}",
                            count_text(state.inventory.journal_read.count(state.inventory.journal.len()))
                        ))
                        .font(font(10.5))
                        .color(TEXT_MUTED),
                    );

                    ui.label(
                        RichText::new(tr(
                            "— означает, что источник ещё не прочитан или недоступен. Числа отражают полученные записи.",
                            "— means the source has not been read or is unavailable. Counts refer to returned records.",
                        ))
                        .font(font(9.0))
                        .color(TEXT_DIM),
                    );

                    if let Some(message) = &state.message {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(&message.text)
                                .font(font(9.5))
                                .color(if message.is_error { ACCENT } else { SUCCESS }),
                        );
                    }
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if state.is_busy() {
                        ui.spinner();
                        ui.add_space(6.0);
                        if let Some(label) = state.busy_label() {
                            ui.label(RichText::new(label).font(font(10.0)).color(TEXT_MUTED));
                        }
                    } else if widgets::secondary_button_icon(ui, tr("Обновить", "Refresh"), ph::ARROW_CLOCKWISE)
                        .clicked()
                    {
                        state.start_scan();
                    }
                });
            });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add_sized(
                    [360.0, 32.0],
                    egui::TextEdit::singleline(&mut state.query)
                        .hint_text(tr("Поиск по бэкапам, карантину, автозагрузке и журналу", "Search backups, quarantine, startup and journal")),
                );
                ui.add_space(8.0);
                widgets::inline_hint(
                    ui,
                    ph::SHIELD_CHECK,
                    tr("Восстановление всегда начинается с подтверждения.", "Restoration requires confirmation."),
                    TEXT_DIM,
                );
            });

            if state.inventory.truncated {
                ui.add_space(8.0);
                widgets::inline_hint(
                    ui,
                    ph::WARNING,
                    tr("Показаны не все .reg-бэкапы: сработал лимит списка.", "The .reg backup list reached its limit."),
                    WARNING,
                );
            }
        });
}

fn errors(ui: &mut Ui, state: &RollbackState) {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            WARNING.r(),
            WARNING.g(),
            WARNING.b(),
            16,
        ))
        .stroke(Stroke::new(1.0, WARNING))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            for error in &state.inventory.errors {
                widgets::inline_hint(ui, ph::WARNING, error, WARNING);
            }
        });
}

fn registry_section(ui: &mut Ui, state: &mut RollbackState) {
    section_title(
        ui,
        ph::FLOPPY_DISK,
        tr("Реестр · .reg-бэкапы", "Registry · .reg backups"),
        state
            .inventory
            .registry_read
            .count(state.inventory.registry.len()),
    );
    if source_status_hint(ui, state.inventory.registry_read) {
        return;
    }

    let query = state.query.trim().to_lowercase();
    let mut restore = None;
    let mut open = None;

    for (index, backup) in state.inventory.registry.iter().enumerate() {
        if !matches_registry(backup, &query) {
            continue;
        }
        match registry_row(ui, backup, index) {
            RowAction::Restore => restore = Some(index),
            RowAction::OpenFolder => open = backup.path.parent().map(|path| path.to_path_buf()),
            RowAction::None => {}
        }
        ui.add_space(6.0);
    }

    if state.inventory.registry.is_empty() {
        empty_hint(
            ui,
            tr(
                "Среди полученных данных резервных копий не найдено. Недоступные записи могли быть пропущены.",
                "No backups were reported among the readable data. Inaccessible entries may have been skipped.",
            ),
        );
    } else if restore.is_none()
        && !state
            .inventory
            .registry
            .iter()
            .any(|backup| matches_registry(backup, &query))
    {
        empty_hint(
            ui,
            tr(
                "В полученных записях совпадений нет.",
                "No matches among the returned records.",
            ),
        );
    }

    if let Some(index) = restore
        && let Some(backup) = state.inventory.registry.get(index).cloned()
    {
        state.request_registry(&backup);
    }
    if let Some(path) = open
        && let Err(err) = config::open_dir(&path)
    {
        tracing::warn!(%err, path = %path.display(), "failed to open backup folder");
    }
}

fn traces_section(ui: &mut Ui, state: &mut RollbackState) {
    section_title(
        ui,
        ph::FOOTPRINTS,
        tr("Карантин следов", "Trace quarantine"),
        state
            .inventory
            .traces_read
            .count(state.inventory.traces.len()),
    );
    if source_status_hint(ui, state.inventory.traces_read) {
        return;
    }

    ui.label(RichText::new(crate::i18n::tr("В этом окне записи доступны только для просмотра. ChipClean не изменяет данные восстановления здесь.", "These records are read-only in this window. ChipClean does not modify recovery data here.")).font(font(9.5)).color(WARNING));
    let query = state.query.trim().to_lowercase();
    let mut restore = None;
    let mut shown = false;

    for (index, entry) in state.inventory.traces.iter().enumerate() {
        if !matches_trace(entry, &query) {
            continue;
        }
        shown = true;
        if trace_row(ui, entry, index) {
            restore = Some(index);
        }
        ui.add_space(6.0);
    }

    if state.inventory.traces.is_empty() {
        empty_hint(
            ui,
            tr(
                "Хранилище не вернуло записей карантина.",
                "The quarantine store returned no records.",
            ),
        );
    } else if !shown {
        empty_hint(
            ui,
            tr(
                "В полученных записях совпадений нет.",
                "No matches among the returned records.",
            ),
        );
    }

    if let Some(index) = restore
        && let Some(entry) = state.inventory.traces.get(index).cloned()
    {
        state.request_trace(&entry);
    }
}

fn startup_section(ui: &mut Ui, state: &mut RollbackState) {
    section_title(
        ui,
        ph::ROCKET_LAUNCH,
        tr("Отключённая автозагрузка", "Disabled startup"),
        state
            .inventory
            .startup_read
            .count(state.inventory.startup.len()),
    );
    if source_status_hint(ui, state.inventory.startup_read) {
        return;
    }

    ui.label(RichText::new(crate::i18n::tr("В этом окне записи доступны только для просмотра. ChipClean не изменяет данные восстановления здесь.", "These records are read-only in this window. ChipClean does not modify recovery data here.")).font(font(9.5)).color(WARNING));
    let query = state.query.trim().to_lowercase();
    let mut restore = None;
    let mut shown = false;

    for (index, entry) in state.inventory.startup.iter().enumerate() {
        if !matches_startup(entry, &query) {
            continue;
        }
        shown = true;
        if startup_row(ui, entry, index) {
            restore = Some(index);
        }
        ui.add_space(6.0);
    }

    if state.inventory.startup.is_empty() {
        empty_hint(
            ui,
            tr(
                "Не получено отключённых записей автозагрузки.",
                "No disabled startup entries were returned.",
            ),
        );
    } else if !shown {
        empty_hint(
            ui,
            tr(
                "В полученных записях совпадений нет.",
                "No matches among the returned records.",
            ),
        );
    }

    if let Some(index) = restore
        && let Some(entry) = state.inventory.startup.get(index).cloned()
    {
        state.request_startup(&entry);
    }
}

fn journal_section(ui: &mut Ui, state: &RollbackState) {
    section_title(
        ui,
        ph::NOTEBOOK,
        tr("Последние операции · журнал", "Recent operations · journal"),
        state
            .inventory
            .journal_read
            .count(state.inventory.journal.len()),
    );
    if source_status_hint(ui, state.inventory.journal_read) {
        return;
    }

    let query = state.query.trim().to_lowercase();
    let mut shown = false;

    for event in &state.inventory.journal {
        if !matches_journal(event, &query) {
            continue;
        }
        shown = true;
        journal_row(ui, event);
        ui.add_space(4.0);
    }

    if state.inventory.journal.is_empty() {
        empty_hint(
            ui,
            tr(
                "Не получено читаемых записей журнала.",
                "No readable journal entries were returned.",
            ),
        );
    } else if !shown {
        empty_hint(
            ui,
            tr(
                "В полученных записях совпадений нет.",
                "No matches among the returned records.",
            ),
        );
    }
}

fn count_text(count: Option<usize>) -> String {
    count.map_or_else(|| "—".to_owned(), |value| value.to_string())
}

fn read_status_copy(lang: Lang, read: InventoryRead) -> Option<(&'static str, bool)> {
    match read {
        InventoryRead::Available => None,
        InventoryRead::NotRead => Some((
            lang.pick("Нет текущих данных источника.", "No current source data."),
            false,
        )),
        InventoryRead::Unavailable => Some((
            lang.pick(
                "Источник не удалось прочитать. Количество неизвестно; проверьте ошибки.",
                "The source could not be read. The count is unknown; review the errors.",
            ),
            true,
        )),
    }
}

fn source_status_hint(ui: &mut Ui, read: InventoryRead) -> bool {
    let Some((text, warning)) = read_status_copy(i18n::current(), read) else {
        return false;
    };
    if warning {
        widgets::inline_hint(ui, ph::WARNING, text, WARNING);
    } else {
        empty_hint(ui, text);
    }
    true
}

fn section_title(ui: &mut Ui, icon: &str, title: &str, count: Option<usize>) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(icon)
                .font(FontId::new(15.0, FontFamily::Proportional))
                .color(ACCENT),
        );
        ui.label(RichText::new(title).font(font_semibold(12.0)).color(TEXT));
        ui.label(
            RichText::new(count_text(count))
                .font(font(10.0))
                .color(TEXT_DIM),
        );
    });
    ui.add_space(6.0);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowAction {
    None,
    Restore,
    OpenFolder,
}

fn registry_row(ui: &mut Ui, backup: &RegistryBackup, index: usize) -> RowAction {
    ui.push_id(("rollback-backup", index), |ui| {
        Frame::new()
            .fill(SURFACE)
            .stroke(Stroke::new(1.0, BORDER))
            .corner_radius(CornerRadius::same(9))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.add(
                    egui::Label::new(
                        RichText::new(&backup.label)
                            .font(font_semibold(12.0))
                            .color(TEXT),
                    )
                    .wrap()
                    .selectable(true),
                );
                let mut details = vec![format::bytes(backup.size)];
                if let Some(created) = backup.created_at.as_ref() {
                    details.push(format_date(created));
                }
                details.push(crate::trf!(
                    "Разделов: {}",
                    "Keys: {}",
                    backup.targets.len()
                ));
                ui.label(
                    RichText::new(details.join(" · "))
                        .font(font(11.0))
                        .color(TEXT_MUTED),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(backup.target_summary())
                            .font(FontId::new(10.0, FontFamily::Monospace))
                            .color(TEXT_DIM),
                    )
                    .wrap()
                    .selectable(true),
                )
                .on_hover_text(
                    backup
                        .targets
                        .iter()
                        .map(crate::core::rollback::target_display)
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                if backup.truncated && !backup.cleanup_only {
                    widgets::inline_hint(
                        ui,
                        ph::WARNING,
                        crate::i18n::tr(
                            "Предпросмотр сокращён. Проверьте полный список перед восстановлением.",
                            "Preview is shortened. Review all targets before restoring.",
                        ),
                        WARNING,
                    );
                }
                if backup.deletes > 0 || backup.value_deletes > 0 {
                    ui.label(
                        RichText::new(crate::trf!(
                            "Удаляет разделов: {} · значений: {}",
                            "Deletes keys: {} · values: {}",
                            backup.deletes,
                            backup.value_deletes
                        ))
                        .font(font(11.0))
                        .color(ACCENT),
                    );
                }
                if backup.cleanup_only {
                    widgets::inline_hint(
                        ui,
                        ph::WARNING,
                        crate::core::reg_file::cleanup_backup_notice(),
                        WARNING,
                    );
                    widgets::badge(
                        ui,
                        crate::i18n::tr(
                            "Неясное происхождение · только просмотр",
                            "Uncertain provenance · view only",
                        ),
                        WARNING,
                    );
                }
                ui.horizontal_wrapped(|ui| {
                    if widgets::secondary_button_icon(
                        ui,
                        crate::i18n::tr("Открыть папку", "Open folder"),
                        ph::FOLDER_OPEN,
                    )
                    .clicked()
                    {
                        return RowAction::OpenFolder;
                    }
                    if widgets::primary_button(
                        ui,
                        crate::i18n::tr("Восстановить", "Restore"),
                        ph::CLOCK_COUNTER_CLOCKWISE,
                        !backup.cleanup_only,
                    )
                    .clicked()
                        && !backup.cleanup_only
                    {
                        return RowAction::Restore;
                    }
                    RowAction::None
                })
                .inner
            })
            .inner
    })
    .inner
}

fn trace_row(ui: &mut Ui, entry: &QuarantinedTrace, index: usize) -> bool {
    ui.push_id(("rollback-trace", index), |ui| {
        Frame::new()
            .fill(SURFACE)
            .stroke(Stroke::new(1.0, BORDER))
            .corner_radius(CornerRadius::same(9))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(
                    RichText::new(&entry.title)
                        .font(font_semibold(12.0))
                        .color(TEXT),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(entry.original_path.display().to_string())
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(TEXT_MUTED),
                    )
                    .wrap()
                    .selectable(true),
                );
                ui.label(
                    RichText::new(crate::trf!(
                        "В карантине с {}",
                        "Quarantined since {}",
                        entry.quarantined_at
                    ))
                    .font(font(11.0))
                    .color(TEXT_DIM),
                );
                widgets::badge(
                    ui,
                    crate::i18n::tr("Только просмотр", "Read-only"),
                    TEXT_MUTED,
                );
                false
            })
            .inner
    })
    .inner
}

fn startup_row(ui: &mut Ui, entry: &StartupEntry, index: usize) -> bool {
    ui.push_id(("rollback-startup", index), |ui| {
        Frame::new()
            .fill(SURFACE)
            .stroke(Stroke::new(1.0, BORDER))
            .corner_radius(CornerRadius::same(9))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(
                    RichText::new(&entry.title)
                        .font(font_semibold(12.0))
                        .color(TEXT),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(&entry.command)
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(TEXT_MUTED),
                    )
                    .wrap()
                    .selectable(true),
                );
                ui.label(
                    RichText::new(entry.source.label())
                        .font(font(11.0))
                        .color(TEXT_DIM),
                );
                widgets::badge(
                    ui,
                    crate::i18n::tr("Только просмотр", "Read-only"),
                    TEXT_MUTED,
                );
                false
            })
            .inner
    })
    .inner
}

fn journal_row(ui: &mut Ui, event: &JournalEvent) {
    Frame::new()
        .fill(SURFACE)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let timestamp = event
                    .timestamp
                    .as_ref()
                    .map(format_date)
                    .unwrap_or_else(|| "—".to_owned());
                ui.label(
                    RichText::new(timestamp)
                        .font(FontId::new(8.5, FontFamily::Monospace))
                        .color(TEXT_DIM),
                );
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(&event.summary)
                            .font(font(10.0))
                            .color(TEXT_MUTED),
                    );
                    if let Some(detail) = &event.detail {
                        ui.add(
                            egui::Label::new(
                                RichText::new(shorten(detail, 110))
                                    .font(FontId::new(8.0, FontFamily::Monospace))
                                    .color(TEXT_DIM),
                            )
                            .truncate(),
                        )
                        .on_hover_text(detail);
                    }
                    if let Some(backup) = &event.backup {
                        ui.label(
                            RichText::new(format!(
                                "Бэкап: {}",
                                shorten(&backup.display().to_string(), 100)
                            ))
                            .font(FontId::new(8.0, FontFamily::Monospace))
                            .color(TEXT_DIM),
                        );
                    }
                });
            });
        });
}

fn empty_hint(ui: &mut Ui, text: &str) {
    Frame::new()
        .fill(SURFACE)
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            widgets::inline_hint(ui, ph::INFO, text, TEXT_DIM);
        });
}

fn matches_registry(backup: &RegistryBackup, query: &str) -> bool {
    query.is_empty()
        || backup.label.to_lowercase().contains(query)
        || backup.group.to_lowercase().contains(query)
        || backup
            .targets
            .iter()
            .any(|target| target.path.to_lowercase().contains(query))
}

fn matches_trace(entry: &QuarantinedTrace, query: &str) -> bool {
    query.is_empty()
        || entry.title.to_lowercase().contains(query)
        || entry.detail.to_lowercase().contains(query)
        || entry
            .original_path
            .display()
            .to_string()
            .to_lowercase()
            .contains(query)
}

fn matches_startup(entry: &StartupEntry, query: &str) -> bool {
    query.is_empty()
        || entry.title.to_lowercase().contains(query)
        || entry.command.to_lowercase().contains(query)
        || entry.source.label().to_lowercase().contains(query)
}

fn matches_journal(event: &JournalEvent, query: &str) -> bool {
    query.is_empty()
        || event.summary.to_lowercase().contains(query)
        || event
            .detail
            .as_deref()
            .is_some_and(|detail| detail.to_lowercase().contains(query))
}

fn confirmation_modal(ctx: &egui::Context, state: &mut RollbackState) {
    let Some(request) = state.pending.clone() else {
        return;
    };
    let mut action = Action::None;
    let cleanup_only = matches!(&request, RestoreRequest::Registry(backup) if backup.cleanup_only);
    let actor_blocked =
        matches!(&request, RestoreRequest::Registry(backup) if backup.authority.is_none());
    let read_only =
        cleanup_only || actor_blocked || !matches!(&request, RestoreRequest::Registry(_));

    let modal = egui::Modal::new(egui::Id::new("rollback-confirm")).show(ctx, |ui| {
        ui.set_min_width(560.0);
        ui.set_max_width(660.0);

        modal_header(
            ui,
            match &request {
                RestoreRequest::Registry(_) => ph::FLOPPY_DISK,
                RestoreRequest::Trace(_) => ph::FOOTPRINTS,
                RestoreRequest::Startup(_) => ph::ROCKET_LAUNCH,
            },
            "Выполнить откат?",
            &format!("Источник: {}", request.kind_label()),
            ACCENT,
        );

        ui.add_space(14.0);
        egui::ScrollArea::vertical()
            .id_salt("rollback-confirm-body")
            .max_height((ctx.content_rect().height() - 230.0).clamp(100.0, 420.0))
            .auto_shrink([false,true])
            .show(ui, |ui| {
        ui.add(egui::Label::new(
            RichText::new(request.title())
                .font(font_semibold(12.0))
                .color(TEXT),
        ).wrap().selectable(true));
        ui.add_space(8.0);

        Frame::new()
            .fill(BG)
            .corner_radius(CornerRadius::same(9))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("rollback-confirm-details")
                    .max_height(180.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for line in request.details() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(line)
                                        .font(FontId::new(11.0, FontFamily::Monospace))
                                        .color(TEXT_MUTED),
                                )
                                .wrap().selectable(true),
                            );
                        }
                    });
            });

        if cleanup_only {
            ui.add_space(10.0);
            warning_box(ui, WARNING, crate::core::reg_file::cleanup_backup_notice());
        } else if actor_blocked {
            ui.add_space(10.0);
            warning_box(ui, WARNING, crate::core::registry_policy::manual_blocked());
        } else if let RestoreRequest::Registry(backup) = &request {
            ui.add_space(10.0);
            warning_box(
                ui,
                WARNING,
                crate::i18n::tr("Восстановление изменит только значения в существующих разделах. Подтверждённое представление реестра сохраняется; недостающие разделы не создаются.", "Restore changes values in existing keys only. It uses the confirmed registry view and does not recreate missing keys."),
            );
            if backup.deletes > 0 || backup.value_deletes > 0 {
                ui.add_space(8.0);
                warning_box(
                    ui,
                    ACCENT,
                    &format!(
                        "Файл также удаляет разделы: {}, значения: {}. При импорте они будут удалены.",
                        backup.deletes, backup.value_deletes
                    ),
                );
            }
            ui.add_space(8.0);
            widgets::inline_hint(
                ui,
                ph::WARNING,
                "Восстановление применяется к текущему профилю и системе; бэкап с другого компьютера или пользователя может затронуть не те ветки.",
                TEXT_DIM,
            );
            ui.add_space(8.0);
            widgets::confirmation_checkbox(
                ui,
                &mut state.confirm_ack,
                "Я понимаю, что реестр будет изменён, и страховые копии уже будут созданы",
            );
        } else {
            ui.add_space(10.0);
            widgets::inline_hint(
                ui,
                ph::WARNING,
                crate::i18n::tr(
                    "В этом окне восстановление пользовательских объектов недоступно. Записи сохранены для проверки.",
                    "User-item restoration is unavailable in this window. Recovery records are preserved for review.",
                ),
                WARNING,
            );
        }

        });
        ui.add_space(14.0);
        ui.horizontal_wrapped(|ui| {
            if widgets::secondary_button(ui, crate::i18n::tr("Отмена", "Cancel")).clicked() {
                    action = Action::Cancel;
                }
let ready = !read_only && (!request.needs_ack() || state.confirm_ack);
                if widgets::primary_button(ui, "Восстановить", ph::CLOCK_COUNTER_CLOCKWISE, ready)
                    .clicked()
                    && ready
                {
                    action = Action::Start;
                }
        });
    });

    if action == Action::None && modal.should_close() {
        state.cancel_restore();
        return;
    }

    match action {
        Action::None => {}
        Action::Cancel => state.cancel_restore(),
        Action::Start => state.confirm_restore(),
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

fn format_date(value: &DateTime<Utc>) -> String {
    value
        .with_timezone(&Local)
        .format("%d.%m.%Y %H:%M:%S")
        .to_string()
}

fn shorten(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut shortened: String = text.chars().take(max_chars).collect();
    shortened.push('…');
    shortened
}

#[cfg(test)]
mod inventory_status_copy_tests {
    use super::*;
    #[test]
    fn unavailable_and_pending_counts_are_unknown_not_empty() {
        assert_eq!(count_text(InventoryRead::NotRead.count(0)), "—");
        assert_eq!(count_text(InventoryRead::Unavailable.count(0)), "—");
        assert_eq!(count_text(InventoryRead::Available.count(0)), "0");
        for lang in [Lang::Ru, Lang::En] {
            let (pending, pending_warning) =
                read_status_copy(lang, InventoryRead::NotRead).unwrap();
            let (failed, failed_warning) =
                read_status_copy(lang, InventoryRead::Unavailable).unwrap();
            assert_ne!(pending, failed);
            assert!(!pending_warning);
            assert!(failed_warning);
            assert!(failed.contains(lang.pick("неизвестно", "unknown")));
            assert!(read_status_copy(lang, InventoryRead::Available).is_none());
        }
    }
}
