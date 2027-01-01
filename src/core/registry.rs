use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use crossbeam_channel::Sender;
use egui_phosphor::regular as ph;
use serde_json::json;
use windows_registry::{CURRENT_USER, Key, LOCAL_MACHINE};

use super::{journal::Journal, model::Risk};
use crate::config;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RegistryCategoryId {
    Uninstall,
    Startup,
    AppPaths,
    ComServers,
    SharedDlls,
    FileAssociations,
    InstallerFolders,
    Fonts,
    HelpFiles,
    AppEvents,
}

impl RegistryCategoryId {
    pub fn key(self) -> &'static str {
        match self {
            Self::Uninstall => "registry_uninstall",
            Self::Startup => "registry_startup",
            Self::AppPaths => "registry_app_paths",
            Self::ComServers => "registry_com_servers",
            Self::SharedDlls => "registry_shared_dlls",
            Self::FileAssociations => "registry_file_associations",
            Self::InstallerFolders => "registry_installer_folders",
            Self::Fonts => "registry_fonts",
            Self::HelpFiles => "registry_help_files",
            Self::AppEvents => "registry_app_events",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RegistryCategory {
    pub id: RegistryCategoryId,
    pub title: &'static str,
    pub summary: &'static str,
    pub icon: &'static str,
    pub risk: Risk,
    pub default_enabled: bool,
}

pub fn catalog() -> Vec<RegistryCategory> {
    vec![
        RegistryCategory {
            id: RegistryCategoryId::Uninstall,
            title: "Неверные записи деинсталляции",
            summary: "Осиротевшие ключи Uninstall",
            icon: ph::PACKAGE,
            risk: Risk::Caution,
            default_enabled: true,
        },
        RegistryCategory {
            id: RegistryCategoryId::Startup,
            title: "Неверные записи автозагрузки",
            summary: "Run и RunOnce с отсутствующими файлами",
            icon: ph::ROCKET_LAUNCH,
            risk: Risk::Caution,
            default_enabled: true,
        },
        RegistryCategory {
            id: RegistryCategoryId::AppPaths,
            title: "Неверные пути App Paths",
            summary: "Регистрация программ с отсутствующим exe",
            icon: ph::APP_WINDOW,
            risk: Risk::Caution,
            default_enabled: true,
        },
        RegistryCategory {
            id: RegistryCategoryId::ComServers,
            title: "Неверные COM/ActiveX",
            summary: "CLSID с отсутствующим InprocServer32/LocalServer32",
            icon: ph::PLUG,
            risk: Risk::Advanced,
            default_enabled: false,
        },
        RegistryCategory {
            id: RegistryCategoryId::SharedDlls,
            title: "SharedDLLs",
            summary: "Счётчики ссылок на отсутствующие DLL",
            icon: ph::SHARE_NETWORK,
            risk: Risk::Caution,
            default_enabled: true,
        },
        RegistryCategory {
            id: RegistryCategoryId::FileAssociations,
            title: "Ассоциации файлов",
            summary: "Команды открытия с отсутствующим exe",
            icon: ph::FILE,
            risk: Risk::Advanced,
            default_enabled: false,
        },
        RegistryCategory {
            id: RegistryCategoryId::InstallerFolders,
            title: "Installer/MUI",
            summary: "Записи Installer Folders с отсутствующими путями",
            icon: ph::PACKAGE,
            risk: Risk::Caution,
            default_enabled: false,
        },
        RegistryCategory {
            id: RegistryCategoryId::Fonts,
            title: "Шрифты",
            summary: "Записи шрифтов с отсутствующим файлом",
            icon: ph::TEXT_T,
            risk: Risk::Caution,
            default_enabled: false,
        },
        RegistryCategory {
            id: RegistryCategoryId::HelpFiles,
            title: "Файлы справки",
            summary: "Ссылки на отсутствующие .hlp/.chm",
            icon: ph::QUESTION,
            risk: Risk::Caution,
            default_enabled: false,
        },
        RegistryCategory {
            id: RegistryCategoryId::AppEvents,
            title: "Звуковые события",
            summary: "Схемы звуков с отсутствующими .wav",
            icon: ph::SPEAKER_HIGH,
            risk: Risk::Caution,
            default_enabled: false,
        },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RegistryHive {
    CurrentUser,
    LocalMachine,
}

impl RegistryHive {
    pub fn short(self) -> &'static str {
        match self {
            Self::CurrentUser => "HKCU",
            Self::LocalMachine => "HKLM",
        }
    }

    pub(crate) fn reg_name(self) -> &'static str {
        match self {
            Self::CurrentUser => "HKEY_CURRENT_USER",
            Self::LocalMachine => "HKEY_LOCAL_MACHINE",
        }
    }

    pub(crate) fn root(self) -> &'static Key {
        match self {
            Self::CurrentUser => CURRENT_USER,
            Self::LocalMachine => LOCAL_MACHINE,
        }
    }
}

#[derive(Debug, Clone)]
pub enum RegistryAction {
    DeleteValue {
        key_path: String,
        value_name: String,
    },
    DeleteKey {
        parent_path: String,
        subkey_name: String,
    },
}

#[derive(Debug, Clone)]
pub struct FindingRecheck {
    pub executable: PathBuf,
    /// Registry value to read again immediately before deletion.
    pub value_name: String,
    /// The command/data that was observed during the scan.
    pub expected: String,
    /// SharedDLLs and similar reference counts are DWORD, not strings.
    pub expected_dword: Option<u32>,
    /// Installer Folders store directory paths; `file_is_missing` treats any
    /// existing directory as missing, so use an existence check instead.
    pub is_directory: bool,
}

#[derive(Debug, Clone)]
pub struct RegistryFinding {
    pub category: RegistryCategoryId,
    pub hive: RegistryHive,
    pub title: String,
    pub detail: String,
    pub key_display: String,
    pub action: RegistryAction,
    /// A scan is only a snapshot. Re-check the executable and the command right
    /// before deleting so a program reinstalled in the meantime is not damaged.
    pub recheck: Option<FindingRecheck>,
    pub selected: bool,
    pub ignored: bool,
}

impl RegistryFinding {
    pub fn identity(&self) -> String {
        format!(
            "{}\\{}\\{}\\{}",
            self.category.key(),
            self.hive.short(),
            self.key_display.to_ascii_lowercase(),
            self.value_name().unwrap_or("").to_ascii_lowercase()
        )
    }
}

impl RegistryFinding {
    pub fn backup_target(&self) -> (RegistryHive, String) {
        match &self.action {
            RegistryAction::DeleteValue { key_path, .. } => (self.hive, key_path.clone()),
            RegistryAction::DeleteKey {
                parent_path,
                subkey_name,
            } => (self.hive, format!("{parent_path}\\{subkey_name}")),
        }
    }

