use std::{fs, io::Read, path::Path};

use anyhow::{Context, Result, bail};

use crate::core::{
    privacy::{DataTarget, FileSpec, RegSpec, rule_roots},
    registry_editor::EditorHive,
};
pub(crate) mod rules;

pub(crate) const MAX_BYTES: usize = 20 * 1024 * 1024;

#[derive(Default)]
struct Section {
    name: String,
    values: Vec<(String, String)>,
    malformed: bool,
}

impl Section {
    fn get(&self, name: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub(crate) struct Database {
    pub(crate) targets: Vec<DataTarget>,
    pub(crate) unsupported: usize,
    pub(crate) first_skipped: Option<String>,
}

pub(crate) fn parse_database(path: &Path) -> Result<Database> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .with_context(|| format!("не удалось открыть {}", path.display()))?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let sections = database_sections(&bytes)?;
    // Resolve each known folder once per load. Do not mix folder snapshots between a rule and its exclusions.
    let roots: std::collections::HashMap<_, _> = FOLDERS
        .iter()
        .filter_map(|&n| resolve_folder(n).map(|p| (n, p)))
        .collect();
    let resolve = |name: &str| roots.get(name.to_ascii_uppercase().as_str()).cloned();
    let mut db = Database {
        targets: vec![],
        unsupported: 0,
        first_skipped: None,
    };
    for (index, section) in sections.into_iter().enumerate() {
        match compile(&section, index, &resolve) {
            Ok((target, detects)) if detected(&detects) => db.targets.push(target),
            Ok(_) => {}
            Err(field) => {
                db.unsupported += 1;
                db.first_skipped
                    .get_or_insert_with(|| format!("{} ({field})", section.name));
            }
        }
    }
    db.targets.sort_by(|l, r| {
        l.group
            .cmp(&r.group)
            .then_with(|| l.title.to_lowercase().cmp(&r.title.to_lowercase()))
    });
    Ok(db)
}

const FOLDERS: &[&str] = &[
    "TEMP",
    "TMP",
    "LOCALAPPDATA",
    "APPDATA",
    "PROGRAMDATA",
    "USERPROFILE",
    "WINDIR",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "PROGRAMFILES",
    "PROGRAMW6432",
    "PROGRAMFILES(X86)",
];
fn resolve_folder(name: &str) -> Option<String> {
    use crate::win::paths;
    let folder = match name {
        "TEMP" | "TMP" => paths::user_temp(),
        "LOCALAPPDATA" => paths::local_app_data(),
        "APPDATA" => paths::roaming_app_data(),
        "PROGRAMDATA" => paths::program_data(),
        "USERPROFILE" => paths::profile(),
        "WINDIR" | "SYSTEMROOT" => paths::windows_dir(),
        "SYSTEMDRIVE" => paths::system_drive(),
        "PROGRAMFILES" | "PROGRAMW6432" => paths::program_files(),
        "PROGRAMFILES(X86)" => paths::program_files_x86(),
        _ => None,
    }?;
    let text = folder.to_str()?;
    Some(text.strip_prefix(r"\\?\").unwrap_or(text).to_owned())
}

fn database_sections(bytes: &[u8]) -> Result<Vec<Section>> {
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        bail!("Размер базы должен быть от 1 байта до 20 МБ");
    }
    let text = if let Some(raw) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (words, end) = raw.as_chunks::<2>();
        if !end.is_empty() {
            bail!("Неполная строка UTF-16 в базе");
        }
        String::from_utf16(
            &words
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect::<Vec<_>>(),
        )?
    } else {
        std::str::from_utf8(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes))?.to_owned()
    };
    if text.contains('\0') {
        bail!("В базе обнаружены двоичные данные");
    }
    let mut sections: Vec<Section> = vec![];
    let mut n = 0;
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with([';', '#']))
    {
        n += 1;
        if n > 180_000 || line.len() > 16 * 1024 || sections.len() > 12_000 {
            bail!("Слишком сложная база правил");
        }
        if line.starts_with('[') {
            let name = line
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("Некорректный заголовок секции")?;
            sections.push(Section {
                name: name.to_owned(),
                ..Section::default()
            });
        } else {
            let section = sections
                .last_mut()
                .context("Ожидался заголовок секции базы")?;
            if let Some((key, value)) = line.split_once('=') {
                section
                    .values
                    .push((key.trim().to_owned(), value.trim().to_owned()));
            } else {
                section.malformed = true;
            }
        }
    }
    if sections.is_empty() {
        bail!("В базе нет секций");
    }
    Ok(sections)
}

