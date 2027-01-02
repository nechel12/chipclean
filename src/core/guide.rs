//! Современная справка в формате HTML5 (вместо устаревшего CHM).
//!
//! Generates a standalone HTML file in verified application storage.
//! The user opens it from the ordinary desktop rather than the elevated app.

use anyhow::{Context, Result};

use crate::config;
use crate::i18n::{Lang, current};

/// Generate the guide. Never invoke an elevated shell or file association.
pub fn generate_guide() -> Result<GeneratedGuide> {
    let lang = current();
    let html = guide_html(lang);

    let dir = config::log_dir().join("guide");
    let directory =
        config::verified_app_directory(&dir, true)?.context("guide directory unavailable")?;
    let name = format!("chipclean-guide-{}.html", lang.code());
    let path = dir.join(&name);
    crate::core::fs_atomic::write_bytes_atomic(&path, html.as_bytes())
        .with_context(|| format!("не удалось записать {}", path.display()))?;

    Ok(GeneratedGuide {
        directory,
        label: dir,
        name,
    })
}

/// Keep the very same directory pinned until the caller hands it to Explorer.
pub struct GeneratedGuide {
    directory: crate::core::path_guard::GuardedPath,
    label: std::path::PathBuf,
    name: String,
}

impl GeneratedGuide {
    pub fn open_folder(self) -> Result<std::path::PathBuf> {
        let actual = super::uninstall::open_pinned_directory(&self.label, &self.directory)?;
        Ok(actual.join(self.name))
    }
}

