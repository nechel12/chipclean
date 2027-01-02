use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Margin, RichText, Sense,
    Stroke, Ui, Vec2,
};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    config,
    core::{
        services::ServiceEntry,
        startup::{StartupEntry, StartupEntryKind, StartupSource},
        startup_state::{StartupState, StartupTab},
        tasks::TaskEntry,
    },
    theme::*,
    ui::{common, widgets},
};

pub fn show(ui: &mut Ui, state: &mut StartupState) {
    let was_open = state.pending.is_some();
    state.ensure_loaded();
    common::page_header(ui, Page::Startup);

    info_card(ui);
    ui.add_space(14.0);
    tabs(ui, state);
    ui.add_space(10.0);
    summary(ui, state);
    if state.tab == StartupTab::Run {
        ui.label(RichText::new(crate::i18n::tr("Автозагрузка в этом окне доступна только для просмотра. Используйте штатное управление автозагрузкой Windows. Переадресованные папки не проверяются; ранее сохранённые записи восстановления не удаляются.", "Startup entries in this window are read-only. Use Windows startup management. Redirected folders are not scanned; existing recovery records are preserved.")).font(font(10.0)).color(WARNING));
    }
    ui.add_space(14.0);
    list(ui, state);

    if widgets::modal_ready(ui.ctx(), "startup", was_open, state.pending.is_some()) {
        let ctx = ui.ctx().clone();
        confirmation_modal(&ctx, state);
    }
}

fn info_card(ui: &mut Ui) {
    widgets::info_panel(
        ui,
        ph::ROCKET_LAUNCH,
        crate::i18n::tr("Автозагрузка Windows", "Windows startup"),
        crate::i18n::tr(
            "Записи Run/RunOnce, папки автозагрузки, задачи и службы. Пользовательская автозагрузка здесь доступна только для просмотра; сохранённые записи восстановления не изменяются.",
            "Run/RunOnce, startup folders, tasks and services. User startup is read-only here; existing recovery records are preserved.",
        ),
        ACCENT,
        |ui| {
            widgets::badge(ui, crate::i18n::tr("3 источника", "3 sources"), TEXT_MUTED);
        },
    );
}

fn tabs(ui: &mut Ui, state: &mut StartupState) {
    let mut selected = None;
    let width = ((ui.available_width() - 16.0) / 3.0).clamp(120.0, 190.0);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        for (tab, label, icon) in [
            (StartupTab::Run, "Автозагрузка", ph::ROCKET_LAUNCH),
            (StartupTab::Tasks, "Планировщик", ph::CALENDAR_CHECK),
            (StartupTab::Services, "Службы", ph::GEAR_SIX),
        ] {
            let count = state.total_count(tab);
            if tab_button(ui, width, icon, label, count, state.tab == tab) {
                selected = Some(tab);
            }
        }
    });

    if let Some(tab) = selected {
        state.set_tab(tab);
    }
}

fn tab_button(
    ui: &mut Ui,
    width: f32,
    icon: &str,
    label: &str,
    count: Option<usize>,
    selected: bool,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::click());
    let fill = if selected {
        ACCENT_SOFT
    } else if response.hovered() {
        SURFACE_3
    } else {
        SURFACE_2
    };
    ui.painter().rect_filled(rect, CornerRadius::same(8), fill);
    if selected {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(8),
            Stroke::new(1.0, ACCENT),
            egui::StrokeKind::Inside,
        );
    }

    ui.painter().text(
        rect.left_center() + Vec2::new(12.0, 0.0),
        Align2::LEFT_CENTER,
        format!("{icon}  {label}"),
        if selected {
            font_semibold(11.0)
        } else {
            font(11.0)
        },
        if selected { TEXT } else { TEXT_MUTED },
    );
    ui.painter().text(
        rect.right_center() - Vec2::new(12.0, 0.0),
        Align2::RIGHT_CENTER,
        count.map_or_else(|| "—".into(), |n| n.to_string()),
        font_semibold(10.0),
        if selected { ACCENT } else { TEXT_DIM },
    );

    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label)
    });
    widgets::focus_ring(ui, &response, rect, 8);
    response.clicked()
}

