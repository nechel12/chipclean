use std::path::PathBuf;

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
    pub fn resolve(&self) -> Vec<PathBuf> {
        let path = match self {
            Self::Env { var, sub } => {
                let root = match *var {
                    "LOCALAPPDATA" => crate::win::paths::local_app_data(),
                    "APPDATA" => crate::win::paths::roaming_app_data(),
                    "ProgramData" | "PROGRAMDATA" => crate::win::paths::program_data(),
                    "WINDIR" | "SystemRoot" => crate::win::paths::windows_dir(),
                    "USERPROFILE" => crate::win::paths::profile(),
                    _ => std::env::var_os(var).map(PathBuf::from),
                };
                root.map(|root| {
                    let mut path = root;
                    push_sub(&mut path, sub);
                    path
                })
            }
            Self::Windows { sub } => {
                crate::win::paths::windows_dir().map(|root| join_sub(root, sub))
            }
            Self::ProgramData { sub } => {
                crate::win::paths::program_data().map(|root| join_sub(root, sub))
            }
            Self::SystemDrive { sub } => {
                crate::win::paths::system_drive().map(|root| join_sub(root, sub))
            }
            Self::UserTemp => crate::win::paths::user_temp(),
            Self::DownloadFolder => crate::win::paths::downloads(),
            #[cfg(test)]
            Self::Literal(path) => Some(path.clone()),
        };

        path.map(expand_path).unwrap_or_default()
    }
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

fn expand_path(path: PathBuf) -> Vec<PathBuf> {
    let text = path.to_string_lossy();
    if text.contains('*') || text.contains('?') {
        let pattern = text.replace('\\', "/");
        return glob::glob(&pattern)
            .map(|entries| entries.filter_map(|entry| entry.ok()).collect())
            .unwrap_or_default();
    }

    if path.exists() {
        vec![path]
    } else {
        Vec::new()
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
