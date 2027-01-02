use crate::win::launch_path::{
    local_drive_root, normalized_image, verify_local_executable, verify_local_object,
};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::json;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::UI::Shell::CommandLineToArgvW;
use windows::core::PCWSTR;

use crate::core::{
    hash,
    journal::Journal,
    registry::RegistryHive,
    registry_export::{self, ExportView},
};
use windows_registry::{Key, Type, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramSource {
    CurrentUser,
    LocalMachine,
    LocalMachine32,
}

impl ProgramSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::CurrentUser => "HKCU",
            Self::LocalMachine => "HKLM",
            Self::LocalMachine32 => "HKLM 32-bit",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgramCommand {
    Msi {
        product_code: String,
    },
    Command {
        executable: String,
        arguments: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramEntry {
    pub display_name: String,
    pub version: String,
    pub publisher: String,
    pub size_kb: u32,
    pub source: ProgramSource,
    pub install_location: Option<PathBuf>,
    pub command: Option<ProgramCommand>,
    pub command_display: String,
    pub quiet: bool,
    pub key_display: String,
    pub(crate) registration: Option<ProgramRegistration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProgramRegistration {
    subkey_name: String,
    fingerprint: hash::Sha256Digest,
}

const PROGRAM_ROOT: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
const PROGRAM_SOURCES: &[ProgramSource] = &[
    ProgramSource::CurrentUser,
    ProgramSource::LocalMachine,
    ProgramSource::LocalMachine32,
];

fn program_root(source: ProgramSource) -> (RegistryHive, ExportView) {
    match source {
        ProgramSource::CurrentUser => (RegistryHive::CurrentUser, ExportView::Native),
        ProgramSource::LocalMachine => (RegistryHive::LocalMachine, ExportView::Wow64),
        ProgramSource::LocalMachine32 => (RegistryHive::LocalMachine, ExportView::Wow32),
    }
}

fn program_key_path(subkey: &str) -> Result<String> {
    if subkey.is_empty() || subkey.contains(['\\', '/', '\0']) {
        bail!("Некорректное имя записи установленной программы");
    }
    Ok(format!(r"{PROGRAM_ROOT}\{subkey}"))
}

/// The exact raw registration is captured once, with bounded checked
/// enumeration. Presentation and launch are derived from those same values.
/// Do not let an omitted read, registry link or normalized command look like
/// the same registration after the user confirms an action.
fn registration_fingerprint(values: &[(String, Value)]) -> hash::Sha256Digest {
    let mut bytes = Vec::new();
    for (name, value) in values {
        bytes.extend_from_slice(&(name.len() as u64).to_le_bytes());
        bytes.extend_from_slice(name.as_bytes());
        bytes.extend_from_slice(&u32::from(value.ty()).to_le_bytes());
        bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
        bytes.extend_from_slice(value.as_ref());
    }
    hash::sha256_bytes(&bytes)
}

fn program_from_values(
    source: ProgramSource,
    subkey_name: &str,
    values: &[(String, Value)],
) -> Result<Option<ProgramEntry>> {
    let value = |name: &str| {
        values
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    };
    let get_string = |name: &str| -> Option<String> {
        let value = value(name)?;
        let bytes = value.as_ref();
        if !matches!(value.ty(), Type::String | Type::ExpandString)
            || bytes.len() < 2
            || bytes.len() > 64 * 1024
            || bytes.len() % 2 != 0
        {
            return None;
        }
        let (words, _) = bytes.as_chunks::<2>();
        let mut units: Vec<u16> = words.iter().map(|word| u16::from_le_bytes(*word)).collect();
        if units.pop() != Some(0) || units.contains(&0) {
            return None;
        }
        String::from_utf16(&units).ok()
    };
    let get_u32 = |name: &str| -> Option<u32> {
        let value = value(name)?;
        (value.ty() == Type::U32 && value.len() == 4)
            .then(|| u32::from_le_bytes(value.as_ref().try_into().expect("checked length")))
    };
    let one =
        |name: &str| get_u32(name) == Some(1) || get_string(name).is_some_and(|s| s.trim() == "1");
    let Some(display_name) = get_string("DisplayName")
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
    else {
        return Ok(None);
    };
    if one("SystemComponent") || one("NoRemove") || value("ParentKeyName").is_some() {
        return Ok(None);
    }
    if let Some(release) = get_string("ReleaseType") {
        let release = release.to_ascii_lowercase();
        if ["update", "hotfix", "security"]
            .iter()
            .any(|key| release.contains(key))
        {
            return Ok(None);
        }
    }
    let version = get_string("DisplayVersion").unwrap_or_default();
    let publisher = get_string("Publisher")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Издатель не указан".into());
    let size_kb = get_u32("EstimatedSize").unwrap_or(0);
    let install_location = get_string("InstallLocation")
        .map(|path| crate::core::safety::expand_env(path.trim()))
        .map(|path| path.trim().trim_matches('"').trim().to_owned())
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    // A missing value is optional. A present value is evidence and cannot
    // be silently substituted for the physical registration or ignored when
    // malformed. Require literal REG_SZ rather than expandable data.
    let product_code = match value("ProductCode") {
        None => Some(None),
        Some(raw) if raw.ty() == Type::String => get_string("ProductCode").map(Some),
        Some(_) => None,
    };
    let uninstall = get_string("UninstallString").filter(|s| !s.trim().is_empty());
    let quiet_uninstall = get_string("QuietUninstallString").filter(|s| !s.trim().is_empty());
    // Protected/eligibility markers that exist but are malformed are not an
    // affirmative permission to invoke an uninstaller.
    let valid_marker =
        |name: &str| value(name).is_none() || get_u32(name).is_some() || get_string(name).is_some();
    let built = if ["SystemComponent", "NoRemove", "WindowsInstaller"]
        .iter()
        .all(|name| valid_marker(name))
    {
        product_code.and_then(|product_code| {
            build_program_command(
                subkey_name,
                one("WindowsInstaller"),
                product_code.as_deref(),
                uninstall.as_deref(),
                quiet_uninstall.as_deref(),
            )
        })
    } else {
        None
    };
    let (command, command_display, quiet) = match built {
        Some((command, display, quiet)) => (Some(command), display, quiet),
        None => (
            None,
            crate::i18n::tr(
                "Штатный деинсталлятор не найден или не подтверждён",
                "Registered uninstaller unavailable or unverified",
            )
            .into(),
            false,
        ),
    };
    Ok(Some(ProgramEntry {
        display_name,
        version,
        publisher,
        size_kb,
        source,
        install_location,
        command,
        command_display,
        quiet,
        key_display: format!("{}\\{}", source.label(), program_key_path(subkey_name)?),
        registration: Some(ProgramRegistration {
            subkey_name: subkey_name.to_owned(),
            fingerprint: registration_fingerprint(values),
        }),
    }))
}

fn read_program_key(
    source: ProgramSource,
    subkey_name: &str,
    key: &Key,
) -> Result<Option<ProgramEntry>> {
    let (values, _) = registry_export::strict_contents(key, false)?;
    program_from_values(source, subkey_name, &values)
}

fn read_registered_program(
    source: ProgramSource,
    subkey_name: &str,
) -> Result<Option<ProgramEntry>> {
    let (hive, view) = program_root(source);
    let path = program_key_path(subkey_name)?;
    let Some(key) = registry_export::open_checked(hive.root(), &path, view, false, false)? else {
        return Ok(None);
    };
    read_program_key(source, subkey_name, &key)
}

pub fn scan_programs() -> Result<Vec<ProgramEntry>> {
    let mut entries = Vec::new();
    for &source in PROGRAM_SOURCES {
        let (hive, view) = program_root(source);
        let Some(parent) =
            registry_export::open_checked(hive.root(), PROGRAM_ROOT, view, false, false)?
        else {
            continue;
        };
        for subkey_name in registry_export::strict_contents(&parent, true)?.1 {
            match read_registered_program(source, &subkey_name) {
                Ok(Some(entry)) => entries.push(entry),
                Ok(None) => {}
                Err(err) => tracing::warn!(%err,"unverified program registration skipped"),
            }
        }
    }
    entries.sort_by_key(|entry| entry.display_name.to_lowercase());
    Ok(entries)
}

fn verify_registration_with(
    entry: &ProgramEntry,
    read: impl FnOnce(ProgramSource, &str) -> Result<Option<ProgramEntry>>,
) -> Result<()> {
    let registration = entry
        .registration
        .as_ref()
        .context("Происхождение записи программы не подтверждено")?;
    let latest = read(entry.source, &registration.subkey_name)?;
    if latest.as_ref() != Some(entry) || entry.command.is_none() {
        bail!(
            "{}",
            crate::i18n::tr(
                "Запись установленной программы изменилась или недоступна. Обновите список и подтвердите заново.",
                "The installed program registration changed or is unavailable. Refresh and confirm again."
            )
        );
    }
    Ok(())
}

fn verify_registration(entry: &ProgramEntry) -> Result<()> {
    verify_registration_with(entry, read_registered_program)
}

fn verify_install_directory(path: &Path) -> Result<crate::core::path_guard::GuardedPath> {
    let guard = verify_local_object(path)?;
    if !guard.metadata()?.is_dir() {
        bail!(
            "{}",
            crate::i18n::tr(
                "Указанный путь не является папкой",
                "The path is not a folder"
            )
        );
    }
    Ok(guard)
}

pub fn open_install_directory(path: &Path) -> Result<()> {
    // No directory is created. Keep the existing directory/ancestor handles
    // pinned through process launch, and the Explorer token unelevated.
    let location = verify_install_directory(path)?;
    open_pinned_directory(path, &location).map(|_| ())
}

/// Explorer needs a pathname, not a handle. Never pass an old application
/// label to the broker; verify it and independently reopen the local DOS path
/// returned for the held object before handing off that actual path.
pub(crate) fn open_pinned_directory(
    label: &Path,
    location: &crate::core::path_guard::GuardedPath,
) -> Result<PathBuf> {
    handoff_directory(label, location, launch_explorer)
}

fn handoff_directory(
    label: &Path,
    location: &crate::core::path_guard::GuardedPath,
    broker: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    let identity = location.identity()?;
    let label_guard = verify_install_directory(label)?;
    if !location.metadata()?.is_dir() || label_guard.identity()? != identity {
        bail!(crate::i18n::tr(
            "Путь больше не указывает на проверенную папку",
            "The path no longer identifies the verified folder"
        ));
    }
    let actual = directory_dos_path(location)?;
    let actual_guard = verify_install_directory(&actual)?;
    if actual_guard.identity()? != identity {
        bail!(crate::i18n::tr(
            "Не удалось подтвердить путь к папке",
            "Could not verify the folder path"
        ));
    }
    // Both names and the original directory are pinned through process launch.
    // Explorer's eventual lookup is external; this is not a handle transfer.
    broker(&actual)?;
    Ok(actual)
}

fn directory_dos_path(location: &crate::core::path_guard::GuardedPath) -> Result<PathBuf> {
    use std::{
        ffi::OsString,
        io,
        os::windows::{ffi::OsStringExt, io::AsRawHandle},
    };
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{GetFinalPathNameByHandleW, VOLUME_NAME_DOS},
    };

    let mut buffer = vec![0_u16; 32_768];
    // SAFETY: the file outlives this call, and the supplied UTF-16 buffer is
    // writable for its entire length. NAME_NORMALIZED is the zero default.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            HANDLE(location.file().as_raw_handle()),
            &mut buffer,
            VOLUME_NAME_DOS,
        )
    } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if length >= buffer.len() {
        bail!("verified directory path is too long");
    }
    // The DOS result normally starts with the Win32 verbatim prefix. Refuse
    // UNC, device and unsupported paths rather than substituting a cached name.
    let prefix = (*b"\\\\?\\").map(u16::from);
    let actual = buffer[..length]
        .strip_prefix(&prefix[..])
        .context("no verified local DOS path")?;
    let path = PathBuf::from(OsString::from_wide(actual));
    local_drive_root(&path)?;
    Ok(path)
}

fn launch_explorer(path: &Path) -> Result<()> {
    let explorer = crate::win::paths::windows_dir()
        .context(crate::i18n::tr(
            "Не найден каталог Windows",
            "Windows directory not found",
        ))?
        .join("explorer.exe");
    let _executable = verify_local_executable(&explorer)?;
    let executable_text = explorer.to_str().context(crate::i18n::tr(
        "Некорректный путь к проводнику",
        "Unsupported Explorer path",
    ))?;
    let location_text = path.to_str().context(crate::i18n::tr(
        "Некорректный путь установки",
        "Unsupported installation path",
    ))?;
    let command = format!(
        "{} {}",
        crate::win::quote_arg(executable_text),
        crate::win::quote_arg(location_text)
    );
    crate::win::unelevated::launch(&explorer, &command).context(crate::i18n::tr(
        "Не удалось запустить проводник с правами текущего пользователя",
        "Could not start Explorer as the current user",
    ))
}

#[derive(Debug, Clone)]
pub struct PreparedUninstall {
    pub entry: ProgramEntry,
    pub command_line: String,
    application: PathBuf,
    stamp: Option<crate::core::path_guard::FileStamp>,
}

/// Capture exactly the command and local executable the user is about to see.
/// No launch is performed until the separate confirmation action.
pub fn prepare_uninstall(entry: &ProgramEntry) -> Result<PreparedUninstall> {
    verify_registration(entry)?;
    prepare_verified_uninstall(entry)
}

fn prepare_verified_uninstall(entry: &ProgramEntry) -> Result<PreparedUninstall> {
    let command = entry
        .command
        .as_ref()
        .context("Штатный деинсталлятор не найден")?;
    let (guard, application, command_line) = open_reviewed_command(command)?;
    let stamp = guard.stamp()?;
    Ok(PreparedUninstall {
        entry: entry.clone(),
        command_line,
        application,
        stamp: Some(stamp),
    })
}

#[cfg(test)]
impl PreparedUninstall {
    /// A render-only fixture; deliberately cannot pass launch verification.
    pub(crate) fn fixture(mut entry: ProgramEntry, full_command: String) -> Self {
        entry.registration = None;
        Self {
            entry,
            command_line: full_command,
            application: PathBuf::new(),
            stamp: None,
        }
    }
}

fn verify_prepared_executable(
    prepared: &PreparedUninstall,
) -> Result<crate::core::path_guard::GuardedPath> {
    let stamp = prepared.stamp.context("Файл деинсталлятора не проверен")?;
    let command = prepared
        .entry
        .command
        .as_ref()
        .context("Uninstaller registration is missing")?;
    let (guard, application, command_line) = open_reviewed_command(command)?;
    if application != prepared.application || command_line != prepared.command_line {
        bail!("{}", unsupported_command());
    }
    if guard.stamp()? != stamp {
        bail!(
            "{}",
            crate::i18n::tr(
                "Файл деинсталлятора изменился после проверки. Начните подтверждение заново.",
                "The uninstaller file changed after review. Confirm it again."
            )
        );
    }
    Ok(guard)
}

pub fn launch_program(prepared: &PreparedUninstall) -> Result<String> {
    // Re-open and pin the same verified file before passing the fixed command
    // to the matching user's ordinary token, never the elevated GUI token.
    let guard = verify_prepared_executable(prepared)?;
    // The executable may be shared by multiple products. Re-read the exact
    // originating physical key/view and its raw fingerprint just before launch.
    verify_registration(&prepared.entry)?;
    crate::win::unelevated::launch(&prepared.application, &prepared.command_line).context(crate::i18n::tr(
        "Не удалось запустить деинсталлятор с правами пользователя; используйте штатные настройки Windows",
        "Could not launch the uninstaller as the current user; use Windows Settings",
    ))?;
    drop(guard);
    let entry = &prepared.entry;
    journal(json!({
        "ts": chrono::Utc::now().to_rfc3339(),
        "event": "program_uninstaller_started",
        "program": entry.display_name,
        "publisher": entry.publisher,
        "source": entry.source.label(),
        "command": prepared.command_line,
        "quiet": entry.quiet,
    }));
    Ok(format!(
        "{}: {}",
        crate::i18n::tr("Деинсталлятор запущен", "Uninstaller started"),
        entry.display_name
    ))
}

fn valid_product_code(code: &str) -> bool {
    code.len() == 38
        && code.starts_with('{')
        && code.ends_with('}')
        && code.as_bytes()[1..37]
            .iter()
            .enumerate()
            .all(|(index, ch)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    *ch == b'-'
                } else {
                    ch.is_ascii_hexdigit()
                }
            })
}

