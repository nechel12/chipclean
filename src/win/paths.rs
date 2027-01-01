use std::path::{Path, PathBuf};

use crate::core::path_guard::{self, GuardedPath};
use crate::i18n::tr;
use anyhow::{Context, Result, bail};

use windows::Win32::Storage::FileSystem::GetTempPath2W;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Downloads, FOLDERID_LocalAppData,
    FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86,
    FOLDERID_Programs, FOLDERID_PublicDesktop, FOLDERID_RoamingAppData, FOLDERID_Windows,
    KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};
use windows::core::{GUID, PWSTR};

fn raw_known_folder(id: &GUID) -> Option<PathBuf> {
    // Resolve the configured name without Windows probing an arbitrary
    // redirected path. Destructive callers verify lexical scope first.
    let raw: PWSTR = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None) }.ok()?;
    let text = unsafe { raw.to_string() }.ok();
    unsafe {
        CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
    }

    Some(PathBuf::from(text?))
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    let path = raw_known_folder(id)?;
    path.is_dir().then_some(path)
}

pub fn local_app_data() -> Option<PathBuf> {
    trusted_local_app_data().ok().flatten()
}

pub fn roaming_app_data() -> Option<PathBuf> {
    trusted_roaming_app_data().ok().flatten()
}

pub fn program_data() -> Option<PathBuf> {
    known_folder(&FOLDERID_ProgramData)
}

pub fn profile() -> Option<PathBuf> {
    known_folder(&FOLDERID_Profile)
}

pub fn windows_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_Windows)
}

pub fn program_files() -> Option<PathBuf> {
    known_folder(&FOLDERID_ProgramFiles)
}

pub fn program_files_x86() -> Option<PathBuf> {
    known_folder(&FOLDERID_ProgramFilesX86)
}

pub fn system_drive() -> Option<PathBuf> {
    windows_dir().and_then(|windows| {
        windows
            .parent()
            .filter(|parent| parent.has_root())
            .map(Path::to_path_buf)
    })
}

pub fn desktop() -> Option<PathBuf> {
    known_folder(&FOLDERID_Desktop)
}

pub fn public_desktop() -> Option<PathBuf> {
    known_folder(&FOLDERID_PublicDesktop)
}

pub fn programs() -> Option<PathBuf> {
    known_folder(&FOLDERID_Programs)
}

pub fn common_programs() -> Option<PathBuf> {
    known_folder(&FOLDERID_CommonPrograms)
}

/// Shell known folders can be directly redirected to another regular path,
/// not only via junctions. Elevated cleanup must never turn an arbitrary
/// per-user folder mapping into a write/delete authority. Require identity
/// equality with the normal location under the actual profile.
fn verified_profile_child(
    profile: &Path,
    actual: &Path,
    relative: &Path,
) -> Result<(PathBuf, GuardedPath)> {
    if !profile
        .components()
        .any(|component| matches!(component, std::path::Component::Normal(_)))
    {
        bail!(tr(
            "Некорректный корень профиля пользователя",
            "Invalid user profile root"
        ));
    }
    path_guard::checked_prefixes(profile)?;
    path_guard::checked_prefixes(actual)?;
    if relative.is_absolute()
        || !relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        || relative.as_os_str().is_empty()
    {
        bail!("invalid default profile child");
    }
    let expected = profile.join(relative);
    if !path_guard::is_within(actual, &expected) || !path_guard::is_within(&expected, actual) {
        bail!(crate::trf!(
            "Перенаправленный каталог {} не очищается; ожидается {}.",
            "Redirected folder {} is not cleaned; expected {}.",
            actual.display(),
            expected.display()
        ));
    }
    let profile_guard = GuardedPath::pin(profile)?;
    let profile_id = profile_guard.identity()?;
    let expected_guard = GuardedPath::pin(&expected).context(tr(
        "Обычный каталог профиля недоступен; перенаправленные папки не очищаются.",
        "The standard profile folder is unavailable; redirected folders are not cleaned.",
    ))?;
    let actual_guard = GuardedPath::pin(actual).context(tr(
        "Не удалось безопасно проверить пользовательский каталог.",
        "The user folder could not be verified safely.",
    ))?;
    if !expected_guard.metadata()?.is_dir()
        || !actual_guard.metadata()?.is_dir()
        || !expected_guard.parent_in_scope(profile_id, false)?
        || !actual_guard.parent_in_scope(profile_id, false)?
        || expected_guard.identity()? != actual_guard.identity()?
    {
        bail!(crate::trf!(
            "Перенаправленный каталог {} не очищается; ожидается {}.",
            "Redirected folder {} is not cleaned; expected {}.",
            actual.display(),
            expected.display()
        ));
    }
    Ok((expected, expected_guard))
}

fn strict_user_folder(
    actual: Option<PathBuf>,
    relative: &str,
) -> Result<Option<(PathBuf, GuardedPath)>> {
    let Some(actual) = actual else {
        return Ok(None);
    };
    let profile = raw_known_folder(&FOLDERID_Profile).context(tr(
        "Профиль пользователя недоступен",
        "The user profile is unavailable",
    ))?;
    verified_profile_child(&profile, &actual, Path::new(relative)).map(Some)
}

