use crate::core::registry_editor::EditorHive;

pub(crate) const CLEANUP_BACKUP_MARKER: &str = "; ChipClean-BackupPurpose: cleanup-candidate";

pub(crate) fn cleanup_candidate_text(text: &str) -> bool {
    text.lines()
        .any(|line| line.trim().eq_ignore_ascii_case(CLEANUP_BACKUP_MARKER))
}

/// Old and new registry cleanup directories intentionally share this prefix.
/// No manifest need exist: a crash/cancel can leave pre-mutation copies behind.
pub(crate) fn cleanup_candidate_path(path: &std::path::Path) -> bool {
    path.parent().is_some_and(|parent| {
        parent.components().any(|component| {
            component.as_os_str().to_str().is_some_and(|name| {
                name.get(..9)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("registry-"))
            })
        })
    })
}

/// Legacy cleanup copies were named 001-... or 0001-... .reg. Inside the
/// automatic backup inventory, copied/renamed-directory candidates with this
/// naming convention are conservatively view-only too.
pub(crate) fn legacy_cleanup_filename(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("reg"))
        && path
            .file_stem()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.split_once('-').is_some_and(|(prefix, rest)| {
                    prefix.len() >= 3
                        && prefix.bytes().all(|byte| byte.is_ascii_digit())
                        && !rest.is_empty()
                })
            })
}

pub(crate) fn cleanup_backup_notice() -> &'static str {
    crate::i18n::tr(
        "Копия кандидата очистки или файл с неясным происхождением: общий откат недоступен. Откат очистки — через её результат в той же сессии. Для независимого .reg-файла доступен явный импорт в редакторе.",
        "Cleanup candidate or uncertain backup provenance: generic restore is unavailable. Use the same-session cleanup result for undo. Unrelated .reg files can be imported explicitly in the registry editor.",
    )
}

/// Decode complete files strictly. A lossy preview may never become an
/// executable import plan.
pub(crate) fn decode_text_checked(bytes: &[u8]) -> anyhow::Result<String> {
    use anyhow::bail;
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let body = &bytes[2..];
        if !body.len().is_multiple_of(2) {
            bail!("незавершённый UTF-16 файл .reg");
        }
        let little = bytes[0] == 0xFF;
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                if little {
                    u16::from_le_bytes(*pair)
                } else {
                    u16::from_be_bytes(*pair)
                }
            })
            .collect();
        return Ok(String::from_utf16(&units)?);
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Ok(std::str::from_utf8(&bytes[3..])?.to_owned());
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(text.to_owned());
    }
    let text = decode_ansi(bytes);
    if text.contains('\u{FFFD}') {
        bail!("не удалось однозначно определить кодировку .reg");
    }
    Ok(text)
}

pub(crate) fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let mut body = &bytes[2..];
        body = &body[..body.len() - body.len() % 2];
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        String::from_utf16_lossy(&units)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        let mut body = &bytes[2..];
        body = &body[..body.len() - body.len() % 2];
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_be_bytes(*pair))
            .collect();
        String::from_utf16_lossy(&units)
    } else if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&bytes[3..]).into_owned()
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        // Older ChipClean exports were UTF-8 without a BOM. Prefer valid
        // UTF-8, which also covers plain ASCII, and fall back to the system
        // ANSI code page for legacy reg.exe files.
        text.to_owned()
    } else {
        decode_ansi(bytes)
    }
}

#[cfg(windows)]
fn decode_ansi(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{
        CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
    };

    if bytes.is_empty() {
        return String::new();
    }
    // reg.exe reads BOM-less .reg files in the system ANSI code page, so the
    // preview must use the same interpretation rather than assuming UTF-8.
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    let len = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, None) };
    if len <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut wide = vec![0u16; len as usize];
    let written = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, Some(&mut wide)) };
    if written <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    wide.truncate(written as usize);
    String::from_utf16_lossy(&wide)
}

