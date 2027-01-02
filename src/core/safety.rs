use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::core::registry_editor::EditorHive;

pub const PREVIEW_LIMIT: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    Safe,
    Outside,
    Blocked,
}

pub fn classify_file(path: &Path) -> Risk {
    let risk = classify_file_str(&path.to_string_lossy());
    if risk == Risk::Blocked {
        return risk;
    }
    match fs::canonicalize(path) {
        Ok(canonical) => worst(risk, classify_file_str(&canonical.to_string_lossy())),
        Err(_) => risk,
    }
}

pub fn classify_file_pattern(pattern: &str) -> Risk {
    if has_parent_dir(pattern) {
        return Risk::Blocked;
    }
    let expanded = expand_env(pattern).replace('/', "\\");
    let wildcard = expanded.find(['*', '?']);
    let root = match wildcard {
        Some(index) => {
            let prefix = &expanded[..index];
            let trimmed = prefix.trim_end_matches('\\');
            if trimmed.is_empty() {
                return Risk::Outside;
            }
            if prefix.ends_with('\\') {
                trimmed.to_owned()
            } else {
                trimmed
                    .rsplit_once('\\')
                    .map(|(parent, _)| parent.to_owned())
                    .unwrap_or_default()
            }
        }
        None => expanded.trim_end_matches('\\').to_owned(),
    };
    if root.is_empty() {
        return Risk::Outside;
    }
    let risk = classify_file_str(&root);
    if risk == Risk::Blocked {
        return risk;
    }
    match fs::canonicalize(&root) {
        Ok(canonical) => worst(risk, classify_file_str(&canonical.to_string_lossy())),
        Err(_) => risk,
    }
}

pub fn classify_registry(hive: EditorHive, path: &str, remove_self: bool) -> Risk {
    let path = path.trim().trim_matches('\\').replace('/', "\\");
    if path.is_empty() || path.split('\\').any(|part| part == "..") {
        return Risk::Blocked;
    }
    let lower = path.to_lowercase();
    let first = lower.split('\\').next().unwrap_or_default();

    let blocked = match hive {
        EditorHive::Hklm => matches!(
            first,
            "system" | "security" | "sam" | "hardware" | "bcd00000000"
        ),
        EditorHive::Hkcu => matches!(
            first,
            "environment"
                | "control panel"
                | "keyboard layout"
                | "network"
                | "volatile environment"
        ),
        _ => true,
    };
    if blocked {
        return Risk::Blocked;
    }

    if hive == EditorHive::Hklm
        && [
            r"software\microsoft\windows nt\currentversion\profilelist",
            r"software\microsoft\windows nt\currentversion\winlogon",
        ]
        .iter()
        .any(|critical| lower == *critical || lower.starts_with(&format!("{critical}\\")))
    {
        return Risk::Blocked;
    }

    let safe = matches!(hive, EditorHive::Hkcu | EditorHive::Hklm)
        && (lower == "software" || lower.starts_with("software\\"));
    if !safe {
        return Risk::Outside;
    }
    if remove_self {
        const EXACT: &[&str] = &[
            "software",
            "software\\microsoft",
            "software\\classes",
            "software\\microsoft\\windows\\currentversion",
        ];
        const PREFIX: &[&str] = &[
            "software\\classes\\clsid",
            "software\\classes\\interface",
            "software\\classes\\typelib",
            "software\\microsoft\\windows\\currentversion\\uninstall",
            "software\\microsoft\\windows\\currentversion\\installer",
            "software\\microsoft\\windows\\currentversion\\sidebyside",
            "software\\microsoft\\windows nt\\currentversion",
        ];
        if EXACT.contains(&lower.as_str())
            || PREFIX
                .iter()
                .any(|critical| lower == *critical || lower.starts_with(&format!("{critical}\\")))
        {
            return Risk::Blocked;
        }
    }
    Risk::Safe
}

