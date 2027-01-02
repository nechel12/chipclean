//! Launch a program with the token of the interactive shell (explorer.exe)
//! instead of the elevated ChipClean token. This is used for per-user
//! uninstallers: a value under HKCU must not be able to run code as
//! administrator just because ChipClean was elevated.

use std::ffi::c_void;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::{
    DuplicateTokenEx, EqualSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
    SecurityImpersonation, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_INFORMATION_CLASS,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenIntegrityLevel,
    TokenPrimary, TokenSessionId, TokenUIAccess, TokenUser,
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

/// A task's principal must resolve to the user represented by the running
/// process token; the owner descriptor is checked independently. Never infer
/// ownership from the task name.
pub(crate) struct CurrentTaskUser {
    pub(crate) sid: String,
    owner_sid: String,
    account_name: Option<String>,
}

impl CurrentTaskUser {
    pub(crate) fn read() -> Result<Self> {
        use windows::Win32::Security::{TOKEN_OWNER, TokenOwner};
        let token = open_token(unsafe { GetCurrentProcess() }, TOKEN_QUERY)?;
        let user_data = token_data(token.0, TokenUser)?;
        let owner_data = token_data(token.0, TokenOwner)?;
        let user = unsafe { &*user_data.as_ptr().cast::<TOKEN_USER>() };
        let owner = unsafe { &*owner_data.as_ptr().cast::<TOKEN_OWNER>() };
        let sid = sid_string(user.User.Sid)?;
        let owner_sid = sid_string(owner.Owner)?;
        let account_name = qualified_account(user.User.Sid).ok();
        Ok(Self {
            sid,
            owner_sid,
            account_name,
        })
    }

    pub(crate) fn matches(&self, account: &str) -> bool {
        account.eq_ignore_ascii_case(&self.sid)
            || self
                .account_name
                .as_ref()
                .is_some_and(|name| account.eq_ignore_ascii_case(name))
    }

    pub(crate) fn owns_descriptor(&self, sddl: &str) -> Result<bool> {
        use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
        use windows::Win32::Security::{GetSecurityDescriptorOwner, PSECURITY_DESCRIPTOR, PSID};
        let wide = crate::win::wide(sddl);
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide.as_ptr()),
                1,
                &mut descriptor,
                None,
            )
        }
        .context("не удалось прочитать владельца задачи")?;
        let result = (|| {
            let mut owner = PSID::default();
            let mut defaulted = windows::core::BOOL::default();
            unsafe { GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) }?;
            let sid = sid_string(owner)?;
            Ok(sid == self.sid || sid == self.owner_sid)
        })();
        let _ = unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
        result
    }
}

fn sid_string(sid: windows::Win32::Security::PSID) -> Result<String> {
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    let mut raw = PWSTR::null();
    unsafe { ConvertSidToStringSidW(sid, &mut raw) }?;
    let result =
        unsafe { raw.to_string() }.context("не удалось прочитать идентификатор пользователя");
    let _ = unsafe { LocalFree(Some(HLOCAL(raw.0.cast()))) };
    result
}

fn qualified_account(sid: windows::Win32::Security::PSID) -> Result<String> {
    use windows::Win32::Security::{LookupAccountSidW, SID_NAME_USE};
    let (mut name_len, mut domain_len) = (0, 0);
    let mut kind = SID_NAME_USE::default();
    let _ = unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            sid,
            None,
            &mut name_len,
            None,
            &mut domain_len,
            &mut kind,
        )
    };
    if name_len == 0 || domain_len == 0 || name_len > 4096 || domain_len > 4096 {
        bail!("не удалось определить полное имя пользователя");
    }
    let mut name = vec![0u16; name_len as usize];
    let mut domain = vec![0u16; domain_len as usize];
    unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            sid,
            Some(PWSTR(name.as_mut_ptr())),
            &mut name_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut kind,
        )
    }?;
    let name = String::from_utf16_lossy(&name)
        .trim_end_matches('\0')
        .to_owned();
    let domain = String::from_utf16_lossy(&domain)
        .trim_end_matches('\0')
        .to_owned();
    if name.is_empty() || domain.is_empty() {
        bail!("не удалось определить полное имя пользователя");
    }
    Ok(format!("{domain}\\{name}"))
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
    ui_access: bool,
) -> bool {
    same_identity && same_session && !elevated && integrity == 0x2000 && !ui_access
}

fn integrity_rid(token: HANDLE) -> Result<u32> {
    let integrity = token_data(token, TokenIntegrityLevel)?;
    let label = unsafe { &*integrity.as_ptr().cast::<TOKEN_MANDATORY_LABEL>() };
    let count = unsafe { GetSidSubAuthorityCount(label.Label.Sid).read() };
    if count == 0 {
        bail!("не удалось проверить уровень целостности токена");
    }
    Ok(unsafe { GetSidSubAuthority(label.Label.Sid, u32::from(count - 1)).read() })
}