fn guide_html(lang: Lang) -> String {
    let (title, intro, sections, safety, license) = match lang {
        Lang::Ru => (
            "ChipClean — Руководство",
            "ChipClean — утилита Windows для поиска и проверки объектов перед очисткой. Загрузка дополнительной базы правил требует подключения к интернету.",
            vec![
                (
                    "Очистка системы",
                    "Временные файлы, кэши, логи, отчёты об ошибках, обновления Windows, корзина, загрузки.",
                ),
                (
                    "Реестр",
                    "Проверка, редактор с поиском и заменой, импорт .reg с предпросмотром, снимки и откат.",
                ),
                (
                    "Автозагрузка",
                    "Run/RunOnce и папки автозагрузки доступны для просмотра в окне администратора. Изменения задач и служб требуют проверки точной конфигурации.",
                ),
                (
                    "Личные данные",
                    "Проверка истории браузеров, недавних документов и списков файлов. История Firefox и записи реестра здесь доступны только для просмотра.",
                ),
                (
                    "Чистка сообществом",
                    "Проверка по дополнительной базе winapp2.ini. Поддерживаются не все правила; проверяйте список найденных объектов.",
                ),
                (
                    "Твики",
                    "Текущий устаревший каталог доступен только для просмотра. Изменение настроек отключено; старые резервные копии сохранены.",
                ),
                (
                    "Фоновая очистка",
                    "Необязательная задача планировщика без интерактивного подтверждения при каждом запуске. Область ограничена временными файлами профиля старше семи дней и проверенными кэшами.",
                ),
                (
                    "Экспресс-проверка",
                    "Проверка файлов системы, личных данных и автозагрузки одной кнопкой.",
                ),
                (
                    "Анализ диска",
                    "Крупнейшие доступные файлы; итог — сумма размеров прочитанных файлов, а не занятое место.",
                ),
            ],
            vec![
                "Проверяйте журнал операций после изменений реестра и файлов.",
                "Файл .reg не восстанавливает личные файлы или исходные права разделов. Перед изменениями проверьте доступность и назначение резервной копии.",
                "Перед ручной очисткой проверяйте предпросмотр и подтверждение. Фоновая очистка выполняется без участия пользователя.",
                "Только проверка не удаляет данные. Результат эвристического поиска не доказывает, что объект безопасно удалить.",
            ],
            vec![
                "Собственный код ChipClean распространяется по Apache-2.0.",
                "Происхождение и условия использования сторонних правил требуют отдельной проверки.",
                "Используйте на свой риск; проверяйте выбранные секции очистки.",
            ],
        ),
        Lang::En => (
            "ChipClean — User Guide",
            "ChipClean is a Windows utility for scanning and reviewing cleanup candidates. Downloading the optional rule database requires an internet connection.",
            vec![
                (
                    "System Cleanup",
                    "Temporary files, caches, logs, error reports, Windows updates, Recycle Bin, downloads.",
                ),
                (
                    "Registry",
                    "Check, editor with search and replace, .reg import with preview, snapshots and rollback.",
                ),
                (
                    "Startup",
                    "Run/RunOnce and startup folders are read-only in the administrator window. Task and service changes require an exact configuration review.",
                ),
                (
                    "Privacy",
                    "Inspect browser history, recent documents and file lists. Firefox history and registry records are read-only here.",
                ),
                (
                    "Community Cleanup",
                    "Scan using the optional winapp2.ini database. Not all rules are supported; review the reported items.",
                ),
                (
                    "Tweaks",
                    "The current legacy catalogue is read-only. Settings cannot be changed here; existing backups are preserved.",
                ),
                (
                    "Background Cleanup",
                    "An optional scheduled task without an interactive confirmation at each run. Its scope is limited to profile temporary files older than seven days and reviewed caches.",
                ),
                (
                    "Express Check",
                    "Scan system files, privacy data and startup together.",
                ),
                (
                    "Disk Analysis",
                    "Largest readable files; totals sum all readable file sizes, not allocated disk space.",
                ),
            ],
            vec![
                "Review the operations journal after registry and file changes.",
                ".reg files do not restore personal files or original registry key permissions. Check the backup and its scope before applying changes.",
                "Review the preview and confirmation before manual cleanup. Background cleanup is unattended.",
                "A scan alone does not delete data. A heuristic match does not prove that an item is safe to remove.",
            ],
            vec![
                "ChipClean's own code is licensed under Apache-2.0.",
                "The provenance and usage terms of third-party rules require separate review.",
                "Use at your own risk; review selected cleanup sections.",
            ],
        ),
    };

    let mut html = String::new();
    html.push_str("<!DOCTYPE html>\n<html lang=\"");
    html.push_str(lang.code());
    html.push_str("\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">");
    html.push_str("<title>");
    html.push_str(title);
    html.push_str("</title><style>");
    html.push_str(
        "body{font-family:Segoe UI,system-ui,sans-serif;max-width:860px;margin:40px auto;padding:0 20px;color:#222;line-height:1.55}
h1{font-size:1.8rem;border-bottom:2px solid #e5484d;padding-bottom:10px}
h2{font-size:1.2rem;margin-top:28px;color:#333}
.card{background:#fafafa;border:1px solid #e5e5e5;border-radius:10px;padding:12px 16px;margin:8px 0}
.note{background:#fff7f7;border-left:4px solid #e5484d;padding:10px 14px;border-radius:0 8px 8px 0;margin-top:24px}
ul{margin:6px 0 0 20px}
code{background:#f0f0f0;padding:1px 5px;border-radius:4px}",
    );
    html.push_str("</style></head><body>");
    html.push_str(&format!("<h1>{title}</h1>"));
    html.push_str(&format!("<p>{intro}</p>"));

    html.push_str("<h2>");
    html.push_str(if lang == Lang::Ru {
        "Возможности"
    } else {
        "Features"
    });
    html.push_str("</h2>");
    for (name, desc) in sections {
        html.push_str(&format!(
            "<div class=\"card\"><strong>{name}</strong><div>{desc}</div></div>"
        ));
    }

    html.push_str("<h2>");
    html.push_str(if lang == Lang::Ru {
        "Меры безопасности"
    } else {
        "Safety controls"
    });
    html.push_str("</h2><ul>");
    for line in safety {
        html.push_str(&format!("<li>{line}</li>"));
    }
    html.push_str("</ul>");

    html.push_str("<h2>");
    html.push_str(if lang == Lang::Ru {
        "Лицензия"
    } else {
        "License"
    });
    html.push_str("</h2><ul>");
    for line in license {
        html.push_str(&format!("<li>{line}</li>"));
    }
    html.push_str("</ul>");

    html.push_str("<div class=\"note\">");
    html.push_str(if lang == Lang::Ru {
        "Справка создаётся ChipClean локально. При её создании данные не отправляются."
    } else {
        "ChipClean generates this guide locally. Generating it does not upload data."
    });
    html.push_str("</div></body></html>");

    html
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_localized_guides_describe_scan_limits_and_backup_scope() {
        for lang in [Lang::Ru, Lang::En] {
            let html = guide_html(lang);
            assert!(html.contains(&format!("lang=\"{}\"", lang.code())));
            for required in lang.pick(
                [
                    "доступны для просмотра в окне администратора",
                    "История Firefox и записи реестра здесь доступны только для просмотра",
                    "исходные права разделов",
                    "без интерактивного подтверждения",
                    "устаревший каталог доступен только для просмотра",
                ],
                [
                    "read-only in the administrator window",
                    "Firefox history and registry records are read-only here",
                    "original registry key permissions",
                    "without an interactive confirmation",
                    "legacy catalogue is read-only",
                ],
            ) {
                assert!(html.contains(required), "Missing restriction: {required}");
            }
        }
    }
}
