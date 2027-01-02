//! Экспорт ключей реестра в текст `.reg` без внешней утилиты `reg.exe`.

use std::{collections::VecDeque, fmt::Write};

use anyhow::{Result, bail};
use windows::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, FILETIME},
    System::Registry::{
        HKEY, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, KEY_WRITE, REG_CREATE_KEY_DISPOSITION,
        REG_CREATED_NEW_KEY, REG_OPTION_OPEN_LINK, REG_SAM_FLAGS, RegCreateKeyExW, RegEnumKeyExW,
        RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW,
    },
};
use windows::core::{PCWSTR, PWSTR, w};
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

/// Explicit WOW flags on every relative open, including descendants. The
/// predefined hives HKCR/HKCC are aliases, not physical mutation targets;
/// callers must reject writes to those hives before opening.
fn key_access(view: ExportView, write: bool) -> REG_SAM_FLAGS {
    KEY_READ
        | if write { KEY_WRITE } else { REG_SAM_FLAGS(0) }
        | match view.concrete() {
            ExportView::Wow32 => KEY_WOW64_32KEY,
            ExportView::Wow64 => KEY_WOW64_64KEY,
            ExportView::Native => unreachable!(),
        }
}

/// Conservative Unicode ambiguity key, for rejection only. Windows exposes
/// multiple uppercase tables and they can disagree across APIs/versions;
/// Unicode expansion may also conflate truly distinct names (e.g. ß/SS).
/// Never use this key to grant access, rewrite a name, or select a target.
pub(crate) fn conservative_name(name: &str) -> String {
    name.to_lowercase().to_uppercase()
}

pub(crate) fn check_value_name(name: &str) -> Result<()> {
    if name.contains('\0')
        || conservative_name(name) == "SYMBOLICLINKVALUE"
        || name.encode_utf16().count() > 16_383
    {
        bail!(crate::i18n::tr(
            "Недопустимое или зарезервированное имя значения реестра.",
            "Invalid or reserved registry value name."
        ));
    }
    Ok(())
}

fn checked_component(name: &str) -> Result<Vec<u16>> {
    if name.is_empty()
        || name.contains(['\\', '\0', '\r', '\n'])
        || matches!(name, "." | "..")
        || name.encode_utf16().count() > 255
    {
        bail!(crate::i18n::tr(
            "Недопустимый компонент пути реестра.",
            "Invalid registry path component."
        ));
    }
    Ok(crate::win::wide(name))
}

/// Validate the complete relative path without opening any registry handle.
/// An absent ancestor must not hide an invalid suffix until creation.
pub(crate) fn check_key_path(path: &str) -> Result<()> {
    if !path.is_empty() {
        for component in path.split('\\') {
            checked_component(component)?;
        }
    }
    Ok(())
}

/// A registry link has the reserved SymbolicLinkValue value. Query only its
/// metadata, never follow or read its destination. Refuse all ambiguity,
/// including a regular key using the reserved name. An open handle remains
/// bound to the opened key; later steps must use this handle, not a path.
fn reject_link(key: &Key) -> Result<()> {
    let mut len = 0;
    let status = unsafe {
        RegQueryValueExW(
            HKEY(key.as_raw()),
            w!("SymbolicLinkValue"),
            None,
            None,
            None,
            Some(&mut len),
        )
    };
    if status != ERROR_FILE_NOT_FOUND {
        bail!(crate::i18n::tr(
            "Символическая ссылка реестра или неопределённый тип раздела; операция недоступна.",
            "Registry link or uncertain key type; operation unavailable."
        ));
    }
    Ok(())
}

fn open_component(parent: &Key, name: &str, view: ExportView, write: bool) -> Result<Option<Key>> {
    // The empty string is allowed only for a predefined physical root.
    let name = if name.is_empty() {
        vec![0]
    } else {
        checked_component(name)?
    };
    let mut raw = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY(parent.as_raw()),
            PCWSTR(name.as_ptr()),
            Some(REG_OPTION_OPEN_LINK.0),
            key_access(view, write),
            &mut raw,
        )
    };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        bail!("RegOpenKeyExW: {}", status.0);
    }
    let key = unsafe { Key::from_raw(raw.0) };
    reject_link(&key)?;
    Ok(Some(key))
}