    pub fn value_name(&self) -> Option<&str> {
        match &self.action {
            RegistryAction::DeleteValue { value_name, .. } => Some(value_name),
            RegistryAction::DeleteKey { .. } => None,
        }
    }
}

#[derive(Debug)]
pub enum RegistryScanEvent {
    Started {
        total: usize,
    },
    CategoryStarted {
        id: RegistryCategoryId,
    },
    CategoryFinished {
        findings: Vec<RegistryFinding>,
    },
    Finished {
        total_findings: usize,
        elapsed: Duration,
        cancelled: bool,
    },
    Failed(String),
}

pub fn spawn_scan(
    categories: Vec<RegistryCategoryId>,
    cancel: Arc<AtomicBool>,
    tx: Sender<RegistryScanEvent>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("chipclean-registry-scan".to_owned())
        .spawn(move || {
            let started = Instant::now();
            let total = categories.len();
            let mut total_findings = 0_usize;

            let _ = tx.send(RegistryScanEvent::Started { total });

            for id in categories {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }

                if tx.send(RegistryScanEvent::CategoryStarted { id }).is_err() {
                    return;
                }

                match scan_category(id, &cancel) {
                    Ok(findings) => {
                        total_findings += findings.len();
                        if tx
                            .send(RegistryScanEvent::CategoryFinished { findings })
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(RegistryScanEvent::Failed(err.to_string()));
                        return;
                    }
                }
            }

            let _ = tx.send(RegistryScanEvent::Finished {
                total_findings,
                elapsed: started.elapsed(),
                cancelled: cancel.load(Ordering::Relaxed),
            });
        })
        .expect("не удалось создать поток проверки реестра")
}

fn scan_category(id: RegistryCategoryId, cancel: &AtomicBool) -> Result<Vec<RegistryFinding>> {
    match id {
        RegistryCategoryId::Uninstall => Ok(scan_uninstall(cancel)),
        RegistryCategoryId::Startup => Ok(scan_startup(cancel)),
        RegistryCategoryId::AppPaths => Ok(scan_app_paths(cancel)),
        RegistryCategoryId::ComServers => Ok(scan_com_servers(cancel)),
        RegistryCategoryId::SharedDlls => Ok(scan_shared_dlls(cancel)),
        RegistryCategoryId::FileAssociations => Ok(scan_file_associations(cancel)),
        RegistryCategoryId::InstallerFolders => Ok(scan_installer_folders(cancel)),
        RegistryCategoryId::Fonts => Ok(scan_fonts(cancel)),
        RegistryCategoryId::HelpFiles => Ok(scan_help_files(cancel)),
        RegistryCategoryId::AppEvents => Ok(scan_app_events(cancel)),
    }
}

pub(crate) const STARTUP_KEYS: &[(RegistryHive, &str)] = &[
    (
        RegistryHive::CurrentUser,
        r"Software\Microsoft\Windows\CurrentVersion\Run",
    ),
    (
        RegistryHive::CurrentUser,
        r"Software\Microsoft\Windows\CurrentVersion\RunOnce",
    ),
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run",
    ),
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\RunOnce",
    ),
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run",
    ),
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\RunOnce",
    ),
];

const UNINSTALL_KEYS: &[(RegistryHive, &str)] = &[
    (
        RegistryHive::CurrentUser,
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
];

const APP_PATH_KEYS: &[(RegistryHive, &str)] = &[
    (
        RegistryHive::CurrentUser,
        r"Software\Microsoft\Windows\CurrentVersion\App Paths",
    ),
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths",
    ),
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths",
    ),
];

fn scan_startup(cancel: &AtomicBool) -> Vec<RegistryFinding> {
    let mut findings = Vec::new();

    for (hive, key_path) in STARTUP_KEYS {
        if cancel.load(Ordering::Relaxed) {
            break;
        }

        let Ok(key) = hive.root().open(*key_path) else {
            continue;
        };
        let Ok(values) = key.values() else {
            continue;
        };

        for (name, _) in values {
            if cancel.load(Ordering::Relaxed) {
                break;
            }

            let Ok(command) = key.get_string(&name) else {
                continue;
            };
            let Some(executable) = executable_path(&command) else {
                continue;
            };
            if !file_is_missing(&executable) {
                continue;
            }

            findings.push(RegistryFinding {
                category: RegistryCategoryId::Startup,
                hive: *hive,
                title: name.clone(),
                detail: format!("Не найден файл: {}", executable.display()),
                key_display: format!("{}\\{}", hive.short(), key_path),
                action: RegistryAction::DeleteValue {
                    key_path: (*key_path).to_owned(),
                    value_name: name.clone(),
                },
                recheck: Some(FindingRecheck {
                    executable: executable.clone(),
                    value_name: name,
                    expected: command,
                    expected_dword: None,
                    is_directory: false,
                }),
                selected: true,
                ignored: false,
            });
        }
    }

    findings
}

