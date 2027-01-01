use std::{
    collections::HashSet,
    fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    config,
    core::{
        fs_atomic, fs_move,
        journal::Journal,
        path_guard,
        registry::{RegistryHive, STARTUP_KEYS},
        registry_editor::{self, EditorHive, RegistryView},
        registry_export::{self, ExportView},
        registry_import,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartupSource {
    HkcuRun,
    HklmRun,
    HkcuRunOnce,
    HklmRunOnce,
    UserFolder,
    CommonFolder,
}

impl StartupSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::HkcuRun => "HKCU Run",
            Self::HklmRun => "HKLM Run",
            Self::HkcuRunOnce => "HKCU RunOnce",
            Self::HklmRunOnce => "HKLM RunOnce",
            Self::UserFolder => "Папка пользователя",
            Self::CommonFolder => "Общая папка",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::HkcuRun | Self::HkcuRunOnce => "HKCU",
            Self::HklmRun | Self::HklmRunOnce => "HKLM",
            Self::UserFolder => "Пользователь",
            Self::CommonFolder => "Общая",
        }
    }
}

fn startup_source(hive: RegistryHive, key_path: &str) -> StartupSource {
    let run_once = key_path.to_ascii_lowercase().ends_with("runonce");
    match (hive, run_once) {
        (RegistryHive::CurrentUser, false) => StartupSource::HkcuRun,
        (RegistryHive::CurrentUser, true) => StartupSource::HkcuRunOnce,
        (RegistryHive::LocalMachine, false) => StartupSource::HklmRun,
        (RegistryHive::LocalMachine, true) => StartupSource::HklmRunOnce,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DisabledKind {
    Registry {
        hive: String,
        key_path: String,
        value_name: String,
        value_type: u32,
        value_bytes: Vec<u8>,
    },
    Folder {
        original_path: PathBuf,
        stored_path: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisabledEntry {
    pub source: StartupSource,
    pub title: String,
    pub command: String,
    pub disabled_at: String,
    pub kind: DisabledKind,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct DisabledStore {
    pub entries: Vec<DisabledEntry>,
}

#[derive(Debug, Clone)]
pub enum StartupEntryKind {
    Registry {
        hive: RegistryHive,
        key_path: String,
        value_name: String,
    },
    Folder {
        path: PathBuf,
    },
    Disabled(DisabledEntry),
}

#[derive(Debug, Clone)]
pub struct StartupEntry {
    pub title: String,
    pub command: String,
    pub source: StartupSource,
    pub enabled: bool,
    pub kind: StartupEntryKind,
}

pub fn scan_entries() -> Result<Vec<StartupEntry>> {
    verify_default_profile_storage()?;
    scan_entries_with_store(&config::startup_store_path())
}

fn scan_entries_with_store(store_path: &Path) -> Result<Vec<StartupEntry>> {
    let store = load_store(store_path)?;
    let mut entries = Vec::new();
    let mut live_registry: HashSet<(String, String, String)> = HashSet::new();
    let mut live_folders: HashSet<PathBuf> = HashSet::new();

    for (hive, key_path) in STARTUP_KEYS {
        let Ok(Some(key)) =
            registry_export::open_checked(hive.root(), key_path, ExportView::Native, false, false)
        else {
            continue;
        };
        let Ok(values) = key.values() else {
            continue;
        };

        for (name, _) in values {
            let id = (
                hive.short().to_owned(),
                (*key_path).to_owned(),
                name.clone(),
            );
            live_registry.insert(id);

            let command = key.get_string(&name).unwrap_or_default();
            entries.push(StartupEntry {
                title: name.clone(),
                command,
                source: startup_source(*hive, key_path),
                enabled: true,
                kind: StartupEntryKind::Registry {
                    hive: *hive,
                    key_path: (*key_path).to_owned(),
                    value_name: name,
                },
            });
        }
    }

    for (source, folder) in startup_folders() {
        // Hold the verified standard folder and its ancestors in place while
        // enumerating it; don't follow a junction introduced after the scan.
        let Ok(_folder_guard) = path_guard::GuardedPath::pin(&folder) else {
            continue;
        };
        let Ok(read_dir) = fs::read_dir(&folder) else {
            continue;
        };

        for entry in read_dir.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_file() {
                continue;
            }
            let file_name = entry.file_name().to_string_lossy().to_string();
            if file_name.eq_ignore_ascii_case("desktop.ini") {
                continue;
            }
            live_folders.insert(path.clone());

            entries.push(StartupEntry {
                title: file_name,
                command: path.display().to_string(),
                source,
                enabled: true,
                kind: StartupEntryKind::Folder { path },
            });
        }
    }

    for disabled in store.entries {
        let stale = match &disabled.kind {
            DisabledKind::Registry {
                hive,
                key_path,
                value_name,
                ..
            } => live_registry.contains(&(hive.clone(), key_path.clone(), value_name.clone())),
            DisabledKind::Folder { original_path, .. } => live_folders.contains(original_path),
        };
        if stale {
            continue;
        }
        entries.push(StartupEntry {
            title: disabled.title.clone(),
            command: disabled.command.clone(),
            source: disabled.source,
            enabled: false,
            kind: StartupEntryKind::Disabled(disabled),
        });
    }

    entries.sort_by(|left, right| {
        right
            .enabled
            .cmp(&left.enabled)
            .then_with(|| left.title.to_lowercase().cmp(&right.title.to_lowercase()))
    });

    Ok(entries)
}

fn validate_user_scope(entry: &StartupEntry) -> Result<()> {
    let source_allowed = matches!(
        entry.source,
        StartupSource::HkcuRun | StartupSource::HkcuRunOnce | StartupSource::UserFolder
    );
    let hive_allowed = match &entry.kind {
        StartupEntryKind::Registry { hive, .. } => *hive == RegistryHive::CurrentUser,
        StartupEntryKind::Disabled(DisabledEntry {
            kind: DisabledKind::Registry { hive, .. },
            ..
        }) => hive == "HKCU",
        _ => true,
    };
    if !source_allowed || !hive_allowed {
        bail!(
            "Изменение общей автозагрузки временно отключено: резервные записи хранятся в профиле пользователя без проверки их происхождения. Используйте штатные средства Windows. Ранее сохранённые данные не изменены; для восстановления проверьте соответствующие файлы карантина и .reg-копии в каталоге ChipClean перед ручным восстановлением."
        );
    }
    Ok(())
}

pub fn toggle_entry(entry: &StartupEntry) -> Result<String> {
    validate_user_scope(entry)?;
    crate::win::unelevated::verify_current_interactive_medium().context("Автозагрузка доступна только для просмотра в окне с повышенными правами. Используйте управление автозагрузкой Windows; ранее сохранённые записи не удаляются.")?;
    verify_default_profile_storage()?;
    let _guard = crate::core::quarantine::lock_mutations();
    let startup_roots: Vec<PathBuf> = startup_folders()
        .into_iter()
        .filter(|(source, _)| *source == StartupSource::UserFolder)
        .map(|(_, folder)| folder)
        .collect();
    let allowed_registry_keys: Vec<_> = STARTUP_KEYS
        .iter()
        .copied()
        .filter(|(hive, _)| *hive == RegistryHive::CurrentUser)
        .collect();
    toggle_entry_with_paths(
        entry,
        &config::startup_store_path(),
        &config::backups_dir(),
        &config::startup_quarantine_dir(),
        &startup_roots,
        &allowed_registry_keys,
    )
}

fn toggle_entry_with_paths(
    entry: &StartupEntry,
    store_path: &Path,
    backup_dir: &Path,
    quarantine_dir: &Path,
    startup_roots: &[PathBuf],
    allowed_registry_keys: &[(RegistryHive, &str)],
) -> Result<String> {
    match (&entry.kind, entry.enabled) {
        (
            StartupEntryKind::Registry {
                hive,
                key_path,
                value_name,
            },
            true,
        ) => disable_registry(
            *hive,
            key_path,
            value_name,
            store_path,
            backup_dir,
            allowed_registry_keys,
        ),
        (StartupEntryKind::Folder { path }, true) => {
            disable_folder(path, store_path, quarantine_dir, startup_roots)
        }
        (StartupEntryKind::Disabled(disabled), false) => enable_disabled(
            disabled,
            store_path,
            quarantine_dir,
            startup_roots,
            allowed_registry_keys,
        ),
        _ => bail!("Состояние записи изменилось; обновите список."),
    }
}

fn ensure_allowed_registry_key(
    hive: RegistryHive,
    key_path: &str,
    allowed: &[(RegistryHive, &str)],
) -> Result<()> {
    let normalized = key_path.trim().trim_matches('\\').to_ascii_lowercase();
    if allowed.iter().any(|(allowed_hive, allowed_path)| {
        *allowed_hive == hive && allowed_path.to_ascii_lowercase() == normalized
    }) {
        Ok(())
    } else {
        bail!(
            "Раздел {}\\{} вне разрешённого списка автозагрузки; операция отменена.",
            hive.short(),
            key_path
        )
    }
}

fn disable_registry(
    hive: RegistryHive,
    key_path: &str,
    value_name: &str,
    store_path: &Path,
    backup_dir: &Path,
    allowed_registry_keys: &[(RegistryHive, &str)],
) -> Result<String> {
    ensure_allowed_registry_key(hive, key_path, allowed_registry_keys)?;
    let _mutation = registry_editor::mutation_guard()?;
    let key =
        registry_export::open_checked(hive.root(), key_path, ExportView::Native, true, false)?
            .context("Раздел автозагрузки не найден")?;
    let value = registry_editor::checked_value(&key, value_name)?
        .context("Значение автозагрузки не найдено")?;
    registry_export::validate_raw_value(u32::from(value.ty()), value.as_ref())?;
    let value_type = value.ty();
    let value_bytes = value.as_ref().to_vec();
    let command = key.get_string(value_name).unwrap_or_default();

    let mut store = load_store(store_path)?;
    let _backup_guard = create_guarded_directory(backup_dir)?;
    let editor_hive = match hive {
        RegistryHive::CurrentUser => EditorHive::Hkcu,
        RegistryHive::LocalMachine => EditorHive::Hklm,
    };
    let backup = registry_editor::with_view(RegistryView::Native, || {
        registry_editor::backup_values_to(
            editor_hive,
            key_path,
            backup_dir,
            &[(value_name.to_owned(), Some(value.clone()))],
        )
    })?;

    // Keep an intent before changing the registry. A crash before removal
    // leaves a live value (the stale record is hidden); a crash after removal
    // still leaves enough information to undo it.
    store.entries.retain(|entry| !matches!(&entry.kind,
        DisabledKind::Registry { hive: old_hive, key_path: old_key, value_name: old_name, .. }
        if old_hive.eq_ignore_ascii_case(hive.short()) && old_key.eq_ignore_ascii_case(key_path) && old_name.eq_ignore_ascii_case(value_name)));
    let source = startup_source(hive, key_path);
    store.entries.push(DisabledEntry {
        source,
        title: value_name.to_owned(),
        command,
        disabled_at: now(),
        kind: DisabledKind::Registry {
            hive: hive.short().to_owned(),
            key_path: key_path.to_owned(),
            value_name: value_name.to_owned(),
            value_type: u32::from(value_type),
            value_bytes,
        },
    });

    save_store(store_path, &store)
        .context("не удалось сохранить запись восстановления; значение не изменено")?;
    let latest = registry_editor::checked_value(&key, value_name)?
        .context("значение изменилось после создания резервной копии")?;
    if latest != value {
        bail!("Значение изменилось после создания резервной копии; операция отменена.");
    }
    key.remove_value(value_name)
        .context("не удалось удалить значение автозагрузки; запись восстановления сохранена")?;

    journal(json!({
        "ts": now(),
        "event": "startup_disabled",
        "source": source.label(),
        "title": value_name,
        "key": format!("{}\\{}", hive.short(), key_path),
        "backup": backup.display().to_string(),
    }));

    Ok(format!("Отключено. Бэкап: {}", backup.display()))
}

fn disable_folder(
    path: &Path,
    store_path: &Path,
    quarantine_dir: &Path,
    startup_roots: &[PathBuf],
) -> Result<String> {
    if !path.is_file() {
        bail!("Элемент автозагрузки не является файлом");
    }
    path_guard::ensure_not_reparse(path)?;
    path_guard::ensure_direct_child(path, startup_roots)?;

    let _quarantine_guard = create_guarded_directory(quarantine_dir)?;

    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "startup-item".to_owned());
    let mut store = load_store(store_path)?;
    let stored_path = unique_quarantine_path(quarantine_dir, &file_name);

    for entry in &store.entries {
        if let DisabledKind::Folder {
            original_path,
            stored_path,
        } = &entry.kind
            && original_path == path
            && stored_path.try_exists()?
        {
            bail!("Для файла уже существует копия в карантине; проверьте её перед отключением.");
        }
    }
    store.entries.retain(|entry| {
        !matches!(&entry.kind,
        DisabledKind::Folder { original_path, .. } if original_path == path)
    });
    let source = source_for_folder(path);
    store.entries.push(DisabledEntry {
        source,
        title: file_name,
        command: path.display().to_string(),
        disabled_at: now(),
        kind: DisabledKind::Folder {
            original_path: path.to_path_buf(),
            stored_path: stored_path.clone(),
        },
    });

    save_store(store_path, &store)
        .context("не удалось сохранить запись восстановления; файл не изменён")?;
    fs_move::move_path(path, &stored_path).with_context(|| {
        format!(
            "не удалось переместить {}; запись восстановления сохранена в {}",
            path.display(),
            store_path.display()
        )
    })?;

    journal(json!({
        "ts": now(),
        "event": "startup_folder_disabled",
        "source": source.label(),
        "title": path.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default(),
        "original": path.display().to_string(),
        "quarantine": stored_path.display().to_string(),
    }));

    Ok(format!("Перемещено в карантин: {}", stored_path.display()))
}

fn enable_disabled(
    disabled: &DisabledEntry,
    store_path: &Path,
    quarantine_dir: &Path,
    startup_roots: &[PathBuf],
    allowed_registry_keys: &[(RegistryHive, &str)],
) -> Result<String> {
    let mut store = load_store(store_path)?;
    let position = store
        .entries
        .iter()
        .position(|entry| entry == disabled)
        .ok_or_else(|| anyhow!("Запись не найдена в хранилище; обновите список."))?;

    match &disabled.kind {
        DisabledKind::Registry {
            hive,
            key_path,
            value_name,
            value_type,
            value_bytes,
        } => {
            let hive = parse_hive(hive)?;
            ensure_allowed_registry_key(hive, key_path, allowed_registry_keys)?;
            let _mutation = registry_editor::mutation_guard()?;
            let key = registry_export::open_checked(
                hive.root(),
                key_path,
                ExportView::Native,
                true,
                false,
            )?
            .context("Раздел автозагрузки не найден")?;
            if registry_editor::checked_value(&key, value_name)?.is_some() {
                bail!("Значение уже существует в реестре; включение отменено.");
            }
            registry_import::apply_raw_value(&key, value_name, *value_type, value_bytes)?;

            finish_restore_index(&mut store, position, |store| save_store(store_path, store))?;

            journal(json!({
                "ts": now(),
                "event": "startup_enabled",
                "source": disabled.source.label(),
                "title": disabled.title,
                "key": format!("{}\\{}", hive.short(), key_path),
            }));

            Ok("Включено".to_owned())
        }
        DisabledKind::Folder {
            original_path,
            stored_path,
        } => {
            if original_path.exists() {
                bail!("Файл уже существует: {}", original_path.display());
            }
            if !stored_path.is_file() {
                bail!("Файл карантина не найден: {}", stored_path.display());
            }
            path_guard::ensure_not_reparse(stored_path)?;
            let quarantine_roots = [quarantine_dir.to_path_buf()];
            path_guard::ensure_existing_within(stored_path, &quarantine_roots)?;

            let destination = path_guard::canonical_destination(original_path)?;
            path_guard::ensure_direct_child(&destination, startup_roots)?;

            fs_move::move_path(stored_path, &destination).with_context(|| {
                format!(
                    "не удалось вернуть {} на место {}",
                    stored_path.display(),
                    destination.display()
                )
            })?;

            finish_restore_index(&mut store, position, |store| save_store(store_path, store))?;

            journal(json!({
                "ts": now(),
                "event": "startup_folder_enabled",
                "source": disabled.source.label(),
                "title": disabled.title,
                "original": destination.display().to_string(),
            }));

            Ok("Включено".to_owned())
        }
    }
}

fn finish_restore_index(
    store: &mut DisabledStore,
    position: usize,
    save: impl FnOnce(&DisabledStore) -> Result<()>,
) -> Result<()> {
    store.entries.remove(position);
    // The value/file is already restored. If persisting the index fails, keep
    // the restored copy in place; a second destructive operation could remove
    // modifications made by its owner after restoration.
    save(store).context("Объект восстановлен, но обновление индекса не подтверждено; проверьте состояние и обновите список.")
}

fn load_store(path: &Path) -> Result<DisabledStore> {
    let guard = match path_guard::GuardedPath::pin(path) {
        Ok(guard) => guard,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(DisabledStore::default()),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("Не удалось безопасно прочитать {}", path.display()));
        }
    };
    const MAX_STORE_BYTES: u64 = 16 * 1024 * 1024;
    if !guard.metadata()?.is_file() || guard.metadata()?.len() > MAX_STORE_BYTES {
        bail!("Недопустимый размер или тип файла восстановления");
    }
    let mut raw = String::new();
    fs::File::open(path)?
        .take(MAX_STORE_BYTES + 1)
        .read_to_string(&mut raw)?;
    if raw.len() as u64 > MAX_STORE_BYTES {
        bail!("Файл восстановления слишком большой");
    }
    serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .with_context(|| format!("Не удалось разобрать {}", path.display()))
}

fn save_store(path: &Path, store: &DisabledStore) -> Result<()> {
    fs_atomic::write_json_atomic(path, store)
}

fn same_path(left: &Path, right: &Path) -> bool {
    path_guard::is_within(left, right) && path_guard::is_within(right, left)
}

/// The known-folder registry may redirect AppData to any ordinary directory,
/// not only a junction. Never use redirected paths to read elevated recovery
/// data or enumerate arbitrary directories as Startup.
fn verified_profile_folder(folder: &Path, suffix: &str) -> Result<()> {
    let profile = crate::win::paths::profile().context("Профиль Windows недоступен")?;
    let expected = profile.join(suffix);
    // Reject lexical redirection before even probing the actual directory.
    if !same_path(folder, &expected) {
        bail!("Перенаправленный каталог профиля не поддерживается");
    }
    let profile_guard = path_guard::GuardedPath::pin(&profile)?;
    let expected_guard = path_guard::GuardedPath::pin(&expected)?;
    let folder_guard = path_guard::GuardedPath::pin(folder)?;
    if expected_guard.identity()? != folder_guard.identity()?
        || !folder_guard.metadata()?.is_dir()
        || !folder_guard.parent_in_scope(profile_guard.identity()?, false)?
    {
        bail!("Перенаправленный каталог профиля не поддерживается");
    }
    Ok(())
}

fn create_guarded_directory(path: &Path) -> Result<path_guard::GuardedPath> {
    let mut previous = None;
    for prefix in path_guard::checked_prefixes(path)? {
        let guard = match path_guard::GuardedPath::pin(&prefix) {
            Ok(guard) => guard,
            Err(err) if err.kind() == ErrorKind::NotFound && previous.is_some() => {
                // The preceding directory remains pinned until the new one is opened.
                fs::create_dir(&prefix)?;
                path_guard::GuardedPath::pin(&prefix)?
            }
            Err(err) => return Err(err.into()),
        };
        if !guard.metadata()?.is_dir() {
            bail!("Некорректный каталог восстановления");
        }
        previous = Some(guard);
    }
    previous.context("Не указан каталог восстановления")
}

fn verify_default_profile_storage() -> Result<()> {
    let local = crate::win::paths::local_app_data().context("AppData недоступна")?;
    verified_profile_folder(&local, r"AppData\Local")?;
    let log = config::log_dir();
    if same_path(&local, &log) || !path_guard::is_within(&log, &local) {
        bail!("Хранилище восстановления находится вне профиля пользователя");
    }
    for prefix in path_guard::checked_prefixes(&log)? {
        match path_guard::GuardedPath::pin(&prefix) {
            Ok(guard) if guard.metadata()?.is_dir() => {}
            Ok(_) => bail!("Некорректный каталог восстановления"),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn startup_folders() -> Vec<(StartupSource, PathBuf)> {
    let mut folders = Vec::new();
    if let Some(appdata) = crate::win::paths::roaming_app_data() {
        let root = appdata.join(r"Microsoft\Windows\Start Menu\Programs\Startup");
        if verified_profile_folder(&appdata, r"AppData\Roaming").is_ok()
            && path_guard::GuardedPath::pin(&root)
                .is_ok_and(|guard| guard.metadata().is_ok_and(|metadata| metadata.is_dir()))
        {
            folders.push((StartupSource::UserFolder, root));
        } else {
            tracing::warn!("unverified or redirected user Startup folder skipped");
        }
    }
    if let (Some(programdata), Some(system_drive)) = (
        crate::win::paths::program_data(),
        crate::win::paths::system_drive(),
    ) {
        let root = programdata.join(r"Microsoft\Windows\Start Menu\Programs\Startup");
        if same_path(&programdata, &system_drive.join("ProgramData"))
            && path_guard::GuardedPath::pin(&root)
                .is_ok_and(|guard| guard.metadata().is_ok_and(|metadata| metadata.is_dir()))
        {
            folders.push((StartupSource::CommonFolder, root));
        } else {
            tracing::warn!("unverified or redirected common Startup folder skipped");
        }
    }
    folders
}

fn source_for_folder(path: &Path) -> StartupSource {
    let text = path.to_string_lossy().to_lowercase();
    let common = crate::win::paths::program_data()
        .map(|path| path.join(r"Microsoft\Windows\Start Menu\Programs\Startup"))
        .map(|path| path.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    if !common.is_empty() && text.starts_with(&common) {
        StartupSource::CommonFolder
    } else {
        StartupSource::UserFolder
    }
}

fn unique_quarantine_path(dir: &Path, file_name: &str) -> PathBuf {
    let stamp = Utc::now().format("%Y%m%d-%H%M%S-%3f");
    let mut candidate = dir.join(format!("{stamp}-{file_name}"));
    let mut counter = 1_u32;

    while candidate.exists() {
        candidate = dir.join(format!("{stamp}-{counter}-{file_name}"));
        counter += 1;
    }

    candidate
}

fn parse_hive(value: &str) -> Result<RegistryHive> {
    match value {
        "HKCU" => Ok(RegistryHive::CurrentUser),
        "HKLM" => Ok(RegistryHive::LocalMachine),
        other => bail!("неизвестная ветка реестра: {other}"),
    }
}

fn journal(event: serde_json::Value) {
    match Journal::open() {
        Ok(mut journal) => {
            if let Err(err) = journal.record(event) {
                tracing::warn!(%err, "failed to write startup journal event");
            } else {
                let _ = journal.flush();
            }
        }
        Err(err) => tracing::warn!(%err, "failed to open operations journal"),
    }
}

fn now() -> String {
    Utc::now().to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_registry::CURRENT_USER;

    #[test]
    fn rejects_machine_scope_even_if_source_label_is_user() {
        let entry = StartupEntry {
            title: "Test".to_owned(),
            command: "test.exe".to_owned(),
            source: StartupSource::HkcuRun,
            enabled: true,
            kind: StartupEntryKind::Registry {
                hive: RegistryHive::LocalMachine,
                key_path: "Software\\Test".to_owned(),
                value_name: "Test".to_owned(),
            },
        };
        assert!(validate_user_scope(&entry).is_err());
    }

    #[test]
    fn failed_restore_index_write_does_not_remove_restored_file() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("restored.lnk");
        fs::write(&original, b"restored then modified").unwrap();
        let mut store = DisabledStore {
            entries: vec![DisabledEntry {
                source: StartupSource::UserFolder,
                title: "Test".into(),
                command: "test.lnk".into(),
                disabled_at: now(),
                kind: DisabledKind::Folder {
                    original_path: original.clone(),
                    stored_path: dir.path().join("stored.lnk"),
                },
            }],
        };
        let persisted = dir.path().join("index.json");
        save_store(&persisted, &store).unwrap();
        assert!(finish_restore_index(&mut store, 0, |_| bail!("simulated save failure")).is_err());
        assert_eq!(fs::read(original).unwrap(), b"restored then modified");
        assert_eq!(load_store(&persisted).unwrap().entries.len(), 1);
    }

    #[test]
    fn corrupt_state_cannot_move_startup_file() {
        let dir = tempfile::tempdir().unwrap();
        let startup = dir.path().join("startup");
        fs::create_dir(&startup).unwrap();
        let original = startup.join("example.lnk");
        fs::write(&original, b"example").unwrap();
        let store = dir.path().join("index.json");
        fs::write(&store, "not json").unwrap();
        let quarantine = dir.path().join("quarantine");
        assert!(disable_folder(&original, &store, &quarantine, &[startup]).is_err());
        assert_eq!(fs::read(&original).unwrap(), b"example");
        assert!(fs::read_dir(quarantine).unwrap().next().is_none());
    }

    #[test]
    fn store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disabled-startup.json");
        let mut store = DisabledStore::default();
        store.entries.push(DisabledEntry {
            source: StartupSource::HkcuRun,
            title: "Test".to_owned(),
            command: "test.exe".to_owned(),
            disabled_at: now(),
            kind: DisabledKind::Registry {
                hive: "HKCU".to_owned(),
                key_path: r"Software\Test\Run".to_owned(),
                value_name: "Test".to_owned(),
                value_type: 1,
                value_bytes: vec![1, 2, 3],
            },
        });

        save_store(&path, &store).unwrap();
        let loaded = load_store(&path).unwrap();
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].title, "Test");
    }

    #[test]
    fn disables_and_enables_registry_value() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanStartup-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let test_root = format!(r"Software\ChipCleanTests-Startup-{unique}");
        let key_path = format!(r"{test_root}\Run");
        let key = CURRENT_USER.create(&key_path).unwrap();
        key.set_string("TestApp", r"C:\Windows\System32\notepad.exe")
            .unwrap();

        let entry = StartupEntry {
            title: "TestApp".to_owned(),
            command: r"C:\Windows\System32\notepad.exe".to_owned(),
            source: StartupSource::HkcuRun,
            enabled: true,
            kind: StartupEntryKind::Registry {
                hive: RegistryHive::CurrentUser,
                key_path: key_path.clone(),
                value_name: "TestApp".to_owned(),
            },
        };

        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("store.json");
        let backup_dir = dir.path().join("backups");
        let quarantine_dir = dir.path().join("quarantine");

        let message = toggle_entry_with_paths(
            &entry,
            &store_path,
            &backup_dir,
            &quarantine_dir,
            &[],
            &[(RegistryHive::CurrentUser, key_path.as_str())],
        )
        .unwrap();
        assert!(message.contains("Отключено"));
        assert!(
            CURRENT_USER
                .open(&key_path)
                .unwrap()
                .get_string("TestApp")
                .is_err()
        );

        let store = load_store(&store_path).unwrap();
        assert_eq!(store.entries.len(), 1);
        let backup_files: Vec<_> = fs::read_dir(&backup_dir).unwrap().flatten().collect();
        assert!(!backup_files.is_empty());

        let disabled = StartupEntry {
            title: store.entries[0].title.clone(),
            command: store.entries[0].command.clone(),
            source: store.entries[0].source,
            enabled: false,
            kind: StartupEntryKind::Disabled(store.entries[0].clone()),
        };

        let message = toggle_entry_with_paths(
            &disabled,
            &store_path,
            &backup_dir,
            &quarantine_dir,
            &[],
            &[(RegistryHive::CurrentUser, key_path.as_str())],
        )
        .unwrap();
        assert_eq!(message, "Включено");
        assert_eq!(
            CURRENT_USER
                .open(&key_path)
                .unwrap()
                .get_string("TestApp")
                .unwrap(),
            r"C:\Windows\System32\notepad.exe"
        );
        assert!(load_store(&store_path).unwrap().entries.is_empty());

        drop(key);
        let _ = CURRENT_USER.remove_tree(&test_root);
    }

    #[test]
    fn disables_and_enables_folder_item() {
        let dir = tempfile::tempdir().unwrap();
        let original_dir = dir.path().join("Startup");
        fs::create_dir_all(&original_dir).unwrap();
        let original = original_dir.join("TestApp.lnk");
        fs::write(&original, b"shortcut").unwrap();

        let store_path = dir.path().join("store.json");
        let quarantine_dir = dir.path().join("quarantine");
        let backup_dir = dir.path().join("backups");

        let entry = StartupEntry {
            title: "TestApp.lnk".to_owned(),
            command: original.display().to_string(),
            source: StartupSource::UserFolder,
            enabled: true,
            kind: StartupEntryKind::Folder {
                path: original.clone(),
            },
        };

        toggle_entry_with_paths(
            &entry,
            &store_path,
            &backup_dir,
            &quarantine_dir,
            std::slice::from_ref(&original_dir),
            &[],
        )
        .unwrap();
        assert!(!original.exists());
        let store = load_store(&store_path).unwrap();
        assert_eq!(store.entries.len(), 1);

        let disabled = StartupEntry {
            title: store.entries[0].title.clone(),
            command: store.entries[0].command.clone(),
            source: store.entries[0].source,
            enabled: false,
            kind: StartupEntryKind::Disabled(store.entries[0].clone()),
        };

        toggle_entry_with_paths(
            &disabled,
            &store_path,
            &backup_dir,
            &quarantine_dir,
            std::slice::from_ref(&original_dir),
            &[],
        )
        .unwrap();
        assert!(original.exists());
        assert!(load_store(&store_path).unwrap().entries.is_empty());
    }

    #[test]
    fn refuses_to_restore_folder_outside_startup_roots() {
        let dir = tempfile::tempdir().unwrap();
        let startup = dir.path().join("Startup");
        let outside = dir.path().join("Outside");
        let quarantine = dir.path().join("quarantine");
        fs::create_dir_all(&startup).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&quarantine).unwrap();

        let stored = quarantine.join("item.lnk");
        fs::write(&stored, b"shortcut").unwrap();
        let original = outside.join("item.lnk");
        let store_path = dir.path().join("store.json");
        let disabled = DisabledEntry {
            source: StartupSource::UserFolder,
            title: "item.lnk".to_owned(),
            command: original.display().to_string(),
            disabled_at: now(),
            kind: DisabledKind::Folder {
                original_path: original.clone(),
                stored_path: stored.clone(),
            },
        };
        save_store(
            &store_path,
            &DisabledStore {
                entries: vec![disabled.clone()],
            },
        )
        .unwrap();
        let entry = StartupEntry {
            title: disabled.title.clone(),
            command: disabled.command.clone(),
            source: disabled.source,
            enabled: false,
            kind: StartupEntryKind::Disabled(disabled),
        };

        let result = toggle_entry_with_paths(
            &entry,
            &store_path,
            &dir.path().join("backups"),
            &quarantine,
            std::slice::from_ref(&startup),
            &[],
        );
        assert!(result.is_err());
        assert!(stored.exists());
        assert!(!original.exists());
        assert_eq!(load_store(&store_path).unwrap().entries.len(), 1);
    }

    #[test]
    fn refuses_to_restore_folder_from_outside_quarantine() {
        let dir = tempfile::tempdir().unwrap();
        let startup = dir.path().join("Startup");
        let quarantine = dir.path().join("quarantine");
        fs::create_dir_all(&startup).unwrap();
        fs::create_dir_all(&quarantine).unwrap();

        let stored = dir.path().join("outside.lnk");
        fs::write(&stored, b"shortcut").unwrap();
        let original = startup.join("item.lnk");
        let store_path = dir.path().join("store.json");
        let disabled = DisabledEntry {
            source: StartupSource::UserFolder,
            title: "item.lnk".to_owned(),
            command: original.display().to_string(),
            disabled_at: now(),
            kind: DisabledKind::Folder {
                original_path: original.clone(),
                stored_path: stored.clone(),
            },
        };
        save_store(
            &store_path,
            &DisabledStore {
                entries: vec![disabled.clone()],
            },
        )
        .unwrap();
        let entry = StartupEntry {
            title: disabled.title.clone(),
            command: disabled.command.clone(),
            source: disabled.source,
            enabled: false,
            kind: StartupEntryKind::Disabled(disabled),
        };

        let result = toggle_entry_with_paths(
            &entry,
            &store_path,
            &dir.path().join("backups"),
            &quarantine,
            std::slice::from_ref(&startup),
            &[],
        );
        assert!(result.is_err());
        assert!(stored.exists());
        assert!(!original.exists());
        assert_eq!(load_store(&store_path).unwrap().entries.len(), 1);
    }

    #[test]
    fn enable_refuses_registry_key_outside_allowlist() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanStartupOutside-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let outside = format!(r"Software\{unique}");
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("store.json");
        let disabled = DisabledEntry {
            source: StartupSource::HkcuRun,
            title: "Debugger".to_owned(),
            command: "cmd.exe".to_owned(),
            disabled_at: now(),
            kind: DisabledKind::Registry {
                hive: "HKCU".to_owned(),
                key_path: outside.clone(),
                value_name: "Debugger".to_owned(),
                value_type: 1,
                value_bytes: b"cmd.exe".to_vec(),
            },
        };
        save_store(
            &store_path,
            &DisabledStore {
                entries: vec![disabled.clone()],
            },
        )
        .unwrap();
        let entry = StartupEntry {
            title: disabled.title.clone(),
            command: disabled.command.clone(),
            source: disabled.source,
            enabled: false,
            kind: StartupEntryKind::Disabled(disabled),
        };

        let result = toggle_entry_with_paths(
            &entry,
            &store_path,
            &dir.path().join("backups"),
            &dir.path().join("quarantine"),
            &[],
            &[(
                RegistryHive::CurrentUser,
                r"Software\Microsoft\Windows\CurrentVersion\Run",
            )],
        );

        assert!(result.is_err());
        assert!(CURRENT_USER.open(&outside).is_err());
        assert_eq!(load_store(&store_path).unwrap().entries.len(), 1);
    }
}
