use egui::{
    Align2, CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Sense, Stroke, Ui, Vec2,
};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    config,
    core::{
        registry_editor::{
            self, EditorHive, REG_BINARY, REG_DWORD, REG_MULTI_SZ, REG_QWORD, RegistryView,
            join_path,
        },
        registry_editor_state::{EditorDialog, EditorState, ValueMode, value_types},
    },
    theme::*,
    ui::{common, format, widgets},
};

pub fn show(ui: &mut Ui, state: &mut EditorState) {
    let was_open = state.dialog.is_some();
    state.ensure_loaded();
    common::page_header(ui, Page::RegistryEditor);

    info_card(ui);
    ui.add_space(12.0);
    toolbar(ui, state);
    ui.add_space(12.0);

    let height = ui.available_height().max(300.0);
    ui.horizontal_top(|ui| {
        let left_width = 330.0_f32.min(ui.available_width() * 0.38);
        ui.allocate_ui_with_layout(
            Vec2::new(left_width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| tree_card(ui, state, height),
        );
        ui.add_space(10.0);
        let right_width = ui.available_width();
        ui.allocate_ui_with_layout(
            Vec2::new(right_width, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| values_card(ui, state, height),
        );
    });

    search_window(ui.ctx(), state);
    replace_window(ui.ctx(), state);
    if widgets::modal_ready(
        ui.ctx(),
        "registry_editor",
        was_open,
        state.dialog.is_some(),
    ) {
        dialog_window(ui.ctx(), state);
    }
}

fn info_card(ui: &mut Ui) {
    widgets::info_panel(
        ui,
        ph::WARNING,
        crate::i18n::tr("Редактор реестра", "Registry editor"),
        crate::i18n::tr(
            "Изменения могут повлиять на систему и приложения. Перед записью проверьте раздел, тип значения и резервную копию.",
            "Changes can affect Windows and applications. Check the key, value type and backup before applying changes.",
        ),
        WARNING,
        |ui| {
            widgets::badge(ui, crate::i18n::tr("Для опытных", "Advanced"), WARNING);
        },
    );
}

fn toolbar(ui: &mut Ui, state: &mut EditorState) {
    let mut new_hive = None;
    let mut new_view = None;
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("registry-editor-hive")
                    .selected_text(state.hive.label())
                    .width(190.0)
                    .show_ui(ui, |ui| {
                        for hive in [
                            EditorHive::Hkcu,
                            EditorHive::Hklm,
                            EditorHive::Hkcr,
                            EditorHive::Hku,
                            EditorHive::Hkcc,
                        ] {
                            if ui
                                .selectable_label(state.hive == hive, hive.label())
                                .clicked()
                            {
                                new_hive = Some(hive);
                            }
                        }
                    });
                ui.add_space(8.0);
                egui::ComboBox::from_id_salt("registry-editor-view")
                    .selected_text(match state.view {
                        RegistryView::Native => "Авто",
                        RegistryView::Wow32 => "32-bit",
                        RegistryView::Wow64 => "64-bit",
                    })
                    .width(80.0)
                    .show_ui(ui, |ui| {
                        for view in [
                            RegistryView::Native,
                            RegistryView::Wow32,
                            RegistryView::Wow64,
                        ] {
                            if ui
                                .selectable_label(state.view == view, view.label())
                                .clicked()
                            {
                                new_view = Some(view);
                            }
                        }
                    });
                ui.add_space(8.0);
                ui.label(
                    RichText::new(registry_editor::full_path(state.hive, &state.selected))
                        .font(FontId::new(9.5, FontFamily::Monospace))
                        .color(TEXT_MUTED),
                );
            });

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                let search = ui.add(
                    egui::TextEdit::singleline(&mut state.search_query)
                        .hint_text("Поиск по разделам и значениям")
                        .desired_width(260.0),
                );
                let submit_search =
                    search.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if widgets::secondary_button_icon(ui, "Найти", ph::MAGNIFYING_GLASS).clicked()
                    || submit_search
                {
                    state.search();
                }
                if state.is_searching() {
                    ui.add_space(6.0);
                    ui.spinner();
                    ui.label(RichText::new("Поиск…").font(font(9.0)).color(TEXT_MUTED));
                }
            });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if widgets::secondary_button_icon(ui, "Обновить", ph::ARROW_CLOCKWISE).clicked()
                {
                    state.refresh();
                }
                if widgets::secondary_button(ui, "Открыть бэкапы").clicked()
                    && let Err(err) = config::open_dir(&config::backups_dir())
                {
                    tracing::warn!(%err, "failed to open backups");
                }
                ui.add_space(8.0);
                ui.add_enabled_ui(!state.is_importing(), |ui| {
                    if widgets::secondary_button_icon(ui, "Импорт .reg", ph::FILE_ARROW_DOWN)
                        .clicked()
                    {
                        state.open_import_dialog();
                    }
                });
                ui.add_enabled_ui(!state.is_busy(), |ui| {
                    if widgets::secondary_button_icon(ui, "Экспорт…", ph::FILE_ARROW_UP).clicked()
                    {
                        state.export_selected();
                    }
                });
                if widgets::secondary_button_icon(ui, "Заменить…", ph::SWAP).clicked() {
                    state.open_replace();
                }
                if widgets::secondary_button_icon(
                    ui,
                    if state.is_monitoring() {
                        "Стоп монитор"
                    } else {
                        "Монитор"
                    },
                    ph::EYE,
                )
                .clicked()
                {
                    state.toggle_monitor();
                }
                if widgets::secondary_button_icon(ui, "Права…", ph::SHIELD_CHECK).clicked() {
                    state.open_acl();
                }
                if state.is_importing() {
                    ui.add_space(6.0);
                    ui.spinner();
                    ui.label(RichText::new("Импорт…").font(font(9.0)).color(TEXT_MUTED));
                }
                if state.is_exporting() {
                    ui.add_space(6.0);
                    ui.spinner();
                    ui.label(RichText::new("Экспорт…").font(font(9.0)).color(TEXT_MUTED));
                }
            });

            if let Some(message) = &state.message {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(&message.text)
                        .font(font(9.0))
                        .color(if message.is_error { ACCENT } else { SUCCESS }),
                );
            }
        });

    if let Some(hive) = new_hive {
        state.set_hive(hive);
    }
    if let Some(view) = new_view {
        state.set_view(view);
    }
}