fn summary(ui: &mut Ui, state: &mut StartupState) {
    let total = state.total_count(state.tab);

    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(match total {
                            Some(n) => summary_title(state.tab, n),
                            None => state.unavailable_message(state.tab).unwrap_or_default(),
                        })
                        .font(font_semibold(15.0))
                        .color(TEXT),
                    );
                    ui.add_space(2.0);
                    if let Some((active, disabled)) = state.counts(state.tab) {
                        ui.label(
                            RichText::new(crate::trf!(
                                "Среди прочитанных: включено {} · отключено {}",
                                "Read entries: enabled {} · disabled {}",
                                active,
                                disabled
                            ))
                            .font(font(10.5))
                            .color(TEXT_MUTED),
                        );
                    }

                    if let Some(message) = &state.message {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(&message.text)
                                .font(font(9.5))
                                .color(if message.is_error { ACCENT } else { SUCCESS }),
                        );
                    }
                });

                ui.horizontal_wrapped(|ui| {
                    if widgets::secondary_button_icon(ui, "Обновить", ph::ARROW_CLOCKWISE).clicked()
                    {
                        state.refresh();
                    }
                    if state.is_loading() {
                        ui.add_space(6.0);
                        ui.spinner();
                    }
                    if state.tab == StartupTab::Run {
                        ui.add_space(8.0);
                        if widgets::secondary_button(ui, "Открыть бэкапы").clicked()
                            && let Err(err) = config::open_dir(&config::backups_dir())
                        {
                            tracing::warn!(%err, "failed to open backups directory");
                        }
                    }
                });
            });

            ui.add_space(10.0);
            widgets::inline_hint(ui, ph::SHIELD_CHECK, hint(state.tab), TEXT_DIM);
        });
}

fn summary_title(tab: StartupTab, total: usize) -> String {
    match tab {
        StartupTab::Run => crate::trf!(
            "Прочитано записей автозагрузки: {}",
            "Startup entries read: {}",
            total
        ),
        StartupTab::Tasks => crate::trf!("Прочитано задач: {}", "Scheduled tasks read: {}", total),
        StartupTab::Services => crate::trf!("Прочитано служб: {}", "Services read: {}", total),
    }
}

fn hint(tab: StartupTab) -> &'static str {
    match tab {
        StartupTab::Run => crate::i18n::tr(
            "Только диагностика в этом окне. Для изменений используйте управление автозагрузкой Windows.",
            "Diagnostics only in this window. To make changes, use Windows startup management.",
        ),
        StartupTab::Tasks => {
            "Изменяется только подтверждённое состояние задачи с одним проверенным действием. Сложные или недоступные определения — только просмотр. Отключение не останавливает уже запущенную задачу."
        }
        StartupTab::Services => {
            "Меняется только подтверждённый тип запуска; работающая служба не останавливается. Неоднозначные или недоступные конфигурации и записи восстановления — только просмотр."
        }
    }
}

fn list(ui: &mut Ui, state: &mut StartupState) {
    let Some(total) = state.total_count(state.tab) else {
        return;
    };
    if total == 0 {
        empty_state(ui, state.tab);
        return;
    }

    let mut toggle_index = None;

    egui::ScrollArea::vertical()
        .id_salt("startup-entries")
        .auto_shrink([false, false])
        .show(ui, |ui| match state.tab {
            StartupTab::Run => {
                for (index, entry) in state.run.rows().into_iter().flatten().enumerate() {
                    if startup_row(ui, entry, index) {
                        toggle_index = Some(index);
                    }
                    ui.add_space(4.0);
                }
            }
            StartupTab::Tasks => {
                for (index, entry) in state.tasks.rows().into_iter().flatten().enumerate() {
                    if task_row(ui, entry, index) {
                        toggle_index = Some(index);
                    }
                    ui.add_space(4.0);
                }
            }
            StartupTab::Services => {
                for (index, entry) in state.services.rows().into_iter().flatten().enumerate() {
                    if service_row(ui, entry, index) {
                        toggle_index = Some(index);
                    }
                    ui.add_space(4.0);
                }
            }
        });

    if let Some(index) = toggle_index {
        state.request_toggle(index);
    }
}

