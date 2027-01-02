use std::{
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde_json::json;
use windows::Win32::{
    Foundation::ERROR_SUCCESS,
    System::Registry::{HKEY, REG_VALUE_TYPE, RegSetValueExW},
};
use windows::core::PCWSTR;

use crate::{
    config,
    core::{
        hash,
        journal::Journal,
        reg_file,
        registry_editor::{self, EditorHive, REG_BINARY, REG_DWORD, REG_SZ, RegistryView},
        registry_policy::{self, Actor, BoundView},
    },
};

const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_KEYS: usize = 200_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportData {
    /// Complete typed bytes, not a UI preview.
    Bytes {
        ty: u32,
        bytes: Vec<u8>,
    },
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportValue {
    pub name: String,
    pub ty: u32,
    pub preview: String,
    pub data: ImportData,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportKey {
    pub hive: EditorHive,
    pub path: String,
    pub delete: bool,
    pub values: Vec<ImportValue>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportPreview {
    pub path: PathBuf,
    pub file_name: String,
    pub size: u64,
    pub encoding: &'static str,
    pub hash: hash::Sha256Digest,
    pub view: RegistryView,
    pub provenance: Option<RegistryView>,
    /// Candidate copies are diagnostics only, not a proof of deletion.
    pub cleanup_candidate_backup: bool,
    pub(crate) authority: Option<BoundView>,
    pub keys: Vec<ImportKey>,
    pub value_count: usize,
    pub skipped_keys: usize,
    pub skipped_values: usize,
    pub preview_truncated: bool,
}

impl ImportPreview {
    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    pub fn delete_count(&self) -> usize {
        self.keys.iter().filter(|key| key.delete).count()
    }

    pub fn deleted_value_count(&self) -> usize {
        self.keys
            .iter()
            .flat_map(|key| &key.values)
            .filter(|value| matches!(value.data, ImportData::Delete))
            .count()
    }
}

#[derive(Debug, Default)]
pub struct ImportReport {
    pub backups: usize,
    pub backup_paths: Vec<PathBuf>,
    pub applied_values: usize,
    pub deleted_values: usize,
    pub deleted_keys: usize,
}

/// A preview or restore must read only an ordinary file on an explicit local
/// volume. The guard pins all components and the leaf until reading ends.
pub(crate) fn pin_local_file(path: &Path) -> Result<crate::core::path_guard::GuardedPath> {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;
    let prefixes = crate::core::path_guard::checked_prefixes(path)?;
    let root = prefixes
        .first()
        .context("не удалось определить локальный диск")?;
    let wide = crate::win::wide_os(root.as_os_str());
    // DRIVE_REMOVABLE, DRIVE_FIXED or DRIVE_CDROM. Reject network mappings.
    if !matches!(unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) }, 2 | 3 | 5) {
        bail!(".reg-файл должен находиться на локальном диске");
    }
    let pinned = crate::core::path_guard::GuardedPath::pin(path)?;
    if !pinned.metadata()?.is_file() {
        bail!("Выбранный путь не является файлом");
    }
    Ok(pinned)
}

/// Read from the same immutable, no-follow handle used for provenance and
/// scope checks. No path reopen; cap memory independently of reported size.
fn read_pinned_contents(pinned: &crate::core::path_guard::GuardedPath) -> Result<Vec<u8>> {
    let metadata = pinned.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        bail!(
            "Файл больше {} МБ или недоступен; импорт ограничен",
            MAX_FILE_BYTES / 1024 / 1024
        );
    }
    let mut bytes = Vec::new();
    pinned
        .file()
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES || bytes.len() as u64 != metadata.len() {
        bail!("размер файла изменился или превышает лимит");
    }
    Ok(bytes)
}

/// Compare held file/ancestor identities, not case-sensitive path strings.
/// A missing backup root cannot contain an existing file. Any other
/// uncertainty fails closed for ambiguous numbered filenames.
fn is_numbered_backup_in_store(
    path: &Path,
    pinned: &crate::core::path_guard::GuardedPath,
    backups_root: &Path,
) -> Result<bool> {
    if !reg_file::legacy_cleanup_filename(path) {
        return Ok(false);
    }
    let root = match crate::core::path_guard::GuardedPath::pin(backups_root) {
        Ok(root) => root,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err).context("Не удалось определить происхождение .reg-копии."),
    };
    if !root.metadata()?.is_dir() {
        bail!("Каталог бэкапов недоступен.");
    }
    Ok(pinned.within_root(root.identity()?)?)
}

pub fn preview(path: &Path) -> Result<ImportPreview> {
    preview_at(path, &config::backups_dir())
}

pub(crate) fn preview_at(path: &Path, backups_root: &Path) -> Result<ImportPreview> {
    let pinned = pin_local_file(path)
        .with_context(|| format!("не удалось безопасно открыть {}", path.display()))?;
    let bytes = read_pinned_contents(&pinned)?;
    let candidate_location = reg_file::cleanup_candidate_path(path)
        || is_numbered_backup_in_store(path, &pinned, backups_root)?;
    let mut plan = parse_preview(
        path,
        &bytes,
        candidate_location,
        registry_editor::current_view().concrete(),
    )?;
    // A diagnostic preview must remain readable even when its actor cannot write.
    plan.authority = if plan.cleanup_candidate_backup {
        None
    } else {
        Actor::current()
            .ok()
            .and_then(|actor| manual_bound(&plan, actor).ok())
    };
    Ok(plan)
}

fn manual_bound(plan: &ImportPreview, actor: Actor) -> Result<BoundView> {
    let bound = BoundView::new(actor, plan.view)?;
    validate_manual_scope(plan, &bound)?;
    Ok(bound)
}

fn validate_manual_scope(plan: &ImportPreview, bound: &BoundView) -> Result<()> {
    validate_manual_scope_batch(std::slice::from_ref(plan), bound)
}

/// Call only after manual_target passed. HKCU and HKU\<same SID> name
/// the same physical user hive, including their unnamed root values.
pub(crate) fn physical_scope(hive: EditorHive, path: &str) -> (EditorHive, &str) {
    match hive {
        EditorHive::Hku => (
            EditorHive::Hkcu,
            path.split_once('\\').map_or("", |(_, p)| p),
        ),
        hive => (hive, path),
    }
}

/// Use the OS ordinal comparison for strict path authorization; a separate
/// conservative Unicode key below is only a veto for ambiguous duplicates.
fn ordinal_compare(left: &[u16], right: &[u16]) -> Result<std::cmp::Ordering> {
    use std::cmp::Ordering;
    use windows::Win32::Globalization::{
        CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringOrdinal,
    };
    if left.is_empty() || right.is_empty() {
        return Ok(left.len().cmp(&right.len()));
    }
    match unsafe { CompareStringOrdinal(left, right, true) } {
        CSTR_EQUAL => Ok(Ordering::Equal),
        CSTR_LESS_THAN => Ok(Ordering::Less),
        CSTR_GREATER_THAN => Ok(Ordering::Greater),
        _ => bail!("Registry name comparison failed."),
    }
}

fn ordinal_equal(left: &str, right: &str) -> Result<bool> {
    Ok(ordinal_compare(
        &left.encode_utf16().collect::<Vec<_>>(),
        &right.encode_utf16().collect::<Vec<_>>(),
    )?
    .is_eq())
}

