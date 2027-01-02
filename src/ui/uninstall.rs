use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Sense, Stroke, Ui,
    Vec2,
};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    core::{
        uninstall::ProgramEntry,
        uninstall_state::{ProgramSort, UninstallState},
    },
    theme::*,
    ui::{common, format, widgets},
};

pub fn show(ui: &mut Ui, state: &mut UninstallState) {
    let was_open = state.pending_uninstall.is_some();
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

    if widgets::modal_ready(
        ui.ctx(),
        "uninstall",
        was_open,
        state.pending_uninstall.is_some(),
    ) {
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
                    if let Some(rows) = state.source.rows() {
                        ui.label(
                            RichText::new(crate::trf!(
                                "Прочитано записей программ: {}",
                                "Program registrations read: {}",
                                rows.len()
                            ))
                            .font(font_semibold(15.0))
                            .color(TEXT),
                        );
                        ui.label(
                            RichText::new(crate::trf!(
                                "Показано по фильтру: {}",
                                "Shown by filter: {}",
                                state.filtered_indices().len()
                            ))
                            .font(font(10.5))
                            .color(TEXT_MUTED),
                        );
                    } else if let Some(status) = state.source.unavailable_message() {
                        ui.label(RichText::new(status).font(font_semibold(13.0)).color(
                            if state.source.failed() {
                                WARNING
                            } else {
                                TEXT_MUTED
                            },
                        ));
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
                            "После завершения деинсталлятора «{program}» можно выполнить общий диагностический поиск. Результаты не привязаны к выбранной программе."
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
                            "Исчезнувшие ключи не обнаружены".to_owned()
                        } else {
                            format!("Подтверждённо исчезнувшие ключи: {count}")
                        })
                        .font(font_semibold(12.5))
                        .color(TEXT),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(
                            "Сравнение двух наблюдений не доказывает принадлежность ключей программе. Отсутствующие ключи нельзя очистить повторно; снимок предназначен только для диагностики.",
                        )
                        .font(font(9.5))
                        .color(TEXT_MUTED),
                    );
                });

            });
            if count > 0 {
                egui::ScrollArea::vertical().id_salt("tracked-registry-diagnostics").max_height(130.0).show(ui, |ui| {
                    for entry in &results {
                        ui.label(entry.display());
                    }
                });
            }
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
    let Some(rows) = state.source.rows() else {
        return;
    };
    let indices = state.filtered_indices();

    if rows.is_empty() {
        empty_card(
            ui,
            crate::i18n::tr(
                "В доступных записях программ нет.",
                "No programs in the readable registrations.",
            ),
        );
        return;
    }
    if indices.is_empty() {
        empty_card(
            ui,
            crate::i18n::tr(
                "По запросу ничего не найдено.",
                "No programs match this filter.",
            ),
        );
        return;
    }

    let mut clicked = None;

    egui::ScrollArea::vertical()
        .id_salt("programs-list")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for index in indices {
                let entry = &rows[index];
                let action = program_row(ui, entry, index);
                if action != ProgramRowAction::None {
                    clicked = Some((index, action));
                }
                ui.add_space(6.0);
            }
        });

    if let Some((index, action)) = clicked {
        match action {
            ProgramRowAction::Uninstall => state.request_uninstall(index),
            ProgramRowAction::OpenFolder => state.open_install_folder(index),
            ProgramRowAction::None => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProgramRowAction {
    None,
    Uninstall,
    OpenFolder,
}

fn program_row(ui: &mut Ui, entry: &ProgramEntry, index: usize) -> ProgramRowAction {
    ui.push_id(("program", index), |ui| {
        Frame::new()
            .fill(SURFACE)
            .corner_radius(CornerRadius::same(9))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.add(
                    egui::Label::new(
                        RichText::new(&entry.display_name)
                            .font(font_semibold(12.0))
                            .color(TEXT),
                    )
                    .wrap()
                    .selectable(true),
                )
                .on_hover_text(&entry.key_display);
                let mut details = Vec::new();
                if !entry.version.trim().is_empty() {
                    details.push(format!("v{}", entry.version.trim()));
                }
                details.push(entry.publisher.clone());
                if entry.size_kb > 0 {
                    details.push(format::bytes(u64::from(entry.size_kb) * 1024));
                }
                details.push(entry.source.label().to_owned());
                ui.add(
                    egui::Label::new(
                        RichText::new(details.join(" · "))
                            .font(font(11.0))
                            .color(TEXT_MUTED),
                    )
                    .wrap(),
                );
                if entry.command.is_none() {
                    ui.add(
                        egui::Label::new(
                            RichText::new(crate::i18n::tr(
                                "Для удаления используйте раздел «Приложения» в параметрах Windows.",
                                "To uninstall, use Apps in Windows Settings.",
                            )).font(font(10.5)).color(WARNING)
                        ).wrap()
                    );
                }
                ui.horizontal_wrapped(|ui| {
                    let mut action = ProgramRowAction::None;
                    // The state performs the guarded local-folder lookup only on
                    // explicit request, not while rendering a table row.
                    if entry.install_location.is_some()
                        && widgets::secondary_button_icon(
                            ui,
                            crate::i18n::tr("Открыть папку", "Open install folder"),
                            ph::FOLDER_OPEN,
                        )
                        .clicked()
                    {
                        action = ProgramRowAction::OpenFolder;
                    }
                    let enabled = entry.command.is_some();
                    if widgets::danger_button(
                        ui,
                        if enabled {
                            crate::i18n::tr("Запустить деинсталлятор", "Run uninstaller")
                        } else {
                            crate::i18n::tr("Недоступно", "Unavailable")
                        },
                        enabled,
                    )
                    .on_hover_text(if enabled {
                        entry.command_display.as_str()
                    } else {
                        crate::i18n::tr(
                            "Штатный деинсталлятор не подтверждён. Используйте параметры Windows.",
                            "Registered uninstaller unavailable or unverified. Use Windows Settings.",
                        )
                    })
                    .clicked()
                        && enabled
                    {
                        action = ProgramRowAction::Uninstall;
                    }
                    action
                })
                .inner
            })
            .inner
    })
    .inner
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
    let Some(prepared) = state.pending_uninstall.clone() else {
        return;
    };
    let entry = &prepared.entry;

    let mut action = Action::None;

    let modal = egui::Modal::new(egui::Id::new("program-uninstall-confirm")).show(
        ctx,
        |ui| {
            ui.set_width((ctx.content_rect().width() - 70.0).clamp(240.0, 640.0));
            // Names, publisher strings and launch commands are supplied by
            // installed software and can be arbitrarily long. Keep the
            // confirmation footer outside a bounded, scrollable content area.
            modal_header(ui, ph::PACKAGE,
                crate::i18n::tr("Запустить деинсталлятор?", "Run the uninstaller?"),
                crate::i18n::tr("Будет запущена проверенная локальная команда из записи Windows. Подпись издателя не подтверждается.", "The verified local command from the Windows entry will run. The publisher signature is not verified."), ACCENT);
            ui.add_space(8.0);
            egui::ScrollArea::vertical()
                .id_salt("uninstall-confirm-body")
                .max_height((ctx.content_rect().height() - 230.0).clamp(120.0, 400.0))
                .auto_shrink([false,true])
                .show(ui, |ui| {
                    modal_stat(ui, crate::i18n::tr("Программа", "Program"), &entry.display_name, TEXT);
                    modal_stat(ui, crate::i18n::tr("Размер", "Size"), &if entry.size_kb==0 {crate::i18n::tr("Не указан", "Not reported").to_owned()}else{format::bytes(u64::from(entry.size_kb)*1024)}, TEXT);
                    ui.add(egui::Label::new(RichText::new(format!("{} · {} · {}",entry.publisher,entry.version,entry.source.label())).font(font(11.0)).color(TEXT_MUTED)).wrap().selectable(true));
                    ui.add_space(8.0);
                    Frame::new().fill(SURFACE_2).corner_radius(CornerRadius::same(9)).inner_margin(Margin::same(10)).show(ui, |ui| {
                        ui.label(RichText::new(crate::i18n::tr("Команда", "Command")).font(font(11.0)).color(TEXT_DIM));
                        egui::ScrollArea::vertical().id_salt("uninstall-confirm-command").max_height((ctx.content_rect().height()*0.22).clamp(70.0,150.0)).auto_shrink([false,true]).show(ui,|ui| {
                            ui.add(egui::Label::new(RichText::new(&prepared.command_line).font(FontId::new(11.0,FontFamily::Monospace)).color(TEXT_MUTED)).wrap().selectable(true));
                        });

                    });
                    ui.add_space(8.0);
                    ui.add(egui::Label::new(crate::i18n::tr(
                        "ChipClean не удаляет файлы и ключи программы напрямую. Дальнейшие действия выполняет деинсталлятор; после завершения обновите список и проверьте оставшиеся следы.",
                        "ChipClean does not directly delete the program's files or keys. The uninstaller performs the remaining actions; refresh the list and review possible leftovers when it finishes.",
                    )).wrap());
                    widgets::inline_hint(ui, ph::SHIELD_CHECK, crate::i18n::tr("Деинсталлятор запустится с обычными правами текущего пользователя. Если потребуется UAC, воспользуйтесь штатными настройками Windows.", "The uninstaller runs with the current user's ordinary privileges. If elevation is required, use Windows Settings."), TEXT_DIM);
                    if entry.quiet { warning_box(ui,WARNING,crate::i18n::tr("Будет использован тихий деинсталлятор. Он может работать без окон и дополнительных подтверждений.","The quiet uninstaller may run without windows or additional confirmation.")); }
                    ui.checkbox(&mut state.snapshot_requested,crate::i18n::tr("Сделать снимок реестра до удаления (для поиска следов)","Take a registry snapshot before uninstalling (to check leftovers)"));
                });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if widgets::secondary_button(ui,crate::i18n::tr("Отмена", "Cancel")).clicked(){action=Action::Cancel;}
                if widgets::secondary_button(ui,crate::i18n::tr("Копировать команду", "Copy command")).clicked(){ui.ctx().copy_text(prepared.command_line.clone());}
                if widgets::primary_button(ui,crate::i18n::tr("Запустить", "Launch"),ph::ROCKET_LAUNCH,entry.command.is_some()).clicked() && entry.command.is_some(){action=Action::Start;}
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
        ui.add(
            egui::Label::new(RichText::new(value).font(font_semibold(14.0)).color(color))
                .wrap()
                .selectable(true),
        );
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

#[cfg(test)]
mod dialog_layout_tests {
    use super::*;

    fn visible_label(
        output: &egui::FullOutput,
        labels: &[&str],
        screen: egui::Rect,
    ) -> Option<egui::Pos2> {
        fn visit(
            shape: &egui::epaint::Shape,
            clip: egui::Rect,
            labels: &[&str],
            result: &mut Option<egui::Pos2>,
        ) {
            match shape {
                egui::epaint::Shape::Vec(children) => {
                    for child in children {
                        visit(child, clip, labels, result);
                    }
                }
                egui::epaint::Shape::Text(text) => {
                    let rect = text.visual_bounding_rect();
                    if labels
                        .iter()
                        .any(|label| text.galley.job.text.trim().ends_with(label))
                        && clip.contains_rect(rect)
                    {
                        *result = Some(rect.center());
                    }
                }
                _ => {}
            }
        }
        let mut result = None;
        for item in &output.shapes {
            visit(
                &item.shape,
                item.clip_rect.intersect(screen),
                labels,
                &mut result,
            );
        }
        result
    }

    #[test]
    fn blocked_row_displays_windows_settings_guidance_without_an_uninstall_action() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts
            .families
            .insert(egui::FontFamily::Name("semibold".into()), proportional);
        ctx.set_fonts(fonts);
        let entry = ProgramEntry {
            display_name: "Synthetic rejected registration".into(),
            version: "1".into(),
            publisher: "Fixture".into(),
            size_kb: 0,
            source: crate::core::uninstall::ProgramSource::CurrentUser,
            install_location: None,
            command: None,
            command_display: "Unavailable".into(),
            quiet: false,
            key_display: "HKCU\\Fixture".into(),
            registration: None,
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 660.0));
        let mut output = None;
        for i in 0..3 {
            output = Some(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(f64::from(i) * 0.1),
                    ..Default::default()
                },
                |ui| {
                    assert!(matches!(program_row(ui, &entry, 0), ProgramRowAction::None));
                },
            ));
            if i != 2 {
                output.take().unwrap().drop_without_applying_deltas();
            }
        }
        let output = output.unwrap();
        assert!(
            visible_label(
                &output,
                &["в параметрах Windows.", "in Windows Settings."],
                screen
            )
            .is_some()
        );
        assert!(visible_label(&output, &["Недоступно", "Unavailable"], screen).is_some());
        output.drop_without_applying_deltas();
    }
    #[test]
    fn extreme_command_and_metadata_keep_footer_visible_and_copy_exact_command() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts
            .families
            .insert(egui::FontFamily::Name("semibold".into()), proportional);
        ctx.set_fonts(fonts);
        let mut state = UninstallState::new();
        let command = format!(
            "X:\\Fixture\\uninstall.exe {} --distinct-final-suffix",
            "argument-with-long-path ".repeat(340)
        );
        let entry = ProgramEntry {
            display_name: "Long program name ".repeat(100),
            version: "1.2.3".into(),
            publisher: "Long publisher ".repeat(100),
            size_kb: 32,
            source: crate::core::uninstall::ProgramSource::CurrentUser,
            install_location: None,
            command: None,
            command_display: "Intentionally different display string".to_owned(),
            quiet: true,
            key_display: "HKCU\\Fixture".into(),
            registration: None,
        };
        state.pending_uninstall = Some(crate::core::uninstall::PreparedUninstall::fixture(
            entry,
            command.clone(),
        ));
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 660.0));
        let mut time = 0.0;
        let mut frame = |state: &mut UninstallState, events: Vec<egui::Event>| {
            time += 0.1;
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |_| confirmation_modal(&ctx, state),
            )
        };
        for _ in 0..5 {
            frame(&mut state, vec![]).drop_without_applying_deltas();
        }
        let output = frame(&mut state, vec![]);
        assert!(visible_label(&output, &["Отмена", "Cancel"], screen).is_some());
        assert!(visible_label(&output, &["Запустить", "Launch"], screen).is_some());
        let copy = visible_label(&output, &["Копировать команду", "Copy command"], screen)
            .expect("fixed copy footer");
        output.drop_without_applying_deltas();
        let mut copied = false;
        for pressed in [true, false] {
            let output = frame(
                &mut state,
                vec![
                    egui::Event::PointerMoved(copy),
                    egui::Event::PointerButton {
                        pos: copy,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            copied |= output
                .platform_output
                .commands
                .iter()
                .any(|c| matches!(c,egui::OutputCommand::CopyText(text) if text==&command));
            output.drop_without_applying_deltas();
        }
        assert!(copied, "copy returns the complete, untruncated command");
        assert_eq!(
            state
                .pending_uninstall
                .as_ref()
                .map(|plan| plan.command_line.as_str()),
            Some(command.as_str())
        );
        assert!(state.last_launched.is_none());
    }
}

#[cfg(test)]
mod source_status_tests {
    use super::*;
    use crate::core::{
        source_list::SourceList,
        uninstall::{PreparedUninstall, ProgramSource},
    };
    #[test]
    fn filter_miss_is_not_a_failed_source_and_stale_review_cannot_launch() {
        let visible = ProgramEntry {
            display_name: "Fixture App".into(),
            publisher: "Fixture Author".into(),
            version: "1".into(),
            size_kb: 0,
            source: ProgramSource::CurrentUser,
            command: None,
            command_display: String::new(),
            quiet: false,
            key_display: "mock".into(),
            install_location: None,
            registration: None,
        };
        let mut state = UninstallState::new();
        state.source = SourceList::Ready(vec![visible.clone()]);
        state.query = "absent-publisher".into();
        let miss = |s: &str| {
            s.contains("No programs match this filter")
                || s.contains("По запросу ничего не найдено")
        };
        let labels = crate::ui::painted_labels(|ui| {
            summary(ui, &mut state);
            list(ui, &mut state);
        });
        assert!(miss(&labels));
        state.source = SourceList::Failed("program-reader-denied-fixture".into());
        let labels = crate::ui::painted_labels(|ui| {
            summary(ui, &mut state);
            list(ui, &mut state);
        });
        assert!(labels.contains("program-reader-denied-fixture"));
        assert!(!miss(&labels) && !labels.contains("Fixture App"));
        state.request_uninstall(0);
        assert!(state.pending_uninstall.is_none());
        state.pending_uninstall = Some(PreparedUninstall::fixture(
            visible,
            "unrunnable fixture".into(),
        ));
        state.confirm_uninstall();
        assert!(state.pending_uninstall.is_none() && state.last_launched.is_none());
        assert!(
            state.message.as_ref().is_some_and(|msg| msg.is_error
                && (msg.text.contains("Список программ изменился")
                    || msg.text.contains("The program list changed"))),
            "stale-source guard must reject before calling the launcher or capturing a snapshot"
        );
    }
}