fn confirmation_modal(ctx: &egui::Context, state: &mut StartupState) {
    let Some(pending) = state.pending.clone() else {
        return;
    };
    let mut action = ModalAction::None;
    let run = pending.tab == StartupTab::Run;
    let service = pending.tab == StartupTab::Services;
    let color = if pending.enabling && !pending.manual_restore {
        SUCCESS
    } else {
        WARNING
    };
    let icon = if pending.manual_restore || service {
        ph::GEAR_SIX
    } else if run {
        ph::ROCKET_LAUNCH
    } else {
        ph::CALENDAR_CHECK
    };
    let title = if pending.manual_restore {
        crate::i18n::tr(
            "Вернуть службу в ручной запуск?",
            "Set the service to Manual startup?",
        )
    } else if pending.enabling {
        match pending.tab {
            StartupTab::Run => crate::i18n::tr("Включить автозагрузку?", "Enable startup entry?"),
            StartupTab::Tasks => crate::i18n::tr("Включить задачу?", "Enable task?"),
            StartupTab::Services => crate::i18n::tr("Включить службу?", "Enable service?"),
        }
    } else {
        match pending.tab {
            StartupTab::Run => crate::i18n::tr("Отключить автозагрузку?", "Disable startup entry?"),
            StartupTab::Tasks => crate::i18n::tr("Отключить задачу?", "Disable task?"),
            StartupTab::Services => crate::i18n::tr("Отключить службу?", "Disable service?"),
        }
    };
    let subtitle = if pending.manual_restore {
        crate::i18n::tr(
            "Служба была отключена вне ChipClean; автозапуск не включится.",
            "The service was disabled outside ChipClean; automatic startup will not be enabled.",
        )
    } else if pending.enabling {
        crate::i18n::tr(
            "Проверьте точную запись перед восстановлением.",
            "Review the exact entry before restoring startup.",
        )
    } else {
        crate::i18n::tr(
            "Проверьте точную запись перед отключением.",
            "Review the exact entry before disabling startup.",
        )
    };
    let modal = egui::Modal::new(egui::Id::new("startup-confirm"))
        .frame(Frame::new().fill(SURFACE).stroke(Stroke::new(1.0,BORDER)).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(20)))
        .show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width()-70.0).clamp(240.0,620.0));
            modal_header(ui,icon,title,subtitle,color);
            let warning = if run {
                crate::i18n::tr("Записи автозагрузки доступны здесь только для просмотра.", "Startup entries are read-only in this window.")
            } else if pending.manual_restore {
                crate::i18n::tr("Служба останется остановленной. Тип запуска станет «Вручную»: её сможет запустить Windows или приложение, но автоматически при старте системы она запускаться не будет.","The service will remain stopped. Manual startup allows Windows or an application to start it, but it will not start automatically with the system.")
            } else if service {
                crate::i18n::tr("Служба может быть нужна Windows или другому приложению. Работающая служба продолжит работу до остановки или перезагрузки.","Windows or another application may need this service. A running service continues until stopped or restarted.")
            } else {
                crate::i18n::tr("Задача может выполнять обновления или обслуживание. Уже запущенный экземпляр не останавливается.","The task may perform updates or maintenance. Disable does not stop a running instance.")
            };
            ui.add_space(8.0);
            widgets::inline_hint(ui,ph::WARNING,warning,WARNING);
            ui.add_space(8.0);
            Frame::new().fill(BG).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(10)).show(ui,|ui| {
                egui::ScrollArea::vertical().id_salt("startup-confirm-target").max_height((ctx.content_rect().height()-300.0).clamp(100.0,240.0)).auto_shrink([false,true]).show(ui,|ui|{
                    ui.add(egui::Label::new(RichText::new(&pending.title).font(font_semibold(13.0)).color(TEXT)).wrap().selectable(true));
                    ui.add(egui::Label::new(RichText::new(&pending.identifier).monospace().color(TEXT_MUTED)).wrap().selectable(true));
                    ui.add(egui::Label::new(RichText::new(&pending.command).monospace().color(TEXT_MUTED)).wrap().selectable(true));
                    if pending.system {widgets::badge(ui,crate::i18n::tr("Системный компонент Windows","Windows system component"),WARNING);}
                });
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui|{
                if widgets::secondary_button(ui,crate::i18n::tr("Отмена","Cancel")).clicked(){action=ModalAction::Cancel;}
                if widgets::secondary_button(ui,crate::i18n::tr("Копировать запись","Copy entry")).clicked(){ui.ctx().copy_text(format!("{}\n{}\n{}",pending.title,pending.identifier,pending.command));}
                let label=if pending.manual_restore{crate::i18n::tr("В ручной запуск","Set to Manual")}else if pending.enabling{crate::i18n::tr("Включить","Enable")}else if run{crate::i18n::tr("Отключить автозагрузку","Disable startup entry")}else if service{crate::i18n::tr("Отключить службу","Disable service")}else{crate::i18n::tr("Отключить задачу","Disable task")};
                if widgets::primary_button(ui,label,ph::POWER,!run).clicked() && !run {action=ModalAction::Confirm;}
            });
        });

    if action == ModalAction::None && modal.should_close() {
        action = ModalAction::Cancel;
    }

    match action {
        ModalAction::None => {}
        ModalAction::Cancel => state.cancel_toggle(),
        ModalAction::Confirm => state.confirm_toggle(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModalAction {
    None,
    Cancel,
    Confirm,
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

fn empty_state(ui: &mut Ui, tab: StartupTab) {
    let text = match tab {
        StartupTab::Run => crate::i18n::tr(
            "В доступных источниках нет записей автозагрузки.",
            "No startup entries in the readable sources.",
        ),
        StartupTab::Tasks => crate::i18n::tr(
            "В доступных папках нет записей планировщика.",
            "No task entries in the readable folders.",
        ),
        StartupTab::Services => crate::i18n::tr(
            "Нет доступных для просмотра записей служб.",
            "No readable service entries.",
        ),
    };

    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(ph::INFO)
                        .font(FontId::new(17.0, FontFamily::Proportional))
                        .color(TEXT_DIM),
                );
                ui.label(RichText::new(text).font(font(10.5)).color(TEXT_MUTED));
            });
        });
}