fn tree_card(ui: &mut Ui, state: &mut EditorState, height: f32) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_min_height(height - 22.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Разделы")
                        .font(font_semibold(12.0))
                        .color(TEXT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(state.hive.short())
                            .font(FontId::new(9.0, FontFamily::Monospace))
                            .color(TEXT_DIM),
                    );
                });
            });
            ui.add_space(6.0);
            widgets::line(ui);
            ui.add_space(4.0);

            egui::ScrollArea::both()
                .id_salt("registry-editor-tree")
                .auto_shrink([false, false])
                .max_height(height - 74.0)
                .show(ui, |ui| {
                    tree_node(ui, state, String::new(), state.hive.short().to_owned(), 0);
                });
        });
}

fn tree_node(ui: &mut Ui, state: &mut EditorState, path: String, name: String, depth: usize) {
    let expanded = state.is_expanded(&path);
    let has_children = state
        .children
        .get(&path)
        .map(|children| !children.is_empty())
        .unwrap_or(true);
    let selected = state.selected == path;
    let (toggle, choose) = ui
        .push_id(&path, |ui| {
            ui.spacing_mut().interact_size.y = 25.0;
            ui.spacing_mut().button_padding = egui::vec2(4.0, 3.0);
            ui.horizontal(|ui| {
                let indent = (depth as f32 * 12.0).min((ui.available_width() - 112.0).max(0.0));
                ui.add_space(indent);
                let arrow = ui.add_enabled(
                    has_children,
                    egui::Button::new(if expanded {
                        ph::CARET_DOWN
                    } else {
                        ph::CARET_RIGHT
                    })
                    .min_size(egui::vec2(22.0, 24.0))
                    .frame_when_inactive(false),
                );
                let arrow_label = crate::trf!(
                    "{}: {}",
                    "{}: {}",
                    if expanded {
                        crate::i18n::tr("Свернуть", "Collapse")
                    } else {
                        crate::i18n::tr("Развернуть", "Expand")
                    },
                    name
                );
                arrow.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        has_children,
                        arrow_label.as_str(),
                    )
                });
                if has_children {
                    widgets::focus_ring(ui, &arrow, arrow.rect, 4);
                }
                let response = ui
                    .add(
                        egui::Button::selectable(
                            selected,
                            RichText::new(format!("{}  {}", ph::FOLDER_SIMPLE, name))
                                .font(font(11.0)),
                        )
                        .truncate(),
                    )
                    .on_hover_text(registry_editor::full_path(state.hive, &path));
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::SelectableLabel,
                        true,
                        selected,
                        name.clone(),
                    )
                });
                widgets::focus_ring(ui, &response, response.rect, 6);
                (arrow.clicked(), response.clicked())
            })
            .inner
        })
        .inner;
    if toggle {
        if expanded {
            state.collapse(&path);
        } else {
            state.expand(path.clone());
        }
        return;
    }
    if choose {
        state.select(path.clone());
    }
    if expanded {
        let children = state.children.get(&path).cloned().unwrap_or_default();
        for child in children {
            tree_node(ui, state, join_path(&path, &child), child, depth + 1);
        }
    }
}