fn prohibited_host(path: &Path) -> bool {
    let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
        return true;
    };
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "cmd"
            | "powershell"
            | "powershell_ise"
            | "pwsh"
            | "wscript"
            | "cscript"
            | "mshta"
            | "rundll32"
            | "regsvr32"
            | "msiexec"
            | "wsl"
            | "bash"
            | "sh"
            | "reg"
            | "sc"
            | "schtasks"
            | "wmic"
            | "control"
            | "explorer"
            | "conhost"
            | "dotnet"
            | "msbuild"
            | "installutil"
            | "regasm"
            | "regsvcs"
            | "msdt"
            | "cmstp"
            | "forfiles"
            | "pcalua"
            | "hh"
            | "node"
            | "nodejs"
            | "java"
            | "javaw"
            | "py"
            | "pyw"
            | "python"
            | "pythonw"
            | "perl"
            | "ruby"
    ) || name.strip_prefix("python").is_some_and(|version| {
        !version.is_empty()
            && version
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'w'))
    })
}

fn unsupported_command() -> &'static str {
    crate::i18n::tr(
        "Эта команда не является отдельным деинсталлятором. Используйте раздел «Приложения» в параметрах Windows.",
        "This command is not a standalone uninstaller. Use Apps in Windows Settings.",
    )
}

