use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Sense, Stroke, Ui,
    Vec2,
};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    core::{
        privacy::{DataTarget, TargetScan},
        privacy_state::PrivacyState,
    },
    theme::*,
    ui::{common, format, widgets},
};

pub fn show(ui: &mut Ui, state: &mut PrivacyState) {
    let was_open = state.pending_clean;
    state.ensure_loaded();
    common::page_header(ui, Page::Privacy);

    egui::ScrollArea::vertical()
        .id_salt("privacy-page")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            info_card(ui);
            ui.add_space(12.0);
            summary(ui, state);
            ui.add_space(12.0);

            let targets = state.targets.clone();
            let groups = unique_groups(&targets);
            for group in groups {
                group_header(ui, group, &targets, state);
                for target in targets.iter().filter(|target| target.group == group) {
                    let scan = state.scans.get(&target.id);
                    if let Some(reason) = target.read_only_reason() {
                        read_only_target_row(ui, target, scan, reason);
                    } else if target_row(ui, target, scan, state.is_selected(target)) {
                        state.toggle(&target.id);
                    }
                    ui.add_space(3.0);
                }
                ui.add_space(10.0);
            }
        });

    if widgets::modal_ready(ui.ctx(), "privacy", was_open, state.pending_clean) {
        confirmation_modal(ui.ctx(), state);
    }
}

fn read_only_target_row(ui: &mut Ui, target: &DataTarget, scan: Option<&TargetScan>, reason: &str) {
    use crate::{
        core::privacy::{FIREFOX_MANUAL, REGISTRY_READ_ONLY},
        i18n::tr,
    };

    ui.label(RichText::new(&target.title).font(font_semibold(11.5)));
    widgets::badge(ui, tr("Только проверка", "Scan only"), WARNING);
    let explanation = match reason {
        FIREFOX_MANUAL => tr(
            FIREFOX_MANUAL,
            "Firefox history is not modified. In Firefox press Ctrl+Shift+Delete, select browsing history and review the other checkboxes before confirming.",
        ),
        REGISTRY_READ_ONLY => tr(
            REGISTRY_READ_ONLY,
            "Registry history can only be viewed here. ChipClean does not delete these records or keys.",
        ),
        _ => reason,
    };
    ui.add(egui::Label::new(explanation).wrap());
    match scan {
        None => {
            ui.label(tr("Не проверено", "Not scanned"));
        }
        Some(scan) if scan.errors > 0 || scan.blocked_count > 0 => {
            ui.label(format::target_scan_summary(Some(scan)));
            if reason == FIREFOX_MANUAL {
                ui.add(
                    egui::Label::new(tr(
                        "Закройте Firefox и повторите проверку, чтобы получить число посещений.",
                        "Close Firefox and scan again to retrieve the visit count.",
                    ))
                    .wrap(),
                );
            }
        }
        Some(scan) => {
            if !target.registry.is_empty() {
                ui.label(crate::trf!(
                    "Записей реестра по данным проверки: {}",
                    "Registry records in the scan: {}",
                    scan.registry
                ));
            } else {
                ui.label(crate::trf!(
                    "Посещений по данным завершённой проверки: {}",
                    "Visits in the completed scan: {}",
                    scan.history
                ));
            }
        }
    }
}

fn info_card(ui: &mut Ui) {
    widgets::info_panel(
        ui,
        ph::FINGERPRINT,
        crate::i18n::tr("Чистка личных данных", "Privacy cleanup"),
        crate::i18n::tr(
            "Проверьте профиль и выбранные данные: история Firefox и записи реестра доступны только для просмотра. Удаление других личных данных может быть необратимым; закройте браузеры перед очисткой.",
            "Review the profile and selected data. Firefox history and registry records are scan-only. Other personal data may be permanently deleted; close browsers before cleaning.",
        ),
        ACCENT,
        |ui| {
            widgets::badge(
                ui,
                crate::i18n::tr("Личные данные", "Personal data"),
                WARNING,
            );
        },
    );
}

fn summary(ui: &mut Ui, state: &mut PrivacyState) {
    let (files, bytes, history, registry) = state.selected_stats();
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "Выбрано: {} · {}",
                            selected_label(state),
                            format::bytes(bytes)
                        ))
                        .font(font_semibold(14.0))
                        .color(TEXT),
                    );
                    ui.label(
                        RichText::new(format!(
                            "{} · посещений: {history} · записей реестра: {registry}",
                            format::files(files)
                        ))
                        .font(font(9.5))
                        .color(TEXT_MUTED),
                    );
                    if let Some(message) = &state.message {
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new(&message.text)
                                .font(font(9.0))
                                .color(if message.is_error { ACCENT } else { SUCCESS }),
                        );
                    }
                });
                ui.horizontal_wrapped(|ui| {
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
                            "Очистить выбранное",
                            files > 0 || history > 0 || registry > 0,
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
                ph::WARNING,
                "Удаление истории и куки необратимо. Активные браузеры могут воссоздать файлы.",
                TEXT_DIM,
            );
        });
}