fn values_card(ui: &mut Ui, state: &mut EditorState, height: f32) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_height(height - 24.0);
            let full_path = registry_editor::full_path(state.hive, &state.selected);
            ui.add(
                egui::Label::new(
                    RichText::new(full_path)
                        .font(FontId::new(11.0, FontFamily::Monospace))
                        .color(TEXT),
                )
                .wrap()
                .selectable(true),
            );
            let selected_name = state
                .selected_value
                .as_deref()
                .map(|name| {
                    if name.is_empty() {
                        crate::i18n::tr("(По умолчанию)", "(Default)")
                    } else {
                        name
                    }
                })
                .unwrap_or(crate::i18n::tr("значение не выбрано", "no value selected"));
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "{} · {}",
                        format::records(state.values.len() as u64),
                        selected_name
                    ))
                    .font(font(11.0))
                    .color(TEXT_MUTED),
                )
                .wrap(),
            );
            ui.horizontal_wrapped(|ui| {
                if small_button(
                    ui,
                    crate::i18n::tr("Создать раздел", "New key"),
                    ph::FOLDER_PLUS,
                    true,
                )
                .clicked()
                {
                    state.open_create_key();
                }
                if small_button(
                    ui,
                    crate::i18n::tr("Создать значение", "New value"),
                    ph::PLUS,
                    true,
                )
                .clicked()
                {
                    state.open_new_value();
                }
                if small_button(
                    ui,
                    crate::i18n::tr("Сведения о разделе", "Key details"),
                    ph::INFO,
                    !state.selected.is_empty(),
                )
                .clicked()
                {
                    state.open_delete_key();
                }
            });

            ui.add_space(7.0);
            widgets::line(ui);
            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| {
                if small_button(
                    ui,
                    crate::i18n::tr("Изменить", "Edit"),
                    ph::PENCIL_SIMPLE,
                    state.selected_value.is_some(),
                )
                .clicked()
                    && let Some(name) = state.selected_value.clone()
                {
                    state.open_edit_value(name);
                }
                if small_button(
                    ui,
                    crate::i18n::tr("Удалить значение", "Delete value"),
                    ph::TRASH,
                    state.selected_value.is_some(),
                )
                .clicked()
                    && let Some(name) = state.selected_value.clone()
                {
                    state.open_delete_value(name);
                }
            });

            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt("registry-editor-values")
                .auto_shrink([false, false])
                .max_height(ui.available_height().max(48.0))
                .show(ui, |ui| {
                    if state.values.is_empty() {
                        ui.label(
                            RichText::new(crate::i18n::tr(
                                "В этом разделе нет значений.",
                                "No values in this key.",
                            ))
                            .font(font(10.0))
                            .color(TEXT_DIM),
                        );
                    }
                    let mut action = ValueAction::None;
                    for row in &state.values {
                        let response =
                            value_row(ui, row, state.selected_value.as_deref() == Some(&row.name));
                        if response.double_clicked() {
                            action = ValueAction::Edit(row.name.clone());
                        } else if response.clicked() {
                            action = ValueAction::Select(row.name.clone());
                        }
                    }
                    match action {
                        ValueAction::None => {}
                        ValueAction::Select(name) => state.select_value(name),
                        ValueAction::Edit(name) => state.open_edit_value(name),
                    }
                });
        });
}

enum ValueAction {
    None,
    Select(String),
    Edit(String),
}

fn value_row(ui: &mut Ui, row: &registry_editor::RegValueRow, selected: bool) -> egui::Response {
    let name = if row.name.is_empty() {
        crate::i18n::tr("(По умолчанию)", "(Default)")
    } else {
        &row.name
    };
    let type_and_size = crate::trf!(
        "{} · {} байт",
        "{} · {} bytes",
        registry_editor::type_label(row.ty),
        row.size
    );
    let preview = shorten(&row.preview, 100);
    // Name, type and preview flow on separate wrapped lines. There is only
    // one selection/edit hit target for this value; no painter text competes
    // for the same horizontal coordinates.
    let response = ui
        .push_id(&row.name, |ui| {
            ui.add(
                egui::Button::selectable(
                    selected,
                    RichText::new(format!("{name}\n{type_and_size}\n{preview}"))
                        .font(font(11.0))
                        .color(if selected { TEXT } else { TEXT_MUTED }),
                )
                .wrap()
                .min_size(egui::vec2(ui.available_width(), 42.0)),
            )
        })
        .inner
        .on_hover_text(format!("{name}\n{type_and_size}\n{}", row.preview));
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            true,
            selected,
            format!(
                "{name} · {} · {}",
                registry_editor::type_label(row.ty),
                row.preview
            ),
        )
    });
    widgets::focus_ring(ui, &response, response.rect, 6);
    response
}

