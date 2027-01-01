//! Твики Windows: разрешено/запрещено, изменение значений реестра.
//!
//! Данные сгенерированы из Reg Organizer `tweaks.bkp.xml` (см. `tweaks_data.rs`).
//! Значения типизированы (Dword/Text/Absent) — разбор строк на лету не нужен.
//! Перед любым изменением значения сохраняется резервная копия в `.reg` формате
//! в `backups/tweaks/`, а сама операция пишется в журнал операций.

use std::{fs, path::PathBuf};

use anyhow::{Context, Result};
use chrono::Utc;
use serde_json::json;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows_registry::{CLASSES_ROOT, CURRENT_USER, Key, LOCAL_MACHINE, Type, USERS, Value};

use crate::config;
use crate::core::journal::Journal;

use super::tweaks_data::TWEAKS;

/// Корневой раздел реестра твика.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegRoot {
    LocalMachine,
    CurrentUser,
    ClassesRoot,
    #[allow(dead_code)]
    Users,
}

impl RegRoot {
    fn root(self) -> &'static Key {
        match self {
            Self::LocalMachine => LOCAL_MACHINE,
            Self::CurrentUser => CURRENT_USER,
            Self::ClassesRoot => CLASSES_ROOT,
            Self::Users => USERS,
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::LocalMachine => "HKLM",
            Self::CurrentUser => "HKCU",
            Self::ClassesRoot => "HKCR",
            Self::Users => "HKU",
        }
    }

    fn reg_name(self) -> &'static str {
        match self {
            Self::LocalMachine => "HKEY_LOCAL_MACHINE",
            Self::CurrentUser => "HKEY_CURRENT_USER",
            Self::ClassesRoot => "HKEY_CLASSES_ROOT",
            Self::Users => "HKEY_USERS",
        }
    }
}

/// Тип значения реестра твика.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    Dword,
    String,
}

/// Типизированное значение твика.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TweakValue {
    Dword(u32),
    Text(&'static str),
    Absent,
}

/// Значение, применяемое к реестру (может быть введено пользователем).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppliedValue {
    Dword(u32),
    Text(String),
    Absent,
}

impl AppliedValue {
    pub fn display(&self) -> String {
        match self {
            Self::Dword(number) => number.to_string(),
            Self::Text(text) => text.clone(),
            Self::Absent => String::new(),
        }
    }
}

fn to_applied(value: TweakValue) -> AppliedValue {
    match value {
        TweakValue::Dword(number) => AppliedValue::Dword(number),
        TweakValue::Text(text) => AppliedValue::Text(text.to_owned()),
        TweakValue::Absent => AppliedValue::Absent,
    }
}

/// Вид твика: фиксированные состояния On/Off или плавающее значение.
#[derive(Debug, Clone, Copy)]
pub enum TweakKind {
    Fixed {
        on_value: TweakValue,
        off_value: TweakValue,
        default_on: bool,
    },
    Floating {
        default_value: TweakValue,
        min: Option<u32>,
        max: Option<u32>,
        unit: &'static str,
    },
}

/// Метаданные одного твика.
#[derive(Debug, Clone, Copy)]
pub struct TweakInfo {
    pub id: &'static str,
    pub title: &'static str,
    pub root: RegRoot,
    pub key: &'static str,
    pub value: Option<&'static str>,
    pub value_type: ValueType,
    pub kind: TweakKind,
    pub need_logoff: bool,
    pub need_reboot: bool,
}

/// Все твики в каноническом порядке из сгенерированных данных.
pub fn all() -> &'static [TweakInfo] {
    TWEAKS
}

/// Полный путь к ключу для отображения.
pub fn full_path(info: &TweakInfo) -> String {
    format!("{}\\{}", info.root.short(), info.key)
}

fn missing(code: i32) -> bool {
    code == ERROR_FILE_NOT_FOUND.to_hresult().0 || code == ERROR_PATH_NOT_FOUND.to_hresult().0
}

/// The legacy catalogue is being replaced with individually verified, typed
/// Windows preferences. No legacy write, backup creation, reset or key creation
/// is allowed during the transition; existing recovery data is untouched.
pub fn legacy_edit_enabled() -> bool {
    false
}