fn resolve_executable(executable: &str) -> Result<PathBuf> {
    let path = Path::new(executable);
    local_drive_root(path)?;
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        || prohibited_host(path)
    {
        bail!("{}", unsupported_command());
    }
    Ok(path.to_owned())
}

fn verify_vendor_location(
    held: &crate::core::path_guard::GuardedPath,
    windows_directory: &Path,
) -> Result<()> {
    use windows::Win32::Storage::FileSystem::{
        FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx,
    };
    // Ordinary product registrations must not delegate to a Windows component.
    // Check ancestry by identity, not a path string, and refuse a file with
    // other names rather than assuming an alias denotes a standalone vendor EXE.
    let system = verify_install_directory(windows_directory)?;
    let mut info = FILE_STANDARD_INFO::default();
    unsafe {
        GetFileInformationByHandleEx(
            held.handle(),
            FileStandardInfo,
            (&mut info as *mut FILE_STANDARD_INFO).cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    }?;
    if info.NumberOfLinks != 1 || held.within_root(system.identity()?)? {
        bail!("{}", unsupported_command());
    }
    Ok(())
}

fn open_reviewed_command(
    command: &ProgramCommand,
) -> Result<(crate::core::path_guard::GuardedPath, PathBuf, String)> {
    let (requested, args) = launch_parts(command)?;
    // The preview and execution both use the fully resolved spelling. The
    // immutable file/ancestor handles stay live across registration recheck
    // and CreateProcessWithTokenW.
    let requested_guard = verify_local_executable(&requested).context(crate::i18n::tr(
        "Не удалось проверить локальный деинсталлятор; используйте штатные настройки Windows",
        "Cannot verify a local uninstaller; use Windows Settings",
    ))?;
    let actual = normalized_image(&requested_guard)?;
    let allowed = match command {
        ProgramCommand::Msi { .. } => actual
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("msiexec.exe")),
        ProgramCommand::Command { .. } => !prohibited_host(&actual),
    };
    if !allowed {
        bail!("{}", unsupported_command());
    }
    if matches!(command, ProgramCommand::Command { .. }) {
        let windows = crate::win::paths::windows_dir().context("Windows directory unavailable")?;
        verify_vendor_location(&requested_guard, &windows)?;
    }
    let guard = verify_local_executable(&actual)?;
    if guard.identity()? != requested_guard.identity()? {
        bail!("{}", unsupported_command());
    }
    let command_line = executable_line(&actual, &args);
    Ok((guard, actual, command_line))
}