fn path_contains_by(
    parent: &str,
    path: &str,
    equal: impl Fn(&str, &str) -> Result<bool>,
) -> Result<bool> {
    if parent.is_empty() {
        return Ok(true);
    }
    let mut child_parts = path.split('\\');
    for piece in parent.split('\\') {
        let Some(child) = child_parts.next() else {
            return Ok(false);
        };
        if !equal(piece, child)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn registry_path_contains(parent: &str, path: &str) -> Result<bool> {
    path_contains_by(parent, path, ordinal_equal)
}

/// A possibly overlapping path must be rejected, even when the ordinal
/// table disagrees with a conservative Unicode mapping. This predicate is
/// NOT for authorizing a contained target. It is not a sorting comparator.
pub(crate) fn registry_path_may_contain(parent: &str, path: &str) -> Result<bool> {
    use crate::core::registry_export::conservative_name;
    path_contains_by(parent, path, |left, right| {
        if conservative_name(left) == conservative_name(right) {
            Ok(true)
        } else {
            ordinal_equal(left, right)
        }
    })
}

fn duplicate_target_notice() -> &'static str {
    crate::i18n::tr(
        "Повторяется одно физическое значение или раздел реестра в нескольких копиях. Импорт отменён до изменений.",
        "A physical registry value is repeated, or several backups address the same key. Nothing was changed.",
    )
}

type ScopeKey<'a> = (&'static str, Vec<u16>, String, usize, &'a ImportKey);

fn reject_group_duplicates(
    group: &[ScopeKey<'_>],
    compare: &impl Fn(&[u16], &[u16]) -> std::cmp::Ordering,
) -> Result<()> {
    use crate::core::registry_export::conservative_name;
    // Independent backup files may describe the same physical key at
    // different points in time, so reject their shared key outright.
    if group.iter().any(|entry| entry.3 != group[0].3) {
        bail!(duplicate_target_notice());
    }
    let mut names = Vec::<Vec<u16>>::new();
    let mut conservative = std::collections::BTreeSet::new();
    for value in group.iter().flat_map(|entry| &entry.4.values) {
        if !conservative.insert(conservative_name(&value.name)) {
            bail!(duplicate_target_notice());
        }
        names.push(value.name.encode_utf16().collect());
    }
    names.sort_unstable_by(|a, b| compare(a, b));
    if names
        .windows(2)
        .any(|pair| compare(&pair[0], &pair[1]).is_eq())
    {
        bail!(duplicate_target_notice());
    }
    Ok(())
}

/// Validate all paths and targets, including the last file of a multi-root
/// snapshot, before any registry I/O or safety backup. A snapshot may have
/// captured overlapping roots at different times: reject even identical
/// duplicate keys across files instead of arbitrarily choosing a winner.
pub(crate) fn validate_manual_scope_batch(
    plans: &[ImportPreview],
    bound: &BoundView,
) -> Result<()> {
    use crate::core::registry_export::{check_key_path, check_value_name, conservative_name};
    let mut keys: Vec<ScopeKey<'_>> = Vec::new();
    if plans.is_empty() {
        bail!(registry_policy::manual_blocked());
    }
    for (index, plan) in plans.iter().enumerate() {
        if plan.view != bound.view || plan.keys.is_empty() {
            bail!(registry_policy::manual_blocked());
        }
        for key in &plan.keys {
            if !bound.actor.manual_target(key.hive, &key.path) {
                bail!(registry_policy::manual_blocked());
            }
            check_key_path(&key.path)?;
            for value in &key.values {
                check_value_name(&value.name)?;
            }
            let (hive, path) = physical_scope(key.hive, &key.path);
            keys.push((
                hive.short(),
                path.encode_utf16().collect::<Vec<_>>(),
                conservative_name(path),
                index,
                key,
            ));
        }
    }

    // Sort only key paths here, not a path copy per value. An unexpected
    // comparison error never authorizes a write.
    let failed = std::cell::Cell::new(false);
    let compare = |left: &[u16], right: &[u16]| {
        ordinal_compare(left, right).unwrap_or_else(|_| {
            failed.set(true);
            left.cmp(right)
        })
    };
    keys.sort_unstable_by(|a, b| a.0.cmp(b.0).then_with(|| compare(&a.1, &b.1)));
    if failed.get() {
        bail!("Registry name comparison failed.");
    }

    for group in keys.chunk_by(|a, b| a.0 == b.0 && compare(&a.1, &b.1).is_eq()) {
        reject_group_duplicates(group, &compare)?;
    }

    // A second independent *total* ordering catches conservative Unicode
    // collisions without OR-ing equivalences inside a sort comparator.
    // Test both value comparators inside each key group: the two name
    // mappings need not agree on either the key path or the value name.
    keys.sort_unstable_by(|a, b| a.0.cmp(b.0).then_with(|| a.2.cmp(&b.2)));
    for group in keys.chunk_by(|a, b| a.0 == b.0 && a.2 == b.2) {
        reject_group_duplicates(group, &compare)?;
    }
    if failed.get() {
        bail!("Registry name comparison failed.");
    }
    Ok(())
}

fn parse_preview(
    path: &Path,
    bytes: &[u8],
    candidate_location: bool,
    chosen_view: RegistryView,
) -> Result<ImportPreview> {
    let encoding = if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        "UTF-16"
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        "UTF-8 BOM"
    } else {
        "UTF-8/ANSI"
    };
    let text = reg_file::decode_text_checked(bytes)?;
    let provenance = parse_view_provenance(&text)?;
    let cleanup_candidate_backup = candidate_location || reg_file::cleanup_candidate_text(&text);
    let view = provenance.unwrap_or(chosen_view);
    if !text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with(';'))
        .is_some_and(|line| {
            line.eq_ignore_ascii_case("Windows Registry Editor Version 5.00")
                || line.eq_ignore_ascii_case("REGEDIT4")
        })
    {
        bail!("файл не содержит корректного заголовка .reg");
    }

    let mut keys: Vec<ImportKey> = Vec::new();
    let mut value_count = 0_usize;
    let mut skipped_keys = 0_usize;
    let mut skipped_values = 0_usize;

    for line in logical_lines(&text)? {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with(';') {
            continue;
        }

        if line.eq_ignore_ascii_case("Windows Registry Editor Version 5.00")
            || line.eq_ignore_ascii_case("REGEDIT4")
        {
            continue;
        }

        if line.starts_with('[') {
            let Some(rest) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            else {
                skipped_keys += 1;
                continue;
            };
            let delete = rest.starts_with('-');
            let key = rest.strip_prefix('-').unwrap_or(rest);
            let (hive_name, path) = key.split_once('\\').unwrap_or((key, ""));
            let Some(hive) = reg_file::parse_hive(hive_name) else {
                skipped_keys += 1;
                continue;
            };
            let path = path.to_owned();
            if keys.len() >= MAX_KEYS {
                bail!(
                    "Файл затрагивает больше {MAX_KEYS} разделов; импорт через интерфейс ограничен"
                );
            }
            if (delete && path.is_empty()) || path.contains(['\0', '\r', '\n', ']']) {
                skipped_keys += 1;
                continue;
            }
            keys.push(ImportKey {
                hive,
                path,
                delete,
                values: Vec::new(),
            });
            continue;
        }

        let Some(current) = keys.last_mut() else {
            skipped_values += 1;
            continue;
        };

        match parse_value_line(line) {
            Ok(value) => {
                value_count += 1;
                current.values.push(value);
            }
            Err(err) => {
                skipped_values += 1;
                tracing::warn!(%err, "skipped malformed .reg value");
            }
        }
    }

    if keys.is_empty() {
        if skipped_keys > 0 {
            bail!("В файле нет разделов поддерживаемых веток реестра");
        }
        bail!("Файл не содержит разделов реестра");
    }

    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());

    Ok(ImportPreview {
        path: path.to_path_buf(),
        file_name,
        size: bytes.len() as u64,
        encoding,
        hash: hash::sha256_bytes(bytes),
        view,
        provenance,
        cleanup_candidate_backup,
        authority: None,
        keys,
        value_count,
        skipped_keys,
        skipped_values,
        preview_truncated: false,
    })
}

