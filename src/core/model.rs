use anyhow::{Result, bail};
use std::{
    io,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use super::path_guard::GuardedPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CategoryId {
    TempUser,
    TempWindows,
    Thumbnails,
    WerReports,
    CrashDumps,
    CbsLogs,
    UpdateLogs,
    DeliveryOptimization,
    UpdateCache,
    WindowsOld,
    EdgeCache,
    ChromeCache,
    FirefoxCache,
    NvidiaDx,
    NvidiaGl,
    DirectXShader,
    RecycleBin,
    Downloads,
    Quarantine,
}

impl CategoryId {
    // These are retained as identifiers for existing logs, not offered as cleanup targets.
    pub(crate) const WINDOWS_MANAGED: [Self; 3] = [
        Self::DeliveryOptimization,
        Self::UpdateCache,
        Self::WindowsOld,
    ];

    pub(crate) fn general_guidance(self) -> Option<&'static str> {
        if Self::WINDOWS_MANAGED.contains(&self) {
            Some(crate::i18n::tr(
                "Загруженные пакеты обновлений, кэш доставки и предыдущую установку обслуживает Windows. Откройте: Параметры → Система → Память → Временные файлы. Выбирайте только предложенные Windows категории. Перед удалением Windows.old сохраните нужные файлы: вернуться к предыдущей версии уже не получится.",
                "Windows manages downloaded update packages, the Delivery Optimization cache and previous installations. Go to Settings → System → Storage → Temporary files and use only the categories Windows offers. Back up any files you need from Windows.old first: removing it prevents rolling back to that Windows version.",
            ))
        } else if self == Self::Quarantine {
            Some(crate::i18n::tr(
                "Карантин не входит в общую очистку. Его файлы и записи восстановления остаются на месте.",
                "General cleanup does not purge quarantine. Its files and recovery records are kept.",
            ))
        } else {
            None
        }
    }

    pub(crate) fn manual_minimum_days(self, target_days: u32, downloads_days: u32) -> u32 {
        match self {
            Self::TempUser | Self::TempWindows => target_days.max(1),
            Self::Downloads => target_days.max(downloads_days).max(1),
            _ => target_days,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::TempUser => "temp_user",
            Self::TempWindows => "temp_windows",
            Self::Thumbnails => "thumbnails",
            Self::WerReports => "wer_reports",
            Self::CrashDumps => "crash_dumps",
            Self::CbsLogs => "cbs_logs",
            Self::UpdateLogs => "update_logs",
            Self::DeliveryOptimization => "delivery_optimization",
            Self::UpdateCache => "update_cache",
            Self::WindowsOld => "windows_old",
            Self::EdgeCache => "edge_cache",
            Self::ChromeCache => "chrome_cache",
            Self::FirefoxCache => "firefox_cache",
            Self::NvidiaDx => "nvidia_dx",
            Self::NvidiaGl => "nvidia_gl",
            Self::DirectXShader => "directx_shader",
            Self::RecycleBin => "recycle_bin",
            Self::Downloads => "downloads",
            Self::Quarantine => "quarantine",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    System,
    Browsers,
    Personal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    Safe,
    Caution,
    Advanced,
}

#[derive(Debug, Clone)]
pub struct CleanupCategory {
    pub id: CategoryId,
    pub title: &'static str,
    pub summary: &'static str,
    pub icon: &'static str,
    pub group: Group,
    pub risk: Risk,
    pub requires_admin: bool,
    pub extra_confirmation: bool,
    pub default_enabled: bool,
    pub max_only: bool,
    pub targets: Vec<ScanTarget>,
}

#[derive(Debug, Clone)]
pub enum ScanTarget {
    Path {
        source: PathSource,
        min_age_days: u32,
        max_depth: usize,
    },
    RecycleBin,
}

impl ScanTarget {
    pub fn path(source: PathSource) -> Self {
        Self::Path {
            source,
            min_age_days: 0,
            max_depth: 0,
        }
    }

    pub fn shallow(source: PathSource) -> Self {
        Self::Path {
            source,
            min_age_days: 0,
            max_depth: 1,
        }
    }
}

#[derive(Debug, Clone)]
pub enum PathSource {
    Env {
        var: &'static str,
        sub: &'static str,
    },
    Windows {
        sub: &'static str,
    },
    ProgramData {
        sub: &'static str,
    },
    UserTemp,
    DownloadFolder,
    #[cfg(test)]
    Literal(PathBuf),
}

/// The returned guard pins the exact root, including its genuine base
/// directory and all intermediate components, until scanning finishes.
pub(crate) struct ResolvedRoot {
    pub(crate) path: PathBuf,
    pub(crate) guard: GuardedPath,
}

impl PathSource {
    pub(crate) fn resolve(&self, cancel: &AtomicBool) -> Result<Vec<ResolvedRoot>> {
        use crate::win::paths;
        let root = match self {
            Self::Env { var, sub } => {
                let root = match *var {
                    "LOCALAPPDATA" => paths::trusted_local_app_data_guard()?,
                    "APPDATA" => paths::trusted_roaming_app_data_guard()?,
                    "ProgramData" | "PROGRAMDATA" => pin_optional(paths::program_data())?,
                    "WINDIR" | "SystemRoot" => pin_optional(paths::windows_dir())?,
                    "USERPROFILE" => pin_optional(paths::profile())?,
                    _ => bail!(crate::i18n::tr(
                        "Неизвестный источник каталога",
                        "Unknown directory source"
                    )),
                };
                return expand_sub(root, sub, cancel);
            }
            Self::Windows { sub } => {
                return expand_sub(pin_optional(paths::windows_dir())?, sub, cancel);
            }
            Self::ProgramData { sub } => {
                return expand_sub(pin_optional(paths::program_data())?, sub, cancel);
            }
            Self::UserTemp => Some(paths::trusted_user_temp_guard()?),
            Self::DownloadFolder => paths::trusted_downloads_guard()?,
            #[cfg(test)]
            Self::Literal(path) => pin_optional(Some(path.clone()))?,
        };
        Ok(root
            .into_iter()
            .map(|(path, guard)| ResolvedRoot { path, guard })
            .collect())
    }
}

fn pin_optional(path: Option<PathBuf>) -> Result<Option<(PathBuf, GuardedPath)>> {
    let Some(path) = path else {
        return Ok(None);
    };
    match GuardedPath::pin(&path) {
        Ok(guard) => Ok(Some((path, guard))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Only an entire static `*` component is special. User/profile paths and
/// directory-entry names are always literal; they never become glob syntax.
/// Traverse one component at a time with the parent pinned, retaining only
/// direct children with the original base identity in the ancestor chain.
fn expand_sub(
    root: Option<(PathBuf, GuardedPath)>,
    sub: &str,
    cancel: &AtomicBool,
) -> Result<Vec<ResolvedRoot>> {
    let relative = Path::new(sub);
    if sub.is_empty() || !relative.components().all(|component| matches!(component, Component::Normal(name) if name == "*" || !name.to_string_lossy().contains(['*','?']))) {
        bail!(crate::i18n::tr("Некорректный подкаталог очистки", "Invalid cleanup subdirectory"));
    }
    let Some((path, guard)) = root else {
        return Ok(Vec::new());
    };
    if !guard.metadata()?.is_dir() {
        bail!("Корень очистки не является каталогом");
    }
    let base_id = guard.identity()?;
    let mut current = vec![ResolvedRoot { path, guard }];
    let mut examined = 0usize;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            unreachable!("checked relative path")
        };
        let wildcard = name == "*";
        let mut next = Vec::new();
        for parent in current {
            if cancel.load(Ordering::Relaxed) {
                bail!("Сканирование отменено");
            }
            if !parent.guard.metadata()?.is_dir() {
                continue;
            }
            let parent_id = parent.guard.identity()?;
            let mut add_child = |path: PathBuf| -> Result<()> {
                examined = examined.saturating_add(1);
                if examined > 4096 || next.len() >= 512 {
                    bail!(crate::i18n::tr(
                        "Слишком много каталогов в шаблоне очистки",
                        "Too many folders in cleanup pattern"
                    ));
                }
                if cancel.load(Ordering::Relaxed) {
                    bail!("Сканирование отменено");
                }
                let name = path
                    .file_name()
                    .ok_or_else(|| anyhow::anyhow!("Некорректное имя каталога"))?;
                let child = match parent.guard.pin_child(name) {
                    Ok(child) => child,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
                    Err(err) => return Err(err.into()),
                };
                if !child.parent_in_scope(parent_id, true)? || !child.within_root(base_id)? {
                    bail!("Каталог изменился при проверке");
                }
                if !wildcard || child.metadata()?.is_dir() {
                    next.push(ResolvedRoot { path, guard: child });
                }
                Ok(())
            };
            if wildcard {
                parent.guard.for_each_child_name(|name| {
                    add_child(parent.path.join(name))?;
                    Ok(true)
                })?;
            } else {
                add_child(parent.path.join(name))?;
            }
        }
        current = next;
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn wildcards_never_interpret_the_literal_base_path() {
        let temp = tempfile::tempdir().unwrap();
        let actual = temp.path().join("qa[1]");
        let sibling = temp.path().join("qa1");
        for base in [&actual, &sibling] {
            fs::create_dir_all(base.join(r"User Data\Default\Cache")).unwrap();
        }
        let root = pin_optional(Some(actual.clone())).unwrap();
        let found = expand_sub(root, r"User Data\*\Cache", &AtomicBool::new(false)).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, actual.join(r"User Data\Default\Cache"));
    }

    #[test]
    fn wildcard_refuses_a_redirected_child() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("base");
        let outside = temp.path().join("outside");
        fs::create_dir_all(outside.join("Cache")).unwrap();
        fs::create_dir(&base).unwrap();
        let link = base.join("Profile");
        crate::core::path_guard::tests::create_test_junction(&link, &outside);
        let resolved = expand_sub(
            pin_optional(Some(base)).unwrap(),
            r"*\Cache",
            &AtomicBool::new(false),
        );
        assert!(resolved.is_err());
        fs::remove_dir(&link).unwrap();
    }

    #[test]
    fn system_drive_is_rooted() {
        let drive = crate::win::paths::system_drive().unwrap();
        let text = drive.to_string_lossy();
        assert!(text.ends_with('\\'), "drive must be rooted: {text}");
        assert!(drive.has_root());
        let joined = drive.join("Windows.old");
        assert!(joined.to_string_lossy().contains(":\\Windows.old"));
    }
}
