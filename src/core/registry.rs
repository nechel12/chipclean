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

use super::{
    journal::Journal,
    model::Risk,
    registry_editor::RegistryView,
    registry_policy::{Actor, BoundView, LiveConsent},
};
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

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// Whole-key backups do not yet preserve the original security
    /// descriptor. Keep such findings visible, but do not delete them.
    pub fn actionable(&self) -> bool {
        matches!(self.action, RegistryAction::DeleteValue { .. })
    }

    pub fn cleanup_selected(&self) -> bool {
        self.actionable() && self.selected && !self.ignored
    }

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

/// Reconstruct the automatic scanner's target set. A label, a user's selection
/// or a path starting with "Software" is not authority to change a value.
fn catalogued_value(f: &RegistryFinding) -> bool {
    let RegistryAction::DeleteValue {
        key_path,
        value_name,
    } = &f.action
    else {
        return false;
    };
    let Some(recheck) = &f.recheck else {
        return false;
    };
    if recheck.value_name != *value_name
        || crate::core::registry_export::check_value_name(value_name).is_err()
        || key_path
            .split('\\')
            .any(|p| p.is_empty() || matches!(p, "." | "..") || p.contains(['/', '\0', '\r', '\n']))
    {
        return false;
    }
    let is_key = |keys: &[(RegistryHive, &str)]| {
        keys.iter()
            .any(|&(h, k)| h == f.hive && key_path.eq_ignore_ascii_case(k))
    };
    match f.category {
        RegistryCategoryId::Startup => is_key(STARTUP_KEYS),
        RegistryCategoryId::SharedDlls => is_key(SHARED_DLL_KEYS),
        RegistryCategoryId::InstallerFolders => is_key(INSTALLER_FOLDER_KEYS),
        RegistryCategoryId::HelpFiles => is_key(HELP_KEYS),
        RegistryCategoryId::Fonts => {
            key_path.eq_ignore_ascii_case(r"Software\Microsoft\Windows NT\CurrentVersion\Fonts")
        }
        RegistryCategoryId::AppEvents => {
            f.hive == RegistryHive::CurrentUser && {
                let path = key_path.to_ascii_lowercase();
                path == r"appevents\schemes\apps" || path.starts_with("appevents\\schemes\\apps\\")
            }
        }
        RegistryCategoryId::FileAssociations => {
            value_name.is_empty()
                && CLASS_KEYS.iter().any(|&(h, root)| {
                    if h != f.hive {
                        return false;
                    }
                    let mut pieces = key_path.split('\\');
                    if !root
                        .split('\\')
                        .all(|c| pieces.next().is_some_and(|s| s.eq_ignore_ascii_case(c)))
                    {
                        return false;
                    }
                    pieces.next().is_some_and(|p| !p.starts_with('?'))
                        && ["shell", "open", "command"]
                            .iter()
                            .all(|c| pieces.next().is_some_and(|s| s.eq_ignore_ascii_case(c)))
                        && pieces.next().is_none()
                })
        }
        RegistryCategoryId::Uninstall
        | RegistryCategoryId::AppPaths
        | RegistryCategoryId::ComServers => false,
    }
}

pub(crate) fn selection_issue(actor: Option<&Actor>, f: &RegistryFinding) -> Option<&'static str> {
    use crate::{core::registry_policy, i18n::tr};
    if !f.actionable() {
        return Some(tr(
            "Удаление раздела отключено: .reg не сохраняет все права и данные.",
            "Whole-key deletion is disabled: .reg cannot preserve all permissions and data.",
        ));
    }
    let Some(actor) = actor else {
        return Some(registry_policy::no_actor());
    };
    if f.hive != actor.auto_hive() {
        return Some(registry_policy::no_auto(f.hive));
    }
    if !catalogued_value(f) {
        return Some(tr(
            "Автоматическое изменение вне проверенного каталога недоступно.",
            "Automatic changes outside the verified catalogue are unavailable.",
        ));
    }
    None
}

#[derive(Clone, Debug)]
pub(crate) struct CleanupPlan {
    authority: BoundView,
    findings: Vec<RegistryFinding>,
}

impl CleanupPlan {
    pub(crate) fn bind(actor: &Actor, findings: Vec<RegistryFinding>) -> Result<Self> {
        if findings.is_empty() {
            bail!(crate::i18n::tr(
                "Не выбрано ни одного значения реестра.",
                "No registry values selected."
            ));
        }
        let mut identities = std::collections::BTreeSet::new();
        for f in &findings {
            if let Some(reason) = selection_issue(Some(actor), f) {
                bail!(reason);
            }
            if !f.cleanup_selected()
                || !identities.insert((
                    f.hive,
                    f.backup_target().1.to_lowercase(),
                    f.value_name().map(str::to_lowercase),
                ))
            {
                bail!(crate::i18n::tr(
                    "В выборе есть устаревшие, игнорируемые или повторяющиеся записи.",
                    "Registry selection is stale, ignored or duplicated."
                ));
            }
        }
        Ok(Self {
            authority: BoundView::new(actor.clone(), RegistryView::Native.concrete())?,
            findings,
        })
    }
    pub(crate) fn selected(&self) -> &[RegistryFinding] {
        &self.findings
    }
    pub(crate) fn recheck(&self) -> Result<()> {
        self.authority
            .verify(Actor::current(), RegistryView::Native.concrete())
    }
}

/// A digest alone proves the bytes, not who consented to their inverse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UndoReceipt {
    authority: BoundView,
    digest: crate::core::hash::Sha256Digest,
}

impl UndoReceipt {
    #[cfg(test)]
    pub(crate) fn fixture(digest: crate::core::hash::Sha256Digest) -> Self {
        Self {
            authority: BoundView::new(Actor::fixture_user(), RegistryView::Native.concrete())
                .unwrap(),
            digest,
        }
    }

    pub(crate) fn verify_current(&self) -> Result<()> {
        self.authority
            .verify(Actor::current(), RegistryView::Native.concrete())
    }
    pub(crate) fn scope_label(&self) -> String {
        format!(
            "{} · {}",
            self.authority.actor.auto_hive().short(),
            self.authority.view.label()
        )
    }
}

#[derive(Debug)]
pub enum RegistryScanEvent {
    Started {
        total: usize,
        actor: Option<Actor>,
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
        actor: Option<Actor>,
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

            let actor = Actor::current().ok();
            let _ = tx.send(RegistryScanEvent::Started {
                total,
                actor: actor.clone(),
            });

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
                actor: actor.filter(|a| a.check_against(Actor::current()).is_ok()),
                elapsed: started.elapsed(),
                cancelled: cancel.load(Ordering::Relaxed),
            });
        })
        .expect("не удалось создать поток проверки реестра")
}