/// Policy for the privacy preview only. Never infer that a recursive rule
/// is harmless from its root alone; descendants can be protected namespaces.
pub(crate) fn privacy_registry_scope(
    hive: EditorHive,
    path: &str,
    recursive: bool,
    remove_self: bool,
) -> Risk {
    let path = path.to_ascii_lowercase();
    if remove_self
        || path
            .split('\\')
            .any(|p| p.is_empty() || p == "." || p == ".." || p.contains(['/', '\0', '\r', '\n']))
    {
        return Risk::Blocked;
    }
    let ordinary = classify_registry(hive, &path, false);
    if ordinary != Risk::Safe {
        return ordinary;
    }
    const PROTECTED: &[&str] = &[
        r"software\classes\clsid",
        r"software\classes\interface",
        r"software\classes\typelib",
        r"software\microsoft\windows nt\currentversion\profilelist",
        r"software\microsoft\windows nt\currentversion\winlogon",
        r"software\microsoft\windows\currentversion\uninstall",
        r"software\microsoft\windows\currentversion\installer",
        r"software\microsoft\windows\currentversion\sidebyside",
        r"software\microsoft\windows\currentversion\run",
        r"software\microsoft\windows\currentversion\runonce",
        r"software\policies",
    ];
    let subtree = |child: &str, parent: &str| {
        child == parent
            || child
                .strip_prefix(parent)
                .is_some_and(|s| s.starts_with('\\'))
    };
    if PROTECTED
        .iter()
        .any(|p| subtree(&path, p) || (recursive && subtree(p, &path)))
    {
        Risk::Blocked
    } else {
        Risk::Safe
    }
}
fn classify_file_str(input: &str) -> Risk {
    let expanded = expand_env(input);
    if has_parent_dir(&expanded) {
        return Risk::Blocked;
    }
    let path = normalize(&expanded);
    if path.is_empty() || !is_absolute(&path) || is_drive_root(&path) || path.starts_with(r"\\") {
        return Risk::Blocked;
    }
    if env_path("WINDIR").is_some_and(|root| has_root(&path, &format!("{root}\\temp"))) {
        return Risk::Safe;
    }
    if env_path("USERPROFILE").is_some_and(|root| path == root) {
        return Risk::Blocked;
    }
    if blocked_file_roots()
        .iter()
        .any(|root| has_root(&path, root))
    {
        return Risk::Blocked;
    }
    if safe_file_roots().iter().any(|root| has_root(&path, root)) {
        return Risk::Safe;
    }
    Risk::Outside
}

fn blocked_file_roots() -> Vec<String> {
    let mut roots: Vec<String> = [
        "WINDIR",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
    ]
    .iter()
    .filter_map(|name| env_path(name))
    .collect();
    if let Some(profile) = env_path("USERPROFILE") {
        for folder in [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Music",
            "Videos",
            "Favorites",
            "Contacts",
            "Links",
            "Saved Games",
            "Searches",
            "OneDrive",
        ] {
            roots.push(format!("{profile}\\{}", folder.to_lowercase()));
        }
    }
    if let Some(appdata) = env_path("APPDATA") {
        roots.push(format!(
            "{appdata}\\microsoft\\windows\\start menu\\programs\\startup"
        ));
        roots.push(format!("{appdata}\\microsoft\\crypto"));
        roots.push(format!("{appdata}\\microsoft\\systemcertificates"));
    }
    if let Some(local) = env_path("LOCALAPPDATA") {
        roots.push(format!("{local}\\microsoft\\crypto"));
    }
    if let Some(programdata) = env_path("PROGRAMDATA") {
        roots.push(format!(
            "{programdata}\\microsoft\\windows\\start menu\\programs\\startup"
        ));
        roots.push(format!("{programdata}\\microsoft\\crypto"));
        roots.push(format!("{programdata}\\microsoft\\systemcertificates"));
    }
    roots
}

fn safe_file_roots() -> Vec<String> {
    let mut roots: Vec<String> = ["TEMP", "LOCALAPPDATA", "APPDATA", "PROGRAMDATA"]
        .iter()
        .filter_map(|name| env_path(name))
        .collect();
    if let Some(profile) = env_path("USERPROFILE") {
        roots.push(format!("{profile}\\appdata\\locallow"));
    }
    roots
}

