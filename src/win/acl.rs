use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SE_REGISTRY_KEY,
};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
};
use windows::core::PWSTR;

use crate::core::registry_editor::{self, EditorHive};

/// Read-only SDDL description of the selected key's owner and DACL.
pub fn describe_key(hive: EditorHive, path: &str) -> Result<String> {
    let key = registry_editor::open_key(hive, path)?;
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let result = unsafe {
        GetSecurityInfo(
            HANDLE(key.as_raw()),
            SE_REGISTRY_KEY,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            Some(&mut descriptor),
        )
    };
    if result != ERROR_SUCCESS {
        bail!(
            "не удалось прочитать права {}: код {}",
            registry_editor::full_path(hive, path),
            result.0
        );
    }

    let mut text = PWSTR::null();
    let converted = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            1,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut text,
            None,
        )
    };
    let output = converted
        .ok()
        .and_then(|_| unsafe { text.to_string().ok() })
        .with_context(|| "не удалось преобразовать дескриптор в SDDL");
    unsafe {
        LocalFree(Some(HLOCAL(descriptor.0)));
        if !text.is_null() {
            let _ = LocalFree(Some(HLOCAL(text.0 as *mut core::ffi::c_void)));
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_registry::CURRENT_USER;

    #[test]
    fn describes_a_test_key() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanAcl-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        );
        let path = format!(r"Software\{unique}");
        CURRENT_USER.create(&path).unwrap();
        let sddl = describe_key(EditorHive::Hkcu, &path).unwrap();
        assert!(sddl.contains("O:") || sddl.contains("D:"));
        let _ = CURRENT_USER.remove_tree(&path);
    }
}