fn parse_view_provenance(text: &str) -> Result<Option<RegistryView>> {
    let mut found = None;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            break;
        }
        let Some(value) = line.strip_prefix(crate::core::registry_export::VIEW_PREFIX) else {
            continue;
        };
        let view = match value {
            "wow32" => RegistryView::Wow32,
            "wow64" => RegistryView::Wow64,
            _ => bail!("неизвестное представление реестра в .reg"),
        };
        if found.replace(view).is_some() {
            bail!("файл содержит несколько указаний представления реестра");
        }
    }
    Ok(found)
}

/// Keep explicit continuation state so a large hex payload is processed
/// once rather than re-scanning the accumulated buffer for every line.
fn logical_lines(text: &str) -> Result<Vec<String>> {
    enum Pending {
        Hex(String),
        Quoted(String),
    }
    let mut lines = Vec::new();
    let mut pending = None;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        match pending.take() {
            Some(Pending::Hex(mut buffer)) => {
                let part = line.trim();
                let continued = part.ends_with('\\');
                let part = part.strip_suffix('\\').unwrap_or(part);
                if part.is_empty() || part.starts_with(['[', ';', '"', '@']) {
                    bail!("некорректное продолжение hex");
                }
                buffer.push_str(part);
                if continued {
                    pending = Some(Pending::Hex(buffer));
                } else {
                    lines.push(buffer);
                }
                continue;
            }
            Some(Pending::Quoted(mut buffer)) => {
                buffer.push_str("\r\n");
                buffer.push_str(line);
                if contains_unescaped_quote(line) {
                    lines.push(buffer);
                } else {
                    pending = Some(Pending::Quoted(buffer));
                }
                continue;
            }
            None => {}
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((_, data)) = split_name_data(line) {
            if data.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("hex")) && line.ends_with('\\')
            {
                pending = Some(Pending::Hex(line.strip_suffix('\\').unwrap().to_owned()));
                continue;
            }
            if let Some(rest) = data.strip_prefix('"')
                && !contains_unescaped_quote(rest)
            {
                pending = Some(Pending::Quoted(line.to_owned()));
                continue;
            }
        }
        lines.push(line.to_owned());
    }
    if pending.is_some() {
        bail!("файл закончился внутри незавершённого значения .reg");
    }
    Ok(lines)
}

fn contains_unescaped_quote(text: &str) -> bool {
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return true;
        }
    }
    false
}

fn split_name_data(line: &str) -> Option<(String, &str)> {
    if let Some(rest) = line.strip_prefix('@') {
        let rest = rest.trim_start();
        return rest
            .strip_prefix('=')
            .map(|data| (String::new(), data.trim()));
    }

    let rest = line.strip_prefix('"')?;
    let mut escaped = false;
    let mut end = None;
    for (index, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            end = Some(index);
            break;
        }
    }
    let end = end?;
    let name = reg_file::unescape_name(&rest[..end]);
    let rest = rest[end + 1..].trim_start();
    let data = rest.strip_prefix('=')?.trim();
    Some((name, data))
}

pub(crate) fn value_delete_line(line: &str) -> bool {
    split_name_data(line).is_some_and(|(_, data)| data == "-")
}

fn parse_value_line(line: &str) -> Result<ImportValue> {
    let (name, data) =
        split_name_data(line).ok_or_else(|| anyhow!("не удалось разобрать имя значения"))?;
    crate::core::registry_export::check_value_name(&name)?;
    if name.contains(['\0', '\r', '\n']) {
        bail!("недопустимое имя значения .reg");
    }
    let data = data.trim();
    if data == "-" {
        return Ok(ImportValue {
            name,
            ty: 0,
            preview: "(удалить значение)".to_owned(),
            data: ImportData::Delete,
        });
    }

    let (ty, bytes) = if data.starts_with('"') {
        let text = parse_quoted_string(data)?;
        let bytes = text
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        (REG_SZ, bytes)
    } else if data
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("dword:"))
    {
        let value = u32::from_str_radix(data[6..].trim(), 16).context("неверный DWORD")?;
        (REG_DWORD, value.to_le_bytes().to_vec())
    } else if data
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("hex:"))
    {
        (REG_BINARY, parse_hex(&data[4..])?)
    } else if data
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("hex("))
    {
        let rest = &data[4..];
        let end = rest
            .find(')')
            .ok_or_else(|| anyhow!("не закрыта скобка в типе hex(...)"))?;
        let type_code =
            u32::from_str_radix(rest[..end].trim(), 16).context("неверный тип hex(...)")?;
        let data_part = rest[end + 1..]
            .strip_prefix(':')
            .ok_or_else(|| anyhow!("после hex(...) ожидается ':'"))?;
        (type_code, parse_hex(data_part)?)
    } else {
        bail!("неподдерживаемый формат значения");
    };
    crate::core::registry_export::validate_raw_value(ty, &bytes)?;
    let preview = match ty {
        1 | 2 | 7 => {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            let text = String::from_utf16_lossy(&units);
            preview_text(text.trim_end_matches('\0').replace('\0', " ").as_str())
        }
        4 => u32::from_le_bytes(bytes.as_slice().try_into().unwrap()).to_string(),
        11 => u64::from_le_bytes(bytes.as_slice().try_into().unwrap()).to_string(),
        _ => preview_bytes(&bytes),
    };
    Ok(ImportValue {
        name,
        ty,
        preview,
        data: ImportData::Bytes { ty, bytes },
    })
}

fn parse_quoted_string(data: &str) -> Result<String> {
    let rest = data
        .strip_prefix('"')
        .ok_or_else(|| anyhow!("ожидается строка в кавычках"))?;
    let mut escaped = false;
    let mut end = None;
    for (index, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            end = Some(index);
            break;
        }
    }
    let end = end.ok_or_else(|| anyhow!("не закрыта кавычка в строковом значении"))?;
    let trailing = rest[end + 1..].trim();
    if !trailing.is_empty() {
        bail!("лишние данные после строкового значения");
    }
    Ok(reg_file::unescape_text(&rest[..end]))
}