fn scan_category(id: RegistryCategoryId, cancel: &AtomicBool) -> Result<Vec<RegistryFinding>> {
    let mut findings = match id {
        RegistryCategoryId::Uninstall => scan_uninstall(cancel),
        RegistryCategoryId::Startup => scan_startup(cancel),
        RegistryCategoryId::AppPaths => scan_app_paths(cancel),
        RegistryCategoryId::ComServers => scan_com_servers(cancel),
        RegistryCategoryId::SharedDlls => scan_shared_dlls(cancel),
        RegistryCategoryId::FileAssociations => scan_file_associations(cancel),
        RegistryCategoryId::InstallerFolders => scan_installer_folders(cancel),
        RegistryCategoryId::Fonts => scan_fonts(cancel),
        RegistryCategoryId::HelpFiles => scan_help_files(cancel),
        RegistryCategoryId::AppEvents => scan_app_events(cancel),
    };
    deduplicate_findings(&mut findings);
    for finding in &mut findings {
        if !finding.actionable() {
            finding.selected = false;
        }
    }
    Ok(findings)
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
            let Some((uninstall_value, command, executable)) = missing_uninstaller(&subkey) else {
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
            let Some(executable) = registry_file_path(&default_value) else {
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
                if server == "LocalServer32" && !local_server_can_remove(&clsid_key, &server_key) {
                    continue;
                }
                let Ok(command) = server_key.get_string("") else {
                    continue;
                };
                if command.trim().is_empty() {
                    continue;
                }
                let Some(executable) = (if server == "LocalServer32" {
                    executable_path(&command)
                } else {
                    registry_file_path(&command)
                }) else {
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
            let Some(path) = local_absolute_path(&expanded) else {
                continue;
            };
            if !file_is_missing(&path) {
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
            if prog_id.is_empty() || prog_id.starts_with('?') || prog_id.contains(['\\', '/']) {
                continue;
            }
            let command_path = association_command_path(classes_path, prog_id);
            let Ok(command_key) = hive.root().open(&command_path) else {
                continue;
            };
            if !matches!(
                optional_registry_string(&command_key, "DelegateExecute"),
                Ok(None)
            ) {
                // A delegated handler can remain functional even when its
                // default command is missing.
                continue;
            }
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
            let Some(path) = local_absolute_path(&expanded) else {
                continue;
            };
            if !path_is_missing(&path) {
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
            let raw = value;
            let value = raw.trim();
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
            let Some(path) = registered_font_path(hive, value) else {
                continue;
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
                raw,
                None,
                false,
                name.clone(),
                format!("Не найден файл шрифта: {}", path.display()),
            ));
        }
    }
    findings
}

fn registered_font_path(hive: RegistryHive, value: &str) -> Option<PathBuf> {
    let expanded = expand_env(value.trim());
    if Path::new(&expanded).is_absolute() {
        return local_absolute_path(&expanded);
    }
    // A user-scoped font may be installed under the user profile. Relative
    // HKCU names cannot safely be assumed to be system fonts.
    if hive == RegistryHive::CurrentUser || expanded.contains(['%', ':', '\\', '/']) {
        return None;
    }
    let windows = crate::win::paths::windows_dir()?;
    Some(windows.join("Fonts").join(expanded))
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
            let raw = value;
            let value = raw.trim();
            let lower = value.to_ascii_lowercase();
            if value.is_empty()
                || !(Path::new(value).is_absolute()
                    || lower.ends_with(".hlp")
                    || lower.ends_with(".chm"))
            {
                continue;
            }
            let Some(path) = local_absolute_path(&expand_env(value)) else {
                continue;
            };
            if !file_is_missing(&path) {
                continue;
            }
            findings.push(value_finding(
                RegistryCategoryId::HelpFiles,
                *hive,
                key_path,
                &name,
                path.clone(),
                raw,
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
                let raw = value;
                let value = raw.trim();
                if !value.to_ascii_lowercase().ends_with(".wav") {
                    continue;
                }
                let Some(file) = local_absolute_path(&expand_env(value)) else {
                    continue;
                };
                if !file_is_missing(&file) {
                    continue;
                }
                findings.push(value_finding(
                    RegistryCategoryId::AppEvents,
                    RegistryHive::CurrentUser,
                    &path,
                    &name,
                    file.clone(),
                    raw,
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

/// The registry's path-only fields (e.g. App Paths and in-process COM)
/// are not command lines: preserve the entire path including spaces.
fn registry_file_path(value: &str) -> Option<PathBuf> {
    let expanded = expand_env(value.trim());
    let path = expanded.trim();
    let path = if let Some(quoted) = path.strip_prefix('"') {
        quoted.strip_suffix('"')?
    } else {
        path
    };
    let path = local_absolute_path(path)?;
    path.extension()?;
    Some(path)
}

fn local_absolute_path(raw: &str) -> Option<PathBuf> {
    // Do not infer the meaning of an unresolved environment variable, a
    // relative path, a network/device path or an alternative data stream.
    let bytes = raw.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !matches!(bytes[2], b'\\' | b'/')
        || raw[2..].contains([':', '%', '"', '\0', '*', '?', '<', '>', '|'])
    {
        return None;
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() || !path.ancestors().last()?.exists() {
        return None;
    }
    Some(path)
}

fn has_executable_extension(path: &str) -> bool {
    path.rsplit(['\\', '/'])
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, ext)| {
            ["exe", "com", "bat", "cmd"]
                .iter()
                .any(|expected| ext.eq_ignore_ascii_case(expected))
        })
}

/// Returns a module path candidate, never a partial match inside a directory
/// name. When an unquoted command has several plausible module boundaries,
/// abstain rather than deleting the registration based on a guess.
fn command_candidate(command: &str) -> Option<(&str, bool)> {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        let (module, trailing) = rest.split_once('"')?;
        if !trailing.is_empty() && !trailing.starts_with(char::is_whitespace) {
            return None;
        }
        return has_executable_extension(module).then_some((module, true));
    }

    let mut candidates = command
        .char_indices()
        .filter_map(|(index, ch)| ch.is_whitespace().then_some(index))
        .chain(std::iter::once(command.len()))
        .map(|index| command[..index].trim_end())
        .filter(|candidate| has_executable_extension(candidate));
    let first = candidates.next()?;
    if candidates.any(|candidate| candidate != first) {
        return None;
    }
    Some((first, false))
}

fn executable_path(command: &str) -> Option<PathBuf> {
    let expanded = expand_env(command);
    let (module, quoted) = command_candidate(&expanded)?;
    let path = local_absolute_path(module)?;
    if !quoted {
        // For unquoted module paths containing spaces, Windows may try an
        // earlier whitespace boundary with an implicit .exe suffix.
        for (index, ch) in module.char_indices() {
            if ch.is_whitespace() {
                let prefix = module[..index].trim_end();
                let direct = local_absolute_path(prefix)?;
                let suffixed = local_absolute_path(&format!("{prefix}.exe"))?;
                if !path_is_missing(&direct) || !path_is_missing(&suffixed) {
                    return None;
                }
            }
        }
    }
    Some(path)
}

fn optional_registry_string(key: &Key, name: &str) -> Result<Option<String>> {
    match key.get_string(name) {
        Ok(value) => Ok(Some(value)),
        // ERROR_FILE_NOT_FOUND. Access errors and malformed data are not
        // evidence of an absent value.
        Err(err) if err.code().0 == 0x8007_0002_u32 as i32 => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// LocalServer32's default command is not authoritative when COM has an
/// explicit application name or AppID/service activation configuration.
fn local_server_can_remove(clsid: &Key, server: &Key) -> bool {
    matches!(
        optional_registry_string(server, "ServerExecutable"),
        Ok(None)
    ) && matches!(optional_registry_string(clsid, "AppID"), Ok(None))
        && matches!(optional_registry_string(clsid, "LocalService"), Ok(None))
}

fn protected_uninstall_flag(key: &Key, name: &str) -> Result<bool> {
    match key.get_value(name) {
        Ok(value) => {
            let number = u32::try_from(value.clone())
                .ok()
                .or_else(|| String::try_from(value).ok()?.trim().parse().ok())
                .context("unrecognized uninstall flag")?;
            Ok(number != 0)
        }
        Err(err) if err.code().0 == 0x8007_0002_u32 as i32 => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn uninstall_can_remove(key: &Key) -> Result<bool> {
    for name in ["SystemComponent", "NoRemove", "WindowsInstaller"] {
        if protected_uninstall_flag(key, name)? {
            return Ok(false);
        }
    }
    if optional_registry_string(key, "ParentKeyName")?.is_some() {
        return Ok(false);
    }
    if optional_registry_string(key, "ReleaseType")?.is_some_and(|value| {
        let value = value.to_ascii_lowercase();
        ["update", "hotfix", "security"]
            .iter()
            .any(|word| value.contains(word))
    }) {
        return Ok(false);
    }

    // Existing install evidence, or any location we cannot reliably
    // resolve, prevents destructive cleanup.
    if let Some(location) = optional_registry_string(key, "InstallLocation")?
        && !location.trim().is_empty()
    {
        let location = expand_env(location.trim().trim_matches('"'));
        if local_absolute_path(&location).is_none_or(|path| !path_is_missing(&path)) {
            return Ok(false);
        }
    }
    if let Some(icon) = optional_registry_string(key, "DisplayIcon")?
        && !icon.trim().is_empty()
    {
        let icon = icon.trim();
        let image = match icon.rsplit_once(',') {
            Some((image, index)) if index.trim().parse::<i32>().is_ok() => image.trim(),
            _ => icon,
        };
        if registry_file_path(image).is_none_or(|path| !path_is_missing(&path)) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn all_uninstall_commands_missing<F, M>(
    commands: &[(&str, String)],
    resolve: F,
    missing: M,
) -> Option<(String, String, PathBuf)>
where
    F: Fn(&str) -> Option<PathBuf>,
    M: Fn(&Path) -> bool,
{
    let mut observed = None;
    for (name, command) in commands {
        if command.trim().is_empty() {
            continue;
        }
        if command.to_ascii_lowercase().contains("windowsapps") {
            return None;
        }
        // One unresolved or existing alternate uninstaller vetoes cleanup.
        let executable = resolve(command)?;
        if executable
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains(r"\windowsapps\")
            || !missing(&executable)
        {
            return None;
        }
        if observed.is_none() {
            observed = Some(((*name).to_owned(), command.clone(), executable));
        }
    }
    observed
}

fn missing_uninstaller(key: &Key) -> Option<(String, String, PathBuf)> {
    if !uninstall_can_remove(key).ok()? {
        return None;
    }
    let mut commands = Vec::new();
    for name in ["UninstallString", "QuietUninstallString"] {
        if let Some(command) = optional_registry_string(key, name).ok()? {
            commands.push((name, command));
        }
    }
    all_uninstall_commands_missing(&commands, executable_path, file_is_missing)
}

fn association_command_path(classes_path: &str, prog_id: &str) -> String {
    format!(r"{classes_path}\{prog_id}\shell\open\command")
}

fn deduplicate_findings(findings: &mut Vec<RegistryFinding>) {
    let mut seen = std::collections::BTreeSet::new();
    findings.retain(|finding| seen.insert(finding.identity().to_lowercase()));
}

fn path_is_missing(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;

    // Network/removable media and redirected paths can become available
    // again without a corresponding registry edit.
    const DRIVE_FIXED: u32 = 3;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let Some(root) = path.ancestors().last() else {
        return false;
    };
    if !path.is_absolute() {
        return false;
    }
    let wide = crate::win::wide_os(root.as_os_str());
    if unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) } != DRIVE_FIXED {
        return false;
    }

    // Do not follow reparse points while proving that a target is missing.
    // In particular, a broken symlink or an unmounted directory volume is
    // not evidence that the actual registration should be removed.
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        _ => return false,
    }
    for ancestor in path.ancestors().skip(1) {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) => {
                if !metadata.is_dir()
                    || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
                {
                    return false;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && ancestor != root => {}
            Err(_) => return false,
        }
    }
    true
}

fn file_is_missing(path: &Path) -> bool {
    // An existing directory/reparse target is not proof of an orphan either.
    path_is_missing(path)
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum RegistryPrecondition {
    Value(windows_registry::Value),
    Tree(crate::core::hash::Sha256Digest),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct UndoEntry {
    id: String,
    hive: String,
    key_path: String,
    value_name: String,
    file: String,
    digest: crate::core::hash::Sha256Digest,
    deleted: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CleanupUndoManifest {
    schema: u32,
    directory: String,
    view: String,
    entries: Vec<UndoEntry>,
}

impl CleanupUndoManifest {
    fn deleted_entries(&self) -> impl Iterator<Item = &UndoEntry> {
        self.entries.iter().filter(|entry| entry.deleted)
    }
}

const UNDO_MANIFEST: &str = "cleanup-undo.json";
const MAX_UNDO_MANIFEST_BYTES: u64 = 32 * 1024 * 1024;

pub struct RegistryBackup {
    pub dir: PathBuf,
    pub files: Vec<PathBuf>,
    directory: crate::core::path_guard::GuardedPath,
    _pinned_files: Vec<crate::core::path_guard::GuardedPath>,
    manifest_stamp: crate::core::path_guard::FileStamp,
    guards: std::collections::BTreeMap<String, RegistryPrecondition>,
    undo: CleanupUndoManifest,
}

impl RegistryBackup {
    fn undo_digest(&self) -> Result<crate::core::hash::Sha256Digest> {
        Ok(crate::core::hash::sha256_bytes(&serde_json::to_vec(
            &self.undo,
        )?))
    }

    fn pin_manifest(&self) -> Result<crate::core::path_guard::GuardedPath> {
        let bytes = serde_json::to_vec(&self.undo)?;
        let manifest = crate::core::fs_atomic::pin_written_bytes(
            &self.directory,
            std::ffi::OsStr::new(UNDO_MANIFEST),
            &bytes,
        )?;
        if manifest.stamp()? != self.manifest_stamp {
            bail!("Журнал отката изменился; дальнейшая очистка отменена.");
        }
        Ok(manifest)
    }

    fn mark_deleted(&mut self, finding: &RegistryFinding) -> Result<()> {
        let identity = finding.identity();
        let entry = self
            .undo
            .entries
            .iter_mut()
            .find(|entry| entry.id == identity)
            .context("нет записи отката для удалённого значения")?;
        entry.deleted = true;
        let name = std::ffi::OsStr::new(UNDO_MANIFEST);
        let bytes = serde_json::to_vec(&self.undo)?;
        crate::core::fs_atomic::write_bytes_if_unchanged(
            &self.directory,
            name,
            Some(self.manifest_stamp),
            &bytes,
        )?;
        self.manifest_stamp =
            crate::core::fs_atomic::pin_written_bytes(&self.directory, name, &bytes)?.stamp()?;
        Ok(())
    }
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
        receipt: UndoReceipt,
    },
    Failed(String),
}

pub(crate) fn spawn_clean(
    plan: CleanupPlan,
    cancel: Arc<AtomicBool>,
    tx: Sender<RegistryCleanEvent>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("chipclean-registry-clean".to_owned())
        .spawn(move || {
            let started = Instant::now();
            let findings = plan.selected();
            let total = findings.len();
            let _ = tx.send(RegistryCleanEvent::Started { total });
            let _mutation = match crate::core::registry_editor::mutation_guard() {
                Ok(guard) => guard,
                Err(err) => {
                    let _ = tx.send(RegistryCleanEvent::Failed(err.to_string()));
                    return;
                }
            };
            // Revalidate after the worker acquires the mutation lock, before
            // creating a journal/backup or making any registry change.
            let live = LiveConsent::new(&plan.authority, &Actor::current);
            let recheck = || live.check(RegistryView::Native.concrete());
            if let Err(err) = recheck() {
                let _ = tx.send(RegistryCleanEvent::Failed(err.to_string()));
                return;
            }
            if cancel.load(Ordering::Relaxed) {
                let _ = tx.send(RegistryCleanEvent::Failed("Очистка отменена до изменения реестра.".to_owned()));
                return;
            }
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

            let mut backup = match create_backup(findings, &config::backups_dir()) {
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
            })).and_then(|_| journal.flush()) {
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

                let manifest_pin = match backup.pin_manifest() {
                    Ok(pin) => pin,
                    Err(err) => {
                        let _ = tx.send(RegistryCleanEvent::Failed(format!(
                            "Очистка остановлена: {err}. Резервные копии сохранены в {}.",
                            backup.dir.display()
                        )));
                        return;
                    }
                };
                let result = backup
                    .guards
                    .get(&finding.identity())
                    .ok_or_else(|| anyhow!("нет проверенной копии {}", finding.key_display))
                    .and_then(|guard| delete_finding_with(finding, guard, &recheck));
                // No external write/rename to the confirmed manifest while
                // the registry value is deleted. Close before replacing it.
                drop(manifest_pin);
                match &result {
                    Ok(()) => {
                        deleted += 1;
                        if let Err(err) = backup.mark_deleted(finding) {
                            let _ = tx.send(RegistryCleanEvent::Failed(format!(
                                "Значение удалено, но список автоматического отката не удалось записать: {err}. Точная .reg-копия сохранена в {}.",
                                backup.dir.display()
                            )));
                            return;
                        }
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
                if live.revoked() {
                    cancelled = true;
                    break;
                }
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

            let undo_digest = match backup.undo_digest() {
                Ok(digest) => digest,
                Err(err) => {
                    let _ = tx.send(RegistryCleanEvent::Failed(format!("Не удалось проверить журнал отката: {err}")));
                    return;
                }
            };
            let _ = tx.send(RegistryCleanEvent::Finished {
                deleted,
                errors,
                elapsed: started.elapsed(),
                cancelled,
                backup_dir: backup.dir,
                receipt: UndoReceipt { authority: plan.authority, digest: undo_digest },
            });
        })
        .expect("не удалось создать поток очистки реестра")
}

fn create_backup(findings: &[RegistryFinding], base: &Path) -> Result<RegistryBackup> {
    use crate::core::registry_export::{self, CapturedKey, ExportView};
    if findings.iter().any(|finding| !finding.actionable()) {
        bail!("Удаление целых разделов отключено.");
    }
    let directory = format!("registry-cleanup-{}", crate::core::unique_stamp());
    let dir = base.join(&directory);
    let base_guard = crate::core::fs_atomic::pin_directory(base, true)?
        .context("backup directory unavailable")?;
    let directory_guard = base_guard.create_directory_child(std::ffi::OsStr::new(&directory))?;

    let guards: std::collections::BTreeMap<_, _> = findings
        .iter()
        .map(|finding| Ok((finding.identity(), capture_precondition(finding)?)))
        .collect::<Result<_>>()?;
    let mut undo = CleanupUndoManifest {
        schema: 1,
        directory,
        view: ExportView::Native.provenance().to_owned(),
        entries: Vec::new(),
    };
    let mut files = Vec::new();
    let mut pinned_files = Vec::new();
    for finding in findings {
        let identity = finding.identity();
        let Some(RegistryPrecondition::Value(value)) = guards.get(&identity) else {
            bail!("нет точных исходных данных для {}", finding.key_display);
        };
        let RegistryAction::DeleteValue {
            key_path,
            value_name,
        } = &finding.action
        else {
            bail!("удаление целых разделов отключено");
        };
        let file = format!("{:04}-{}.reg", files.len() + 1, sanitize_filename(key_path));
        // The inverse of deleting one value is restoring that one value,
        // never merging a copy of every setting in its parent key.
        let text = registry_export::render_captured_keys(
            finding.hive.reg_name(),
            &[CapturedKey {
                path: key_path.clone(),
                values: vec![(value_name.clone(), value.clone())],
            }],
            ExportView::Native,
        )?;
        // A copy may exist for a candidate that was never deleted. Keep a
        // purpose marker inside it even if the user later moves the file.
        let text = text.replacen(
            "\r\n",
            &format!("\r\n{}\r\n", crate::core::reg_file::CLEANUP_BACKUP_MARKER),
            1,
        );
        let encoded = registry_export::encode_reg_file(&text);
        let path = dir.join(&file);
        let name = std::ffi::OsStr::new(&file);
        crate::core::fs_atomic::write_bytes_if_unchanged(&directory_guard, name, None, &encoded)?;
        pinned_files.push(crate::core::fs_atomic::pin_written_bytes(
            &directory_guard,
            name,
            &encoded,
        )?);
        undo.entries.push(UndoEntry {
            id: identity,
            hive: finding.hive.reg_name().to_owned(),
            key_path: key_path.clone(),
            value_name: value_name.clone(),
            file,
            digest: crate::core::hash::sha256_bytes(&encoded),
            deleted: false,
        });
        files.push(path);
    }

    for finding in findings {
        if guards.get(&finding.identity()) != Some(&capture_precondition(finding)?) {
            bail!(
                "{}: данные изменились при резервном копировании; очистка отменена",
                finding.key_display
            );
        }
    }
    let undo_name = std::ffi::OsStr::new(UNDO_MANIFEST);
    let bytes = serde_json::to_vec(&undo)?;
    if bytes.len() as u64 > MAX_UNDO_MANIFEST_BYTES {
        bail!("Журнал отката слишком большой; очистка отменена.");
    }
    crate::core::fs_atomic::write_bytes_if_unchanged(&directory_guard, undo_name, None, &bytes)?;
    let manifest_stamp =
        crate::core::fs_atomic::pin_written_bytes(&directory_guard, undo_name, &bytes)?.stamp()?;
    Ok(RegistryBackup {
        dir,
        files,
        directory: directory_guard,
        _pinned_files: pinned_files,
        manifest_stamp,
        guards,
        undo,
    })
}

/// A cleanup-specific inverse, limited to successfully deleted values.
/// Do not infer completion from file existence or from missing registry data.
pub(crate) fn undo_cleanup_directory(dir: &Path, receipt: &UndoReceipt) -> Result<(usize, usize)> {
    undo_cleanup_with(dir, receipt, &Actor::current)
}

#[cfg(test)]
pub(crate) fn legacy_fixture_undo(dir: &Path) -> Result<(usize, usize)> {
    let actor = Actor::fixture_user();
    let receipt = UndoReceipt {
        authority: BoundView::new(actor.clone(), RegistryView::Native.concrete())?,
        digest: [0; 32],
    };
    undo_cleanup_with(dir, &receipt, &|| Ok(actor.clone()))
}

fn undo_cleanup_with(
    dir: &Path,
    receipt: &UndoReceipt,
    read_actor: &dyn Fn() -> Result<Actor>,
) -> Result<(usize, usize)> {
    let view = RegistryView::Native.concrete();
    let live = LiveConsent::new(&receipt.authority, read_actor);
    let recheck = || live.check(view);
    recheck()?;
    let _mutation = crate::core::registry_editor::mutation_guard()?;
    let path = dir.join(UNDO_MANIFEST);
    let pinned = crate::core::registry_import::pin_local_file(&path).context(
        "Нет точного журнала удаления. Для старого бэкапа используйте явный импорт нужного .reg.",
    )?;
    let metadata = pinned.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_UNDO_MANIFEST_BYTES {
        bail!("журнал отката слишком большой");
    }
    let mut raw = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(pinned.file(), MAX_UNDO_MANIFEST_BYTES + 1),
        &mut raw,
    )?;
    if raw.len() as u64 > MAX_UNDO_MANIFEST_BYTES
        || crate::core::hash::sha256_bytes(&raw) != receipt.digest
    {
        bail!("Журнал отката изменился после завершения очистки; автоматический откат отменён.");
    }
    let manifest: CleanupUndoManifest = serde_json::from_slice(&raw)?;
    if manifest.schema != 1
        || dir.file_name().and_then(|name| name.to_str()) != Some(manifest.directory.as_str())
    {
        bail!("журнал отката не соответствует каталогу очистки");
    }
    let view = match manifest.view.as_str() {
        "wow32" => crate::core::registry_editor::RegistryView::Wow32,
        "wow64" => crate::core::registry_editor::RegistryView::Wow64,
        _ => bail!("неизвестное представление журнала отката"),
    };
    if view != receipt.authority.view {
        bail!(crate::i18n::tr(
            "Представление журнала не соответствует подтверждённой очистке.",
            "The recorded registry view does not match the authorized cleanup."
        ));
    }
    validate_undo_scope(&manifest.entries, receipt.authority.actor.auto_hive())?;
    let mut restored = 0;
    let mut errors = 0;
    for entry in manifest.deleted_entries() {
        let result = undo_entry(dir, entry, view, &recheck);
        match result {
            Ok(()) => restored += 1,
            Err(err) => {
                if live.revoked() {
                    return Err(err.context(format!(
                        "{}: {restored}",
                        crate::i18n::tr(
                            "Откат остановлен; уже восстановлено",
                            "Undo stopped; already restored"
                        )
                    )));
                }
                tracing::warn!(%err, "cleanup undo conflict or invalid backup");
                errors += 1;
            }
        }
    }
    if restored == 0 && errors > 0 {
        bail!(
            "Не удалось безопасно восстановить значения: обнаружены конфликты или неверные копии."
        );
    }
    Ok((restored, errors))
}

/// Validate the whole manifest, including never-applied candidates, before
/// the first restoration. An allowed prefix must not make a mixed batch valid.
fn validate_undo_scope(entries: &[UndoEntry], hive: RegistryHive) -> Result<()> {
    let mut ids = std::collections::BTreeSet::new();
    let mut targets = std::collections::BTreeSet::new();
    for entry in entries {
        if entry.hive != hive.reg_name()
            || !ids.insert(&entry.id)
            || !targets.insert((
                entry.key_path.to_lowercase(),
                entry.value_name.to_lowercase(),
            ))
        {
            bail!(crate::i18n::tr(
                "В журнале отката другой куст или повторяющаяся запись.",
                "The undo manifest contains a different hive or a duplicate target."
            ));
        }
    }
    Ok(())
}

fn undo_entry(
    dir: &Path,
    entry: &UndoEntry,
    view: crate::core::registry_editor::RegistryView,
    recheck: &dyn Fn() -> Result<()>,
) -> Result<()> {
    recheck()?;
    use crate::core::{
        reg_file, registry_editor,
        registry_import::{self, ImportData},
    };
    if Path::new(&entry.file)
        .file_name()
        .and_then(|name| name.to_str())
        != Some(entry.file.as_str())
    {
        bail!("недопустимое имя файла отката");
    }
    let path = dir.join(&entry.file);
    let canonical_dir = fs::canonicalize(dir)?;
    let canonical = fs::canonicalize(&path)?;
    if !crate::core::path_guard::is_within(&canonical, &canonical_dir) {
        bail!("копия находится вне каталога отката");
    }
    let preview = registry_import::preview(&path)?;
    if preview.hash != entry.digest
        || preview.provenance != Some(view)
        || preview.skipped_keys != 0
        || preview.skipped_values != 0
        || preview.keys.len() != 1
    {
        bail!("копия не соответствует журналу отката");
    }
    let key_plan = &preview.keys[0];
    let hive = reg_file::parse_hive(&entry.hive).context("неизвестный куст отката")?;
    if !matches!(
        hive,
        registry_editor::EditorHive::Hkcu | registry_editor::EditorHive::Hklm
    ) || key_plan.hive != hive
        || key_plan.path != entry.key_path
        || key_plan.delete
        || key_plan.values.len() != 1
    {
        bail!("область копии не соответствует журналу");
    }
    let value = &key_plan.values[0];
    if value.name != entry.value_name {
        bail!("имя значения не соответствует журналу");
    }
    let ImportData::Bytes { ty, bytes } = &value.data else {
        bail!("копия не содержит исходного значения");
    };
    registry_editor::with_view(view, || {
        // The containing key must still exist. Creating a replacement would
        // change its original permissions.
        let key = registry_editor::open_key_rw(hive, &entry.key_path)?;
        match key.get_value(&entry.value_name) {
            Ok(current)
                if u32::from(current.ty()) == *ty && current.as_ref() == bytes.as_slice() =>
            {
                Ok(())
            }
            Ok(_) => bail!("значение создано или изменено после очистки; не перезаписываем его"),
            Err(err) if err.code().0 == 0x8007_0002_u32 as i32 => {
                recheck()?;
                registry_import::apply_raw_value(&key, &entry.value_name, *ty, bytes)
            }
            Err(err) => Err(err.into()),
        }
    })
}

fn capture_precondition(finding: &RegistryFinding) -> Result<RegistryPrecondition> {
    match &finding.action {
        RegistryAction::DeleteValue {
            key_path,
            value_name,
        } => {
            crate::core::registry_export::check_value_name(value_name)?;
            let key = crate::core::registry_export::open_checked(
                finding.hive.root(),
                key_path,
                crate::core::registry_export::ExportView::Native,
                false,
                false,
            )?
            .context("registry key not found")?;
            Ok(RegistryPrecondition::Value(key.get_value(value_name)?))
        }
        RegistryAction::DeleteKey { .. } => {
            let (hive, key_path) = finding.backup_target();
            let text = crate::core::registry_export::export_key_text(
                hive.root(),
                hive.reg_name(),
                &key_path,
                true,
            )?;
            Ok(RegistryPrecondition::Tree(crate::core::hash::sha256_bytes(
                text.as_bytes(),
            )))
        }
    }
}

fn delete_finding_with(
    finding: &RegistryFinding,
    guard: &RegistryPrecondition,
    recheck: &dyn Fn() -> Result<()>,
) -> Result<()> {
    recheck()?;
    match &finding.action {
        RegistryAction::DeleteValue {
            key_path,
            value_name,
        } => {
            crate::core::registry_export::check_value_name(value_name)?;
            let key = crate::core::registry_export::open_checked(
                finding.hive.root(),
                key_path,
                crate::core::registry_export::ExportView::Native,
                true,
                false,
            )?
            .with_context(|| format!("не удалось открыть {}", finding.key_display))?;
            verify_finding(finding, &key)?;
            if *guard != RegistryPrecondition::Value(key.get_value(value_name)?) {
                bail!(
                    "{}: значение изменилось после бэкапа; удаление отменено",
                    finding.key_display
                );
            }
            recheck()?;
            key.remove_value(value_name)
                .map_err(|err| anyhow!("не удалось удалить значение: {err}"))?;
        }
        RegistryAction::DeleteKey { .. } => {
            bail!(
                "Удаление целого раздела отключено: невозможно гарантировать точное восстановление данных и прав доступа."
            );
        }
    }

    Ok(())
}

fn verify_finding(finding: &RegistryFinding, key_for_recheck: &Key) -> Result<()> {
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

    if finding.category == RegistryCategoryId::Uninstall {
        let Some((name, command, executable)) = missing_uninstaller(key_for_recheck) else {
            bail!(
                "{}: деинсталлятор или признаки установки изменились; удаление отменено",
                finding.key_display
            );
        };
        if name != recheck.value_name
            || command != recheck.expected
            || executable != recheck.executable
        {
            bail!(
                "{}: данные деинсталляции изменились; удаление отменено",
                finding.key_display
            );
        }
    }

    if matches!(
        finding.category,
        RegistryCategoryId::InstallerFolders | RegistryCategoryId::SharedDlls
    ) && local_absolute_path(&expand_env(&recheck.value_name)).as_ref()
        != Some(&recheck.executable)
    {
        bail!(
            "{}: путь изменился или больше не может быть надёжно определён; удаление отменено",
            finding.key_display
        );
    }

    if finding.category == RegistryCategoryId::FileAssociations
        && !matches!(
            optional_registry_string(key_for_recheck, "DelegateExecute"),
            Ok(None)
        )
    {
        bail!(
            "{}: ассоциация использует делегированный обработчик; удаление отменено",
            finding.key_display
        );
    }

    if finding.category == RegistryCategoryId::ComServers
        && let RegistryAction::DeleteKey {
            parent_path,
            subkey_name,
        } = &finding.action
        && subkey_name == "LocalServer32"
    {
        let clsid = finding.hive.root().open(parent_path)?;
        if !local_server_can_remove(&clsid, key_for_recheck) {
            bail!(
                "{}: COM использует отдельный исполняемый файл или AppID; удаление отменено",
                finding.key_display
            );
        }
    }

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

        // Resolve the *current* command with the current environment again.
        // For COM, only out-of-process servers use a command line.
        let resolved = match finding.category {
            RegistryCategoryId::Startup | RegistryCategoryId::FileAssociations => {
                Some(executable_path(&current))
            }
            RegistryCategoryId::AppPaths => Some(registry_file_path(&current)),
            RegistryCategoryId::Fonts => Some(registered_font_path(finding.hive, &current)),
            RegistryCategoryId::HelpFiles | RegistryCategoryId::AppEvents => {
                Some(local_absolute_path(&expand_env(current.trim())))
            }
            RegistryCategoryId::ComServers => Some(match &finding.action {
                RegistryAction::DeleteKey { subkey_name, .. } if subkey_name == "LocalServer32" => {
                    executable_path(&current)
                }
                _ => registry_file_path(&current),
            }),
            _ => None,
        };
        if let Some(resolved) = resolved
            && resolved.as_ref() != Some(&recheck.executable)
        {
            bail!(
                "{}: путь изменился или больше не может быть надёжно определён; удаление отменено",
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
    fn delete_finding(f: &RegistryFinding, g: &RegistryPrecondition) -> Result<()> {
        delete_finding_with(f, g, &|| Ok(()))
    }

    fn fixture_undo(backup: &RegistryBackup) -> Result<(usize, usize)> {
        let actor = Actor::fixture_user();
        let receipt = UndoReceipt {
            authority: BoundView::new(actor.clone(), RegistryView::Native.concrete())?,
            digest: backup.undo_digest()?,
        };
        undo_cleanup_with(&backup.dir, &receipt, &|| Ok(actor.clone()))
    }

    use super::*;
    use windows_registry::CURRENT_USER;

    fn policy_sample(hive: RegistryHive, key: &str) -> RegistryFinding {
        value_finding(
            RegistryCategoryId::Startup,
            hive,
            key,
            "Example",
            PathBuf::from(r"C:\mock\missing.exe"),
            r"C:\mock\missing.exe".into(),
            None,
            false,
            "example".into(),
            String::new(),
        )
    }

    #[test]
    fn cleanup_manifest_pin_blocks_edits_and_rejects_an_identical_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let directory = crate::core::path_guard::GuardedPath::pin(temp.path()).unwrap();
        let undo = CleanupUndoManifest {
            schema: 1,
            directory: "fixture".into(),
            view: "wow64".into(),
            entries: Vec::new(),
        };
        let name = std::ffi::OsStr::new(UNDO_MANIFEST);
        let bytes = serde_json::to_vec(&undo).unwrap();
        crate::core::fs_atomic::write_bytes_if_unchanged(&directory, name, None, &bytes).unwrap();
        let stamp = crate::core::fs_atomic::pin_written_bytes(&directory, name, &bytes)
            .unwrap()
            .stamp()
            .unwrap();
        let backup = RegistryBackup {
            dir: temp.path().to_path_buf(),
            files: Vec::new(),
            directory,
            _pinned_files: Vec::new(),
            manifest_stamp: stamp,
            guards: Default::default(),
            undo,
        };
        let pin = backup.pin_manifest().unwrap();
        assert!(fs::write(temp.path().join(name), b"foreign").is_err());
        drop(pin);
        // Even byte-identical content is not the previously verified file.
        crate::core::fs_atomic::write_bytes_if_unchanged(
            &backup.directory,
            name,
            Some(stamp),
            &bytes,
        )
        .unwrap();
        assert!(backup.pin_manifest().is_err());
        assert_eq!(fs::read(temp.path().join(name)).unwrap(), bytes);
    }

    #[test]
    fn automatic_selection_requires_the_entire_catalogued_single_hive_batch() {
        let user = Actor::fixture_user();
        let admin = Actor::fixture_admin();
        let cu = policy_sample(RegistryHive::CurrentUser, STARTUP_KEYS[0].1);
        let lm = policy_sample(RegistryHive::LocalMachine, STARTUP_KEYS[2].1);
        assert!(selection_issue(None, &cu).is_some());
        assert!(CleanupPlan::bind(&user, vec![cu.clone()]).is_ok());
        assert!(CleanupPlan::bind(&admin, vec![lm.clone()]).is_ok());
        for actor in [&user, &admin] {
            assert!(CleanupPlan::bind(actor, vec![cu.clone(), lm.clone()]).is_err());
            assert!(CleanupPlan::bind(actor, vec![lm.clone(), cu.clone()]).is_err());
        }
        assert!(CleanupPlan::bind(&user, vec![lm]).is_err());
        assert!(CleanupPlan::bind(&admin, vec![cu.clone()]).is_err());
        assert!(CleanupPlan::bind(&user, vec![cu.clone(), cu.clone()]).is_err());
        for path in [
            r"Software\Other",
            r"Software\Microsoft\Windows\CurrentVersion\Run\\",
            r"Software\..\Run",
        ] {
            assert!(
                CleanupPlan::bind(&user, vec![policy_sample(RegistryHive::CurrentUser, path)])
                    .is_err()
            );
        }
        let mut changed = cu.clone();
        changed.recheck.as_mut().unwrap().value_name = "Different".into();
        assert!(CleanupPlan::bind(&user, vec![changed]).is_err());
        let mut unchecked = cu;
        unchecked.recheck = None;
        assert!(CleanupPlan::bind(&user, vec![unchecked]).is_err());
    }

    #[test]
    fn whole_undo_manifest_rejects_mixed_or_duplicate_targets_before_restoration() {
        let first = UndoEntry {
            id: "a".into(),
            hive: "HKEY_CURRENT_USER".into(),
            key_path: "Software\\Example".into(),
            value_name: "a".into(),
            file: "a.reg".into(),
            digest: [0; 32],
            deleted: true,
        };
        let mut other = UndoEntry {
            id: "b".into(),
            value_name: "b".into(),
            deleted: false,
            ..first.clone()
        };
        assert!(
            validate_undo_scope(&[first.clone(), other.clone()], RegistryHive::CurrentUser).is_ok()
        );
        for hive in [
            "HKEY_LOCAL_MACHINE",
            "HKEY_CLASSES_ROOT",
            "HKEY_USERS",
            "HKCU",
        ] {
            other.hive = hive.into();
            assert!(
                validate_undo_scope(&[first.clone(), other.clone()], RegistryHive::CurrentUser)
                    .is_err()
            );
        }
        other.hive.clone_from(&first.hive);
        other.key_path = first.key_path.to_uppercase();
        other.value_name = first.value_name.to_uppercase();
        assert!(validate_undo_scope(&[first, other], RegistryHive::CurrentUser).is_err());
    }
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
            command_candidate(r"C:\Program Files\App\uninstall.exe /S"),
            Some((r"C:\Program Files\App\uninstall.exe", false))
        );
        assert_eq!(
            executable_path(r#""C:\Program Files\App\uninstall.exe" /S"#),
            Some(PathBuf::from(r"C:\Program Files\App\uninstall.exe"))
        );
    }

    #[test]
    fn parses_dotted_directories_without_truncating_the_path() {
        assert_eq!(
            command_candidate(r"C:\Vendor.Tools Suite\app.exe --flag"),
            Some((r"C:\Vendor.Tools Suite\app.exe", false))
        );
        assert_eq!(
            command_candidate(r"C:\Vendor.com\app.exe /S"),
            Some((r"C:\Vendor.com\app.exe", false))
        );
        assert_eq!(command_candidate(r"C:\Vendor.com Suite\app.exe /S"), None);
        assert_eq!(command_candidate(r#""C:\Other\app.exe"#), None);
        assert!(command_candidate(r#""C:\Safe\app.exe"other"#).is_none());
    }

    #[test]
    fn path_only_entries_keep_spaces_and_dotted_directories() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("Vendor.Tools Suite");
        fs::create_dir(&directory).unwrap();
        let present = directory.join("app.exe");
        fs::write(&present, b"exe").unwrap();

        let path = present.to_str().unwrap();
        assert_eq!(registry_file_path(path), Some(present.clone()));
        assert!(!file_is_missing(&registry_file_path(path).unwrap()));
        assert_eq!(
            registry_file_path(&format!("\"{path}\"")),
            Some(present.clone())
        );
        assert_eq!(
            executable_path(&format!("\"{path}\" --flag")),
            Some(present)
        );
        assert!(registry_file_path(r"\\server\share\app.exe").is_none());
        assert!(registry_file_path(r"C:\%ChipCleanUnresolved%\app.exe").is_none());
    }

    #[test]
    fn ambiguous_unquoted_prefix_is_not_safe_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("Vendor Suite");
        fs::create_dir(&directory).unwrap();
        fs::write(dir.path().join("Vendor.exe"), b"exe").unwrap();
        let absent = directory.join("missing.exe");
        let command = format!("{} --flag", absent.display());
        assert!(executable_path(&command).is_none());
    }

    #[test]
    fn unresolved_or_working_alternative_blocks_uninstall_cleanup() {
        let resolve = |text: &str| match text {
            "missing.exe" | "present.exe" => Some(PathBuf::from(text)),
            _ => None,
        };
        let missing = |path: &Path| path == Path::new("missing.exe");
        for alternative in ["MsiExec.exe /X{123}", "present.exe", "%UNKNOWN%"] {
            let values = [
                ("UninstallString", alternative.to_owned()),
                ("QuietUninstallString", "missing.exe".to_owned()),
            ];
            assert!(all_uninstall_commands_missing(&values, resolve, missing).is_none());
        }
        let values = [
            ("UninstallString", "missing.exe".to_owned()),
            ("QuietUninstallString", String::new()),
        ];
        assert!(all_uninstall_commands_missing(&values, resolve, missing).is_some());
        assert!(all_uninstall_commands_missing(&[], resolve, missing).is_none());
    }

    #[test]
    fn file_association_dedup_keeps_the_correct_full_path() {
        let path = association_command_path(r"Software\Classes", "Test.File");
        assert_eq!(path, r"Software\Classes\Test.File\shell\open\command");
        let finding = value_finding(
            RegistryCategoryId::FileAssociations,
            RegistryHive::CurrentUser,
            &path,
            "",
            PathBuf::from(r"C:\missing.exe"),
            r"C:\missing.exe".to_owned(),
            None,
            false,
            ".one".to_owned(),
            "test".to_owned(),
        );
        let mut duplicate = finding.clone();
        duplicate.title = ".two".to_owned();
        let mut findings = vec![finding, duplicate];
        deduplicate_findings(&mut findings);
        assert_eq!(findings.len(), 1);
        assert_eq!(
            findings[0].backup_target(),
            (RegistryHive::CurrentUser, path.clone())
        );
        assert!(
            matches!(&findings[0].action, RegistryAction::DeleteValue { key_path, value_name } if key_path == &path && value_name.is_empty())
        );
    }

    #[test]
    fn uninstall_scan_vetoes_unknown_alternatives_and_protected_entries() {
        let _guard = crate::core::registry_test_guard();
        let path = format!(r"Software\ChipCleanTests\{}", crate::core::unique_stamp());
        let key = CURRENT_USER.create(&path).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let absent = directory.path().join("uninstall.exe");
        key.set_string("UninstallString", format!("\"{}\" /S", absent.display()))
            .unwrap();
        let only_missing = missing_uninstaller(&key).is_some();
        key.set_string("QuietUninstallString", "MsiExec.exe /X{123}")
            .unwrap();
        let has_unknown = missing_uninstaller(&key).is_none();
        key.remove_value("QuietUninstallString").unwrap();
        key.set_u32("WindowsInstaller", 1).unwrap();
        let is_msi = missing_uninstaller(&key).is_none();

        drop(key);
        CURRENT_USER.remove_tree(&path).unwrap();
        assert!(only_missing);
        assert!(has_unknown);
        assert!(is_msi);
    }

    #[test]
    fn com_local_server_abstains_when_an_explicit_activation_path_appears() {
        let _guard = crate::core::registry_test_guard();
        let parent = format!(r"Software\ChipCleanTests\{}", crate::core::unique_stamp());
        let clsid = CURRENT_USER.create(&parent).unwrap();
        let server = clsid.create("LocalServer32").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("missing.exe");
        let command = format!("\"{}\"", executable.display());
        server.set_string("", &command).unwrap();
        let finding = RegistryFinding {
            category: RegistryCategoryId::ComServers,
            hive: RegistryHive::CurrentUser,
            title: "LocalServer32".to_owned(),
            detail: "test".to_owned(),
            key_display: format!("HKCU\\{parent}\\LocalServer32"),
            action: RegistryAction::DeleteKey {
                parent_path: parent.clone(),
                subkey_name: "LocalServer32".to_owned(),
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
        };

        let initially_allowed = local_server_can_remove(&clsid, &server);
        let initially_verified = verify_finding(&finding, &server).is_ok();
        server
            .set_string("ServerExecutable", r"C:\test\present.exe")
            .unwrap();
        let explicit_blocks_scan = !local_server_can_remove(&clsid, &server);
        let explicit_blocks_delete = verify_finding(&finding, &server).is_err();
        server.remove_value("ServerExecutable").unwrap();
        clsid
            .set_string("AppID", "{00000000-0000-0000-0000-000000000001}")
            .unwrap();
        let app_id_blocks_scan = !local_server_can_remove(&clsid, &server);
        let app_id_blocks_delete = verify_finding(&finding, &server).is_err();
        drop(server);
        drop(clsid);
        CURRENT_USER.remove_tree(&parent).unwrap();

        assert!(initially_allowed && initially_verified);
        assert!(explicit_blocks_scan && explicit_blocks_delete);
        assert!(app_id_blocks_scan && app_id_blocks_delete);
    }

    #[test]
    fn changed_subtree_after_backup_is_not_removed() {
        let _guard = crate::core::registry_test_guard();
        let parent = format!(r"Software\ChipCleanTests\{}", crate::core::unique_stamp());
        let path = join_path(&parent, "Child");
        let key = CURRENT_USER.create(&path).unwrap();
        key.set_string("Entry", "before").unwrap();
        let finding = RegistryFinding {
            category: RegistryCategoryId::AppPaths,
            hive: RegistryHive::CurrentUser,
            title: "Child".to_owned(),
            detail: "test".to_owned(),
            key_display: format!("HKCU\\{path}"),
            action: RegistryAction::DeleteKey {
                parent_path: parent.clone(),
                subkey_name: "Child".to_owned(),
            },
            recheck: None,
            selected: true,
            ignored: false,
        };
        let temp = tempfile::tempdir().unwrap();
        assert!(create_backup(std::slice::from_ref(&finding), temp.path()).is_err());
        let guard = capture_precondition(&finding).unwrap();
        assert!(!finding.actionable());
        assert!(!finding.cleanup_selected());
        assert!(delete_finding(&finding, &guard).is_err());
        assert!(CURRENT_USER.open(&path).is_ok());
        let child = key.create("NewChild").unwrap();
        child.set_string("Entry", "new").unwrap();
        assert_ne!(guard, capture_precondition(&finding).unwrap());
        let result = delete_finding(&finding, &guard);
        let still_exists = CURRENT_USER.open(join_path(&path, "NewChild")).is_ok();
        drop(child);
        drop(key);
        CURRENT_USER.remove_tree(&parent).unwrap();
        assert!(result.is_err());
        assert!(still_exists);
    }

    #[test]
    fn cleanup_undo_plan_excludes_candidates_not_deleted() {
        let deleted = UndoEntry {
            id: "deleted".to_owned(),
            hive: "HKEY_CURRENT_USER".to_owned(),
            key_path: "mock".to_owned(),
            value_name: "recreated".to_owned(),
            file: "a.reg".to_owned(),
            digest: [0; 32],
            deleted: true,
        };
        let never_deleted = UndoEntry {
            id: "never_deleted".to_owned(),
            value_name: "newer".to_owned(),
            deleted: false,
            ..deleted.clone()
        };
        let manifest = CleanupUndoManifest {
            schema: 1,
            directory: "mock".to_owned(),
            view: "wow64".to_owned(),
            entries: vec![deleted, never_deleted],
        };
        let ids: Vec<_> = manifest
            .deleted_entries()
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(ids, ["deleted"]);
    }

    #[test]
    fn cleanup_undo_restores_only_deleted_value_and_refuses_new_content() {
        let _guard = crate::core::registry_test_guard();
        let path = format!(r"Software\ChipCleanTests\{}", crate::core::unique_stamp());
        let key = CURRENT_USER.create(&path).unwrap();
        key.set_string("Entry", "before").unwrap();
        key.set_string("Neighbor", "old").unwrap();
        let mut finding = value_finding(
            RegistryCategoryId::Startup,
            RegistryHive::CurrentUser,
            &path,
            "Entry",
            PathBuf::from(r"C:\missing.exe"),
            "before".to_owned(),
            None,
            false,
            "test".to_owned(),
            "test".to_owned(),
        );
        finding.recheck = None;
        let temp = tempfile::tempdir().unwrap();
        let mut backup = create_backup(std::slice::from_ref(&finding), temp.path()).unwrap();
        let guard = backup.guards.get(&finding.identity()).unwrap();
        delete_finding(&finding, guard).unwrap();
        backup.mark_deleted(&finding).unwrap();
        key.set_string("Neighbor", "new").unwrap();
        assert_eq!(fixture_undo(&backup).unwrap(), (1, 0));
        assert_eq!(key.get_string("Entry").unwrap(), "before");
        assert_eq!(key.get_string("Neighbor").unwrap(), "new");
        key.set_string("Entry", "unrelated replacement").unwrap();
        assert!(fixture_undo(&backup).is_err());
        assert_eq!(key.get_string("Entry").unwrap(), "unrelated replacement");
        drop(key);
        CURRENT_USER.remove_tree(&path).unwrap();
    }

    #[test]
    fn changed_value_after_backup_is_not_removed() {
        let _guard = crate::core::registry_test_guard();
        let path = format!(r"Software\ChipCleanTests\{}", crate::core::unique_stamp());
        let key = CURRENT_USER.create(&path).unwrap();
        key.set_string("Entry", "before").unwrap();
        let finding = value_finding(
            RegistryCategoryId::Startup,
            RegistryHive::CurrentUser,
            &path,
            "Entry",
            PathBuf::from(r"C:\missing.exe"),
            "before".to_owned(),
            None,
            false,
            "test".to_owned(),
            "test".to_owned(),
        );
        // This test isolates backup consistency from command resolution.
        let mut finding = finding;
        finding.recheck = None;
        let temp = tempfile::tempdir().unwrap();
        let backup = create_backup(std::slice::from_ref(&finding), temp.path()).unwrap();
        key.set_string("Entry", "after").unwrap();
        let guard = backup.guards.get(&finding.identity()).unwrap();
        let result = delete_finding(&finding, guard);
        let current = key.get_string("Entry").unwrap();
        drop(key);
        CURRENT_USER.remove_tree(&path).unwrap();
        assert!(result.is_err());
        assert_eq!(current, "after");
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

        let guard = backup.guards.get(&finding.identity()).unwrap();
        delete_finding(&finding, guard).unwrap();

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
        assert!(!file_is_missing(dir.path()));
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

        let guard = capture_precondition(&finding).unwrap();
        assert!(delete_finding(&finding, &guard).is_err());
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

        let guard = capture_precondition(&finding).unwrap();
        assert!(delete_finding(&finding, &guard).is_err());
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