pub fn legacy_disabled_reason() -> &'static str {
    crate::i18n::tr(
        "Старый каталог доступен только для просмотра до замены проверенными настройками Windows. Прежние изменения и резервные копии сохранены; массовый сброс не выполняется.",
        "The old catalogue is read-only until it is replaced by verified Windows preferences. Existing settings and backups are preserved; no bulk reset is performed.",
    )
}

fn require_legacy_edit() -> Result<()> {
    if !legacy_edit_enabled() {
        anyhow::bail!("{}", legacy_disabled_reason());
    }
    Ok(())
}

/// Read the actual registry value, including its exact type and bytes.
fn read_value(info: &TweakInfo) -> Result<Option<Value>> {
    let Some(key) = crate::core::registry_export::open_checked(
        info.root.root(),
        info.key,
        crate::core::registry_export::ExportView::Native,
        false,
        false,
    )?
    else {
        return Ok(None);
    };
    crate::core::registry_editor::checked_value(&key, info.value.unwrap_or(""))
}

fn read_from_key(key: &Key, name: &str) -> Result<Option<Value>> {
    match key.get_value(name) {
        Ok(value) => Ok(Some(value)),
        Err(err) if missing(err.code().0) => Ok(None),
        Err(err) => Err(err).context("не удалось прочитать значение твика"),
    }
}

fn require_unchanged(expected: Option<&Value>, current: Option<&Value>) -> Result<()> {
    if expected != current {
        anyhow::bail!(
            "Значение изменилось после создания резервной копии. Обновите список и подтвердите изменение заново."
        );
    }
    Ok(())
}

fn display_value(info: &TweakInfo, value: &Value) -> Option<String> {
    let bytes: &[u8] = value;
    match (info.value_type, value.ty()) {
        (ValueType::Dword, Type::U32) => {
            Some(u32::from_le_bytes(bytes.try_into().ok()?).to_string())
        }
        (ValueType::String, Type::String) if bytes.len().is_multiple_of(2) => {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            let text = units.strip_suffix(&[0]).unwrap_or(&units);
            String::from_utf16(text).ok()
        }
        _ => None,
    }
}

/// Read for display without conflating a mismatched type with missing data.
pub fn read_raw(info: &TweakInfo) -> Result<Option<String>> {
    Ok(read_value(info)?.as_ref().map(|value| {
        display_value(info, value).unwrap_or_else(|| {
            format!(
                "REG type {} ({} bytes)",
                u32::from(value.ty()),
                value.as_ref().len()
            )
        })
    }))
}

fn value_matches(raw: &str, expected: &TweakValue) -> bool {
    match expected {
        TweakValue::Dword(number) => raw == number.to_string().as_str(),
        TweakValue::Text(text) => raw == *text,
        TweakValue::Absent => raw.is_empty(),
    }
}

/// Для фиксированных твиков: включён ли он сейчас (None — значение не распознано).
pub fn current_enabled(info: &TweakInfo) -> Result<Option<bool>> {
    let TweakKind::Fixed {
        on_value,
        off_value,
        ..
    } = info.kind
    else {
        return Ok(None);
    };
    let actual = read_value(info)?;
    let matches = |expected: &TweakValue| match expected {
        TweakValue::Absent => actual.is_none(),
        _ => actual
            .as_ref()
            .and_then(|value| display_value(info, value))
            .is_some_and(|raw| value_matches(&raw, expected)),
    };
    if matches(&on_value) {
        return Ok(Some(true));
    }
    if matches(&off_value) {
        return Ok(Some(false));
    }
    Ok(None)
}

/// Результат применения твика.
#[derive(Debug)]
pub struct TweakApplyOutcome {
    pub requires_logoff: bool,
    pub requires_reboot: bool,
}