fn create_component(
    parent: &Key,
    name: &str,
    view: ExportView,
    write: bool,
    require_new: bool,
) -> Result<Key> {
    let name = checked_component(name)?;
    let mut raw = HKEY::default();
    let mut disposition = REG_CREATE_KEY_DISPOSITION::default();
    // MS-RRP BaseRegCreateKey defines OPEN_LINK: if the component appeared
    // concurrently and is a link, return the link itself, not its target.
    // If the local provider rejects the flag, fail closed; never retry with 0.
    let status = unsafe {
        RegCreateKeyExW(
            HKEY(parent.as_raw()),
            PCWSTR(name.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_OPEN_LINK,
            key_access(view, write),
            None,
            &mut raw,
            Some(&mut disposition),
        )
    };
    if status != ERROR_SUCCESS {
        bail!("RegCreateKeyExW (OPEN_LINK): {}", status.0);
    }
    let key = unsafe { Key::from_raw(raw.0) };
    reject_link(&key)?;
    if require_new && disposition != REG_CREATED_NEW_KEY {
        bail!(crate::i18n::tr(
            "Раздел уже существует.",
            "The key already exists."
        ));
    }
    Ok(key)
}

/// Walk one component at a time relative to the preceding handle. Applying
/// OPEN_LINK only to a full pathname would leave ancestor links traversable.
pub(crate) fn open_checked(
    root: &Key,
    path: &str,
    view: ExportView,
    write: bool,
    create: bool,
) -> Result<Option<Key>> {
    open_checked_before_create(root, path, view, write, create, &|| Ok(()))
}

/// A single .reg path can create several ancestor keys. Each individual
/// create, not just the first path in a batch, must still be authorized.
pub(crate) fn open_checked_before_create(
    root: &Key,
    path: &str,
    view: ExportView,
    write: bool,
    create: bool,
    recheck: &dyn Fn() -> Result<()>,
) -> Result<Option<Key>> {
    check_key_path(path)?;
    if path.is_empty() {
        return open_component(root, "", view, write);
    }
    let mut current: Option<Key> = None;
    let mut parts = path.split('\\').peekable();
    while let Some(part) = parts.next() {
        checked_component(part)?;
        let parent = current.as_ref().unwrap_or(root);
        let write_here = write && (create || parts.peek().is_none());
        let next = match open_component(parent, part, view, write_here)? {
            Some(key) => key,
            None if create => {
                recheck()?;
                create_component(parent, part, view, write_here, false)?
            }
            None => return Ok(None),
        };
        current = Some(next);
    }
    Ok(current)
}

pub(crate) fn create_checked_child(parent: &Key, name: &str, view: ExportView) -> Result<()> {
    create_component(parent, name, view, true, true)?;
    Ok(())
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
        let key = open_checked(root, &path, view, false, false)?
            .ok_or_else(|| anyhow::anyhow!("registry key not found"))?;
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
        check_value_name(&name)?;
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
    fn typed_backup_payloads_require_exact_widths_and_complete_terminators() {
        for (ty, width) in [(4, 4), (11, 8)] {
            assert!(validate_raw_value(ty, &vec![0; width]).is_ok());
            for wrong in [width - 1, width + 1] {
                assert!(validate_raw_value(ty, &vec![0; wrong]).is_err());
            }
        }
        for ty in [1, 2] {
            assert!(validate_raw_value(ty, &[0x41, 0, 0, 0]).is_ok());
            for bad in [&[][..], &[0x41, 0], &[0x41, 0, 0]] {
                assert!(validate_raw_value(ty, bad).is_err());
            }
        }
        // Empty MULTI_SZ can be a single NUL; a nonempty one needs two.
        for good in [&[0, 0][..], &[0, 0, 0, 0], &[0x41, 0, 0, 0, 0, 0]] {
            assert!(validate_raw_value(7, good).is_ok());
        }
        for bad in [&[][..], &[0x41, 0, 0, 0], &[0x41, 0, 0, 0, 0]] {
            assert!(validate_raw_value(7, bad).is_err());
        }
    }

    #[test]
    fn refuses_merged_hive_mutations_and_reserved_value_names() {
        use crate::core::registry_editor::{EditorHive, ensure_writable_hive};
        assert!(ensure_writable_hive(EditorHive::Hkcr).is_err());
        assert!(ensure_writable_hive(EditorHive::Hkcc).is_err());
        assert!(ensure_writable_hive(EditorHive::Hkcu).is_ok());
        assert!(check_value_name("sYmBoLiClInKvAlUe").is_err());
        assert!(check_value_name("ſymbolicLinkValue").is_err());
        assert!(check_value_name("Σ").is_ok());
        assert!(checked_component("x\\y").is_err());
        assert!(checked_component("x\0y").is_err());
    }

    /// The target and alias are both unique synthetic HKCU test data.
    /// No test accesses real Windows settings through the link.
    #[test]
    fn refuses_a_registry_link_at_the_leaf_or_ancestor() {
        use windows::Win32::{
            Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree},
            Security::{
                Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_QUERY,
                TOKEN_USER, TokenUser,
            },
            System::{
                Registry::{REG_LINK, REG_OPTION_CREATE_LINK, RegDeleteKeyExW, RegSetValueExW},
                Threading::{GetCurrentProcess, OpenProcessToken},
            },
        };

        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            r"Software\ChipCleanLinkTest-{}",
            crate::core::unique_stamp()
        );
        let parent = CURRENT_USER.create(&unique).unwrap();
        let target = parent.create("Target").unwrap();
        let child = target.create("Child").unwrap();
        child.set_string("Marker", "unchanged").unwrap();
        let mut token = HANDLE::default();
        let sid = unsafe {
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).unwrap();
            let mut size = 0;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
            assert!(size > 0);
            let mut data = vec![0_usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
            GetTokenInformation(
                token,
                TokenUser,
                Some(data.as_mut_ptr().cast()),
                size,
                &mut size,
            )
            .unwrap();
            let mut sid = PWSTR::null();
            ConvertSidToStringSidW((*data.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut sid)
                .unwrap();
            let text = sid.to_string().unwrap();
            let _ = LocalFree(Some(HLOCAL(sid.0.cast())));
            CloseHandle(token).unwrap();
            text
        };
        let nt_target = format!(r"\Registry\User\{sid}\{unique}\Target");
        let bytes: Vec<u8> = nt_target
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut raw = HKEY::default();
        assert_eq!(
            unsafe {
                RegCreateKeyExW(
                    HKEY(parent.as_raw()),
                    w!("Alias"),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_CREATE_LINK,
                    key_access(ExportView::Native, true),
                    None,
                    &mut raw,
                    None,
                )
            },
            ERROR_SUCCESS
        );
        let link = unsafe { Key::from_raw(raw.0) };
        assert_eq!(
            unsafe {
                RegSetValueExW(
                    HKEY(link.as_raw()),
                    w!("SymbolicLinkValue"),
                    None,
                    REG_LINK,
                    Some(&bytes),
                )
            },
            ERROR_SUCCESS
        );
        assert_eq!(
            parent
                .open(r"Alias\Child")
                .unwrap()
                .get_string("Marker")
                .unwrap(),
            "unchanged"
        );
        drop(link);

        for path in [format!(r"{unique}\Alias"), format!(r"{unique}\Alias\Child")] {
            assert!(open_checked(CURRENT_USER, &path, ExportView::Native, false, false).is_err());
            assert!(open_checked(CURRENT_USER, &path, ExportView::Native, true, false).is_err());
            assert!(open_checked(CURRENT_USER, &path, ExportView::Native, true, true).is_err());
        }
        // A direct create attempt simulates an alias appearing between an
        // absent open and RegCreateKeyExW. OPEN_LINK must reject it even if
        // the caller permits opening an existing *ordinary* key.
        assert!(create_component(&parent, "Alias", ExportView::Native, true, false).is_err());
        assert!(create_checked_child(&parent, "Alias", ExportView::Native).is_err());
        let new = format!(r"{unique}\Alias\Unexpected");
        assert!(open_checked(CURRENT_USER, &new, ExportView::Native, true, true).is_err());
        assert!(target.open("Unexpected").is_err());
        assert_eq!(child.get_string("Marker").unwrap(), "unchanged");

        // Cleanup is limited to the same unique test subtree, including the link.
        drop(child);
        drop(target);
        let _ = unsafe {
            RegDeleteKeyExW(
                HKEY(parent.as_raw()),
                w!("Alias"),
                if cfg!(target_pointer_width = "64") {
                    KEY_WOW64_64KEY.0
                } else {
                    KEY_WOW64_32KEY.0
                },
                None,
            )
        };
        drop(parent);
        let _ = CURRENT_USER.remove_tree(&unique);
    }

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
