use egui::{
    Align, Color32, CornerRadius, CursorIcon, Frame, Margin, Rect, Response, RichText, Sense,
    Stroke, Ui, Vec2, WidgetInfo, WidgetType,
};

use crate::{
    core::{
        model::{CleanupCategory, Group, Risk},
        scanner::ScanOutcome,
    },
    i18n::tr,
    theme::*,
    ui::format,
};

/// A button or keyboard event that opens a review must not be reused to
/// activate its confirmation. Render the new dialog on the next frame, then
/// allow its own focused controls to process input.
pub fn modal_ready(ctx: &egui::Context, id: &'static str, was_open: bool, is_open: bool) -> bool {
    let key = egui::Id::new(("maintenance-review-opening-frame", id));
    let frame = ctx.cumulative_frame_nr();
    let initiating = ctx.data_mut(|data| {
        if !is_open {
            data.remove::<u64>(key);
            return false;
        }
        if !was_open {
            data.insert_temp(key, frame);
        }
        // egui may render multiple passes in one frame. A second pass must
        // still not process the same event that requested this review.
        data.get_temp::<u64>(key) == Some(frame)
    });
    if is_open && initiating {
        ctx.request_repaint();
        false
    } else {
        is_open
    }
}

/// Visible keyboard focus for hand-painted controls, plus scrolling the
/// focused row into view when focus arrives via Tab.
pub fn focus_ring(ui: &Ui, response: &Response, rect: Rect, radius: u8) {
    if response.gained_focus() {
        response.scroll_to_me(Some(Align::Center));
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.shrink(1.0),
            CornerRadius::same(radius),
            Stroke::new(2.0, ACCENT),
            egui::StrokeKind::Inside,
        );
    }
}

pub fn nav_item(ui: &mut Ui, icon: &str, label: &str, selected: bool) -> Response {
    let foreground = if selected { TEXT } else { TEXT_MUTED };
    let mut button = egui::Button::selectable(
        selected,
        RichText::new(format!("{icon}  {label}"))
            .font(font(12.0))
            .color(foreground),
    )
    .min_size(Vec2::new(ui.available_width(), 26.0))
    .corner_radius(6)
    .wrap();
    if selected {
        button = button.fill(ACCENT_SOFT).stroke(Stroke::new(1.0, ACCENT));
    } else {
        button = button.frame_when_inactive(false);
    }
    let response = ui.add(button).on_hover_cursor(CursorIcon::PointingHand);
    response
        .widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, label));
    focus_ring(ui, &response, response.rect, 6);
    response
}

pub fn category_row(
    ui: &mut Ui,
    category: &CleanupCategory,
    checked: bool,
    outcome: Option<&ScanOutcome>,
) -> Response {
    let size = outcome.map(|outcome| format::bytes(outcome.bytes));
    let right_text = size
        .as_deref()
        .or(if category.max_only { Some("max") } else { None });
    let summary = if category.extra_confirmation {
        format!(
            "{} · {}",
            category.summary,
            tr("Требуется подтверждение", "Confirmation required")
        )
    } else {
        category.summary.to_owned()
    };
    let enabled = ui.is_enabled();
    selectable_row(
        ui,
        category.icon,
        category.title,
        &summary,
        checked,
        enabled,
        group_color(category.group),
        right_text,
    )
    .on_hover_text(crate::trf!(
        "{}\n{}\n{}\nПрава администратора: {}",
        "{}\n{}\n{}\nAdministrator rights: {}",
        category.title,
        category.summary,
        risk_label(category.risk),
        if category.requires_admin {
            tr("да", "Yes")
        } else {
            tr("нет", "No")
        }
    ))
}

