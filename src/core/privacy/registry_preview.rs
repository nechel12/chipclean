//! Read-only privacy scanner. Do not copy this path into a registry editor:
//! it deliberately records names/counts only, never raw values for deletion.
use super::{
    EditorHive, MAX_REGISTRY_KEYS, MAX_REGISTRY_OBJECTS, REGISTRY_PREVIEW_LIMIT, RegSpec, Risk,
    is_excluded_registry, is_excluded_registry_path, registry_value_path, safety,
};
use anyhow::{Context, Result, bail};
use std::collections::VecDeque;
use windows::Win32::{
    Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, FILETIME,
    },
    System::Registry::{
        HKEY, KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE, REG_LINK, REG_OPTION_OPEN_LINK,
        REG_VALUE_TYPE, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW,
        RegQueryValueExW,
    },
};
use windows::core::{PCWSTR, PWSTR, w};
use windows_registry::Key;

const MAX_PATH_BYTES: usize = 8 * 1024 * 1024;
#[derive(Default)]
struct Preview {
    values: usize,
    visited_values: usize,
    keys: usize,
    path_bytes: usize,
    items: Vec<String>,
}
impl Preview {
    fn visit_value(&mut self) -> Result<()> {
        if self.visited_values >= MAX_REGISTRY_OBJECTS {
            bail!("Превышен общий лимит перечисления значений реестра");
        }
        self.visited_values += 1;
        Ok(())
    }
    fn add_value(&mut self, display: impl FnOnce() -> String) -> Result<()> {
        if self.values >= MAX_REGISTRY_OBJECTS {
            bail!("Слишком много значений; проверка не завершена");
        }
        self.values += 1;
        if self.items.len() < REGISTRY_PREVIEW_LIMIT {
            self.items.push(display());
        }
        Ok(())
    }
    fn add_key(&mut self, path: &str) -> Result<()> {
        if self.keys >= MAX_REGISTRY_KEYS
            || path.len() > 32768
            || self.path_bytes.saturating_add(path.len()) > MAX_PATH_BYTES
        {
            bail!("Превышен допустимый размер обхода реестра");
        }
        self.keys += 1;
        self.path_bytes += path.len();
        Ok(())
    }
}

fn open_component(parent: &Key, name: &str) -> Result<Option<Key>> {
    if name.is_empty() || name.contains(['\\', '\0', '\r', '\n']) {
        bail!("Недопустимый компонент пути реестра");
    }
    let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
    let mut raw = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY(parent.as_raw()),
            PCWSTR(wide.as_ptr()),
            Some(REG_OPTION_OPEN_LINK.0),
            KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE,
            &mut raw,
        )
    };
    if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        bail!("RegOpenKeyExW: {}", status.0)
    }
    // The safe owner closes this handle on all subsequent paths.
    let key = unsafe { Key::from_raw(raw.0) };
    let mut ty = REG_VALUE_TYPE::default();
    let check = unsafe {
        RegQueryValueExW(
            raw,
            w!("SymbolicLinkValue"),
            None,
            Some(&mut ty),
            None,
            None,
        )
    };
    if check != ERROR_FILE_NOT_FOUND && (check != ERROR_SUCCESS || ty == REG_LINK) {
        bail!("Ссылка или недоступный раздел реестра не проверяется");
    }
    Ok(Some(key))
}

fn open_key(hive: EditorHive, path: &str) -> Result<Option<Key>> {
    let mut owned: Option<Key> = None;
    for component in path.split('\\') {
        let Some(next) = open_component(owned.as_ref().unwrap_or(hive.root()), component)? else {
            return Ok(None);
        };
        owned = Some(next);
    }
    Ok(owned)
}
fn modified(h: HKEY) -> Result<(u32, u32)> {
    let mut ts = FILETIME::default();
    let status = unsafe {
        RegQueryInfoKeyW(
            h,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(&mut ts),
        )
    };
    if status != ERROR_SUCCESS {
        bail!("RegQueryInfoKeyW: {}", status.0)
    }
    Ok((ts.dwHighDateTime, ts.dwLowDateTime))
}

