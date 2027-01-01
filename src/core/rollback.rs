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
        registry_editor::{self, EditorHive, RegistryView},
        startup::{self, StartupEntry},
        traces::{self, QuarantinedTrace},
    },
};

const BACKUP_LIMIT: usize = 500;
const MAX_BACKUP_BYTES: u64 = 128 * 1024 * 1024;
const TARGET_LIMIT: usize = 200_000;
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
    /// SHA-256 of the file at scan time. Restore re-hashes the file and refuses
    /// to apply a backup that changed after the user saw its preview.
    pub hash: Option<hash::Sha256Digest>,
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

#[derive(Debug, Default)]
pub struct Inventory {
    pub registry: Vec<RegistryBackup>,
    pub traces: Vec<QuarantinedTrace>,
    pub startup: Vec<StartupEntry>,
    pub journal: Vec<JournalEvent>,
    pub errors: Vec<String>,
    pub truncated: bool,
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

pub fn scan_inventory() -> Inventory {
    let mut inventory = Inventory::default();

    match scan_registry_backups() {
        Ok((backups, truncated)) => {
            inventory.registry = backups;
            inventory.truncated = truncated;
        }
        Err(err) => inventory
            .errors
            .push(format!("Не удалось прочитать .reg-бэкапы: {err}")),
    }

    match traces::load_quarantine() {
        Ok(store) => inventory.traces = store.entries,
        Err(err) => inventory
            .errors
            .push(format!("Не удалось прочитать карантин следов: {err}")),
    }

    match startup::scan_entries() {
        Ok(entries) => {
            inventory.startup = entries.into_iter().filter(|entry| !entry.enabled).collect()
        }
        Err(err) => inventory.errors.push(format!(
            "Не удалось прочитать отключённую автозагрузку: {err}"
        )),
    }

    match recent_journal(JOURNAL_LIMIT) {
        Ok(events) => inventory.journal = events,
        Err(err) => inventory
            .errors
            .push(format!("Не удалось прочитать журнал операций: {err}")),
    }

    inventory
}

fn scan_registry_backups() -> Result<(Vec<RegistryBackup>, bool)> {
    let root = config::backups_dir();
    if !root.is_dir() {
        return Ok((Vec::new(), false));
    }

    let mut candidates: Vec<(PathBuf, Option<DateTime<Utc>>)> = Vec::new();
    for entry in WalkDir::new(&root)
        .max_depth(WALK_DEPTH)
        .follow_links(false)
        .into_iter()
        .filter_map(|entry| entry.ok())
    {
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
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .map(DateTime::<Utc>::from);
        candidates.push((entry.path().to_path_buf(), modified));
    }

    candidates.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    let truncated = candidates.len() > BACKUP_LIMIT;
    candidates.truncate(BACKUP_LIMIT);

    let mut backups = Vec::new();
    for (path, _) in candidates {
        match read_backup(&root, &path) {
            Ok(backup) => backups.push(backup),
            Err(err) => {
                tracing::warn!(%err, path = %path.display(), "failed to read registry backup");
            }
        }
    }
    Ok((backups, truncated))
}

fn read_backup(root: &Path, path: &Path) -> Result<RegistryBackup> {
    let metadata =
        fs::metadata(path).with_context(|| format!("не удалось прочитать {}", path.display()))?;
    let relative = path.strip_prefix(root).unwrap_or(path);
    let group = relative
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.to_string_lossy().to_string())
        .unwrap_or_else(|| "backups".to_owned());

    let (targets, truncated, deletes, value_deletes) = parse_targets_preview(path)?;
    let digest = if metadata.len() <= MAX_BACKUP_BYTES {
        Some(hash::sha256_file(path)?)
    } else {
        None
    };

    Ok(RegistryBackup {
        path: path.to_path_buf(),
        label: relative.to_string_lossy().to_string(),
        group,
        created_at: metadata.modified().ok().map(DateTime::<Utc>::from),
        size: metadata.len(),
        hash: digest,
        targets,
        truncated,
        deletes,
        value_deletes,
    })
}

fn parse_targets_preview(path: &Path) -> Result<(Vec<BackupTarget>, bool, usize, usize)> {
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
    ))
}

