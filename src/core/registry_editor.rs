#[cfg(test)]
use std::fs;

use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde_json::json;
use windows_registry::{CLASSES_ROOT, CURRENT_CONFIG, CURRENT_USER, Key, LOCAL_MACHINE, USERS};

use crate::core::journal::Journal;

pub const KEY_STATS_LIMIT: usize = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryView {
    Native,
    Wow32,
    Wow64,
}

impl RegistryView {
    pub fn concrete(self) -> Self {
        match self {
            Self::Native if cfg!(target_pointer_width = "64") => Self::Wow64,
            Self::Native => Self::Wow32,
            explicit => explicit,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Native => "Авто",
            Self::Wow32 => "32-bit",
            Self::Wow64 => "64-bit",
        }
    }
}

thread_local! {
    static REGISTRY_VIEW: std::cell::Cell<RegistryView> = const { std::cell::Cell::new(RegistryView::Native) };
}

pub fn set_view(view: RegistryView) {
    REGISTRY_VIEW.set(view);
}

pub fn current_view() -> RegistryView {
    REGISTRY_VIEW.get()
}

/// Bind the view for the lifetime of a single worker/operation. Other
/// threads changing their own UI selection cannot retarget this operation.
pub fn with_view<T>(view: RegistryView, run: impl FnOnce() -> T) -> T {
    struct ResetView(RegistryView);
    impl Drop for ResetView {
        fn drop(&mut self) {
            set_view(self.0);
        }
    }
    let previous = current_view();
    set_view(view);
    let _reset = ResetView(previous);
    run()
}

fn export_view() -> crate::core::registry_export::ExportView {
    match current_view() {
        RegistryView::Native => crate::core::registry_export::ExportView::Native,
        RegistryView::Wow32 => crate::core::registry_export::ExportView::Wow32,
        RegistryView::Wow64 => crate::core::registry_export::ExportView::Wow64,
    }
}

pub const REG_SZ: u32 = 1;
pub const REG_EXPAND_SZ: u32 = 2;
pub const REG_BINARY: u32 = 3;
pub const REG_DWORD: u32 = 4;
pub const REG_MULTI_SZ: u32 = 7;
pub const REG_QWORD: u32 = 11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorHive {
    Hkcu,
    Hklm,
    Hkcr,
    Hku,
    Hkcc,
}

impl EditorHive {
    pub fn label(self) -> &'static str {
        match self {
            Self::Hkcu => "HKEY_CURRENT_USER",
            Self::Hklm => "HKEY_LOCAL_MACHINE",
            Self::Hkcr => "HKEY_CLASSES_ROOT",
            Self::Hku => "HKEY_USERS",
            Self::Hkcc => "HKEY_CURRENT_CONFIG",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::Hkcu => "HKCU",
            Self::Hklm => "HKLM",
            Self::Hkcr => "HKCR",
            Self::Hku => "HKU",
            Self::Hkcc => "HKCC",
        }
    }

    pub fn reg_name(self) -> &'static str {
        match self {
            Self::Hkcu => "HKEY_CURRENT_USER",
            Self::Hklm => "HKEY_LOCAL_MACHINE",
            Self::Hkcr => "HKEY_CLASSES_ROOT",
            Self::Hku => "HKEY_USERS",
            Self::Hkcc => "HKEY_CURRENT_CONFIG",
        }
    }

    pub(crate) fn root(self) -> &'static Key {
        match self {
            Self::Hkcu => CURRENT_USER,
            Self::Hklm => LOCAL_MACHINE,
            Self::Hkcr => CLASSES_ROOT,
            Self::Hku => USERS,
            Self::Hkcc => CURRENT_CONFIG,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RegValueRow {
    pub name: String,
    pub ty: u32,
    pub preview: String,
    pub size: usize,
    digest: crate::core::hash::Sha256Digest,
}

impl RegValueRow {
    pub fn matches_raw(&self, value: &windows_registry::Value) -> bool {
        self.ty == u32::from(value.ty())
            && self.size == value.len()
            && self.digest == crate::core::hash::sha256_bytes(value.as_ref())
    }
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub path: String,
    pub value_name: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyStats {
    pub subkeys: usize,
    pub values: usize,
    pub truncated: bool,
}

pub fn open_key(hive: EditorHive, path: &str) -> Result<Key> {
    crate::core::registry_export::open_checked(hive.root(), path, export_view(), false, false)?
        .with_context(|| format!("не удалось открыть {}", full_path(hive, path)))
}

pub(crate) fn ensure_writable_hive(hive: EditorHive) -> Result<()> {
    if matches!(hive, EditorHive::Hkcr | EditorHive::Hkcc) {
        bail!(crate::i18n::tr(
            "HKCR и HKCC являются псевдонимами; запись и восстановление через них недоступны. Выберите физический раздел.",
            "HKCR and HKCC are aliases; writing and restoration through them is unavailable. Select a physical key."
        ));
    }
    Ok(())
}

/// Distinguish absence from ACL/I/O errors during preflight.
pub(crate) fn key_exists_checked(hive: EditorHive, path: &str) -> Result<bool> {
    ensure_writable_hive(hive)?;
    Ok(
        crate::core::registry_export::open_checked(hive.root(), path, export_view(), false, false)?
            .is_some(),
    )
}

pub(crate) fn open_key_rw(hive: EditorHive, path: &str) -> Result<Key> {
    ensure_writable_hive(hive)?;
    crate::core::registry_export::open_checked(hive.root(), path, export_view(), true, false)?
        .with_context(|| format!("не удалось открыть для записи {}", full_path(hive, path)))
}

/// Открывает (или создаёт) ключ для записи, не переходя по ссылкам.
pub(crate) fn open_or_create_key(
    hive: EditorHive,
    path: &str,
    recheck: &dyn Fn() -> Result<()>,
) -> Result<Key> {
    ensure_writable_hive(hive)?;
    crate::core::registry_export::open_checked_before_create(
        hive.root(),
        path,
        export_view(),
        true,
        true,
        recheck,
    )?
    .with_context(|| format!("не удалось создать {}", full_path(hive, path)))
}

pub fn list_subkeys(hive: EditorHive, path: &str) -> Result<Vec<String>> {
    let key = open_key(hive, path)?;
    let mut names: Vec<String> = key.keys()?.collect();
    names.sort_by_key(|name| name.to_lowercase());
    Ok(names)
}

pub fn list_values(hive: EditorHive, path: &str) -> Result<Vec<RegValueRow>> {
    let key = open_key(hive, path)?;
    let mut rows = Vec::new();
    for (name, value) in key.values()? {
        rows.push(RegValueRow {
            name,
            ty: u32::from(value.ty()),
            preview: preview_value(&value),
            size: value.len(),
            digest: crate::core::hash::sha256_bytes(value.as_ref()),
        });
    }
    rows.sort_by_key(|row| row.name.to_lowercase());
    Ok(rows)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueSnapshot {
    ty: u32,
    bytes: Vec<u8>,
}

impl ValueSnapshot {
    pub fn from_value(value: &windows_registry::Value) -> Self {
        Self {
            ty: u32::from(value.ty()),
            bytes: value.to_vec(),
        }
    }
}

/// Serialize ChipClean's registry mutation batches. This cannot exclude
/// external Windows processes, so operations also verify target data on
/// the same handle immediately before mutation.
pub(crate) fn mutation_guard() -> Result<std::sync::MutexGuard<'static, ()>> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().map_err(|_| {
        anyhow::anyhow!("Предыдущая операция реестра завершилась аварийно; требуется перезапуск.")
    })
}

