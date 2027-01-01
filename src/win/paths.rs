use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::GetTempPath2W;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Downloads, FOLDERID_LocalAppData,
    FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86,
    FOLDERID_Programs, FOLDERID_PublicDesktop, FOLDERID_RoamingAppData, FOLDERID_Windows,
    KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::{GUID, PWSTR};

fn known_folder(id: &GUID) -> Option<PathBuf> {
    let raw: PWSTR = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }.ok()?;
    let text = unsafe { raw.to_string() }.ok();
    unsafe {
        CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
    }

    let path = PathBuf::from(text?);
    path.is_dir().then_some(path)
}

pub fn local_app_data() -> Option<PathBuf> {
    known_folder(&FOLDERID_LocalAppData)
}

pub fn roaming_app_data() -> Option<PathBuf> {
    known_folder(&FOLDERID_RoamingAppData)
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

pub fn downloads() -> Option<PathBuf> {
    known_folder(&FOLDERID_Downloads)
}

/// Returns the user's temporary directory only when it resolves to one of the
/// two locations Windows itself considers temporary. A `TEMP` environment
/// variable pointing at `C:\Windows` or a user document folder must not turn
/// an elevated cleaner into a confused deputy.
pub fn user_temp() -> Option<PathBuf> {
    let mut buffer = vec![0_u16; 32_768];
    let len = unsafe { GetTempPath2W(Some(&mut buffer)) } as usize;
    if len == 0 || len >= buffer.len() {
        return None;
    }
    let temp = PathBuf::from(String::from_utf16_lossy(&buffer[..len]));
    let temp = crate::core::path_guard::canonical_existing(&temp).ok()?;

    let local_temp = local_app_data()
        .and_then(|path| crate::core::path_guard::canonical_existing(&path.join("Temp")).ok());
    let windows_temp = windows_dir()
        .and_then(|path| crate::core::path_guard::canonical_existing(&path.join("Temp")).ok());

    let allowed = local_temp
        .as_ref()
        .is_some_and(|root| crate::core::path_guard::is_within(&temp, root))
        || windows_temp
            .as_ref()
            .is_some_and(|root| crate::core::path_guard::is_within(&temp, root));

    allowed.then_some(temp)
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
            let local = local_app_data().and_then(|path| {
                crate::core::path_guard::canonical_existing(&path.join("Temp")).ok()
            });
            let windows = windows_dir().and_then(|path| {
                crate::core::path_guard::canonical_existing(&path.join("Temp")).ok()
            });
            assert!(
                local
                    .as_ref()
                    .is_some_and(|root| crate::core::path_guard::is_within(&temp, root))
                    || windows
                        .as_ref()
                        .is_some_and(|root| crate::core::path_guard::is_within(&temp, root))
            );
        }
    }
}