fn launch_parts(command: &ProgramCommand) -> Result<(PathBuf, Vec<String>)> {
    let (application, arguments) = match command {
        ProgramCommand::Msi { product_code } => {
            if !valid_product_code(product_code) {
                bail!("Неверный код продукта MSI.");
            }
            (
                crate::win::paths::windows_dir()
                    .context("Windows system directory is unavailable")?
                    .join("System32")
                    .join("msiexec.exe"),
                vec!["/X".to_owned(), product_code.clone()],
            )
        }
        ProgramCommand::Command {
            executable,
            arguments,
        } => (resolve_executable(executable)?, arguments.clone()),
    };
    Ok((application, arguments))
}

fn executable_line(application: &Path, arguments: &[String]) -> String {
    let mut result = crate::win::quote_arg(&application.to_string_lossy());
    for argument in arguments {
        result.push(' ');
        result.push_str(&crate::win::quote_arg(argument));
    }
    result
}

fn build_program_command(
    subkey_name: &str,
    windows_installer: bool,
    product_code: Option<&str>,
    uninstall: Option<&str>,
    quiet_uninstall: Option<&str>,
) -> Option<(ProgramCommand, String, bool)> {
    // Do not infer the product to remove merely from another executable's
    // arguments or a standalone ProductCode value. Only a parsed, recognizable
    // Windows Installer command is eligible for the /I-to-/X conversion.
    let (command, quiet) = if let Some(command) = uninstall {
        (command, false)
    } else {
        (quiet_uninstall?, true)
    };
    let expanded = expand_env(command);
    let (executable, arguments) = split_command_line(&expanded).ok()?;
    if is_msi_executable(&executable, crate::win::paths::windows_dir().as_deref()) {
        let requested_code = extract_msi_product_code(&arguments)?;
        // Windows Installer's ARP subkey itself is identified by its product
        // code. Never remove the product named in a different command, even
        // when there is no optional ProductCode value to corroborate it.
        if !valid_product_code(subkey_name)
            || !requested_code.eq_ignore_ascii_case(subkey_name)
            || product_code.is_some_and(|value| {
                !valid_product_code(value) || !value.eq_ignore_ascii_case(subkey_name)
            })
        {
            return None;
        }
        let code = subkey_name.to_ascii_uppercase();
        return Some((
            ProgramCommand::Msi {
                product_code: code.clone(),
            },
            format!("msiexec.exe /X {code}"),
            false,
        ));
    }
    // A record explicitly marked as MSI cannot bypass the fixed, verified
    // MSI route by supplying a generic command instead.
    if windows_installer {
        return None;
    }
    parse_command(command).map(|(command, display)| (command, display, quiet))
}