pub fn read_value_for_edit(
    hive: EditorHive,
    path: &str,
    name: &str,
) -> Result<(windows_registry::Value, String)> {
    let key = open_key(hive, path)?;
    let value = key
        .get_value(name)
        .with_context(|| format!("не удалось прочитать значение {}", display_value_name(name)))?;
    let text = editable_value_text(&value)?;
    Ok((value, text))
}

#[cfg(test)]
pub fn read_value_text(hive: EditorHive, path: &str, name: &str) -> Result<(u32, String)> {
    let (value, text) = read_value_for_edit(hive, path, name)?;
    Ok((u32::from(value.ty()), text))
}

pub(crate) fn checked_value(key: &Key, name: &str) -> Result<Option<windows_registry::Value>> {
    crate::core::registry_export::check_value_name(name)?;
    match key.get_value(name) {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.code().0 == 0x8007_0002_u32 as i32 => Ok(None),
        Err(err) => Err(err.into()),
    }
}

pub(crate) struct ValueBackupCopy {
    pub(crate) path: PathBuf,
    _pinned: crate::core::path_guard::GuardedPath,
}

impl ValueBackupCopy {
    pub(crate) fn display(&self) -> std::path::Display<'_> {
        self.path.display()
    }
}

/// A batch always receives a fresh direct child under the held backup root.
/// Do not open a same-named existing directory after a nonce collision.
pub(crate) fn create_backup_batch(
    base: &Path,
    prefix: &str,
) -> Result<(PathBuf, crate::core::path_guard::GuardedPath)> {
    let root = crate::core::fs_atomic::pin_directory(base, true)?
        .context("backup directory unavailable")?;
    let name = format!("{prefix}-{}", crate::core::unique_stamp());
    let directory = root.create_directory_child(std::ffi::OsStr::new(&name))?;
    Ok((base.join(name), directory))
}

pub(crate) fn backup_values_to(
    hive: EditorHive,
    path: &str,
    base_dir: &Path,
    values: &[(String, Option<windows_registry::Value>)],
) -> Result<ValueBackupCopy> {
    let directory = crate::core::fs_atomic::pin_directory(base_dir, true)?
        .context("backup directory unavailable")?;
    backup_values_in(hive, path, base_dir, &directory, values)
}

pub(crate) fn backup_values_in(
    hive: EditorHive,
    path: &str,
    base_dir: &Path,
    directory: &crate::core::path_guard::GuardedPath,
    values: &[(String, Option<windows_registry::Value>)],
) -> Result<ValueBackupCopy> {
    let stamp = crate::core::unique_stamp();
    let name = format!("values-{stamp}-{}.reg", sanitize(path));
    let path_file = base_dir.join(&name);
    let text = crate::core::registry_export::render_value_inverse(
        hive.reg_name(),
        path,
        values,
        export_view(),
    )?;
    let encoded = crate::core::registry_export::encode_reg_file(&text);
    let name = std::ffi::OsStr::new(&name);
    crate::core::fs_atomic::write_bytes_if_unchanged(directory, name, None, &encoded)?;
    let pinned = crate::core::fs_atomic::pin_written_bytes(directory, name, &encoded)?;
    Ok(ValueBackupCopy {
        path: path_file,
        _pinned: pinned,
    })
}

