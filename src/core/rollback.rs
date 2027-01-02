use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use walkdir::WalkDir;

use crate::{
    config,
    core::{
        hash,
        journal::Journal,
        reg_file,
        registry_editor::{EditorHive, RegistryView},
        registry_import,
        startup::{self, StartupEntry},
        traces::{self, QuarantinedTrace},
    },
};

const BACKUP_LIMIT: usize = 500;
const PREVIEW_BYTES: u64 = 1024 * 1024;
const PREVIEW_TARGETS: usize = 500;
const JOURNAL_LIMIT: usize = 60;
const WALK_DEPTH: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupTarget {
    pub hive: EditorHive,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct RegistryBackup {
    pub path: PathBuf,
    pub label: String,
    pub group: String,
    pub created_at: Option<DateTime<Utc>>,
    pub size: u64,
    /// A complete hash is computed only for the selected backup, before
    /// confirmation. The inventory intentionally does not hash every file.
    pub hash: Option<hash::Sha256Digest>,
    pub view: Option<RegistryView>,
    pub(crate) authority: Option<super::registry_policy::BoundView>,
    /// Preserve these artifacts in inventory, but never offer generic restore.
    pub cleanup_only: bool,
    pub targets: Vec<BackupTarget>,
    pub truncated: bool,
    pub deletes: usize,
    pub value_deletes: usize,
}

impl RegistryBackup {
    pub fn target_summary(&self) -> String {
        match self.targets.first() {
            Some(target) if self.targets.len() == 1 => target_display(target),
            Some(target) => format!(
                "{} · ещё {}",
                target_display(target),
                self.targets.len() - 1
            ),
            None => "Разделы не обнаружены".to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct JournalEvent {
    pub timestamp: Option<DateTime<Utc>>,
    pub summary: String,
    pub detail: Option<String>,
    pub backup: Option<PathBuf>,
}

/// Per-source read outcome. Available means this loader returned records;
/// it is not proof that every physical file or registry entry was readable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum InventoryRead {
    #[default]
    NotRead,
    Available,
    Unavailable,
}

impl InventoryRead {
    pub(crate) fn count(self, returned: usize) -> Option<usize> {
        (self == Self::Available).then_some(returned)
    }
}

#[derive(Debug, Default)]
pub struct Inventory {
    pub registry: Vec<RegistryBackup>,
    pub traces: Vec<QuarantinedTrace>,
    pub startup: Vec<StartupEntry>,
    pub journal: Vec<JournalEvent>,
    pub(crate) registry_read: InventoryRead,
    pub(crate) traces_read: InventoryRead,
    pub(crate) startup_read: InventoryRead,
    pub(crate) journal_read: InventoryRead,
    pub errors: Vec<String>,
    pub truncated: bool,
}

impl Inventory {
    pub(crate) fn unavailable(error: String) -> Self {
        Self {
            registry_read: InventoryRead::Unavailable,
            traces_read: InventoryRead::Unavailable,
            startup_read: InventoryRead::Unavailable,
            journal_read: InventoryRead::Unavailable,
            errors: vec![error],
            ..Self::default()
        }
    }
}

#[derive(Debug, Default)]
pub struct RestoreReport {
    pub safety_backups: Vec<PathBuf>,
}

pub fn target_display(target: &BackupTarget) -> String {
    if target.path.trim().is_empty() {
        target.hive.short().to_owned()
    } else {
        format!("{}\\{}", target.hive.short(), target.path)
    }
}

fn read_inventory_source<T>(
    result: Result<T>,
    status: &mut InventoryRead,
    errors: &mut Vec<String>,
    label: &str,
) -> Option<T> {
    match result {
        Ok(records) => {
            *status = InventoryRead::Available;
            Some(records)
        }
        Err(err) => {
            *status = InventoryRead::Unavailable;
            errors.push(format!("{label}: {err:#}"));
            None
        }
    }
}

pub fn scan_inventory() -> Inventory {
    let mut inventory = Inventory::default();

    if let Some((backups, truncated)) = read_inventory_source(
        scan_registry_backups(),
        &mut inventory.registry_read,
        &mut inventory.errors,
        "Не удалось прочитать .reg-бэкапы",
    ) {
        inventory.registry = backups;
        inventory.truncated = truncated;
    }
    if let Some(store) = read_inventory_source(
        traces::load_quarantine(),
        &mut inventory.traces_read,
        &mut inventory.errors,
        "Не удалось прочитать карантин следов",
    ) {
        inventory.traces = store.entries;
    }
    if let Some(entries) = read_inventory_source(
        startup::scan_entries(),
        &mut inventory.startup_read,
        &mut inventory.errors,
        "Не удалось прочитать отключённую автозагрузку",
    ) {
        inventory.startup = entries.into_iter().filter(|entry| !entry.enabled).collect();
    }
    if let Some(events) = read_inventory_source(
        recent_journal(JOURNAL_LIMIT),
        &mut inventory.journal_read,
        &mut inventory.errors,
        "Не удалось прочитать журнал операций",
    ) {
        inventory.journal = events;
    }
    inventory
}

fn backup_root_present(metadata: std::io::Result<fs::Metadata>) -> Result<bool> {
    match metadata {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => bail!("backup inventory root is not a directory"),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).context("could not read backup inventory root metadata"),
    }
}

fn scan_registry_backups() -> Result<(Vec<RegistryBackup>, bool)> {
    let root = config::backups_dir();
    if !backup_root_present(fs::symlink_metadata(&root))? {
        return Ok((Vec::new(), false));
    }

    let mut candidates: Vec<(PathBuf, Option<DateTime<Utc>>)> = Vec::new();
    for entry in WalkDir::new(&root)
        .max_depth(WALK_DEPTH)
        .follow_links(false)
    {
        let entry = entry.context("could not enumerate registry backup inventory")?;
        if !entry.file_type().is_file() {
            continue;
        }
        if !entry
            .path()
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("reg"))
        {
            continue;
        }
        let modified = entry
            .metadata()
            .context("could not read registry backup file metadata")?
            .modified()
            .ok()
            .map(DateTime::<Utc>::from);
        candidates.push((entry.path().to_path_buf(), modified));
    }

    candidates.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    let truncated = candidates.len() > BACKUP_LIMIT;
    candidates.truncate(BACKUP_LIMIT);

    let mut backups = Vec::new();
    for (path, _) in candidates {
        // A missing/unreadable record is not an empty, successfully read source.
        // Leave the files untouched; the user can refresh after the error clears.
        backups.push(
            read_backup(&root, &path)
                .with_context(|| format!("could not read registry backup {}", path.display()))?,
        );
    }
    Ok((backups, truncated))
}

fn read_backup(root: &Path, path: &Path) -> Result<RegistryBackup> {
    let pinned = registry_import::pin_local_file(path)
        .with_context(|| format!("не удалось безопасно открыть {}", path.display()))?;
    let metadata = pinned.metadata()?;
    let relative = path
        .strip_prefix(root)
        .context("backup path is outside the inventory root")?;
    let group = relative
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.to_string_lossy().to_string())
        .unwrap_or_else(|| "backups".to_owned());

    let (targets, truncated, deletes, value_deletes, marked_cleanup) = parse_targets_preview(path)?;
    let cleanup_only = reg_file::cleanup_candidate_path(relative)
        || reg_file::legacy_cleanup_filename(relative)
        || marked_cleanup;

    Ok(RegistryBackup {
        path: path.to_path_buf(),
        label: relative.to_string_lossy().to_string(),
        group,
        created_at: metadata.modified().ok().map(DateTime::<Utc>::from),
        size: metadata.len(),
        hash: None,
        view: None,
        authority: None,
        cleanup_only,
        targets,
        truncated,
        deletes,
        value_deletes,
    })
}

