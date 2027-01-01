use anyhow::{Result, bail};
use windows::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

pub fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin().as_bool() }
}

pub fn relaunch_elevated() -> Result<()> {
    let exe = std::env::current_exe()?;
    let exe_w = crate::win::wide_os(exe.as_os_str());
    let verb_w = crate::win::wide("runas");
    let parameters = std::env::args_os()
        .skip(1)
        .map(|argument| crate::win::quote_arg(&argument.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ");
    let parameters_w = (!parameters.is_empty()).then(|| crate::win::wide(&parameters));

    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(exe_w.as_ptr()),
            parameters_w
                .as_ref()
                .map_or(PCWSTR::null(), |value| PCWSTR(value.as_ptr())),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };

    let code = result.0 as isize;
    if code <= 32 {
        bail!("ShellExecuteW(runas) вернул код {code}");
    }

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