pub fn write_value(
    hive: EditorHive,
    path: &str,
    name: &str,
    ty: u32,
    text: &str,
    expected: Option<&ValueSnapshot>,
    backup_dir: &Path,
) -> Result<PathBuf> {
    let _mutation = mutation_guard()?;
    let key = open_key_rw(hive, path)?;
    let before = checked_value(&key, name)?;
    if before.as_ref().map(ValueSnapshot::from_value).as_ref() != expected {
        bail!("Значение появилось или изменилось после открытия редактора; повторите операцию.");
    }
    let backup = backup_values_to(hive, path, backup_dir, &[(name.to_owned(), before.clone())])?;
    if checked_value(&key, name)? != before {
        bail!("Значение изменилось после бэкапа; запись отменена.");
    }
    write_raw(&key, name, ty, text)?;
    journal(json!({
        "ts": Utc::now().to_rfc3339(),
        "event": "registry_value_set",
        "key": full_path(hive, path),
        "value": name,
        "type": ty,
        "backup": backup.display().to_string(),
    }));
    Ok(backup.path)
}

pub fn delete_value(
    hive: EditorHive,
    path: &str,
    name: &str,
    expected: &ValueSnapshot,
    backup_dir: &Path,
) -> Result<PathBuf> {
    let _mutation = mutation_guard()?;
    let key = open_key_rw(hive, path)?;
    let before = checked_value(&key, name)?.context("значение уже отсутствует")?;
    if &ValueSnapshot::from_value(&before) != expected {
        bail!(crate::i18n::tr(
            "Значение изменилось после открытия диалога; удаление отменено.",
            "The value changed after the confirmation opened; deletion canceled."
        ));
    }
    let backup = backup_values_to(
        hive,
        path,
        backup_dir,
        &[(name.to_owned(), Some(before.clone()))],
    )?;
    if checked_value(&key, name)? != Some(before) {
        bail!("Значение изменилось после бэкапа; удаление отменено.");
    }
    key.remove_value(name)
        .with_context(|| format!("не удалось удалить значение {}", display_value_name(name)))?;
    journal(json!({
        "ts": Utc::now().to_rfc3339(),
        "event": "registry_value_deleted",
        "key": full_path(hive, path),
        "value": name,
        "backup": backup.display().to_string(),
    }));
    Ok(backup.path)
}

pub fn create_key(
    hive: EditorHive,
    parent_path: &str,
    name: &str,
    _backup_dir: &Path,
) -> Result<()> {
    let _mutation = mutation_guard()?;
    let name = name.trim();
    if name.is_empty() || name.contains('\\') {
        bail!("Имя раздела не должно быть пустым или содержать \\");
    }
    let parent = open_key_rw(hive, parent_path)?;
    // Creating a key is additive. OPEN_LINK plus the disposition also
    // detects a key/link appearing after the user confirmed the action.
    crate::core::registry_export::create_checked_child(&parent, name, export_view())?;
    journal(json!({
        "ts": Utc::now().to_rfc3339(),
        "event": "registry_key_created",
        "key": full_path(hive, &join_path(parent_path, name)),
    }));
    Ok(())
}

pub fn key_stats(hive: EditorHive, path: &str, limit: usize) -> Result<KeyStats> {
    let cap = limit.max(1);
    let mut stats = KeyStats::default();
    let mut queue = VecDeque::from([path.to_owned()]);

    while let Some(current) = queue.pop_front() {
        let Ok(key) = open_key(hive, &current) else {
            continue;
        };
        if let Ok(values) = key.values() {
            stats.values = stats.values.saturating_add(values.count());
        }
        if stats.subkeys.saturating_add(stats.values) >= cap {
            stats.truncated = true;
            return Ok(stats);
        }
        if let Ok(keys) = key.keys() {
            for child in keys {
                stats.subkeys = stats.subkeys.saturating_add(1);
                queue.push_back(join_path(&current, &child));
                if stats.subkeys.saturating_add(stats.values) >= cap {
                    stats.truncated = true;
                    return Ok(stats);
                }
            }
        }
    }

    Ok(stats)
}

pub fn delete_key(_hive: EditorHive, _path: &str, _backup_dir: &Path) -> Result<PathBuf> {
    bail!("Удаление целого раздела отключено: .reg не сохраняет его исходные права доступа.")
}

/// A stopped registry traversal must not produce an actionable partial preview
/// or a misleading, apparently complete empty result.
#[derive(Debug)]
pub enum ReadOutcome<T> {
    Complete { hits: Vec<T>, truncated: bool },
    Cancelled,
}

fn finish_read<T>(cancel: &AtomicBool, hits: Vec<T>, truncated: bool) -> ReadOutcome<T> {
    if cancel.load(Ordering::Relaxed) {
        ReadOutcome::Cancelled
    } else {
        ReadOutcome::Complete { hits, truncated }
    }
}