fn parse_targets_preview(path: &Path) -> Result<(Vec<BackupTarget>, bool, usize, usize, bool)> {
    let mut file =
        File::open(path).with_context(|| format!("не удалось открыть {}", path.display()))?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(PREVIEW_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("не удалось прочитать {}", path.display()))?;
    let byte_truncated = bytes.len() as u64 > PREVIEW_BYTES;
    if byte_truncated {
        bytes.truncate(PREVIEW_BYTES as usize);
    }

    let text = reg_file::decode_text(&bytes);
    let (targets, target_truncated, deletes, value_deletes) =
        parse_targets_from_text(&text, PREVIEW_TARGETS);
    Ok((
        targets,
        byte_truncated || target_truncated,
        deletes,
        value_deletes,
        reg_file::cleanup_candidate_text(&text),
    ))
}

fn parse_targets_from_text(
    text: &str,
    target_limit: usize,
) -> (Vec<BackupTarget>, bool, usize, usize) {
    let mut targets = Vec::new();
    let mut seen = BTreeSet::new();
    let mut truncated = false;
    let mut deletes = 0_usize;
    let mut value_deletes = 0_usize;

    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if is_value_delete(line) {
            value_deletes += 1;
        }
        let Some(rest) = line.strip_prefix('[') else {
            continue;
        };
        let Some(rest) = rest.strip_suffix(']') else {
            continue;
        };
        let is_delete = rest.starts_with('-');
        let key = rest.trim_start_matches('-').trim_matches('\\');
        let Some((hive, path)) = reg_file::parse_key_path(key) else {
            continue;
        };
        if is_delete {
            deletes += 1;
        }
        let target = BackupTarget { hive, path };
        let identity = format!(
            "{}\\{}",
            target.hive.short(),
            target.path.to_ascii_lowercase()
        );
        if !seen.insert(identity) {
            continue;
        }
        if targets.len() >= target_limit {
            truncated = true;
            break;
        }
        targets.push(target);
    }

    (targets, truncated, deletes, value_deletes)
}

