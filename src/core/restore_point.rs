//! Rollback links to the Windows procedure; ChipClean does not create,
//! verify, or report a System Restore checkpoint.
pub(crate) const SUPPORT_URL: &str =
    "https://support.microsoft.com/en-us/windows/experience/backup-recovery/system-protection";

pub(crate) fn guidance() -> &'static str {
    crate::i18n::tr(
        "ChipClean не создаёт точку восстановления. В меню «Пуск» найдите «Создание точки восстановления». На вкладке «Защита системы» выберите системный диск. Если защита отключена, включите её в разделе «Настроить». Нажмите «Создать», введите описание и дождитесь подтверждения Windows.",
        "ChipClean does not create a restore point. Search Start for “Create a restore point”. In System Protection, select your system drive. If protection is off, enable it under Configure. Choose Create, enter a description and wait for Windows to confirm.",
    )
}