fn env_path(name: &str) -> Option<String> {
    let path = match name.to_ascii_uppercase().as_str() {
        "WINDIR" | "SYSTEMROOT" => crate::win::paths::windows_dir(),
        "USERPROFILE" => crate::win::paths::profile(),
        "APPDATA" => crate::win::paths::roaming_app_data(),
        "LOCALAPPDATA" => crate::win::paths::local_app_data(),
        "PROGRAMDATA" => crate::win::paths::program_data(),
        "PROGRAMFILES" | "PROGRAMW6432" => crate::win::paths::program_files(),
        "PROGRAMFILES(X86)" => crate::win::paths::program_files_x86(),
        "TEMP" | "TMP" => crate::win::paths::user_temp(),
        _ => std::env::var_os(name).map(PathBuf::from),
    }?;
    Some(normalize(&path.to_string_lossy()))
}

fn normalize(input: &str) -> String {
    let expanded = expand_env(input);
    let mut text = expanded.replace('/', "\\").to_lowercase();
    let unc = if let Some(rest) = text.strip_prefix(r"\\?\unc\") {
        text = format!(r"\\{rest}");
        true
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        text = rest.to_owned();
        false
    } else if let Some(rest) = text.strip_prefix(r"\\.\") {
        text = rest.to_owned();
        false
    } else {
        text.starts_with(r"\\")
    };
    let parts: Vec<&str> = text
        .split('\\')
        .map(|part| part.trim_end_matches([' ', '.']))
        .filter(|part| !part.is_empty())
        .collect();
    let joined = parts.join("\\");
    let mut text = if unc { format!(r"\\{joined}") } else { joined };
    while text.ends_with('\\') && !is_drive_root(&text) {
        text.pop();
    }
    text
}

fn is_drive_root(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || (bytes.len() == 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\')
}

fn is_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\'
}

fn has_root(path: &str, root: &str) -> bool {
    if root.is_empty() {
        return false;
    }
    path == root || path.starts_with(&format!("{root}\\"))
}

fn has_parent_dir(input: &str) -> bool {
    input.split(['\\', '/']).any(|component| component == "..")
}

fn worst(a: Risk, b: Risk) -> Risk {
    match (a, b) {
        (Risk::Blocked, _) | (_, Risk::Blocked) => Risk::Blocked,
        (Risk::Outside, _) | (_, Risk::Outside) => Risk::Outside,
        _ => Risk::Safe,
    }
}

pub(crate) fn expand_env(input: &str) -> String {
    let mut result = String::new();
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        let (before, after) = rest.split_at(start);
        result.push_str(before);
        let after = &after[1..];
        if let Some(end) = after.find('%') {
            let name = &after[..end];
            if let Some(value) = known_env_value(name) {
                result.push_str(&value);
            } else {
                result.push('%');
                result.push_str(name);
                result.push('%');
            }
            rest = &after[end + 1..];
        } else {
            result.push('%');
            result.push_str(after);
            rest = "";
        }
    }
    result.push_str(rest);
    result
}

