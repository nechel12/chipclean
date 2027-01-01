use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Sense, Stroke, Ui,
    Vec2,
};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    config,
    core::{
        uninstall::{ProgramEntry, ProgramSource},
        uninstall_state::{ProgramSort, UninstallState},
    },
    theme::*,
    ui::{common, format, widgets},
};

pub fn show(ui: &mut Ui, state: &mut UninstallState) {
    state.ensure_loaded();
    common::page_header(ui, Page::Programs);

    info_card(ui);
    ui.add_space(14.0);
    summary(ui, state);
    if state.last_launched.is_some() {
        ui.add_space(10.0);
        follow_up_card(ui, state);
    }
    if state.tracked_results.is_some() {
        ui.add_space(10.0);
        tracked_results_card(ui, state);
    }
    ui.add_space(10.0);
    filter_bar(ui, state);
    ui.add_space(8.0);
    list(ui, state);

    if state.pending_uninstall.is_some() {
        confirmation_modal(ui.ctx(), state);
    }
}

fn info_card(ui: &mut Ui) {
    widgets::info_panel(
        ui,
        ph::PACKAGE,
        crate::i18n::tr("Штатные деинсталляторы", "Registered uninstallers"),
        crate::i18n::tr(
            "ChipClean запускает зарегистрированный деинсталлятор выбранной программы. Приложения Store/MSIX без такой записи здесь не отображаются.",
            "ChipClean launches the selected program's registered uninstaller. Store/MSIX apps without a registered uninstaller are not listed.",
        ),
        ACCENT,
        |ui| {
            widgets::badge(
                ui,
                crate::i18n::tr("Деинсталлятор", "Uninstaller"),
                TEXT_MUTED,
            );
        },
    );
}

fn summary(ui: &mut Ui, state: &mut UninstallState) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.vertical(|ui| {
                    let total = state.entries.len();
                    let shown = state.filtered_indices().len();
                    ui.label(
                        RichText::new(format!("Установлено {total} программ"))
                            .font(font_semibold(15.0))
                            .color(TEXT),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(format!(
                            "Показано {shown} · после деинсталляции нажмите «Обновить», затем проверьте следы"
                        ))
                        .font(font(10.5))
                        .color(TEXT_MUTED),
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

                ui.horizontal_wrapped(|ui| {
                    if widgets::secondary_button_icon(ui, "Обновить", ph::ARROW_CLOCKWISE).clicked()
                    {
                        state.refresh();
                    }
                    if state.is_loading() {
                        ui.add_space(6.0);
                        ui.spinner();
                    }
                });
            });
        });
}

fn follow_up_card(ui: &mut Ui, state: &mut UninstallState) {
    let Some(program) = state.last_launched.clone() else {
        return;
    };

    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, ACCENT))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(10), ACCENT_SOFT);
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    ph::FOOTPRINTS,
                    FontId::new(19.0, FontFamily::Proportional),
                    ACCENT,
                );

                ui.add_space(10.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Проверить следы после удаления?")
                            .font(font_semibold(12.5))
                            .color(TEXT),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(format!(
                            "Когда деинсталлятор «{program}» завершит работу, найдите оставшиеся папки и ярлыки в разделе «Следы» и отправьте их в карантин."
                        ))
                        .font(font(10.0))
                        .color(TEXT_MUTED),
                    );
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if state.tracked_before.is_some() {
                        if widgets::secondary_button_icon(
                            ui,
                            "Сравнить снимок",
                            ph::CAMERA,
                        )
                        .clicked()
                        {
                            state.finish_tracked();
                        }
                        ui.add_space(8.0);
                    }
                    if widgets::primary_button(ui, "Найти следы", ph::MAGNIFYING_GLASS, true)
                        .clicked()
                    {
                        state.request_traces_scan();
                    }
                });
            });
        });
}

