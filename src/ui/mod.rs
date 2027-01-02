pub mod cleanup;
pub mod common;
pub mod community;
pub mod disk_analysis;
pub mod express;
pub mod format;
pub mod help;
pub mod privacy;
pub mod registry;
pub mod registry_editor;
pub mod rollback;
pub mod settings;
pub mod sidebar;
pub mod snapshots;
pub mod startup;
pub mod traces;
pub mod tweaks;
pub mod uninstall;
pub mod widgets;

/// Inspect painted labels in an in-memory frame; no app constructor, I/O or native window.
#[cfg(test)]
fn painted_labels(mut paint: impl FnMut(&mut egui::Ui)) -> String {
    fn visit(shape: &egui::epaint::Shape, text: &mut String) {
        match shape {
            egui::epaint::Shape::Vec(children) => {
                for child in children {
                    visit(child, text);
                }
            }
            egui::epaint::Shape::Text(label) => {
                text.push_str(&label.galley.job.text);
                text.push('\n');
            }
            _ => {}
        }
    }
    let ctx = egui::Context::default();
    let mut fonts = egui::FontDefinitions::default();
    let family = fonts.families[&egui::FontFamily::Proportional].clone();
    fonts
        .families
        .insert(egui::FontFamily::Name("semibold".into()), family);
    ctx.set_fonts(fonts);
    let output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 900.0),
            )),
            ..Default::default()
        },
        |ui| paint(ui),
    );
    let mut text = String::new();
    for item in &output.shapes {
        visit(&item.shape, &mut text);
    }
    output.drop_without_applying_deltas();
    text
}