pub fn search_cancellable(
    hive: EditorHive,
    root: &str,
    query: &str,
    limit: usize,
    cancel: &AtomicBool,
) -> Result<ReadOutcome<SearchHit>> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Ok(finish_read(cancel, Vec::new(), false));
    }
    let cap = limit.clamp(1, 500);
    let mut queue = VecDeque::from([root.to_owned()]);
    let mut hits = Vec::new();
    let mut visited = 0_usize;
    let mut truncated = false;

    while let Some(path) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(ReadOutcome::Cancelled);
        }
        visited += 1;
        if visited > 20_000 || hits.len() >= cap {
            truncated = true;
            break;
        }

        let Ok(key) = open_key(hive, &path) else {
            continue;
        };

        if path.to_lowercase().contains(&query) && !path.is_empty() {
            hits.push(SearchHit {
                path: path.clone(),
                value_name: None,
                detail: "Раздел".to_owned(),
            });
        }

        if let Ok(values) = key.values() {
            for (name, value) in values {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(ReadOutcome::Cancelled);
                }
                if hits.len() >= cap {
                    break;
                }
                let text = value_to_text(&value);
                if name.to_lowercase().contains(&query) || text.to_lowercase().contains(&query) {
                    hits.push(SearchHit {
                        path: path.clone(),
                        value_name: Some(name),
                        detail: preview_value(&value),
                    });
                }
            }
        }

        if let Ok(keys) = key.keys() {
            for child in keys {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(ReadOutcome::Cancelled);
                }
                if (path.is_empty() || path.eq_ignore_ascii_case("Software"))
                    && child.eq_ignore_ascii_case("Classes")
                {
                    continue;
                }
                queue.push_back(join_path(&path, &child));
                if queue.len() > 5000 {
                    truncated = true;
                    break;
                }
            }
        }
    }

    if hits.len() >= cap {
        truncated = true;
    }
    hits.sort_by(|left, right| {
        left.path
            .to_lowercase()
            .cmp(&right.path.to_lowercase())
            .then_with(|| left.value_name.cmp(&right.value_name))
    });
    Ok(finish_read(cancel, hits, truncated))
}

#[derive(Debug, Clone)]
pub struct ReplaceHit {
    pub hive: EditorHive,
    pub path: String,
    pub value_name: String,
    pub ty: u32,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplaceReport {
    pub replaced: usize,
    pub backups: usize,
}

pub fn find_replacements_cancellable(
    hive: EditorHive,
    root: &str,
    find: &str,
    replacement: &str,
    limit: usize,
    cancel: &AtomicBool,
) -> Result<ReadOutcome<ReplaceHit>> {
    let find = find.trim();
    if find.is_empty() {
        return Ok(finish_read(cancel, Vec::new(), false));
    }
    let cap = limit.clamp(1, 1_000);
    let mut queue = VecDeque::from([root.to_owned()]);
    let mut hits = Vec::new();
    let mut visited = 0_usize;
    let mut truncated = false;

    while let Some(path) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(ReadOutcome::Cancelled);
        }
        visited += 1;
        if visited > 20_000 || hits.len() >= cap {
            truncated = true;
            break;
        }

        let Ok(key) = open_key(hive, &path) else {
            continue;
        };

        if let Ok(values) = key.values() {
            for (name, value) in values {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(ReadOutcome::Cancelled);
                }
                if hits.len() >= cap {
                    break;
                }
                let ty = u32::from(value.ty());
                if !matches!(ty, REG_SZ | REG_EXPAND_SZ | REG_MULTI_SZ) {
                    continue;
                }
                let Ok(text) = editable_value_text(&value) else {
                    continue;
                };
                let Some(after) = replace_case_insensitive(&text, find, replacement) else {
                    continue;
                };
                if after == text {
                    continue;
                }
                hits.push(ReplaceHit {
                    hive,
                    path: path.clone(),
                    value_name: name,
                    ty,
                    before: text,
                    after,
                });
            }
        }

        if let Ok(keys) = key.keys() {
            for child in keys {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(ReadOutcome::Cancelled);
                }
                if (path.is_empty() || path.eq_ignore_ascii_case("Software"))
                    && child.eq_ignore_ascii_case("Classes")
                {
                    continue;
                }
                queue.push_back(join_path(&path, &child));
                if queue.len() > 5000 {
                    truncated = true;
                    break;
                }
            }
        }
    }

    if hits.len() >= cap {
        truncated = true;
    }
    hits.sort_by(|left, right| {
        left.path
            .to_lowercase()
            .cmp(&right.path.to_lowercase())
            .then_with(|| left.value_name.cmp(&right.value_name))
    });
    Ok(finish_read(cancel, hits, truncated))
}

pub fn replace_values(hits: &[ReplaceHit], backup_dir: &Path) -> Result<ReplaceReport> {
    let _mutation = mutation_guard()?;
    if hits.is_empty() {
        bail!("Нет значений для замены");
    }

    type BackupGroup = (
        EditorHive,
        String,
        Vec<(String, Option<windows_registry::Value>)>,
    );
    let mut groups = BTreeMap::<String, BackupGroup>::new();
    let mut guards = Vec::new();
    for hit in hits {
        let (raw, text) = read_value_for_edit(hit.hive, &hit.path, &hit.value_name)?;
        if u32::from(raw.ty()) != hit.ty || text != hit.before {
            bail!(
                "Значение {} изменилось после поиска; повторите поиск и замену",
                full_path(hit.hive, &hit.path)
            );
        }
        let identity = full_path(hit.hive, &hit.path).to_lowercase();
        let group = groups
            .entry(identity)
            .or_insert_with(|| (hit.hive, hit.path.clone(), Vec::new()));
        if group
            .2
            .iter()
            .any(|(name, _)| name.to_lowercase() == hit.value_name.to_lowercase())
        {
            bail!("повторное значение в списке замены");
        }
        group.2.push((hit.value_name.clone(), Some(raw.clone())));
        guards.push(raw);
    }

    let (safety_dir, safety_guard) = create_backup_batch(backup_dir, "replace")?;
    let mut report = ReplaceReport::default();
    let mut backup_copies = Vec::new();
    for (hive, path, values) in groups.into_values() {
        backup_copies.push(backup_values_in(
            hive,
            &path,
            &safety_dir,
            &safety_guard,
            &values,
        )?);
        report.backups += 1;
    }

    for (hit, guard) in hits.iter().zip(guards) {
        let result = open_key_rw(hit.hive, &hit.path).and_then(|key| {
            if checked_value(&key, &hit.value_name)? != Some(guard) {
                bail!("значение изменилось после бэкапа");
            }
            write_raw(&key, &hit.value_name, hit.ty, &hit.after)
        });
        match result {
            Ok(()) => report.replaced += 1,
            Err(err) => {
                journal(json!({
                    "ts": Utc::now().to_rfc3339(),
                    "event": "registry_replace_partial",
                    "values": report.replaced,
                    "total": hits.len(),
                    "backup": safety_dir.display().to_string(),
                }));
                bail!(
                    "Заменено {} из {}; операция остановлена: {err:#}. Бэкап: {}",
                    report.replaced,
                    hits.len(),
                    safety_dir.display()
                );
            }
        }
    }

    journal(json!({
        "ts": Utc::now().to_rfc3339(),
        "event": "registry_value_replaced",
        "keys": report.backups,
        "values": report.replaced,
        "backup": safety_dir.display().to_string(),
    }));

    Ok(report)
}

