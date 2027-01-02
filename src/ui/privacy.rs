use crate::{
    app::Page,
    core::{
        privacy::{DataTarget, PERSONAL_SCAN_ONLY, TargetScan},
        privacy_state::PrivacyState,
    },
    i18n::tr,
    theme::*,
    ui::{common, format, widgets},
};
use egui::{RichText, Ui};
pub fn show(ui: &mut Ui, state: &mut PrivacyState) {
    common::page_header(ui, Page::Privacy);
    egui::ScrollArea::vertical()
        .id_salt("privacy-page")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.label(tr(
                "Этот экран только проверяет данные. Он не удаляет файлы, куки, историю браузера или записи реестра.",
                "This page is read only. It does not erase files, cookies, browsing history or registry records.",
            ));
            ui.label(tr(
                "Историей можно управлять в самом Проводнике или браузере. Если в сборке доступен пользовательский режим, откройте «Пользовательская очистка» для отдельной проверки Recent и списков переходов.",
                "Manage history in File Explorer or your browser. In builds with User Tools, open User cleanup to review Recent shortcuts and Jump Lists separately.",
            ));
            if state.is_scanning() {
                if widgets::secondary_button(ui, tr("Отмена", "Cancel")).clicked() {
                    state.cancel_scan();
                }
            } else if widgets::secondary_button(ui, tr("Проверить", "Scan")).clicked() {
                state.scan();
            }
            if let Some(p) = state.scan_progress() {
                ui.label(crate::trf!(
                    "Проверено: {} из {}",
                    "Scanned: {} of {}",
                    p.done,
                    p.total
                ));
                if let Some(id) = p.current
                    && let Some(t) = state.targets.iter().find(|t| t.id == id)
                {
                    ui.label(&t.title);
                }
            }
            if let Some(m) = &state.message {
                ui.colored_label(if m.is_error { WARNING } else { TEXT }, &m.text);
            }
            for target in &state.targets {
                ui.separator();
                read_only_target_row(
                    ui,
                    target,
                    state.scans.get(&target.id),
                    target.read_only_reason().unwrap_or(PERSONAL_SCAN_ONLY),
                );
            }
        });
}

fn read_only_target_row(ui: &mut Ui, target: &DataTarget, scan: Option<&TargetScan>, reason: &str) {
    use crate::{
        core::privacy::{FIREFOX_MANUAL, PERSONAL_SCAN_ONLY, REGISTRY_READ_ONLY},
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
        PERSONAL_SCAN_ONLY => tr(
            PERSONAL_SCAN_ONLY,
            "Personal data is scan only on this page.",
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
            } else if !target.history.is_empty() {
                ui.label(crate::trf!(
                    "Посещений по данным завершённой проверки: {}",
                    "Visits in the completed scan: {}",
                    scan.history
                ));
            } else {
                ui.label(format::target_scan_summary(Some(scan)));
            }
        }
    }
}