fn startup_row(ui: &mut Ui, entry: &StartupEntry, index: usize) -> bool {
    let command = if entry.command.is_empty() {
        "—"
    } else {
        entry.command.as_str()
    };
    toggle_row(
        ui,
        "startup",
        index,
        &entry.title,
        command,
        entry.enabled,
        entry.source.short_label(),
        false,
        false,
        entry_icon(entry),
        if entry.enabled {
            source_color(entry.source)
        } else {
            TEXT_DIM
        },
        &format!("{}\n{}", entry.source.label(), entry.command),
    )
}

fn task_row(ui: &mut Ui, entry: &TaskEntry, index: usize) -> bool {
    let command = if entry.command.is_empty() {
        entry.path.as_str()
    } else {
        entry.command.as_str()
    };
    toggle_row(
        ui,
        "tasks",
        index,
        &entry.title,
        command,
        entry.enabled,
        if entry.system {
            "Windows"
        } else {
            "Задача"
        },
        false,
        entry.can_toggle(),
        if entry.enabled {
            ph::CALENDAR_CHECK
        } else {
            ph::PROHIBIT
        },
        if entry.enabled { WARNING } else { TEXT_DIM },
        &format!("{}\n{}\n{}", entry.path, entry.status, entry.command),
    )
}

fn service_row(ui: &mut Ui, entry: &ServiceEntry, index: usize) -> bool {
    let command = format!("{} · {}", entry.status, entry.command);
    let manual_restore = !entry.enabled && !entry.managed;
    let source = if entry.enabled {
        entry.start_label.as_str()
    } else if manual_restore {
        "Вне ChipClean"
    } else {
        "Отключена"
    };
    toggle_row(
        ui,
        "services",
        index,
        &entry.title,
        &command,
        entry.enabled,
        source,
        manual_restore,
        entry.can_toggle(),
        if entry.enabled {
            ph::GEAR_SIX
        } else {
            ph::PROHIBIT
        },
        if entry.enabled {
            ACCENT
        } else if manual_restore {
            WARNING
        } else {
            TEXT_DIM
        },
        &format!(
            "{}\n{} · {}\n{}",
            entry.name, entry.status, entry.start_label, entry.command
        ),
    )
}