fn parse_command(command: &str) -> Option<(ProgramCommand, String)> {
    let expanded = expand_env(command);
    let (executable, arguments) = split_command_line(&expanded).ok()?;
    let application = resolve_executable(&executable).ok()?;
    let display = executable_line(&application, &arguments);

    Some((
        ProgramCommand::Command {
            executable,
            arguments,
        },
        display,
    ))
}

fn split_command_line(command: &str) -> Result<(String, Vec<String>)> {
    if command.is_empty() || command.chars().any(char::is_control) {
        bail!("Invalid uninstall command");
    }
    let wide: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
    let mut argc = 0_i32;
    let argv = unsafe { CommandLineToArgvW(PCWSTR(wide.as_ptr()), &mut argc) };
    if argv.is_null() {
        bail!("не удалось разобрать командную строку");
    }

    let result = (|| {
        if argc <= 0 {
            bail!("пустая командная строка");
        }

        let mut args = Vec::with_capacity(argc as usize);
        for index in 0..argc as usize {
            let argument = unsafe { *argv.add(index) };
            args.push(
                unsafe { argument.to_string() }.context("Invalid uninstall command encoding")?,
            );
        }

        let executable = args.remove(0);
        Ok((executable, args))
    })();

    unsafe {
        LocalFree(Some(HLOCAL(argv as *mut core::ffi::c_void)));
    }

    result
}

fn is_msi_executable(executable: &str, windows_dir: Option<&Path>) -> bool {
    if executable.eq_ignore_ascii_case("msiexec.exe") {
        return true;
    }
    let path = Path::new(executable);
    path.is_absolute()
        && windows_dir.is_some_and(|root| {
            ["System32", "SysWOW64"].iter().any(|folder| {
                root.join(folder)
                    .join("msiexec.exe")
                    .to_string_lossy()
                    .eq_ignore_ascii_case(executable)
            })
        })
}