pub(super) fn scan_registry(spec: &RegSpec, excludes: &[String]) -> Result<(u64, Vec<String>)> {
    if is_excluded_registry(spec, excludes) {
        return Ok((0, vec![]));
    }
    if safety::privacy_registry_scope(spec.hive, &spec.path, spec.recurse, spec.remove_self)
        == Risk::Blocked
    {
        bail!("Защищённая ветка реестра")
    }
    let mut queue = VecDeque::from([spec.path.clone()]);
    let mut out = Preview::default();
    out.add_key(&spec.path)?;
    // Registry identifiers are bounded by Win32, not by file system MAX_PATH.
    // No contents, even binary ones, are read to count or identify values.
    let mut buf = vec![0u16; 16384];
    while let Some(path) = queue.pop_front() {
        if is_excluded_registry_path(spec.hive, &path, excludes) {
            continue;
        }
        if safety::privacy_registry_scope(spec.hive, &path, spec.recurse, false) == Risk::Blocked {
            bail!("Защищённый подраздел реестра")
        }
        let Some(key) = open_key(spec.hive, &path)? else {
            if path == spec.path {
                return Ok((0, vec![]));
            }
            bail!("Раздел изменился при проверке")
        };
        let h = HKEY(key.as_raw());
        let before = modified(h)?;
        for index in 0..=MAX_REGISTRY_OBJECTS {
            let mut size = buf.len() as u32;
            let status = unsafe {
                RegEnumValueW(
                    h,
                    index as u32,
                    Some(PWSTR(buf.as_mut_ptr())),
                    &mut size,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            if status != ERROR_SUCCESS || index == MAX_REGISTRY_OBJECTS {
                bail!(
                    "Не удалось полностью перечислить имена значений: {}",
                    status.0
                )
            }
            out.visit_value()?;
            let name =
                String::from_utf16(&buf[..size as usize]).context("Некорректное имя значения")?;
            if spec
                .value
                .as_ref()
                .is_none_or(|filter| filter.to_lowercase() == name.to_lowercase())
            {
                out.add_value(|| registry_value_path(spec.hive, &path, &name))?;
            }
        }
        if spec.recurse {
            for index in 0..=MAX_REGISTRY_KEYS {
                let mut size = buf.len() as u32;
                let status = unsafe {
                    RegEnumKeyExW(
                        h,
                        index as u32,
                        Some(PWSTR(buf.as_mut_ptr())),
                        &mut size,
                        None,
                        None,
                        None,
                        None,
                    )
                };
                if status == ERROR_NO_MORE_ITEMS {
                    break;
                }
                if status != ERROR_SUCCESS || index == MAX_REGISTRY_KEYS {
                    bail!("Не удалось полностью перечислить подразделы: {}", status.0)
                }
                let name = String::from_utf16(&buf[..size as usize])
                    .context("Некорректное имя подраздела")?;
                let child = format!("{path}\\{name}");
                out.add_key(&child)?;
                queue.push_back(child);
            }
        }
        if modified(h)? != before {
            bail!("Раздел изменился при проверке")
        }
    }
    Ok((out.values as u64, out.items))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_caps_are_errors_and_never_look_like_a_complete_count() {
        let mut p = Preview {
            values: MAX_REGISTRY_OBJECTS - 1,
            ..Default::default()
        };
        p.add_value(|| "last".into()).unwrap();
        assert!(p.add_value(|| unreachable!()).is_err());
        p.visited_values = MAX_REGISTRY_OBJECTS;
        assert!(p.visit_value().is_err());
        p.keys = MAX_REGISTRY_KEYS;
        assert!(p.add_key("key").is_err());
        p.keys = 0;
        p.path_bytes = MAX_PATH_BYTES;
        assert!(p.add_key("long").is_err());
    }
    #[test]
    fn whole_tree_and_critical_roots_stop_before_reading_any_key() {
        for (root, recurse, remove_self) in [
            (r"Software\Microsoft\Windows NT", true, false),
            (r"Software\Fixture", false, true),
        ] {
            let s = RegSpec {
                hive: EditorHive::Hklm,
                path: root.into(),
                value: None,
                recurse,
                remove_self,
            };
            assert!(scan_registry(&s, &[]).is_err());
        }
    }
}