/// Layout uses ordinary widgets rather than independently painted rectangles.
/// The checkbox/title is the single interactive region; count and explanation
/// wrap separately and cannot cover another clickable control.
#[allow(clippy::too_many_arguments)]
pub fn selectable_row(
    ui: &mut Ui,
    icon: &str,
    title: &str,
    summary: &str,
    checked: bool,
    enabled: bool,
    accent: Color32,
    right_text: Option<&str>,
) -> Response {
    let mut value = checked;
    let response = ui
        .scope(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.spacing_mut().interact_size.y = 26.0;
            let response = ui
                .horizontal_wrapped(|ui| {
                    ui.label(RichText::new(icon).font(font(15.0)).color(accent));
                    let response = ui.add_enabled(
                        enabled,
                        egui::Checkbox::new(
                            &mut value,
                            RichText::new(title).font(font_semibold(12.0)),
                        ),
                    );
                    if let Some(text) = right_text {
                        ui.label(
                            RichText::new(text)
                                .font(font_semibold(11.0))
                                .color(TEXT_MUTED),
                        );
                    }
                    response
                })
                .inner;
            ui.add(
                egui::Label::new(RichText::new(summary).font(font(11.0)).color(TEXT_DIM)).wrap(),
            );
            response
        })
        .inner
        .on_hover_text(format!("{title}\n{summary}"));
    response.widget_info(|| {
        WidgetInfo::selected(
            WidgetType::Checkbox,
            enabled,
            value,
            format!("{title} — {summary}"),
        )
    });
    if enabled {
        focus_ring(ui, &response, response.rect, 7);
    }
    response
}

pub fn confirmation_checkbox(ui: &mut Ui, checked: &mut bool, label: &str) -> bool {
    // Let egui wrap the full warning and expose the checked state to
    // accessibility tools instead of painting a single line of text.
    let response = ui.checkbox(checked, RichText::new(label).font(font(10.5)));
    response.changed()
}

#[derive(Clone, Copy)]
enum ActionStyle {
    Primary,
    Danger,
    Secondary,
}

/// Let egui measure the localized label instead of shrinking a fixed-width hit
/// rectangle independently of its text. Callers with multiple actions should
/// put them in a horizontal_wrapped or vertical layout.
fn action_button(
    ui: &mut Ui,
    label: &str,
    icon: Option<&str>,
    enabled: bool,
    style: ActionStyle,
) -> Response {
    let text = if let Some(icon) = icon {
        format!("{icon}  {label}")
    } else {
        label.to_owned()
    };
    let color = match style {
        ActionStyle::Primary => Color32::WHITE,
        ActionStyle::Danger => ACCENT,
        ActionStyle::Secondary => TEXT,
    };
    let mut button = egui::Button::new(RichText::new(text).font(font_semibold(12.0)).color(color))
        .min_size(Vec2::new(0.0, 34.0))
        .corner_radius(8)
        .wrap();
    button = match style {
        ActionStyle::Primary => button.fill(ACCENT_DARK),
        ActionStyle::Danger => button.fill(SURFACE_2).stroke(Stroke::new(1.0, ACCENT)),
        ActionStyle::Secondary => button.fill(SURFACE_2),
    };
    let response = ui.add_enabled(enabled, button);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, label));
    if enabled {
        focus_ring(ui, &response, response.rect, 8);
        response.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        response
    }
}

pub fn primary_button(ui: &mut Ui, label: &str, icon: &str, enabled: bool) -> Response {
    action_button(ui, label, Some(icon), enabled, ActionStyle::Primary)
}

pub fn danger_button(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    action_button(ui, label, None, enabled, ActionStyle::Danger)
}

pub fn secondary_button(ui: &mut Ui, label: &str) -> Response {
    action_button(ui, label, None, true, ActionStyle::Secondary)
}

pub fn secondary_button_icon(ui: &mut Ui, label: &str, icon: &str) -> Response {
    action_button(ui, label, Some(icon), true, ActionStyle::Secondary)
}

pub fn switch(ui: &mut Ui, value: &mut bool, label: &str) -> bool {
    ui.checkbox(value, RichText::new(label).font(font(11.5)))
        .changed()
}