fn is_value_delete(line: &str) -> bool {
    registry_import::value_delete_line(line)
}

pub fn restore_registry(backup: &RegistryBackup) -> Result<RestoreReport> {
    restore_registry_at(backup, &config::backups_dir())
}

/// Rebuilds metadata for one `.reg` file inside the backup directory.
pub fn inspect_backup(path: &Path) -> Result<RegistryBackup> {
    inspect_backup_at(&config::backups_dir(), path)
}

fn inspect_backup_at(root: &Path, path: &Path) -> Result<RegistryBackup> {
    ensure_inside(path, root)?;
    let mut backup = read_backup(root, path)?;
    if backup.cleanup_only {
        bail!(reg_file::cleanup_backup_notice());
    }
    let preview = registry_import::preview_at(path, root)?;
    if preview.cleanup_candidate_backup {
        bail!(reg_file::cleanup_backup_notice());
    }
    if preview.skipped_keys > 0 || preview.skipped_values > 0 {
        bail!("Не все данные .reg распознаны; восстановление отменено.");
    }
    let Some(view) = preview.provenance else {
        bail!(
            "В .reg не указано 32/64-bit представление. Для устаревшей или внешней копии явно выберите нужное представление в редакторе и используйте импорт."
        );
    };
    if preview.delete_count() > 0 {
        bail!(
            "Файл удаляет целые разделы; восстановление отключено до поддержки точного восстановления прав доступа."
        );
    }
    backup.hash = Some(preview.hash);
    backup.view = Some(view);
    backup.size = preview.size;
    backup.targets = preview
        .keys
        .iter()
        .map(|key| BackupTarget {
            hive: key.hive,
            path: key.path.clone(),
        })
        .collect();
    backup.truncated = false;
    backup.deletes = preview.delete_count();
    backup.value_deletes = preview.deleted_value_count();
    backup.authority = preview.authority;
    Ok(backup)
}

/// Restore only confirmed-deleted values, using a manifest digest retained in
/// the cleanup result in memory. Never recalculate authorization from disk.
pub fn restore_backup_directory(
    dir: &Path,
    receipt: &crate::core::registry::UndoReceipt,
) -> Result<(usize, usize)> {
    if !dir.is_dir() {
        bail!("Каталог бэкапа не найден: {}", dir.display());
    }
    ensure_inside_root(dir, &config::backups_dir())?;
    crate::core::registry::undo_cleanup_directory(dir, receipt)
}

fn restore_registry_at(backup: &RegistryBackup, backups_root: &Path) -> Result<RestoreReport> {
    restore_registry_with(
        backup,
        backups_root,
        &super::registry_policy::Actor::current,
    )
}

