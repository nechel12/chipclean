//! Status of the legacy Explorer `.reg` context menu integration.
//!
//! The old registration used the merged HKCR view and an unverified on-disk
//! handoff. Do not write, remove or infer ownership of those existing keys.
//! Direct import remains available inside the registry editor.

pub(crate) fn unavailable_reason() -> &'static str {
    crate::i18n::tr(
        "Изменение контекстного меню временно недоступно: принадлежность старой записи и безопасная передача файла не подтверждены. Старый пункт меню, если он существует, не изменяется. Откройте редактор реестра ChipClean и выберите импорт файла .reg вручную.",
        "Context menu changes are temporarily unavailable because ownership of the old entry and safe file handoff are not verified. Any existing entry is left untouched. Open the ChipClean registry editor and select the .reg file for import manually.",
    )
}