/// Применяет твик: включая/выключая его.
pub fn apply(info: &TweakInfo, enable: bool) -> Result<TweakApplyOutcome> {
    require_legacy_edit()?;
    let TweakKind::Fixed {
        on_value,
        off_value,
        ..
    } = info.kind
    else {
        return Ok(TweakApplyOutcome {
            requires_logoff: info.need_logoff,
            requires_reboot: info.need_reboot,
        });
    };

    let previous_raw = read_value(info)?;
    backup_reg(info, previous_raw.as_ref())?;
    let previous = previous_raw
        .as_ref()
        .and_then(|value| display_value(info, value));

    let target = if enable { on_value } else { off_value };
    let target = to_applied(target);
    write_target(info, &target, previous_raw.as_ref())?;

    record_journal(info, "tweak_applied", previous.as_deref(), Some(&target))?;

    Ok(TweakApplyOutcome {
        requires_logoff: info.need_logoff,
        requires_reboot: info.need_reboot,
    })
}

/// Восстанавливает значение твика по умолчанию.
pub fn reset(info: &TweakInfo) -> Result<TweakApplyOutcome> {
    require_legacy_edit()?;
    let previous_raw = read_value(info)?;
    backup_reg(info, previous_raw.as_ref())?;
    let previous = previous_raw
        .as_ref()
        .and_then(|value| display_value(info, value));

    let target = match info.kind {
        TweakKind::Fixed {
            on_value,
            off_value,
            default_on,
        } => {
            if default_on {
                on_value
            } else {
                off_value
            }
        }
        TweakKind::Floating { default_value, .. } => default_value,
    };
    let target = to_applied(target);
    write_target(info, &target, previous_raw.as_ref())?;

    record_journal(info, "tweak_reset", previous.as_deref(), Some(&target))?;

    Ok(TweakApplyOutcome {
        requires_logoff: info.need_logoff,
        requires_reboot: info.need_reboot,
    })
}

/// Применяет произвольное значение к плавающему твику (с проверкой диапазона).
pub fn apply_value(info: &TweakInfo, value: &str) -> Result<TweakApplyOutcome> {
    require_legacy_edit()?;
    let value = value.trim();
    if value.is_empty() {
        anyhow::bail!("значение не может быть пустым");
    }

    let target = match info.value_type {
        ValueType::Dword => {
            let number = parse_dword(value)
                .with_context(|| format!("неверное DWORD-значение `{value}` для {}", info.title))?;
            if let TweakKind::Floating { min, max, .. } = info.kind {
                if let Some(lower) = min
                    && number < lower
                {
                    anyhow::bail!("значение {number} меньше допустимого минимума {lower}");
                }
                if let Some(upper) = max
                    && number > upper
                {
                    anyhow::bail!("значение {number} больше допустимого максимума {upper}");
                }
            }
            AppliedValue::Dword(number)
        }
        ValueType::String => AppliedValue::Text(value.to_owned()),
    };

    let previous_raw = read_value(info)?;
    backup_reg(info, previous_raw.as_ref())?;
    let previous = previous_raw
        .as_ref()
        .and_then(|value| display_value(info, value));
    write_target(info, &target, previous_raw.as_ref())?;
    record_journal(
        info,
        "tweak_value_applied",
        previous.as_deref(),
        Some(&target),
    )?;

    Ok(TweakApplyOutcome {
        requires_logoff: info.need_logoff,
        requires_reboot: info.need_reboot,
    })
}

fn write_target(info: &TweakInfo, target: &AppliedValue, expected: Option<&Value>) -> Result<()> {
    require_legacy_edit()?;
    let remove = matches!(target, AppliedValue::Absent)
        || matches!(target, AppliedValue::Text(text) if text.is_empty());
    let root = info.root.root();
    let key = match root.options().read().write().open(info.key) {
        Ok(key) => key,
        Err(err) if missing(err.code().0) => {
            require_unchanged(expected, None)?;
            if remove {
                return Ok(());
            }
            root.create(info.key)
                .with_context(|| format!("не удалось создать ключ реестра {}", full_path(info)))?
        }
        Err(err) => return Err(err).context("не удалось открыть значение для изменения"),
    };
    let name = info.value.unwrap_or("");
    // Read through the very handle used for the write. This catches changes
    // during backup creation. Registry APIs don't offer an atomic value CAS;
    // a concurrent writer can still race after this final observation.
    let actual = read_from_key(&key, name)?;
    require_unchanged(expected, actual.as_ref())?;
    if remove {
        if actual.is_none() {
            return Ok(());
        }
        return key
            .remove_value(name)
            .context("не удалось удалить значение твика");
    }
    match target {
        AppliedValue::Dword(number) => {
            key.set_u32(name, *number)
                .with_context(|| format!("не удалось записать значение для {}", info.title))?;
        }
        AppliedValue::Text(text) => {
            key.set_string(name, text)
                .with_context(|| format!("не удалось записать значение для {}", info.title))?;
        }
        AppliedValue::Absent => unreachable!("removal handled before setting a value"),
    }
    Ok(())
}