fn group_header(ui: &mut Ui, group: &str, targets: &[DataTarget], state: &PrivacyState) {
    let selected = targets
        .iter()
        .filter(|target| {
            target.group == group && target.supports_cleanup() && state.is_selected(target)
        })
        .count();
    let total = targets
        .iter()
        .filter(|target| target.group == group && target.supports_cleanup())
        .count();
    ui.horizontal(|ui| {
        ui.label(RichText::new(group).font(font_semibold(13.0)).color(TEXT));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            widgets::badge(ui, &format!("{selected}/{total}"), TEXT_DIM);
        });
    });
    ui.add_space(2.0);
}

fn target_row(ui: &mut Ui, target: &DataTarget, scan: Option<&TargetScan>, selected: bool) -> bool {
    let right = format::target_scan_summary(scan);
    let icon = if target.warning.is_some()
        || scan.is_some_and(|s| s.errors > 0 || s.blocked_count > 0 || s.risky_count > 0)
    {
        ph::WARNING
    } else {
        ph::FINGERPRINT
    };
    let summary = if let Some(warning) = &target.warning {
        format!("{} · {}", target.summary, warning)
    } else {
        target.summary.clone()
    };
    widgets::selectable_row(
        ui,
        icon,
        &target.title,
        &summary,
        selected,
        true,
        group_color(&target.group),
        Some(&right),
    )
    .clicked()
}

fn confirmation_modal(ctx: &egui::Context, state: &mut PrivacyState) {
    let (files, bytes, history, registry) = state.selected_stats();
    let selected: Vec<(DataTarget, Vec<String>, u64)> = state
        .selected_targets()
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
    let modal = egui::Modal::new(egui::Id::new("privacy-confirm"))
        .frame(
            Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, BORDER))
                .corner_radius(CornerRadius::same(13))
                .inner_margin(Margin::same(18)),
        )
        .show(ctx, |ui| {
            ui.set_min_width(560.0);
            dialog_header(ui);
            ui.add_space(12.0);
            ui.label(
                RichText::new(format!(
                    "{} · {} · посещений: {history} · записей реестра: {registry}",
                    format::files(files),
                    format::bytes(bytes)
                ))
                .font(font(10.5))
                .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            Frame::new()
                .fill(BG)
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("privacy-confirm-list")
                        .max_height(170.0)
                        .show(ui, |ui| {
                            for (target, items, count) in &selected {
                                ui.label(
                                    RichText::new(&target.title)
                                        .font(font(10.0))
                                        .color(TEXT_MUTED),
                                );
                                if let Some(warning) = &target.warning {
                                    ui.label(RichText::new(warning).font(font(8.0)).color(WARNING));
                                }
                                for item in items.iter().take(12) {
                                    ui.label(RichText::new(item).font(font(7.5)).color(TEXT_DIM));
                                }
                                if *count > 12 {
                                    ui.label(
                                        RichText::new(format!("… ещё {}", count - 12))
                                            .font(font(7.5))
                                            .color(TEXT_DIM),
                                    );
                                }
                            }
                        });
                });
            ui.add_space(10.0);
            widgets::confirmation_checkbox(
                ui,
                &mut state.confirm_ack,
                "Я понимаю, что личные данные будут удалены безвозвратно",
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.horizontal_wrapped(|ui| {
                    if widgets::secondary_button(ui, "Отмена").clicked() {
                        action = ModalAction::Cancel;
                    }
                    if widgets::danger_button(ui, "Удалить личные данные", state.confirm_ack)
                        .clicked()
                    {
                        action = ModalAction::Confirm;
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

fn dialog_header(ui: &mut Ui) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(42.0), Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(11), ACCENT_SOFT);
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            ph::WARNING,
            FontId::new(21.0, FontFamily::Proportional),
            ACCENT,
        );
        ui.add_space(12.0);
        ui.vertical(|ui| {
            ui.label(
                RichText::new("Удалить личные данные?")
                    .font(font_semibold(17.0))
                    .color(TEXT),
            );
            ui.label(
                RichText::new("История, куки и списки файлов будут удалены безвозвратно.")
                    .font(font(10.0))
                    .color(TEXT_MUTED),
            );
        });
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModalAction {
    None,
    Cancel,
    Confirm,
}

fn selected_label(state: &PrivacyState) -> String {
    format!(
        "{} из {}",
        state
            .targets
            .iter()
            .filter(|t| t.supports_cleanup() && state.is_selected(t))
            .count(),
        state
            .targets
            .iter()
            .filter(|t| t.supports_cleanup())
            .count()
    )
}

fn unique_groups(targets: &[DataTarget]) -> Vec<&str> {
    let mut groups = Vec::new();
    for target in targets {
        if !groups.contains(&target.group.as_str()) {
            groups.push(target.group.as_str());
        }
    }
    groups
}

fn group_color(group: &str) -> Color32 {
    match group {
        "Браузеры" => WARNING,
        "Приложения" => SUCCESS,
        _ => ACCENT,
    }
}