#[allow(clippy::too_many_arguments)]
fn toggle_row(
    ui: &mut Ui,
    id_salt: &str,
    index: usize,
    title: &str,
    command: &str,
    enabled: bool,
    source: &str,
    manual_restore: bool,
    can_toggle: bool,
    icon: &str,
    accent: Color32,
    tooltip: &str,
) -> bool {
    ui.push_id(("startup-toggle", id_salt, index), |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(icon).font(font(16.0)).color(accent));
            ui.label(RichText::new(title).font(font_semibold(12.0)).color(TEXT));
            widgets::badge(
                ui,
                source,
                if enabled || manual_restore {
                    accent
                } else {
                    TEXT_MUTED
                },
            );
        });
        ui.add(
            egui::Label::new(
                RichText::new(if command.is_empty() { "—" } else { command })
                    .font(FontId::new(11.0, FontFamily::Monospace))
                    .color(TEXT_DIM),
            )
            .wrap()
            .selectable(true),
        )
        .on_hover_text(tooltip);
        // A diagnostic-only row must not expose a mutation control.
        if !can_toggle {
            widgets::badge(
                ui,
                crate::i18n::tr("Только просмотр", "Read-only"),
                TEXT_MUTED,
            );
            ui.label(if enabled {
                crate::i18n::tr("Автозапуск включён", "Startup enabled")
            } else {
                crate::i18n::tr(
                    "Автозапуск выключен или недоступен",
                    "Startup disabled or unavailable",
                )
            });
            return false;
        }
        // Local checkbox only requests the same existing confirmation.
        let mut requested = enabled;
        let response = ui.checkbox(
            &mut requested,
            RichText::new(crate::i18n::tr("Автозапуск включён", "Startup enabled"))
                .font(font(11.5)),
        );
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::Checkbox,
                true,
                enabled,
                format!("{title}. {source}"),
            )
        });
        widgets::focus_ring(ui, &response, response.rect, 7);
        response.changed()
    })
    .inner
}

fn entry_icon(entry: &StartupEntry) -> &'static str {
    if !entry.enabled {
        return ph::PROHIBIT;
    }

    match &entry.kind {
        StartupEntryKind::Registry { .. } => ph::ROCKET_LAUNCH,
        StartupEntryKind::Folder { .. } => ph::FOLDER_SIMPLE,
        StartupEntryKind::Disabled(_) => ph::PROHIBIT,
    }
}

fn source_color(source: StartupSource) -> Color32 {
    match source {
        StartupSource::HkcuRun
        | StartupSource::HklmRun
        | StartupSource::HkcuRunOnce
        | StartupSource::HklmRunOnce => ACCENT,
        StartupSource::UserFolder | StartupSource::CommonFolder => WARNING,
    }
}

#[cfg(test)]
mod source_status_tests {
    use super::*;
    use crate::core::source_list::SourceList;

    #[test]
    fn unavailable_task_list_does_not_inherit_run_count_or_report_empty() {
        let mut state = StartupState::new();
        state.run = SourceList::Ready(vec![]);
        state.services = SourceList::Loading;
        state.tasks = SourceList::Failed("task-reader-denied-fixture".into());
        state.tab = StartupTab::Tasks;
        let empty =
            |s: &str| s.contains("No task entries") || s.contains("нет записей планировщика");
        let labels = crate::ui::painted_labels(|ui| {
            summary(ui, &mut state);
            list(ui, &mut state);
        });
        assert!(labels.contains("task-reader-denied-fixture"));
        assert!(!empty(&labels));
        assert_eq!(state.total_count(StartupTab::Tasks), None);
        assert_eq!(state.counts(StartupTab::Run), Some((0, 0)));
        assert_eq!(state.counts(StartupTab::Services), None);
        state.tasks = SourceList::Ready(vec![]);
        let labels = crate::ui::painted_labels(|ui| {
            summary(ui, &mut state);
            list(ui, &mut state);
        });
        assert!(empty(&labels));
        assert!(!labels.contains("task-reader-denied-fixture"));
    }
}