pub fn badge(ui: &mut Ui, text: &str, color: Color32) {
    let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 26);
    Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).font(font(9.5)).color(color));
        });
}

pub fn progress(ui: &mut Ui, fraction: f32, height: f32, color: Color32) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let radius = CornerRadius::same((height / 2.0).clamp(0.0, 255.0) as u8);

    ui.painter().rect_filled(rect, radius, SURFACE_3);

    let fraction = fraction.clamp(0.0, 1.0);
    if fraction > 0.0 {
        let filled =
            Rect::from_min_size(rect.min, Vec2::new(rect.width() * fraction, rect.height()));
        ui.painter().rect_filled(filled, radius, color);
    }
}

pub fn line(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, BORDER);
}

/// Keep the action area independent of the description. Long text wraps
/// below the title and therefore cannot cover a badge or command button.
pub fn info_panel(
    ui: &mut Ui,
    icon: &str,
    title: &str,
    description: &str,
    color: Color32,
    actions: impl FnOnce(&mut Ui),
) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(icon).font(font(17.0)).color(color));
                ui.label(RichText::new(title).font(font_semibold(14.0)).color(TEXT));
                actions(ui);
            });
            ui.add(
                egui::Label::new(
                    RichText::new(description)
                        .font(font(11.5))
                        .color(TEXT_MUTED),
                )
                .wrap(),
            );
        });
}

pub fn inline_hint(ui: &mut Ui, icon: &str, text: &str, color: Color32) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(icon).font(font(13.0)).color(color));
        ui.add(egui::Label::new(RichText::new(text).font(font(11.0)).color(color)).wrap());
    });
}

pub fn group_color(group: Group) -> Color32 {
    match group {
        Group::System => ACCENT,
        Group::Browsers => WARNING,
        Group::Personal => Color32::from_rgb(126, 146, 184),
    }
}

pub fn risk_label(risk: Risk) -> &'static str {
    match risk {
        Risk::Safe => tr("Низкий риск", "Low risk"),
        Risk::Caution => tr("Осторожно", "Caution"),
        Risk::Advanced => tr("Расширенно", "Advanced"),
    }
}

