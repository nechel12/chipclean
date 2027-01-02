use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::OnceLock,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::core::{
    fs_atomic,
    path_guard::{self, FileStamp, GuardedPath},
};
use crate::i18n::tr;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub max_cleanup: bool,
    pub downloads_older_than_days: u32,
    pub background_cleanup_enabled: bool,
    pub background_cleanup_hour: u32,
    pub background_cleanup_minute: u32,
    pub startup_check_enabled: bool,
    pub lang: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_cleanup: false,
            downloads_older_than_days: 7,
            background_cleanup_enabled: false,
            background_cleanup_hour: 12,
            background_cleanup_minute: 0,
            startup_check_enabled: false,
            lang: "ru".to_owned(),
        }
    }
}

impl Settings {
    fn normalized(mut self) -> Self {
        self.downloads_older_than_days = self.downloads_older_than_days.clamp(1, 365);
        self.background_cleanup_hour = self.background_cleanup_hour.min(23);
        self.background_cleanup_minute = self.background_cleanup_minute.min(59);
        self
    }
}

// Keep the same on-disk directories used by ProjectDirs on Windows. The
// previous dynamic lookup could follow redirected shell folders or fall back
// to the working directory/TEMP. Do not silently relocate existing data.
const APP_LOCAL: &str = r"ChipClean\ChipClean\data";
const APP_ROAMING: &str = r"ChipClean\ChipClean\config";

struct AppDirectory {
    path: PathBuf,
    guard: GuardedPath,
}

struct AppPaths {
    config: AppDirectory,
    data: AppDirectory,
    #[cfg(test)]
    _fixture: tempfile::TempDir,
}

static APP_PATHS: OnceLock<AppPaths> = OnceLock::new();

fn app_dir_under(base: &Path, base_guard: &GuardedPath, relative: &str) -> Result<AppDirectory> {
    let path = base.join(relative);
    let guard =
        fs_atomic::pin_directory_from(base_guard, Path::new(relative), true)?.context(tr(
            "Каталог ChipClean недоступен",
            "ChipClean's data directory is unavailable",
        ))?;
    if !guard.parent_in_scope(base_guard.identity()?, false)? {
        bail!(tr(
            "Каталог ChipClean изменился при проверке",
            "ChipClean's data directory changed during verification"
        ));
    }
    Ok(AppDirectory { path, guard })
}

/// Keep verification and read-only root resolution separate from the first
/// directory creation. The injected providers are also used by fixture tests;
/// none of those tests needs an actual alternate user or a redirected profile.
fn build_app_dirs(
    verify_actor: impl FnOnce() -> Result<()>,
    resolve_local: impl FnOnce() -> Result<(PathBuf, GuardedPath)>,
    resolve_roaming: impl FnOnce() -> Result<(PathBuf, GuardedPath)>,
) -> Result<(AppDirectory, AppDirectory)> {
    verify_actor()?;
    let (local, local_guard) = resolve_local()?;
    let (roaming, roaming_guard) = resolve_roaming()?;
    // Both ordinary roots must be verified before creating either app directory.
    let data = app_dir_under(&local, &local_guard, APP_LOCAL)?;
    let config = app_dir_under(&roaming, &roaming_guard, APP_ROAMING)?;
    Ok((config, data))
}