fn replace_case_insensitive(text: &str, find: &str, replacement: &str) -> Option<String> {
    let needle: Vec<char> = find.chars().collect();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    if needle.is_empty() || chars.len() < needle.len() {
        return None;
    }

    let mut output = String::with_capacity(text.len());
    let mut index = 0_usize;
    let mut changed = false;
    while index < chars.len() {
        let matches = index + needle.len() <= chars.len()
            && needle
                .iter()
                .enumerate()
                .all(|(offset, expected)| char_eq_ignore_case(chars[index + offset].1, *expected));
        if matches {
            output.push_str(replacement);
            index += needle.len();
            changed = true;
        } else {
            output.push(chars[index].1);
            index += 1;
        }
    }
    changed.then_some(output)
}

fn char_eq_ignore_case(left: char, right: char) -> bool {
    left == right || left.to_lowercase().eq(right.to_lowercase())
}

pub fn full_path(hive: EditorHive, path: &str) -> String {
    if path.trim().is_empty() {
        hive.short().to_owned()
    } else {
        format!("{}\\{}", hive.short(), path)
    }
}

pub fn display_value_name(name: &str) -> &str {
    if name.is_empty() {
        "(По умолчанию)"
    } else {
        name
    }
}

pub fn type_label(ty: u32) -> &'static str {
    match ty {
        REG_SZ => "REG_SZ",
        REG_EXPAND_SZ => "REG_EXPAND_SZ",
        REG_BINARY => "REG_BINARY",
        REG_DWORD => "REG_DWORD",
        REG_MULTI_SZ => "REG_MULTI_SZ",
        REG_QWORD => "REG_QWORD",
        _ => "REG_UNKNOWN",
    }
}

pub fn preview_value(value: &windows_registry::Value) -> String {
    let ty = u32::from(value.ty());
    if !matches!(
        ty,
        REG_SZ | REG_EXPAND_SZ | REG_DWORD | REG_QWORD | REG_MULTI_SZ
    ) {
        let bytes = value.as_ref();
        let mut text = binary_text(&bytes[..bytes.len().min(38)]);
        if bytes.len() > 38 {
            text.push('…');
        }
        return text;
    }
    let text = value_to_text(value);
    let text = text.replace(['\r', '\n'], " ");
    truncate(&text, 96)
}

fn binary_text(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut output = String::with_capacity(bytes.len().saturating_mul(3));
    for (index, byte) in bytes.iter().enumerate() {
        if index > 0 && index % 2 == 0 {
            output.push(' ');
        }
        let _ = write!(output, "{byte:02X}");
    }
    output
}

fn editable_value_text(value: &windows_registry::Value) -> Result<String> {
    let ty = u32::from(value.ty());
    crate::core::registry_export::validate_raw_value(ty, value.as_ref())?;
    if matches!(ty, REG_SZ | REG_EXPAND_SZ) {
        let units = value.as_wide();
        let text = String::from_utf16(&units[..units.len() - 1])?;
        if text.contains('\0') {
            bail!(
                "Значение содержит встроенные NUL; редактируйте его только как точные байты .reg."
            );
        }
        return Ok(text);
    }
    if ty == REG_MULTI_SZ {
        // The text editor uses newlines as separators. Reject values that
        // cannot be represented without changing the bytes.
        let units = value.as_wide();
        let text = value_to_text(value);
        let mut roundtrip = Vec::<u16>::new();
        if !text.is_empty() {
            for line in text.split('\n') {
                roundtrip.extend(line.encode_utf16());
                roundtrip.push(0);
            }
        }
        roundtrip.push(0);
        if units != roundtrip.as_slice() || text.contains('\u{FFFD}') {
            bail!("MULTI_SZ нельзя редактировать текстом без изменения байтов; используйте .reg.");
        }
        return Ok(text);
    }
    Ok(value_to_text(value))
}