fn parse_hex(data: &str) -> Result<Vec<u8>> {
    let data = data.trim();
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let mut bytes = Vec::with_capacity(data.len() / 3 + 1);
    for token in data.split(',') {
        let token = token.trim();
        if token.len() != 2 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!("некорректный или незавершённый hex-байт");
        }
        bytes.push(u8::from_str_radix(token, 16)?);
    }
    Ok(bytes)
}

fn preview_text(text: &str) -> String {
    let text = text.replace(['\r', '\n'], " ");
    truncate(&text, 90)
}

fn preview_bytes(bytes: &[u8]) -> String {
    let mut output = String::new();
    for (index, byte) in bytes.iter().enumerate() {
        if index > 0 && index % 2 == 0 {
            output.push(' ');
        }
        output.push_str(&format!("{byte:02X}"));
        if output.len() > 90 {
            output.push('…');
            break;
        }
    }
    output
}

pub(crate) fn confirmed_preview_mismatch() -> &'static str {
    crate::i18n::tr(
        "Содержимое или область файла не соответствует подтверждённому предпросмотру.",
        "The file contents or physical registry scope do not match the confirmed preview.",
    )
}

pub fn import(preview: &ImportPreview) -> Result<ImportReport> {
    // Cleanup copies are never eligible for generic import, even without an actor.
    if preview.cleanup_candidate_backup {
        bail!(reg_file::cleanup_backup_notice());
    }
    let bound = preview
        .authority
        .as_ref()
        .context(registry_policy::manual_blocked())?;
    import_bound_at(
        preview,
        &config::backups_dir(),
        true,
        bound,
        &Actor::current,
    )
}

/// Both explicit rollback and editor import must present the original, in-memory
/// actor/view binding, never a new authorization inferred from disk.
pub(crate) fn import_bound_at(
    preview: &ImportPreview,
    backups_root: &Path,
    allow_create: bool,
    bound: &BoundView,
    read_actor: &dyn Fn() -> Result<Actor>,
) -> Result<ImportReport> {
    registry_editor::with_view(bound.view, || {
        import_at_view(preview, backups_root, allow_create, bound, read_actor)
    })
}

fn import_at_view(
    preview: &ImportPreview,
    backups_root: &Path,
    allow_create: bool,
    bound: &BoundView,
    read_actor: &dyn Fn() -> Result<Actor>,
) -> Result<ImportReport> {
    // Only the targeted undo worker can use a candidate copy: it verifies
    // the in-memory manifest digest, the deleted flag and current value.
    // Generic manual or automatic import of recognized candidates is view-only.
    if preview.cleanup_candidate_backup
        || reg_file::cleanup_candidate_path(&preview.path)
        || (!allow_create && reg_file::legacy_cleanup_filename(&preview.path))
    {
        bail!(reg_file::cleanup_backup_notice());
    }
    let _mutation = registry_editor::mutation_guard()?;

    // Pin and re-read the exact bytes that authorize this operation. Do not
    // trust a stale/forged preview flag, even if its digest is current.
    let pinned = pin_local_file(&preview.path)?;
    if is_numbered_backup_in_store(&preview.path, &pinned, backups_root)? {
        bail!(reg_file::cleanup_backup_notice());
    }
    let bytes = read_pinned_contents(&pinned)?;
    if bytes.len() as u64 != preview.size || hash::sha256_bytes(&bytes) != preview.hash {
        bail!("Файл изменился после предпросмотра; выберите его заново");
    }
    // Only the AST parsed from those exact bytes and the originally bound
    // concrete view may authorize this plan. A forged sibling target with the
    // correct file hash is not a valid preview.
    let actual = parse_preview(&preview.path, &bytes, false, bound.view)?;
    if actual.cleanup_candidate_backup {
        bail!(reg_file::cleanup_backup_notice());
    }
    if actual.view != preview.view
        || actual.provenance != preview.provenance
        || actual.keys != preview.keys
        || actual.skipped_keys != preview.skipped_keys
        || actual.skipped_values != preview.skipped_values
    {
        bail!(confirmed_preview_mismatch());
    }
    drop(actual);
    drop(bytes);
    validate_manual_scope(preview, bound)?;
    let recheck = || bound.verify(read_actor(), registry_editor::current_view());
    recheck()?;

    if preview.keys.is_empty() {
        bail!("Предпросмотр не содержит разделов");
    }
    if preview.skipped_keys > 0 || preview.skipped_values > 0 {
        bail!(
            "Файл содержит нераспознанные разделы ({}) или значения ({}); импорт отменён, чтобы не потерять данные",
            preview.skipped_keys,
            preview.skipped_values
        );
    }
    if preview.keys.iter().any(|key| key.delete) {
        bail!(
            "Импорт с удалением целых разделов отключён: нельзя гарантировать восстановление прав доступа."
        );
    }

    let (safety_dir, safety_guard) = registry_editor::create_backup_batch(backups_root, "import")?;
    let mut report = ImportReport::default();
    let mut backup_copies = Vec::new();

    // Record the exact prior value (or absence) of each planned operation.
    // Backups never include unrelated sibling settings.
    let mut guards = std::collections::BTreeMap::new();
    for key in &preview.keys {
        let exists = registry_editor::key_exists_checked(key.hive, &key.path)?;
        if !exists && !allow_create {
            bail!(
                "Раздел {} больше не существует; автоматическое восстановление исходных прав из .reg невозможно.",
                registry_editor::full_path(key.hive, &key.path)
            );
        }
        let current = if exists {
            Some(registry_editor::open_key(key.hive, &key.path)?)
        } else {
            None
        };
        let mut originals = Vec::new();
        for value in &key.values {
            let id = value_identity(key, &value.name);
            let before = match &current {
                Some(handle) => registry_editor::checked_value(handle, &value.name)?,
                None => None,
            };
            if guards.insert(id, before.clone()).is_some() {
                bail!("повторная запись одного значения в .reg; импорт отменён до изменений");
            }
            originals.push((value.name.clone(), before));
        }
        if !originals.is_empty() {
            let copy = registry_editor::backup_values_in(
                key.hive,
                &key.path,
                &safety_dir,
                &safety_guard,
                &originals,
            )?;
            report.backup_paths.push(copy.path.clone());
            backup_copies.push(copy);
            report.backups += 1;
        }
    }

    if let Err(err) = apply_keys(&preview.keys, &mut report, allow_create, &guards, &recheck) {
        journal(json!({
            "ts": Utc::now().to_rfc3339(),
            "event": "reg_import_failed",
            "file": preview.path.display().to_string(),
            "applied_values": report.applied_values,
            "deleted_values": report.deleted_values,
            "deleted_keys": report.deleted_keys,
            "error": err.to_string(),
            "backup": safety_dir.display().to_string(),
        }));
        return Err(err.context(format!(
            "импорт остановлен: применено значений {}, удалено значений {}, удалено разделов {}; бэкап: {}",
            report.applied_values,
            report.deleted_values,
            report.deleted_keys,
            safety_dir.display()
        )));
    }

    journal(json!({
        "ts": Utc::now().to_rfc3339(),
        "event": "reg_imported",
        "file": preview.path.display().to_string(),
        "keys": preview.key_count(),
        "values": preview.value_count,
        "applied_values": report.applied_values,
        "deleted_values": report.deleted_values,
        "deleted_keys": report.deleted_keys,
        "safety_backups": report.backups,
    }));

    Ok(report)
}

