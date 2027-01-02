use egui::{CornerRadius, Frame, Margin, RichText, Stroke, Ui};

use crate::{
    app::Page,
    i18n::{Lang, LocalizedCopy, MessageTone, UiMessage, current, t, tr},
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
                "Автозагрузка: Run/RunOnce и папки автозагрузки доступны для просмотра в окне администратора. Изменения задач и служб требуют проверки точной конфигурации.",
                "Личные данные: проверка истории браузеров, недавних документов и списков файлов. История Firefox и записи реестра здесь доступны только для просмотра.",
                "Правила сообщества: проверка по дополнительной базе winapp2.ini. Поддерживаются не все правила; проверяйте список найденных объектов.",
                "Твики: текущий устаревший каталог доступен только для просмотра. Изменение настроек отключено; старые резервные копии сохранены.",
                "Фоновая очистка: необязательная задача планировщика без интерактивного подтверждения при каждом запуске. Область ограничена временными файлами профиля старше семи дней и проверенными кэшами.",
                "Экспресс-проверка: запуск проверки файлов системы, личных данных и автозагрузки одной кнопкой.",
                "Анализ диска: крупнейшие доступные файлы; итог — сумма размеров прочитанных файлов, а не занятое место.",
            ],
        ),
        Lang::En => (
            "What ChipClean does",
            vec![
                "System cleanup: temporary files, caches, logs, error reports, Windows updates, Recycle Bin, downloads.",
                "Registry: check, editor with search and replace, .reg import with preview, snapshots and rollback.",
                "Startup: Run/RunOnce and startup folders are read-only in the administrator window. Task and service changes require an exact configuration review.",
                "Privacy: inspect browser history, recent documents and file lists. Firefox history and registry records are read-only here.",
                "Community rules: scan using the optional winapp2.ini database. Not all rules are supported; review the reported items.",
                "Tweaks: the current legacy catalogue is read-only. Settings cannot be changed here; existing backups are preserved.",
                "Background cleanup: an optional scheduled task without an interactive confirmation at each run. Its scope is limited to profile temporary files older than seven days and reviewed caches.",
                "Express check: scan system files, privacy data and startup together.",
                "Disk analysis: largest readable files; totals sum all readable file sizes, not allocated disk space.",
            ],
        ),
    };

    let (safety_title, safety_lines) = match lang {
        Lang::Ru => (
            "Меры безопасности",
            vec![
                "Проверяйте журнал операций после изменений реестра и файлов.",
                "Файл .reg не восстанавливает личные файлы или исходные права разделов. Перед изменениями проверьте доступность и назначение резервной копии.",
                "Перед ручной очисткой проверяйте предпросмотр и подтверждение. Фоновая очистка выполняется без участия пользователя.",
                "Только проверка не удаляет данные. Результат эвристического поиска не доказывает, что объект безопасно удалить.",
            ],
        ),
        Lang::En => (
            "Safety controls",
            vec![
                "Review the operations journal after registry and file changes.",
                ".reg files do not restore personal files or original registry key permissions. Check the backup and its scope before applying changes.",
                "Review the preview and confirmation before manual cleanup. Background cleanup is unattended.",
                "A scan alone does not delete data. A heuristic match does not prove that an item is safe to remove.",
            ],
        ),
    };

    let (license_title, license_lines) = match lang {
        Lang::Ru => (
            "Лицензия",
            vec![
                "Собственный код ChipClean распространяется по Apache-2.0.",
                "Происхождение и условия использования сторонних правил требуют отдельной проверки.",
                "Используйте на свой риск; проверяйте выбранные секции очистки.",
            ],
        ),
        Lang::En => (
            "License",
            vec![
                "ChipClean's own code is licensed under Apache-2.0.",
                "The provenance and usage terms of third-party rules require separate review.",
                "Use at your own risk; review selected cleanup sections.",
            ],
        ),
    };

    card(ui, what_title, &what_lines);
    card(ui, safety_title, &safety_lines);
    card(ui, license_title, &license_lines);

    ui.add_space(6.0);
    guide_action(ui);

        });
}

#[derive(Clone)]
struct GuideFeedback {
    path: Option<std::path::PathBuf>,
    message: UiMessage,
}

