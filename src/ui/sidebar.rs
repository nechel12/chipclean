use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Sense, Ui, Vec2,
};
use egui_phosphor::regular as ph;

use crate::{
    app::{ChipCleanApp, Page},
    i18n::tr,
    theme::*,
    ui::{format, widgets},
};

pub fn show(app: &mut ChipCleanApp, root: &mut Ui) {
    let elevated = app.elevated;
    let disk = app.disk;

    egui::Panel::left("chipclean-sidebar")
        .exact_size(236.0)
        .show_separator_line(false)
        .frame(egui::Frame::new().fill(SIDEBAR).inner_margin(Margin {
            left: 16,
            right: 16,
            top: 12,
            bottom: 10,
        }))
        .show(root, |ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.spacing_mut().interact_size.y = 26.0;
            ui.spacing_mut().button_padding = egui::vec2(8.0, 3.0);
            logo(ui);
            ui.add_space(7.0);
            ui.label(
                RichText::new(tr("ИНСТРУМЕНТЫ", "TOOLS"))
                    .font(font(10.5))
                    .color(TEXT_DIM),
            );
            ui.add_space(4.0);

            let nav_height = (ui.available_height() - 106.0).max(0.0);
            let page_id = ui.make_persistent_id("sidebar-previous-page");
            let reveal = ui.data_mut(|data| {
                let changed = data.get_temp::<Page>(page_id) != Some(app.page);
                data.insert_temp(page_id, app.page);
                changed
            });
            egui::ScrollArea::vertical()
                .id_salt("sidebar-nav")
                .max_height(nav_height)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let page = &mut app.page;
                    nav(ui, page, Page::Cleanup, ph::BROOM, reveal);
                    nav(ui, page, Page::Registry, ph::DATABASE, reveal);
                    nav(ui, page, Page::RegistryEditor, ph::TREE_STRUCTURE, reveal);
                    nav(ui, page, Page::Snapshots, ph::CAMERA, reveal);
                    nav(
                        ui,
                        page,
                        Page::Rollback,
                        ph::CLOCK_COUNTER_CLOCKWISE,
                        reveal,
                    );
                    nav(ui, page, Page::Privacy, ph::FINGERPRINT, reveal);
                    nav(ui, page, Page::Community, ph::USERS_THREE, reveal);
                    nav(ui, page, Page::Express, ph::LIGHTNING, reveal);
                    nav(ui, page, Page::DiskAnalysis, ph::HARD_DRIVES, reveal);
                    nav(ui, page, Page::Startup, ph::ROCKET_LAUNCH, reveal);
                    nav(ui, page, Page::Traces, ph::FOOTPRINTS, reveal);
                    nav(ui, page, Page::Tweaks, ph::SLIDERS_HORIZONTAL, reveal);
                    nav(ui, page, Page::Programs, ph::PACKAGE, reveal);
                    nav(ui, page, Page::Settings, ph::GEAR_SIX, reveal);
                    nav(ui, page, Page::Help, ph::QUESTION, reveal);
                });

            ui.add_space(4.0);
            status_card(ui, elevated, disk);
        });
}

fn nav(ui: &mut Ui, page: &mut Page, target: Page, icon: &str, reveal: bool) {
    let selected = *page == target;
    let response = widgets::nav_item(ui, icon, target.label(), selected);
    if selected && reveal {
        response.scroll_to_me(Some(egui::Align::Center));
    }
    if response.clicked() {
        *page = target;
    }
}

fn logo(ui: &mut Ui) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(11), ACCENT);
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            ph::SHIELD_CHECK,
            FontId::new(21.0, FontFamily::Proportional),
            Color32::WHITE,
        );

        ui.add_space(8.0);
        ui.vertical(|ui| {
            ui.add_space(2.0);
            ui.label(
                RichText::new("ChipClean")
                    .font(font_semibold(17.0))
                    .color(TEXT),
            );
            ui.label(
                RichText::new(tr("Обслуживание Windows", "Windows care"))
                    .font(font(9.5))
                    .color(TEXT_DIM),
            );
        });
    });
}

fn status_card(ui: &mut Ui, elevated: bool, disk: Option<crate::win::disk::DiskSpace>) {
    Frame::new()
        .fill(SURFACE)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().interact_size.y = 15.0;
            ui.label(
                RichText::new(if elevated {
                    tr("Администратор", "Administrator")
                } else {
                    tr("Ограниченный режим", "Limited mode")
                })
                .font(font_semibold(11.0))
                .color(if elevated { SUCCESS } else { WARNING }),
            );
            let user = crate::win::profile::current().user;
            ui.add(
                egui::Label::new(RichText::new(&user).font(font(10.5)).color(TEXT_DIM)).truncate(),
            )
            .on_hover_text(user);
            if let Some(disk) = disk {
                ui.label(
                    RichText::new(crate::trf!(
                        "{} из {} свободно",
                        "{} of {} free",
                        format::bytes(disk.free),
                        format::bytes(disk.total)
                    ))
                    .font(font(10.5))
                    .color(TEXT_MUTED),
                );
                widgets::progress(
                    ui,
                    disk.used_fraction(),
                    3.0,
                    if disk.used_fraction() > 0.9 {
                        ACCENT
                    } else {
                        TEXT_DIM
                    },
                );
            } else {
                ui.label(
                    RichText::new(tr("Нет данных о диске", "No drive information"))
                        .font(font(10.5))
                        .color(TEXT_DIM),
                );
            }
            ui.label(
                RichText::new(format!("v{} · Rust", env!("CARGO_PKG_VERSION")))
                    .font(font(10.0))
                    .color(TEXT_DIM),
            );
        });
}
