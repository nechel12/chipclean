//! Экспорт ключей реестра в текст `.reg` без внешней утилиты `reg.exe`.

use anyhow::Result;
use windows_registry::{Key, Type, Value};

/// Refuse to delete a key if its UTF-16 backup would not fit the importer's
/// limit. A backup that cannot be restored is worse than a refused operation.
const MAX_EXPORT_TEXT_BYTES: usize = 60 * 1024 * 1024;
const MAX_EXPORT_KEYS: usize = 200_000;

/// `.reg` exports are written as UTF-16LE with a BOM, exactly like regedit.
/// Writing UTF-8 without a BOM made non-ASCII values decode as ANSI on import.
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

/// Экспортирует ключ в формат `.reg`. Пустой путь — корень куста.
/// При `recurse == false` в файл попадают только значения самого ключа:
/// этого достаточно для отката изменения одного значения и это не создаёт
/// гигантских копий целых поддеревьев.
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
    let mut out = String::from("Windows Registry Editor Version 5.00\r\n\r\n");
    let view_root = open_with_view(root, "", view)?;
    if key_path.trim().is_empty() {
        out.push_str(&format!("[{}]\r\n", hive_name));
        let values = view_root
            .values()
            .map_err(|err| anyhow::anyhow!("не удалось перечислить значения {hive_name}: {err}"))?;
        for (name, value) in values {
            append_value(&mut out, &name, &value);
            if out.len() > MAX_EXPORT_TEXT_BYTES {
                anyhow::bail!(
                    "резервная копия {} превышает {} МБ; операция отменена",
                    hive_name,
                    MAX_EXPORT_TEXT_BYTES / 1024 / 1024
                );
            }
        }
        if recurse {
            let subkeys = view_root.keys().map_err(|err| {
                anyhow::anyhow!("не удалось перечислить подразделы {hive_name}: {err}")
            })?;
            let mut keys = 1_usize;
            for sub in subkeys {
                export_tree(root, hive_name, &sub, &mut out, true, &mut keys, view)?;
            }
        }
    } else {
        let mut keys = 0_usize;
        export_tree(
            root, hive_name, key_path, &mut out, recurse, &mut keys, view,
        )?;
    }
    if out.len() > MAX_EXPORT_TEXT_BYTES {
        anyhow::bail!(
            "резервная копия {} превышает {} МБ; операция отменена, чтобы не оставить невосстановимый бэкап",
            hive_name,
            MAX_EXPORT_TEXT_BYTES / 1024 / 1024
        );
    }
    Ok(out)
}

fn open_with_view(root: &Key, path: &str, view: ExportView) -> Result<Key> {
    let mut options = root.options();
    options.read();
    match view {
        ExportView::Native => {}
        ExportView::Wow32 => {
            options.wow64_32();
        }
        ExportView::Wow64 => {
            options.wow64_64();
        }
    }
    options.open(path).map_err(|err| anyhow::anyhow!("{err}"))
}

fn export_tree(
    root: &Key,
    hive_name: &str,
    path: &str,
    out: &mut String,
    recurse: bool,
    keys: &mut usize,
    view: ExportView,
) -> Result<()> {
    *keys = keys.saturating_add(1);
    if *keys > MAX_EXPORT_KEYS {
        anyhow::bail!(
            "резервная копия {} содержит больше {} разделов; операция отменена",
            hive_name,
            MAX_EXPORT_KEYS
        );
    }
    // A backup must fail loudly instead of silently omitting an inaccessible
    // key: destructive operations must not continue without a full copy.
    let key = open_with_view(root, path, view)
        .map_err(|err| anyhow::anyhow!("не удалось открыть {hive_name}\\{path}: {err}"))?;

    out.push_str(&format!("[{hive_name}\\{path}]\r\n"));
    let values = key.values().map_err(|err| {
        anyhow::anyhow!("не удалось перечислить значения {hive_name}\\{path}: {err}")
    })?;
    for (name, value) in values {
        append_value(out, &name, &value);
        if out.len() > MAX_EXPORT_TEXT_BYTES {
            anyhow::bail!(
                "резервная копия {} превышает {} МБ; операция отменена",
                hive_name,
                MAX_EXPORT_TEXT_BYTES / 1024 / 1024
            );
        }
    }

    if recurse {
        let subkeys = key.keys().map_err(|err| {
            anyhow::anyhow!("не удалось перечислить подразделы {hive_name}\\{path}: {err}")
        })?;
        for sub in subkeys {
            export_tree(
                root,
                hive_name,
                &format!("{path}\\{sub}"),
                out,
                true,
                keys,
                view,
            )?;
        }
    }
    Ok(())
}

fn append_value(out: &mut String, name: &str, value: &Value) {
    let key = if name.is_empty() {
        "@".to_owned()
    } else {
        format!("\"{}\"", escape(name))
    };
    let bytes: &[u8] = value;

    match value.ty() {
        Type::U32 => {
            let mut raw = [0u8; 4];
            let len = bytes.len().min(4);
            raw[..len].copy_from_slice(&bytes[..len]);
            let number = u32::from_le_bytes(raw);
            out.push_str(&format!("{key}=dword:{number:08x}\r\n"));
        }
        Type::U64 => {
            let len = bytes.len().min(8);
            out.push_str(&format!("{key}=hex(b):{}\r\n", hex_bytes(&bytes[..len])));
        }
        Type::String => {
            let text = wide_to_string(value);
            let wide = value.as_wide();
            let first_nul = wide
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(wide.len());
            let data_after_nul = wide
                .get(first_nul.saturating_add(1)..)
                .unwrap_or(&[])
                .iter()
                .any(|unit| *unit != 0);
            if text.contains(['\r', '\n']) || data_after_nul {
                // Quoted .reg strings cannot carry control characters
                // reliably (reg.exe does not round-trip them). hex(1) keeps
                // the exact UTF-16 data.
                out.push_str(&format!("{key}=hex(1):{}\r\n", hex_bytes(bytes)));
            } else {
                out.push_str(&format!("{key}=\"{}\"\r\n", escape_value(&text)));
            }
        }
        Type::ExpandString => {
            out.push_str(&format!("{key}=hex(2):{}\r\n", hex_bytes(bytes)));
        }
        Type::MultiString => {
            out.push_str(&format!("{key}=hex(7):{}\r\n", hex_bytes(bytes)));
        }
        _ => {
            out.push_str(&format!("{key}=hex:{}\r\n", hex_bytes(bytes)));
        }
    }
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn wide_to_string(value: &Value) -> String {
    let wide = value.as_wide();
    let end = wide
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

fn escape_value(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\r', "\\r")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_registry::CURRENT_USER;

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