fn restore_registry_with(
    backup: &RegistryBackup,
    backups_root: &Path,
    read_actor: &dyn Fn() -> Result<super::registry_policy::Actor>,
) -> Result<RestoreReport> {
    ensure_inside(backup.path.as_path(), backups_root)?;
    let relative = backup
        .path
        .strip_prefix(backups_root)
        .context("backup path is outside the inventory root")?;
    if backup.cleanup_only
        || reg_file::cleanup_candidate_path(relative)
        || reg_file::legacy_cleanup_filename(relative)
    {
        bail!(reg_file::cleanup_backup_notice());
    }

    let Some(expected_hash) = backup.hash else {
        bail!("Перед восстановлением требуется полный предпросмотр.");
    };
    let preview = registry_import::preview_at(&backup.path, backups_root)?;
    if preview.cleanup_candidate_backup {
        bail!(reg_file::cleanup_backup_notice());
    }
    if preview.hash != expected_hash || preview.provenance != backup.view || backup.view.is_none() {
        bail!(
            "Файл бэкапа или его представление изменилось после предпросмотра; восстановление отменено."
        );
    }
    if preview.skipped_keys > 0
        || preview.skipped_values > 0
        || preview.delete_count() != backup.deletes
        || preview.deleted_value_count() != backup.value_deletes
    {
        bail!("Содержимое .reg не совпадает с подтверждённым предпросмотром.");
    }

    // One AST determines the scope, deletion counts and exact view for both
    // confirmation and mutation. Import makes the safety copies in that view.
    let bound = backup
        .authority
        .as_ref()
        .context(super::registry_policy::manual_blocked())?;
    let imported =
        registry_import::import_bound_at(&preview, backups_root, false, bound, read_actor)?;
    let report = RestoreReport {
        safety_backups: imported.backup_paths,
    };

    journal(json!({
        "ts": Utc::now().to_rfc3339(),
        "event": "backup_restored",
        "backup": backup.path.display().to_string(),
        "keys": backup.targets.iter().map(target_display).collect::<Vec<_>>(),
        "safety_backups": report.safety_backups.iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
    }));

    Ok(report)
}

pub fn restore_trace(entry: &QuarantinedTrace) -> Result<String> {
    traces::restore_quarantined(entry)?;
    Ok(format!(
        "Возвращено на место: {}",
        entry.original_path.display()
    ))
}

pub fn restore_startup(entry: &StartupEntry) -> Result<String> {
    if entry.enabled {
        bail!("Запись автозагрузки уже включена");
    }
    startup::toggle_entry(entry)
}

fn ensure_inside(path: &Path, root: &Path) -> Result<()> {
    if !path.is_file() {
        bail!("Файл бэкапа не найден: {}", path.display());
    }
    ensure_inside_root(path, root)?;
    Ok(())
}

fn ensure_inside_root(path: &Path, root: &Path) -> Result<()> {
    let canonical_root = fs::canonicalize(root)
        .with_context(|| format!("не удалось проверить {}", root.display()))?;
    let canonical_path = fs::canonicalize(path)
        .with_context(|| format!("не удалось проверить {}", path.display()))?;
    if !crate::core::path_guard::is_within(&canonical_path, &canonical_root) {
        bail!("Путь находится вне каталога бэкапов: {}", path.display());
    }
    Ok(())
}

pub fn recent_journal(limit: usize) -> Result<Vec<JournalEvent>> {
    let path = config::journal_path();
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(err).with_context(|| format!("не удалось прочитать {}", path.display()));
        }
    };
    Ok(parse_journal(&raw, limit))
}

fn parse_journal(raw: &str, limit: usize) -> Vec<JournalEvent> {
    raw.lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|value| journal_event(&value))
        .take(limit)
        .collect()
}

fn journal_event(value: &Value) -> Option<JournalEvent> {
    let event = value.get("event")?.as_str()?;
    let timestamp = value
        .get("ts")
        .and_then(Value::as_str)
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|parsed| parsed.with_timezone(&Utc));

    let (summary, detail) = summary_for(event, value);
    Some(JournalEvent {
        timestamp,
        summary,
        detail,
        backup: value
            .get("backup")
            .and_then(Value::as_str)
            .map(PathBuf::from),
    })
}