#[cfg(not(windows))]
fn decode_ansi(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub(crate) fn parse_hive(value: &str) -> Option<EditorHive> {
    match value.to_ascii_uppercase().as_str() {
        "HKEY_CURRENT_USER" | "HKCU" => Some(EditorHive::Hkcu),
        "HKEY_LOCAL_MACHINE" | "HKLM" => Some(EditorHive::Hklm),
        "HKEY_CLASSES_ROOT" | "HKCR" => Some(EditorHive::Hkcr),
        "HKEY_USERS" | "HKU" => Some(EditorHive::Hku),
        "HKEY_CURRENT_CONFIG" | "HKCC" => Some(EditorHive::Hkcc),
        _ => None,
    }
}

pub(crate) fn parse_key_path(key: &str) -> Option<(EditorHive, String)> {
    let key = key.trim().trim_matches('\\');
    let (hive, path) = key.split_once('\\').unwrap_or((key, ""));
    let hive = parse_hive(hive)?;
    Some((hive, path.to_owned()))
}

pub(crate) fn unescape_name(raw: &str) -> String {
    unescape_text(raw)
}

/// Unescapes `.reg` string data. Besides `\\` and `\"`, regedit-compatible
/// files may encode control characters as `\n`, `\r`, `\t` and `\0`.
pub(crate) fn unescape_text(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            output.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => output.push('\\'),
            Some('"') => output.push('"'),
            Some('n') => output.push('\n'),
            Some('r') => output.push('\r'),
            Some('t') => output.push('\t'),
            Some('0') => output.push('\0'),
            Some(other) => {
                output.push('\\');
                output.push(other);
            }
            None => output.push('\\'),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_origin_uses_whole_markers_directory_components_and_numbered_reg_names() {
        use std::path::Path;

        let marker = CLEANUP_BACKUP_MARKER.to_ascii_uppercase();
        assert!(cleanup_candidate_text(&format!(
            "REGEDIT4\r\n  {marker}\t\r\n"
        )));
        assert!(!cleanup_candidate_text(&format!("; Note: {marker}")));
        assert!(!cleanup_candidate_text(&format!("{marker}-extra")));
        assert!(cleanup_candidate_path(Path::new(
            r"C:\backup\ReGiStRy-2027\nested\copy.reg"
        )));
        assert!(!cleanup_candidate_path(Path::new(
            r"C:\backup\not-registry-fixture\copy.reg"
        )));
        assert!(!cleanup_candidate_path(Path::new(
            r"C:\backup\registry-copy.reg"
        )));
        for name in ["001-name.reg", "0001-old-name.REG"] {
            assert!(legacy_cleanup_filename(Path::new(name)), "{name}");
        }
        for name in [
            "01-name.reg",
            "001-.reg",
            "00A-name.reg",
            "００１-name.reg",
            "001-a.reg.bak",
        ] {
            assert!(!legacy_cleanup_filename(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn strict_decoder_preserves_non_bmp_text_and_rejects_malformed_bom_payloads() {
        // U+1F680 is a surrogate pair; explicitly encoded independent fixtures.
        let be = [0xfe, 0xff, 0x00, 0x41, 0xd8, 0x3d, 0xde, 0x80];
        let le = [0xff, 0xfe, 0x41, 0x00, 0x3d, 0xd8, 0x80, 0xde];
        for data in [&be[..], &le, b"\xef\xbb\xbfA\xf0\x9f\x9a\x80"] {
            assert_eq!(decode_text_checked(data).unwrap(), "A🚀");
        }
        for data in [
            &[0xfe, 0xff, 0x00][..],
            &[0xff, 0xfe, 0x3d, 0xd8],
            &[0xfe, 0xff, 0xde, 0x80],
            &[0xef, 0xbb, 0xbf, 0xff],
        ] {
            assert!(decode_text_checked(data).is_err(), "{data:x?}");
        }
    }

    #[test]
    fn parses_supported_hives() {
        assert_eq!(
            parse_key_path(r"HKEY_CURRENT_USER\Software\A"),
            Some((EditorHive::Hkcu, r"Software\A".to_owned()))
        );
        assert_eq!(
            parse_key_path(r"HKLM\SOFTWARE\B"),
            Some((EditorHive::Hklm, r"SOFTWARE\B".to_owned()))
        );
        assert_eq!(parse_key_path("HKEY_FAKE\\X"), None);
    }

    #[test]
    fn unescapes_value_names() {
        assert_eq!(unescape_name(r#"a\\b\"c"#), r#"a\b"c"#);
    }

    #[test]
    fn decodes_bomless_bytes_via_ansi_not_lossy_utf8() {
        // 0xC0 0xC1 is not a valid UTF-8 sequence but is valid single-byte ANSI;
        // lossy UTF-8 would emit replacement characters instead.
        let decoded = decode_text(&[0xC0, 0xC1]);
        assert_eq!(decoded.chars().count(), 2);
        assert!(!decoded.contains('\u{FFFD}'));
        assert_eq!(decode_text(b"plain ascii"), "plain ascii");
    }

    #[test]
    fn decodes_bomless_utf8_exports() {
        assert_eq!(decode_text("Привет".as_bytes()), "Привет");
    }
}
