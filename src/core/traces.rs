use std::{
    collections::BTreeSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use crossbeam_channel::Sender;
use egui_phosphor::regular as ph;
use serde::{Deserialize, Serialize};
use serde_json::json;
use walkdir::WalkDir;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{Interface, PCWSTR};

use crate::{
    config,
    core::{
        fs_atomic, fs_move,
        journal::Journal,
        model::Risk,
        path_guard::{self, FileIdentity, FileStamp, GuardedPath},
        quarantine,
        uninstall::{self, ProgramCommand, ProgramEntry},
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TraceCategoryId {
    BrokenShortcuts,
    OrphanedFolders,
    DeepLeftovers,
}

impl TraceCategoryId {
    pub fn key(self) -> &'static str {
        match self {
            Self::BrokenShortcuts => "broken_shortcuts",
            Self::OrphanedFolders => "orphaned_folders",
            Self::DeepLeftovers => "deep_leftovers",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TraceCategory {
    pub id: TraceCategoryId,
    pub title: &'static str,
    pub summary: &'static str,
    pub icon: &'static str,
    pub risk: Risk,
    pub default_enabled: bool,
    pub experimental: bool,
}

pub fn catalog() -> Vec<TraceCategory> {
    vec![
        TraceCategory {
            id: TraceCategoryId::BrokenShortcuts,
            title: "Битые ярлыки",
            summary: "Ссылки на отсутствующие файлы в меню «Пуск» и на рабочем столе",
            icon: ph::LINK_SIMPLE_BREAK,
            risk: Risk::Caution,
            default_enabled: true,
            experimental: false,
        },
        TraceCategory {
            id: TraceCategoryId::OrphanedFolders,
            title: "Осиротевшие папки программ",
            summary: "Деинсталлятор есть, записи Uninstall нет",
            icon: ph::FOLDER_SIMPLE,
            risk: Risk::Advanced,
            default_enabled: true,
            experimental: false,
        },
        TraceCategory {
            id: TraceCategoryId::DeepLeftovers,
            title: "Глубокий поиск (тест)",
            summary: "AppData и ProgramData · возможны ошибки",
            icon: ph::MAGNIFYING_GLASS_PLUS,
            risk: Risk::Advanced,
            default_enabled: false,
            experimental: true,
        },
    ]
}

#[derive(Debug, Clone)]
pub enum TraceKind {
    Shortcut { target: PathBuf },
    OrphanFolder { evidence: PathBuf },
    DataFolder { reason: String },
}

#[derive(Debug, Clone)]
pub struct TraceEntry {
    pub(crate) stamp: FileStamp,
    pub category: TraceCategoryId,
    pub title: String,
    pub detail: String,
    pub path: PathBuf,
    pub kind: TraceKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuarantinedTrace {
    #[serde(default)]
    identity: Option<FileIdentity>,
    pub category: TraceCategoryId,
    pub title: String,
    pub detail: String,
    pub original_path: PathBuf,
    pub stored_path: PathBuf,
    pub quarantined_at: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct TraceStore {
    pub entries: Vec<QuarantinedTrace>,
}

#[derive(Debug)]
pub enum TraceScanEvent {
    Started {
        total: usize,
    },
    CategoryStarted {
        id: TraceCategoryId,
    },
    CategoryFinished {
        entries: Vec<TraceEntry>,
        error: Option<String>,
    },
    Finished {
        total: usize,
        elapsed: Duration,
        cancelled: bool,
    },
}

pub fn spawn_scan(
    categories: Vec<TraceCategoryId>,
    cancel: Arc<AtomicBool>,
    tx: Sender<TraceScanEvent>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("chipclean-traces-scan".to_owned())
        .spawn(move || {
            let started = Instant::now();
            let total_categories = categories.len();
            let mut total_findings = 0_usize;

            let _ = tx.send(TraceScanEvent::Started {
                total: total_categories,
            });

            for id in categories {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }

                if tx.send(TraceScanEvent::CategoryStarted { id }).is_err() {
                    return;
                }

                let result = match id {
                    TraceCategoryId::BrokenShortcuts => scan_shortcuts(&cancel),
                    TraceCategoryId::OrphanedFolders => scan_orphaned_folders(&cancel),
                    TraceCategoryId::DeepLeftovers => scan_deep_leftovers(&cancel),
                };

                match result {
                    Ok(entries) => {
                        total_findings += entries.len();
                        if tx
                            .send(TraceScanEvent::CategoryFinished {
                                entries,
                                error: None,
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(err) => {
                        if tx
                            .send(TraceScanEvent::CategoryFinished {
                                entries: Vec::new(),
                                error: Some(err.to_string()),
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }

            let _ = tx.send(TraceScanEvent::Finished {
                total: total_findings,
                elapsed: started.elapsed(),
                cancelled: cancel.load(Ordering::Relaxed),
            });
        })
        .expect("не удалось создать поток поиска следов")
}

fn scan_shortcuts(cancel: &AtomicBool) -> Result<Vec<TraceEntry>> {
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.0 >= 0;
    if !initialized {
        bail!("не удалось инициализировать COM для чтения ярлыков");
    }

    let result = (|| -> Result<Vec<TraceEntry>> {
        let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
            .context("не удалось создать IShellLink")?;
        let persist: IPersistFile = link.cast().context("не удалось получить IPersistFile")?;
        let mut entries = Vec::new();

        for path in shortcut_files() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }

            let Ok(guard) = GuardedPath::pin(&path) else {
                continue;
            };
            let Ok(stamp) = guard.stamp() else {
                continue;
            };
            let Ok(Some(target)) = resolve_shortcut(&link, &persist, &path) else {
                continue;
            };
            if !matches!(target.try_exists(), Ok(false))
                || !root_exists(&target)
                || is_windows_apps(&target)
            {
                continue;
            }

            entries.push(TraceEntry {
                stamp,
                category: TraceCategoryId::BrokenShortcuts,
                title: path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string()),
                detail: format!("Цель не найдена: {}", target.display()),
                path,
                kind: TraceKind::Shortcut { target },
            });
        }

        Ok(entries)
    })();

    unsafe {
        CoUninitialize();
    }

    result
}

fn resolve_shortcut(
    link: &IShellLinkW,
    persist: &IPersistFile,
    path: &Path,
) -> Result<Option<PathBuf>> {
    let wide = crate::win::wide_os(path.as_os_str());
    unsafe { persist.Load(PCWSTR(wide.as_ptr()), STGM_READ) }
        .context("не удалось прочитать ярлык")?;

    let mut buffer = [0_u16; 32768];
    unsafe { link.GetPath(&mut buffer, std::ptr::null_mut(), 0) }
        .context("не удалось получить цель ярлыка")?;

    let length = buffer
        .iter()
        .position(|character| *character == 0)
        .unwrap_or(buffer.len());
    if length == 0 {
        return Ok(None);
    }

    let raw = String::from_utf16_lossy(&buffer[..length]);
    let expanded = expand_env(&raw);
    let target = PathBuf::from(expanded.trim_matches('"'));

    if !target.is_absolute() || target.to_string_lossy().starts_with(r"\\") {
        return Ok(None);
    }

    Ok(Some(target))
}

fn shortcut_files() -> Vec<PathBuf> {
    let mut files = BTreeSet::new();

    for root in start_menu_roots() {
        collect_lnk_recursive(&root, &mut files);
    }
    for root in desktop_roots() {
        collect_lnk_top_level(&root, &mut files);
    }

    files.into_iter().collect()
}

fn start_menu_roots() -> Vec<PathBuf> {
    [
        crate::win::paths::programs(),
        crate::win::paths::common_programs(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn desktop_roots() -> Vec<PathBuf> {
    [
        crate::win::paths::desktop(),
        crate::win::paths::public_desktop(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn collect_lnk_recursive(root: &Path, files: &mut BTreeSet<PathBuf>) {
    let Ok(_root_guard) = GuardedPath::pin(root) else {
        return;
    };

    for entry in WalkDir::new(root)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter()
        .filter_entry(should_visit)
        .flatten()
    {
        if entry.file_type().is_file() && is_lnk(entry.path()) {
            files.insert(entry.path().to_path_buf());
        }
    }
}

fn collect_lnk_top_level(root: &Path, files: &mut BTreeSet<PathBuf>) {
    let Ok(_root_guard) = GuardedPath::pin(root) else {
        return;
    };
    let Ok(read_dir) = fs::read_dir(root) else {
        return;
    };

    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_file() && is_lnk(&path) {
            files.insert(path);
        }
    }
}

fn is_lnk(path: &Path) -> bool {
    path.extension()
        .map(|extension| extension.eq_ignore_ascii_case("lnk"))
        .unwrap_or(false)
}

fn scan_orphaned_folders(cancel: &AtomicBool) -> Result<Vec<TraceEntry>> {
    let programs =
        uninstall::scan_programs().context("не удалось сопоставить установленные программы")?;
    let references = installed_references(&programs);
    let mut entries = Vec::new();

    for root in program_files_roots() {
        let Ok(_root_guard) = GuardedPath::pin(&root) else {
            continue;
        };
        let Ok(read_dir) = fs::read_dir(&root) else {
            continue;
        };

        for entry in read_dir.flatten() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }

            let path = entry.path();
            let Ok(guard) = GuardedPath::pin(&path) else {
                continue;
            };
            let (Ok(metadata), Ok(stamp)) = (guard.metadata(), guard.stamp()) else {
                continue;
            };
            if !metadata.is_dir() {
                continue;
            }

            let name = entry.file_name().to_string_lossy().to_lowercase();
            if is_system_folder(&name) || is_referenced(&path, &references) {
                continue;
            }

            let Some(evidence) = find_uninstaller(&path) else {
                continue;
            };

            entries.push(TraceEntry {
                stamp,
                category: TraceCategoryId::OrphanedFolders,
                title: entry.file_name().to_string_lossy().to_string(),
                detail: format!(
                    "Найден деинсталлятор без записи Uninstall: {}",
                    evidence.display()
                ),
                path,
                kind: TraceKind::OrphanFolder { evidence },
            });
        }
    }

    Ok(entries)
}

fn scan_deep_leftovers(cancel: &AtomicBool) -> Result<Vec<TraceEntry>> {
    let programs =
        uninstall::scan_programs().context("не удалось сопоставить установленные программы")?;
    let references = installed_references(&programs);
    let installed_tokens = installed_name_tokens(&programs);
    let mut entries = Vec::new();

    for root in appdata_roots() {
        let Ok(_root_guard) = GuardedPath::pin(&root) else {
            continue;
        };
        let Ok(read_dir) = fs::read_dir(&root) else {
            continue;
        };

        for entry in read_dir.flatten() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }

            let path = entry.path();
            let Ok(guard) = GuardedPath::pin(&path) else {
                continue;
            };
            let (Ok(metadata), Ok(stamp)) = (guard.metadata(), guard.stamp()) else {
                continue;
            };
            if !metadata.is_dir() {
                continue;
            }

            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_lowercase();
            if is_system_folder(&lower)
                || is_referenced(&path, &references)
                || folder_matches_installed(&lower, &installed_tokens)
            {
                continue;
            }

            let Ok(modified) = metadata.modified() else {
                continue;
            };
            let Ok(age) = SystemTime::now().duration_since(modified) else {
                continue;
            };
            if age < Duration::from_secs(30 * 86_400) {
                continue;
            }

            entries.push(TraceEntry {
                stamp,
                category: TraceCategoryId::DeepLeftovers,
                title: name,
                detail: "Папка данных без установленной программы · тестовая эвристика".to_owned(),
                path,
                kind: TraceKind::DataFolder {
                    reason: "Нет установленной программы или ссылок на эту папку".to_owned(),
                },
            });
        }
    }

    Ok(entries)
}

fn appdata_roots() -> Vec<PathBuf> {
    [
        crate::win::paths::roaming_app_data(),
        crate::win::paths::local_app_data(),
        crate::win::paths::program_data(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn installed_name_tokens(programs: &[ProgramEntry]) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();

    for program in programs {
        tokens.extend(name_tokens(&program.display_name));
        tokens.extend(name_tokens(&program.publisher));
    }

    tokens
}

fn folder_matches_installed(folder: &str, installed_tokens: &BTreeSet<String>) -> bool {
    name_tokens(folder)
        .iter()
        .any(|token| installed_tokens.contains(token))
}

fn name_tokens(text: &str) -> BTreeSet<String> {
    const STOPWORDS: &[&str] = &[
        "the",
        "inc",
        "llc",
        "ltd",
        "corp",
        "corporation",
        "software",
        "technologies",
        "technology",
        "company",
        "limited",
        "gmbh",
        "app",
        "apps",
        "desktop",
        "client",
        "studio",
        "suite",
        "update",
        "setup",
        "installer",
        "program",
        "programs",
        "windows",
        "version",
        "service",
        "services",
        "system",
        "systems",
        "tool",
        "tools",
        "driver",
        "drivers",
        "edition",
        "professional",
        "premium",
        "free",
        "open",
        "source",
    ];

    text.split(|character: char| !character.is_alphanumeric())
        .filter_map(|token| {
            let token = token.to_lowercase();
            if token.len() >= 3 && !STOPWORDS.contains(&token.as_str()) {
                Some(token)
            } else {
                None
            }
        })
        .collect()
}

fn installed_references(programs: &[ProgramEntry]) -> Vec<PathBuf> {
    let mut references = BTreeSet::new();

    for program in programs {
        if let Some(location) = &program.install_location {
            let normalized = normalize_path(location);
            if is_absolute_reference(&normalized) {
                references.insert(normalized);
            }
        }
        if let Some(ProgramCommand::Command { executable, .. }) = &program.command
            && let Some(parent) = Path::new(executable).parent()
        {
            let normalized = normalize_path(parent);
            if is_absolute_reference(&normalized) {
                references.insert(normalized);
            }
        }
    }

    references.into_iter().collect()
}

fn is_absolute_reference(path: &Path) -> bool {
    // Empty, relative and bare drive-root references would match every path
    // through starts_with and silently disable orphan detection.
    path.has_root() && path.components().count() >= 3
}

fn is_referenced(path: &Path, references: &[PathBuf]) -> bool {
    let path = normalize_path(path);

    references
        .iter()
        .any(|reference| path.starts_with(reference) || reference.starts_with(&path))
}

fn normalize_path(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

fn program_files_roots() -> Vec<PathBuf> {
    [
        crate::win::paths::program_files(),
        crate::win::paths::program_files_x86(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn find_uninstaller(folder: &Path) -> Option<PathBuf> {
    let _guard = GuardedPath::pin(folder).ok()?;
    for entry in WalkDir::new(folder)
        .follow_links(false)
        .follow_root_links(false)
        .max_depth(2)
        .into_iter()
        .filter_entry(should_visit)
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }

        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.starts_with("unins") && name.ends_with(".exe") {
            return Some(entry.path().to_path_buf());
        }
    }

    None
}

fn is_system_folder(name: &str) -> bool {
    matches!(
        name,
        "common files"
            | "internet explorer"
            | "windowsapps"
            | "windows defender"
            | "windows defender advanced threat protection"
            | "windows mail"
            | "windows media player"
            | "windows nt"
            | "windows sidebar"
            | "windowspowershell"
            | "microsoft"
            | "msbuild"
            | "reference assemblies"
            | "dotnet"
            | "uninstall information"
            | "modifiablewindowsapps"
            | "packages"
            | "temp"
            | "virtualstore"
            | "connecteddevicesplatform"
            | "comms"
            | "placeholdertilelogo"
            | "d3dscache"
            | "nvidia"
            | "nvidia corporation"
            | "amd"
            | "intel"
            | "package cache"
            | "usoprivate"
            | "usoshared"
            | "regid.1991-06.com.microsoft"
            | "chipclean"
    )
}

fn should_visit(entry: &walkdir::DirEntry) -> bool {
    if entry.depth() == 0 {
        return true;
    }
    if entry.file_type().is_symlink() {
        return false;
    }
    if !entry.file_type().is_dir() {
        return true;
    }

    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

    if let Ok(metadata) = std::fs::symlink_metadata(entry.path())
        && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return false;
    }

    true
}

fn root_exists(path: &Path) -> bool {
    path.ancestors()
        .last()
        .map(|root| root.exists())
        .unwrap_or(false)
}

fn is_windows_apps(path: &Path) -> bool {
    path.to_string_lossy()
        .to_lowercase()
        .contains(r"\windowsapps\")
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

#[derive(Debug, Default)]
pub struct DeleteOutcome {
    pub deleted: usize,
    pub errors: Vec<String>,
}

fn profile_identity() -> Result<FileIdentity> {
    let profile = crate::win::paths::profile().context("Профиль пользователя недоступен")?;
    Ok(GuardedPath::pin(&profile)?.identity()?)
}

fn user_trace_roots(category: TraceCategoryId) -> Vec<PathBuf> {
    match category {
        TraceCategoryId::BrokenShortcuts => {
            [crate::win::paths::programs(), crate::win::paths::desktop()]
                .into_iter()
                .flatten()
                .collect()
        }
        TraceCategoryId::DeepLeftovers => [
            crate::win::paths::local_app_data(),
            crate::win::paths::roaming_app_data(),
        ]
        .into_iter()
        .flatten()
        .collect(),
        TraceCategoryId::OrphanedFolders => Vec::new(),
    }
}

fn approved_root(
    guard: &GuardedPath,
    roots: &[PathBuf],
    profile: FileIdentity,
    direct: bool,
    is_destination_parent: bool,
) -> Result<FileIdentity> {
    for root in roots {
        let Ok(root) = GuardedPath::pin(root) else {
            continue;
        };
        if !root.metadata()?.is_dir() || !root.within_root(profile)? {
            continue;
        }
        let identity = root.identity()?;
        let inside = if is_destination_parent {
            if direct {
                guard.identity()? == identity
            } else {
                guard.within_root(identity)?
            }
        } else {
            guard.parent_in_scope(identity, direct)?
        };
        if inside {
            return Ok(identity);
        }
    }
    bail!("Автоматическое изменение общих, системных или перенаправленных каталогов отключено")
}

fn validate_trace(entry: &TraceEntry) -> Result<FileIdentity> {
    if crate::win::elevation::is_elevated() {
        bail!("Для изменения пользовательских следов запустите ChipClean без прав администратора");
    }
    let roots = user_trace_roots(entry.category);
    let guard = GuardedPath::pin(&entry.path)?;
    if guard.stamp()? != entry.stamp {
        bail!("Объект изменился после проверки: {}", entry.path.display());
    }
    let direct = entry.category != TraceCategoryId::BrokenShortcuts;
    if let TraceKind::Shortcut { target } = &entry.kind
        && (!is_lnk(&entry.path)
            || !guard.metadata()?.is_file()
            || !matches!(target.try_exists(), Ok(false))
            || !root_exists(target)
            || is_windows_apps(target))
    {
        bail!(
            "Не подтверждено, что ярлык по-прежнему не работает: {}",
            entry.path.display()
        );
    }
    approved_root(&guard, &roots, profile_identity()?, direct, false)
}

pub fn delete_entries(entries: &[TraceEntry]) -> DeleteOutcome {
    delete_entries_checked(entries, |entry| validate_trace(entry).map(Some))
}

fn delete_entries_checked(
    entries: &[TraceEntry],
    validate: impl Fn(&TraceEntry) -> Result<Option<FileIdentity>>,
) -> DeleteOutcome {
    let mut outcome = DeleteOutcome::default();

    for entry in entries {
        let result = if entry.category != TraceCategoryId::BrokenShortcuts {
            Err(anyhow::anyhow!(
                "Безвозвратное удаление папок временно отключено: состав каталога не зафиксирован"
            ))
        } else {
            validate(entry).and_then(|scope| {
                path_guard::delete_file_scoped(&entry.path, entry.stamp, scope).map_err(Into::into)
            })
        };
        match result {
            Ok(()) => {
                outcome.deleted += 1;
                journal(json!({
                    "ts": now(),
                    "event": "trace_deleted_permanently",
                    "category": entry.category.key(),
                    "path": entry.path.display().to_string(),
                }));
            }
            Err(err) => {
                outcome
                    .errors
                    .push(format!("{}: {err}", entry.path.display()));
                journal(json!({
                    "ts": now(),
                    "event": "trace_delete_failed",
                    "category": entry.category.key(),
                    "path": entry.path.display().to_string(),
                    "error": err.to_string(),
                }));
            }
        }
    }

    outcome
}

pub fn quarantine_entries(entries: &[TraceEntry]) -> Result<usize> {
    let _lock = quarantine::lock_mutations();
    let scopes = entries
        .iter()
        .map(validate_trace)
        .collect::<Result<Vec<_>>>()?;
    let dir = config::traces_quarantine_dir();
    let parent = dir.parent().context("Каталог карантина недоступен")?;
    let guard = GuardedPath::pin(parent)?;
    if !guard.within_root(profile_identity()?)? {
        bail!("Карантин вне профиля пользователя");
    }
    quarantine_entries_with_scopes(entries, &config::traces_store_path(), &dir, Some(&scopes))
}

#[cfg(test)]
fn quarantine_entries_with_paths(
    entries: &[TraceEntry],
    store_path: &Path,
    quarantine_dir: &Path,
) -> Result<usize> {
    quarantine_entries_with_scopes(entries, store_path, quarantine_dir, None)
}

fn quarantine_entries_with_scopes(
    entries: &[TraceEntry],
    store_path: &Path,
    quarantine_dir: &Path,
    scopes: Option<&[FileIdentity]>,
) -> Result<usize> {
    fs::create_dir_all(quarantine_dir)
        .with_context(|| format!("не удалось создать {}", quarantine_dir.display()))?;

    let root_guard = GuardedPath::pin(quarantine_dir)?;
    let quarantine_id = root_guard.identity()?;
    let mut store = load_store(store_path)?;
    let mut moved = 0;
    for (index, entry) in entries.iter().enumerate() {
        let stored = unique_quarantine_path(quarantine_dir, &entry.path);
        // Save the recovery mapping before moving the last copy. If the process
        // stops immediately after rename, the object is already discoverable
        // in the index. If rename fails, clean up the unfulfilled record.
        store.entries.push(QuarantinedTrace {
            identity: Some(entry.stamp.identity),
            category: entry.category,
            title: entry.title.clone(),
            detail: entry.detail.clone(),
            original_path: entry.path.clone(),
            stored_path: stored.clone(),
            quarantined_at: now(),
        });
        save_store(store_path, &store)?;
        let scope = scopes.and_then(|scopes| scopes.get(index)).copied();
        if let Err(err) = fs_move::move_path_scoped(
            &entry.path,
            &stored,
            Some(entry.stamp),
            scope,
            Some(quarantine_id),
        ) {
            store.entries.pop();
            if let Err(index_err) = save_store(store_path, &store) {
                return Err(err).context(format!(
                    "перенос не выполнен, не удалось обновить индекс: {index_err}"
                ));
            }
            return Err(err).with_context(|| {
                format!(
                    "не удалось переместить {} (ранее перемещено: {moved})",
                    entry.path.display()
                )
            });
        }
        moved += 1;
        journal(json!({
            "ts": now(),
            "event": "trace_quarantined",
            "category": entry.category.key(),
            "original": entry.path.display().to_string(),
            "quarantine": stored.display().to_string(),
        }));
    }
    Ok(moved)
}

pub fn restore_quarantined(entry: &QuarantinedTrace) -> Result<()> {
    if crate::win::elevation::is_elevated() {
        bail!(
            "Для восстановления пользовательских следов запустите ChipClean без прав администратора"
        );
    }
    let _lock = quarantine::lock_mutations();
    let roots = user_trace_roots(entry.category);
    let profile = profile_identity()?;
    let quarantine_dir = config::traces_quarantine_dir();
    let root_guard = GuardedPath::pin(&quarantine_dir)?;
    if !root_guard.within_root(profile)? {
        bail!("Карантин вне профиля пользователя");
    }
    restore_quarantined_scoped(
        entry,
        &config::traces_store_path(),
        &quarantine_dir,
        &roots,
        entry.category != TraceCategoryId::BrokenShortcuts,
        Some(profile),
    )
}

#[cfg(test)]
fn restore_quarantined_with_paths(
    entry: &QuarantinedTrace,
    store_path: &Path,
    quarantine_dir: &Path,
    allowed_roots: &[PathBuf],
    direct_child: bool,
) -> Result<()> {
    restore_quarantined_scoped(
        entry,
        store_path,
        quarantine_dir,
        allowed_roots,
        direct_child,
        None,
    )
}

fn restore_quarantined_scoped(
    entry: &QuarantinedTrace,
    store_path: &Path,
    quarantine_dir: &Path,
    allowed_roots: &[PathBuf],
    direct_child: bool,
    profile: Option<FileIdentity>,
) -> Result<()> {
    let identity = entry.identity.context("Старая запись не содержит проверенного идентификатора. Восстановите файл вручную; запись сохранена.")?;
    let mut store = load_store(store_path)?;
    if !store.entries.contains(entry) {
        bail!("Объект не найден в индексе карантина");
    }
    if entry.original_path.try_exists()? {
        bail!(
            "Исходный путь уже существует: {}",
            entry.original_path.display()
        );
    }
    if !entry.stored_path.try_exists()? {
        bail!(
            "Объект карантина не найден: {}",
            entry.stored_path.display()
        );
    }
    path_guard::ensure_not_reparse(&entry.stored_path)?;
    let quarantine_roots = [quarantine_dir.to_path_buf()];
    path_guard::ensure_existing_within(&entry.stored_path, &quarantine_roots)?;

    let destination = path_guard::canonical_destination(&entry.original_path)?;
    if direct_child {
        path_guard::ensure_direct_child(&destination, allowed_roots)?;
    } else {
        path_guard::ensure_within(&destination, allowed_roots)?;
    }

    let source_guard = GuardedPath::pin(&entry.stored_path)?;
    let stamp = source_guard.stamp()?;
    if identity != stamp.identity {
        bail!("Объект в карантине заменён; восстановление отменено");
    }
    let quarantine_guard = GuardedPath::pin(quarantine_dir)?;
    let quarantine_id = quarantine_guard.identity()?;
    if !source_guard.parent_in_scope(quarantine_id, true)? {
        bail!("Объект вне карантина");
    }
    let parent_guard = GuardedPath::pin(
        destination
            .parent()
            .context("Каталог назначения отсутствует")?,
    )?;
    let destination_scope = if let Some(profile) = profile {
        Some(approved_root(
            &parent_guard,
            allowed_roots,
            profile,
            direct_child,
            true,
        )?)
    } else {
        None
    };
    drop(source_guard);
    fs_move::move_path_scoped(
        &entry.stored_path,
        &destination,
        Some(stamp),
        Some(quarantine_id),
        destination_scope,
    )
    .with_context(|| {
        format!(
            "не удалось вернуть {} на место {}",
            entry.stored_path.display(),
            destination.display()
        )
    })?;

    store.entries.retain(|item| item != entry);
    if let Err(err) = save_store(store_path, &store) {
        return Err(err).context(format!("Объект уже восстановлен в {}, но индекс не обновлён. Повторно перемещать его не нужно.", destination.display()));
    }

    journal(json!({
        "ts": now(),
        "event": "trace_restored",
        "original": destination.display().to_string(),
    }));

    Ok(())
}

pub fn load_quarantine() -> Result<TraceStore> {
    load_store(&config::traces_store_path())
}

fn load_store(path: &Path) -> Result<TraceStore> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(TraceStore::default()),
        Err(err) => {
            return Err(err).with_context(|| format!("не удалось прочитать {}", path.display()));
        }
    };

    serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .with_context(|| format!("не удалось разобрать {}", path.display()))
}

fn save_store(path: &Path, store: &TraceStore) -> Result<()> {
    fs_atomic::write_json_atomic(path, store)
}

fn unique_quarantine_path(dir: &Path, original: &Path) -> PathBuf {
    let stamp = Utc::now().format("%Y%m%d-%H%M%S-%3f");
    let name = original
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "trace".to_owned());
    let mut candidate = dir.join(format!("{stamp}-{name}"));
    let mut counter = 1_u32;

    while candidate.exists() {
        candidate = dir.join(format!("{stamp}-{counter}-{name}"));
        counter += 1;
    }

    candidate
}

fn journal(event: serde_json::Value) {
    match Journal::open() {
        Ok(mut journal) => {
            if let Err(err) = journal.record(event) {
                tracing::warn!(%err, "failed to write trace journal event");
            } else {
                let _ = journal.flush();
            }
        }
        Err(err) => tracing::warn!(%err, "failed to open operations journal"),
    }
}

fn now() -> String {
    Utc::now().to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("traces.json");
        let store = TraceStore {
            entries: vec![QuarantinedTrace {
                identity: None,
                category: TraceCategoryId::BrokenShortcuts,
                title: "test.lnk".to_owned(),
                detail: "missing".to_owned(),
                original_path: PathBuf::from(r"C:\Desktop\test.lnk"),
                stored_path: PathBuf::from(r"C:\Quarantine\test.lnk"),
                quarantined_at: now(),
            }],
        };

        save_store(&path, &store).unwrap();
        let loaded = load_store(&path).unwrap();
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].title, "test.lnk");
    }

    #[test]
    fn quarantines_and_restores_a_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("broken.lnk");
        fs::write(&original, b"shortcut").unwrap();

        let store_path = dir.path().join("store.json");
        let quarantine_dir = dir.path().join("quarantine");
        let entry = TraceEntry {
            stamp: GuardedPath::observe(&original).unwrap().stamp().unwrap(),
            category: TraceCategoryId::BrokenShortcuts,
            title: "broken.lnk".to_owned(),
            detail: "missing".to_owned(),
            path: original.clone(),
            kind: TraceKind::Shortcut {
                target: PathBuf::from(r"C:\Missing\app.exe"),
            },
        };

        assert_eq!(
            quarantine_entries_with_paths(&[entry], &store_path, &quarantine_dir,).unwrap(),
            1
        );
        assert!(!original.exists());
        let store = load_store(&store_path).unwrap();
        assert_eq!(store.entries.len(), 1);

        let roots = vec![dir.path().to_path_buf()];
        restore_quarantined_with_paths(
            &store.entries[0],
            &store_path,
            &quarantine_dir,
            &roots,
            false,
        )
        .unwrap();
        assert!(original.exists());
        assert!(load_store(&store_path).unwrap().entries.is_empty());
    }

    #[test]
    fn permanently_deletes_only_shortcut_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("broken.lnk");
        fs::write(&file, b"shortcut").unwrap();
        let folder = dir.path().join("OrphanApp");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("unins000.exe"), b"stub").unwrap();

        let entries = vec![
            TraceEntry {
                stamp: GuardedPath::observe(&file).unwrap().stamp().unwrap(),
                category: TraceCategoryId::BrokenShortcuts,
                title: "broken.lnk".to_owned(),
                detail: "missing".to_owned(),
                path: file.clone(),
                kind: TraceKind::Shortcut {
                    target: PathBuf::from(r"C:\Missing\app.exe"),
                },
            },
            TraceEntry {
                stamp: GuardedPath::observe(&folder).unwrap().stamp().unwrap(),
                category: TraceCategoryId::OrphanedFolders,
                title: "OrphanApp".to_owned(),
                detail: "orphan".to_owned(),
                path: folder.clone(),
                kind: TraceKind::OrphanFolder {
                    evidence: folder.join("unins000.exe"),
                },
            },
        ];

        let outcome = delete_entries_checked(&entries, |_| Ok(None));
        assert_eq!(outcome.deleted, 1);
        assert_eq!(outcome.errors.len(), 1);
        assert!(!file.exists());
        assert!(folder.join("unins000.exe").exists());
    }

    #[test]
    fn quarantines_and_restores_a_temporary_folder() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("OrphanApp");
        fs::create_dir_all(&original).unwrap();
        fs::write(original.join("unins000.exe"), b"stub").unwrap();

        let store_path = dir.path().join("store.json");
        let quarantine_dir = dir.path().join("quarantine");
        let entry = TraceEntry {
            stamp: GuardedPath::observe(&original).unwrap().stamp().unwrap(),
            category: TraceCategoryId::OrphanedFolders,
            title: "OrphanApp".to_owned(),
            detail: "orphan".to_owned(),
            path: original.clone(),
            kind: TraceKind::OrphanFolder {
                evidence: original.join("unins000.exe"),
            },
        };

        quarantine_entries_with_paths(&[entry], &store_path, &quarantine_dir).unwrap();
        assert!(!original.exists());
        let store = load_store(&store_path).unwrap();
        let roots = vec![dir.path().to_path_buf()];
        restore_quarantined_with_paths(
            &store.entries[0],
            &store_path,
            &quarantine_dir,
            &roots,
            true,
        )
        .unwrap();
        assert!(original.exists());
        assert!(original.join("unins000.exe").exists());
    }

    #[test]
    fn restore_refuses_replaced_quarantine_object() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("broken.lnk");
        fs::write(&original, b"original").unwrap();
        let store_path = dir.path().join("store.json");
        let quarantine_dir = dir.path().join("quarantine");
        let entry = TraceEntry {
            stamp: GuardedPath::observe(&original).unwrap().stamp().unwrap(),
            category: TraceCategoryId::BrokenShortcuts,
            title: "broken.lnk".to_owned(),
            detail: "test".to_owned(),
            path: original.clone(),
            kind: TraceKind::Shortcut {
                target: PathBuf::from(r"C:\Missing\app.exe"),
            },
        };
        quarantine_entries_with_paths(&[entry], &store_path, &quarantine_dir).unwrap();
        let store = load_store(&store_path).unwrap();
        let stored = &store.entries[0].stored_path;
        fs::rename(stored, dir.path().join("saved-original")).unwrap();
        fs::write(stored, b"different").unwrap();
        assert!(
            restore_quarantined_with_paths(
                &store.entries[0],
                &store_path,
                &quarantine_dir,
                &[dir.path().to_path_buf()],
                false
            )
            .is_err()
        );
        assert!(!original.exists());
        assert_eq!(fs::read(stored).unwrap(), b"different");
        assert_eq!(load_store(&store_path).unwrap().entries, store.entries);
    }

    #[test]
    fn legacy_entry_without_identity_is_retained_for_manual_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let quarantine = dir.path().join("quarantine");
        fs::create_dir(&quarantine).unwrap();
        let stored = quarantine.join("item.lnk");
        fs::write(&stored, b"legacy").unwrap();
        let original = dir.path().join("item.lnk");
        let store_path = dir.path().join("index.json");
        let entry = QuarantinedTrace {
            identity: None,
            category: TraceCategoryId::BrokenShortcuts,
            title: "legacy".to_owned(),
            detail: "test".to_owned(),
            original_path: original.clone(),
            stored_path: stored.clone(),
            quarantined_at: now(),
        };
        save_store(
            &store_path,
            &TraceStore {
                entries: vec![entry.clone()],
            },
        )
        .unwrap();
        assert!(
            restore_quarantined_with_paths(
                &entry,
                &store_path,
                &quarantine,
                &[dir.path().to_path_buf()],
                false
            )
            .is_err()
        );
        assert_eq!(fs::read(&stored).unwrap(), b"legacy");
        assert!(!original.exists());
        assert_eq!(load_store(&store_path).unwrap().entries, vec![entry]);
    }

    #[test]
    fn approved_root_must_be_inside_the_pinned_profile() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        let outside = dir.path().join("machine");
        fs::create_dir(&profile).unwrap();
        fs::create_dir(&outside).unwrap();
        let profile_id = GuardedPath::pin(&profile).unwrap().identity().unwrap();
        let target = outside.join("item.lnk");
        fs::write(&target, b"test").unwrap();
        let guard = GuardedPath::pin(&target).unwrap();
        assert!(approved_root(&guard, &[outside], profile_id, false, false).is_err());
    }

    #[test]
    fn refuses_to_restore_from_outside_quarantine() {
        let dir = tempfile::tempdir().unwrap();
        let quarantine = dir.path().join("quarantine");
        let allowed = dir.path().join("Allowed");
        fs::create_dir_all(&quarantine).unwrap();
        fs::create_dir_all(&allowed).unwrap();

        let stored = dir.path().join("outside.lnk");
        fs::write(&stored, b"shortcut").unwrap();
        let original = allowed.join("restored.lnk");
        let store_path = dir.path().join("store.json");
        let entry = QuarantinedTrace {
            identity: Some(GuardedPath::observe(&stored).unwrap().identity().unwrap()),
            category: TraceCategoryId::BrokenShortcuts,
            title: "restored.lnk".to_owned(),
            detail: "test".to_owned(),
            original_path: original.clone(),
            stored_path: stored.clone(),
            quarantined_at: now(),
        };
        save_store(
            &store_path,
            &TraceStore {
                entries: vec![entry.clone()],
            },
        )
        .unwrap();

        let result = restore_quarantined_with_paths(
            &entry,
            &store_path,
            &quarantine,
            std::slice::from_ref(&allowed),
            false,
        );
        assert!(result.is_err());
        assert!(stored.exists());
        assert!(!original.exists());
    }

    #[test]
    fn refuses_to_restore_outside_allowed_roots() {
        let dir = tempfile::tempdir().unwrap();
        let quarantine = dir.path().join("quarantine");
        let allowed = dir.path().join("Allowed");
        let outside = dir.path().join("Outside");
        fs::create_dir_all(&quarantine).unwrap();
        fs::create_dir_all(&allowed).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let stored = quarantine.join("item.lnk");
        fs::write(&stored, b"shortcut").unwrap();
        let original = outside.join("restored.lnk");
        let store_path = dir.path().join("store.json");
        let entry = QuarantinedTrace {
            identity: Some(GuardedPath::observe(&stored).unwrap().identity().unwrap()),
            category: TraceCategoryId::BrokenShortcuts,
            title: "restored.lnk".to_owned(),
            detail: "test".to_owned(),
            original_path: original.clone(),
            stored_path: stored.clone(),
            quarantined_at: now(),
        };
        save_store(
            &store_path,
            &TraceStore {
                entries: vec![entry.clone()],
            },
        )
        .unwrap();

        let result = restore_quarantined_with_paths(
            &entry,
            &store_path,
            &quarantine,
            std::slice::from_ref(&allowed),
            false,
        );
        assert!(result.is_err());
        assert!(stored.exists());
        assert!(!original.exists());
    }

    #[test]
    fn matches_installed_name_tokens() {
        let mut tokens = BTreeSet::new();
        tokens.extend(name_tokens("Discord Inc."));
        tokens.extend(name_tokens("Mozilla"));

        assert!(folder_matches_installed("Discord", &tokens));
        assert!(folder_matches_installed("Mozilla", &tokens));
        assert!(!folder_matches_installed("SomeOrphanApp", &tokens));
    }

    #[test]
    fn detects_referenced_paths() {
        let references = vec![normalize_path(Path::new(r"C:\Program Files\Vendor\App"))];
        assert!(is_referenced(
            Path::new(r"C:\Program Files\Vendor\App\bin"),
            &references
        ));
        assert!(is_referenced(
            Path::new(r"C:\Program Files\Vendor"),
            &references
        ));
        assert!(!is_referenced(
            Path::new(r"C:\Program Files\Vendor\Other"),
            &references
        ));
    }

    #[test]
    fn rejects_empty_relative_and_root_references() {
        assert!(!is_absolute_reference(Path::new("")));
        assert!(!is_absolute_reference(Path::new("RUNDLL32.EXE")));
        assert!(!is_absolute_reference(Path::new(r"C:\")));
        assert!(!is_absolute_reference(Path::new(r"C:")));
        assert!(is_absolute_reference(Path::new(r"C:\Program Files\App")));
    }
}