fn parse_dword(value: &str) -> Result<u32> {
    let value = value.trim();
    if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        return u32::from_str_radix(hex, 16).context("неверное шестнадцатеричное DWORD-значение");
    }
    value.parse::<u32>().context("неверное DWORD-значение")
}

fn record_journal(
    info: &TweakInfo,
    event: &str,
    previous: Option<&str>,
    applied: Option<&AppliedValue>,
) -> Result<()> {
    let mut journal = Journal::open()?;
    journal.record(json!({
        "ts": Utc::now().to_rfc3339(),
        "event": event,
        "tweak_id": info.id,
        "tweak_title": info.title,
        "path": full_path(info),
        "value": info.value,
        "previous": previous,
        "applied": applied.map(AppliedValue::display),
    }))?;
    journal.flush()
}

/// Restore exact prior type/bytes, including unexpected types and default values.
fn backup_text(info: &TweakInfo, previous: Option<(u32, &[u8])>) -> String {
    let mut text = format!(
        "Windows Registry Editor Version 5.00\r\n; ChipClean-RegistryView: {}\r\n\r\n[{}\\{}]\r\n",
        if cfg!(target_pointer_width = "64") {
            "wow64"
        } else {
            "wow32"
        },
        info.root.reg_name(),
        info.key
    );
    let name = info.value.unwrap_or("");
    let name = if name.is_empty() {
        "@".to_owned()
    } else {
        format!("\"{}\"", escape_reg_name(name))
    };
    if let Some((ty, bytes)) = previous {
        let bytes = bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(",");
        text.push_str(&format!("{name}=hex({ty:x}):{bytes}\r\n"));
    } else {
        text.push_str(&format!("{name}=-\r\n"));
    }
    text
}

fn validate_backup_type(ty: u32, bytes: &[u8]) -> Result<()> {
    // Refuse to overwrite malformed values that the restore path may reject.
    let valid = match ty {
        1 | 2 => bytes.len().is_multiple_of(2) && bytes.ends_with(&[0, 0]),
        7 => bytes.len().is_multiple_of(2) && (bytes == [0, 0] || bytes.ends_with(&[0, 0, 0, 0])),
        4 | 5 => bytes.len() == 4,
        11 => bytes.len() == 8,
        _ => true,
    };
    if !valid {
        anyhow::bail!(
            "Исходное значение имеет некорректный формат; безопасное восстановление не гарантировано, изменение отменено."
        );
    }
    Ok(())
}

fn backup_reg(info: &TweakInfo, previous: Option<&Value>) -> Result<PathBuf> {
    if let Some(value) = previous {
        validate_backup_type(u32::from(value.ty()), value.as_ref())?;
    }
    let dir = config::backups_dir().join("tweaks");
    fs::create_dir_all(&dir).with_context(|| format!("не удалось создать {}", dir.display()))?;
    let id = info.id.trim_matches(|c| c == '{' || c == '}');
    let stamp = Utc::now().format("%Y%m%d-%H%M%S-%9f");
    let path = dir.join(format!("{id}-{stamp}.reg"));
    let text = backup_text(
        info,
        previous.map(|value| (u32::from(value.ty()), value.as_ref())),
    );
    let encoded = super::registry_export::encode_reg_file(&text);
    if encoded.len() > 64 * 1024 * 1024 {
        anyhow::bail!("резервная копия слишком велика");
    }
    if path.exists() {
        anyhow::bail!("резервная копия уже существует");
    }
    super::fs_atomic::write_bytes_atomic(&path, &encoded)
        .context("не удалось полностью записать резервную копию")?;
    Ok(path)
}

