use egui::{CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Stroke, Ui};
use egui_phosphor::regular as ph;

use crate::{
    app::Page,
    config::{self, Settings},
    core::schedule_state::{Draft, ScheduleState},
    i18n::{self, tr},
    theme::*,
    ui::{common, widgets},
};

pub(crate) fn show(
    ui: &mut Ui,
    settings: &mut Settings,
    schedule: &mut ScheduleState,
    elevated: bool,
) -> bool {
    common::page_header(ui, Page::Settings);
    schedule.ensure_checked();
    let mut apply = false;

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
                ui.add_enabled(
                    !schedule.is_applying() && schedule.settings_verified,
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
            ui.add_enabled_ui(!schedule.is_applying() && schedule.settings_verified, |ui| {
            egui::ComboBox::from_id_salt("lang-select")
                .selected_text(i18n::Lang::from_code(&settings.lang).label())
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut settings.lang, "ru".to_owned(), "Русский");
                    ui.selectable_value(&mut settings.lang, "en".to_owned(), "English");
                });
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

    match schedule_panel(ui, settings, schedule, elevated) {
        ScheduleAction::Apply => apply = true,
        ScheduleAction::Refresh => schedule.refresh(),
        ScheduleAction::None => {},
    }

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
    apply
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScheduleAction {
    None,
    Apply,
    Refresh,
}

fn schedule_panel(
    ui: &mut Ui,
    settings: &Settings,
    schedule: &mut ScheduleState,
    elevated: bool,
) -> ScheduleAction {
    let mut action = ScheduleAction::None;
    card(
        ui,
        tr("Фоновая очистка", "Background cleanup"),
        |ui| {
            ui.label(
            RichText::new(
                tr("Фоновая очистка без повышения прав: только временные файлы профиля старше 7 дней и проверенные кэши браузеров/шейдеров. Системные файлы, дампы, загрузки, корзина, карантин и офлайн-данные приложений не затрагиваются.", "Background cleanup runs without elevation. It handles profile temporary files older than 7 days and reviewed browser/shader caches only. System files, dumps, downloads, the Recycle Bin, quarantine and offline app data are excluded."),
            )
            .font(font(10.0))
            .color(TEXT_MUTED),
        );
            ui.add_space(10.0);

            let saved = Draft::from_settings(settings);
            if schedule.settings_verified {
                ui.label(
                    RichText::new(format!(
                        "{}: {} / {}",
                        tr(
                            "Последнее подтверждённое разрешение ChipClean (день / вход)",
                            "Last confirmed ChipClean permission (daily / logon)"
                        ),
                        if saved.daily {
                            tr("Вкл.", "On")
                        } else {
                            tr("Выкл.", "Off")
                        },
                        if saved.logon {
                            tr("Вкл.", "On")
                        } else {
                            tr("Выкл.", "Off")
                        },
                    ))
                    .font(font(10.0))
                    .color(TEXT_MUTED),
                );
            } else {
                ui.label(
                    RichText::new(tr(
                        "Сохранённое разрешение ChipClean не подтверждено.",
                        "Saved ChipClean permission is not verified.",
                    ))
                    .color(WARNING),
                );
            }
            ui.add_enabled_ui(!schedule.is_busy() && elevated && schedule.settings_verified, |ui| {
            ui.label(tr("Черновик расписания", "Schedule draft"));
            ui.checkbox(&mut schedule.draft.daily, tr("Включить ежедневную очистку", "Enable daily cleanup"));
            ui.add_space(6.0);
            ui.checkbox(&mut schedule.draft.logon, tr("При входе в систему", "At logon"));
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(tr("Время запуска", "Start time"));
                ui.add(egui::Slider::new(&mut schedule.draft.hour, 0..=23).fixed_decimals(0).suffix(tr(" ч.", " h")));
                ui.add(egui::Slider::new(&mut schedule.draft.minute, 0..=59).fixed_decimals(0).suffix(tr(" мин.", " min")));
            });
            ui.label(RichText::new(tr(
                "Применение сначала сохраняет запрет на обе автоматические очистки. Если изменение задач не подтверждено, приложение не включает очистку заново. Старые распознанные задачи могут быть заменены или удалены.",
                "Apply first saves both unattended-cleanup permissions as off. If task changes cannot be verified, the app does not enable cleanup again. Recognized old tasks may be replaced or removed.",
            )).font(font(10.0)).color(TEXT_MUTED));
            ui.horizontal_wrapped(|ui| {
                if widgets::secondary_button(ui, tr("Применить расписание", "Apply schedule")).clicked() { action = ScheduleAction::Apply; }
                if widgets::secondary_button(ui, tr("Отменить черновик", "Discard draft")).clicked() { schedule.draft = saved; }
            });
        });
            if !elevated {
                ui.label(tr(
                    "Для изменения расписания нужны права администратора",
                    "Changing the schedule requires administrator privileges",
                ));
            }
            ui.add_space(8.0);
            if !schedule.is_busy()
                && widgets::secondary_button_icon(
                    ui,
                    tr("Обновить статус задач", "Refresh task status"),
                    ph::ARROW_CLOCKWISE,
                )
                .clicked()
            {
                action = ScheduleAction::Refresh;
            }
            if schedule.is_busy() {
                ui.spinner();
                ui.label(if schedule.is_applying() {
                    tr("Проверка и применение…", "Applying and verifying…")
                } else {
                    tr("Проверка статуса…", "Checking task status…")
                });
            }
            if let Some(obs) = &schedule.observation {
                ui.label(format!(
                    "{} {}",
                    tr("Последняя проверка:", "Last checked:"),
                    obs.time
                ));
                for (label, observed) in [
                    (tr("Ежедневная задача", "Daily task"), &obs.daily),
                    (tr("Задача при входе", "Logon task"), &obs.logon),
                ] {
                    let (status, color) = match observed {
                        Ok(Some(task)) if task.legacy => (
                            tr(
                                "Старая задача; проверьте её",
                                "Legacy task; review required",
                            ),
                            WARNING,
                        ),
                        Ok(Some(task)) if task.enabled => (tr("Активна", "Active"), SUCCESS),
                        Ok(Some(_)) => (
                            tr("Выключена в планировщике", "Disabled in Task Scheduler"),
                            TEXT_DIM,
                        ),
                        Ok(None) => (tr("Не создана", "Not registered"), TEXT_DIM),
                        Err(_) => (tr("Неизвестно", "Unknown"), WARNING),
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(label).font(font(9.5)).color(TEXT_DIM));
                        widgets::badge(ui, status, color);
                        if let Ok(Some(task)) = observed
                            && let Some((h, m)) = task.daily_time
                        {
                            ui.label(format!("{h:02}:{m:02}"));
                        }
                    });
                    if let Err(detail) = observed {
                        ui.collapsing(
                            tr("Причина неизвестного статуса", "Why status is unknown"),
                            |ui| {
                                ui.label(detail);
                            },
                        );
                    }
                }
                if schedule.settings_verified && !saved.matches(obs) {
                    ui.label(
                        RichText::new(tr(
                            "Сохранённое разрешение и проверенные задачи не совпадают.",
                            "Saved permission and observed tasks differ.",
                        ))
                        .color(WARNING),
                    );
                }
            } else {
                ui.label(tr(
                    "Статус задач не подтверждён",
                    "Task status is unverified",
                ));
            }
            if let Some(message) = &schedule.message {
                ui.add(egui::Label::new(message).wrap());
            }
            ui.label(RichText::new(tr(
            "Неподтверждённые или чужие задачи не удаляются. Проверьте владельца и действие в Планировщике заданий. Старые задачи не меняются при открытии этой страницы.",
            "Unverified or foreign tasks are not removed. Check their owner and action in Task Scheduler. Opening this page does not change legacy tasks.",
        )).font(font(9.5)).color(TEXT_DIM));
        },
    );
    action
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