fn extract_msi_product_code(arguments: &[String]) -> Option<String> {
    let mut found = None;
    let mut iter = arguments.iter();
    while let Some(argument) = iter.next() {
        let flag = argument.get(..2).unwrap_or("");
        if ["/i", "/x", "-i", "-x"]
            .iter()
            .any(|expected| flag.eq_ignore_ascii_case(expected))
        {
            if found.is_some() {
                return None;
            }
            let code = if argument.len() == 2 {
                iter.next()?.as_str()
            } else {
                argument.get(2..)?
            };
            if !valid_product_code(code) {
                return None;
            }
            found = Some(code.to_owned());
        } else if !["/qn", "/qb", "/quiet", "/passive", "/norestart"]
            .iter()
            .any(|allowed| argument.eq_ignore_ascii_case(allowed))
        {
            return None;
        }
    }
    found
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

fn journal(event: serde_json::Value) {
    match Journal::open() {
        Ok(mut journal) => {
            if let Err(err) = journal.record(event) {
                tracing::warn!(%err, "failed to write uninstall journal event");
            } else {
                let _ = journal.flush();
            }
        }
        Err(err) => tracing::warn!(%err, "failed to open operations journal"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_directory_mismatch_does_not_call_broker_or_return_path() {
        let fixture = tempfile::tempdir().unwrap();
        let held = fixture.path().join("held");
        let label = fixture.path().join("other");
        std::fs::create_dir(&held).unwrap();
        std::fs::create_dir(&label).unwrap();
        let pin = crate::core::path_guard::GuardedPath::pin(&held).unwrap();
        let result = super::handoff_directory(&label, &pin, |_| panic!("broker must not run"));
        assert!(result.is_err());
    }

    #[test]
    fn verified_folder_handoff_reports_only_the_actual_brokered_path() {
        let fixture = tempfile::tempdir().unwrap();
        let folder = fixture.path().join("verified");
        std::fs::create_dir(&folder).unwrap();
        let pin = crate::core::path_guard::GuardedPath::pin(&folder).unwrap();
        let mut brokered = None;
        let shown = super::handoff_directory(&folder, &pin, |path| {
            assert_eq!(
                super::verify_install_directory(path)?.identity()?,
                pin.identity()?
            );
            brokered = Some(path.to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!(brokered, Some(shown));
    }

    #[test]
    fn splits_quoted_command() {
        let (executable, arguments) =
            split_command_line(r#""C:\Program Files\App\uninstall.exe" /S /remove"#).unwrap();
        assert_eq!(executable, r"C:\Program Files\App\uninstall.exe");
        assert_eq!(arguments, vec!["/S", "/remove"]);
    }

    #[test]
    fn quotes_an_unelevated_command_line() {
        let command = ProgramCommand::Command {
            executable: r"C:\Program Files\App\uninstall.exe".to_owned(),
            arguments: vec!["/S".to_owned()],
        };
        let (path, args) = launch_parts(&command).unwrap();
        assert_eq!(
            executable_line(&path, &args),
            r#""C:\Program Files\App\uninstall.exe" /S"#
        );
    }

    #[test]
    fn refuses_ambiguous_uninstall_launches() {
        assert!(resolve_executable("uninstall.exe").is_err());
        assert!(resolve_executable(r"C:\Folder\uninstall.cmd").is_err());
        assert!(valid_product_code("{11111111-2222-3333-4444-555555555555}"));
        assert!(!valid_product_code("{ABC}"));
    }

    #[test]
    fn known_hosts_do_not_become_vendor_uninstallers() {
        for name in [
            "cmd",
            "PwSh",
            "PowerShell",
            "powershell_ise",
            "mshta",
            "wscript",
            "cscript",
            "rundll32",
            "regsvr32",
            "msiexec",
            "dotnet",
            "python3.13",
            "explorer",
        ] {
            let path = format!(r"C:\Tools\{name}.exe");
            assert!(resolve_executable(&path).is_err(), "{name}");
            assert!(
                build_program_command(
                    "Fixture",
                    false,
                    None,
                    Some(&format!("{path} /ignored")),
                    None
                )
                .is_none()
            );
        }
        let code = "{11111111-2222-3333-4444-555555555555}";
        assert!(
            build_program_command(
                code,
                false,
                None,
                Some(&format!("msiexec.exe /X {code} CUSTOM=1")),
                None
            )
            .is_none()
        );
        assert!(resolve_executable(r"C:\Vendor\uninstaller.exe").is_ok());
    }
    #[test]
    fn builds_msi_uninstall_command() {
        let (command, display, quiet) = build_program_command(
            "{11111111-2222-3333-4444-555555555555}",
            true,
            Some("{11111111-2222-3333-4444-555555555555}"),
            Some(r#"MsiExec.exe /I{11111111-2222-3333-4444-555555555555}"#),
            None,
        )
        .unwrap();

        assert!(matches!(command, ProgramCommand::Msi { .. }));
        assert!(display.starts_with("msiexec.exe /X"));
        assert!(!quiet);
    }

    #[test]
    fn builds_msi_from_uninstall_string_without_flag() {
        let (command, display, quiet) = build_program_command(
            "{11111111-2222-3333-4444-555555555555}",
            false,
            None,
            Some(r"MsiExec.exe /I{11111111-2222-3333-4444-555555555555}"),
            None,
        )
        .unwrap();
        assert!(matches!(command, ProgramCommand::Msi { .. }));
        assert!(display.starts_with("msiexec.exe /X"));
        assert!(!quiet);
    }

    #[test]
    fn validates_exact_msi_executable_and_arguments() {
        let code = "{11111111-2222-3333-4444-555555555555}";
        let root = Path::new(r"C:\Windows");
        assert!(is_msi_executable("MsiExec.exe", Some(root)));
        assert!(is_msi_executable(
            r"C:\Windows\System32\msiexec.exe",
            Some(root)
        ));
        assert!(!is_msi_executable(r"C:\Apps\msiexec.exe", Some(root)));
        assert!(!is_msi_executable(r"C:\Apps\custom.exe", Some(root)));
        assert_eq!(
            extract_msi_product_code(&[format!("/I{code}"), "/quiet".into()]),
            Some(code.into())
        );
        assert_eq!(
            extract_msi_product_code(&["/I".into(), code.into()]),
            Some(code.into())
        );
        assert!(extract_msi_product_code(&["/I{ABC}".into()]).is_none());
        assert!(extract_msi_product_code(&["/install".into(), code.into()]).is_none());
        assert!(extract_msi_product_code(&[format!("/I{code}"), format!("/X{code}")]).is_none());
        assert!(build_program_command(code, true, Some(code), None, None).is_none());
        let ordinary = format!(r"C:\Tools\remove.exe /info msiexec /I{code}");
        assert!(matches!(
            build_program_command("Fixture", false, None, Some(&ordinary), None)
                .unwrap()
                .0,
            ProgramCommand::Command { .. }
        ));
        let other = "{00000000-0000-0000-0000-000000000000}";
        assert!(
            build_program_command(
                code,
                true,
                Some(other),
                Some(&format!("msiexec.exe /I{code}")),
                None
            )
            .is_none()
        );
    }

    #[test]
    fn exact_physical_msi_registration_is_required_even_without_product_code() {
        let registered = "{A1101111-2222-3333-4444-555555555555}";
        let lower = registered.to_ascii_lowercase();
        let other = "{B2201111-2222-3333-4444-555555555555}";
        let record = |subkey: &str, requested: &str, optional: Option<Value>, msi_marker: bool| {
            let mut values = vec![
                ("DisplayName".into(), Value::from("Product A")),
                (
                    "UninstallString".into(),
                    Value::from(format!("msiexec.exe /I{requested}").as_str()),
                ),
            ];
            if let Some(value) = optional {
                values.push(("ProductCode".into(), value));
            }
            if msi_marker {
                values.push(("WindowsInstaller".into(), Value::from(1_u32)));
            }
            program_from_values(ProgramSource::LocalMachine32, subkey, &values)
                .unwrap()
                .unwrap()
        };
        let expected = Some(ProgramCommand::Msi {
            product_code: registered.into(),
        });
        for marker in [true, false] {
            let matching = record(&lower, registered, None, marker);
            assert_eq!(matching.command, expected);
            assert_eq!(matching.registration.as_ref().unwrap().subkey_name, lower);
            assert_eq!(
                record(
                    registered,
                    &lower,
                    Some(Value::from(lower.as_str())),
                    marker
                )
                .command,
                expected
            );
            assert!(record(registered, other, None, marker).command.is_none());
            assert!(
                record(registered, other, Some(Value::from(other)), marker)
                    .command
                    .is_none()
            );
            assert!(
                record(registered, registered, Some(Value::from(other)), marker)
                    .command
                    .is_none()
            );
            assert!(
                record(
                    "ProductA",
                    registered,
                    Some(Value::from(registered)),
                    marker
                )
                .command
                .is_none()
            );
            assert!(
                record("{not-a-guid}", registered, None, marker)
                    .command
                    .is_none()
            );
            for malformed in [
                Value::from(""),
                Value::from("not-a-guid"),
                Value::from(1_u32),
                Value::from(registered.as_bytes()),
            ] {
                assert!(
                    record(registered, registered, Some(malformed), marker)
                        .command
                        .is_none()
                );
            }
        }
        assert!(
            build_program_command(
                registered,
                true,
                None,
                Some(r"C:\Vendor\uninstall.exe"),
                None
            )
            .is_none()
        );
    }
    #[test]
    fn expands_environment_variables() {
        let expanded = expand_env(r"%WINDIR%\System32\notepad.exe");
        assert!(!expanded.contains('%'));
        assert!(expanded.to_lowercase().ends_with(r"\system32\notepad.exe"));
    }
    #[test]
    fn install_directory_validation_never_creates_missing_paths() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        assert!(verify_install_directory(&missing).is_err());
        assert!(!missing.exists());
        let file = dir.path().join("file.txt");
        std::fs::write(&file, b"fixture").unwrap();
        assert!(verify_install_directory(&file).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"fixture");
        assert!(verify_install_directory(dir.path()).is_ok());
    }

    #[test]
    fn install_directory_lexical_gate_rejects_nonlocal_paths() {
        assert!(local_drive_root(Path::new(r"C:\Programs\App")).is_ok());
        for path in [
            r"\\server\share\app",
            r"\\?\C:\app",
            r"C:app",
            r"C:\app:stream",
            r"C:\NUL",
            r"C:\COM1\app",
            r"C:\app\..\other",
            r"C:\",
        ] {
            assert!(local_drive_root(Path::new(path)).is_err(), "{path}");
        }
    }
    #[test]
    fn changed_uninstaller_file_is_rejected_before_launch() {
        let dir = tempfile::tempdir().unwrap();
        let application = dir.path().join("fixture.exe");
        std::fs::write(&application, b"not an executable; fixture before").unwrap();
        let entry = ProgramEntry {
            display_name: "Fixture".into(),
            version: "1".into(),
            publisher: "Fixture".into(),
            size_kb: 1,
            source: ProgramSource::CurrentUser,
            install_location: None,
            command: Some(ProgramCommand::Command {
                executable: application.display().to_string(),
                arguments: vec!["argument with spaces".into()],
            }),
            command_display: "fixture".into(),
            quiet: false,
            key_display: "fixture".into(),
            registration: None,
        };
        let render_only = PreparedUninstall::fixture(entry.clone(), "fixture only".into());
        assert!(verify_prepared_executable(&render_only).is_err());
        let prepared = prepare_verified_uninstall(&entry).unwrap();
        assert!(prepared.command_line.contains("\"argument with spaces\""));
        assert!(verify_prepared_executable(&prepared).is_ok());
        let mut changed_command = prepared.clone();
        changed_command.command_line.push_str(" /different");
        assert!(verify_prepared_executable(&changed_command).is_err());
        std::fs::write(
            &application,
            b"not an executable; fixture after replacement and more bytes",
        )
        .unwrap();
        assert!(verify_prepared_executable(&prepared).is_err());
        assert!(application.exists());
        assert!(resolve_executable(r"\\server\share\uninstall.exe").is_err());
    }
    #[test]
    fn held_fixture_normalizes_to_the_same_local_file_without_launching_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("A standalone vendor uninstaller.exe");
        std::fs::write(&file, b"synthetic fixture only").unwrap();
        let (guard, shown, line) = open_reviewed_command(&ProgramCommand::Command {
            executable: file.to_str().unwrap().into(),
            arguments: vec!["/review".into()],
        })
        .unwrap();
        assert_eq!(shown.file_name(), file.file_name());
        assert_eq!(line, executable_line(&shown, &["/review".into()]));
        assert_eq!(
            guard.identity().unwrap(),
            verify_local_executable(&file).unwrap().identity().unwrap()
        );
        assert!(std::fs::write(&file, b"replacement must not be possible while pinned").is_err());
    }
    #[test]
    fn ambiguous_hardlinks_and_system_tree_are_not_vendor_programs() {
        let dir = tempfile::tempdir().unwrap();
        let system = dir.path().join("mock-system");
        let binary = dir.path().join("vendor.exe");
        std::fs::create_dir(&system).unwrap();
        std::fs::write(&binary, b"fixture, never executed").unwrap();
        std::fs::write(system.join("system.exe"), b"fixture").unwrap();
        assert!(
            verify_vendor_location(
                &verify_local_executable(&system.join("system.exe")).unwrap(),
                &system
            )
            .is_err()
        );
        assert!(
            verify_vendor_location(&verify_local_executable(&binary).unwrap(), &system).is_ok()
        );
        std::fs::hard_link(&binary, dir.path().join("alias.exe")).unwrap();
        assert!(
            verify_vendor_location(&verify_local_executable(&binary).unwrap(), &system).is_err()
        );
    }
    #[test]
    fn rechecks_originating_registration_and_raw_command_before_launch() {
        let values = |argument: &str| {
            vec![
                ("DisplayName".into(), Value::from("Fixture")),
                (
                    "UninstallString".into(),
                    Value::from(format!(r"C:\Fixture\uninstall.exe {argument}").as_str()),
                ),
            ]
        };
        let original =
            program_from_values(ProgramSource::LocalMachine32, "Fixture", &values("/remove"))
                .unwrap()
                .unwrap();
        let changed =
            program_from_values(ProgramSource::LocalMachine32, "Fixture", &values("/other"))
                .unwrap()
                .unwrap();
        assert_eq!(program_root(original.source).1, ExportView::Wow32);
        assert!(
            verify_registration_with(&original, |source, key| {
                assert_eq!(source, ProgramSource::LocalMachine32);
                assert_eq!(key, "Fixture");
                Ok(Some(original.clone()))
            })
            .is_ok()
        );
        assert!(verify_registration_with(&original, |_, _| Ok(Some(changed))).is_err());
        assert!(verify_registration_with(&original, |_, _| Ok(None)).is_err());
        assert!(
            verify_registration_with(&original, |_, _| Err(anyhow::anyhow!("access denied")))
                .is_err()
        );
        let other_view =
            program_from_values(ProgramSource::LocalMachine, "Fixture", &values("/remove"))
                .unwrap()
                .unwrap();
        assert!(verify_registration_with(&original, |_, _| Ok(Some(other_view))).is_err());
    }
}
