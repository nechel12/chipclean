use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde_json::json;
use windows_registry::Type;

use crate::{
    config,
    core::{
        hash,
        journal::Journal,
        reg_file,
        registry_editor::{
            self, EditorHive, REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD, REG_SZ,
        },
    },
};

const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_KEYS: usize = 200_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportData {
    /// A REG_SZ or REG_EXPAND_SZ value.
    Text {
        ty: u32,
        text: String,
    },
    MultiString(Vec<String>),
    Dword(u32),
    Qword(u64),
    /// REG_BINARY and every type without a dedicated representation.
    Bytes {
        ty: u32,
        bytes: Vec<u8>,
    },
    /// A `"name"=-` line: the value must be deleted.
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
    pub applied_values: usize,
    pub deleted_values: usize,
    pub deleted_keys: usize,
}

pub fn preview(path: &Path) -> Result<ImportPreview> {
    let metadata =
        fs::metadata(path).with_context(|| format!("не удалось прочитать {}", path.display()))?;
    if !metadata.is_file() {
        bail!("Выбранный путь не является файлом");
    }
    if metadata.len() > MAX_FILE_BYTES {
        bail!(
            "Файл больше {} МБ; импорт через интерфейс ограничен",
            MAX_FILE_BYTES / 1024 / 1024
        );
    }

    let bytes =
        fs::read(path).with_context(|| format!("не удалось прочитать {}", path.display()))?;
    let encoding = if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        "UTF-16"
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        "UTF-8 BOM"
    } else {
        "UTF-8/ANSI"
    };
    let text = reg_file::decode_text(&bytes);

    let mut keys: Vec<ImportKey> = Vec::new();
    let mut value_count = 0_usize;
    let mut skipped_keys = 0_usize;
    let mut skipped_values = 0_usize;

    for line in logical_lines(&text) {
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
            let key = rest.trim_start_matches('-').trim_matches('\\');
            let Some((hive, path)) = reg_file::parse_key_path(key) else {
                skipped_keys += 1;
                continue;
            };
            if keys.len() >= MAX_KEYS {
                bail!(
                    "Файл затрагивает больше {MAX_KEYS} разделов; импорт через интерфейс ограничен"
                );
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
                tracing::warn!(%err, line, "skipped malformed .reg value");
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
        size: metadata.len(),
        encoding,
        hash: hash::sha256_bytes(&bytes),
        keys,
        value_count,
        skipped_keys,
        skipped_values,
        preview_truncated: false,
    })
}

/// Joins physical lines that belong to one `.reg` value: quoted strings may
/// contain real newlines, and long `hex` values use a trailing backslash.
fn logical_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut pending: Option<String> = None;

    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');

        if let Some(mut buffer) = pending.take() {
            if is_hex_value(&buffer) {
                let part = line.trim_start();
                let continued = part.ends_with('\\');
                buffer.push_str(part.strip_suffix('\\').unwrap_or(part));
                if continued {
                    pending = Some(buffer);
                } else {
                    lines.push(buffer);
                }
            } else {
                buffer.push_str("\r\n");
                buffer.push_str(line);
                if quoted_value_closed(&buffer) {
                    lines.push(buffer);
                } else {
                    pending = Some(buffer);
                }
            }
            continue;
        }

        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('[') {
            if !line.is_empty() {
                lines.push(line.to_owned());
            }
            continue;
        }

        if is_hex_value(line) && line.ends_with('\\') {
            pending = Some(line.trim_end_matches('\\').to_owned());
        } else if value_data_starts_with_quote(line) && !quoted_value_closed(line) {
            pending = Some(line.to_owned());
        } else {
            lines.push(line.to_owned());
        }
    }

    if let Some(buffer) = pending {
        lines.push(buffer);
    }
    lines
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