fn scan_uninstall(cancel: &AtomicBool) -> Vec<RegistryFinding> {
    let mut findings = Vec::new();

    for (hive, parent_path) in UNINSTALL_KEYS {
        if cancel.load(Ordering::Relaxed) {
            break;
        }

        let Ok(parent) = hive.root().open(*parent_path) else {
            continue;
        };
        let Ok(keys) = parent.keys() else {
            continue;
        };

        for subkey_name in keys {
            if cancel.load(Ordering::Relaxed) {
                break;
            }

            let Ok(subkey) = parent.open(&subkey_name) else {
                continue;
            };
            let Ok(display_name) = subkey.get_string("DisplayName") else {
                continue;
            };
            if display_name.trim().is_empty() {
                continue;
            }
            if is_one(&subkey, "SystemComponent") {
                continue;
            }
            if is_one(&subkey, "NoRemove") {
                continue;
            }
            if subkey.get_string("ParentKeyName").is_ok() {
                continue;
            }
            if let Ok(release_type) = subkey.get_string("ReleaseType") {
                let release_type = release_type.to_ascii_lowercase();
                if release_type.contains("update")
                    || release_type.contains("hotfix")
                    || release_type.contains("security")
                {
                    continue;
                }
            }

            let mut candidates = Vec::new();
            if let Ok(command) = subkey.get_string("UninstallString") {
                candidates.push(("UninstallString", command));
            }
            if let Ok(command) = subkey.get_string("QuietUninstallString") {
                candidates.push(("QuietUninstallString", command));
            }

            let mut observed = None;
            let mut executable_exists = false;
            for (value_name, command) in candidates {
                if command.to_ascii_lowercase().contains("windowsapps") {
                    continue;
                }
                let Some(executable) = executable_path(&command) else {
                    continue;
                };
                if !file_is_missing(&executable) {
                    executable_exists = true;
                    break;
                }
                if observed.is_none() {
                    observed = Some((value_name, command, executable));
                }
            }
            if executable_exists {
                continue;
            }

            // An existing install directory or display icon is evidence that
            // the program is still installed even if its uninstaller was moved.
            if has_existing_install_evidence(&subkey) {
                continue;
            }

            let Some((uninstall_value, command, executable)) = observed else {
                continue;
            };

            findings.push(RegistryFinding {
                category: RegistryCategoryId::Uninstall,
                hive: *hive,
                title: display_name,
                detail: format!("Не найден деинсталлятор: {}", executable.display()),
                key_display: format!("{}\\{}\\{}", hive.short(), parent_path, subkey_name),
                action: RegistryAction::DeleteKey {
                    parent_path: (*parent_path).to_owned(),
                    subkey_name,
                },
                recheck: Some(FindingRecheck {
                    executable: executable.clone(),
                    value_name: uninstall_value.to_owned(),
                    expected: command,
                    expected_dword: None,
                    is_directory: false,
                }),
                selected: true,
                ignored: false,
            });
        }
    }

    findings
}

fn scan_app_paths(cancel: &AtomicBool) -> Vec<RegistryFinding> {
    let mut findings = Vec::new();

    for (hive, parent_path) in APP_PATH_KEYS {
        if cancel.load(Ordering::Relaxed) {
            break;
        }

        let Ok(parent) = hive.root().open(*parent_path) else {
            continue;
        };
        let Ok(keys) = parent.keys() else {
            continue;
        };

        for subkey_name in keys {
            if cancel.load(Ordering::Relaxed) {
                break;
            }

            let Ok(subkey) = parent.open(&subkey_name) else {
                continue;
            };
            let Ok(default_value) = subkey.get_string("") else {
                continue;
            };
            let Some(executable) = executable_path(&default_value) else {
                continue;
            };
            if !file_is_missing(&executable) {
                continue;
            }

            findings.push(RegistryFinding {
                category: RegistryCategoryId::AppPaths,
                hive: *hive,
                title: subkey_name.clone(),
                detail: format!("Не найден файл: {}", executable.display()),
                key_display: format!("{}\\{}\\{}", hive.short(), parent_path, subkey_name),
                action: RegistryAction::DeleteKey {
                    parent_path: (*parent_path).to_owned(),
                    subkey_name,
                },
                recheck: Some(FindingRecheck {
                    executable: executable.clone(),
                    value_name: String::new(),
                    expected: default_value,
                    expected_dword: None,
                    is_directory: false,
                }),
                selected: true,
                ignored: false,
            });
        }
    }

    findings
}

const COM_CLSID_KEYS: &[(RegistryHive, &str)] = &[
    (RegistryHive::LocalMachine, r"SOFTWARE\Classes\CLSID"),
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\WOW6432Node\Classes\CLSID",
    ),
    (RegistryHive::CurrentUser, r"Software\Classes\CLSID"),
    (
        RegistryHive::CurrentUser,
        r"Software\Classes\WOW6432Node\CLSID",
    ),
];

const SHARED_DLL_KEYS: &[(RegistryHive, &str)] = &[
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\SharedDLLs",
    ),
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\SharedDLLs",
    ),
];

const CLASS_KEYS: &[(RegistryHive, &str)] = &[
    (RegistryHive::LocalMachine, r"SOFTWARE\Classes"),
    (RegistryHive::LocalMachine, r"SOFTWARE\WOW6432Node\Classes"),
    (RegistryHive::CurrentUser, r"Software\Classes"),
    (RegistryHive::CurrentUser, r"Software\Classes\WOW6432Node"),
];

const INSTALLER_FOLDER_KEYS: &[(RegistryHive, &str)] = &[
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Installer\Folders",
    ),
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Installer\Folders",
    ),
];

const HELP_KEYS: &[(RegistryHive, &str)] = &[
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Help",
    ),
    (
        RegistryHive::LocalMachine,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Help",
    ),
    (
        RegistryHive::CurrentUser,
        r"Software\Microsoft\Windows\CurrentVersion\Help",
    ),
];

#[allow(clippy::too_many_arguments)]
fn value_finding(
    category: RegistryCategoryId,
    hive: RegistryHive,
    key_path: &str,
    value_name: &str,
    executable: PathBuf,
    expected: String,
    expected_dword: Option<u32>,
    is_directory: bool,
    title: String,
    detail: String,
) -> RegistryFinding {
    RegistryFinding {
        category,
        hive,
        title,
        detail,
        key_display: format!(
            "{}\\{}\\{}",
            hive.short(),
            key_path,
            if value_name.is_empty() {
                "(По умолчанию)".to_owned()
            } else {
                value_name.to_owned()
            }
        ),
        action: RegistryAction::DeleteValue {
            key_path: key_path.to_owned(),
            value_name: value_name.to_owned(),
        },
        recheck: Some(FindingRecheck {
            executable,
            value_name: value_name.to_owned(),
            expected,
            expected_dword,
            is_directory,
        }),
        selected: true,
        ignored: false,
    }
}

