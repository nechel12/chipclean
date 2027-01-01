//! Launch a program with the token of the interactive shell (explorer.exe)
//! instead of the elevated ChipClean token. This is used for per-user
//! uninstallers: a value under HKCU must not be able to run code as
//! administrator just because ChipClean was elevated.

use std::ffi::c_void;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    DuplicateTokenEx, EqualSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
    SecurityImpersonation, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_INFORMATION_CLASS,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenIntegrityLevel,
    TokenPrimary, TokenSessionId, TokenUser,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessWithTokenW, GetCurrentProcess, LOGON_WITH_PROFILE,
    OpenProcess, OpenProcessToken, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
use windows::core::{PCWSTR, PWSTR};

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn open_token(
    process: HANDLE,
    access: windows::Win32::Security::TOKEN_ACCESS_MASK,
) -> Result<OwnedHandle> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(process, access, &mut token) }
        .context("не удалось открыть токен пользователя")?;
    Ok(OwnedHandle(token))
}

/// Token information containing pointers must live in an aligned buffer until
/// the SID comparison has completed.
fn token_data(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Result<Vec<usize>> {
    let mut length = 0;
    let _ = unsafe { GetTokenInformation(token, class, None, 0, &mut length) };
    if length == 0 || length > 1024 * 1024 {
        bail!("не удалось определить размер данных токена");
    }
    let mut data = vec![0usize; (length as usize).div_ceil(std::mem::size_of::<usize>())];
    unsafe {
        GetTokenInformation(
            token,
            class,
            Some(data.as_mut_ptr().cast()),
            length,
            &mut length,
        )
    }
    .context("не удалось проверить данные токена")?;
    Ok(data)
}

fn token_u32(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Result<u32> {
    let mut value = 0u32;
    let mut length = 0;
    unsafe {
        GetTokenInformation(
            token,
            class,
            Some((&mut value as *mut u32).cast()),
            4,
            &mut length,
        )
    }
    .context("не удалось прочитать данные токена")?;
    Ok(value)
}

fn acceptable_token(
    same_identity: bool,
    same_session: bool,
    elevated: bool,
    integrity: u32,
) -> bool {
    same_identity && same_session && !elevated && integrity < 0x3000
}

fn verify_shell_token(token: HANDLE) -> Result<()> {
    let current = open_token(unsafe { GetCurrentProcess() }, TOKEN_QUERY)?;
    let shell_user = token_data(token, TokenUser)?;
    let current_user = token_data(current.0, TokenUser)?;
    // The returned token structures hold SIDs inside their own buffers.
    let shell_user = unsafe { &*shell_user.as_ptr().cast::<TOKEN_USER>() };
    let current_user = unsafe { &*current_user.as_ptr().cast::<TOKEN_USER>() };
    let identical = unsafe { EqualSid(shell_user.User.Sid, current_user.User.Sid) }.is_ok();
    let same_session = token_u32(token, TokenSessionId)? == token_u32(current.0, TokenSessionId)?;
    let elevated = token_u32(token, TokenElevation)? != 0;
    let integrity = token_data(token, TokenIntegrityLevel)?;
    let label = unsafe { &*integrity.as_ptr().cast::<TOKEN_MANDATORY_LABEL>() };
    let count = unsafe { GetSidSubAuthorityCount(label.Label.Sid).read() };
    if count == 0 {
        bail!("не удалось проверить уровень целостности токена");
    }
    let rid = unsafe { GetSidSubAuthority(label.Label.Sid, u32::from(count - 1)).read() };
    if !acceptable_token(identical, same_session, elevated, rid) {
        bail!(
            "оболочка не принадлежит текущему пользователю/сеансу или обладает повышенными правами"
        );
    }
    Ok(())
}

pub fn launch(application: &std::path::Path, command_line: &str) -> Result<()> {
    if !application.is_absolute() {
        bail!("путь к деинсталлятору должен быть абсолютным");
    }
    let working_dir = application
        .parent()
        .context("не удалось определить рабочий каталог")?;
    let application = crate::win::wide_os(application.as_os_str());
    let working_dir = crate::win::wide_os(working_dir.as_os_str());
    let pid = shell_process_id()?;
    let process = OwnedHandle(
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .with_context(|| format!("не удалось открыть процесс оболочки (PID {pid})"))?,
    );
    let token = open_token(process.0, TOKEN_DUPLICATE | TOKEN_QUERY)?;
    verify_shell_token(token.0)?;

    let mut primary = HANDLE::default();
    unsafe {
        DuplicateTokenEx(
            token.0,
            TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        )
    }
    .context("не удалось создать primary-токен пользователя")?;
    let primary = OwnedHandle(primary);
    verify_shell_token(primary.0)?;

    let mut environment: *mut c_void = std::ptr::null_mut();
    unsafe { CreateEnvironmentBlock(&mut environment, Some(primary.0), false) }
        .context("не удалось создать окружение обычного пользователя")?;
    let mut command: Vec<u16> = command_line
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process_info = PROCESS_INFORMATION::default();
    let created = unsafe {
        CreateProcessWithTokenW(
            primary.0,
            LOGON_WITH_PROFILE,
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            CREATE_UNICODE_ENVIRONMENT,
            Some(environment as *const c_void),
            PCWSTR(working_dir.as_ptr()),
            &startup,
            &mut process_info,
        )
    };
    let _ = unsafe { DestroyEnvironmentBlock(environment as *const c_void) };
    created.context("не удалось запустить программу с правами пользователя")?;
    let _process = OwnedHandle(process_info.hProcess);
    let _thread = OwnedHandle(process_info.hThread);
    Ok(())
}

fn shell_process_id() -> Result<u32> {
    let hwnd = unsafe { GetShellWindow() };
    if !hwnd.0.is_null() {
        let mut pid = 0_u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid != 0 {
            return Ok(pid);
        }
    }
    // Never use an arbitrary explorer.exe from another logon session.
    bail!("не найдена интерактивная оболочка текущего сеанса")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_matching_non_elevated_token_is_allowed() {
        assert!(acceptable_token(true, true, false, 0x2000));
        assert!(!acceptable_token(false, true, false, 0x2000));
        assert!(!acceptable_token(true, false, false, 0x2000));
        assert!(!acceptable_token(true, true, true, 0x2000));
        assert!(!acceptable_token(true, true, false, 0x3000));
    }
}
