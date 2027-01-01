use egui::{CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Stroke, Ui};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    config::{self, Settings},
    i18n::{self, tr},
    theme::*,
    ui::{common, widgets},
};

pub fn show(ui: &mut Ui, settings: &mut Settings) {
    common::page_header(ui, Page::Settings);

    egui::ScrollArea::vertical()
        .id_salt("settings-page")
        .auto_shrink([false, false])
        .show(ui, |ui| {
        ui.columns(2, |columns| {
        card(
            &mut columns[0],
            tr("Правила «Загрузок»", "Downloads rules"),
            |ui| {
                ui.label(
                    RichText::new(tr("Удалять только файлы старше", "Delete only files older than"))
                        .font(font(10.5))
                        .color(TEXT_MUTED),
                );
                ui.add_space(6.0);
                ui.add(
                    egui::Slider::new(&mut settings.downloads_older_than_days, 1..=365)
                        .suffix(tr(" дн.", " d")),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        tr("Файлы моложе выбранного срока исключаются из сканирования загрузок.", "Files newer than the selected age are excluded from the Downloads scan."),
                    )
                    .font(font(9.5))
                    .color(TEXT_DIM),
                );
            },
        );

        card(
            &mut columns[0],
            tr("Меры безопасности", "Safety controls"),
            |ui| {
                rule_row(ui, tr("Ручная очистка: проверьте выбор", "Manual cleanup: review the selection before deleting"));
                rule_row(ui, tr("Загрузки: отдельный шаг подтверждения", "Downloads: separate confirmation"));
                rule_row(ui, tr("Корзина и карантин: отдельный шаг", "Recycle Bin and quarantine: separate confirmation"));
                rule_row(ui, tr("Задачи и службы: подтверждение перед изменением", "Tasks and services: confirm changes"));
                rule_row(ui, tr("Проверяйте журнал операций", "Review the operations journal"));
            },
        );

        card(&mut columns[0], i18n::t("language"), |ui| {
            egui::ComboBox::from_id_salt("lang-select")
                .selected_text(i18n::Lang::from_code(&settings.lang).label())
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut settings.lang, "ru".to_owned(), "Русский");
                    ui.selectable_value(&mut settings.lang, "en".to_owned(), "English");
                });
            ui.add_space(6.0);
            ui.label(
                RichText::new(i18n::t("beta_note"))
                    .font(font(9.0))
                    .color(TEXT_DIM),
            );
        });

        card(&mut columns[1], tr("Профиль очистки", "Cleanup profile"), |ui| {
            let profile = crate::win::profile::current();
            ui.label(
                RichText::new(tr("Пользователь", "User"))
                    .font(font(9.5))
                    .color(TEXT_DIM),
            );
            ui.label(
                RichText::new(&profile.user)
                    .font(font(10.0))
                    .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            ui.label(RichText::new(tr("Профиль", "Profile")).font(font(9.5)).color(TEXT_DIM));
            ui.label(
                RichText::new(&profile.path)
                    .font(font(9.0))
                    .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    tr("Личные данные, «Загрузки» и корзина чистятся для этого профиля. \
                     При запуске под другой учётной записью (UAC) это профиль администратора.", "Privacy, Downloads and Recycle Bin cleanup target this profile. If UAC selects a different account, this is the administrator's profile."),
                )
                .font(font(9.0))
                .color(TEXT_DIM),
            );
        });

        card(&mut columns[1], tr("Данные приложения", "Application data"), |ui| {
            ui.label(RichText::new(tr("Настройки", "Settings")).font(font(9.5)).color(TEXT_DIM));
            ui.label(
                RichText::new(config::settings_path().display().to_string())
                    .font(font(9.0))
                    .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            ui.label(RichText::new(tr("Журналы", "Logs")).font(font(9.5)).color(TEXT_DIM));
            ui.label(
                RichText::new(config::log_dir().display().to_string())
                    .font(font(9.0))
                    .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(tr("Журнал операций", "Operations journal"))
                    .font(font(9.5))
                    .color(TEXT_DIM),
            );
            ui.label(
                RichText::new(config::journal_path().display().to_string())
                    .font(font(9.0))
                    .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(tr("Бэкапы реестра", "Registry backups"))
                    .font(font(9.5))
                    .color(TEXT_DIM),
            );
            ui.label(
                RichText::new(config::backups_dir().display().to_string())
                    .font(font(9.0))
                    .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(tr("Состояние служб", "Service state"))
                    .font(font(9.5))
                    .color(TEXT_DIM),
            );
            ui.label(
                RichText::new(config::disabled_services_path().display().to_string())
                    .font(font(9.0))
                    .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(tr("Карантин автозагрузки", "Startup quarantine"))
                    .font(font(9.5))
                    .color(TEXT_DIM),
            );
            ui.label(
                RichText::new(config::startup_quarantine_dir().display().to_string())
                    .font(font(9.0))
                    .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new(tr("Карантин следов", "Trace quarantine"))
                    .font(font(9.5))
                    .color(TEXT_DIM),
            );
            ui.label(
                RichText::new(config::traces_quarantine_dir().display().to_string())
                    .font(font(9.0))
                    .color(TEXT_MUTED),
            );
            ui.add_space(10.0);

            if ui.button(tr("Открыть настройки", "Open settings folder")).clicked() {
                open_dir(&config::config_dir());
            }
            ui.add_space(6.0);
            if ui.button(tr("Открыть логи", "Open logs")).clicked() {
                open_dir(&config::log_dir());
            }
            ui.add_space(6.0);
            if ui.button(tr("Открыть бэкапы", "Open backups")).clicked() {
                open_dir(&config::backups_dir());
            }
            ui.add_space(6.0);
            if ui.button(tr("Карантин автозагрузки", "Startup quarantine")).clicked()
            {
                open_dir(&config::startup_quarantine_dir());
            }
            ui.add_space(6.0);
            if ui.button(tr("Карантин следов", "Trace quarantine")).clicked() {
                open_dir(&config::traces_quarantine_dir());
            }
        });

        card(&mut columns[1], tr("О программе", "About"), |ui| {
            ui.label(
                RichText::new(format!("ChipClean {}", env!("CARGO_PKG_VERSION")))
                    .font(font_semibold(14.0))
                    .color(TEXT),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new(tr("Очистка и анализ Windows", "Windows cleanup and analysis"))
                    .font(font(10.0))
                    .color(TEXT_MUTED),
            );
            ui.add_space(12.0);
            about_line(ui, "Rust 2024 · eframe/egui");
            about_line(ui, "Windows 10/11 x64 · UAC");
            about_line(ui, "Apache-2.0");
        });
    });

    card(ui, tr("Фоновая очистка", "Background cleanup"), |ui| {
        ui.label(
            RichText::new(
                tr("Фоновая очистка без повышения прав: только временные файлы профиля старше 7 дней и проверенные кэши браузеров/шейдеров. Системные файлы, дампы, загрузки, корзина, карантин и офлайн-данные приложений не затрагиваются.", "Background cleanup runs without elevation. It handles profile temporary files older than 7 days and reviewed browser/shader caches only. System files, dumps, downloads, the Recycle Bin, quarantine and offline app data are excluded."),
            )
            .font(font(10.0))
            .color(TEXT_MUTED),
        );
        ui.add_space(10.0);

        ui.horizontal(|ui| {
            ui.checkbox(&mut settings.background_cleanup_enabled, tr("Включить ежедневную очистку", "Enable daily cleanup"));
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.checkbox(&mut settings.startup_check_enabled, tr("При входе в систему", "At logon"));
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr("Время запуска", "Start time")).font(font(11.0)).color(TEXT));
            ui.add(
                egui::Slider::new(&mut settings.background_cleanup_hour, 0..=23)
                    .fixed_decimals(0)
                    .suffix(tr(" ч.", " h")),
            );
            ui.add(
                egui::Slider::new(&mut settings.background_cleanup_minute, 0..=59)
                    .fixed_decimals(0)
                    .suffix(tr(" мин.", " min")),
            );
        });

        ui.add_space(8.0);
        for (label, status) in [
            (tr("Ежедневная задача", "Daily task"), crate::core::schedule::is_registered()),
            (tr("Задача при входе", "Logon task"), crate::core::schedule::is_startup_check_registered()),
        ] {
            let (status, color) = match status {
                Ok(Some(true)) => (tr("Активна", "Active"), SUCCESS),
                Ok(Some(false)) => (tr("Выключена в планировщике", "Disabled in Task Scheduler"), TEXT_DIM),
                Ok(None) => (tr("Не создана", "Not registered"), TEXT_DIM),
                Err(err) => {
                    tracing::debug!(%err, "could not read scheduled task");
                    (tr("Неизвестно", "Unknown"), WARNING)
                }
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).font(font(9.5)).color(TEXT_DIM));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    widgets::badge(ui, status, color);
                });
            });
            ui.add_space(4.0);
        }
        ui.add_space(6.0);
        ui.label(
            RichText::new(
                tr("Задачи обновляются при сохранении настроек. При неизвестном статусе проверьте владельца, действие и состояние задачи в Планировщике заданий: старая задача от другой установки могла сохраниться. ChipClean не удаляет задачи с неподтверждённым происхождением.", "Tasks are updated when settings are saved. If the status is unknown, check the task owner, action and state in Task Scheduler: a task from another installation may remain. ChipClean does not remove tasks it cannot identify."),
            )
            .font(font(9.0))
            .color(TEXT_DIM),
        );
    });

    card(ui, tr("Интеграция с Проводником", "File Explorer integration"), |ui| {
        widgets::badge(ui, tr("Только ручной импорт", "Manual import only"), WARNING);
        ui.add_space(8.0);
        ui.label(
            RichText::new(crate::core::shell::unavailable_reason())
                .font(font(10.0))
                .color(TEXT_MUTED),
        );
    });
    });
}

fn card(ui: &mut Ui, title: &str, add_contents: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.label(RichText::new(title).font(font_semibold(12.5)).color(TEXT));
            ui.add_space(12.0);
            add_contents(ui);
        });
    ui.add_space(12.0);
}

fn rule_row(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(ph::CHECK_CIRCLE)
                .font(FontId::new(12.0, FontFamily::Proportional))
                .color(SUCCESS),
        );
        ui.label(RichText::new(text).font(font(9.5)).color(TEXT_MUTED));
    });
    ui.add_space(4.0);
}

fn about_line(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(ph::DOT)
                .font(FontId::new(12.0, FontFamily::Proportional))
                .color(ACCENT),
        );
        ui.label(RichText::new(text).font(font(9.5)).color(TEXT_MUTED));
    });
}

fn open_dir(path: &std::path::Path) {
    if let Err(err) = config::open_dir(path) {
        tracing::warn!(%err, path = %path.display(), "failed to open directory");
    }
}