fn escape_reg_name(name: &str) -> String {
    name.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_has_unique_ids() {
        let mut ids: Vec<_> = all().iter().map(|tweak| tweak.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), all().len(), "дубликаты ID твиков");
    }

    #[test]
    fn data_keys_have_no_root_prefix() {
        for tweak in all() {
            assert!(
                !tweak.key.starts_with("HKEY_"),
                "ключ содержит префикс корня: {}",
                tweak.key
            );
        }
    }

    #[test]
    fn values_are_consistent_with_types() {
        for tweak in all() {
            let values: [TweakValue; 2] = match tweak.kind {
                TweakKind::Fixed {
                    on_value,
                    off_value,
                    ..
                } => [on_value, off_value],
                TweakKind::Floating { default_value, .. } => [default_value, TweakValue::Absent],
            };
            for value in values {
                match (tweak.value_type, value) {
                    (ValueType::Dword, TweakValue::Dword(_)) => {}
                    (ValueType::String, TweakValue::Text(_)) => {}
                    (ValueType::String, TweakValue::Absent) => {}
                    (ValueType::Dword, TweakValue::Absent) => {}
                    other => panic!("несовместимые тип/значение: {other:?}"),
                }
            }
        }
    }

    #[test]
    fn backup_preserves_actual_type_and_default_name() {
        let mut info = all()[0];
        info.value = None;
        let bytes = [0x01, 0x00, 0x3f, 0x02, 0x00];
        let backup = backup_text(&info, Some((2, &bytes)));
        assert!(backup.contains("@=hex(2):01,00,3f,02,00"));
        assert!(backup_text(&info, None).contains("@=-"));
        info.value = Some("Test");
        assert!(backup_text(&info, Some((3, &[0xff, 0x00]))).contains("\"Test\"=hex(3):ff,00"));
        assert!(!missing(
            windows::Win32::Foundation::ERROR_ACCESS_DENIED
                .to_hresult()
                .0
        ));
    }

    #[test]
    fn malformed_prior_values_fail_before_mutation() {
        assert!(validate_backup_type(1, &[0x41, 0, 0, 0]).is_ok());
        assert!(validate_backup_type(1, &[0x41, 0]).is_err());
        assert!(validate_backup_type(7, &[0, 0]).is_ok());
        assert!(validate_backup_type(7, &[0x41, 0, 0, 0]).is_err());
        assert!(validate_backup_type(4, &[0, 0, 0]).is_err());
        assert!(validate_backup_type(11, &[0; 8]).is_ok());
        assert!(validate_backup_type(3, &[0xff, 0x00]).is_ok());
    }

    #[test]
    fn prewrite_check_refuses_changed_type_bytes_or_absence() {
        let first = Value::from(1u32);
        let other = Value::from(2u32);
        let mut changed_type = first.clone();
        changed_type.set_ty(Type::from(3));
        assert!(require_unchanged(Some(&first), Some(&first)).is_ok());
        assert!(require_unchanged(None, None).is_ok());
        assert!(require_unchanged(Some(&first), Some(&other)).is_err());
        assert!(require_unchanged(Some(&first), Some(&changed_type)).is_err());
        assert!(require_unchanged(None, Some(&first)).is_err());
        assert!(require_unchanged(Some(&first), None).is_err());
    }

    #[test]
    fn parse_dword_variants() {
        assert_eq!(parse_dword("1").unwrap(), 1);
        assert_eq!(parse_dword("0x00000001").unwrap(), 1);
        assert_eq!(parse_dword("65535").unwrap(), 65535);
        assert!(parse_dword("abc").is_err());
    }

    #[test]
    fn value_matches_compares_canonical_forms() {
        assert!(value_matches("1", &TweakValue::Dword(1)));
        assert!(!value_matches("2", &TweakValue::Dword(1)));
        assert!(value_matches("hello", &TweakValue::Text("hello")));
        assert!(value_matches("", &TweakValue::Absent));
    }
    #[test]
    fn legacy_mutators_are_disabled_before_reading_or_writing_windows() {
        let entry = &all()[0];
        assert!(!legacy_edit_enabled());
        assert!(apply(entry, true).is_err());
        assert!(reset(entry).is_err());
        assert!(apply_value(entry, "123").is_err());
        assert!(write_target(entry, &AppliedValue::Absent, None).is_err());
    }
}