fn search_window(ctx: &egui::Context, state: &mut EditorState) {
    if !state.search_open {
        return;
    }
    let mut open = true;
    let mut selected = None;
    egui::Window::new("Результаты поиска")
        .id(egui::Id::new("registry-search-results"))
        .open(&mut open)
        .default_width(820.0)
        .max_height(520.0)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.label(
                RichText::new(format!("Найдено: {}", state.search_hits.len()))
                    .font(font(9.5))
                    .color(TEXT_MUTED),
            );
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .id_salt("registry-search-list")
                .max_height(430.0)
                .show(ui, |ui| {
                    for hit in &state.search_hits {
                        let title = if let Some(value) = &hit.value_name {
                            format!(
                                "{}  ·  {}",
                                registry_editor::full_path(state.hive, &hit.path),
                                registry_editor::display_value_name(value)
                            )
                        } else {
                            registry_editor::full_path(state.hive, &hit.path)
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(title)
                                        .font(FontId::new(9.0, FontFamily::Monospace)),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            selected = Some(hit.clone());
                        }
                        ui.label(RichText::new(&hit.detail).font(font(8.0)).color(TEXT_DIM));
                        ui.add_space(2.0);
                    }
                });
        });

    if let Some(hit) = selected {
        state.open_search_hit(hit);
    } else if !open {
        state.search_open = false;
    }
}

fn replace_window(ctx: &egui::Context, state: &mut EditorState) {
    if !state.replace_open {
        return;
    }
    let mut open = true;
    egui::Window::new("Поиск и замена в реестре")
        .id(egui::Id::new("registry-replace"))
        .open(&mut open)
        .default_width(780.0)
        .max_height(620.0)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            let scope = if state.selected.is_empty() {
                format!("{} (весь улей)", state.hive.short())
            } else {
                registry_editor::full_path(state.hive, &state.selected)
            };
            ui.label(
                RichText::new(format!("Область: {scope}"))
                    .font(FontId::new(9.5, FontFamily::Monospace))
                    .color(TEXT_MUTED),
            );
            ui.label(
                RichText::new(
                    "Заменяются только строковые значения (REG_SZ, REG_EXPAND_SZ, REG_MULTI_SZ). Поиск без учёта регистра.",
                )
                .font(font(9.0))
                .color(TEXT_DIM),
            );
            ui.add_space(8.0);

            let mut submit = false;
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("Найти").font(font(9.0)).color(TEXT_DIM));
                    let find = ui.add(
                        egui::TextEdit::singleline(&mut state.replace_find)
                            .desired_width(340.0),
                    );
                    submit = find.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter));
                });
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new("Заменить на").font(font(9.0)).color(TEXT_DIM));
                    ui.add(
                        egui::TextEdit::singleline(&mut state.replace_with)
                            .desired_width(340.0),
                    );
                });
            });

            ui.add_space(8.0);
            let busy = state.is_replace_busy();
            ui.horizontal(|ui| {
                if widgets::secondary_button_icon(ui, "Найти", ph::MAGNIFYING_GLASS).clicked()
                    || submit
                {
                    state.find_replacements();
                }
                if busy {
                    ui.add_space(6.0);
                    ui.spinner();
                    ui.label(RichText::new("Выполняется…").font(font(9.0)).color(TEXT_MUTED));
                }
            });

            if state.is_replace_applying() {
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Идёт замена значений; дождитесь завершения, окно нельзя закрыть.")
                        .font(font(9.0))
                        .color(WARNING),
                );
            }

            if let Some(message) = &state.replace_message {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(&message.text)
                        .font(font(9.0))
                        .color(if message.is_error { ACCENT } else { SUCCESS }),
                );
            }

            let hits = state.replace_hits.as_deref().unwrap_or_default();
            let stale = state.replace_params_changed();
            if !hits.is_empty() {
                ui.add_space(8.0);
                widgets::line(ui);
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("Совпадения: {}", hits.len()))
                        .font(font_semibold(10.5))
                        .color(TEXT),
                );
                if stale {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Параметры поиска изменились — нажмите «Найти», чтобы обновить список.",
                        )
                        .font(font(9.0))
                        .color(WARNING),
                    );
                }
                if state.replace_truncated {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Список неполный: достигнут лимит поиска. Замена заблокирована — сузьте область.",
                        )
                        .font(font(9.0))
                        .color(WARNING),
                    );
                }
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("registry-replace-hits")
                    .max_height(240.0)
                    .show(ui, |ui| {
                        for hit in hits.iter().take(200) {
                            ui.label(
                                RichText::new(format!(
                                    "{} · {}",
                                    registry_editor::full_path(hit.hive, &hit.path),
                                    registry_editor::display_value_name(&hit.value_name)
                                ))
                                .font(FontId::new(9.0, FontFamily::Monospace))
                                .color(TEXT_MUTED),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{} → {}",
                                    shorten(&hit.before.replace('\n', " "), 84),
                                    shorten(&hit.after.replace('\n', " "), 84)
                                ))
                                .font(font(8.5))
                                .color(TEXT_DIM),
                            );
                            ui.add_space(3.0);
                        }
                        if hits.len() > 200 {
                            ui.label(
                                RichText::new(format!("…и ещё {} значений", hits.len() - 200))
                                    .font(font(9.0))
                                    .color(TEXT_DIM),
                            );
                        }
                    });

                ui.add_space(6.0);
                ui.add(egui::Checkbox::new(
                    &mut state.replace_ack,
                    "Понимаю, что изменения применяются сразу; перед заменой создаётся .reg-бэкап.",
                ));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if widgets::primary_button(
                        ui,
                        "Заменить всё",
                        ph::SWAP,
                        state.replace_ack && !busy && !stale && !state.replace_truncated,
                    )
                    .clicked()
                    {
                        state.replace_all();
                    }
                    ui.add_space(8.0);
                    if widgets::secondary_button(ui, "Очистить").clicked() {
                        state.clear_replace_results();
                    }
                });
            }
        });
    if !open && !state.is_replace_applying() {
        state.close_replace();
    }
}

