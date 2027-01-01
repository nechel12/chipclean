use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::json;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::UI::Shell::CommandLineToArgvW;
use windows::core::PCWSTR;

use crate::core::{journal::Journal, registry::RegistryHive};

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
}

const PROGRAM_KEYS: &[(ProgramSource, RegistryHive, &str)] = &[
    (
        ProgramSource::CurrentUser,
        RegistryHive::CurrentUser,
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        ProgramSource::LocalMachine,
        RegistryHive::LocalMachine,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        ProgramSource::LocalMachine32,
        RegistryHive::LocalMachine,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
];

pub fn scan_programs() -> Result<Vec<ProgramEntry>> {
    let mut entries = Vec::new();

    for (source, hive, key_path) in PROGRAM_KEYS {
        let Ok(parent) = hive.root().open(*key_path) else {
            continue;
        };
        let Ok(keys) = parent.keys() else {
            continue;
        };

        for subkey_name in keys {
            let Ok(subkey) = parent.open(&subkey_name) else {
                continue;
            };

            let Ok(display_name) = subkey.get_string("DisplayName") else {
                continue;
            };
            let display_name = display_name.trim().to_owned();
            if display_name.is_empty() {
                continue;
            }
            if is_one(&subkey, "SystemComponent") || is_one(&subkey, "NoRemove") {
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

            let version = subkey.get_string("DisplayVersion").unwrap_or_default();
            let publisher = subkey
                .get_string("Publisher")
                .ok()
                .filter(|publisher| !publisher.trim().is_empty())
                .unwrap_or_else(|| "Издатель не указан".to_owned());
            let size_kb = subkey.get_u32("EstimatedSize").unwrap_or(0);
            let install_location = subkey
                .get_string("InstallLocation")
                .ok()
                .map(|path| crate::core::safety::expand_env(path.trim()))
                .map(|path| path.trim().trim_matches('"').trim().to_owned())
                .filter(|path| !path.is_empty())
                .map(PathBuf::from);

            let windows_installer = subkey.get_u32("WindowsInstaller").unwrap_or(0) == 1;
            let product_code = subkey
                .get_string("ProductCode")
                .ok()
                .filter(|code| !code.trim().is_empty());
            let uninstall = subkey
                .get_string("UninstallString")
                .ok()
                .filter(|command| !command.trim().is_empty());
            let quiet_uninstall = subkey
                .get_string("QuietUninstallString")
                .ok()
                .filter(|command| !command.trim().is_empty());

            let Some((command, command_display, quiet)) = build_program_command(
                windows_installer,
                product_code.as_deref(),
                uninstall.as_deref(),
                quiet_uninstall.as_deref(),
            ) else {
                entries.push(ProgramEntry {
                    display_name,
                    version,
                    publisher,
                    size_kb,
                    source: *source,
                    install_location,
                    command: None,
                    command_display: "Штатный деинсталлятор не найден".to_owned(),
                    quiet: false,
                    key_display: format!("{}\\{}\\{}", source.label(), key_path, subkey_name),
                });
                continue;
            };

            entries.push(ProgramEntry {
                display_name,
                version,
                publisher,
                size_kb,
                source: *source,
                install_location,
                command: Some(command),
                command_display,
                quiet,
                key_display: format!("{}\\{}\\{}", source.label(), key_path, subkey_name),
            });
        }
    }

    entries.sort_by(|left, right| {
        left.display_name
            .to_lowercase()
            .cmp(&right.display_name.to_lowercase())
    });

    Ok(entries)
}

/// No registry-derived install path may cause an elevated probe of an arbitrary
/// device or remote share. Only ordinary local drive-letter paths are accepted.
fn local_drive_root(path: &Path) -> Result<PathBuf> {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        bail!(
            "{}",
            crate::i18n::tr(
                "Указан не локальный абсолютный путь",
                "The path is not a local absolute path"
            )
        )
    };
    if !matches!(prefix.kind(), Prefix::Disk(_))
        || !matches!(components.next(), Some(Component::RootDir))
    {
        bail!(
            "{}",
            crate::i18n::tr(
                "Указан не локальный абсолютный путь",
                "The path is not a local absolute path"
            )
        );
    }
    for component in components {
        let Component::Normal(name) = component else {
            bail!(
                "{}",
                crate::i18n::tr(
                    "Указан некорректный путь установки",
                    "Invalid installation path"
                )
            );
        };
        let base = name
            .to_string_lossy()
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        if matches!(
            base.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ["COM", "LPT"].iter().any(|prefix| {
            base.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        }) {
            bail!(
                "{}",
                crate::i18n::tr(
                    "Указано зарезервированное имя Windows",
                    "Reserved Windows device name"
                )
            );
        }
    }
    let prefixes = crate::core::path_guard::checked_prefixes(path)?;
    if prefixes.len() < 2 {
        bail!(
            "{}",
            crate::i18n::tr(
                "Не указана папка установки",
                "No installation folder specified"
            )
        );
    }
    prefixes
        .into_iter()
        .next()
        .context(crate::i18n::tr("Не указан диск", "No drive specified"))
}

fn verify_local_object(path: &Path) -> Result<crate::core::path_guard::GuardedPath> {
    let root = local_drive_root(path)?;
    let root = crate::win::wide_os(root.as_os_str());
    // DRIVE_REMOVABLE=2, DRIVE_FIXED=3, DRIVE_CDROM=5. Reject network,
    // unknown and device paths *before* opening any registry-derived path.
    if !matches!(
        unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(PCWSTR(root.as_ptr())) },
        2 | 3 | 5
    ) {
        bail!(
            "{}",
            crate::i18n::tr(
                "Сетевой или неподдерживаемый путь недоступен",
                "Network or unsupported path is unavailable"
            )
        );
    }
    crate::core::path_guard::GuardedPath::pin(path).context(crate::i18n::tr(
        "Объект не существует, недоступен или содержит перенаправление",
        "Object missing, inaccessible or redirected",
    ))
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

fn verify_local_executable(path: &Path) -> Result<crate::core::path_guard::GuardedPath> {
    let guard = verify_local_object(path)?;
    if !guard.metadata()?.is_file()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        bail!(
            "{}",
            crate::i18n::tr(
                "Требуется существующий локальный .exe",
                "An existing local .exe is required"
            )
        );
    }
    Ok(guard)
}

pub fn open_install_directory(path: &Path) -> Result<()> {
    // No directory is created. Keep the existing directory/ancestor handles
    // pinned through process launch, and the Explorer token unelevated.
    let _location = verify_install_directory(path)?;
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
    stamp: crate::core::path_guard::FileStamp,
}

/// Capture exactly the command and local executable the user is about to see.
/// No launch is performed until the separate confirmation action.
pub fn prepare_uninstall(entry: &ProgramEntry) -> Result<PreparedUninstall> {
    let command = entry
        .command
        .as_ref()
        .context("Штатный деинсталлятор не найден")?;
    let (application, command_line) = prepare_launch(command)?;
    let guard = verify_local_executable(&application).context(crate::i18n::tr(
        "Не удалось проверить локальный деинсталлятор; используйте штатные настройки Windows",
        "Cannot verify a local uninstaller; use Windows Settings",
    ))?;
    let stamp = guard.stamp()?;
    Ok(PreparedUninstall {
        entry: entry.clone(),
        command_line,
        application,
        stamp,
    })
}

fn verify_prepared_executable(
    prepared: &PreparedUninstall,
) -> Result<crate::core::path_guard::GuardedPath> {
    let guard = verify_local_executable(&prepared.application)?;
    if guard.stamp()? != prepared.stamp {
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

fn is_one(key: &windows_registry::Key, name: &str) -> bool {
    key.get_u32(name).ok() == Some(1)
        || key
            .get_string(name)
            .ok()
            .is_some_and(|value| value.trim() == "1")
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

fn resolve_executable(executable: &str) -> Result<PathBuf> {
    let path = Path::new(executable);
    let extension = path
        .extension()
        .and_then(|part| part.to_str())
        .unwrap_or("");
    if !extension.eq_ignore_ascii_case("exe") {
        bail!(
            "Запуск скриптов и других типов деинсталляторов из ChipClean отключён; используйте настройки Windows."
        );
    }
    if path.is_absolute() {
        local_drive_root(path)?;
        return Ok(path.to_path_buf());
    }
    // Only known system executables can be resolved without an absolute path.
    if executable.eq_ignore_ascii_case("msiexec.exe")
        || executable.eq_ignore_ascii_case("rundll32.exe")
    {
        let system =
            crate::win::paths::windows_dir().context("не найден системный каталог Windows")?;
        return Ok(system.join("System32").join(executable));
    }
    bail!("Путь к деинсталлятору должен быть абсолютным.");
}

fn prepare_launch(command: &ProgramCommand) -> Result<(PathBuf, String)> {
    let (application, arguments) = match command {
        ProgramCommand::Msi { product_code } => {
            if !valid_product_code(product_code) {
                bail!("Неверный код продукта MSI.");
            }
            (
                resolve_executable("msiexec.exe")?,
                vec!["/X".to_owned(), product_code.clone()],
            )
        }
        ProgramCommand::Command {
            executable,
            arguments,
        } => (resolve_executable(executable)?, arguments.clone()),
    };
    let command_line = executable_line(&application, &arguments);
    Ok((application, command_line))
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
        let code = extract_msi_product_code(&arguments)?;
        if windows_installer
            && let Some(expected) = product_code
            && (!valid_product_code(expected) || !expected.eq_ignore_ascii_case(&code))
        {
            return None;
        }
        return Some((
            ProgramCommand::Msi {
                product_code: code.clone(),
            },
            format!("msiexec.exe /X {code}"),
            false,
        ));
    }
    parse_command(command).map(|(command, display)| (command, display, quiet))
}

fn parse_command(command: &str) -> Option<(ProgramCommand, String)> {
    let expanded = expand_env(command);
    let (executable, arguments) = split_command_line(&expanded).ok()?;
    let display = executable_line(Path::new(&executable), &arguments);

    Some((
        ProgramCommand::Command {
            executable,
            arguments,
        },
        display,
    ))
}

fn split_command_line(command: &str) -> Result<(String, Vec<String>)> {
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
            args.push(unsafe { argument.to_string() }.unwrap_or_default());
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
        assert_eq!(
            prepare_launch(&command).unwrap().1,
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
    fn builds_msi_uninstall_command() {
        let (command, display, quiet) = build_program_command(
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
        assert!(build_program_command(true, Some(code), None, None).is_none());
        let ordinary = format!(r"C:\Tools\remove.exe /info msiexec /I{code}");
        assert!(matches!(
            build_program_command(false, None, Some(&ordinary), None)
                .unwrap()
                .0,
            ProgramCommand::Command { .. }
        ));
        let other = "{00000000-0000-0000-0000-000000000000}";
        assert!(
            build_program_command(
                true,
                Some(other),
                Some(&format!("msiexec.exe /I{code}")),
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
        };
        let prepared = prepare_uninstall(&entry).unwrap();
        assert!(prepared.command_line.contains("\"argument with spaces\""));
        assert!(verify_prepared_executable(&prepared).is_ok());
        std::fs::write(
            &application,
            b"not an executable; fixture after replacement and more bytes",
        )
        .unwrap();
        assert!(verify_prepared_executable(&prepared).is_err());
        assert!(application.exists());
        assert!(resolve_executable(r"\\server\share\uninstall.exe").is_err());
    }
}