/// Validate both standard Shell roots before creating any application
/// directories. Keep the directory handles alive throughout the process so
/// later settings, log and recovery paths cannot silently change.
#[cfg(not(test))]
pub(crate) fn initialize_paths() -> Result<()> {
    if APP_PATHS.get().is_none() {
        let (config, data) = build_app_dirs(
            || {
                crate::win::unelevated::verify_current_interactive_actor().context(tr(
                    "Не удалось подтвердить интерактивного пользователя Windows",
                    "Could not verify the interactive Windows user",
                ))
            },
            || {
                crate::win::paths::trusted_local_app_data_guard()?.context(tr(
                    "Локальные данные пользователя недоступны",
                    "Local user data is unavailable",
                ))
            },
            || {
                crate::win::paths::trusted_roaming_app_data_guard()?.context(tr(
                    "Перемещаемые данные пользователя недоступны",
                    "Roaming user data is unavailable",
                ))
            },
        )?;
        let _ = APP_PATHS.set(AppPaths { config, data });
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn initialize_paths() -> Result<()> {
    let _ = app_paths();
    Ok(())
}

#[cfg(test)]
fn test_paths() -> AppPaths {
    // All unit tests using shared app directories use one isolated temporary
    // profile, not the test runner's real application directories.
    let fixture = tempfile::tempdir().expect("test storage");
    let base = fixture.path();
    let local = base.join("Local");
    let roaming = base.join("Roaming");
    let local_guard = fs_atomic::pin_directory(&local, true).unwrap().unwrap();
    let roaming_guard = fs_atomic::pin_directory(&roaming, true).unwrap().unwrap();
    let (config, data) = build_app_dirs(
        || Ok(()),
        || Ok((local, local_guard)),
        || Ok((roaming, roaming_guard)),
    )
    .unwrap();
    AppPaths {
        config,
        data,
        _fixture: fixture,
    }
}

fn app_paths() -> &'static AppPaths {
    #[cfg(test)]
    {
        APP_PATHS.get_or_init(test_paths)
    }
    #[cfg(not(test))]
    {
        APP_PATHS
            .get()
            .expect("verified storage must be initialized before app operations")
    }
}

pub fn config_dir() -> PathBuf {
    app_paths().config.path.clone()
}

pub fn log_dir() -> PathBuf {
    app_paths().data.path.clone()
}

/// Verify an exact cached app directory or a descendant using its pinned
/// root identity. Never create anything at a path outside those two roots.
pub(crate) fn verified_app_directory(path: &Path, create: bool) -> Result<Option<GuardedPath>> {
    verified_app_directory_in(app_paths(), path, create)
}

fn verified_app_directory_in(
    paths: &AppPaths,
    path: &Path,
    create: bool,
) -> Result<Option<GuardedPath>> {
    path_guard::checked_prefixes(path)?;
    let root = root_for(paths, path).context(tr(
        "Путь находится вне каталога ChipClean",
        "Path is outside ChipClean's data directories",
    ))?;
    let relative = path.strip_prefix(&root.path)?;
    fs_atomic::pin_directory_from(&root.guard, relative, create)
}

fn root_for<'a>(paths: &'a AppPaths, path: &Path) -> Option<&'a AppDirectory> {
    [&paths.config, &paths.data]
        .into_iter()
        .find(|root| path.starts_with(&root.path))
}

pub(crate) fn app_directory_is_known(path: &Path) -> bool {
    APP_PATHS
        .get()
        .is_some_and(|paths| root_for(paths, path).is_some())
}

/// App-owned writes must use the original validated root handle, not resolve
/// the drive mapping or path prefix again. Other callers (for example an
/// explicitly chosen export or a temporary fixture) have their own authority.
pub(crate) fn pinned_app_parent(path: &Path) -> Result<Option<GuardedPath>> {
    if app_directory_is_known(path) {
        let guard =
            verified_app_directory(path, true)?.context("verified app parent unavailable")?;
        Ok(Some(guard))
    } else {
        Ok(None)
    }
}

pub(crate) fn verified_log_dir(create: bool) -> Result<Option<GuardedPath>> {
    verified_app_directory(&log_dir(), create)
}

pub(crate) fn verified_config_dir(create: bool) -> Result<Option<GuardedPath>> {
    verified_app_directory(&config_dir(), create)
}