fn dialog_window(ctx: &egui::Context, state: &mut EditorState) {
    let Some(mut dialog) = state.dialog.take() else {
        return;
    };
    let mut action = DialogAction::None;
    let modal = egui::Modal::new(egui::Id::new("registry-editor-dialog"))
        .frame(
            Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, BORDER))
                .corner_radius(CornerRadius::same(13))
                .inner_margin(Margin::same(18)),
        )
        .show(ctx, |ui| {
            ui.set_min_width(600.0);
            ui.set_max_width(680.0);
            match &mut dialog {
                EditorDialog::CreateKey { name, error } => {
                    dialog_header(
                        ui,
                        ph::FOLDER_PLUS,
                        "Создать раздел",
                        "Новый подключ выбранного раздела; существующие значения не изменяются.",
                    );
                    ui.add_space(12.0);
                    ui.label(RichText::new("Имя раздела").font(font(9.0)).color(TEXT_DIM));
                    ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY));
                    dialog_error(ui, error);
                    dialog_footer(ui, "Создать", true, &mut action);
                }
                EditorDialog::Value {
                    mode,
                    original_name,
                    name,
                    ty,
                    text,
                    error,
                    ..
                } => {
                    let editing = *mode == ValueMode::Edit;
                    dialog_header(
                        ui,
                        ph::PENCIL_SIMPLE,
                        if editing {
                            "Изменить значение"
                        } else {
                            "Создать значение"
                        },
                        if editing {
                            "Имя значения фиксировано; изменение сразу применяется к реестру."
                        } else {
                            "Значение будет создано или перезаписано после проверки."
                        },
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new("Имя").font(font(9.0)).color(TEXT_DIM));
                            if editing {
                                ui.label(
                                    RichText::new(registry_editor::display_value_name(
                                        original_name,
                                    ))
                                    .font(FontId::new(10.0, FontFamily::Monospace))
                                    .color(TEXT_MUTED),
                                );
                            } else {
                                ui.add(
                                    egui::TextEdit::singleline(name)
                                        .hint_text("(По умолчанию)")
                                        .desired_width(280.0),
                                );
                            }
                        });
                        ui.add_space(12.0);
                        ui.vertical(|ui| {
                            ui.label(RichText::new("Тип").font(font(9.0)).color(TEXT_DIM));
                            egui::ComboBox::from_id_salt("registry-editor-value-type")
                                .selected_text(registry_editor::type_label(*ty))
                                .show_ui(ui, |ui| {
                                    for (value_ty, label) in value_types() {
                                        ui.selectable_value(ty, value_ty, label);
                                    }
                                });
                        });
                    });
                    ui.add_space(8.0);
                    ui.label(RichText::new("Данные").font(font(9.0)).color(TEXT_DIM));
                    let hint = match *ty {
                        REG_DWORD => "Десятичное число или 0x...",
                        REG_QWORD => "Десятичное число или 0x...",
                        REG_BINARY => "Hex: 01 02 FF",
                        REG_MULTI_SZ => "По одному значению на строку",
                        _ => "",
                    };
                    ui.add(
                        egui::TextEdit::multiline(text)
                            .hint_text(hint)
                            .desired_rows(8)
                            .desired_width(f32::INFINITY)
                            .font(FontId::new(10.0, FontFamily::Monospace)),
                    );
                    dialog_error(ui, error);
                    dialog_footer(ui, "Сохранить", true, &mut action);
                }
                EditorDialog::DeleteValue { name, .. } => {
                    dialog_header(ui,ph::TRASH,crate::i18n::tr("Удалить значение?","Delete value?"),crate::i18n::tr("Перед удалением проверьте точный раздел и имя значения.","Review the exact key and value name before deleting."));
                    ui.add_space(8.0);
                    egui::ScrollArea::vertical().id_salt("registry-delete-value-target").max_height((ctx.content_rect().height()-230.0).clamp(100.0,180.0)).show(ui,|ui|{
                        ui.add(egui::Label::new(RichText::new(registry_editor::full_path(state.hive,&state.selected)).monospace().color(TEXT)).wrap().selectable(true));
                        ui.add(egui::Label::new(RichText::new(registry_editor::display_value_name(name)).monospace().color(TEXT)).wrap().selectable(true));
                    });
                    dialog_footer(ui,crate::i18n::tr("Удалить значение","Delete value"),true,&mut action);
                }
                EditorDialog::DeleteKey {
                    path,
                    stats,
                    error,
                } => {
                    dialog_header(
                        ui,
                        ph::TRASH,
                        crate::i18n::tr("Сведения о разделе", "Registry key details"),
                        crate::i18n::tr("Удаление целого раздела отключено.", "Whole-key deletion is disabled."),
                    );
                    ui.add_space(12.0);
                    egui::ScrollArea::vertical().id_salt("registry-delete-key-target").max_height((ctx.content_rect().height()-250.0).clamp(100.0,180.0)).show(ui,|ui|{
                        ui.add(egui::Label::new(RichText::new(registry_editor::full_path(state.hive,path)).monospace().color(TEXT)).wrap().selectable(true));
                    });
                    ui.add_space(6.0);
                    let scope = match stats {
                        Some(stats) if stats.truncated => format!(
                            "Не менее {} подразделов и {} значений.",
                            stats.subkeys, stats.values
                        ),
                        Some(stats) if stats.subkeys == 0 && stats.values == 0 => {
                            "Раздел пуст.".to_owned()
                        }
                        Some(stats) => format!(
                            "Подразделов: {} · значений: {}.",
                            stats.subkeys, stats.values
                        ),
                        None => "Считаю подразделы и значения…".to_owned(),
                    };
                    ui.label(RichText::new(scope).font(font(10.0)).color(TEXT_MUTED));
                    if stats.is_none() {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new("Это может занять несколько секунд.")
                                    .font(font(9.0))
                                    .color(TEXT_DIM),
                            );
                        });
                    }
                    dialog_error(ui, error);
                    ui.add_space(8.0);
                    widgets::inline_hint(
                        ui,
                        ph::WARNING,
                        crate::i18n::tr("Удаление раздела отключено: .reg не сохраняет его исходные права доступа.", "Whole-key deletion is disabled: .reg cannot preserve the original access rights."),
                        WARNING,
                    );
                    dialog_footer(ui, crate::i18n::tr("Удалить раздел", "Delete key"), false, &mut action);
                }
                EditorDialog::Acl { path, sddl } => {
                    dialog_header(
                        ui,
                        ph::SHIELD_CHECK,
                        "Права раздела",
                        "Владелец и DACL в формате SDDL (только чтение).",
                    );
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(path.as_str())
                            .font(FontId::new(9.0, FontFamily::Monospace))
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(6.0);
                    Frame::new()
                        .fill(BG)
                        .corner_radius(CornerRadius::same(9))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("registry-acl-text")
                                .max_height(260.0)
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(sddl.as_str())
                                                .font(FontId::new(9.0, FontFamily::Monospace))
                                                .color(TEXT_MUTED),
                                        )
                                        .wrap(),
                                    );
                                });
                        });
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if widgets::secondary_button(ui, "Закрыть").clicked() {
                                    action = DialogAction::Cancel;
                                }
                            },
                        );
                    });
                }
                EditorDialog::Import { preview, error } => {
                    dialog_header(
                        ui,
                        ph::FILE_ARROW_DOWN,
                        "Импорт .reg",
                        "Существующие разделы сохраняются в .reg-бэкап; файл применяется напрямую через windows-registry.",
                    );
                    ui.add_space(12.0);
                    if let Some(preview) = preview {
                        let ambiguous_name = crate::core::reg_file::legacy_cleanup_filename(&preview.path)
                            && !preview.cleanup_candidate_backup;
                        egui::ScrollArea::vertical()
                            .id_salt("registry-import-confirm-body")
                            .max_height((ctx.content_rect().height() - 245.0).clamp(100.0, 420.0))
                            .auto_shrink([false,true])
                            .show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.add(egui::Label::new(
                                RichText::new(&preview.file_name)
                                    .font(FontId::new(11.0, FontFamily::Monospace))
                                    .color(TEXT),
                            ).wrap().selectable(true));
                            ui.label(
                                RichText::new(format!(
                                    "{} · {} · {} · разделов: {} · значений: {}",
                                    format::bytes(preview.size),
                                    preview.encoding,
                                    preview.view.label(),
                                    preview.key_count(),
                                    preview.value_count
                                ))
                                .font(font(9.0))
                                .color(TEXT_MUTED),
                            );
                        });
                        if !preview.cleanup_candidate_backup && preview.authority.is_none() {
                            widgets::inline_hint(ui, ph::WARNING, crate::core::registry_policy::manual_blocked(), WARNING);
                        }
                        if preview.cleanup_candidate_backup {
                            widgets::inline_hint(ui, ph::WARNING, crate::core::reg_file::cleanup_backup_notice(), WARNING);
                        }
                        if ambiguous_name {
                            widgets::inline_hint(ui, ph::WARNING, crate::i18n::tr(
                                "Имя похоже на копию очистки. Импортируйте только независимый .reg-файл после проверки значений.",
                                "This filename resembles a cleanup copy. Import only an unrelated .reg after reviewing its values."
                            ), WARNING);
                        }
                        if preview.delete_count() > 0 || preview.deleted_value_count() > 0 {
                            ui.add_space(4.0);
                            widgets::inline_hint(
                                ui,
                                ph::WARNING,
                                &format!(
                                    "Файл удаляет разделы: {}, значения: {}.",
                                    preview.delete_count(),
                                    preview.deleted_value_count()
                                ),
                                WARNING,
                            );
                        }
                        if !preview.cleanup_candidate_backup && (ambiguous_name || preview.delete_count() > 0 || preview.deleted_value_count() > 0) {
                            ui.add_space(6.0);
                            ui.add(egui::Checkbox::new(
                                &mut state.import_ack,
                                crate::i18n::tr(
                                    "Подтверждаю явный импорт и возможную перезапись или удаление значений.",
                                    "Confirm explicit import and possible overwrite or deletion of values."
                                ),
                            ));
                        }
                        if preview.skipped_keys > 0 || preview.skipped_values > 0 {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "Не распознано разделов: {}, значений: {}. Импорт будет отменён, чтобы не потерять данные.",
                                    preview.skipped_keys, preview.skipped_values
                                ))
                                .font(font(9.0))
                                .color(WARNING),
                            );
                        }
                        ui.add_space(8.0);
                        widgets::line(ui);
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .id_salt("registry-import-preview")
                            .max_height(280.0)
                            .show(ui, |ui| {
                                for key in preview.keys.iter().take(120) {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} {}",
                                            if key.delete { "−" } else { "+" },
                                            registry_editor::full_path(key.hive, &key.path)
                                        ))
                                        .font(FontId::new(9.5, FontFamily::Monospace))
                                        .color(if key.delete { ACCENT } else { TEXT }),
                                    );
                                    if key.delete {
                                        ui.label(
                                            RichText::new("Раздел будет удалён")
                                                .font(font(8.5))
                                                .color(TEXT_DIM),
                                        );
                                    }
                                    for value in key.values.iter().take(8) {
                                        ui.label(
                                            RichText::new(format!(
                                                "    {} = {} · {}",
                                                registry_editor::display_value_name(&value.name),
                                                registry_editor::type_label(value.ty),
                                                shorten(&value.preview, 70)
                                            ))
                                            .font(FontId::new(8.5, FontFamily::Monospace))
                                            .color(TEXT_DIM),
                                        );
                                    }
                                    if key.values.len() > 8 {
                                        ui.label(
                                            RichText::new(format!(
                                                "    …ещё {} значений",
                                                key.values.len() - 8
                                            ))
                                            .font(font(8.5))
                                            .color(TEXT_DIM),
                                        );
                                    }
                                    ui.add_space(4.0);
                                }
                                if preview.keys.len() > 120 {
                                    ui.label(
                                        RichText::new(format!(
                                            "…ещё {} разделов",
                                            preview.keys.len() - 120
                                        ))
                                        .font(font(9.0))
                                        .color(TEXT_DIM),
                                    );
                                }
                                if preview.preview_truncated {
                                    ui.label(
                                        RichText::new(format!(
                                            "Предпросмотр сокращён; импорт применяет полные данные всех {} значений.",
                                            preview.value_count
                                        ))
                                        .font(font(9.0))
                                        .color(TEXT_DIM),
                                    );
                                }
                            });
                        ui.add_space(8.0);
                        widgets::inline_hint(
                            ui,
                            ph::WARNING,
                            "Для импорта в HKLM и HKCR могут потребоваться права администратора.",
                            WARNING,
                        );
                        dialog_error(ui, error);
                        });
                        if state.is_importing() {
                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Импорт выполняется…")
                                        .font(font(9.5))
                                        .color(TEXT_MUTED),
                                );
                            });
                        } else {
                            let needs_ack = ambiguous_name || preview.delete_count() > 0
                                || preview.deleted_value_count() > 0;
                            let ready = preview.authority.is_some() && !preview.cleanup_candidate_backup
                                && preview.delete_count() == 0
                                && preview.skipped_keys == 0
                                && preview.skipped_values == 0
                                && (!needs_ack || state.import_ack);
                            dialog_footer(ui, "Импортировать", ready, &mut action);
                        }
                    } else if let Some(error) = error {
                        egui::ScrollArea::vertical()
                            .id_salt("registry-import-error")
                            .max_height((ctx.content_rect().height() - 200.0).clamp(100.0, 350.0))
                            .show(ui,|ui| {
                                ui.add(egui::Label::new(RichText::new(error.as_str()).font(font(10.5)).color(ACCENT)).wrap().selectable(true));
                            });
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if widgets::secondary_button(ui, "Закрыть").clicked() {
                                        action = DialogAction::Cancel;
                                    }
                                },
                            );
                        });
                    } else {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new("Читаю файл и строю предпросмотр…")
                                    .font(font(9.5))
                                    .color(TEXT_MUTED),
                            );
                        });
                    }
                }
            }
            if state.is_mutating() {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new("Применяю изменение реестра…")
                            .font(font(9.5))
                            .color(TEXT_MUTED),
                    );
                });
            }
        });

    if action == DialogAction::None
        && modal.should_close()
        && !state.is_importing()
        && !state.is_mutating()
    {
        action = DialogAction::Cancel;
    }
    if action == DialogAction::Save && state.is_mutating() {
        action = DialogAction::None;
    }

    match action {
        DialogAction::Cancel => state.close_dialog(),
        DialogAction::Save => {
            state.dialog = Some(dialog);
            state.submit_dialog();
        }
        DialogAction::None => state.dialog = Some(dialog),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogAction {
    None,
    Cancel,
    Save,
}

fn dialog_header(ui: &mut Ui, icon: &str, title: &str, subtitle: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(10), ACCENT_SOFT);
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            icon,
            FontId::new(19.0, FontFamily::Proportional),
            ACCENT,
        );
        ui.add_space(10.0);
        ui.vertical(|ui| {
            ui.label(RichText::new(title).font(font_semibold(16.0)).color(TEXT));
            ui.label(RichText::new(subtitle).font(font(10.0)).color(TEXT_MUTED));
        });
    });
}

fn dialog_error(ui: &mut Ui, error: &Option<String>) {
    if let Some(error) = error {
        ui.add_space(8.0);
        ui.label(RichText::new(error).font(font(9.5)).color(ACCENT));
    }
}

fn dialog_footer(ui: &mut Ui, label: &str, enabled: bool, action: &mut DialogAction) {
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.horizontal_wrapped(|ui| {
            if widgets::secondary_button(ui, "Отмена").clicked() {
                *action = DialogAction::Cancel;
            }
            if widgets::primary_button(ui, label, ph::FLOPPY_DISK, enabled).clicked() {
                *action = DialogAction::Save;
            }
        });
    });
}

fn small_button(ui: &mut Ui, label: &str, icon: &str, enabled: bool) -> egui::Response {
    let response = ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(format!("{icon}  {label}")).font(font(11.0)))
            .min_size(egui::vec2(0.0, 28.0))
            .corner_radius(6)
            .wrap(),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    if enabled {
        widgets::focus_ring(ui, &response, response.rect, 6);
    }
    response
}

fn shorten(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut shortened: String = text.chars().take(max_chars).collect();
    shortened.push('…');
    shortened
}