fn parse_targets(path: &Path) -> Result<(Vec<BackupTarget>, bool, usize, usize)> {
    let mut file =
        File::open(path).with_context(|| format!("не удалось открыть {}", path.display()))?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_BACKUP_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("не удалось прочитать {}", path.display()))?;
    let byte_truncated = bytes.len() as u64 > MAX_BACKUP_BYTES;
    if byte_truncated {
        bytes.truncate(MAX_BACKUP_BYTES as usize);
    }

    let text = reg_file::decode_text(&bytes);
    let (targets, target_truncated, deletes, value_deletes) =
        parse_targets_from_text(&text, TARGET_LIMIT);
    Ok((
        targets,
        byte_truncated || target_truncated,
        deletes,
        value_deletes,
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
    if line.starts_with('[') {
        return false;
    }
    let Some(equal) = line.find('=') else {
        return false;
    };
    line[equal + 1..].trim() == "-"
}

fn covering_targets(targets: &[BackupTarget]) -> Vec<BackupTarget> {
    let mut sorted = targets.to_vec();
    sorted.sort_by(|left, right| {
        left.hive
            .short()
            .cmp(right.hive.short())
            .then_with(|| left.path.to_lowercase().cmp(&right.path.to_lowercase()))
    });
    let mut roots: Vec<BackupTarget> = Vec::new();
    for target in sorted {
        let path = target.path.to_lowercase();
        let covered = roots.iter().any(|root| {
            root.hive == target.hive && {
                let root_path = root.path.to_lowercase();
                root_path.is_empty()
                    || path == root_path
                    || path.starts_with(&format!("{root_path}\\"))
            }
        });
        if !covered {
            roots.push(target);
        }
    }
    roots
}

pub fn restore_registry(backup: &RegistryBackup) -> Result<RestoreReport> {
    restore_registry_at(backup, &config::backups_dir())
}

/// Rebuilds metadata for one `.reg` file inside the backup directory.
pub fn inspect_backup(path: &Path) -> Result<RegistryBackup> {
    let root = config::backups_dir();
    ensure_inside(path, &root)?;
    read_backup(&root, path)
}

/// Restores every `.reg` file in one cleanup backup directory. Used by the
/// "undo last cleanup" action.
pub fn restore_backup_directory(dir: &Path) -> Result<(usize, usize)> {
    if !dir.is_dir() {
        bail!("Каталог бэкапа не найден: {}", dir.display());
    }
    ensure_inside_root(dir, &config::backups_dir())?;
    let previous = registry_editor::current_view();
    registry_editor::set_view(RegistryView::Native);
    let result = restore_backup_directory_native(dir);
    registry_editor::set_view(previous);
    result
}

fn restore_backup_directory_native(dir: &Path) -> Result<(usize, usize)> {
    let mut restored = 0_usize;
    let mut errors = 0_usize;
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("не удалось прочитать {}", dir.display()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("reg"))
        })
        .collect();
    files.sort();

    for path in files {
        match inspect_backup(&path).and_then(|backup| restore_registry(&backup)) {
            Ok(_) => restored += 1,
            Err(err) => {
                tracing::warn!(%err, path = %path.display(), "failed to undo registry backup");
                errors += 1;
            }
        }
    }

    if restored == 0 && errors > 0 {
        bail!(
            "Не удалось восстановить ни одного файла из {}",
            dir.display()
        );
    }
    Ok((restored, errors))
}

