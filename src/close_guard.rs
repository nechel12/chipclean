//! A normal window close is not permission to detach an in-flight writer.
use egui::{RawInput, ViewportCommand, ViewportEvent, ViewportId};

use crate::{app::Page, i18n::tr};

#[derive(Default)]
pub struct Inventory {
    active: Vec<Page>,
    pending: Vec<Page>,
}
impl Inventory {
    pub fn from_sections<const N: usize>(sections: [(Page, bool, bool); N]) -> Self {
        let mut work = Self::default();
        for (page, active, pending) in sections {
            if active {
                work.active.push(page);
            }
            if pending {
                work.pending.push(page);
            }
        }
        work
    }
    fn describe(pages: &[Page]) -> String {
        pages
            .iter()
            .map(|p| p.label())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
enum Phase {
    #[default]
    Open,
    Holding,
    Exiting,
}
#[derive(Default)]
pub struct CloseGuard {
    phase: Phase,
    // Snapshot actually shown, not merely observed by a hidden logic tick.
    presented_pending: Option<Vec<Page>>,
    observed: Vec<Page>,
    cancel_native: bool,
}

impl CloseGuard {
    pub fn holding(&self) -> bool {
        self.phase == Phase::Holding
    }
    pub fn exiting(&self) -> bool {
        self.phase == Phase::Exiting
    }

    /// raw_input_hook precedes both eframe's visible and occluded logic paths.
    /// Consume a blocked native X here: eframe retains hidden input for its next
    /// visible frame, which must not mistake the original X for a second request.
    pub fn intercept(&mut self, input: &mut RawInput, work: &Inventory) -> bool {
        self.cancel_native = false;
        if input.viewport_id != ViewportId::ROOT || !input.viewport().close_requested() {
            return false;
        }
        let idle = work.active.is_empty();
        let allow = match self.phase {
            Phase::Open => idle && work.pending.is_empty(),
            Phase::Holding => idle && self.presented_pending.as_ref() == Some(&work.pending),
            Phase::Exiting => idle,
        };
        if allow {
            self.phase = Phase::Exiting;
            return false;
        }
        if let Some(viewport) = input.viewports.get_mut(&ViewportId::ROOT) {
            viewport
                .events
                .retain(|event| *event != ViewportEvent::Close);
        }
        for area in &work.active {
            if !self.observed.contains(area) {
                self.observed.push(*area);
            }
        }
        self.cancel_native = true;
        self.phase = Phase::Holding;
        if !idle {
            self.presented_pending = None;
        }
        true
    }

    pub fn apply_native_cancel(&self, ctx: &egui::Context) {
        if self.cancel_native {
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::CancelClose);
        }
    }

    fn presented(&mut self, work: &Inventory) {
        self.presented_pending = work.active.is_empty().then(|| work.pending.clone());
    }

    pub fn stay_open(&mut self) {
        self.phase = Phase::Open;
        self.observed.clear();
        self.presented_pending = None;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, work: &Inventory) {
        use egui::{RichText, ScrollArea};
        // Do not invoke the regular pages behind this screen: several start
        // readers, commit settings, or complete confirmations during rendering.
        ScrollArea::vertical().id_salt("close-review").show(ui, |ui| {
            ui.heading(tr("Закрытие ChipClean", "Closing ChipClean"));
            if !work.active.is_empty() {
                ui.label(tr("Дожидаемся завершения операций. Уже начатые изменения не отменяются.", "Waiting for work to finish. Changes already in progress are not cancelled."));
                ui.label(Inventory::describe(&work.active));
                ui.spinner();
            } else {
                ui.label(tr("Активных операций больше нет. Это не означает, что все они прошли успешно. Оставьте окно открытым, чтобы посмотреть результат, или нажмите × ещё раз для выхода.", "No operations are running. This does not mean they all succeeded. Stay open to review the results, or press × again to exit."));
                if !self.observed.is_empty() {
                    ui.label(crate::trf!("Разделы с результатами: {}", "Review the results in: {}", Inventory::describe(&self.observed)));
                }
            }
            if !work.pending.is_empty() {
                ui.label(RichText::new(tr("При выходе неподтверждённые действия и очередь предпросмотра в этих разделах будут отброшены, а не выполнены:", "Exiting will discard, not apply, unconfirmed actions and queued previews in:")).strong());
                ui.label(Inventory::describe(&work.pending));
            }
            if ui.button(tr("Оставить открытым", "Stay open")).clicked() {
                self.stay_open();
            } else if ui.ctx().input(|i| i.viewport().visible() != Some(false)) {
                self.presented(work);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn work(active: bool, pending: bool) -> Inventory {
        Inventory::from_sections([(Page::RegistryEditor, active, pending)])
    }
    fn with_x() -> RawInput {
        let mut raw = RawInput::default();
        raw.viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .events
            .push(ViewportEvent::Close);
        raw
    }
    fn frame(g: &mut CloseGuard, w: &Inventory) {
        let ctx = egui::Context::default();
        ctx.run_ui(Default::default(), |ui| g.show(ui, w))
            .drop_without_applying_deltas();
    }
    #[test]
    fn idle_close_uses_native_exit_and_does_not_create_a_confirmation() {
        let mut g = CloseGuard::default();
        let mut raw = with_x();
        assert!(!g.intercept(&mut raw, &work(false, false)));
        assert!(raw.viewport().close_requested() && g.exiting() && !g.holding());
    }
    #[test]
    fn original_x_and_extra_x_while_writing_never_count_as_a_terminal_ack() {
        let mut g = CloseGuard::default();
        let mut raw = with_x();
        let working = work(true, false);
        let done = work(false, false);
        assert!(g.intercept(&mut raw, &working));
        assert!(g.holding() && !raw.viewport().close_requested());
        let ctx = egui::Context::default();
        let output = ctx.run_ui(raw.clone(), |ui| {
            g.apply_native_cancel(ui.ctx());
            g.show(ui, &working);
        });
        assert!(
            output.viewport_output[&ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::CancelClose)
        );
        output.drop_without_applying_deltas();
        assert!(g.intercept(&mut with_x(), &working));
        // A minimized logic tick can replay the previous raw input. It cannot
        // close even if the worker has now drained.
        assert!(!g.intercept(&mut raw, &done));
        assert!(!g.exiting());
        assert!(g.intercept(&mut with_x(), &done));
        frame(&mut g, &done);
        let mut second = with_x();
        assert!(!g.intercept(&mut second, &done));
        assert!(g.exiting() && second.viewport().close_requested());
    }
    #[test]
    fn stay_open_preserves_reviews_and_a_changed_scope_must_be_presented_again() {
        let mut g = CloseGuard::default();
        let pending = work(false, true);
        assert!(g.intercept(&mut with_x(), &pending));
        frame(&mut g, &pending);
        let changed = Inventory::from_sections([
            (Page::RegistryEditor, false, true),
            (Page::Rollback, false, true),
        ]);
        assert!(g.intercept(&mut with_x(), &changed));
        g.stay_open();
        assert!(!g.holding() && !g.exiting());
        assert!(g.intercept(&mut with_x(), &changed));
        frame(&mut g, &changed);
        assert!(!g.intercept(&mut with_x(), &changed));
        assert!(g.exiting());
    }
    #[test]
    fn a_terminal_screen_hidden_from_the_user_does_not_authorize_discard() {
        let mut g = CloseGuard::default();
        let pending = work(false, true);
        assert!(g.intercept(&mut with_x(), &pending));
        let ctx = egui::Context::default();
        let mut hidden = RawInput::default();
        hidden
            .viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .occluded = Some(true);
        ctx.run_ui(hidden, |ui| g.show(ui, &pending))
            .drop_without_applying_deltas();
        assert!(g.intercept(&mut with_x(), &pending));
        frame(&mut g, &pending);
        assert!(!g.intercept(&mut with_x(), &pending) && g.exiting());
    }
}