fn verify_medium_shell_token(token: HANDLE) -> Result<()> {
    let current = open_token(unsafe { GetCurrentProcess() }, TOKEN_QUERY)?;
    let shell_user = token_data(token, TokenUser)?;
    let current_user = token_data(current.0, TokenUser)?;
    // The returned token structures hold SIDs inside their own buffers.
    let shell_user = unsafe { &*shell_user.as_ptr().cast::<TOKEN_USER>() };
    let current_user = unsafe { &*current_user.as_ptr().cast::<TOKEN_USER>() };
    let identical = unsafe { EqualSid(shell_user.User.Sid, current_user.User.Sid) }.is_ok();
    let same_session = token_u32(token, TokenSessionId)? == token_u32(current.0, TokenSessionId)?;
    let elevated = token_u32(token, TokenElevation)? != 0;
    let rid = integrity_rid(token)?;
    let ui_access = token_u32(token, TokenUIAccess)? != 0;
    if !acceptable_token(identical, same_session, elevated, rid, ui_access) {
        bail!(
            "Нужен обычный токен оболочки текущего пользователя и сеанса со средним уровнем целостности, без UIAccess"
        );
    }
    Ok(())
}

fn shell_token(access: windows::Win32::Security::TOKEN_ACCESS_MASK) -> Result<OwnedHandle> {
    let pid = shell_process_id()?;
    let process = OwnedHandle(
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .with_context(|| format!("не удалось открыть процесс оболочки (PID {pid})"))?,
    );
    open_token(process.0, access)
}

/// Require the current process to belong to the same SID and interactive
/// session as the verified ordinary desktop shell, including elevated callers.
pub(crate) fn verify_current_interactive_actor() -> Result<()> {
    let shell = shell_token(TOKEN_QUERY)?;
    verify_medium_shell_token(shell.0)
}

/// Reject elevated, low-integrity, UIAccess/medium-plus and cross-user/session
/// processes before the narrow user-mode UI is initialized.
pub(crate) fn verify_current_interactive_medium() -> Result<()> {
    verify_current_interactive_actor()?;
    let current = open_token(unsafe { GetCurrentProcess() }, TOKEN_QUERY)?;
    verify_medium_shell_token(current.0)
}

/// Capture the *effective* interactive identity for registry consent. Registry
/// calls on an impersonating thread must not be authorized by its process token.
pub(crate) fn registry_actor_identity() -> Result<(String, u32, bool)> {
    use windows::Win32::Foundation::ERROR_NO_TOKEN;
    use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};
    let mut impersonation = HANDLE::default();
    match unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut impersonation) } {
        Ok(()) => {
            drop(OwnedHandle(impersonation));
            bail!("A registry write requires the process identity, not an impersonation token.");
        }
        Err(err) if err.code() == ERROR_NO_TOKEN.to_hresult() => {}
        Err(err) => return Err(err.into()),
    }
    let current = open_token(unsafe { GetCurrentProcess() }, TOKEN_QUERY)?;
    let elevated = token_u32(current.0, TokenElevation)? != 0;
    if elevated {
        verify_current_interactive_actor()?;
        if integrity_rid(current.0)? != 0x3000
            || token_u32(current.0, TokenUIAccess)? != 0
            || !crate::win::elevation::is_elevated()
        {
            bail!(
                "A machine registry write requires the interactive user's normal elevated administrator token."
            );
        }
    } else {
        verify_current_interactive_medium()?;
    }
    let data = token_data(current.0, TokenUser)?;
    let user = unsafe { &*data.as_ptr().cast::<TOKEN_USER>() };
    Ok((
        sid_string(user.User.Sid)?,
        token_u32(current.0, TokenSessionId)?,
        elevated,
    ))
}

pub fn launch(application: &std::path::Path, command_line: &str) -> Result<()> {
    launch_medium(application, command_line)
}

pub(crate) fn launch_medium(application: &std::path::Path, command_line: &str) -> Result<()> {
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
    verify_medium_shell_token(token.0)?;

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
    verify_medium_shell_token(primary.0)?;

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
        assert!(acceptable_token(true, true, false, 0x2000, false));
        assert!(!acceptable_token(false, true, false, 0x2000, false));
        assert!(!acceptable_token(true, false, false, 0x2000, false));
        assert!(!acceptable_token(true, true, true, 0x2000, false));
        assert!(!acceptable_token(true, true, false, 0x3000, false));
        assert!(!acceptable_token(true, true, false, 0x1000, false));
        assert!(!acceptable_token(true, true, false, 0x2100, false));
        assert!(!acceptable_token(true, true, false, 0x2000, true));
    }
}
