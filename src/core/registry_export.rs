//! Экспорт ключей реестра в текст `.reg` без внешней утилиты `reg.exe`.

use std::{collections::VecDeque, fmt::Write};

use anyhow::{Result, bail};
use windows::Win32::{
    Foundation::{ERROR_SUCCESS, FILETIME},
    System::Registry::{HKEY, RegEnumKeyExW, RegEnumValueW, RegQueryInfoKeyW},
};
use windows::core::PWSTR;
use windows_registry::{Key, Type, Value};

const MAX_EXPORT_TEXT_BYTES: usize = 60 * 1024 * 1024;
const MAX_EXPORT_KEYS: usize = 200_000;
const MAX_EXPORT_VALUES: usize = 500_000;
const MAX_VALUE_NAME_UNITS: u32 = 16_383;
const MAX_KEY_NAME_UNITS: u32 = 255;

pub fn encode_reg_file(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2 + text.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportView {
    Native,
    Wow32,
    Wow64,
}

impl ExportView {
    pub fn concrete(self) -> Self {
        match self {
            Self::Native if cfg!(target_pointer_width = "64") => Self::Wow64,
            Self::Native => Self::Wow32,
            explicit => explicit,
        }
    }

    pub fn provenance(self) -> &'static str {
        match self.concrete() {
            Self::Wow32 => "wow32",
            Self::Wow64 => "wow64",
            Self::Native => unreachable!(),
        }
    }
}

pub const VIEW_PREFIX: &str = "; ChipClean-RegistryView: ";

pub fn registry_view_header(view: ExportView) -> String {
    format!("{VIEW_PREFIX}{}\r\n", view.provenance())
}

/// Exact typed registry bytes, read from a single checked enumeration.
#[derive(Debug, Clone)]
pub(crate) struct CapturedKey {
    pub path: String,
    pub values: Vec<(String, Value)>,
}

pub fn export_key_text(
    root: &Key,
    hive_name: &str,
    key_path: &str,
    recurse: bool,
) -> Result<String> {
    export_key_text_view(root, hive_name, key_path, recurse, ExportView::Native)
}

pub fn export_key_text_view(
    root: &Key,
    hive_name: &str,
    key_path: &str,
    recurse: bool,
    view: ExportView,
) -> Result<String> {
    let keys = capture_keys_view(root, key_path, recurse, view)?;
    render_captured_keys(hive_name, &keys, view)
}

pub(crate) fn render_captured_keys(
    hive_name: &str,
    keys: &[CapturedKey],
    view: ExportView,
) -> Result<String> {
    let mut out = String::from("Windows Registry Editor Version 5.00\r\n");
    out.push_str(&registry_view_header(view));
    out.push_str("\r\n");
    for key in keys {
        if key.path.is_empty() {
            writeln!(out, "[{hive_name}]\r")?;
        } else {
            if key.path.contains(['\0', '\r', '\n', ']']) {
                bail!("имя раздела нельзя безопасно представить в формате .reg");
            }
            writeln!(out, "[{hive_name}\\{}]\r", key.path)?;
        }
        check_output_limit(&out)?;
        for (name, value) in &key.values {
            append_value(&mut out, name, value)?;
            check_output_limit(&out)?;
        }
    }
    Ok(out)
}

/// Safety copy of only the values about to change. Missing values are
/// represented by an explicit value deletion, not by an empty parent key.
pub(crate) fn render_value_inverse(
    hive_name: &str,
    path: &str,
    values: &[(String, Option<Value>)],
    view: ExportView,
) -> Result<String> {
    let capture = CapturedKey {
        path: path.to_owned(),
        values: values
            .iter()
            .filter_map(|(name, value)| value.clone().map(|value| (name.clone(), value)))
            .collect(),
    };
    let mut out = render_captured_keys(hive_name, &[capture], view)?;
    for (name, value) in values {
        if value.is_none() {
            if name.contains(['\0', '\r', '\n']) {
                bail!("имя значения нельзя безопасно представить в формате .reg");
            }
            if name.is_empty() {
                out.push_str("@=-\r\n");
            } else {
                writeln!(out, "\"{}\"=-\r", escape(name))?;
            }
            check_output_limit(&out)?;
        }
    }
    Ok(out)
}