pub(crate) fn validate_download(bytes: &[u8]) -> Result<()> {
    // Check structure, not English words in valid titles or descriptions. No
    // registry or file detection (or other execution of the rules) during download.
    let sections = database_sections(bytes)?;
    let synthetic = |name: &str| {
        FOLDERS
            .iter()
            .any(|k| k.eq_ignore_ascii_case(name))
            .then(|| r"C:\KnownFolder".to_owned())
    };
    if !sections
        .iter()
        .enumerate()
        .any(|(i, s)| compile(s, i, &synthetic).is_ok())
    {
        bail!("Нет ни одной поддерживаемой секции правил");
    }
    Ok(())
}

fn numbered(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix)
        .is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit()))
}

enum Detect {
    File(String),
    Key(EditorHive, String),
}
fn detected(detects: &[Detect]) -> bool {
    detects.is_empty()
        || detects.iter().any(|d| match d {
            Detect::File(p) => rule_roots(p, true).is_ok_and(|matches| !matches.is_empty()),
            Detect::Key(h, p) => crate::core::registry_editor::open_key(*h, p).is_ok(),
        })
}

fn compile<'a>(
    s: &'a Section,
    index: usize,
    resolve: &impl Fn(&str) -> Option<String>,
) -> std::result::Result<(DataTarget, Vec<Detect>), &'a str> {
    if s.malformed {
        return Err("некорректная строка");
    }
    let mut files = vec![];
    let mut registry = vec![];
    let mut exclude_files = vec![];
    let mut exclude_registry = vec![];
    let mut detects = vec![];
    let mut default_enabled = false;
    let mut keys = std::collections::HashSet::new();
    for (key, value) in &s.values {
        let k = key.to_ascii_lowercase();
        if !keys.insert(k.clone()) {
            return Err(key);
        }
        if numbered(&k, "filekey") {
            let (pattern, masks, recurse) = rules::file_rule(value, resolve).ok_or(key.as_str())?;
            files.push(FileSpec {
                pattern,
                recurse,
                masks: Some(masks),
            });
        } else if numbered(&k, "excludekey") {
            let parts: Vec<_> = value.split('|').collect();
            if parts.first().is_some_and(|f| f.eq_ignore_ascii_case("REG")) {
                // For a named value, retaining the entire key and its subtree is
                // conservative. Never apply an unrecognized registry exclusion.
                if !(2..=3).contains(&parts.len()) || (parts.len() == 3 && parts[2].is_empty()) {
                    return Err(key);
                }
                let (h, p) = parse_hive_path(parts[1]).ok_or(key.as_str())?;
                exclude_registry.push(crate::core::registry_editor::full_path(h, &p));
            } else {
                exclude_files
                    .push(rules::FileExclusion::parse(value, resolve).ok_or(key.as_str())?);
            }
        } else if numbered(&k, "regkey") {
            // Winapp2's bare RegKey is a whole-key action, not 'all values'.
            // Only concrete, named values can be represented faithfully here.
            let (full, name) = value.split_once('|').ok_or(key.as_str())?;
            let (hive, path) = parse_hive_path(full).ok_or(key.as_str())?;
            if !matches!(hive, EditorHive::Hkcu | EditorHive::Hklm)
                || name.is_empty()
                || name.contains(['|', '*', '?', ';'])
                || ["ALL", "RECURSE", "REMOVESELF", "REGEX"]
                    .iter()
                    .any(|flag| name.eq_ignore_ascii_case(flag))
            {
                return Err(key);
            }
            registry.push(RegSpec {
                hive,
                path,
                value: Some(name.to_owned()),
                recurse: false,
                remove_self: false,
            });
        } else if numbered(&k, "detectfile") {
            detects.push(Detect::File(
                rules::directory(value, resolve).ok_or(key.as_str())?,
            ));
        } else if numbered(&k, "detect") {
            let (h, p) = parse_hive_path(value).ok_or(key.as_str())?;
            detects.push(Detect::Key(h, p));
        } else {
            match k.as_str() {
                "langsecref" | "section" | "warning" | "langref" => {}
                "default"
                    if value.eq_ignore_ascii_case("true")
                        || value.eq_ignore_ascii_case("false") =>
                {
                    default_enabled = value.eq_ignore_ascii_case("true")
                }
                // This includes unknown Exclude/Detect/OS/command directives.
                // Never run the understood half of a rule with unknown constraints.
                _ => return Err(key),
            }
        }
    }
    if files.is_empty() && registry.is_empty() {
        return Err("нет операций");
    }
    let target = DataTarget {
        id: format!("winapp2-{index}"),
        title: s.name.clone(),
        summary: format!(
            "{} файловых правил · {} значений реестра",
            files.len(),
            registry.len()
        ),
        group: group_label(s.get("LangSecRef").unwrap_or_default()),
        warning: s.get("Warning").map(str::to_owned),
        default_enabled,
        files,
        history: vec![],
        registry,
        exclude_files,
        exclude_registry,
    };
    Ok((target, detects))
}