pub fn value_to_text(value: &windows_registry::Value) -> String {
    let ty = u32::from(value.ty());
    match ty {
        REG_SZ | REG_EXPAND_SZ => {
            let wide = value.as_wide();
            let end = wide.iter().position(|ch| *ch == 0).unwrap_or(wide.len());
            String::from_utf16_lossy(&wide[..end])
        }
        REG_DWORD => value
            .get(0..4)
            .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap_or_default()).to_string())
            .unwrap_or_default(),
        REG_QWORD => value
            .get(0..8)
            .map(|bytes| u64::from_le_bytes(bytes.try_into().unwrap_or_default()).to_string())
            .unwrap_or_default(),
        REG_MULTI_SZ => {
            let wide = value.as_wide();
            // MULTI_SZ is a \0-separated list with a trailing terminator null;
            // drop only that final null so empty elements survive a round-trip.
            let wide = if wide.ends_with(&[0, 0]) {
                &wide[..wide.len() - 1]
            } else {
                wide
            };
            let mut parts = Vec::new();
            let mut start = 0;
            for (index, ch) in wide.iter().enumerate() {
                if *ch == 0 {
                    parts.push(String::from_utf16_lossy(&wide[start..index]));
                    start = index + 1;
                }
            }
            if start < wide.len() {
                parts.push(String::from_utf16_lossy(&wide[start..]));
            }
            parts.join("\n")
        }
        _ => binary_text(value.as_ref()),
    }
}

pub fn write_raw(key: &Key, name: &str, ty: u32, text: &str) -> Result<()> {
    crate::core::registry_export::check_value_name(name)?;
    match ty {
        REG_SZ => key.set_string(name, text)?,
        REG_EXPAND_SZ => key.set_expand_string(name, text)?,
        REG_DWORD => {
            let value = parse_u64(text)?;
            let value = u32::try_from(value).context("REG_DWORD вне диапазона u32")?;
            key.set_u32(name, value)?;
        }
        REG_QWORD => {
            let value = parse_u64(text)?;
            key.set_u64(name, value)?;
        }
        REG_MULTI_SZ => {
            let lines: Vec<&str> = if text.is_empty() {
                Vec::new()
            } else {
                text.split('\n').collect()
            };
            key.set_multi_string(name, &lines)?;
        }
        REG_BINARY => {
            let bytes = parse_hex(text)?;
            key.set_bytes(name, windows_registry::Type::Bytes, &bytes)?;
        }
        other => {
            let bytes = parse_hex(text)?;
            key.set_bytes(name, windows_registry::Type::Other(other), &bytes)?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub fn backup_key_to(
    hive: EditorHive,
    path: &str,
    base_dir: &Path,
    recurse: bool,
) -> Result<PathBuf> {
    backup_key_to_view(hive, path, base_dir, recurse, current_view())
}

#[cfg(test)]
pub fn backup_key_to_view(
    hive: EditorHive,
    path: &str,
    base_dir: &Path,
    recurse: bool,
    view: RegistryView,
) -> Result<PathBuf> {
    let directory = crate::core::fs_atomic::pin_directory(base_dir, true)?
        .context("backup directory unavailable")?;
    let stamp = crate::core::unique_stamp();
    let label = if path.trim().is_empty() {
        "root".to_owned()
    } else {
        path.replace('\\', "_")
    };
    let path_file = base_dir.join(format!("editor-{stamp}-{}.reg", sanitize(&label)));
    let export_view = match view {
        RegistryView::Native => crate::core::registry_export::ExportView::Native,
        RegistryView::Wow32 => crate::core::registry_export::ExportView::Wow32,
        RegistryView::Wow64 => crate::core::registry_export::ExportView::Wow64,
    };
    let text = crate::core::registry_export::export_key_text_view(
        hive.root(),
        hive.reg_name(),
        path,
        recurse,
        export_view,
    )
    .with_context(|| "не удалось сформировать экспорт".to_owned())?;
    let encoded = crate::core::registry_export::encode_reg_file(&text);
    crate::core::fs_atomic::write_bytes_if_unchanged(
        &directory,
        path_file.file_name().context("missing backup filename")?,
        None,
        &encoded,
    )
    .with_context(|| format!("не удалось записать экспорт в {}", path_file.display()))?;
    let _verified = crate::core::fs_atomic::pin_written_bytes(
        &directory,
        path_file.file_name().context("missing backup filename")?,
        &encoded,
    )?;
    Ok(path_file)
}

/// Imports a file only if it still matches the hash shown to the user.
pub fn export_key_to_file(
    hive: EditorHive,
    path: &str,
    destination: &Path,
    recurse: bool,
) -> Result<()> {
    let text = crate::core::registry_export::export_key_text_view(
        hive.root(),
        hive.reg_name(),
        path,
        recurse,
        export_view(),
    )?;
    let encoded = crate::core::registry_export::encode_reg_file(&text);
    crate::core::fs_atomic::write_bytes_atomic(destination, &encoded)?;
    journal(json!({
        "ts": Utc::now().to_rfc3339(),
        "event": "registry_key_exported",
        "key": full_path(hive, path),
        "file": destination.display().to_string(),
    }));
    Ok(())
}

pub fn split_parent(path: &str) -> Option<(String, String)> {
    let trimmed = path.trim_matches('\\');
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.rsplit_once('\\') {
        Some((parent, name)) => Some((parent.to_owned(), name.to_owned())),
        None => Some((String::new(), trimmed.to_owned())),
    }
}

pub fn join_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}\\{name}")
    }
}

fn parse_u64(text: &str) -> Result<u64> {
    let text = text.trim();
    let value = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
    } else {
        text.parse::<u64>()
    };
    value.context("ожидается число")
}

fn parse_hex(text: &str) -> Result<Vec<u8>> {
    let cleaned: String = text
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != ',' && *ch != '-' && *ch != ':')
        .collect();
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }
    if !cleaned.len().is_multiple_of(2) {
        bail!("hex-значение должно содержать чётное число символов");
    }
    let mut bytes = Vec::with_capacity(cleaned.len() / 2);
    let chars: Vec<char> = cleaned.chars().collect();
    for chunk in chars.chunks(2) {
        let pair: String = chunk.iter().collect();
        bytes.push(u8::from_str_radix(&pair, 16).context("некорректный hex")?);
    }
    Ok(bytes)
}

