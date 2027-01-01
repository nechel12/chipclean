use egui::{CornerRadius, Frame, Margin, RichText, Stroke, Ui};

use crate::{
    app::Page,
    i18n::{Lang, current, t},
    theme::*,
    ui::common,
};

pub fn show(ui: &mut Ui) {
    common::page_header(ui, Page::Help);

    egui::ScrollArea::vertical()
        .id_salt("help-page")
        .auto_shrink([false, false])
        .show(ui, |ui| {

    let lang = current();

    let (what_title, what_lines) = match lang {
        Lang::Ru => (
            "Что умеет ChipClean",
            vec![
                "Очистка системы: временные файлы, кэши, логи, отчёты об ошибках, обновления Windows, корзина, загрузки.",
                "Реестр: проверка, редактор с поиском и заменой, импорт .reg с предпросмотром, снимки и откат.",
                "Автозагрузка: Run/RunOnce, папки автозагрузки, задачи планировщика, службы — с отключением и карантином.",
                "Личные данные: история браузеров, недавние документы и списки файлов.",
                "Чистка сообществом: правила winapp2.ini с обновлением базы из интернета.",
                "Твики: настройки Windows и резервные копии .reg.",
                "Фоновая очистка: ежедневная задача и проверка при входе через Планировщик.",
                "Экспресс-проверка: один запуск всех сканов.",
                "Анализ диска: крупнейшие доступные файлы и оценка объёма.",
            ],
        ),
        Lang::En => (
            "What ChipClean does",
            vec![
                "System cleanup: temporary files, caches, logs, error reports, Windows updates, Recycle Bin, downloads.",
                "Registry: check, editor with search and replace, .reg import with preview, snapshots and rollback.",
                "Startup: Run/RunOnce, startup folders, Task Scheduler tasks, services — disable with quarantine.",
                "Privacy: browser history, recent documents and file lists.",
                "Community cleanup: winapp2.ini rules with online database updates.",
                "Tweaks: Windows settings and .reg backups.",
                "Background cleanup: daily task and logon check via Task Scheduler.",
                "Express check: run all scans with one button.",
                "Disk analysis: largest accessible files and estimated size.",
            ],
        ),
    };

    let (safety_title, safety_lines) = match lang {
        Lang::Ru => (
            "Меры безопасности",
            vec![
                "Проверяйте журнал операций после изменений реестра и файлов.",
                "Перед применением твиков проверьте, что резервная копия доступна.",
                "Перед ручной очисткой проверяйте предпросмотр и подтверждение. Фоновая очистка выполняется без участия пользователя.",
                "База правил скачивается при обновлении. Проверьте происхождение правил перед использованием.",
            ],
        ),
        Lang::En => (
            "Safety controls",
            vec![
                "Review the operations journal after registry and file changes.",
                "Check that a backup is available before applying tweaks.",
                "Review the preview and confirmation before manual cleanup. Background cleanup is unattended.",
                "Rule updates download the database. Review the source of the rules before using them.",
            ],
        ),
    };

    let (license_title, license_lines) = match lang {
        Lang::Ru => (
            "Лицензия",
            vec![
                "ChipClean — свободная программа (Apache-2.0).",
                "Происхождение и условия использования сторонних правил требуют отдельной проверки.",
                "Используйте на свой риск; проверяйте выбранные секции очистки.",
            ],
        ),
        Lang::En => (
            "License",
            vec![
                "ChipClean is free software (Apache-2.0).",
                "The provenance and usage terms of third-party rules require separate review.",
                "Use at your own risk; review selected cleanup sections.",
            ],
        ),
    };

    card(ui, what_title, &what_lines);
    card(ui, safety_title, &safety_lines);
    card(ui, license_title, &license_lines);

    ui.add_space(6.0);
    if ui.button(t("open_guide")).clicked()
        && let Err(err) = crate::core::guide::open_guide()
    {
        tracing::warn!(%err, "failed to open guide");
    }

        });
}

fn card(ui: &mut Ui, title: &str, lines: &[&str]) {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().interact_size.y = 20.0;
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(RichText::new(title).font(font_semibold(14.0)).color(TEXT));
            ui.add_space(10.0);
            for line in lines {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("•").font(font(11.0)).color(ACCENT));
                    ui.add(
                        egui::Label::new(RichText::new(*line).font(font(12.0)).color(TEXT_MUTED))
                            .wrap(),
                    );
                });
                ui.add_space(4.0);
            }
        });
    ui.add_space(12.0);
}