fn summary_for(event: &str, value: &Value) -> (String, Option<String>) {
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let first_detail = || {
        [
            "path",
            "original",
            "key",
            "title",
            "program",
            "quarantine",
            "file",
        ]
        .iter()
        .find_map(|key| text(key))
    };

    let summary = match event {
        "cleanup_started" => "Запущена очистка файлов".to_owned(),
        "cleanup_finished" => {
            let files = value.get("files").and_then(Value::as_u64).unwrap_or(0);
            let bytes = value.get("bytes").and_then(Value::as_u64).unwrap_or(0);
            format!("Очистка завершена: {files} файлов · {}", human_bytes(bytes))
        }
        "delete" if value.get("result").and_then(Value::as_str) == Some("error") => {
            "Не удалось удалить файл".to_owned()
        }
        "delete" => "Удалён файл".to_owned(),
        "empty_recycle_bin" => "Очищена корзина".to_owned(),
        "privacy_clean" => "Очищены личные данные".to_owned(),
        "chipclean_quarantine_purged" => "Очищен карантин".to_owned(),
        "registry_cleanup_started" => "Запущена чистка реестра".to_owned(),
        "registry_backup" => "Создан .reg-бэкап реестра".to_owned(),
        "registry_backup_failed" => "Не удалось создать .reg-бэкап".to_owned(),
        "registry_delete" => "Удалён ключ или значение реестра".to_owned(),
        "registry_cleanup_finished" => "Чистка реестра завершена".to_owned(),
        "registry_value_set" => "Изменено значение реестра".to_owned(),
        "registry_value_deleted" => "Удалено значение реестра".to_owned(),
        "registry_key_created" => "Создан раздел реестра".to_owned(),
        "registry_key_deleted" => "Удалён раздел реестра".to_owned(),
        "registry_value_replaced" => "Заменены значения реестра".to_owned(),
        "reg_imported" => "Импортирован .reg-файл".to_owned(),
        "backup_restored" => "Восстановление из .reg-бэкапа".to_owned(),
        "service_startup_disabled" => "Служба переведена в ручной запуск".to_owned(),
        "service_startup_enabled" => "Служба переведена в автоматический запуск".to_owned(),
        "service_restored_manual" => "Служба возвращена в ручной режим".to_owned(),
        "startup_disabled" => "Отключена запись автозагрузки".to_owned(),
        "startup_enabled" => "Включена запись автозагрузки".to_owned(),
        "startup_folder_disabled" => "Элемент автозагрузки перемещён в карантин".to_owned(),
        "startup_folder_enabled" => "Элемент автозагрузки возвращён".to_owned(),
        "trace_quarantined" => "След программы перемещён в карантин".to_owned(),
        "trace_restored" => "След программы возвращён".to_owned(),
        "trace_deleted_permanently" => "След программы удалён безвозвратно".to_owned(),
        "trace_delete_failed" => "Не удалось удалить след программы".to_owned(),
        "program_uninstaller_started" => "Запущен штатный деинсталлятор".to_owned(),
        other => other.to_owned(),
    };

    (summary, first_detail())
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["Б", "КБ", "МБ", "ГБ"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn journal(event: Value) {
    match Journal::open() {
        Ok(mut journal) => {
            if let Err(err) = journal.record(event) {
                tracing::warn!(%err, "failed to write rollback journal event");
            } else {
                let _ = journal.flush();
            }
        }
        Err(err) => tracing::warn!(%err, "failed to open operations journal"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::registry_editor;
    const TARGET_LIMIT: usize = 200_000;

    #[test]
    fn parses_utf16_targets() {
        let text = "Windows Registry Editor Version 5.00\r\n\r\n[HKEY_CURRENT_USER\\Software\\ChipClean\\Test]\r\n\"a\"=\"b\"\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let decoded = reg_file::decode_text(&bytes);
        let (targets, truncated, deletes, value_deletes) =
            parse_targets_from_text(&decoded, TARGET_LIMIT);

        assert!(!truncated);
        assert_eq!(deletes, 0);
        assert_eq!(value_deletes, 0);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].hive, EditorHive::Hkcu);
        assert_eq!(targets[0].path, r"Software\ChipClean\Test");
    }

    #[test]
    fn deduplicates_and_skips_unknown_hives() {
        let text = "[HKEY_CURRENT_USER\\Software\\A]\n\"Gone\"=-\n[HKCU\\Software\\A]\n[HKEY_FAKE\\X]\n[-HKEY_LOCAL_MACHINE\\SOFTWARE\\B]\n";
        let (targets, truncated, deletes, value_deletes) =
            parse_targets_from_text(text, TARGET_LIMIT);

        assert!(!truncated);
        assert_eq!(deletes, 1);
        assert_eq!(value_deletes, 1);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[1].hive, EditorHive::Hklm);
        assert_eq!(targets[1].path, r"SOFTWARE\B");
    }

    #[test]
    fn parses_journal_lines_newest_first() {
        let raw = concat!(
            "{\"ts\":\"2026-01-01T10:00:00Z\",\"event\":\"cleanup_started\"}\n",
            "{\"ts\":\"2026-01-01T10:01:00Z\",\"event\":\"delete\",\"path\":\"C:\\\\Temp\\\\a.tmp\",\"result\":\"ok\"}\n",
            "not json\n"
        );
        let events = parse_journal(raw, 10);

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].summary, "Удалён файл");
        assert_eq!(events[0].detail.as_deref(), Some(r"C:\Temp\a.tmp"));
        assert_eq!(events[1].summary, "Запущена очистка файлов");
    }

    #[test]
    fn restores_a_reg_export() {
        let _guard = crate::core::registry_test_guard();
        use windows_registry::CURRENT_USER;

        let unique = format!(
            "ChipCleanRollback-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&path).unwrap();
        key.set_string("Value", "before").unwrap();
        drop(key);

        let dir = tempfile::tempdir().unwrap();
        let backup_path =
            registry_editor::backup_key_to(EditorHive::Hkcu, &path, dir.path(), true).unwrap();
        let mut backup = inspect_backup_at(dir.path(), &backup_path).unwrap();
        let actor = super::super::registry_policy::Actor::fixture_user();
        backup.authority = Some(
            super::super::registry_policy::BoundView::new(actor.clone(), backup.view.unwrap())
                .unwrap(),
        );

        let key = CURRENT_USER.options().read().write().open(&path).unwrap();
        key.set_string("Value", "after").unwrap();
        drop(key);

        let report = restore_registry_with(&backup, dir.path(), &|| Ok(actor.clone())).unwrap();
        assert!(!report.safety_backups.is_empty());

        let key = CURRENT_USER.open(&path).unwrap();
        assert_eq!(key.get_string("Value").unwrap(), "before");
        drop(key);
        let _ = CURRENT_USER.remove_tree(&path);
    }

    #[test]
    fn selected_backup_uses_full_ast_and_no_inventory_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preview.reg");
        let text = concat!(
            "Windows Registry Editor Version 5.00\r\n",
            "; ChipClean-RegistryView: wow32\r\n",
            "[HKEY_CURRENT_USER\\Software\\A]\r\n",
            "\"a=b\"=-\r\n"
        );
        fs::write(&path, text).unwrap();
        let inventory = read_backup(dir.path(), &path).unwrap();
        assert!(inventory.hash.is_none());
        let selected = inspect_backup_at(dir.path(), &path).unwrap();
        assert_eq!(selected.value_deletes, 1);
        assert_eq!(selected.view, Some(RegistryView::Wow32));
        assert_eq!(selected.hash, Some(hash::sha256_bytes(text.as_bytes())));
    }

    #[test]
    fn cleanup_candidate_copies_cannot_bypass_targeted_undo() {
        // Only file fixtures. The restore guard must reject before any
        // registry query or mutation. Use an empty parsed section and pass
        // no real value data, so even a regression cannot write anything.
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("REGISTRY-canceled");
        let current = root.path().join("registry-cleanup-test");
        fs::create_dir(&legacy).unwrap();
        fs::create_dir(&current).unwrap();
        let cases = [
            (legacy.join("old.reg"), false),
            (current.join("new.reg"), true),
            (root.path().join("moved-copy.reg"), true),
            (root.path().join("001-legacy-copy.reg"), false),
        ];
        for (file, marked) in cases {
            let text = format!(
                "Windows Registry Editor Version 5.00\r\n; ChipClean-RegistryView: {}\r\n{}\r\n[HKEY_CURRENT_USER\\Software\\ChipCleanTestNeverOpened]\r\n",
                crate::core::registry_export::ExportView::Native.provenance(),
                if marked {
                    reg_file::CLEANUP_BACKUP_MARKER
                } else {
                    ""
                },
            );
            let bytes = crate::core::registry_export::encode_reg_file(&text);
            fs::write(&file, &bytes).unwrap();
            let mut item = read_backup(root.path(), &file).unwrap();
            assert!(item.cleanup_only, "{}", file.display());
            assert_eq!(
                inspect_backup_at(root.path(), &file)
                    .unwrap_err()
                    .to_string(),
                reg_file::cleanup_backup_notice()
            );
            let mut preview = registry_import::preview_at(&file, root.path()).unwrap();
            assert!(preview.cleanup_candidate_backup);
            item.cleanup_only = false;
            item.hash = Some(preview.hash);
            item.view = preview.provenance;
            assert_eq!(
                restore_registry_at(&item, root.path())
                    .unwrap_err()
                    .to_string(),
                reg_file::cleanup_backup_notice()
            );
            // Clear all AST keys before direct calls: a test failure must
            // never result in a registry open, create, or value mutation.
            preview.keys.clear();
            // The core must reject even if a stale/forged UI preview says
            // this is not cleanup data. Its real file hash remains current.
            preview.cleanup_candidate_backup = false;
            assert_eq!(
                registry_import::fixture_import_at(&preview, root.path(), false)
                    .unwrap_err()
                    .to_string(),
                reg_file::cleanup_backup_notice()
            );
            assert_eq!(
                registry_import::fixture_import_at(&preview, root.path(), true)
                    .unwrap_err()
                    .to_string(),
                reg_file::cleanup_backup_notice()
            );
            assert_eq!(fs::read(&file).unwrap(), bytes);
        }
    }

    #[test]
    fn unrelated_external_numbered_reg_remains_a_manual_preview() {
        // An external numbered name is ambiguous, not proof this is a
        // cleanup copy. It can reach explicit import confirmation. Empty
        // AST ensures this test can never access the registry.
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let file = other.path().join("001-unrelated.reg");
        let text = "Windows Registry Editor Version 5.00\r\n[HKEY_CURRENT_USER\\Software\\ChipCleanTestNeverOpened]\r\n";
        fs::write(&file, text).unwrap();
        let mut preview = registry_import::preview_at(&file, root.path()).unwrap();
        assert!(!preview.cleanup_candidate_backup);
        assert_eq!(preview.keys.len(), 1);
        assert_eq!(preview.keys[0].path, r"Software\ChipCleanTestNeverOpened");
        let bound = super::super::registry_policy::BoundView::new(
            super::super::registry_policy::Actor::fixture_user(),
            preview.view,
        )
        .unwrap();
        assert!(
            registry_import::validate_manual_scope_batch(std::slice::from_ref(&preview), &bound)
                .is_ok()
        );
        // Matching file hash alone must not authorize a forged empty AST.
        preview.keys.clear();
        assert_eq!(
            registry_import::fixture_import_at(&preview, root.path(), true)
                .unwrap_err()
                .to_string(),
            registry_import::confirmed_preview_mismatch()
        );
    }

    #[test]
    fn refuses_legacy_directory_without_targeted_undo_manifest() {
        let _guard = crate::core::registry_test_guard();
        use windows_registry::CURRENT_USER;

        let unique = format!(
            "ChipCleanUndoDir-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&path).unwrap();
        key.set_string("Value", "before").unwrap();
        drop(key);

        let dir = config::backups_dir().join(format!("registry-test-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        registry_editor::backup_key_to(EditorHive::Hkcu, &path, &dir, true).unwrap();

        let key = CURRENT_USER.options().read().write().open(&path).unwrap();
        key.set_string("Value", "after").unwrap();
        drop(key);

        assert!(crate::core::registry::legacy_fixture_undo(&dir).is_err());
        let key = CURRENT_USER.open(&path).unwrap();
        assert_eq!(key.get_string("Value").unwrap(), "after");
        drop(key);

        let _ = fs::remove_dir_all(&dir);
        let _ = CURRENT_USER.remove_tree(&path);
    }

    #[test]
    fn restore_refuses_a_backup_changed_after_preview() {
        let _guard = crate::core::registry_test_guard();
        use windows_registry::CURRENT_USER;

        let unique = format!(
            "ChipCleanRollbackHash-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&path).unwrap();
        key.set_string("Value", "before").unwrap();
        drop(key);

        let dir = tempfile::tempdir().unwrap();
        let backup_path =
            registry_editor::backup_key_to(EditorHive::Hkcu, &path, dir.path(), true).unwrap();
        let digest = hash::sha256_file(&backup_path).unwrap();
        let backup = RegistryBackup {
            authority: None,
            path: backup_path.clone(),
            label: "test".to_owned(),
            group: "test".to_owned(),
            created_at: None,
            size: 0,
            hash: Some(digest),
            view: Some(RegistryView::Native.concrete()),
            cleanup_only: false,
            targets: vec![BackupTarget {
                hive: EditorHive::Hkcu,
                path: path.clone(),
            }],
            truncated: false,
            deletes: 0,
            value_deletes: 0,
        };

        let mut changed = fs::read(&backup_path).unwrap();
        changed.push(0);
        fs::write(&backup_path, changed).unwrap();

        assert!(restore_registry_at(&backup, dir.path()).is_err());
        let _ = CURRENT_USER.remove_tree(&path);
    }

    #[test]
    fn restore_refuses_a_file_without_keys() {
        let dir = tempfile::tempdir().unwrap();
        let backup_path = dir.path().join("empty.reg");
        fs::write(&backup_path, "Windows Registry Editor Version 5.00\n").unwrap();
        let backup = RegistryBackup {
            authority: None,
            path: backup_path,
            label: "empty".to_owned(),
            group: "test".to_owned(),
            created_at: None,
            size: 0,
            hash: None,
            view: None,
            cleanup_only: false,
            targets: Vec::new(),
            truncated: false,
            deletes: 0,
            value_deletes: 0,
        };
        assert!(restore_registry_at(&backup, dir.path()).is_err());
    }
}

#[cfg(test)]
mod inventory_read_tests {
    use super::*;

    #[test]
    fn backup_root_absence_and_failed_metadata_are_distinct() {
        let missing = std::io::Error::from(ErrorKind::NotFound);
        assert!(!backup_root_present(Err(missing)).unwrap());

        let denied = std::io::Error::from(ErrorKind::PermissionDenied);
        assert!(backup_root_present(Err(denied)).is_err());

        let dir = tempfile::tempdir().unwrap();
        assert!(backup_root_present(fs::symlink_metadata(dir.path())).unwrap());
        let ordinary_file = dir.path().join("not-a-directory");
        fs::write(&ordinary_file, b"fixture").unwrap();
        assert!(backup_root_present(fs::symlink_metadata(ordinary_file)).is_err());
    }

    #[test]
    fn unavailable_source_is_not_the_same_as_a_read_empty_source() {
        let mut inventory = Inventory::default();
        assert_eq!(inventory.traces_read.count(0), None);
        let failed = read_inventory_source::<Vec<u8>>(
            Err(anyhow::anyhow!("inert denied fixture")),
            &mut inventory.traces_read,
            &mut inventory.errors,
            "fixture",
        );
        assert!(failed.is_none());
        assert_eq!(inventory.traces_read, InventoryRead::Unavailable);
        assert_eq!(inventory.traces_read.count(0), None);
        assert_eq!(inventory.errors.len(), 1);
        assert_eq!(inventory.errors[0], "fixture: inert denied fixture");
        assert_eq!(inventory.registry_read, InventoryRead::NotRead);

        let empty = read_inventory_source(
            Ok(Vec::<u8>::new()),
            &mut inventory.registry_read,
            &mut inventory.errors,
            "empty fixture",
        );
        assert_eq!(empty, Some(Vec::new()));
        assert_eq!(inventory.registry_read, InventoryRead::Available);
        assert_eq!(inventory.registry_read.count(0), Some(0));
        assert_eq!(inventory.traces_read.count(0), None);
    }
}