fn restore_registry_at(backup: &RegistryBackup, backups_root: &Path) -> Result<RestoreReport> {
    ensure_inside(backup.path.as_path(), backups_root)?;

    let current_hash = hash::sha256_file(&backup.path)?;
    if let Some(expected) = backup.hash
        && current_hash != expected
    {
        bail!(
            "Файл бэкапа изменился после предпросмотра; восстановление отменено. \
             Обновите список бэкапов и повторите выбор"
        );
    }

    let (targets, truncated, deletes, value_deletes) = parse_targets(&backup.path)?;
    if targets.is_empty() {
        bail!("В файле .reg не удалось определить разделы; восстановление отменено");
    }
    if truncated {
        bail!(
            "Файл бэкапа распознан не полностью; восстановление отменено, \
             чтобы не перезаписать разделы без страховых копий"
        );
    }
    if deletes > backup.deletes || value_deletes > backup.value_deletes {
        bail!(
            "Файл содержит удаления, которых не было в предпросмотре \
             (разделов {} против {}, значений {} против {}); обновите список бэкапов и повторите выбор",
            deletes,
            backup.deletes,
            value_deletes,
            backup.value_deletes
        );
    }

    let stamp = crate::core::unique_stamp();
    let safety_dir = backups_root.join(format!("pre-restore-{stamp}"));
    let mut report = RestoreReport::default();

    // A file that only contains root values does not need a copy of the whole
    // hive; a file with child keys does.
    let recurse = targets.iter().any(|target| !target.path.trim().is_empty());
    for target in covering_targets(&targets) {
        if registry_editor::open_key(target.hive, &target.path).is_err() {
            continue;
        }
        let path = registry_editor::backup_key_to(target.hive, &target.path, &safety_dir, recurse)?;
        report.safety_backups.push(path);
    }

    registry_editor::import_reg_file_checked(&backup.path, Some(current_hash))?;

    journal(json!({
        "ts": Utc::now().to_rfc3339(),
        "event": "backup_restored",
        "backup": backup.path.display().to_string(),
        "keys": targets.iter().map(target_display).collect::<Vec<_>>(),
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
        let backup = RegistryBackup {
            path: backup_path,
            label: "test".to_owned(),
            group: "test".to_owned(),
            created_at: None,
            size: 0,
            hash: None,
            targets: vec![BackupTarget {
                hive: EditorHive::Hkcu,
                path: path.clone(),
            }],
            truncated: false,
            deletes: 0,
            value_deletes: 0,
        };

        let key = CURRENT_USER.options().read().write().open(&path).unwrap();
        key.set_string("Value", "after").unwrap();
        drop(key);

        let report = restore_registry_at(&backup, dir.path()).unwrap();
        assert!(!report.safety_backups.is_empty());

        let key = CURRENT_USER.open(&path).unwrap();
        assert_eq!(key.get_string("Value").unwrap(), "before");
        drop(key);
        let _ = CURRENT_USER.remove_tree(&path);
    }

    #[test]
    fn covering_targets_keeps_only_top_most_roots() {
        let targets = vec![
            BackupTarget {
                hive: EditorHive::Hkcu,
                path: r"Software\A\B\C".to_owned(),
            },
            BackupTarget {
                hive: EditorHive::Hkcu,
                path: r"Software\A".to_owned(),
            },
            BackupTarget {
                hive: EditorHive::Hkcu,
                path: r"Software\A\B".to_owned(),
            },
            BackupTarget {
                hive: EditorHive::Hkcu,
                path: r"Software\X".to_owned(),
            },
            BackupTarget {
                hive: EditorHive::Hklm,
                path: r"SOFTWARE\A".to_owned(),
            },
        ];
        let roots = covering_targets(&targets);
        let labels: Vec<String> = roots
            .iter()
            .map(|target| format!("{}\\{}", target.hive.short(), target.path))
            .collect();
        assert_eq!(
            labels,
            vec![
                r"HKCU\Software\A".to_owned(),
                r"HKCU\Software\X".to_owned(),
                r"HKLM\SOFTWARE\A".to_owned(),
            ]
        );
    }

    #[test]
    fn a_root_target_covers_the_whole_hive() {
        let targets = vec![
            BackupTarget {
                hive: EditorHive::Hkcu,
                path: String::new(),
            },
            BackupTarget {
                hive: EditorHive::Hkcu,
                path: r"Software\A".to_owned(),
            },
            BackupTarget {
                hive: EditorHive::Hklm,
                path: r"SOFTWARE\A".to_owned(),
            },
        ];
        let roots = covering_targets(&targets);
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0].hive, EditorHive::Hkcu);
        assert!(roots[0].path.is_empty());
        assert_eq!(roots[1].hive, EditorHive::Hklm);
    }

    #[test]
    fn restores_a_whole_cleanup_directory() {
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

        let (restored, errors) = restore_backup_directory(&dir).unwrap();
        assert_eq!(restored, 1);
        assert_eq!(errors, 0);
        let key = CURRENT_USER.open(&path).unwrap();
        assert_eq!(key.get_string("Value").unwrap(), "before");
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
            path: backup_path.clone(),
            label: "test".to_owned(),
            group: "test".to_owned(),
            created_at: None,
            size: 0,
            hash: Some(digest),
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
            path: backup_path,
            label: "empty".to_owned(),
            group: "test".to_owned(),
            created_at: None,
            size: 0,
            hash: None,
            targets: Vec::new(),
            truncated: false,
            deletes: 0,
            value_deletes: 0,
        };
        assert!(restore_registry_at(&backup, dir.path()).is_err());
    }
}
