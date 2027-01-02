//! Локализация интерфейса: русский / английский.
//!
//! Язык хранится в настройках (`Settings.lang`) и устанавливается при старте
//! через `set_lang_force`. Все UI-строки читают текущий язык через `current()`.

use std::borrow::Cow;

use crate::app::Page;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Ru,
    En,
}

impl Lang {
    pub fn from_code(code: &str) -> Self {
        if code.eq_ignore_ascii_case("en") {
            Self::En
        } else {
            Self::Ru
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Ru => "ru",
            Self::En => "en",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ru => "Русский",
            Self::En => "English",
        }
    }
}

static CURRENT_LANG: std::sync::Mutex<Lang> = std::sync::Mutex::new(Lang::Ru);

/// Устанавливает текущий язык (используется при старте и смене в настройках).
pub fn set_lang_force(lang: Lang) {
    *CURRENT_LANG
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = lang;
}

/// Текущий язык интерфейса.
pub fn current() -> Lang {
    *CURRENT_LANG
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Select a translation with an explicit language for deterministic callers and tests.
impl Lang {
    pub fn pick<T>(self, ru: T, en: T) -> T {
        match self {
            Self::Ru => ru,
            Self::En => en,
        }
    }
}

/// A pair of static translations at the point of use.
pub fn tr(ru: &'static str, en: &'static str) -> &'static str {
    current().pick(ru, en)
}

/// Both translations use the same Rust format arguments. A translation with
/// missing/extra positional arguments is a compilation error.
#[macro_export]
macro_rules! trf {
    ($ru:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        match $crate::i18n::current() {
            $crate::i18n::Lang::Ru => format!($ru $(, $arg)*),
            $crate::i18n::Lang::En => format!($en $(, $arg)*),
        }
    };
}

/// An owned or static pair of user-facing messages. Store the pair rather
/// than a string picked by the worker's language at the time of an event.
/// This is presentation data only: never use it for IDs, paths, or lookups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalizedCopy {
    ru: Cow<'static, str>,
    en: Cow<'static, str>,
}

impl LocalizedCopy {
    pub(crate) fn new(ru: impl Into<Cow<'static, str>>, en: impl Into<Cow<'static, str>>) -> Self {
        Self {
            ru: ru.into(),
            en: en.into(),
        }
    }

    pub(crate) fn in_lang(&self, lang: Lang) -> &str {
        lang.pick(self.ru.as_ref(), self.en.as_ref())
    }
}

/// A warning describes an actual limited or incomplete result, not success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MessageTone {
    Success,
    Warning,
    Error,
}

/// Ephemeral feedback: stable user-facing copy plus optional verbatim
/// technical detail. The display layer chooses the active language each
/// time; details are preserved as supplied, not translated or parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UiMessage {
    copy: LocalizedCopy,
    tone: MessageTone,
    technical_detail: Option<String>,
}

impl UiMessage {
    pub(crate) fn new(tone: MessageTone, copy: LocalizedCopy) -> Self {
        Self {
            copy,
            tone,
            technical_detail: None,
        }
    }

    pub(crate) fn with_technical_detail(mut self, detail: impl Into<String>) -> Self {
        self.technical_detail = Some(detail.into());
        self
    }

    pub(crate) fn text(&self, lang: Lang) -> &str {
        self.copy.in_lang(lang)
    }

    pub(crate) fn tone(&self) -> MessageTone {
        self.tone
    }

    pub(crate) fn technical_detail(&self) -> Option<&str> {
        self.technical_detail.as_deref()
    }
}

pub fn t(key: &str) -> &'static str {
    t_in(current(), key)
}

fn t_in(lang: Lang, key: &str) -> &'static str {
    // Translation pairs live together, so a supported key cannot be missing
    // from one language only.
    let (ru, en) = match key {
        "scan" => ("Сканировать", "Scan"),
        "apply" => ("Применить", "Apply"),
        "cancel" => ("Отмена", "Cancel"),
        "open" => ("Открыть", "Open"),
        "clean" => ("Почистить", "Clean"),
        "refresh" => ("Обновить", "Refresh"),
        "find_traces" => ("Найти следы", "Find traces"),
        "restore" => ("Восстановить", "Restore"),
        "settings" => ("Настройки", "Settings"),
        "help" => ("Справка", "Help"),
        "discard" => ("Отменить изменения", "Discard changes"),
        "update_db" => (
            "Скачать базу из интернета",
            "Download database from the internet",
        ),
        "restore_point" => ("Точка восстановления", "Restore point"),
        "open_guide" => ("Создать HTML-руководство", "Create HTML guide"),
        "express_check" => ("Экспресс-проверка", "Express check"),
        "disk_analysis" => ("Анализ диска", "Disk analysis"),
        "tweaks" => ("Твики", "Tweaks"),
        "programs" => ("Программы", "Programs"),
        "registry" => ("Реестр", "Registry"),
        "cleanup" => ("Очистка", "Cleanup"),
        "privacy" => ("Личные данные", "Privacy"),
        "startup" => ("Автозагрузка", "Startup"),
        "traces" => ("Следы", "Traces"),
        "snapshots" => ("Снимки реестра", "Registry snapshots"),
        "rollback" => ("Центр отката", "Rollback center"),
        "editor" => ("Редактор реестра", "Registry editor"),
        "community" => ("Чистка сообществом", "Community cleanup"),
        "status" => ("Статус", "Status"),
        "size" => ("Размер", "Size"),
        "language" => ("Язык интерфейса", "Interface language"),
        "beta_note" => (
            "Часть технических сообщений пока только на русском.",
            "Some technical messages are still in Russian.",
        ),
        "no_changes" => ("Изменений нет", "No changes"),
        _ => ("[нет перевода]", "[missing translation]"),
    };
    lang.pick(ru, en)
}

