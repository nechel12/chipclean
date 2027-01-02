//! Paths passed to Windows process creation must use a real local drive,
//! not a shell association, mapping to a remote share or reparse traversal.
use crate::core::path_guard::GuardedPath;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::{FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW};
use windows::core::PCWSTR;

/// No registry-derived install path may cause an elevated probe of an arbitrary
/// device or remote share. Only ordinary local drive-letter paths are accepted.
pub(crate) fn local_drive_root(path: &Path) -> Result<PathBuf> {
    use std::path::{Component, Prefix};
    let text = path.to_str().context("Unsupported Windows path encoding")?;
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '/'))
        || text.split('\\').any(|part| matches!(part, "." | ".."))
    {
        bail!("Expected an ordinary local Windows path");
    }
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

pub(crate) fn verify_local_object(path: &Path) -> Result<crate::core::path_guard::GuardedPath> {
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

pub(crate) fn verify_local_executable(path: &Path) -> Result<crate::core::path_guard::GuardedPath> {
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

/// Ask about the file already opened, rather than looking up its spelling again.
/// Normalization expands a DOS short-name alias before checking the image name.
pub(crate) fn normalized_image(held: &GuardedPath) -> Result<PathBuf> {
    let mut buffer = vec![0_u16; 32_768];
    let len = unsafe { GetFinalPathNameByHandleW(held.handle(), &mut buffer, FILE_NAME_NORMALIZED) }
        as usize;
    if len == 0 {
        return Err(std::io::Error::last_os_error()).context("Cannot identify the open executable");
    }
    if len >= buffer.len() {
        bail!("Executable path exceeds the supported length");
    }
    let name = String::from_utf16(&buffer[..len]).context("Invalid executable path encoding")?;
    let path = PathBuf::from(
        name.strip_prefix(r"\\?\")
            .context("Expected a normalized DOS drive path")?,
    );
    local_drive_root(&path)?;
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        bail!("The opened file is not a local .exe");
    }
    Ok(path)
}