/// A diagnostic log belongs to this process alone. Do not follow or append to
/// a pre-existing daily log, which may have been replaced by another process.
pub(crate) fn new_session_log() -> Result<fs::File> {
    let dir = verified_log_dir(true)?.context("diagnostic log directory unavailable")?;
    let stamp = chrono::Utc::now().format("%Y-%m-%d_%H-%M-%S%.6f");
    for attempt in 0..64 {
        let name = format!("chipclean-{stamp}-{}-{attempt}.log", std::process::id());
        match dir.create_file_child(std::ffi::OsStr::new(&name)) {
            Ok(file) => return Ok(file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }
    bail!("Could not reserve a diagnostic session log");
}

pub fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

pub fn registry_ignore_path() -> PathBuf {
    config_dir().join("registry-ignored.json")
}

pub fn journal_path() -> PathBuf {
    log_dir().join("operations.jsonl")
}

pub fn background_result_path() -> PathBuf {
    log_dir().join("last-background.json")
}

pub fn backups_dir() -> PathBuf {
    log_dir().join("backups")
}

pub fn snapshots_dir() -> PathBuf {
    log_dir().join("snapshots")
}

pub fn community_db_path() -> PathBuf {
    log_dir().join("winapp2.ini")
}

pub fn startup_store_path() -> PathBuf {
    log_dir().join("disabled-startup.json")
}

pub fn startup_quarantine_dir() -> PathBuf {
    log_dir().join("startup-disabled")
}

pub fn disabled_services_path() -> PathBuf {
    log_dir().join("disabled-services.json")
}

pub fn traces_store_path() -> PathBuf {
    log_dir().join("traces-quarantine.json")
}

pub fn traces_quarantine_dir() -> PathBuf {
    log_dir().join("traces-quarantine")
}

/// A missing first-run settings file uses defaults. Existing unreadable,
/// redirected or malformed data is an error, not permission to overwrite it.
pub(crate) fn load_checked() -> Result<Settings> {
    let path = settings_path();
    read_settings_or_default(&path).with_context(|| {
        format!(
            "Не удалось прочитать настройки {} / Could not read settings",
            path.display()
        )
    })
}

fn read_settings_or_default(path: &Path) -> Result<Settings> {
    Ok(SettingsSnapshot::read(path)?.settings)
}

/// Missing first-run settings are valid at startup, but they are NOT proof
/// that a requested permission stop was actually published and retained.
pub(crate) fn load_existing_checked() -> Result<Settings> {
    read_existing_settings(&settings_path())
}

fn read_existing_settings(path: &Path) -> Result<Settings> {
    let snapshot = SettingsSnapshot::read(path)?;
    if snapshot.stamp.is_none() {
        bail!("Expected saved settings file is missing");
    }
    Ok(snapshot.settings)
}

// Keep the authorized directory alive across parse and publish. The file pin
// excludes external writers while we decode and take the version of those bytes.
struct SettingsSnapshot<'a> {
    parent: GuardedPath,
    name: &'a std::ffi::OsStr,
    stamp: Option<FileStamp>,
    settings: Settings,
}

impl<'a> SettingsSnapshot<'a> {
    fn read(path: &'a Path) -> Result<Self> {
        const MAX_SETTINGS_BYTES: u64 = 128 * 1024;
        let name = path.file_name().context("settings filename missing")?;
        path_guard::validate_child_name(name)?;
        let parent =
            fs_atomic::pin_directory(path.parent().context("settings parent missing")?, false)?
                .context("settings parent unavailable")?;
        let (settings, stamp) = match parent.pin_child(name) {
            Ok(guard) => {
                let stamp = guard.stamp()?;
                if !guard.metadata()?.is_file() || stamp.size > MAX_SETTINGS_BYTES {
                    bail!("invalid settings file");
                }
                let mut raw = String::new();
                guard
                    .file()
                    .try_clone()?
                    .take(MAX_SETTINGS_BYTES + 1)
                    .read_to_string(&mut raw)?;
                if raw.len() as u64 > MAX_SETTINGS_BYTES {
                    bail!("settings file is too large");
                }
                let settings =
                    serde_json::from_str::<Settings>(raw.trim_start_matches('\u{feff}'))?;
                (settings.normalized(), Some(stamp))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => (Settings::default(), None),
            Err(err) => return Err(err.into()),
        };
        Ok(Self {
            parent,
            name,
            stamp,
            settings,
        })
    }

    fn replace(self, settings: &Settings) -> Result<()> {
        fs_atomic::write_json_if_unchanged(&self.parent, self.name, self.stamp, settings)
    }
}

// Compare the authorized settings snapshot instead of overwriting externally
// edited preferences with a stale UI snapshot.
pub(crate) fn save_if_current(before: &Settings, after: &Settings) -> Result<()> {
    let _guard = verified_config_dir(true)?.context("settings directory missing")?;
    save_if_current_at(&settings_path(), before, after)
}

pub(crate) fn save_existing_if_current(before: &Settings, after: &Settings) -> Result<()> {
    let _guard = verified_config_dir(true)?.context("settings directory missing")?;
    save_existing_if_current_at(&settings_path(), before, after)
}

fn save_if_current_at(path: &Path, before: &Settings, after: &Settings) -> Result<()> {
    replace_if_current(SettingsSnapshot::read(path)?, before, after, false)
}

fn save_existing_if_current_at(path: &Path, before: &Settings, after: &Settings) -> Result<()> {
    replace_if_current(SettingsSnapshot::read(path)?, before, after, true)
}

fn replace_if_current(
    snapshot: SettingsSnapshot<'_>,
    before: &Settings,
    after: &Settings,
    existing_required: bool,
) -> Result<()> {
    if existing_required && snapshot.stamp.is_none() {
        bail!("Expected saved settings file is missing");
    }
    if snapshot.settings != *before {
        bail!("Settings changed since review; reopen ChipClean");
    }
    snapshot.replace(after)
}

#[cfg(test)]
fn save_settings_at(path: &Path, settings: &Settings) -> Result<()> {
    SettingsSnapshot::read(path)?.replace(settings)
}

pub fn open_dir(path: &Path) -> Result<()> {
    let guard = verified_app_directory(path, true)?.context("application directory missing")?;
    crate::core::uninstall::open_pinned_directory(path, &guard).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrelated_ui_save_cannot_restore_an_externally_disabled_schedule() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("settings.json");
        let before = Settings {
            background_cleanup_enabled: true,
            ..Default::default()
        };
        save_settings_at(&path, &before).unwrap();
        let external = Settings {
            background_cleanup_enabled: false,
            ..before.clone()
        };
        save_settings_at(&path, &external).unwrap();
        let language_change = Settings {
            lang: "en".into(),
            ..before.clone()
        };
        assert!(save_if_current_at(&path, &before, &language_change).is_err());
        assert_eq!(read_existing_settings(&path).unwrap(), external);
    }

    #[test]
    fn missing_file_is_not_proof_of_durable_off_or_authority_to_reenable() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("settings.json");
        let off = Settings::default();
        save_if_current_at(&path, &off, &off).unwrap();
        assert_eq!(read_existing_settings(&path).unwrap(), off);
        fs::remove_file(&path).unwrap();
        assert_eq!(read_settings_or_default(&path).unwrap(), off);
        assert!(read_existing_settings(&path).is_err());
        let enabled = Settings {
            background_cleanup_enabled: true,
            ..off.clone()
        };
        assert!(save_existing_if_current_at(&path, &off, &enabled).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn schedule_setting_write_requires_the_reviewed_settings_snapshot() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("settings.json");
        let before = Settings {
            background_cleanup_enabled: true,
            ..Default::default()
        };
        save_settings_at(&path, &before).unwrap();
        let mut external = before.clone();
        external.downloads_older_than_days = 99;
        save_settings_at(&path, &external).unwrap();
        let mut disabled = before.clone();
        disabled.background_cleanup_enabled = false;
        assert!(save_if_current_at(&path, &before, &disabled).is_err());
        assert_eq!(read_settings_or_default(&path).unwrap(), external);
        let mut reviewed = external.clone();
        reviewed.background_cleanup_enabled = false;
        assert!(save_if_current_at(&path, &external, &reviewed).is_ok());
        assert_eq!(read_settings_or_default(&path).unwrap(), reviewed);
    }

    #[test]
    fn rejected_actor_never_resolves_or_creates_profile_storage() {
        let result = build_app_dirs(
            || anyhow::bail!("fixture: another interactive actor"),
            || panic!("LocalAppData must not be resolved before actor verification"),
            || panic!("RoamingAppData must not be resolved before actor verification"),
        );
        assert!(result.is_err());
    }

    #[test]
    fn unverified_second_root_does_not_create_first_application_directory() {
        let fixture = tempfile::tempdir().unwrap();
        let local = fixture.path().join("Local");
        fs::create_dir(&local).unwrap();
        let guard = GuardedPath::pin(&local).unwrap();
        let result = build_app_dirs(
            || Ok(()),
            || Ok((local.clone(), guard)),
            || anyhow::bail!("fixture: redirected RoamingAppData"),
        );
        assert!(result.is_err());
        assert!(!local.join("ChipClean").exists());
    }

    #[test]
    fn both_resolvers_run_after_actor_verification_and_before_creation() {
        use std::cell::RefCell;
        let fixture = tempfile::tempdir().unwrap();
        let local = fixture.path().join("Local");
        let roaming = fixture.path().join("Roaming");
        fs::create_dir(&local).unwrap();
        fs::create_dir(&roaming).unwrap();
        let events = RefCell::new(Vec::new());
        let (config, data) = build_app_dirs(
            || {
                events.borrow_mut().push("actor");
                Ok(())
            },
            || {
                events.borrow_mut().push("local");
                Ok((local.clone(), GuardedPath::pin(&local)?))
            },
            || {
                events.borrow_mut().push("roaming");
                assert!(!local.join("ChipClean").exists());
                assert!(!roaming.join("ChipClean").exists());
                Ok((roaming.clone(), GuardedPath::pin(&roaming)?))
            },
        )
        .unwrap();
        assert_eq!(*events.borrow(), ["actor", "local", "roaming"]);
        assert_eq!(config.path, roaming.join(APP_ROAMING));
        assert_eq!(data.path, local.join(APP_LOCAL));
        assert!(config.guard.metadata().unwrap().is_dir());
        assert!(data.guard.metadata().unwrap().is_dir());
    }

    #[test]
    fn known_directory_creation_uses_held_root_not_reopened_path_label() {
        // Model a stale path label without changing drive mappings, mount
        // points or real profile directories. Only synthetic directories exist.
        let fixture = tempfile::tempdir().unwrap();
        let actual = fixture.path().join("held-root");
        let label = fixture.path().join("label-root");
        let data = fixture.path().join("data");
        for dir in [&actual, &label, &data] {
            fs::create_dir(dir).unwrap();
        }
        let paths = AppPaths {
            config: AppDirectory {
                path: label.clone(),
                guard: GuardedPath::pin(&actual).unwrap(),
            },
            data: AppDirectory {
                path: data.clone(),
                guard: GuardedPath::pin(&data).unwrap(),
            },
            _fixture: fixture,
        };
        let child = verified_app_directory_in(&paths, &label.join("child"), true)
            .unwrap()
            .unwrap();
        assert!(
            child
                .parent_in_scope(paths.config.guard.identity().unwrap(), true)
                .unwrap()
        );
        assert!(actual.join("child").is_dir());
        assert!(!label.join("child").exists());
    }

    #[test]
    fn application_storage_keeps_exact_layout_and_rejects_outside() {
        assert!(config_dir().ends_with(APP_ROAMING));
        assert!(log_dir().ends_with(APP_LOCAL));
        assert!(verified_log_dir(false).unwrap().is_some());
        assert!(verified_config_dir(false).unwrap().is_some());
        assert!(app_directory_is_known(&log_dir()));
        let outside = tempfile::tempdir().unwrap();
        let outside_child = outside.path().join("not-chipclean");
        assert!(!app_directory_is_known(&outside_child));
        assert!(pinned_app_parent(&outside_child).unwrap().is_none());
        assert!(verified_app_directory(&outside_child, true).is_err());
        assert!(!outside_child.exists());
        let child_path = log_dir().join("pinned-parent-fixture");
        let guard = pinned_app_parent(&child_path).unwrap().unwrap();
        let log = verified_log_dir(false).unwrap().unwrap();
        assert!(
            guard
                .parent_in_scope(log.identity().unwrap(), true)
                .unwrap()
        );
        assert!(child_path.is_dir());
    }

    #[test]
    fn nested_app_directory_does_not_follow_junction() {
        let outside = tempfile::tempdir().unwrap();
        let path = log_dir().join("test-storage-junction");
        crate::core::path_guard::tests::create_test_junction(&path, outside.path());
        assert!(verified_app_directory(&path.join("subdir"), true).is_err());
        assert!(!outside.path().join("subdir").exists());
        fs::remove_dir(&path).unwrap();
    }

    #[test]
    fn diagnostic_session_logs_are_exclusive_and_keep_prior_contents() {
        use std::io::Write;
        initialize_paths().unwrap();
        let mut first = new_session_log().unwrap();
        first.write_all(b"first fixture").unwrap();
        first.sync_all().unwrap();
        drop(first);
        let mut second = new_session_log().unwrap();
        second.write_all(b"second fixture").unwrap();
        second.sync_all().unwrap();
        drop(second);
        let logs: Vec<_> = fs::read_dir(log_dir())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("chipclean-")
            })
            .map(|entry| fs::read(entry.path()).unwrap())
            .collect();
        assert!(logs.contains(&b"first fixture".to_vec()));
        assert!(logs.contains(&b"second fixture".to_vec()));
    }

    #[test]
    fn first_run_defaults_but_malformed_existing_settings_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(
            read_settings_or_default(&path).unwrap(),
            Settings::default()
        );
        let settings = Settings {
            downloads_older_than_days: 14,
            ..Settings::default()
        };
        save_settings_at(&path, &settings).unwrap();
        assert_eq!(read_settings_or_default(&path).unwrap(), settings);
        fs::write(&path, b"incomplete settings").unwrap();
        assert!(read_settings_or_default(&path).is_err());
        assert!(save_settings_at(&path, &Settings::default()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"incomplete settings");
    }

    #[test]
    fn settings_replacement_between_parse_and_writer_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, br#"{"lang":"en"}"#).unwrap();
        let checked = SettingsSnapshot::read(&path).unwrap();
        assert_eq!(checked.settings.lang, "en");
        fs::rename(&path, dir.path().join("previous.json")).unwrap();
        let replacement = b"invalid replacement; keep these bytes";
        fs::write(&path, replacement).unwrap();
        assert!(checked.replace(&Settings::default()).is_err());
        assert_eq!(fs::read(&path).unwrap(), replacement);
    }

    #[test]
    fn settings_created_after_first_run_observation_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let checked = SettingsSnapshot::read(&path).unwrap();
        assert_eq!(checked.stamp, None);
        let created = br#"{"downloads_older_than_days":37}"#;
        fs::write(&path, created).unwrap();
        assert!(checked.replace(&Settings::default()).is_err());
        assert_eq!(fs::read(&path).unwrap(), created);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn settings_sharing_denial_is_not_first_run_and_cannot_overwrite() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let raw = br#"{"downloads_older_than_days": 21}"#;
        fs::write(&path, raw).unwrap();
        let held = fs::OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(read_settings_or_default(&path).is_err());
        assert!(save_settings_at(&path, &Settings::default()).is_err());
        drop(held);
        assert_eq!(fs::read(&path).unwrap(), raw);
    }

    #[test]
    fn settings_parser_rejects_redirect_and_bounds_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oversized.json");
        fs::write(&path, vec![b' '; 128 * 1024 + 1]).unwrap();
        assert!(read_settings_or_default(&path).is_err());
        fs::write(&path, br#"{ "downloads_older_than_days": 600 }"#).unwrap();
        assert_eq!(
            read_settings_or_default(&path)
                .unwrap()
                .downloads_older_than_days,
            365
        );
        let link = dir.path().join("redirect");
        let target = tempfile::tempdir().unwrap();
        fs::write(target.path().join("settings.json"), br#"{}"#).unwrap();
        crate::core::path_guard::tests::create_test_junction(&link, target.path());
        assert!(read_settings_or_default(&link.join("settings.json")).is_err());
        assert!(save_settings_at(&link.join("settings.json"), &Settings::default()).is_err());
        assert_eq!(
            fs::read(target.path().join("settings.json")).unwrap(),
            br#"{}"#
        );
        fs::remove_dir(&link).unwrap();
    }
}