fn tracked_results_card(ui: &mut Ui, state: &mut UninstallState) {
    let Some(results) = state.tracked_results.clone() else {
        return;
    };
    let count = results.len();

    Frame::new()
        .fill(Color32::from_rgb(52, 22, 26))
        .stroke(Stroke::new(1.0, ERROR))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(10), ERROR_SOFT);
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    ph::TREE_STRUCTURE,
                    FontId::new(19.0, FontFamily::Proportional),
                    ERROR,
                );

                ui.add_space(10.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(if count == 0 {
                            "Следы в реестре не найдены".to_owned()
                        } else {
                            format!("После удаления остались ключи: {count}")
                        })
                        .font(font_semibold(12.5))
                        .color(TEXT),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(
                            "Исчезнувшие из снимка ключи — вероятные следы программы. Удаление создаёт резервную запись в журнале операций.",
                        )
                        .font(font(9.5))
                        .color(TEXT_MUTED),
                    );
                });

                if count > 0 {
                    ui.with_layout(
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            if state.tracked_pending_clean {
                                if widgets::primary_button(ui, "Подтвердить удаление", ph::CHECK, true)
                                    .clicked()
                                {
                                    state.confirm_clean_traces();
                                }
                                ui.add_space(8.0);
                                if widgets::secondary_button(ui, "Отмена").clicked() {
                                    state.cancel_clean_traces();
                                }
                            } else if widgets::danger_button(
                                ui,
                                "Почистить следы",
                                true,
                            )
                            .clicked()
                            {
                                state.request_clean_traces();
                            }
                        },
                    );
                }
            });
        });
}

fn filter_bar(ui: &mut Ui, state: &mut UninstallState) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [320.0, 34.0],
            egui::TextEdit::singleline(&mut state.query)
                .hint_text("Поиск по названию или издателю"),
        );

        ui.add_space(8.0);
        egui::ComboBox::from_id_salt("programs-sort")
            .selected_text(state.sort.label())
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.sort, ProgramSort::Name, "По имени");
                ui.selectable_value(&mut state.sort, ProgramSort::Publisher, "По издателю");
                ui.selectable_value(&mut state.sort, ProgramSort::Size, "По размеру");
            });
    });
}

fn list(ui: &mut Ui, state: &mut UninstallState) {
    let indices = state.filtered_indices();

    if state.entries.is_empty() {
        empty_card(ui, "Программы не найдены.");
        return;
    }
    if indices.is_empty() {
        empty_card(ui, "По запросу ничего не найдено.");
        return;
    }

    let mut clicked = None;

    egui::ScrollArea::vertical()
        .id_salt("programs-list")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for index in indices {
                let entry = &state.entries[index];
                if program_row(ui, entry, index) {
                    clicked = Some(index);
                }
                ui.add_space(6.0);
            }
        });

    if let Some(index) = clicked {
        state.request_uninstall(index);
    }
}

fn program_row(ui: &mut Ui, entry: &ProgramEntry, index: usize) -> bool {
    ui.push_id(("program",index),|ui| {
        Frame::new().fill(SURFACE).corner_radius(CornerRadius::same(9)).inner_margin(Margin::same(12)).show(ui,|ui|{
            ui.set_min_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(&entry.display_name).font(font_semibold(12.0)).color(TEXT)).wrap().selectable(true)).on_hover_text(&entry.key_display);
            let mut details=Vec::new();
            if !entry.version.trim().is_empty(){details.push(format!("v{}",entry.version.trim()));}
            details.push(entry.publisher.clone());
            if entry.size_kb>0{details.push(format::bytes(u64::from(entry.size_kb)*1024));}
            details.push(entry.source.label().to_owned());
            ui.add(egui::Label::new(RichText::new(details.join(" · ")).font(font(11.0)).color(TEXT_MUTED)).wrap());
            ui.horizontal_wrapped(|ui|{
                if let Some(location)=entry.install_location.as_ref().filter(|path|path.is_dir()){
                    if widgets::secondary_button_icon(ui,crate::i18n::tr("Открыть папку","Open install folder"),ph::FOLDER_OPEN).clicked()&&let Err(err)=config::open_dir(location){
                        tracing::warn!(%err,path=%location.display(),"failed to open install location");
                    }
                }
                let enabled=entry.command.is_some();
                widgets::danger_button(ui,if enabled{crate::i18n::tr("Запустить деинсталлятор","Run uninstaller")}else{crate::i18n::tr("Недоступно","Unavailable")},enabled).on_hover_text(if enabled{entry.command_display.as_str()}else{crate::i18n::tr("Штатный деинсталлятор не найден","Registered uninstaller unavailable")}).clicked()&&enabled
            }).inner
        }).inner
    }).inner
}