pub(crate) fn trusted_local_app_data_guard() -> Result<Option<(PathBuf, GuardedPath)>> {
    strict_user_folder(raw_known_folder(&FOLDERID_LocalAppData), r"AppData\Local")
}

pub(crate) fn trusted_roaming_app_data_guard() -> Result<Option<(PathBuf, GuardedPath)>> {
    strict_user_folder(
        raw_known_folder(&FOLDERID_RoamingAppData),
        r"AppData\Roaming",
    )
}

pub(crate) fn trusted_downloads_guard() -> Result<Option<(PathBuf, GuardedPath)>> {
    strict_user_folder(raw_known_folder(&FOLDERID_Downloads), "Downloads")
}

pub(crate) fn trusted_local_app_data() -> Result<Option<PathBuf>> {
    Ok(trusted_local_app_data_guard()?.map(|(path, _)| path))
}

pub(crate) fn trusted_roaming_app_data() -> Result<Option<PathBuf>> {
    Ok(trusted_roaming_app_data_guard()?.map(|(path, _)| path))
}

fn verified_temp_in_roots(temp: &Path, roots: &[PathBuf]) -> Result<(PathBuf, GuardedPath)> {
    path_guard::checked_prefixes(temp)?;
    for path in roots {
        // Do not probe a redirect, UNC path, or unrelated regular directory.
        if !path_guard::is_within(temp, path) {
            continue;
        }
        if let Ok(root) = GuardedPath::pin(path) {
            let guard = GuardedPath::pin(temp)?;
            if root.metadata()?.is_dir()
                && guard.metadata()?.is_dir()
                && guard.within_root(root.identity()?)?
            {
                return Ok((path_guard::canonical_existing(temp)?, guard));
            }
        }
    }
    bail!(tr(
        "TEMP не находится в проверенном временном каталоге; очистка отключена.",
        "TEMP is outside the verified temporary directories; cleanup is disabled."
    ))
}

/// Only the ordinary user Temp is eligible here. Windows Temp has a separate
/// cleanup category and is never reached through a redirected user TEMP.
pub(crate) fn trusted_user_temp_guard() -> Result<(PathBuf, GuardedPath)> {
    let mut buffer = vec![0_u16; 32_768];
    let len = unsafe { GetTempPath2W(Some(&mut buffer)) } as usize;
    if len == 0 || len >= buffer.len() {
        bail!(tr(
            "Не удалось определить временный каталог",
            "The temporary folder could not be determined"
        ));
    }
    let temp = PathBuf::from(String::from_utf16_lossy(&buffer[..len]));
    let (local, _local_guard) =
        trusted_local_app_data_guard()?.context("Локальные данные пользователя недоступны")?;
    verified_temp_in_roots(&temp, &[local.join("Temp")])
}

pub fn user_temp() -> Option<PathBuf> {
    trusted_user_temp_guard().ok().map(|(path, _)| path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_folders_are_directories() {
        assert!(local_app_data().is_some());
        assert!(roaming_app_data().is_some());
        assert!(program_data().is_some());
        assert!(profile().is_some());
        assert!(windows_dir().is_some());
        assert!(system_drive().is_some_and(|path| path.has_root()));
    }

    #[test]
    fn temp_is_only_accepted_from_the_known_temp_roots() {
        if let Some(temp) = user_temp() {
            let local = local_app_data()
                .and_then(|path| path_guard::canonical_existing(&path.join("Temp")).ok());
            assert!(
                local
                    .as_ref()
                    .is_some_and(|root| crate::core::path_guard::is_within(&temp, root))
            );
        }
    }

    #[test]
    fn direct_regular_folder_redirections_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("profile");
        let expected = profile.join("Downloads");
        let outside = dir.path().join("outside");
        let different_child = profile.join("Documents");
        for path in [&expected, &outside, &different_child] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(outside.join("keep"), b"keep").unwrap();
        assert_eq!(
            verified_profile_child(&profile, &expected, Path::new("Downloads"))
                .unwrap()
                .0,
            expected
        );
        assert!(verified_profile_child(&profile, &outside, Path::new("Downloads")).is_err());
        assert!(
            verified_profile_child(&profile, &different_child, Path::new("Downloads")).is_err()
        );
        assert_eq!(std::fs::read(outside.join("keep")).unwrap(), b"keep");
    }

    #[test]
    fn temp_requires_an_independently_verified_root_identity() {
        let dir = tempfile::tempdir().unwrap();
        let trusted = dir.path().join("Temp");
        let inside = trusted.join("sub");
        let other = dir.path().join("Other");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir(&other).unwrap();
        assert!(verified_temp_in_roots(&inside, std::slice::from_ref(&trusted)).is_ok());
        assert!(verified_temp_in_roots(&other, &[trusted]).is_err());
    }
}