fn sanitize(path: &str) -> String {
    let mut output: String = path
        .chars()
        .map(|ch| match ch {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            _ => ch,
        })
        .take(80)
        .collect();
    if output.is_empty() {
        output.push_str("key");
    }
    output
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut value: String = text.chars().take(max).collect();
    value.push('…');
    value
}

fn journal(event: serde_json::Value) {
    match Journal::open() {
        Ok(mut journal) => {
            if let Err(err) = journal.record(event) {
                tracing::warn!(%err, "failed to write registry editor journal event");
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
    fn fresh_backup_batch_keeps_exact_inverse_files_pinned() {
        let temp = tempfile::tempdir().unwrap();
        let (first_path, first) = create_backup_batch(temp.path(), "import").unwrap();
        let (other_path, other) = create_backup_batch(temp.path(), "import").unwrap();
        assert_ne!(first_path, other_path);
        assert_ne!(first.identity().unwrap(), other.identity().unwrap());
        // Rendering an absent prior value uses no live registry reads/writes.
        let copy = backup_values_in(
            EditorHive::Hkcu,
            r"Software\Example",
            &first_path,
            &first,
            &[("OnlyValue".to_owned(), None)],
        )
        .unwrap();
        assert_eq!(copy.path.parent(), Some(first_path.as_path()));
        assert!(
            copy._pinned
                .parent_in_scope(first.identity().unwrap(), true)
                .unwrap()
        );
        let bytes = fs::read(&copy.path).unwrap();
        assert!(fs::write(&copy.path, b"tamper").is_err());
        assert_eq!(fs::read(&copy.path).unwrap(), bytes);
    }

    use windows_registry::CURRENT_USER;

    #[test]
    fn view_is_scoped_per_thread_and_restored() {
        set_view(RegistryView::Wow32);
        let child = std::thread::spawn(|| {
            with_view(RegistryView::Wow64, || {
                assert_eq!(current_view(), RegistryView::Wow64)
            });
            current_view()
        });
        assert_eq!(child.join().unwrap(), RegistryView::Native);
        assert_eq!(current_view(), RegistryView::Wow32);
        set_view(RegistryView::Native);
    }

    #[test]
    fn binary_editor_uses_complete_payload() {
        let bytes: Vec<u8> = (0..=255).collect();
        let value = windows_registry::Value::from(bytes.as_slice());
        let preview = preview_value(&value);
        let text = editable_value_text(&value).unwrap();
        assert!(preview.ends_with('…'));
        assert!(!text.contains('…'));
        assert_eq!(parse_hex(&text).unwrap(), bytes);
    }

    #[test]
    fn replaces_text_values_after_backup() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanReplace-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let parent = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&parent).unwrap();
        write_raw(&key, "Text", REG_SZ, "Hello world, hello").unwrap();
        write_raw(&key, "Number", REG_DWORD, "42").unwrap();
        drop(key);

        let cancel = AtomicBool::new(false);
        let ReadOutcome::Complete { hits, .. } =
            find_replacements_cancellable(EditorHive::Hkcu, &parent, "HELLO", "Hi", 10, &cancel)
                .unwrap()
        else {
            panic!("fixture search cancelled")
        };
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].value_name, "Text");
        assert_eq!(hits[0].after, "Hi world, Hi");

        let dir = tempfile::tempdir().unwrap();
        let report = replace_values(&hits, dir.path()).unwrap();
        assert_eq!(report.replaced, 1);
        assert_eq!(report.backups, 1);

        let (_, text) = read_value_text(EditorHive::Hkcu, &parent, "Text").unwrap();
        assert_eq!(text, "Hi world, Hi");
        let (_, number) = read_value_text(EditorHive::Hkcu, &parent, "Number").unwrap();
        assert_eq!(number, "42");

        let _ = CURRENT_USER.remove_tree(&parent);
    }

    #[test]
    fn replace_is_case_insensitive() {
        assert_eq!(
            replace_case_insensitive("abc ABC", "abc", "x").as_deref(),
            Some("x x")
        );
        assert_eq!(
            replace_case_insensitive("Hello world", "WORLD", "there").as_deref(),
            Some("Hello there")
        );
        assert!(replace_case_insensitive("abc", "abcd", "x").is_none());
        assert!(replace_case_insensitive("abc", "", "x").is_none());
    }

    #[test]
    fn parses_hex_values() {
        assert_eq!(parse_hex("01 02 ff").unwrap(), vec![1, 2, 255]);
        assert!(parse_hex("1").is_err());
    }

    #[test]
    fn writes_and_deletes_test_values() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanEditor-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let parent = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&parent).unwrap();
        let dir = tempfile::tempdir().unwrap();

        write_raw(&key, "Text", REG_SZ, "hello").unwrap();
        let (ty, text) = read_value_text(EditorHive::Hkcu, &parent, "Text").unwrap();
        assert_eq!(ty, REG_SZ);
        assert_eq!(text, "hello");

        write_raw(&key, "Number", REG_DWORD, "42").unwrap();
        let (_, text) = read_value_text(EditorHive::Hkcu, &parent, "Number").unwrap();
        assert_eq!(text, "42");

        let expected = ValueSnapshot::from_value(&key.get_value("Text").unwrap());
        key.set_string("Text", "newer").unwrap();
        assert!(delete_value(EditorHive::Hkcu, &parent, "Text", &expected, dir.path()).is_err());
        assert_eq!(key.get_string("Text").unwrap(), "newer");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        let expected = ValueSnapshot::from_value(&key.get_value("Text").unwrap());
        let backup =
            delete_value(EditorHive::Hkcu, &parent, "Text", &expected, dir.path()).unwrap();
        assert!(backup.is_file());
        assert!(key.get_value("Text").is_err());

        drop(key);
        let _ = CURRENT_USER.remove_tree(&parent);
    }

    #[test]
    fn creates_and_removes_test_key() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanEditorKey-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let parent = format!(r"Software\{unique}");
        CURRENT_USER.create(&parent).unwrap();
        let dir = tempfile::tempdir().unwrap();

        create_key(EditorHive::Hkcu, &parent, "Child", dir.path()).unwrap();

        let child_path = format!(r"{parent}\Child");
        let child = open_key_rw(EditorHive::Hkcu, &child_path).unwrap();
        write_raw(&child, "Value", REG_SZ, "hello").unwrap();
        child.create("Grand").unwrap();
        drop(child);

        let stats = key_stats(EditorHive::Hkcu, &child_path, 100).unwrap();
        assert_eq!(stats.subkeys, 1);
        assert_eq!(stats.values, 1);
        assert!(!stats.truncated);

        let limited = key_stats(EditorHive::Hkcu, &child_path, 1).unwrap();
        assert!(limited.truncated);

        assert!(create_key(EditorHive::Hkcu, &parent, "Child", dir.path()).is_err());
        assert!(delete_key(EditorHive::Hkcu, &child_path, dir.path()).is_err());
        let child = CURRENT_USER.open(&child_path).unwrap();
        assert_eq!(child.get_string("Value").unwrap(), "hello");
        assert!(child.open("Grand").is_ok());
        drop(child);

        let _ = CURRENT_USER.remove_tree(&parent);
    }

    #[test]
    fn split_parent_handles_first_level_keys() {
        assert_eq!(
            split_parent("Environment"),
            Some((String::new(), "Environment".to_owned()))
        );
        assert_eq!(
            split_parent(r"Software\App"),
            Some(("Software".to_owned(), "App".to_owned()))
        );
        assert_eq!(split_parent(""), None);
        assert_eq!(split_parent("\\"), None);
    }

    #[test]
    fn multi_sz_preserves_empty_elements() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanMultiSz-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&path).unwrap();
        write_raw(&key, "List", REG_MULTI_SZ, "a\n\nb").unwrap();
        drop(key);

        let (ty, text) = read_value_text(EditorHive::Hkcu, &path, "List").unwrap();
        assert_eq!(ty, REG_MULTI_SZ);
        assert_eq!(text, "a\n\nb");

        let _ = CURRENT_USER.remove_tree(&path);
    }

    #[test]
    fn search_reports_a_truncated_result() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanSearchTruncated-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&path).unwrap();
        write_raw(&key, "One", REG_SZ, "needle one").unwrap();
        write_raw(&key, "Two", REG_SZ, "needle two").unwrap();
        drop(key);

        let cancel = AtomicBool::new(false);
        let ReadOutcome::Complete { hits, truncated } =
            search_cancellable(EditorHive::Hkcu, &path, "needle", 1, &cancel).unwrap()
        else {
            panic!("fixture search cancelled")
        };
        assert_eq!(hits.len(), 1);
        assert!(truncated);

        let _ = CURRENT_USER.remove_tree(&path);
    }

    #[test]
    fn search_matches_beyond_preview_length() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanSearch-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&path).unwrap();
        let long = format!("{}NEEDLE", "x".repeat(150));
        write_raw(&key, "Long", REG_SZ, &long).unwrap();
        drop(key);

        let cancel = AtomicBool::new(false);
        let ReadOutcome::Complete { hits, truncated } =
            search_cancellable(EditorHive::Hkcu, &path, "NEEDLE", 10, &cancel).unwrap()
        else {
            panic!("fixture search cancelled")
        };
        assert!(!truncated);
        assert!(
            hits.iter()
                .any(|hit| hit.value_name.as_deref() == Some("Long"))
        );

        let _ = CURRENT_USER.remove_tree(&path);
    }
    #[test]
    fn cancelled_read_never_yields_empty_or_partial_results() {
        let cancelled = AtomicBool::new(true);
        assert!(matches!(
            finish_read(&cancelled, Vec::<u32>::new(), false),
            ReadOutcome::Cancelled
        ));
        assert!(matches!(
            finish_read(&cancelled, vec![1, 2], false),
            ReadOutcome::Cancelled
        ));
        assert!(matches!(
            finish_read(&cancelled, vec![1], true),
            ReadOutcome::Cancelled
        ));
        // Pre-cancelled traversals return before opening any real registry key.
        assert!(matches!(
            search_cancellable(
                EditorHive::Hkcu,
                r"Software\ChipClean-Inert-Cancel-Fixture",
                "x",
                1,
                &cancelled
            )
            .unwrap(),
            ReadOutcome::Cancelled
        ));
        assert!(matches!(
            find_replacements_cancellable(
                EditorHive::Hkcu,
                r"Software\ChipClean-Inert-Cancel-Fixture",
                "x",
                "y",
                1,
                &cancelled
            )
            .unwrap(),
            ReadOutcome::Cancelled
        ));
        let active = AtomicBool::new(false);
        assert!(
            matches!(finish_read(&active, vec![1], true), ReadOutcome::Complete { hits, truncated: true } if hits == vec![1])
        );
    }
}