impl Page {
    pub fn label(self) -> &'static str {
        match (current(), self) {
            (_, Page::Cleanup) => t("cleanup"),
            (_, Page::Registry) => t("registry"),
            (_, Page::RegistryEditor) => t("editor"),
            (_, Page::Snapshots) => t("snapshots"),
            (_, Page::Rollback) => t("rollback"),
            (_, Page::Privacy) => t("privacy"),
            (_, Page::Community) => t("community"),
            (_, Page::Express) => t("express_check"),
            (_, Page::DiskAnalysis) => t("disk_analysis"),
            (_, Page::Startup) => t("startup"),
            (_, Page::Traces) => t("traces"),
            (_, Page::Tweaks) => t("tweaks"),
            (_, Page::Programs) => t("programs"),
            (_, Page::Settings) => t("settings"),
            (_, Page::Help) => t("help"),
        }
    }

    pub fn title(self) -> &'static str {
        match (current(), self) {
            (Lang::Ru, Page::Cleanup) => "Очистка системы",
            (Lang::En, Page::Cleanup) => "System Cleanup",
            (Lang::Ru, Page::Registry) => "Реестр",
            (Lang::En, Page::Registry) => "Registry",
            (Lang::Ru, Page::RegistryEditor) => "Редактор реестра",
            (Lang::En, Page::RegistryEditor) => "Registry Editor",
            (Lang::Ru, Page::Snapshots) => "Снимки реестра",
            (Lang::En, Page::Snapshots) => "Registry Snapshots",
            (Lang::Ru, Page::Rollback) => "Центр отката",
            (Lang::En, Page::Rollback) => "Rollback Center",
            (Lang::Ru, Page::Privacy) => "Чистка личных данных",
            (Lang::En, Page::Privacy) => "Privacy Cleanup",
            (Lang::Ru, Page::Community) => "Чистка сообществом",
            (Lang::En, Page::Community) => "Community Cleanup",
            (Lang::Ru, Page::Express) => "Единая проверка системы",
            (Lang::En, Page::Express) => "Express Check",
            (Lang::Ru, Page::DiskAnalysis) => "Анализ диска",
            (Lang::En, Page::DiskAnalysis) => "Disk Analysis",
            (Lang::Ru, Page::Startup) => "Автозагрузка",
            (Lang::En, Page::Startup) => "Startup",
            (Lang::Ru, Page::Traces) => "Следы программ",
            (Lang::En, Page::Traces) => "Program Traces",
            (Lang::Ru, Page::Tweaks) => "Настройки системы",
            (Lang::En, Page::Tweaks) => "System Tweaks",
            (Lang::Ru, Page::Programs) => "Программы",
            (Lang::En, Page::Programs) => "Programs",
            (Lang::Ru, Page::Settings) => "Настройки",
            (Lang::En, Page::Settings) => "Settings",
            (Lang::Ru, Page::Help) => "Справка",
            (Lang::En, Page::Help) => "Help",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match (current(), self) {
            (Lang::Ru, Page::Cleanup) => "Сканирование, предпросмотр и удаление выбранных файлов.",
            (Lang::En, Page::Cleanup) => "Scan, preview and delete selected files.",
            (Lang::Ru, Page::Registry) => "Проверка реестра и резервные копии перед изменениями.",
            (Lang::En, Page::Registry) => "Check the registry and back up entries before changes.",
            (Lang::Ru, Page::RegistryEditor) => {
                "Просмотр, поиск и изменение реестра с .reg-бэкапами."
            }
            (Lang::En, Page::RegistryEditor) => {
                "Browse, search and edit the registry with .reg backups."
            }
            (Lang::Ru, Page::Snapshots) => "Создание снимков и сравнение изменений реестра.",
            (Lang::En, Page::Snapshots) => "Create snapshots and compare registry changes.",
            (Lang::Ru, Page::Rollback) => {
                "Восстановление реестра, карантина следов и отключённой автозагрузки."
            }
            (Lang::En, Page::Rollback) => {
                "Restore registry, quarantined traces and disabled startup items."
            }
            (Lang::Ru, Page::Privacy) => "История браузеров, списки файлов и недавние документы.",
            (Lang::En, Page::Privacy) => "Browser history, file lists and recent documents.",
            (Lang::Ru, Page::Community) => "Правила очистки из открытой базы winapp2.ini.",
            (Lang::En, Page::Community) => "Cleanup rules from the open winapp2.ini database.",
            (Lang::Ru, Page::Express) => {
                "Скан системы, личных данных и автозагрузки одной кнопкой."
            }
            (Lang::En, Page::Express) => {
                "Scan system files, privacy data and startup with one button."
            }
            (Lang::Ru, Page::DiskAnalysis) => {
                "Поиск крупнейших файлов и оценка занятого места на выбранном томе."
            }
            (Lang::En, Page::DiskAnalysis) => {
                "Find largest files and estimate disk usage on a selected volume."
            }
            (Lang::Ru, Page::Startup) => {
                "Run/RunOnce, папки «Автозагрузка», планировщик задач и службы."
            }
            (Lang::En, Page::Startup) => {
                "Run/RunOnce, startup folders, Task Scheduler and services."
            }
            (Lang::Ru, Page::Traces) => "Битые ярлыки и следы программ: карантин или удаление.",
            (Lang::En, Page::Traces) => {
                "Broken shortcuts and program traces: quarantine or delete."
            }
            (Lang::Ru, Page::Tweaks) => {
                "Скрытые настройки Windows: включение/отключение по образцу Reg Organizer."
            }
            (Lang::En, Page::Tweaks) => {
                "Hidden Windows settings: enable/disable following Reg Organizer."
            }
            (Lang::Ru, Page::Programs) => {
                "Установленные программы и запуск их штатных деинсталляторов."
            }
            (Lang::En, Page::Programs) => {
                "Installed programs and running their official uninstallers."
            }
            (Lang::Ru, Page::Settings) => {
                "Правила очистки, расположение журналов и сведения о сборке."
            }
            (Lang::En, Page::Settings) => "Cleanup rules, log locations and build information.",
            (Lang::Ru, Page::Help) => "Краткое описание возможностей и мер безопасности.",
            (Lang::En, Page::Help) => "Overview of features and safety controls.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_selection_and_keys() {
        assert_eq!(Lang::from_code("EN"), Lang::En);
        assert_eq!(Lang::from_code("ru"), Lang::Ru);
        assert_eq!(Lang::En.pick("русский", "English"), "English");
        assert_eq!(Lang::Ru.pick("русский", "English"), "русский");
        for key in [
            "scan",
            "apply",
            "cancel",
            "open",
            "clean",
            "refresh",
            "find_traces",
            "restore",
            "settings",
            "help",
            "discard",
            "update_db",
            "restore_point",
            "open_guide",
            "express_check",
            "disk_analysis",
            "tweaks",
            "programs",
            "registry",
            "cleanup",
            "privacy",
            "startup",
            "traces",
            "snapshots",
            "rollback",
            "editor",
            "community",
            "status",
            "size",
            "language",
            "beta_note",
            "no_changes",
        ] {
            let ru = t_in(Lang::Ru, key);
            let en = t_in(Lang::En, key);
            assert!(!ru.is_empty() && !en.is_empty());
            assert_ne!(ru, "[нет перевода]", "{key}");
            assert_ne!(en, "[missing translation]", "{key}");
        }
        assert_eq!(t_in(Lang::En, "unknown_key"), "[missing translation]");
        assert_eq!(t_in(Lang::Ru, "unknown_key"), "[нет перевода]");
    }

    #[test]
    fn format_arguments_are_evaluated_once() {
        let mut calls = 0;
        let display = crate::trf!("Файлов: {}", "Files: {}", {
            calls += 1;
            42
        });
        assert!(["Файлов: 42", "Files: 42"].contains(&display.as_str()));
        assert_eq!(calls, 1);
    }
    #[test]
    fn stored_message_uses_render_language_without_changing_details_or_tone() {
        let path = r"D:\fixture\пример.reg";
        let detail = "ERROR_ACCESS_DENIED: путь не изменён";
        let feedback = UiMessage::new(
            MessageTone::Warning,
            LocalizedCopy::new(
                format!("Проверьте файл {path}"),
                format!("Review file {path}"),
            ),
        )
        .with_technical_detail(detail);
        // No global language mutation: this tests the same stored message
        // rendered after an arbitrary language change.
        for lang in [Lang::Ru, Lang::En, Lang::Ru] {
            let text = feedback.text(lang);
            assert_eq!(
                text,
                lang.pick(
                    format!("Проверьте файл {path}"),
                    format!("Review file {path}")
                )
            );
            assert!(text.contains(path));
            assert!(!text.contains(detail));
            assert_eq!(feedback.technical_detail(), Some(detail));
            assert_eq!(feedback.tone(), MessageTone::Warning);
        }
    }

    #[test]
    fn static_copy_does_not_invent_error_details() {
        let message = UiMessage::new(MessageTone::Success, LocalizedCopy::new("Готово", "Done"));
        assert_eq!(message.text(Lang::Ru), "Готово");
        assert_eq!(message.text(Lang::En), "Done");
        assert_eq!(message.technical_detail(), None);
        assert_eq!(message.tone(), MessageTone::Success);
    }
}