/// Applies parsed keys directly through `windows-registry`, preserving every
/// value type. An error aborts the operation instead of reporting a partial
/// import as success.
type ValueGuards =
    std::collections::BTreeMap<(String, String, String), Option<windows_registry::Value>>;

fn value_identity(key: &ImportKey, name: &str) -> (String, String, String) {
    (
        key.hive.short().to_owned(),
        key.path.to_lowercase(),
        name.to_lowercase(),
    )
}

fn apply_keys(
    keys: &[ImportKey],
    report: &mut ImportReport,
    allow_create: bool,
    guards: &ValueGuards,
    recheck: &dyn Fn() -> Result<()>,
) -> Result<()> {
    for key in keys {
        if key.delete {
            bail!("Удаление целого раздела отключено.");
        }

        recheck()?;
        let key_value = (if allow_create {
            registry_editor::open_or_create_key(key.hive, &key.path, recheck)
        } else {
            registry_editor::open_key_rw(key.hive, &key.path)
        })
        .with_context(|| {
            format!(
                "не удалось открыть раздел {}\\{}",
                key.hive.short(),
                key.path
            )
        })?;

        for value in &key.values {
            let expected = guards
                .get(&value_identity(key, &value.name))
                .context("нет исходной записи страховой копии")?;
            if registry_editor::checked_value(&key_value, &value.name)? != *expected {
                bail!("Значение изменилось после страховой копии; импорт остановлен.");
            }
            let context = || {
                format!(
                    "не удалось записать значение {} в {}\\{}",
                    registry_editor::display_value_name(&value.name),
                    key.hive.short(),
                    key.path
                )
            };
            recheck()?;
            if matches!(value.data, ImportData::Delete) {
                if expected.is_some() {
                    key_value.remove_value(&value.name).with_context(context)?;
                    report.deleted_values += 1;
                }
            } else {
                apply_value(&key_value, value).with_context(context)?;
                report.applied_values += 1;
            }
        }
    }
    Ok(())
}

pub(crate) fn apply_raw_value(
    key: &windows_registry::Key,
    name: &str,
    ty: u32,
    bytes: &[u8],
) -> Result<()> {
    crate::core::registry_export::validate_raw_value(ty, bytes)?;
    crate::core::registry_export::check_value_name(name)?;
    let name = crate::win::wide(name);
    let status = unsafe {
        RegSetValueExW(
            HKEY(key.as_raw()),
            PCWSTR(name.as_ptr()),
            None,
            REG_VALUE_TYPE(ty),
            Some(bytes),
        )
    };
    if status != ERROR_SUCCESS {
        bail!("RegSetValueExW: {}", status.0);
    }
    Ok(())
}

fn apply_value(key: &windows_registry::Key, value: &ImportValue) -> Result<()> {
    match &value.data {
        ImportData::Bytes { ty, bytes } => apply_raw_value(key, &value.name, *ty, bytes),
        ImportData::Delete => bail!("внутренняя ошибка: удаление не является записью значения"),
    }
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
                tracing::warn!(%err, "failed to write registry import journal event");
            } else {
                let _ = journal.flush();
            }
        }
        Err(err) => tracing::warn!(%err, "failed to open operations journal"),
    }
}

