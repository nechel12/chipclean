use std::{
    collections::BTreeSet,
    fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, bail};
use crossbeam_channel::Sender;
use egui_phosphor::regular as ph;
use serde::{Deserialize, Serialize};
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
        model::Risk,
        path_guard::{FileIdentity, GuardedPath},
        uninstall::{self, ProgramCommand, ProgramEntry},
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TraceCategoryId {
    BrokenShortcuts,
    OrphanedFolders,
    DeepLeftovers,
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
    pub observed_bytes: Option<u64>,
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
            let Ok(metadata) = guard.metadata() else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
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
                observed_bytes: Some(metadata.len()),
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
            let Ok(metadata) = guard.metadata() else {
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
                observed_bytes: None,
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
            let Ok(metadata) = guard.metadata() else {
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
                observed_bytes: None,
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

/// The ordinary application may only read legacy index records. Do not dispatch
/// old restoration requests through this backend, even in a debug or medium
/// process. A separate verified user-tools operation will own any future move.
pub(crate) fn restore_quarantined(_entry: &QuarantinedTrace) -> Result<()> {
    bail!(
        "{}",
        crate::i18n::tr(
            "Следы доступны только для диагностики. Запись восстановления сохранена; используйте проверенное пользовательское восстановление или верните данные вручную.",
            "Traces are diagnostic-only here. The recovery record is preserved; use verified user recovery or restore the data manually.",
        )
    )
}

const MAX_INDEX_BYTES: u64 = 16 * 1024 * 1024;

pub fn load_quarantine() -> Result<TraceStore> {
    let path = config::traces_store_path();
    let name = path.file_name().context("missing trace index name")?;
    let Some(parent) = config::verified_log_dir(false)? else {
        return Ok(TraceStore::default());
    };
    let guard = match parent.pin_child(name) {
        Ok(guard) => guard,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(TraceStore::default()),
        Err(err) => return Err(err).context("could not open trace recovery index"),
    };
    let metadata = guard.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_INDEX_BYTES {
        bail!("Trace recovery index is not a regular file or is too large; it has been preserved.");
    }
    // Read through the pinned file, never through a second path lookup. No
    // repair, rewrite or cleanup of a malformed/legacy index is attempted here.
    let mut file = guard.file();
    decode_store(&mut file)
}

fn decode_store(reader: &mut impl Read) -> Result<TraceStore> {
    let mut raw = Vec::new();
    reader.take(MAX_INDEX_BYTES + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_INDEX_BYTES {
        bail!("Trace recovery index exceeds the diagnostic read limit");
    }
    let raw = std::str::from_utf8(&raw).context("invalid UTF-8 trace recovery index")?;
    serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .context("could not decode trace recovery index; original data is preserved")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY: &str = r#"{"entries":[{"category":"BrokenShortcuts","title":"legacy.lnk","detail":"missing", "original_path":"fixture-old.lnk","stored_path":"fixture-stored.lnk","quarantined_at":"fixture"}]}"#;

    #[test]
    fn legacy_index_remains_visible_without_identity_or_mutation() {
        let index = decode_store(&mut LEGACY.as_bytes()).unwrap();
        assert_eq!(index.entries.len(), 1);
        let entry = &index.entries[0];
        assert!(entry.identity.is_none());
        assert_eq!(entry.original_path, Path::new("fixture-old.lnk"));
        assert_eq!(entry.stored_path, Path::new("fixture-stored.lnk"));
        let error = restore_quarantined(entry).unwrap_err().to_string();
        assert!(error.contains("diagnostic-only") || error.contains("только для диагностики"));
        assert_eq!(
            serde_json::from_str::<TraceStore>(LEGACY).unwrap().entries,
            index.entries
        );
    }

    #[test]
    fn malformed_index_does_not_become_an_empty_inventory() {
        assert!(decode_store(&mut &b"{broken"[..]).is_err());
        assert!(decode_store(&mut &b"{\"entries\": ["[..]).is_err());
        assert!(decode_store(&mut &b"\xff"[..]).is_err());
        let mut oversized = std::io::repeat(b' ').take(MAX_INDEX_BYTES + 1);
        assert!(decode_store(&mut oversized).is_err());
        assert!(
            decode_store(&mut &b"{\"entries\":[]}"[..])
                .unwrap()
                .entries
                .is_empty()
        );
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