fn check_output_limit(out: &str) -> Result<()> {
    if out.len() > MAX_EXPORT_TEXT_BYTES {
        bail!(
            "резервная копия превышает {} МБ; операция отменена",
            MAX_EXPORT_TEXT_BYTES / 1024 / 1024
        );
    }
    Ok(())
}

pub(crate) fn capture_keys_view(
    root: &Key,
    key_path: &str,
    recurse: bool,
    view: ExportView,
) -> Result<Vec<CapturedKey>> {
    let mut queue = VecDeque::from([key_path.to_owned()]);
    let mut captured = Vec::new();
    let mut bytes = 0_usize;
    let mut value_count = 0_usize;
    while let Some(path) = queue.pop_front() {
        if captured.len() >= MAX_EXPORT_KEYS {
            bail!("резервная копия содержит слишком много разделов");
        }
        let mut options = root.options();
        options.read();
        match view.concrete() {
            ExportView::Wow32 => {
                options.wow64_32();
            }
            ExportView::Wow64 => {
                options.wow64_64();
            }
            ExportView::Native => unreachable!(),
        }
        let key = options.open(&path)?;
        let (values, children) = strict_contents(&key, recurse)?;
        value_count = value_count.saturating_add(values.len());
        bytes = bytes.saturating_add(path.len());
        for (name, value) in &values {
            bytes = bytes.saturating_add(name.len()).saturating_add(value.len());
        }
        if value_count > MAX_EXPORT_VALUES || bytes > MAX_EXPORT_TEXT_BYTES {
            bail!("резервная копия превышает лимит данных; операция отменена");
        }
        for child in children {
            if captured.len().saturating_add(queue.len()).saturating_add(1) >= MAX_EXPORT_KEYS {
                bail!("резервная копия содержит слишком много разделов");
            }
            queue.push_back(if path.is_empty() {
                child
            } else {
                format!("{path}\\{child}")
            });
        }
        captured.push(CapturedKey { path, values });
    }
    captured.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(captured)
}

#[derive(Debug, PartialEq, Eq)]
struct KeyInfo {
    subkeys: u32,
    max_subkey: u32,
    values: u32,
    max_value_name: u32,
    max_value_bytes: u32,
    last_write: (u32, u32),
}

fn info(key: &Key) -> Result<KeyInfo> {
    let mut subkeys = 0;
    let mut max_subkey = 0;
    let mut values = 0;
    let mut max_value_name = 0;
    let mut max_value_bytes = 0;
    let mut time = FILETIME::default();
    let result = unsafe {
        RegQueryInfoKeyW(
            HKEY(key.as_raw()),
            None,
            None,
            None,
            Some(&mut subkeys),
            Some(&mut max_subkey),
            None,
            Some(&mut values),
            Some(&mut max_value_name),
            Some(&mut max_value_bytes),
            None,
            Some(&mut time),
        )
    };
    if result != ERROR_SUCCESS {
        bail!("RegQueryInfoKeyW: {}", result.0);
    }
    Ok(KeyInfo {
        subkeys,
        max_subkey,
        values,
        max_value_name,
        max_value_bytes,
        last_write: (time.dwHighDateTime, time.dwLowDateTime),
    })
}

/// The windows-registry 0.100/0.101 iterators stop on enum failures. That
/// behaviour is unsuitable for a safety backup: no omission may masquerade
/// as successful capture. Check each Win32 status and fail on concurrent
/// changes rather than saving a truncated enumeration.
type StrictContents = (Vec<(String, Value)>, Vec<String>);