fn scan_com_servers(cancel: &AtomicBool) -> Vec<RegistryFinding> {
    let mut findings = Vec::new();
    for (hive, class_path) in COM_CLSID_KEYS {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(parent) = hive.root().open(*class_path) else {
            continue;
        };
        let Ok(classes) = parent.keys() else {
            continue;
        };
        for clsid in classes {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Ok(clsid_key) = parent.open(&clsid) else {
                continue;
            };
            for server in ["InprocServer32", "LocalServer32", "InprocHandler32"] {
                let Ok(server_key) = clsid_key.open(server) else {
                    continue;
                };
                let Ok(command) = server_key.get_string("") else {
                    continue;
                };
                if command.trim().is_empty() {
                    continue;
                }
                let Some(executable) = executable_path(&command) else {
                    continue;
                };
                if !file_is_missing(&executable) {
                    continue;
                }
                let parent_path = format!("{class_path}\\{clsid}");
                findings.push(RegistryFinding {
                    category: RegistryCategoryId::ComServers,
                    hive: *hive,
                    title: format!("{clsid}\\{server}"),
                    detail: format!("Не найден COM-сервер: {}", executable.display()),
                    key_display: format!("{}\\{parent_path}\\{server}", hive.short()),
                    action: RegistryAction::DeleteKey {
                        parent_path,
                        subkey_name: server.to_owned(),
                    },
                    recheck: Some(FindingRecheck {
                        executable,
                        value_name: String::new(),
                        expected: command,
                        expected_dword: None,
                        is_directory: false,
                    }),
                    selected: true,
                    ignored: false,
                });
            }
        }
    }
    findings
}

fn scan_shared_dlls(cancel: &AtomicBool) -> Vec<RegistryFinding> {
    let mut findings = Vec::new();
    for (hive, key_path) in SHARED_DLL_KEYS {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(key) = hive.root().open(*key_path) else {
            continue;
        };
        let Ok(values) = key.values() else {
            continue;
        };
        for (name, _) in values {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Ok(count) = key.get_u32(&name) else {
                continue;
            };
            let expanded = expand_env(&name);
            let path = PathBuf::from(&expanded);
            if !path.is_absolute() || !file_is_missing(&path) {
                continue;
            }
            findings.push(value_finding(
                RegistryCategoryId::SharedDlls,
                *hive,
                key_path,
                &name,
                path.clone(),
                String::new(),
                Some(count),
                false,
                path.file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or(expanded),
                format!("Не найден файл: {}", path.display()),
            ));
        }
    }
    findings
}

fn scan_file_associations(cancel: &AtomicBool) -> Vec<RegistryFinding> {
    let mut findings = Vec::new();
    for (hive, classes_path) in CLASS_KEYS {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(classes) = hive.root().open(*classes_path) else {
            continue;
        };
        let Ok(extensions) = classes.keys() else {
            continue;
        };
        for extension in extensions {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if !extension.starts_with('.') {
                continue;
            }
            let Ok(extension_key) = classes.open(&extension) else {
                continue;
            };
            let Ok(prog_id) = extension_key.get_string("") else {
                continue;
            };
            let prog_id = prog_id.trim();
            if prog_id.is_empty() || prog_id.starts_with('?') {
                continue;
            }
            let command_path = format!("{prog_id}\\shell\\open\\command");
            let Ok(command_key) = classes.open(&command_path) else {
                continue;
            };
            let Ok(command) = command_key.get_string("") else {
                continue;
            };
            let Some(executable) = executable_path(&command) else {
                continue;
            };
            if !file_is_missing(&executable) {
                continue;
            }
            findings.push(value_finding(
                RegistryCategoryId::FileAssociations,
                *hive,
                &command_path,
                "",
                executable.clone(),
                command,
                None,
                false,
                extension.clone(),
                format!("Не найден обработчик: {}", executable.display()),
            ));
        }
    }
    findings
}

fn scan_installer_folders(cancel: &AtomicBool) -> Vec<RegistryFinding> {
    let mut findings = Vec::new();
    for (hive, key_path) in INSTALLER_FOLDER_KEYS {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(key) = hive.root().open(*key_path) else {
            continue;
        };
        let Ok(values) = key.values() else {
            continue;
        };
        for (name, _) in values {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let expanded = expand_env(&name);
            let path = PathBuf::from(&expanded);
            if !path.is_absolute() || !path_is_missing(&path) {
                continue;
            }
            let expected = key.get_string(&name).unwrap_or_default();
            findings.push(value_finding(
                RegistryCategoryId::InstallerFolders,
                *hive,
                key_path,
                &name,
                path.clone(),
                expected,
                None,
                true,
                path.file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or(expanded),
                format!("Не найден путь: {}", path.display()),
            ));
        }
    }
    findings
}

fn scan_fonts(cancel: &AtomicBool) -> Vec<RegistryFinding> {
    let mut findings = Vec::new();
    let Some(windows) = crate::win::paths::windows_dir() else {
        return findings;
    };
    let font_dir = windows.join("Fonts");
    let keys = [
        (
            RegistryHive::LocalMachine,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts",
        ),
        (
            RegistryHive::CurrentUser,
            r"Software\Microsoft\Windows NT\CurrentVersion\Fonts",
        ),
    ];
    for (hive, key_path) in keys {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(key) = hive.root().open(key_path) else {
            continue;
        };
        let Ok(values) = key.values() else {
            continue;
        };
        for (name, _) in values {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Ok(value) = key.get_string(&name) else {
                continue;
            };
            let value = value.trim();
            let lower = value.to_ascii_lowercase();
            if value.is_empty()
                || !(lower.ends_with(".ttf")
                    || lower.ends_with(".otf")
                    || lower.ends_with(".ttc")
                    || lower.ends_with(".fon")
                    || lower.ends_with(".fot"))
            {
                continue;
            }
            let expanded = expand_env(value);
            let path = if Path::new(&expanded).is_absolute() {
                PathBuf::from(expanded)
            } else {
                font_dir.join(expanded)
            };
            if !file_is_missing(&path) {
                continue;
            }
            findings.push(value_finding(
                RegistryCategoryId::Fonts,
                hive,
                key_path,
                &name,
                path.clone(),
                value.to_owned(),
                None,
                false,
                name.clone(),
                format!("Не найден файл шрифта: {}", path.display()),
            ));
        }
    }
    findings
}

