use anyhow::{Result, bail};
use std::path::{Component, Path, PathBuf, Prefix};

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
    ChipCleanQuarantine,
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
    SystemDrive {
        sub: &'static str,
    },
    UserTemp,
    DownloadFolder,
    #[cfg(test)]
    Literal(PathBuf),
}

impl PathSource {
    pub fn resolve(&self) -> Result<Vec<PathBuf>> {
        use crate::win::paths;
        let path = match self {
            Self::Env { var, sub } => {
                let root = match *var {
                    "LOCALAPPDATA" => paths::trusted_local_app_data()?,
                    "APPDATA" => paths::trusted_roaming_app_data()?,
                    "ProgramData" | "PROGRAMDATA" => paths::program_data(),
                    "WINDIR" | "SystemRoot" => paths::windows_dir(),
                    "USERPROFILE" => paths::profile(),
                    _ => bail!(crate::i18n::tr(
                        "Неизвестный источник каталога",
                        "Unknown directory source"
                    )),
                };
                safe_sub(root, sub)?
            }
            Self::Windows { sub } => safe_sub(paths::windows_dir(), sub)?,
            Self::ProgramData { sub } => safe_sub(paths::program_data(), sub)?,
            Self::SystemDrive { sub } => safe_sub(paths::system_drive(), sub)?,
            Self::UserTemp => Some(paths::trusted_user_temp()?),
            Self::DownloadFolder => paths::trusted_downloads()?,
            #[cfg(test)]
            Self::Literal(path) => Some(path.clone()),
        };
        match path {
            Some(path) => expand_path(path),
            None => Ok(Vec::new()),
        }
    }
}

fn safe_sub(root: Option<PathBuf>, sub: &str) -> Result<Option<PathBuf>> {
    let relative = Path::new(sub);
    if sub.is_empty()
        || !relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
    {
        bail!(crate::i18n::tr(
            "Некорректный подкаталог очистки",
            "Invalid cleanup subdirectory"
        ));
    }
    Ok(root.map(|root| join_sub(root, sub)))
}

fn join_sub(mut root: PathBuf, sub: &str) -> PathBuf {
    push_sub(&mut root, sub);
    root
}

fn push_sub(root: &mut PathBuf, sub: &str) {
    for part in sub.split('\\').filter(|part| !part.is_empty()) {
        root.push(part);
    }
}

fn expand_path(path: PathBuf) -> Result<Vec<PathBuf>> {
    // The question mark in a verbatim Windows prefix is not a wildcard.
    let has_glob = path.components().any(|component| matches!(component, Component::Normal(name) if name.to_string_lossy().contains(['*','?'])));
    if has_glob {
        if !matches!(path.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
        {
            bail!(crate::i18n::tr(
                "Неподдерживаемый путь с шаблоном",
                "Unsupported wildcard path"
            ));
        }
        let pattern = path.to_string_lossy().replace('\\', "/");
        return Ok(glob::glob(&pattern)?.collect::<std::result::Result<Vec<_>, _>>()?);
    }
    if path.try_exists()? {
        Ok(vec![path])
    } else {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_drive_is_rooted() {
        let drive = crate::win::paths::system_drive().unwrap();
        let text = drive.to_string_lossy();
        assert!(text.ends_with('\\'), "drive must be rooted: {text}");
        assert!(drive.has_root());
        let joined = join_sub(drive, "Windows.old");
        assert!(joined.to_string_lossy().contains(":\\Windows.old"));
    }
}