fn empty_card(ui: &mut Ui, text: &str) {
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

fn confirmation_modal(ctx: &egui::Context, state: &mut UninstallState) {
    let Some(index) = state.pending_uninstall else {
        return;
    };
    let Some(entry) = state.entries.get(index).cloned() else {
        state.cancel_uninstall();
        return;
    };

    let mut action = Action::None;

    let modal = egui::Modal::new(egui::Id::new("program-uninstall-confirm")).show(
        ctx,
        |ui| {
            ui.set_min_width(560.0);
            ui.set_max_width(640.0);

            modal_header(
                ui,
                ph::PACKAGE,
                "Запустить деинсталлятор?",
                "Будет запущен официальный деинсталлятор программы.",
                ACCENT,
            );

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                modal_stat(ui, "Программа", &entry.display_name, TEXT);
                ui.add_space(24.0);
                modal_stat(
                    ui,
                    "Размер",
                    &format::bytes(u64::from(entry.size_kb) * 1024),
                    TEXT,
                );
            });

            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "{} · {} · {}",
                    entry.publisher,
                    entry.version,
                    entry.source.label()
                ))
                .font(font(9.5))
                .color(TEXT_MUTED),
            );

            ui.add_space(12.0);
            Frame::new()
                .fill(SURFACE_2)
                .corner_radius(CornerRadius::same(9))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new("Команда")
                            .font(font(9.0))
                            .color(TEXT_DIM),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(&entry.command_display)
                                .font(FontId::new(11.0, FontFamily::Monospace))
                                .color(TEXT_MUTED),
                        )
                        .wrap().selectable(true),
                    )
                    .on_hover_text(&entry.command_display);
                    if ui.button(crate::i18n::tr("Копировать команду", "Copy command")).clicked() { ui.ctx().copy_text(entry.command_display.clone()); }
                });

            ui.add_space(10.0);
            ui.label(
                RichText::new(
                    "ChipClean не удаляет файлы и ключи программы напрямую. Дальнейшие действия выполняет сам деинсталлятор; после завершения нажмите «Обновить» и проверьте оставшиеся следы.",
                )
                .font(font(10.0))
                .color(TEXT_MUTED),
            );

            if entry.source == ProgramSource::CurrentUser {
                ui.add_space(8.0);
                widgets::inline_hint(
                    ui,
                    ph::SHIELD_CHECK,
                    "Пользовательский деинсталлятор будет запущен с обычными правами (без elevation).",
                    TEXT_DIM,
                );
            }
            if entry.quiet {
                ui.add_space(8.0);
                warning_box(
                    ui,
                    WARNING,
                    "Будет использован тихий деинсталлятор. Он может работать без окон и дополнительных подтверждений.",
                );
            }

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut state.snapshot_requested,
                    "Сделать снимок реестра до удаления (для поиска следов)",
                );
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.with_layout(
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if widgets::primary_button(
                            ui,
                            "Запустить",
                            ph::ROCKET_LAUNCH,
                            entry.command.is_some(),
                        )
                        .clicked()
                            && entry.command.is_some()
                        {
                            action = Action::Start;
                        }
                        ui.add_space(8.0);
                        if widgets::secondary_button(ui, "Отмена").clicked() {
                            action = Action::Cancel;
                        }
                    },
                );
            });
        },
    );

    if action == Action::None && modal.should_close() {
        state.cancel_uninstall();
        return;
    }

    match action {
        Action::None => {}
        Action::Cancel => state.cancel_uninstall(),
        Action::Start => state.confirm_uninstall(),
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
        ui.label(RichText::new(value).font(font_semibold(14.0)).color(color));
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
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(ph::WARNING)
                        .font(FontId::new(13.0, FontFamily::Proportional))
                        .color(color),
                );
                ui.label(RichText::new(text).font(font(9.5)).color(color));
            });
        });
}