fn scan_help_files(cancel: &AtomicBool) -> Vec<RegistryFinding> {
    let mut findings = Vec::new();
    for (hive, key_path) in HELP_KEYS {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(key) = hive.root().open(*key_path) else {
            continue;
        };
        let Ok(values) = key.values() else {
            continue;
        };
        for (name, _) in values {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Ok(value) = key.get_string(&name) else {
                continue;
            };
            let value = value.trim();
            let lower = value.to_ascii_lowercase();
            if value.is_empty()
                || !(Path::new(value).is_absolute()
                    || lower.ends_with(".hlp")
                    || lower.ends_with(".chm"))
            {
                continue;
            }
            let path = PathBuf::from(expand_env(value));
            if !path.is_absolute() || !file_is_missing(&path) {
                continue;
            }
            findings.push(value_finding(
                RegistryCategoryId::HelpFiles,
                *hive,
                key_path,
                &name,
                path.clone(),
                value.to_owned(),
                None,
                false,
                name.clone(),
                format!("Не найден файл справки: {}", path.display()),
            ));
        }
    }
    findings
}

fn scan_app_events(cancel: &AtomicBool) -> Vec<RegistryFinding> {
    let mut findings = Vec::new();
    let root_path = r"AppEvents\Schemes\Apps";
    if RegistryHive::CurrentUser.root().open(root_path).is_err() {
        return findings;
    }
    let mut queue = std::collections::VecDeque::from([root_path.to_owned()]);
    let mut visited = 0_usize;

    while let Some(path) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed) || visited >= 10_000 {
            break;
        }
        visited += 1;
        let Ok(key) = RegistryHive::CurrentUser.root().open(&path) else {
            continue;
        };
        if let Ok(values) = key.values() {
            for (name, _) in values {
                let Ok(value) = key.get_string(&name) else {
                    continue;
                };
                let value = value.trim();
                if !value.to_ascii_lowercase().ends_with(".wav") {
                    continue;
                }
                let file = PathBuf::from(expand_env(value));
                if !file.is_absolute() || !file_is_missing(&file) {
                    continue;
                }
                findings.push(value_finding(
                    RegistryCategoryId::AppEvents,
                    RegistryHive::CurrentUser,
                    &path,
                    &name,
                    file.clone(),
                    value.to_owned(),
                    None,
                    false,
                    name.clone(),
                    format!("Не найден звуковой файл: {}", file.display()),
                ));
            }
        }
        if let Ok(keys) = key.keys() {
            for child in keys {
                queue.push_back(join_path(&path, &child));
            }
        }
    }
    findings
}

fn executable_path(command: &str) -> Option<PathBuf> {
    let command = command.trim();
    if command.is_empty() {
        return None;
    }

    let raw = if let Some(rest) = command.strip_prefix('"') {
        rest.split('"').next().unwrap_or_default().to_owned()
    } else {
        let first = command.split_whitespace().next().unwrap_or_default();
        if Path::new(first).extension().is_some() {
            first.to_owned()
        } else {
            unquoted_executable(command)?.to_owned()
        }
    };
    if raw.is_empty() {
        return None;
    }

    let expanded = expand_env(&raw);
    let expanded = expanded.strip_prefix(r"\\?\").unwrap_or(&expanded);
    let path = PathBuf::from(expanded);

    if !path.is_absolute() || path.extension().is_none() {
        return None;
    }
    if path.to_string_lossy().starts_with(r"\\") {
        return None;
    }
    if let Some(root) = path.ancestors().last()
        && !root.exists()
    {
        return None;
    }

    Some(path)
}

/// Unquoted paths with spaces are common in `UninstallString`. Find the first
/// executable-looking token instead of blindly taking the first word.
fn unquoted_executable(command: &str) -> Option<&str> {
    let lower = command.to_ascii_lowercase();
    let mut best = None;
    for extension in [".exe", ".com", ".bat", ".cmd"] {
        if let Some(position) = lower.find(extension) {
            let end = position + extension.len();
            best = Some(best.map_or(end, |current: usize| current.min(end)));
        }
    }
    let end = best?;
    let candidate = command[..end].trim();
    (!candidate.is_empty()).then_some(candidate)
}

fn is_one(key: &Key, name: &str) -> bool {
    key.get_u32(name).ok() == Some(1)
        || key
            .get_string(name)
            .ok()
            .is_some_and(|value| value.trim() == "1")
}

fn has_existing_install_evidence(key: &Key) -> bool {
    if let Ok(location) = key.get_string("InstallLocation") {
        let location = expand_env(location.trim().trim_matches('"').trim());
        if !location.is_empty() && Path::new(&location).is_dir() {
            return true;
        }
    }

    if let Ok(icon) = key.get_string("DisplayIcon") {
        let icon = icon.trim();
        let icon = icon.strip_prefix('"').unwrap_or(icon);
        let icon = icon.split(',').next().unwrap_or(icon).trim();
        let icon = expand_env(icon.trim_matches('"').trim());
        if !icon.is_empty() && Path::new(&icon).is_file() {
            return true;
        }
    }

    false
}

fn path_is_missing(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(_) => false,
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => false,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

fn file_is_missing(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(metadata) => !metadata.is_file(),
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => false,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

fn join_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}\\{name}")
    }
}

