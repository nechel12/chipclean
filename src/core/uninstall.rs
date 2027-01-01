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

#[derive(Debug, Clone)]
pub enum ProgramCommand {
    Msi {
        product_code: String,
    },
    Command {
        executable: String,
        arguments: Vec<String>,
    },
}

#[derive(Debug, Clone)]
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

pub fn launch_program(entry: &ProgramEntry) -> Result<String> {
    let Some(command) = &entry.command else {
        bail!("Штатный деинсталлятор не найден.");
    };

    // Do not inherit ChipClean's elevated token for either per-user or machine
    // uninstall records. Installers requiring elevation must request it normally,
    // or be opened from Windows Settings by the user.
    let (application, command_line) = prepare_launch(command)?;
    crate::win::unelevated::launch(&application, &command_line).context(
        "Не удалось запустить деинсталлятор с правами пользователя; если приложению нужны права администратора, воспользуйтесь настройками Windows."
    )?;

    journal(json!({
        "ts": chrono::Utc::now().to_rfc3339(),
        "event": "program_uninstaller_started",
        "program": entry.display_name,
        "publisher": entry.publisher,
        "source": entry.source.label(),
        "command": entry.command_display,
        "quiet": entry.quiet,
    }));

    Ok(format!("Деинсталлятор запущен: {}", entry.display_name))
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
    let display = if arguments.is_empty() {
        executable.clone()
    } else {
        format!("{} {}", executable, arguments.join(" "))
    };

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
}
