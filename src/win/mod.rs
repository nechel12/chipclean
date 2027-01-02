pub mod acl;
pub mod dialog;
pub mod disk;
pub mod elevation;
pub mod file_dialog;
pub(crate) mod launch_path;
pub mod paths;
pub mod profile;
pub mod recycle_bin;
pub mod unelevated;

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn wide_os(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

/// Quotes one argument for `CommandLineToArgvW`/`ShellExecuteW`.
pub fn quote_arg(argument: &str) -> String {
    if !argument.is_empty() && !argument.chars().any(|ch| matches!(ch, ' ' | '\t' | '"')) {
        return argument.to_owned();
    }

    let mut output = String::with_capacity(argument.len() + 2);
    output.push('"');
    let mut backslashes = 0_usize;
    for ch in argument.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                output.push_str(&"\\".repeat(backslashes * 2 + 1));
                output.push('"');
                backslashes = 0;
            }
            _ => {
                output.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                output.push(ch);
            }
        }
    }
    output.push_str(&"\\".repeat(backslashes * 2));
    output.push('"');
    output
}