pub(crate) fn strict_contents(key: &Key, recurse: bool) -> Result<StrictContents> {
    let before = info(key)?;
    if before.max_subkey > MAX_KEY_NAME_UNITS
        || before.max_value_name > MAX_VALUE_NAME_UNITS
        || before.max_value_bytes as usize > MAX_EXPORT_TEXT_BYTES
        || before.subkeys as usize > MAX_EXPORT_KEYS
        || before.values as usize > MAX_EXPORT_VALUES
    {
        bail!("раздел превышает допустимый размер резервного копирования");
    }
    let hkey = HKEY(key.as_raw());
    let mut values = Vec::new();
    let mut name = vec![0_u16; before.max_value_name as usize + 1];
    let mut data = vec![0_u8; (before.max_value_bytes as usize).max(1)];
    let mut bytes = 0_usize;

    for index in 0..before.values {
        let mut name_len = name.len() as u32;
        let mut data_len = data.len() as u32;
        let mut ty = 0_u32;
        let status = unsafe {
            RegEnumValueW(
                hkey,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut ty),
                Some(data.as_mut_ptr()),
                Some(&mut data_len),
            )
        };
        if status != ERROR_SUCCESS {
            bail!("RegEnumValueW: {} (раздел мог измениться)", status.0);
        }
        let name = String::from_utf16(&name[..name_len as usize])?;
        let data = &data[..data_len as usize];
        if name.contains(['\0', '\r', '\n']) {
            bail!("имя значения нельзя безопасно представить в формате .reg");
        }
        bytes = bytes.saturating_add(name.len()).saturating_add(data.len());
        if bytes > MAX_EXPORT_TEXT_BYTES {
            bail!("раздел превышает лимит данных");
        }
        let mut value = Value::from(data);
        value.set_ty(Type::from(ty));
        values.push((name, value));
    }

    let mut children = Vec::new();
    if recurse {
        let mut name = vec![0_u16; before.max_subkey as usize + 1];
        for index in 0..before.subkeys {
            let mut len = name.len() as u32;
            let status = unsafe {
                RegEnumKeyExW(
                    hkey,
                    index,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if status != ERROR_SUCCESS {
                bail!("RegEnumKeyExW: {} (раздел мог измениться)", status.0);
            }
            children.push(String::from_utf16(&name[..len as usize])?);
        }
    }
    if before != info(key)? {
        bail!("раздел изменился при резервном копировании");
    }
    values.sort_by(|left, right| left.0.cmp(&right.0));
    children.sort();
    if values.windows(2).any(|pair| pair[0].0 == pair[1].0)
        || children.windows(2).any(|pair| pair[0] == pair[1])
    {
        bail!("обнаружены дубликаты при перечислении раздела");
    }
    Ok((values, children))
}

/// A malformed standard type cannot be promised a lossless Win32 restore.
/// Reject it before mutation rather than normalizing or silently losing bytes.
pub(crate) fn validate_raw_value(ty: u32, bytes: &[u8]) -> Result<()> {
    let valid = match ty {
        1 | 2 => bytes.len() >= 2 && bytes.len().is_multiple_of(2) && bytes.ends_with(&[0, 0]),
        4 => bytes.len() == 4,
        7 => bytes.len().is_multiple_of(2) && (bytes == [0, 0] || bytes.ends_with(&[0, 0, 0, 0])),
        11 => bytes.len() == 8,
        _ => true,
    };
    if !valid {
        bail!("некорректная длина или терминатор значения типа {ty}; безопасный импорт невозможен");
    }
    Ok(())
}

fn append_value(out: &mut String, name: &str, value: &Value) -> Result<()> {
    if name.contains(['\0', '\r', '\n']) {
        bail!("имя значения нельзя безопасно представить в формате .reg");
    }
    let key = if name.is_empty() {
        "@".to_owned()
    } else {
        format!("\"{}\"", escape(name))
    };
    let bytes: &[u8] = value;
    let ty = u32::from(value.ty());
    validate_raw_value(ty, bytes)?;
    if out
        .len()
        .saturating_add(key.len())
        .saturating_add(bytes.len().saturating_mul(3))
        .saturating_add(32)
        > MAX_EXPORT_TEXT_BYTES
    {
        bail!("резервная копия превышает лимит");
    }

    match ty {
        4 => writeln!(
            out,
            "{key}=dword:{:08x}\r",
            u32::from_le_bytes(bytes.try_into().unwrap())
        )?,
        1 => {
            // Keep the familiar quoted .reg form only when it represents
            // exactly the same raw UTF-16 bytes. Otherwise use hex(1).
            let wide = value.as_wide();
            if let Ok(text) = String::from_utf16(&wide[..wide.len() - 1])
                && !text.contains(['\0', '\r', '\n'])
            {
                writeln!(out, "{key}=\"{}\"\r", escape(&text))?;
            } else {
                write!(out, "{key}=hex(1):")?;
                append_hex(out, bytes)?;
            }
        }
        3 => {
            write!(out, "{key}=hex:")?;
            append_hex(out, bytes)?;
        }
        _ => {
            write!(out, "{key}=hex({ty:x}):")?;
            append_hex(out, bytes)?;
        }
    }
    Ok(())
}

fn append_hex(out: &mut String, bytes: &[u8]) -> Result<()> {
    for (index, byte) in bytes.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        write!(out, "{byte:02x}")?;
    }
    out.push_str("\r\n");
    Ok(())
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_registry::CURRENT_USER;

    #[test]
    fn export_keeps_unknown_types_and_exact_bytes() {
        for ty in [0_u32, 5, 6, 8, 9, 10, 23] {
            let mut value = Value::from(&[0x12_u8, 0x34, 0x00, 0x56][..]);
            value.set_ty(Type::from(ty));
            let mut text = String::new();
            append_value(&mut text, "Raw", &value).unwrap();
            assert_eq!(text, format!("\"Raw\"=hex({ty:x}):12,34,00,56\r\n"));
        }
    }

    #[test]
    fn refuses_malformed_known_types_in_backup() {
        assert!(validate_raw_value(4, &[1, 2, 3]).is_err());
        assert!(validate_raw_value(11, &[0; 9]).is_err());
        assert!(validate_raw_value(1, &[0x41, 0]).is_err());
        assert!(validate_raw_value(7, &[0, 0]).is_ok());
    }

    #[test]
    fn encodes_exports_as_utf16_with_bom() {
        let bytes = encode_reg_file("abc");
        assert_eq!(&bytes[..2], &[0xFF, 0xFE]);
        assert_eq!(&bytes[2..], &[b'a', 0, b'b', 0, b'c', 0]);
    }

    #[test]
    fn export_fails_for_a_missing_key() {
        let path = r"Software\ChipCleanMissingExportKey";
        assert!(export_key_text(CURRENT_USER, "HKEY_CURRENT_USER", path, false).is_err());
    }

    #[test]
    fn export_includes_header_and_default_value() {
        let path = r"Software\ChipClean\ExportTest\Sub";
        let _ = CURRENT_USER.remove_tree(r"Software\ChipClean\ExportTest");
        let key = CURRENT_USER.create(path).unwrap();
        key.set_string("", "default-value").unwrap();
        key.set_u32("Dword", 42).unwrap();

        let text = export_key_text(CURRENT_USER, "HKEY_CURRENT_USER", path, false).unwrap();
        assert!(text.starts_with("Windows Registry Editor Version 5.00"));
        assert!(text.contains("[HKEY_CURRENT_USER\\"));
        assert!(
            text.contains("@=\"default-value\""),
            "в тексте нет default-значения:\n{text}"
        );
        assert!(text.contains("\"Dword\"=dword:0000002a"));

        let _ = CURRENT_USER.remove_tree(r"Software\ChipClean\ExportTest");
    }
}