fn expand_env(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find('%') {
        output.push_str(&rest[..start]);
        let after = &rest[start + 1..];

        if let Some(end) = after.find('%') {
            let name = &after[..end];
            if name.is_empty() {
                output.push_str("%%");
            } else if let Some(value) = std::env::var_os(name) {
                output.push_str(&value.to_string_lossy());
            } else {
                output.push('%');
                output.push_str(name);
                output.push('%');
            }
            rest = &after[end + 1..];
        } else {
            output.push('%');
            output.push_str(after);
            rest = "";
        }
    }

    output.push_str(rest);
    output
}

#[derive(Debug, Clone)]
pub struct RegistryBackup {
    pub dir: PathBuf,
    pub files: Vec<PathBuf>,
}

#[derive(Debug)]
pub enum RegistryCleanEvent {
    Started {
        total: usize,
    },
    BackupCreated {
        dir: PathBuf,
    },
    Progress {
        done: usize,
        total: usize,
        deleted: usize,
        errors: usize,
        current: String,
        backup_dir: PathBuf,
    },
    Finished {
        deleted: usize,
        errors: usize,
        elapsed: Duration,
        cancelled: bool,
        backup_dir: PathBuf,
    },
    Failed(String),
}

pub fn spawn_clean(
    findings: Vec<RegistryFinding>,
    cancel: Arc<AtomicBool>,
    tx: Sender<RegistryCleanEvent>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("chipclean-registry-clean".to_owned())
        .spawn(move || {
            let started = Instant::now();
            let total = findings.len();
            let _ = tx.send(RegistryCleanEvent::Started { total });

            let mut journal = match Journal::open() {
                Ok(journal) => journal,
                Err(err) => {
                    let _ = tx.send(RegistryCleanEvent::Failed(format!(
                        "Не удалось открыть журнал операций: {err}"
                    )));
                    return;
                }
            };

            if let Err(err) = journal.record(json!({
                "ts": timestamp(),
                "event": "registry_cleanup_started",
                "findings": total,
            })) {
                let _ = tx.send(RegistryCleanEvent::Failed(format!(
                    "Не удалось записать начало очистки: {err}"
                )));
                return;
            }

            let backup = match create_backup(&findings, &config::backups_dir()) {
                Ok(backup) => backup,
                Err(err) => {
                    let _ = journal.record(json!({
                        "ts": timestamp(),
                        "event": "registry_backup_failed",
                        "error": err.to_string(),
                    }));
                    let _ = tx.send(RegistryCleanEvent::Failed(format!(
                        "Не удалось создать .reg-бэкап; очистка отменена: {err}"
                    )));
                    return;
                }
            };

            if let Err(err) = journal.record(json!({
                "ts": timestamp(),
                "event": "registry_backup",
                "dir": backup.dir.to_string_lossy(),
                "files": backup.files.len(),
            })) {
                let _ = tx.send(RegistryCleanEvent::Failed(format!(
                    "Не удалось записать журнал бэкапа: {err}"
                )));
                return;
            }

            let _ = tx.send(RegistryCleanEvent::BackupCreated {
                dir: backup.dir.clone(),
            });

            let mut deleted = 0_usize;
            let mut errors = 0_usize;
            let mut cancelled = false;

            for (index, finding) in findings.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }

                let result = delete_finding(finding);
                match &result {
                    Ok(()) => {
                        deleted += 1;
                        if let Err(err) = journal.record(json!({
                            "ts": timestamp(),
                            "event": "registry_delete",
                            "category": finding.category.key(),
                            "hive": finding.hive.short(),
                            "key": &finding.key_display,
                            "value": finding.value_name(),
                            "result": "ok",
                        })) {
                            let _ = tx.send(RegistryCleanEvent::Failed(format!(
                                "Журнал операций недоступен: {err}"
                            )));
                            return;
                        }
                    }
                    Err(err) => {
                        errors += 1;
                        if let Err(journal_err) = journal.record(json!({
                            "ts": timestamp(),
                            "event": "registry_delete",
                            "category": finding.category.key(),
                            "hive": finding.hive.short(),
                            "key": &finding.key_display,
                            "value": finding.value_name(),
                            "result": "error",
                            "error": err.to_string(),
                        })) {
                            let _ = tx.send(RegistryCleanEvent::Failed(format!(
                                "Журнал операций недоступен: {journal_err}"
                            )));
                            return;
                        }
                    }
                }

                let _ = tx.send(RegistryCleanEvent::Progress {
                    done: index + 1,
                    total,
                    deleted,
                    errors,
                    current: finding.key_display.clone(),
                    backup_dir: backup.dir.clone(),
                });
            }

            let _ = journal.record(json!({
                "ts": timestamp(),
                "event": "registry_cleanup_finished",
                "deleted": deleted,
                "errors": errors,
                "cancelled": cancelled,
                "elapsed_ms": started.elapsed().as_millis(),
            }));
            let _ = journal.flush();

            let _ = tx.send(RegistryCleanEvent::Finished {
                deleted,
                errors,
                elapsed: started.elapsed(),
                cancelled,
                backup_dir: backup.dir,
            });
        })
        .expect("не удалось создать поток очистки реестра")
}

fn create_backup(findings: &[RegistryFinding], base: &Path) -> Result<RegistryBackup> {
    let dir = base.join(format!(
        "registry-{}",
        Utc::now().format("%Y%m%d-%H%M%S-%3f")
    ));
    fs::create_dir_all(&dir).with_context(|| format!("не удалось создать {}", dir.display()))?;

    let mut exported = std::collections::BTreeMap::<String, PathBuf>::new();

    for finding in findings {
        let (hive, key_path) = finding.backup_target();
        let full = format!("{}\\{}", hive.reg_name(), key_path);
        if exported.contains_key(&full) {
            continue;
        }

        let filename = format!(
            "{:03}-{}.reg",
            exported.len() + 1,
            sanitize_filename(&key_path)
        );
        let recurse = matches!(finding.action, RegistryAction::DeleteKey { .. });
        let path = export_key_to(hive, &key_path, &dir, filename, recurse)?;
        exported.insert(full, path);
    }

    Ok(RegistryBackup {
        dir,
        files: exported.into_values().collect(),
    })
}