fn guide_action(ui: &mut Ui) {
    let id = egui::Id::new("help-guide-feedback");
    if ui.button(t("open_guide")).clicked() {
        let feedback = match crate::core::guide::generate_guide() {
            Ok(guide) => guide_open_feedback(guide.open_folder()),
            Err(err) => guide_generation_failed(err.to_string()),
        };
        ui.ctx().data_mut(|data| data.insert_temp(id, feedback));
    }
    if let Some(feedback) = ui.ctx().data(|data| data.get_temp::<GuideFeedback>(id)) {
        // This is the locale at render time, not when the guide was generated.
        let lang = current();
        let color = match feedback.message.tone() {
            MessageTone::Success => SUCCESS,
            MessageTone::Warning => WARNING,
            MessageTone::Error => ERROR_TEXT,
        };
        ui.colored_label(color, feedback.message.text(lang));
        if let Some(detail) = feedback.message.technical_detail() {
            ui.label(
                RichText::new(lang.pick("Технические детали", "Technical details"))
                    .font(font_semibold(10.0))
                    .color(TEXT_MUTED),
            );
            ui.add(egui::Label::new(detail).wrap().selectable(true));
        }
        if let Some(path) = feedback.path {
            let display = path.display().to_string();
            ui.label(&display);
            if ui.button(tr("Скопировать путь", "Copy path")).clicked() {
                ui.ctx().copy_text(display);
            }
        }
    }
}

fn guide_generation_failed(detail: String) -> GuideFeedback {
    GuideFeedback {
        path: None,
        message: UiMessage::new(
            MessageTone::Error,
            LocalizedCopy::new(
                "Не удалось создать руководство.",
                "Could not create the guide.",
            ),
        )
        .with_technical_detail(detail),
    }
}

fn guide_open_feedback(result: anyhow::Result<std::path::PathBuf>) -> GuideFeedback {
    match result {
        Ok(actual_path) => GuideFeedback {
            path: Some(actual_path),
            message: UiMessage::new(
                MessageTone::Success,
                LocalizedCopy::new(
                    "Руководство создано. Откройте HTML-файл в папке.",
                    "Guide created. Open the HTML file from its folder.",
                ),
            ),
        },
        Err(err) => GuideFeedback {
            path: None,
            message: UiMessage::new(
                MessageTone::Warning,
                LocalizedCopy::new(
                    "Руководство записано, но его проверенную папку не удалось открыть.",
                    "The guide was written, but its verified folder could not be opened.",
                ),
            )
            .with_technical_detail(err.to_string()),
        },
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_guide_handoff_does_not_offer_a_path_to_copy() {
        let feedback = guide_open_feedback(Err(anyhow::anyhow!("fixture detail")));
        assert_eq!(feedback.message.tone(), MessageTone::Warning);
        assert!(feedback.path.is_none());
        for lang in [Lang::Ru, Lang::En] {
            assert!(
                feedback
                    .message
                    .text(lang)
                    .contains(lang.pick("записано", "written"))
            );
            assert!(!feedback.message.text(lang).contains("fixture detail"));
            assert_eq!(feedback.message.technical_detail(), Some("fixture detail"));
        }
    }

    #[test]
    fn stored_guide_success_uses_current_language_and_exact_path() {
        let path = std::path::PathBuf::from(r"D:\fixture\guide.html");
        let feedback = guide_open_feedback(Ok(path.clone()));
        assert_eq!(feedback.message.tone(), MessageTone::Success);
        assert_eq!(feedback.message.technical_detail(), None);
        for lang in [Lang::Ru, Lang::En, Lang::Ru] {
            assert!(
                feedback
                    .message
                    .text(lang)
                    .contains(lang.pick("Руководство создано", "Guide created"))
            );
            assert_eq!(feedback.path.as_ref(), Some(&path));
        }
    }

    #[test]
    fn generation_failure_preserves_raw_detail_without_path_or_success() {
        let detail = "ERROR_ACCESS_DENIED: путь недоступен";
        let feedback = guide_generation_failed(detail.to_owned());
        assert_eq!(feedback.message.tone(), MessageTone::Error);
        assert!(feedback.path.is_none());
        for lang in [Lang::Ru, Lang::En] {
            assert!(
                feedback
                    .message
                    .text(lang)
                    .contains(lang.pick("Не удалось", "Could not"))
            );
            assert!(!feedback.message.text(lang).contains(detail));
            assert_eq!(feedback.message.technical_detail(), Some(detail));
        }
    }
}