fn parse_hive_path(value: &str) -> Option<(EditorHive, String)> {
    let (hive, path) = value.split_once('\\')?;
    if path.split('\\').any(|p| {
        p.is_empty()
            || p == "."
            || p == ".."
            || p.trim() != p
            || p.contains(['|', '/', '*', '?', '%', ';'])
    }) {
        return None;
    }
    let hive = match hive.to_ascii_uppercase().as_str() {
        "HKCU" => EditorHive::Hkcu,
        "HKLM" => EditorHive::Hklm,
        "HKCR" => EditorHive::Hkcr,
        "HKU" => EditorHive::Hku,
        "HKCC" => EditorHive::Hkcc,
        _ => return None,
    };
    Some((hive, path.to_owned()))
}

fn group_label(lang: &str) -> String {
    match lang.trim() {
        "3021" => "Приложения",
        "3022" => "Интернет",
        "3023" => "Windows",
        "3024" => "Игры",
        "3025" => "Мультимедиа",
        "3026" => "Утилиты",
        _ => "База сообщества",
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn downloads_validate_structure_not_error_words() {
        assert!(
            validate_download(b"; note\n[Feature Not Found]\nFileKey1=C:\\Fixtures|*.log;*.old")
                .is_ok()
        );
        for b in [
            &b"404: Not Found"[..],
            b"<!DOCTYPE HTML>\n[Foo]\nFileKey1=C:\\Foo|*",
            b"[Noise]\nhello",
            b"[Broken\nFileKey1=C:\\Foo|*",
            b"\xff\xfe\x11",
            b"[Bad]\nFileKey1=relative",
        ] {
            assert!(validate_download(b).is_err());
        }
    }
    #[test]
    fn unsupported_constraint_disables_the_whole_section() {
        for extra in [
            r"ExcludeKey1=UNKNOWN|C:\Data|*",
            r"ExcludePaths=C:\Data",
            r"DetectOS=6.1",
            r"FileKey2=C:\Data|*|REMOVESELF",
            r"RegKey1=HKCU\Software\Example",
            r"RegKey1=HKCR\Example|val",
            r"Detect=HKCU\Software\Example|Value",
            "ExcludeKey1",
            r"FileKey1=C:\Other|*.log",
        ] {
            let t = format!("[Synthetic]\nFileKey1=C:\\Fixture|*.tmp\n{extra}");
            assert!(validate_download(t.as_bytes()).is_err(), "{extra}");
        }
        assert!(validate_download(b"[Registry]\nRegKey1=HKCU\\Software\\Example|Fixture\nExcludeKey1=REG|HKCU\\Software\\Example|OtherValue").is_ok());
    }
    #[test]
    fn valid_neighbour_survives_without_partially_enabling_invalid_rule() {
        let sections=database_sections(b"[One]\nFileKey1=C:\\Fixture|*\nExcludeKey1=Bad\n[Two]\nFileKey1=C:\\Fixture|*.one;*.two|RECURSE").unwrap();
        let resolve = |_: &str| None;
        assert!(compile(&sections[0], 0, &resolve).is_err());
        let (target, detects) = compile(&sections[1], 1, &resolve).unwrap();
        assert!(detects.is_empty());
        assert_eq!(target.files.len(), 1);
        assert!(target.files[0].recurse);
        assert!(!target.default_enabled);
    }
}