pub(crate) fn export_registry_key(
    hive: RegistryHive,
    key_path: &str,
    base_dir: &Path,
    tag: &str,
) -> Result<PathBuf> {
    let dir = base_dir.join(format!("{tag}-{}", Utc::now().format("%Y%m%d-%H%M%S-%3f")));
    fs::create_dir_all(&dir).with_context(|| format!("не удалось создать {}", dir.display()))?;

    let filename = format!(
        "{}-{}.reg",
        sanitize_filename(tag),
        sanitize_filename(key_path)
    );
    export_key_to(hive, key_path, &dir, filename, true)
}

fn export_key_to(
    hive: RegistryHive,
    key_path: &str,
    dir: &Path,
    filename: String,
    recurse: bool,
) -> Result<PathBuf> {
    let full = format!("{}\\{}", hive.reg_name(), key_path);
    let path = dir.join(filename);
    let text = crate::core::registry_export::export_key_text(
        hive.root(),
        hive.reg_name(),
        key_path,
        recurse,
    )
    .with_context(|| format!("не удалось сформировать экспорт для {full}"))?;
    let encoded = crate::core::registry_export::encode_reg_file(&text);
    crate::core::fs_atomic::write_bytes_atomic(&path, &encoded)
        .with_context(|| format!("не удалось записать экспорт в {}", path.display()))?;
    Ok(path)
}

fn delete_finding(finding: &RegistryFinding) -> Result<()> {
    verify_finding(finding)?;

    match &finding.action {
        RegistryAction::DeleteValue {
            key_path,
            value_name,
        } => {
            let key = finding
                .hive
                .root()
                .options()
                .read()
                .write()
                .open(key_path)
                .map_err(|err| anyhow!("не удалось открыть {}: {err}", finding.key_display))?;
            key.remove_value(value_name)
                .map_err(|err| anyhow!("не удалось удалить значение: {err}"))?;
        }
        RegistryAction::DeleteKey {
            parent_path,
            subkey_name,
        } => {
            let parent = finding
                .hive
                .root()
                .options()
                .read()
                .write()
                .open(parent_path)
                .map_err(|err| anyhow!("не удалось открыть {}: {err}", finding.key_display))?;
            parent
                .remove_tree(subkey_name)
                .map_err(|err| anyhow!("не удалось удалить ключ: {err}"))?;
        }
    }

    Ok(())
}

fn verify_finding(finding: &RegistryFinding) -> Result<()> {
    let Some(recheck) = &finding.recheck else {
        return Ok(());
    };

    let still_missing = if recheck.is_directory {
        path_is_missing(&recheck.executable)
    } else {
        file_is_missing(&recheck.executable)
    };
    if !still_missing {
        bail!(
            "{}: файл или каталог снова существует; запись не удалена",
            recheck.executable.display()
        );
    }

    if finding.category == RegistryCategoryId::Uninstall
        && let RegistryAction::DeleteKey {
            parent_path,
            subkey_name,
        } = &finding.action
        && let Ok(parent) = finding.hive.root().open(parent_path)
        && let Ok(key) = parent.open(subkey_name)
    {
        if has_existing_install_evidence(&key) {
            bail!(
                "{}: появились признаки установленной программы; удаление отменено",
                finding.key_display
            );
        }
        for name in ["UninstallString", "QuietUninstallString"] {
            if let Ok(command) = key.get_string(name)
                && let Some(executable) = executable_path(&command)
                && !file_is_missing(&executable)
            {
                bail!(
                    "{}: деинсталлятор снова доступен ({}); удаление отменено",
                    finding.key_display,
                    executable.display()
                );
            }
        }
    }

    let key_for_recheck = match &finding.action {
        RegistryAction::DeleteValue { key_path, .. } => finding.hive.root().open(key_path),
        RegistryAction::DeleteKey {
            parent_path,
            subkey_name,
        } => finding
            .hive
            .root()
            .open(parent_path)
            .and_then(|parent| parent.open(subkey_name)),
    };
    let key_for_recheck = key_for_recheck.map_err(|err| {
        anyhow!(
            "{}: запись изменилась или стала недоступна ({err}); удаление отменено",
            finding.key_display
        )
    })?;

    if let Some(expected) = recheck.expected_dword {
        let current = key_for_recheck
            .get_u32(&recheck.value_name)
            .map_err(|err| {
                anyhow!(
                    "{}: не удалось перечитать счётчик ({err}); удаление отменено",
                    finding.key_display
                )
            })?;
        if current != expected {
            bail!(
                "{}: счётчик изменился после проверки; удаление отменено",
                finding.key_display
            );
        }
    } else {
        let current = key_for_recheck
            .get_string(&recheck.value_name)
            .map_err(|err| {
                anyhow!(
                    "{}: запись изменилась или стала недоступна ({err}); удаление отменено",
                    finding.key_display
                )
            })?;
        if current != recheck.expected {
            bail!(
                "{}: команда изменилась после проверки; удаление отменено",
                finding.key_display
            );
        }
    }

    Ok(())
}

fn sanitize_filename(path: &str) -> String {
    let mut output: String = path
        .chars()
        .map(|ch| match ch {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            _ => ch,
        })
        .take(100)
        .collect();

    if output.is_empty() {
        output.push_str("key");
    }

    output
}

