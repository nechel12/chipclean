//! Launch a program with the token of the interactive shell (explorer.exe)
//! instead of the elevated ChipClean token. This is used for per-user
//! uninstallers: a value under HKCU must not be able to run code as
//! administrator just because ChipClean was elevated.

use std::ffi::c_void;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, TOKEN_ALL_ACCESS, TOKEN_ASSIGN_PRIMARY,
    TOKEN_DUPLICATE, TOKEN_QUERY, TokenPrimary,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessWithTokenW, LOGON_WITH_PROFILE, OpenProcess,
    OpenProcessToken, PROCESS_INFORMATION, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
use windows::core::{PCWSTR, PWSTR};

pub fn launch(command_line: &str) -> Result<()> {
    let pid = shell_process_id()?;
    let process = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, false, pid) }
        .or_else(|_| unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        .with_context(|| format!("не удалось открыть explorer.exe (PID {pid})"))?;

    let result = (|| {
        let mut token = HANDLE::default();
        unsafe {
            OpenProcessToken(
                process,
                TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY,
                &mut token,
            )
        }
        .context("не удалось открыть токен explorer.exe")?;

        let mut primary = HANDLE::default();
        unsafe {
            DuplicateTokenEx(
                token,
                TOKEN_ALL_ACCESS,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut primary,
            )
        }
        .context("не удалось создать primary-токен пользователя")?;

        let mut environment: *mut c_void = std::ptr::null_mut();
        let environment_ok =
            unsafe { CreateEnvironmentBlock(&mut environment, Some(primary), false) }.is_ok();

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
                primary,
                LOGON_WITH_PROFILE,
                PCWSTR::null(),
                Some(PWSTR(command.as_mut_ptr())),
                CREATE_UNICODE_ENVIRONMENT,
                environment_ok.then_some(environment as *const c_void),
                PCWSTR::null(),
                &startup,
                &mut process_info,
            )
        };

        if environment_ok && !environment.is_null() {
            let _ = unsafe { DestroyEnvironmentBlock(environment as *const c_void) };
        }

        let _ = unsafe { CloseHandle(primary) };
        let _ = unsafe { CloseHandle(token) };
        created.context("не удалось запустить программу с правами пользователя")?;

        let _ = unsafe { CloseHandle(process_info.hProcess) };
        let _ = unsafe { CloseHandle(process_info.hThread) };
        Ok(())
    })();

    let _ = unsafe { CloseHandle(process) };
    result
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

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .context("не удалось получить список процессов")?;
    let result = (|| {
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if unsafe { Process32FirstW(snapshot, &mut entry) }.is_err() {
            bail!("не удалось прочитать список процессов");
        }
        loop {
            let name = String::from_utf16_lossy(
                &entry.szExeFile[..entry
                    .szExeFile
                    .iter()
                    .position(|ch| *ch == 0)
                    .unwrap_or(entry.szExeFile.len())],
            );
            if name.eq_ignore_ascii_case("explorer.exe") {
                return Ok(entry.th32ProcessID);
            }
            if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
                break;
            }
        }
        bail!("не найден процесс explorer.exe текущего пользователя");
    })();

    let _ = unsafe { CloseHandle(snapshot) };
    result
}
