use super::launch_path::{normalized_image, verify_local_executable, verify_local_object};
use anyhow::{Context, Result, bail};
use std::path::Path;
use windows::Win32::{
    Foundation::CloseHandle,
    System::Threading::{GetCurrentProcess, PROCESS_NAME_WIN32, QueryFullProcessImageNameW},
    UI::{
        Shell::{
            IsUserAnAdmin, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
            ShellExecuteExW,
        },
        WindowsAndMessaging::SW_SHOWNORMAL,
    },
};
use windows::core::{PCWSTR, PWSTR};

pub fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin().as_bool() }
}

pub fn relaunch_elevated(preview: Option<&Path>) -> Result<()> {
    // current_exe comes from Windows, not argv[0], the working directory or PATH.
    let reported = std::env::current_exe()?;
    // Rust may return an extended drive prefix; do not extend this exception
    // to arguments, UNC paths, arbitrary device names or drive-relative paths.
    let raw = reported
        .to_str()
        .context("Invalid executable path encoding")?;
    let ordinary = Path::new(raw.strip_prefix(r"\\?\").unwrap_or(raw));
    let held = verify_local_executable(ordinary)?;
    // Compare the loader-reported path to the process image path returned by
    // Windows, using file identity rather than case or a normalized spelling.
    let mut buffer = vec![0_u16; 32_768];
    let mut len = buffer.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            GetCurrentProcess(),
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
    }
    .context("Cannot identify the running process image")?;
    let kernel_path = String::from_utf16(
        buffer
            .get(..len as usize)
            .context("Invalid process image length")?,
    )?;
    let kernel_guard = verify_local_executable(Path::new(
        kernel_path.strip_prefix(r"\\?\").unwrap_or(&kernel_path),
    ))?;
    if kernel_guard.identity()? != held.identity()? {
        bail!("Running process image and executable path disagree");
    }
    let image = normalized_image(&held)?;
    let exact = verify_local_executable(&image)?;
    if exact.identity()? != held.identity()? {
        bail!("The executable changed before elevation");
    }
    let directory = image
        .parent()
        .context("Cannot identify the executable directory")?;
    let exe_w = super::wide_os(image.as_os_str());
    let dir_w = super::wide_os(directory.as_os_str());
    let verb_w = super::wide("runas");
    let (preview_guard, parameters) = match preview {
        Some(path) => {
            crate::cli::validate_preview(path)?;
            let held = verify_local_object(path)?;
            if !held.metadata()?.is_file() {
                bail!("Expected an existing regular .reg file");
            }
            let argument = path.to_str().context("Invalid .reg path encoding")?;
            (
                Some(held),
                Some(super::wide(&format!(
                    "--preview-reg {}",
                    super::quote_arg(argument)
                ))),
            )
        }
        None => (None, None),
    };
    // Do not hand a mutable pathname to an asynchronous shell launch. The
    // process handle confirms process creation; it does not certify GUI startup.
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(exe_w.as_ptr()),
        lpDirectory: PCWSTR(dir_w.as_ptr()),
        lpParameters: parameters
            .as_ref()
            .map_or(PCWSTR::null(), |value| PCWSTR(value.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut launch) }
        .context("Windows did not confirm the elevation request")?;
    if launch.hProcess.is_invalid() {
        bail!("Windows did not return a process handle for the elevation request");
    }
    let _ = unsafe { CloseHandle(launch.hProcess) };
    drop((preview_guard, exact, kernel_guard, held));
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::win::quote_arg;
    #[test]
    fn quotes_arguments_with_spaces_and_quotes() {
        assert_eq!(quote_arg("plain"), "plain");
        assert_eq!(quote_arg("two words"), "\"two words\"");
        assert_eq!(quote_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(
            quote_arg(r#"C:\path with spaces\file"#),
            r#""C:\path with spaces\file""#
        );
    }
}