// Isolated pre-existing type/backup fixtures exercise the I/O layer without
// pretending a headless CI worker is a verified interactive Windows user.
#[cfg(test)]
pub(crate) fn fixture_import_at(
    preview: &ImportPreview,
    root: &Path,
    allow_create: bool,
) -> Result<ImportReport> {
    let actor = Actor::fixture_user();
    let bound = BoundView::new(actor.clone(), preview.view)?;
    import_bound_at(preview, root, allow_create, &bound, &|| Ok(actor.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::registry_editor::{EditorHive, REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD};
    use std::fs;
    use windows_registry::CURRENT_USER;

    #[test]
    fn manual_scope_checks_every_hive_and_the_confirmed_view() {
        let bytes =
            b"Windows Registry Editor Version 5.00\r\n[HKEY_CURRENT_USER\\Software\\Example]\r\n";
        let mut plan =
            parse_preview(Path::new("ordinary.reg"), bytes, false, RegistryView::Wow32).unwrap();
        let actor = Actor::fixture_user();
        let bound = manual_bound(&plan, actor.clone()).unwrap();
        for name in [
            EditorHive::Hklm,
            EditorHive::Hkcr,
            EditorHive::Hkcc,
            EditorHive::Hku,
        ] {
            let mut other = plan.keys[0].clone();
            other.hive = name;
            other.path = "SomeoneElse".into();
            plan.keys.push(other);
            assert!(validate_manual_scope(&plan, &bound).is_err());
            plan.keys.pop();
        }
        plan.view = RegistryView::Wow64;
        assert!(validate_manual_scope(&plan, &bound).is_err());
        plan.view = RegistryView::Wow32;
        assert!(validate_manual_scope(&plan, &bound).is_ok());
    }

    #[test]
    fn manual_preflight_recognises_current_users_hku_alias() {
        let input = concat!(
            "Windows Registry Editor Version 5.00\r\n",
            "[HKEY_CURRENT_USER\\Software\\Example]\r\n\"Value\"=\"one\"\r\n",
            "[HKEY_USERS\\S-1-5-21-1-2-3-1001\\SOFTWARE\\EXAMPLE]\r\n\"VALUE\"=\"two\"\r\n"
        );
        let mut plan = parse_preview(
            Path::new("ordinary.reg"),
            input.as_bytes(),
            false,
            RegistryView::Wow32,
        )
        .unwrap();
        assert!(manual_bound(&plan, Actor::fixture_user()).is_err());
        plan.keys[1].values[0].name = "Different".into();
        assert!(manual_bound(&plan, Actor::fixture_user()).is_ok());
    }

    #[test]
    fn preflight_checks_every_component_even_after_a_missing_ancestor() {
        // File fixture only. No registry handle, create, or delete is used.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("malformed.reg");
        let malformed = [
            r"Software\ChipCleanNeverOpened\..",
            r"Software\ChipCleanNeverOpened\.",
            r"Software\ChipCleanNeverOpened\\AfterEmpty",
            r"Software\ChipCleanNeverOpened\",
        ];
        for invalid in malformed.into_iter().map(str::to_owned).chain([format!(
            r"Software\ChipCleanNeverOpened\{}",
            "a".repeat(256)
        )]) {
            fs::write(
                &path,
                format!(
                    "Windows Registry Editor Version 5.00\r\n[HKEY_CURRENT_USER\\Software\\Valid]\r\n\"Value\"=\"one\"\r\n[HKEY_CURRENT_USER\\{invalid}]\r\n\"Value\"=\"two\"\r\n"
                )
            ).unwrap();
            let raw = fs::read(&path).unwrap();
            let plan = parse_preview(&path, &raw, false, RegistryView::Wow32).unwrap();
            assert!(
                manual_bound(&plan, Actor::fixture_user()).is_err(),
                "{invalid}"
            );
        }
        assert!(crate::core::registry_export::check_key_path("").is_ok());
        assert!(crate::core::registry_export::check_key_path(r"Software\Normal").is_ok());
    }

    #[test]
    fn manual_batch_rejects_physical_conflicts_before_any_work() {
        let plan = |file: &str, body: &str| {
            let raw = format!("Windows Registry Editor Version 5.00\r\n{body}");
            parse_preview(Path::new(file), raw.as_bytes(), false, RegistryView::Wow64).unwrap()
        };
        let first = plan(
            "parent.reg",
            "[HKCU\\Software\\Demo]\r\n\"Parent\"=\"p\"\r\n[HKCU\\Software\\Demo\\Child]\r\n@=\"original\"\r\n",
        );
        let child = plan(
            "child.reg",
            "[HKCU\\SOFTWARE\\Demo\\Child]\r\n@=\"conflict\"\r\n",
        );
        let alias = plan(
            "alias.reg",
            "[HKU\\S-1-5-21-1-2-3-1001\\SOFTWARE\\Demo\\Child]\r\n@=\"original\"\r\n",
        );
        let independent = plan(
            "other.reg",
            "[HKCU\\Software\\Demo2]\r\n@=\"different key\"\r\n",
        );
        let bound = manual_bound(&first, Actor::fixture_user()).unwrap();
        assert!(validate_manual_scope_batch(&[first.clone(), independent], &bound).is_ok());
        for conflict in [child, alias] {
            assert_eq!(
                validate_manual_scope_batch(&[first.clone(), conflict], &bound)
                    .unwrap_err()
                    .to_string(),
                duplicate_target_notice()
            );
        }
        let unicode = plan(
            "unicode.reg",
            "[HKCU\\Software\\Demo]\r\n\"Σ\"=\"a\"\r\n\"ς\"=\"b\"\r\n",
        );
        assert_eq!(
            manual_bound(&unicode, Actor::fixture_user())
                .unwrap_err()
                .to_string(),
            duplicate_target_notice()
        );
    }

    #[test]
    fn ambiguous_unicode_names_are_rejected_without_retargeting_distinct_names() {
        let plan = |file: &str, body: &str| {
            let raw = format!("Windows Registry Editor Version 5.00\r\n{body}");
            parse_preview(Path::new(file), raw.as_bytes(), false, RegistryView::Wow64).unwrap()
        };
        let original = plan("one.reg", "[HKCU\\Software\\Σ]\r\n\"Straße\"=\"one\"\r\n");
        let other_case = plan(
            "two.reg",
            "[HKU\\S-1-5-21-1-2-3-1001\\software\\ς]\r\n\"DIFFERENT\"=\"two\"\r\n",
        );
        let distinct = plan(
            "three.reg",
            "[HKCU\\Software\\τ]\r\n\"STRASSE\"=\"three\"\r\n",
        );
        let bound = manual_bound(&original, Actor::fixture_user()).unwrap();
        assert_eq!(
            validate_manual_scope_batch(&[original.clone(), other_case], &bound)
                .unwrap_err()
                .to_string(),
            duplicate_target_notice()
        );
        assert!(validate_manual_scope_batch(&[original.clone(), distinct], &bound).is_ok());

        let ambiguous_values = plan(
            "ambiguous.reg",
            "[HKCU\\Software\\Σ]\r\n\"Straße\"=\"one\"\r\n\"STRASSE\"=\"two\"\r\n",
        );
        assert_eq!(
            manual_bound(&ambiguous_values, Actor::fixture_user())
                .unwrap_err()
                .to_string(),
            duplicate_target_notice()
        );
        let distinct_values = plan(
            "distinct.reg",
            "[HKCU\\Software\\Σ]\r\n\"Σ\"=\"one\"\r\n\"τ\"=\"two\"\r\n",
        );
        assert!(manual_bound(&distinct_values, Actor::fixture_user()).is_ok());
        // Unicode equivalence is deliberately a veto only. An ordinary
        // sibling prefix must not become an authorized descendant.
        assert!(!registry_path_contains(r"Software\Demo", r"Software\Demo2").unwrap());
        assert!(registry_path_may_contain(r"Software\Σ", r"software\ς\Child").unwrap());
        assert!(!registry_path_may_contain(r"Software\Σ", r"software\τ\Child").unwrap());
    }

    #[test]
    fn parse_keeps_marked_candidates_diagnostic_in_every_view() {
        let raw = format!(
            "Windows Registry Editor Version 5.00\r\n{}\r\n[HKEY_CURRENT_USER\\Software\\Example]\r\n",
            crate::core::reg_file::CLEANUP_BACKUP_MARKER
        );
        for view in [RegistryView::Wow32, RegistryView::Wow64] {
            let plan = parse_preview(Path::new("moved.reg"), raw.as_bytes(), false, view).unwrap();
            assert!(plan.cleanup_candidate_backup && plan.authority.is_none());
            assert_eq!(plan.view, view);
        }
    }

    #[test]
    fn view_metadata_is_unique_known_and_confined_to_the_header() {
        let prefix = crate::core::registry_export::VIEW_PREFIX;
        for (marker, expected) in [
            ("wow32", RegistryView::Wow32),
            ("wow64", RegistryView::Wow64),
        ] {
            let header = format!("{prefix}{marker}\r\n");
            assert_eq!(parse_view_provenance(&header).unwrap(), Some(expected));
            assert!(parse_view_provenance(&format!("{header}{header}")).is_err());
        }
        assert!(parse_view_provenance(&format!("{prefix}wow32\n{prefix}wow64")).is_err());
        assert!(parse_view_provenance(&format!("{prefix}native")).is_err());
        assert_eq!(
            parse_view_provenance(&format!("[HKCU\\Fixture]\n{prefix}wow64")).unwrap(),
            None
        );
    }

    #[test]
    fn value_parser_keeps_the_default_name_and_rejects_malformed_or_reserved_input() {
        let default = parse_value_line("@=hex(13):fe,00,2a").unwrap();
        assert_eq!(default.name, "");
        assert_eq!(
            default.data,
            ImportData::Bytes {
                ty: 0x13,
                bytes: vec![0xfe, 0, 0x2a]
            }
        );
        assert_eq!(parse_value_line("@=-").unwrap().data, ImportData::Delete);
        let quoted = parse_value_line("@=\"-\"").unwrap();
        assert_eq!(
            quoted.data,
            ImportData::Bytes {
                ty: REG_SZ,
                bytes: vec![b'-', 0, 0, 0]
            }
        );
        for line in [
            "\"sYmBoLiClInKvAlUe\"=-",
            "\"bad\\0name\"=\"text\"",
            "@=\"ok\" extra",
            "@=dword:100000000",
            "@=hex(b):01,02",
            "@=hex(13)01",
        ] {
            assert!(parse_value_line(line).is_err(), "{line}");
        }
    }

    #[test]
    fn previews_keys_values_and_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.reg");
        fs::write(
            &path,
            concat!(
                "Windows Registry Editor Version 5.00\r\n\r\n",
                "[HKEY_CURRENT_USER\\Software\\ChipClean\\Import]\r\n",
                "\"Name\"=\"hello\"\r\n",
                "\"Number\"=dword:0000002a\r\n",
                "\"Gone\"=-\r\n",
                "[-HKEY_CURRENT_USER\\Software\\ChipClean\\Gone]\r\n",
            ),
        )
        .unwrap();

        let preview = preview(&path).unwrap();

        assert_eq!(preview.key_count(), 2);
        assert_eq!(preview.value_count, 3);
        assert_eq!(preview.delete_count(), 1);
        assert_eq!(preview.keys[0].hive, EditorHive::Hkcu);
        assert_eq!(preview.keys[0].path, r"Software\ChipClean\Import");
        assert_eq!(preview.keys[0].values[0].name, "Name");
        assert_eq!(preview.keys[0].values[0].preview, "hello");
        assert_eq!(preview.keys[0].values[1].ty, REG_DWORD);
        assert!(matches!(preview.keys[0].values[2].data, ImportData::Delete));
    }

    #[test]
    fn imports_a_previewed_file() {
        let _guard = crate::core::registry_test_guard();

        let unique = format!(
            "ChipCleanImport-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let key_path = format!(r"Software\{unique}");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("import.reg");
        fs::write(
            &path,
            format!(
                "Windows Registry Editor Version 5.00\r\n\r\n[HKEY_CURRENT_USER\\{key_path}]\r\n\"Value\"=\"imported\"\r\n"
            ),
        )
        .unwrap();

        let preview = preview(&path).unwrap();
        let report = fixture_import_at(&preview, dir.path(), true).unwrap();

        assert_eq!(report.backups, 1);
        let key = CURRENT_USER.open(&key_path).unwrap();
        assert_eq!(key.get_string("Value").unwrap(), "imported");
        drop(key);
        let _ = CURRENT_USER.remove_tree(&key_path);
    }

    #[test]
    fn imports_root_values() {
        let _guard = crate::core::registry_test_guard();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("root.reg");
        fs::write(
            &path,
            "Windows Registry Editor Version 5.00\r\n\r\n[HKEY_CURRENT_USER]\r\n\"ChipCleanRootTest\"=\"root-value\"\r\n",
        )
        .unwrap();

        let preview = preview(&path).unwrap();
        fixture_import_at(&preview, dir.path(), true).unwrap();
        assert_eq!(
            CURRENT_USER.get_string("ChipCleanRootTest").unwrap(),
            "root-value"
        );
        let _ = CURRENT_USER.remove_value("ChipCleanRootTest");
    }

    #[test]
    fn imports_long_strings_and_every_type() {
        let _guard = crate::core::registry_test_guard();

        let unique = format!(
            "ChipCleanImportTypes-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let key_path = format!(r"Software\{unique}");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("types.reg");
        let long = "A".repeat(150);
        let expand = r"C:\Windows\System32\notepad.exe";
        let multi = ["first", "", "third"];
        let multi_bytes = {
            let mut bytes = Vec::new();
            for part in multi {
                for unit in part.encode_utf16() {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                }
                bytes.extend_from_slice(&0_u16.to_le_bytes());
            }
            bytes.extend_from_slice(&0_u16.to_le_bytes());
            bytes
        };
        let expand_bytes = {
            let mut bytes = Vec::new();
            for unit in expand.encode_utf16() {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            bytes.extend_from_slice(&0_u16.to_le_bytes());
            bytes
        };
        fs::write(
            &path,
            format!(
                "Windows Registry Editor Version 5.00\r\n\r\n[HKEY_CURRENT_USER\\{key_path}]\r\n\
                 \"Long\"=\"{long}\"\r\n\
                 \"Expand\"=hex(2):{}\r\n\
                 \"Multi\"=hex(7):{}\r\n\
                 \"Qword\"=hex(b):2a,00,00,00,00,00,00,00\r\n\
                 \"Binary\"=hex:01,02,ff\r\n\
                 \"Number\"=dword:0000002a\r\n",
                hex(&expand_bytes),
                hex(&multi_bytes)
            ),
        )
        .unwrap();

        let preview = preview(&path).unwrap();
        let report = fixture_import_at(&preview, dir.path(), true).unwrap();
        assert_eq!(report.applied_values, 6);

        let key = CURRENT_USER.open(&key_path).unwrap();
        assert_eq!(key.get_string("Long").unwrap(), long);
        assert_eq!(key.get_string("Expand").unwrap(), expand);
        assert_eq!(
            u32::from(key.get_value("Expand").unwrap().ty()),
            REG_EXPAND_SZ
        );
        let (multi_ty, multi_text) =
            registry_editor::read_value_text(EditorHive::Hkcu, &key_path, "Multi").unwrap();
        assert_eq!(multi_ty, REG_MULTI_SZ);
        assert_eq!(multi_text, "first\n\nthird");
        assert_eq!(key.get_u64("Qword").unwrap(), 42);
        assert_eq!(u32::from(key.get_value("Qword").unwrap().ty()), REG_QWORD);
        assert_eq!(key.get_bytes("Binary").unwrap(), vec![0x01, 0x02, 0xff]);
        assert_eq!(key.get_u32("Number").unwrap(), 42);

        drop(key);
        let _ = CURRENT_USER.remove_tree(&key_path);
    }

    #[test]
    fn roundtrips_a_backup_of_every_type() {
        let _guard = crate::core::registry_test_guard();
        use windows_registry::Type;

        let unique = format!(
            "ChipCleanExportRoundtrip-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let key_path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&key_path).unwrap();
        key.set_string("Long", "L".repeat(150)).unwrap();
        key.set_string("Newline", "line1\r\nline2").unwrap();
        key.set_string("Unicode", "Привет, реестр").unwrap();
        key.set_string("Default", "hello").unwrap();
        key.set_expand_string("Expand", r"%WINDIR%\System32\notepad.exe")
            .unwrap();
        key.set_multi_string("Multi", &["first", "", "third"])
            .unwrap();
        key.set_u32("Dword", 42).unwrap();
        key.set_u64("Qword", 42).unwrap();
        key.set_bytes("Binary", Type::Bytes, &[1, 2, 0xff]).unwrap();
        drop(key);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roundtrip.reg");
        let text = crate::core::registry_export::export_key_text(
            CURRENT_USER,
            "HKEY_CURRENT_USER",
            &key_path,
            true,
        )
        .unwrap();
        fs::write(&path, crate::core::registry_export::encode_reg_file(&text)).unwrap();

        let preview = preview(&path).unwrap();
        fixture_import_at(&preview, dir.path(), true).unwrap();

        let key = CURRENT_USER.open(&key_path).unwrap();
        assert_eq!(key.get_string("Long").unwrap(), "L".repeat(150));
        assert_eq!(key.get_string("Newline").unwrap(), "line1\r\nline2");
        assert_eq!(key.get_string("Unicode").unwrap(), "Привет, реестр");
        assert_eq!(
            key.get_string("Expand").unwrap(),
            r"%WINDIR%\System32\notepad.exe"
        );
        let (ty, text) =
            registry_editor::read_value_text(EditorHive::Hkcu, &key_path, "Multi").unwrap();
        assert_eq!(ty, REG_MULTI_SZ);
        assert_eq!(text, "first\n\nthird");
        assert_eq!(key.get_u32("Dword").unwrap(), 42);
        assert_eq!(key.get_u64("Qword").unwrap(), 42);
        assert_eq!(key.get_bytes("Binary").unwrap(), vec![1, 2, 0xff]);
        drop(key);
        let _ = CURRENT_USER.remove_tree(&key_path);
    }

    #[test]
    fn restores_raw_known_and_unknown_types_without_normalization() {
        let _guard = crate::core::registry_test_guard();
        let key_path = format!(r"Software\ChipCleanTests\{}", crate::core::unique_stamp());
        let key = CURRENT_USER.create(&key_path).unwrap();
        let fixtures: &[(&str, u32, &[u8])] = &[
            ("None", 0, &[1, 2, 3]),
            ("BigEndian", 5, &[0x01, 0x02, 0x03, 0x04]),
            ("ExtraNul", 1, &[0x41, 0, 0, 0, 0, 0]),
            ("Unpaired", 1, &[0, 0xd8, 0, 0]),
        ];
        for (name, ty, bytes) in fixtures {
            apply_raw_value(&key, name, *ty, bytes).unwrap();
        }
        let text = crate::core::registry_export::export_key_text(
            CURRENT_USER,
            "HKEY_CURRENT_USER",
            &key_path,
            false,
        )
        .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("typed.reg");
        fs::write(&path, crate::core::registry_export::encode_reg_file(&text)).unwrap();
        for (name, _, _) in fixtures {
            key.set_string(*name, "changed").unwrap();
        }
        let plan = preview(&path).unwrap();
        fixture_import_at(&plan, directory.path(), false).unwrap();
        let exact = fixtures.iter().all(|(name, ty, expected)| {
            let value = key.get_value(*name).unwrap();
            u32::from(value.ty()) == *ty && value.as_ref() == *expected
        });
        drop(key);
        CURRENT_USER.remove_tree(&key_path).unwrap();
        assert!(exact);
    }

    #[test]
    fn rejects_a_key_delete_without_acl_safe_backup() {
        let _guard = crate::core::registry_test_guard();

        let unique = format!(
            "ChipCleanImportDeleteKey-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let key_path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&key_path).unwrap();
        key.set_string("Gone", "remove me").unwrap();
        drop(key);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("delete-key.reg");
        fs::write(
            &path,
            format!(
                "Windows Registry Editor Version 5.00\r\n\r\n[-HKEY_CURRENT_USER\\{key_path}]\r\n"
            ),
        )
        .unwrap();

        let preview = preview(&path).unwrap();
        assert!(fixture_import_at(&preview, dir.path(), true).is_err());
        let key = CURRENT_USER.open(&key_path).unwrap();
        assert_eq!(key.get_string("Gone").unwrap(), "remove me");
        drop(key);
        CURRENT_USER.remove_tree(&key_path).unwrap();
    }

    #[test]
    fn imports_more_than_three_hundred_values() {
        let _guard = crate::core::registry_test_guard();

        let unique = format!(
            "ChipCleanImportMany-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let key_path = format!(r"Software\{unique}");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("many.reg");
        let mut text = format!(
            "Windows Registry Editor Version 5.00\r\n\r\n[HKEY_CURRENT_USER\\{key_path}]\r\n"
        );
        for index in 0..350 {
            text.push_str(&format!("\"Value{index}\"=\"data{index}\"\r\n"));
        }
        fs::write(&path, text).unwrap();

        let preview = preview(&path).unwrap();
        fixture_import_at(&preview, dir.path(), true).unwrap();

        let key = CURRENT_USER.open(&key_path).unwrap();
        let values: Vec<_> = key.values().unwrap().collect();
        assert_eq!(values.len(), 350);
        assert_eq!(key.get_string("Value349").unwrap(), "data349");
        drop(key);
        let _ = CURRENT_USER.remove_tree(&key_path);
    }

    #[test]
    fn deletes_a_value_with_minus() {
        let _guard = crate::core::registry_test_guard();

        let unique = format!(
            "ChipCleanImportDeleteValue-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let key_path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&key_path).unwrap();
        key.set_string("Gone", "remove me").unwrap();
        drop(key);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("delete.reg");
        fs::write(
            &path,
            format!(
                "Windows Registry Editor Version 5.00\r\n\r\n[HKEY_CURRENT_USER\\{key_path}]\r\n\"Gone\"=-\r\n"
            ),
        )
        .unwrap();

        let preview = preview(&path).unwrap();
        let report = fixture_import_at(&preview, dir.path(), true).unwrap();
        assert_eq!(report.deleted_values, 1);

        let key = CURRENT_USER.open(&key_path).unwrap();
        assert!(key.get_value("Gone").is_err());
        drop(key);
        let _ = CURRENT_USER.remove_tree(&key_path);
    }

    #[test]
    fn rejects_a_file_changed_after_preview() {
        let _guard = crate::core::registry_test_guard();

        let unique = format!(
            "ChipCleanImportChanged-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let key_path = format!(r"Software\{unique}");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("changed.reg");
        fs::write(
            &path,
            format!(
                "Windows Registry Editor Version 5.00\r\n\r\n[HKEY_CURRENT_USER\\{key_path}]\r\n\"Value\"=\"before\"\r\n"
            ),
        )
        .unwrap();

        let preview = preview(&path).unwrap();
        fs::write(
            &path,
            format!(
                "Windows Registry Editor Version 5.00\r\n\r\n[HKEY_CURRENT_USER\\{key_path}]\r\n\"Value\"=\"after\"\r\n"
            ),
        )
        .unwrap();

        assert!(fixture_import_at(&preview, dir.path(), true).is_err());
    }

    #[test]
    fn preserves_every_typed_hex_payload() {
        for (ty, payload) in [
            (0, "01,02"),
            (5, "12,34,00,00"),
            (1, "41,00,00,00,00,00"),
            (1, "00,d8,00,00"),
            (7, "41,00,00,00,00,00,42,00,00,00,00,00"),
        ] {
            let parsed = parse_value_line(&format!("\"test\"=hex({ty:x}):{payload}")).unwrap();
            assert_eq!(
                parsed.data,
                ImportData::Bytes {
                    ty,
                    bytes: parse_hex(payload).unwrap()
                }
            );
        }
        assert!(parse_value_line("\"bad\"=hex(4):01,02").is_err());
    }

    #[test]
    fn rejects_truncated_continuations_and_utf16() {
        assert!(logical_lines("\"x\"=hex:01,02,\\\r\n").is_err());
        assert!(logical_lines("\"x\"=\"unterminated").is_err());
        assert!(parse_hex("01,").is_err());
        assert!(parse_hex("0,1").is_err());
        assert!(reg_file::decode_text_checked(&[0xff, 0xfe, 0x41]).is_err());
    }

    #[test]
    fn parses_hex_continuations() {
        let line = "\"Value\"=hex:01,02,\\\r\n  03,04";
        let lines = logical_lines(line).unwrap();
        let value = parse_value_line(&lines[0]).unwrap();
        assert_eq!(
            value.data,
            ImportData::Bytes {
                ty: REG_BINARY,
                bytes: vec![1, 2, 3, 4]
            }
        );
    }

    fn hex(bytes: &[u8]) -> String {
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(",")
    }
}