pub fn risk_color(risk: Risk) -> Color32 {
    match risk {
        Risk::Safe => SUCCESS,
        Risk::Caution => WARNING,
        Risk::Advanced => ACCENT,
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    fn test_context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts
            .families
            .insert(egui::FontFamily::Name("semibold".into()), proportional);
        ctx.set_fonts(fonts);
        ctx
    }

    fn keyboard_event(key: egui::Key, pressed: bool) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn interaction_input(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(720.0, 480.0),
            )),
            events,
            ..Default::default()
        }
    }

    struct ModalProbe {
        open: bool,
        ack: bool,
        opens: usize,
        opener_clicks: usize,
        accepts: usize,
        rendered: bool,
        opener: Option<Response>,
        cancel: Option<Response>,
        ack_rect: Option<Rect>,
        confirm: Option<Response>,
    }

    impl ModalProbe {
        fn new() -> Self {
            Self {
                open: false,
                ack: false,
                opens: 0,
                opener_clicks: 0,
                accepts: 0,
                rendered: false,
                opener: None,
                cancel: None,
                ack_rect: None,
                confirm: None,
            }
        }

        // Real egui input processing and the production widgets. The final
        // callback is only an in-memory counter, not an application action.
        fn frame(&mut self, ctx: &egui::Context, events: Vec<egui::Event>) {
            self.rendered = false;
            let out = ctx.run_ui(interaction_input(events), |ui| {
                let was_open = self.open;
                let opener = primary_button(ui, "Review fixture", "", true);
                if opener.clicked() {
                    self.opener_clicks += 1;
                    if !self.open {
                        self.opens += 1;
                        self.open = true;
                        self.ack = false;
                    }
                }
                self.opener = Some(opener);
                if modal_ready(ui.ctx(), "fixture-action", was_open, self.open) {
                    self.rendered = true;
                    let response =
                        egui::Modal::new(egui::Id::new("fixture-review")).show(ui.ctx(), |ui| {
                            ui.set_min_width(250.0);
                            // Capture the real checkbox's measured response area.
                            let ack = ui.scope(|ui| {
                                confirmation_checkbox(ui, &mut self.ack, "I reviewed the fixture.")
                            });
                            self.ack_rect = Some(ack.response.rect);
                            ui.horizontal(|ui| {
                                let cancel = secondary_button(ui, "Cancel");
                                let confirm = danger_button(ui, "Delete fixture", self.ack);
                                if cancel.clicked() {
                                    self.open = false;
                                } else if confirm.clicked() && self.ack {
                                    self.accepts += 1;
                                    self.open = false;
                                }
                                self.cancel = Some(cancel);
                                self.confirm = Some(confirm);
                            });
                        });
                    if response.should_close() {
                        self.open = false;
                    }
                }
            });
            out.drop_without_applying_deltas();
        }

        fn key(&mut self, ctx: &egui::Context, key: egui::Key) {
            self.frame(ctx, vec![keyboard_event(key, true)]);
            self.frame(ctx, vec![keyboard_event(key, false)]);
        }

        fn click(&mut self, ctx: &egui::Context, pos: egui::Pos2) {
            self.frame(ctx, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(
                    ctx,
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                );
            }
        }
    }

    #[test]
    fn actual_keyboard_opening_is_not_confirmation_and_escape_cancels() {
        let ctx = test_context();
        let mut state = ModalProbe::new();
        state.frame(&ctx, vec![]);
        state.opener.as_ref().unwrap().request_focus();
        state.frame(&ctx, vec![]);
        assert!(state.opener.as_ref().unwrap().has_focus());

        state.frame(&ctx, vec![keyboard_event(egui::Key::Enter, true)]);
        assert!(state.open);
        assert_eq!(state.opens, 1);
        assert!(
            !state.rendered,
            "the opening Enter must not be replayed inside the dialog"
        );
        assert_eq!(state.accepts, 0);

        state.frame(&ctx, vec![keyboard_event(egui::Key::Enter, false)]);
        assert!(state.rendered);
        assert!(!state.confirm.as_ref().unwrap().enabled());
        state.key(&ctx, egui::Key::Escape);
        assert!(!state.open);
        assert_eq!(state.accepts, 0);
    }

    #[test]
    fn actual_disabled_confirmation_rejects_enter_and_pointer_until_acknowledged() {
        let ctx = test_context();
        let mut state = ModalProbe::new();
        state.frame(&ctx, vec![]);
        state.click(&ctx, state.opener.as_ref().unwrap().rect.center());
        state.frame(&ctx, vec![]);
        state.frame(&ctx, vec![]);
        assert!(state.open && state.rendered);

        let confirm = state.confirm.as_ref().unwrap().clone();
        assert!(!confirm.enabled());
        confirm.request_focus();
        state.key(&ctx, egui::Key::Enter);
        assert!(state.open);
        assert_eq!(state.accepts, 0);
        state.click(&ctx, state.confirm.as_ref().unwrap().rect.center());
        assert!(state.open && !state.ack);
        assert_eq!(state.accepts, 0);

        state.click(&ctx, state.ack_rect.unwrap().center());
        assert!(state.ack);
        assert!(state.confirm.as_ref().unwrap().enabled());
        state.click(&ctx, state.confirm.as_ref().unwrap().rect.center());
        assert!(!state.open);
        assert_eq!(
            state.accepts, 1,
            "the explicit confirmed action fires exactly once"
        );
    }

    #[test]
    fn modal_backdrop_and_focused_cancel_do_not_trigger_actions() {
        let ctx = test_context();
        let mut state = ModalProbe::new();
        state.frame(&ctx, vec![]);
        state.click(&ctx, state.opener.as_ref().unwrap().rect.center());
        state.frame(&ctx, vec![]);
        state.frame(&ctx, vec![]);
        assert!(state.open);
        // A click over the old opener is handled by the modal backdrop.
        state.click(&ctx, state.opener.as_ref().unwrap().rect.center());
        assert!(!state.open);
        assert_eq!(state.opener_clicks, 1);
        assert_eq!(state.accepts, 0);

        // Deliberate keyboard cancellation must stay safe even after acknowledgement.
        state.frame(&ctx, vec![]);
        state.click(&ctx, state.opener.as_ref().unwrap().rect.center());
        state.frame(&ctx, vec![]);
        state.frame(&ctx, vec![]);
        state.click(&ctx, state.ack_rect.unwrap().center());
        assert!(state.ack);
        state.cancel.as_ref().unwrap().request_focus();
        state.frame(&ctx, vec![]);
        assert!(state.cancel.as_ref().unwrap().has_focus());
        state.key(&ctx, egui::Key::Enter);
        assert!(!state.open);
        assert_eq!(state.accepts, 0);
    }

    #[test]
    fn opening_event_cannot_confirm_even_in_a_second_pass_of_same_frame() {
        let ctx = test_context();
        let out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!modal_ready(ui.ctx(), "a", false, true));
            assert!(!modal_ready(ui.ctx(), "a", true, true));
            assert!(modal_ready(ui.ctx(), "other", true, true));
        });
        out.drop_without_applying_deltas();
        let out = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(modal_ready(ui.ctx(), "a", true, true));
            assert!(!modal_ready(ui.ctx(), "a", true, false));
            assert!(!modal_ready(ui.ctx(), "a", false, true));
        });
        out.drop_without_applying_deltas();
    }

    #[test]
    fn localized_action_buttons_keep_distinct_hitboxes_at_compact_width() {
        // No app, Windows API, configuration, file access or mutation worker.
        for width in [340.0, 480.0, 720.0] {
            for names in [
                ["Новый раздел", "Новое значение", "Удалить выбранный раздел"],
                ["New key", "New value", "Delete the selected registry key"],
            ] {
                let ctx = test_context();
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        Vec2::new(width, 420.0),
                    )),
                    ..Default::default()
                };
                let output = ctx.run_ui(input, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let rects = [
                            secondary_button(ui, names[0]).rect,
                            secondary_button(ui, names[1]).rect,
                            danger_button(ui, names[2], true).rect,
                        ];
                        for (index, rect) in rects.iter().enumerate() {
                            assert!(
                                rect.right() <= ui.clip_rect().right() + 1.0,
                                "{names:?}: {rect:?}"
                            );
                            assert!(rect.height() >= 26.0);
                            for other in &rects[index + 1..] {
                                assert!(
                                    !rect.intersects(*other),
                                    "Overlapping action hitboxes: {rect:?} and {other:?}"
                                );
                            }
                        }
                    });
                });
                output.drop_without_applying_deltas();
            }
        }
    }

    #[test]
    fn wrapped_row_keeps_action_and_following_row_separate() {
        let ctx = test_context();
        let output = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(340.0, 600.0))), ..Default::default() }, |ui| {
            let first = selectable_row(ui, "", "Длинное название для проверки параметров автозагрузки", "A long explanation that includes its original path and wraps to multiple lines instead of overlapping the next selectable entry.", false, true, ACCENT, Some("123.45 GiB"));
            let second = selectable_row(ui, "", "Second entry", "Separate action", false, true, ACCENT, None);
            assert!(first.rect.bottom() <= second.rect.top());
            assert!(first.rect.right() <= ui.clip_rect().right() + 1.0);
            assert!(!first.rect.intersects(second.rect));
        });
        output.drop_without_applying_deltas();
    }
}