fn parse_value_line(line: &str) -> Result<ImportValue> {
    let (name, data) =
        split_name_data(line).ok_or_else(|| anyhow!("не удалось разобрать имя значения"))?;
    let data = data.trim();
    let lower = data.to_ascii_lowercase();

    let (ty, data, preview) = if data == "-" {
        (0, ImportData::Delete, "(удалить значение)".to_owned())
    } else if data.starts_with('"') {
        let text = parse_quoted_string(data)?;
        let preview = preview_text(&text);
        (REG_SZ, ImportData::Text { ty: REG_SZ, text }, preview)
    } else if let Some(hex) = lower.strip_prefix("dword:") {
        let number = u32::from_str_radix(hex.trim(), 16).context("неверный DWORD")?;
        (REG_DWORD, ImportData::Dword(number), number.to_string())
    } else if lower.starts_with("hex:") {
        let bytes = parse_hex(&data[4..])?;
        let preview = preview_bytes(&bytes);
        (
            REG_BINARY,
            ImportData::Bytes {
                ty: REG_BINARY,
                bytes,
            },
            preview,
        )
    } else if lower.starts_with("hex(") {
        let rest = &data[4..];
        let end = rest
            .find(')')
            .ok_or_else(|| anyhow!("не закрыта скобка в типе hex(...)"))?;
        let type_code = u32::from_str_radix(rest[..end].trim(), 16)
            .with_context(|| format!("неверный тип hex({})", &rest[..end]))?;
        let data_part = rest[end + 1..]
            .strip_prefix(':')
            .ok_or_else(|| anyhow!("после hex(...) ожидается ':'"))?;
        let bytes = parse_hex(data_part)?;
        decode_hex_value(type_code, bytes)?
    } else {
        bail!("неподдерживаемый формат значения");
    };

    Ok(ImportValue {
        name,
        ty,
        preview,
        data,
    })
}

fn decode_hex_value(type_code: u32, bytes: Vec<u8>) -> Result<(u32, ImportData, String)> {
    match type_code {
        REG_SZ => {
            let text = decode_utf16(&bytes)?;
            Ok((
                REG_SZ,
                ImportData::Text {
                    ty: REG_SZ,
                    text: text.clone(),
                },
                preview_text(&text),
            ))
        }
        REG_EXPAND_SZ => {
            let text = decode_utf16(&bytes)?;
            Ok((
                REG_EXPAND_SZ,
                ImportData::Text {
                    ty: REG_EXPAND_SZ,
                    text: text.clone(),
                },
                preview_text(&text),
            ))
        }
        REG_MULTI_SZ => {
            let parts = decode_multi_string(&bytes)?;
            let preview = preview_text(&parts.join("\n"));
            Ok((REG_MULTI_SZ, ImportData::MultiString(parts), preview))
        }
        REG_BINARY => Ok((
            REG_BINARY,
            ImportData::Bytes {
                ty: REG_BINARY,
                bytes: bytes.clone(),
            },
            preview_bytes(&bytes),
        )),
        REG_DWORD => {
            let number = u32::from_le_bytes(padded_array::<4>(&bytes));
            Ok((REG_DWORD, ImportData::Dword(number), number.to_string()))
        }
        5 => {
            // REG_DWORD_BIG_ENDIAN: keep the original type and byte order.
            let preview = format!("{} (big-endian)", preview_bytes(&bytes));
            Ok((
                5,
                ImportData::Bytes {
                    ty: 5,
                    bytes: bytes.clone(),
                },
                preview,
            ))
        }
        REG_QWORD => {
            let number = u64::from_le_bytes(padded_array::<8>(&bytes));
            Ok((REG_QWORD, ImportData::Qword(number), number.to_string()))
        }
        other => Ok((
            other,
            ImportData::Bytes {
                ty: other,
                bytes: bytes.clone(),
            },
            preview_bytes(&bytes),
        )),
    }
}

