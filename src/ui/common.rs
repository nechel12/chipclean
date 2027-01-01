use egui::{RichText, Ui};

use crate::{app::Page, theme::*, ui::widgets};

pub fn page_header(ui: &mut Ui, page: Page) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(page.title())
                .font(font_semibold(26.0))
                .color(TEXT),
        );
        let version = env!("CARGO_PKG_VERSION");
        widgets::badge(ui, &format!("v{version} · beta"), TEXT_DIM);
    });
    ui.add_space(3.0);
    ui.label(
        RichText::new(page.subtitle())
            .font(font(11.5))
            .color(TEXT_MUTED),
    );

    ui.add_space(18.0);
    widgets::line(ui);
    ui.add_space(18.0);
}