#[cfg(test)]
mod schedule_ui_tests {
    use super::*;
    fn label_center(
        output: &egui::FullOutput,
        labels: &[&str],
        screen: egui::Rect,
    ) -> Option<egui::Pos2> {
        fn find(
            shape: &egui::epaint::Shape,
            clip: egui::Rect,
            labels: &[&str],
        ) -> Option<egui::Pos2> {
            match shape {
                egui::epaint::Shape::Vec(children) => {
                    children.iter().find_map(|child| find(child, clip, labels))
                }
                egui::epaint::Shape::Text(text) => {
                    let rect = text.visual_bounding_rect();
                    (labels
                        .iter()
                        .any(|label| text.galley.job.text.trim().ends_with(label))
                        && clip.contains_rect(rect))
                    .then_some(rect.center())
                }
                _ => None,
            }
        }
        output
            .shapes
            .iter()
            .find_map(|item| find(&item.shape, item.clip_rect.intersect(screen), labels))
    }

    #[test]
    fn editing_the_schedule_checkbox_does_not_apply_or_start_a_task_worker() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts
            .families
            .insert(egui::FontFamily::Name("semibold".into()), proportional);
        ctx.set_fonts(fonts);
        let settings = Settings::default();
        let mut state = ScheduleState::new(&settings);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 660.0));
        let mut time = 0.0;
        let mut frame = |state: &mut ScheduleState, events: Vec<egui::Event>| {
            time += 0.1;
            let mut action = ScheduleAction::None;
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    action = schedule_panel(ui, &settings, state, true);
                },
            );
            assert_eq!(action, ScheduleAction::None);
            output
        };
        for _ in 0..3 {
            frame(&mut state, vec![]).drop_without_applying_deltas();
        }
        let output = frame(&mut state, vec![]);
        let pos = label_center(
            &output,
            &["Включить ежедневную очистку", "Enable daily cleanup"],
            screen,
        )
        .expect("daily checkbox label");
        output.drop_without_applying_deltas();
        for pressed in [true, false] {
            frame(
                &mut state,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            )
            .drop_without_applying_deltas();
        }
        assert!(state.draft.daily);
        assert!(!settings.background_cleanup_enabled && !state.is_busy());
    }
}