fn timestamp() -> String {
    Utc::now().to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_registry::CURRENT_USER;

    #[test]
    fn extracts_executable_from_startup_command() {
        let parsed = executable_path(r#""C:\Program Files\App\app.exe" --min"#);
        assert_eq!(parsed, Some(PathBuf::from(r"C:\Program Files\App\app.exe")));

        assert_eq!(executable_path("MsiExec.exe /X{123}"), None);
        assert_eq!(
            executable_path("rundll32.exe shell32.dll,Control_RunDLL"),
            None
        );
        assert_eq!(
            executable_path(r"C:\Program Files\App\uninstall.exe /S"),
            Some(PathBuf::from(r"C:\Program Files\App\uninstall.exe"))
        );
        assert_eq!(
            executable_path(r#""C:\Program Files\App\uninstall.exe" /S"#),
            Some(PathBuf::from(r"C:\Program Files\App\uninstall.exe"))
        );
    }

    #[test]
    fn expands_environment_variables() {
        let expanded = expand_env(r"%WINDIR%\System32\notepad.exe");
        assert!(!expanded.contains('%'));
        assert!(expanded.to_lowercase().ends_with(r"\system32\notepad.exe"));
    }

    #[test]
    fn backs_up_and_deletes_a_test_value() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanTest-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let test_path = format!(r"Software\ChipCleanTests\{unique}");

        let key = CURRENT_USER.create(&test_path).unwrap();
        key.set_string("RemoveMe", "bye").unwrap();
        key.set_string("KeepMe", "stay").unwrap();

        let finding = RegistryFinding {
            category: RegistryCategoryId::Startup,
            hive: RegistryHive::CurrentUser,
            title: "RemoveMe".to_owned(),
            detail: "test".to_owned(),
            key_display: format!("HKCU\\{test_path}"),
            action: RegistryAction::DeleteValue {
                key_path: test_path.clone(),
                value_name: "RemoveMe".to_owned(),
            },
            recheck: None,
            selected: true,
            ignored: false,
        };

        let backup_dir = tempfile::tempdir().unwrap();
        let backup = create_backup(std::slice::from_ref(&finding), backup_dir.path()).unwrap();
        assert!(backup.dir.is_dir());
        assert_eq!(backup.files.len(), 1);
        assert!(backup.files[0].metadata().unwrap().len() > 0);

        delete_finding(&finding).unwrap();

        let reopened = CURRENT_USER.open(&test_path).unwrap();
        assert!(reopened.get_string("RemoveMe").is_err());
        assert_eq!(reopened.get_string("KeepMe").unwrap(), "stay");

        drop(reopened);
        drop(key);
        let _ = CURRENT_USER.remove_tree(&test_path);
    }

    #[test]
    fn detects_missing_files_conservatively() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("present.exe");
        std::fs::write(&present, b"exe").unwrap();

        assert!(!file_is_missing(&present));
        assert!(file_is_missing(&dir.path().join("missing.exe")));
        assert!(file_is_missing(dir.path()));
    }

    #[test]
    fn refuses_to_delete_a_reappeared_program() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanRecheck-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let test_path = format!(r"Software\ChipCleanTests\{unique}");
        let key = CURRENT_USER.create(&test_path).unwrap();
        key.set_string("RemoveMe", "C:\\Temp\\app.exe").unwrap();
        drop(key);

        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("app.exe");
        std::fs::write(&executable, b"exe").unwrap();
        let finding = RegistryFinding {
            category: RegistryCategoryId::Startup,
            hive: RegistryHive::CurrentUser,
            title: "RemoveMe".to_owned(),
            detail: "test".to_owned(),
            key_display: format!("HKCU\\{test_path}"),
            action: RegistryAction::DeleteValue {
                key_path: test_path.clone(),
                value_name: "RemoveMe".to_owned(),
            },
            recheck: Some(FindingRecheck {
                executable,
                value_name: "RemoveMe".to_owned(),
                expected: "C:\\Temp\\app.exe".to_owned(),
                expected_dword: None,
                is_directory: false,
            }),
            selected: true,
            ignored: false,
        };

        assert!(delete_finding(&finding).is_err());
        let key = CURRENT_USER.open(&test_path).unwrap();
        assert_eq!(key.get_string("RemoveMe").unwrap(), "C:\\Temp\\app.exe");
        drop(key);
        let _ = CURRENT_USER.remove_tree(&test_path);
    }

    #[test]
    fn refuses_to_delete_when_the_command_changed() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanRecheckCommand-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let test_path = format!(r"Software\ChipCleanTests\{unique}");
        let key = CURRENT_USER.create(&test_path).unwrap();
        key.set_string("RemoveMe", "C:\\Temp\\new.exe").unwrap();
        drop(key);

        let dir = tempfile::tempdir().unwrap();
        let finding = RegistryFinding {
            category: RegistryCategoryId::Startup,
            hive: RegistryHive::CurrentUser,
            title: "RemoveMe".to_owned(),
            detail: "test".to_owned(),
            key_display: format!("HKCU\\{test_path}"),
            action: RegistryAction::DeleteValue {
                key_path: test_path.clone(),
                value_name: "RemoveMe".to_owned(),
            },
            recheck: Some(FindingRecheck {
                executable: dir.path().join("missing.exe"),
                value_name: "RemoveMe".to_owned(),
                expected: "C:\\Temp\\old.exe".to_owned(),
                expected_dword: None,
                is_directory: false,
            }),
            selected: true,
            ignored: false,
        };

        assert!(delete_finding(&finding).is_err());
        let key = CURRENT_USER.open(&test_path).unwrap();
        assert_eq!(key.get_string("RemoveMe").unwrap(), "C:\\Temp\\new.exe");
        drop(key);
        let _ = CURRENT_USER.remove_tree(&test_path);
    }

    #[test]
    #[ignore = "reads the live registry"]
    fn deep_scan_categories_read_live_registry() {
        let cancel = AtomicBool::new(false);
        let scanners: [fn(&AtomicBool) -> Vec<RegistryFinding>; 7] = [
            scan_com_servers,
            scan_shared_dlls,
            scan_file_associations,
            scan_installer_folders,
            scan_fonts,
            scan_help_files,
            scan_app_events,
        ];
        for scanner in scanners {
            let findings = scanner(&cancel);
            eprintln!("findings: {}", findings.len());
        }
    }

    #[test]
    fn reads_default_registry_value() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanDefault-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let test_path = format!(r"Software\ChipCleanTests\{unique}");
        let key = CURRENT_USER.create(&test_path).unwrap();

        key.set_string("", r"C:\Windows\System32\notepad.exe")
            .unwrap();
        assert_eq!(
            key.get_string("").unwrap(),
            r"C:\Windows\System32\notepad.exe"
        );

        drop(key);
        let _ = CURRENT_USER.remove_tree(&test_path);
    }
}
