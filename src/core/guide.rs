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
            "ChipClean — сканер и безопасная очистка Windows, вдохновлённая Reg Organizer. Обновление правил требует подключения к интернету.",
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
                    "Run/RunOnce, папки автозагрузки, задачи планировщика, службы — отключение с карантином.",
                ),
                (
                    "Личные данные",
                    "История браузеров, недавние документы и списки файлов.",
                ),
                (
                    "Чистка сообществом",
                    "Правила winapp2.ini с обновлением базы из интернета.",
                ),
                ("Твики", "Настройки Windows и резервные копии .reg."),
                (
                    "Фоновая очистка",
                    "Ежедневная задача и проверка при входе через Планировщик заданий.",
                ),
                ("Экспресс-проверка", "Один запуск всех сканов."),
                ("Анализ диска", "Крупнейшие файлы и занятость тома."),
            ],
            vec![
                "Проверяйте журнал операций после изменений реестра и файлов.",
                "Перед применением твиков проверьте, что резервная копия доступна.",
                "Перед ручной очисткой проверяйте предпросмотр и подтверждение. Фоновая очистка выполняется без участия пользователя.",
                "База правил скачивается при обновлении. Проверьте происхождение правил перед использованием.",
            ],
            vec![
                "ChipClean — свободная программа (Apache-2.0).",
                "Происхождение и условия использования сторонних правил требуют отдельной проверки.",
                "Используйте на свой риск; проверяйте выбранные секции очистки.",
            ],
        ),
        Lang::En => (
            "ChipClean — User Guide",
            "ChipClean — a scanner and safe Windows cleaner inspired by Reg Organizer. Rule updates download the database over the internet.",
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
                    "Run/RunOnce, startup folders, Task Scheduler tasks, services — disable with quarantine.",
                ),
                (
                    "Privacy",
                    "Browser history, recent documents and file lists.",
                ),
                (
                    "Community Cleanup",
                    "winapp2.ini rules with online database updates.",
                ),
                ("Tweaks", "Windows settings and .reg backups."),
                (
                    "Background Cleanup",
                    "Daily task and logon check via Task Scheduler.",
                ),
                ("Express Check", "Run all scans with one button."),
                (
                    "Disk Analysis",
                    "Largest accessible files and estimated size.",
                ),
            ],
            vec![
                "Review the operations journal after registry and file changes.",
                "Check that a backup is available before applying tweaks.",
                "Review the preview and confirmation before manual cleanup. Background cleanup is unattended.",
                "Rule updates download the database. Review the source of the rules before using them.",
            ],
            vec![
                "ChipClean is free software (Apache-2.0).",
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
        "Справка сгенерирована ChipClean и открыта локально. Данные не покидают компьютер."
    } else {
        "This guide was generated by ChipClean and opened locally. No data leaves your computer."
    });
    html.push_str("</div></body></html>");

    html
}