fn padded_array<const N: usize>(bytes: &[u8]) -> [u8; N] {
    let mut out = [0_u8; N];
    let len = bytes.len().min(N);
    out[..len].copy_from_slice(&bytes[..len]);
    out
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
    let mut digits = String::with_capacity(data.len());
    for ch in data.chars() {
        if ch.is_ascii_hexdigit() {
            digits.push(ch);
        } else if ch == ',' || ch.is_whitespace() {
            continue;
        } else {
            bail!("некорректный hex-символ `{ch}`");
        }
    }
    if !digits.len().is_multiple_of(2) {
        bail!("hex-значение должно содержать чётное число символов");
    }

    let mut bytes = Vec::with_capacity(digits.len() / 2);
    let chars: Vec<char> = digits.chars().collect();
    for pair in chars.chunks(2) {
        let pair: String = pair.iter().collect();
        bytes.push(u8::from_str_radix(&pair, 16).context("некорректный hex")?);
    }
    Ok(bytes)
}

fn decode_utf16(bytes: &[u8]) -> Result<String> {
    if !bytes.len().is_multiple_of(2) {
        bail!("UTF-16 значение содержит нечётное число байт");
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let units = trim_trailing_nul(&units);
    Ok(String::from_utf16_lossy(units))
}

fn decode_multi_string(bytes: &[u8]) -> Result<Vec<String>> {
    if !bytes.len().is_multiple_of(2) {
        bail!("MULTI_SZ значение содержит нечётное число байт");
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let units = trim_trailing_nul(&units);

    let mut parts = Vec::new();
    let mut start = 0;
    for (index, unit) in units.iter().enumerate() {
        if *unit == 0 {
            parts.push(String::from_utf16_lossy(&units[start..index]));
            start = index + 1;
        }
    }
    if start < units.len() {
        parts.push(String::from_utf16_lossy(&units[start..]));
    }
    Ok(parts)
}

fn trim_trailing_nul(units: &[u16]) -> &[u16] {
    let mut end = units.len();
    while end > 0 && units[end - 1] == 0 {
        end -= 1;
    }
    &units[..end]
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

fn is_hex_value(line: &str) -> bool {
    split_name_data(line)
        .map(|(_, data)| data.to_ascii_lowercase().starts_with("hex"))
        .unwrap_or(false)
}

fn value_data_starts_with_quote(line: &str) -> bool {
    split_name_data(line)
        .map(|(_, data)| data.starts_with('"'))
        .unwrap_or(false)
}

fn quoted_value_closed(line: &str) -> bool {
    let Some((_, data)) = split_name_data(line) else {
        return false;
    };
    let Some(rest) = data.strip_prefix('"') else {
        return false;
    };
    let mut escaped = false;
    for ch in rest.chars() {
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

pub fn import(preview: &ImportPreview) -> Result<ImportReport> {
    import_at(preview, &config::backups_dir())
}

fn import_at(preview: &ImportPreview, backups_root: &Path) -> Result<ImportReport> {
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

    let current_hash = hash::sha256_file(&preview.path)?;
    if current_hash != preview.hash {
        bail!("Файл изменился после предпросмотра; выберите его заново");
    }
    let metadata = fs::metadata(&preview.path)
        .with_context(|| format!("не удалось прочитать {}", preview.path.display()))?;
    if metadata.len() != preview.size {
        bail!("Размер файла изменился после предпросмотра; выберите его заново");
    }

    let stamp = crate::core::unique_stamp();
    let safety_dir = backups_root.join(format!("import-{stamp}"));
    let mut report = ImportReport::default();

    // Back up only the top-most existing keys: a full export of a parent
    // already contains every child that the file may touch.
    let mut existing: Vec<&ImportKey> = preview
        .keys
        .iter()
        .filter(|key| registry_editor::open_key(key.hive, &key.path).is_ok())
        .collect();
    existing.sort_by_key(|key| key.path.to_ascii_lowercase().len());
    let mut covered: Vec<(EditorHive, String)> = Vec::new();
    for key in existing {
        let lower = key.path.to_ascii_lowercase();
        let is_covered = covered.iter().any(|(hive, path)| {
            *hive == key.hive
                && (path.is_empty() || lower == *path || lower.starts_with(&format!("{path}\\")))
        });
        if is_covered {
            continue;
        }
        let contains_child_keys = preview
            .keys
            .iter()
            .any(|other| other.hive == key.hive && !other.path.trim().is_empty());
        let recurse = !key.path.trim().is_empty() || contains_child_keys;
        registry_editor::backup_key_to(key.hive, &key.path, &safety_dir, recurse)?;
        report.backups += 1;
        covered.push((key.hive, lower));
    }

    if let Err(err) = apply_keys(&preview.keys, &mut report) {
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
fn apply_keys(keys: &[ImportKey], report: &mut ImportReport) -> Result<()> {
    for key in keys {
        if key.delete {
            let Some((parent, child)) = registry_editor::split_parent(&key.path) else {
                bail!("нельзя удалить корневой раздел {}", key.path);
            };
            let parent_key = registry_editor::open_key_rw(key.hive, &parent)?;
            parent_key.remove_tree(&child).with_context(|| {
                format!(
                    "не удалось удалить раздел {}\\{}",
                    key.hive.short(),
                    key.path
                )
            })?;
            report.deleted_keys += 1;
            continue;
        }

        let key_value =
            registry_editor::open_or_create_key(key.hive, &key.path).with_context(|| {
                format!(
                    "не удалось открыть раздел {}\\{}",
                    key.hive.short(),
                    key.path
                )
            })?;

        for value in &key.values {
            let context = || {
                format!(
                    "не удалось записать значение {} в {}\\{}",
                    registry_editor::display_value_name(&value.name),
                    key.hive.short(),
                    key.path
                )
            };
            if matches!(value.data, ImportData::Delete) {
                if key_value.get_value(&value.name).is_ok() {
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

fn apply_value(key: &windows_registry::Key, value: &ImportValue) -> Result<()> {
    match &value.data {
        ImportData::Text { ty: REG_SZ, text } => key.set_string(&value.name, text)?,
        ImportData::Text {
            ty: REG_EXPAND_SZ,
            text,
        } => key.set_expand_string(&value.name, text)?,
        ImportData::Text { ty, .. } => bail!("неподдерживаемый строковый тип {ty}"),
        ImportData::MultiString(parts) => {
            let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
            key.set_multi_string(value.name.as_str(), &parts)?;
        }
        ImportData::Dword(number) => key.set_u32(&value.name, *number)?,
        ImportData::Qword(number) => key.set_u64(&value.name, *number)?,
        ImportData::Bytes { ty, bytes } => {
            key.set_bytes(&value.name, Type::from(*ty), bytes)?;
        }
        ImportData::Delete => {
            if key.get_value(&value.name).is_ok() {
                key.remove_value(&value.name)?;
            }
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::registry_editor::{EditorHive, REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD};
    use windows_registry::CURRENT_USER;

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
        let report = import_at(&preview, dir.path()).unwrap();

        assert_eq!(report.backups, 0);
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
        import_at(&preview, dir.path()).unwrap();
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
        let report = import_at(&preview, dir.path()).unwrap();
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
        import_at(&preview, dir.path()).unwrap();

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
    fn deletes_a_key_with_minus() {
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
        let report = import_at(&preview, dir.path()).unwrap();
        assert_eq!(report.deleted_keys, 1);
        assert!(CURRENT_USER.open(&key_path).is_err());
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
        import_at(&preview, dir.path()).unwrap();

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
        let report = import_at(&preview, dir.path()).unwrap();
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

        assert!(import_at(&preview, dir.path()).is_err());
    }

    #[test]
    fn parses_hex_continuations() {
        let line = "\"Value\"=hex:01,02,\\\r\n  03,04";
        let lines = logical_lines(line);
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