/// Known folders come from the shell API, not from a user-controlled
/// environment block. This matters for an elevated process that classifies or
/// cleans paths: a `%TEMP%` pointing at `C:\Windows` must not be trusted.
fn known_env_value(name: &str) -> Option<String> {
    let path = match name.to_ascii_uppercase().as_str() {
        "LOCALAPPDATA" => crate::win::paths::local_app_data(),
        "APPDATA" => crate::win::paths::roaming_app_data(),
        "PROGRAMDATA" => crate::win::paths::program_data(),
        "USERPROFILE" => crate::win::paths::profile(),
        "WINDIR" | "SYSTEMROOT" => crate::win::paths::windows_dir(),
        "SYSTEMDRIVE" => crate::win::paths::system_drive(),
        "TEMP" | "TMP" => crate::win::paths::user_temp(),
        _ => std::env::var_os(name).map(PathBuf::from),
    }?;
    Some(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::paths;

    fn local_data() -> PathBuf {
        paths::local_app_data().expect("Windows LocalAppData known folder is required")
    }

    #[test]
    fn classifies_file_roots() {
        let temp = local_data().join("Temp");
        assert_eq!(classify_file(&temp.join("cache.tmp")), Risk::Safe);

        let local = local_data();
        assert_eq!(classify_file(&local.join("App\\cache.bin")), Risk::Safe);

        let windows = paths::windows_dir().expect("Windows known folder is required");
        assert_eq!(
            classify_file(&windows.join("System32\\kernel32.dll")),
            Risk::Blocked
        );
        assert_eq!(
            classify_file(&windows.join("Temp\\install.tmp")),
            Risk::Safe
        );
        assert_eq!(
            classify_file(Path::new(r"C:\ChipCleanOutsideRoot\data.bin")),
            Risk::Outside
        );
        assert_eq!(classify_file(Path::new(r"C:\")), Risk::Blocked);
        assert_eq!(
            classify_file(Path::new(r"C:\Windows\..\Users\Public\x")),
            Risk::Blocked
        );
        assert_eq!(
            classify_file(Path::new(r"\\server\share\data.bin")),
            Risk::Blocked
        );
        let verbatim = format!(r"\\?\{}\System32\kernel32.dll", windows.display());
        assert_eq!(classify_file(Path::new(&verbatim)), Risk::Blocked);
        let padded = format!(r"{}\System32. \kernel32.dll", windows.display());
        assert_eq!(classify_file(Path::new(&padded)), Risk::Blocked);
        let startup = paths::roaming_app_data()
            .expect("Windows RoamingAppData known folder is required")
            .join(r"Microsoft\Windows\Start Menu\Programs\Startup\evil.lnk");
        assert_eq!(classify_file(&startup), Risk::Blocked);
        assert_eq!(
            classify_file(Path::new(r"\Windows\System32\kernel32.dll")),
            Risk::Blocked
        );
        assert_eq!(
            classify_file(Path::new(r"Windows\System32\kernel32.dll")),
            Risk::Blocked
        );
    }

    #[test]
    fn classifies_file_patterns() {
        let temp = local_data().join("Temp");
        let pattern = format!("{}\\*.*", temp.display());
        assert_eq!(classify_file_pattern(&pattern), Risk::Safe);

        let windows = paths::windows_dir().expect("Windows known folder is required");
        let blocked = format!("{}\\System32\\*", windows.display());
        assert_eq!(classify_file_pattern(&blocked), Risk::Blocked);

        let outside = r"C:\ChipCleanOutsideRoot\*\cache";
        assert_eq!(classify_file_pattern(outside), Risk::Outside);
    }

    #[test]
    fn redirected_temp_is_not_a_trusted_root() {
        // Use a child process: mutating TEMP in this parallel test process would
        // race tempfile users. The probe never creates or removes this directory.
        const PROBE: &str = "CHIPCLEAN_TEST_REDIRECTED_TEMP";
        if let Some(raw) = std::env::var_os(PROBE) {
            let outside = PathBuf::from(raw);
            assert_eq!(
                std::env::var_os("TEMP").as_deref(),
                Some(outside.as_os_str())
            );
            assert_eq!(
                std::env::var_os("TMP").as_deref(),
                Some(outside.as_os_str())
            );
            let canonical = std::fs::canonicalize(&outside).expect("existing untrusted directory");
            assert!(canonical.is_dir());
            for trusted in [
                local_data().join("Temp"),
                paths::windows_dir()
                    .expect("Windows known folder")
                    .join("Temp"),
            ] {
                if let Ok(trusted) = std::fs::canonicalize(trusted) {
                    assert!(!crate::core::path_guard::is_within(&canonical, &trusted));
                }
            }
            assert!(paths::user_temp().is_none());
            assert_eq!(classify_file(&outside.join("cache.tmp")), Risk::Outside);
            assert_ne!(classify_file_pattern(r"%TEMP%\*.tmp"), Risk::Safe);
            println!("redirected-temp-policy-checked");
            return;
        }

        // A missing directory would be rejected by canonicalize before the
        // allowlist. Prefer the actual runner scratch, falling back locally to
        // an existing drive root. Neither location is modified.
        let outside = std::env::var_os("RUNNER_TEMP")
            .map(PathBuf::from)
            .filter(|root| root.is_dir() && classify_file(root) == Risk::Outside)
            .unwrap_or_else(|| paths::system_drive().expect("Windows system drive is required"));
        let (_, test_name) = concat!(module_path!(), "::redirected_temp_is_not_a_trusted_root")
            .split_once("::")
            .expect("test module must have a crate prefix");
        let probe = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env(PROBE, &outside)
            .env("TEMP", &outside)
            .env("TMP", &outside)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&probe.stdout);
        assert!(
            probe.status.success() && stdout.contains("redirected-temp-policy-checked"),
            "probe did not pass: {stdout}\n{}",
            String::from_utf8_lossy(&probe.stderr)
        );
    }

    #[test]
    fn recursive_privacy_preview_refuses_protected_descendants_and_whole_keys() {
        use EditorHive::*;
        for hive in [Hkcu, Hklm] {
            for root in [
                r"Software",
                r"Software\Microsoft\Windows NT",
                r"SOFTWARE\Classes",
                r"Software\Microsoft\Windows\CurrentVersion",
            ] {
                assert_eq!(
                    privacy_registry_scope(hive, root, true, false),
                    Risk::Blocked
                );
            }
            assert_eq!(
                privacy_registry_scope(hive, r"Software\Vendor", false, true),
                Risk::Blocked
            );
            assert_eq!(
                privacy_registry_scope(hive, r"Software\Classes\CLSID\A", false, false),
                Risk::Blocked
            );
            assert_eq!(
                privacy_registry_scope(hive, r"Software\Classes\CLSIDBackups", true, false),
                Risk::Safe
            );
        }
        assert_eq!(
            privacy_registry_scope(
                Hkcu,
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\RecentDocs",
                true,
                false
            ),
            Risk::Safe
        );
    }

    #[test]
    fn classifies_registry_roots() {
        assert_eq!(
            classify_registry(EditorHive::Hkcu, r"Software\Vendor\App", false),
            Risk::Safe
        );
        assert_eq!(
            classify_registry(EditorHive::Hklm, r"SOFTWARE\Vendor\App", false),
            Risk::Safe
        );
        assert_eq!(
            classify_registry(EditorHive::Hkcu, r"Environment", false),
            Risk::Blocked
        );
        assert_eq!(
            classify_registry(EditorHive::Hklm, r"SYSTEM\CurrentControlSet", false),
            Risk::Blocked
        );
        assert_eq!(
            classify_registry(EditorHive::Hkcu, r"Console", false),
            Risk::Outside
        );
        assert_eq!(
            classify_registry(EditorHive::Hkcu, r"Software", true),
            Risk::Blocked
        );
        assert_eq!(
            classify_registry(
                EditorHive::Hklm,
                r"Software\Microsoft\Windows NT\CurrentVersion\ProfileList",
                false
            ),
            Risk::Blocked
        );
    }

    #[test]
    fn blocks_removeself_on_critical_subtrees() {
        for path in [
            r"SOFTWARE\Classes",
            r"SOFTWARE\Classes\CLSID",
            r"SOFTWARE\Classes\CLSID\{GUID}",
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Vendor",
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        ] {
            assert_eq!(
                classify_registry(EditorHive::Hklm, path, true),
                Risk::Blocked,
                "должно блокироваться: {path}"
            );
        }
        assert_eq!(
            classify_registry(EditorHive::Hkcu, r"Software\Classes", true),
            Risk::Blocked
        );
        assert_eq!(
            classify_registry(EditorHive::Hkcu, r"Software\Vendor\App", true),
            Risk::Safe
        );
    }

    #[test]
    fn classify_file_canonicalizes_safe_paths() {
        // No recursive cleanup is used around a system junction, even if a
        // test assertion or mklink fails. Unlink the junction itself first.
        let holder = tempfile::tempdir_in(local_data()).unwrap().keep();
        let link = holder.join("junction");
        let target = paths::windows_dir()
            .expect("Windows known folder is required")
            .join("System32");
        let child = link.join("kernel32.dll");
        let lexical = classify_file_str(&child.to_string_lossy());
        let output = std::process::Command::new("cmd")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output();
        let risk = output
            .as_ref()
            .ok()
            .filter(|o| o.status.success())
            .map(|_| classify_file(&child));
        let unlink = std::fs::remove_dir(&link);
        let cleanup = std::fs::remove_dir(&holder);
        let output = output.expect("failed to start mklink");
        assert!(
            output.status.success(),
            "cannot exercise junction safety: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        unlink.expect("remove junction link, not its target");
        cleanup.expect("remove empty fixture directory");
        assert_eq!(lexical, Risk::Safe);
        assert_eq!(risk, Some(Risk::Blocked));
    }
}
