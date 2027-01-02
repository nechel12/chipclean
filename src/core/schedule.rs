//! Фоновая очистка по расписанию через Планировщик заданий Windows.
//!
//! Задачи регистрируются через COM (ITaskService) — без обращения к внешней
//! утилите `schtasks.exe`. Регистрируются две задачи:
//!
//! * `ChipClean Background Cleanup` — ежедневно в заданное время;
//! * `ChipClean Startup Check` — при входе в систему.
//!
//! Задачи выполняются без повышения прав, с отдельными аргументами для каждого триггера.

use anyhow::{Context, Result, bail};
use windows::{
    Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, VARIANT_BOOL},
    Win32::Security::OWNER_SECURITY_INFORMATION,
    Win32::System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        TaskScheduler::{
            IDailyTrigger, IExecAction, ILogonTrigger, IRegisteredTask, ITaskDefinition,
            ITaskFolder, ITaskService, TASK_ACTION_EXEC, TASK_ACTION_TYPE, TASK_CREATE,
            TASK_LOGON_INTERACTIVE_TOKEN, TASK_LOGON_TYPE, TASK_RUNLEVEL_HIGHEST,
            TASK_RUNLEVEL_LUA, TASK_RUNLEVEL_TYPE, TASK_TRIGGER_DAILY, TASK_TRIGGER_LOGON,
            TASK_TRIGGER_TYPE2, TaskScheduler,
        },
        Variant::VARIANT,
    },
    core::{BSTR, Interface},
};

pub const TASK_NAME: &str = "ChipClean Background Cleanup";
pub const TASK_STARTUP_NAME: &str = "ChipClean Startup Check";

// A worker owns one balanced initialization; an unavailable apartment
// never becomes a successful task status.
struct ComGuard;
impl ComGuard {
    fn new() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn connect() -> Result<ITaskService> {
    let service: ITaskService =
        unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) }
            .context("не удалось создать Task Scheduler COM-объект")?;
    let empty = VARIANT::default();
    unsafe { service.Connect(&empty, &empty, &empty, &empty) }
        .context("не удалось подключиться к планировщику задач")?;
    Ok(service)
}

fn root_folder(service: &ITaskService) -> Result<ITaskFolder> {
    unsafe { service.GetFolder(&BSTR::from("\\")) }.context("не удалось открыть корневую папку")
}

pub const DAILY_ARG: &str = "--scheduled-daily-cleanup";
pub const LOGON_ARG: &str = "--scheduled-logon-cleanup";
pub const LEGACY_ARG: &str = "--background-cleanup";
const TASK_SOURCE: &str = "ru.chipclean.schedule/v2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScheduledKind {
    Daily,
    Logon,
}
impl ScheduledKind {
    fn from_name(name: &str) -> Result<Self> {
        match name {
            TASK_NAME => Ok(Self::Daily),
            TASK_STARTUP_NAME => Ok(Self::Logon),
            _ => bail!("неизвестное имя задачи"),
        }
    }
    fn argument(self) -> &'static str {
        match self {
            Self::Daily => DAILY_ARG,
            Self::Logon => LOGON_ARG,
        }
    }
    fn trigger(self) -> TASK_TRIGGER_TYPE2 {
        match self {
            Self::Daily => TASK_TRIGGER_DAILY,
            Self::Logon => TASK_TRIGGER_LOGON,
        }
    }
}

fn current_executable() -> Result<String> {
    std::env::current_exe()?
        .to_str()
        .map(str::to_owned)
        .context("недопустимый путь к ChipClean")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TaskStatus {
    pub(crate) enabled: bool,
    pub(crate) legacy: bool,
    pub(crate) daily_time: Option<(u32, u32)>,
}
impl TaskStatus {
    pub(crate) fn expected(&self, daily_time: Option<(u32, u32)>) -> bool {
        self.enabled && !self.legacy && self.daily_time == daily_time
    }
}

fn local_hour_minute(boundary: &str, today: chrono::NaiveDate) -> Option<(u32, u32)> {
    use chrono::Timelike;
    let parsed = chrono::NaiveDateTime::parse_from_str(boundary, "%Y-%m-%dT%H:%M:%S").ok()?;
    if parsed.date() > today
        || parsed.second() != 0
        || parsed.nanosecond() != 0
        || boundary != parsed.format("%Y-%m-%dT%H:%M:%S").to_string()
    {
        return None;
    }
    Some((parsed.hour(), parsed.minute()))
}

fn no_delay(value: &BSTR) -> bool {
    matches!(
        value.to_string().as_str(),
        "" | "PT0S" | "PT0M" | "PT0H" | "PT0H0M0S" | "P0D" | "P0DT0H0M0S"
    )
}

// Pure definition contract; authorization of the Windows principal and owner
// is verified separately. A same-name foreign task must never be replaced.
struct TaskDefinitionIdentity<'a> {
    source: &'a str,
    path: &'a str,
    arguments: &'a str,
    working_directory: &'a str,
    trigger: TASK_TRIGGER_TYPE2,
    daily_interval: Option<i16>,
    action_count: i32,
    trigger_count: i32,
    interactive: bool,
    same_principal: bool,
    same_owner: bool,
    author_matches: bool,
    trigger_principal_matches: bool,
    level: TASK_RUNLEVEL_TYPE,
}

fn recognized_definition(
    spec: &TaskDefinitionIdentity<'_>,
    kind: ScheduledKind,
    path: &str,
) -> Option<bool> {
    if spec.path != path
        || spec.trigger != kind.trigger()
        || !spec.same_principal
        || !spec.same_owner
        || !spec.author_matches
        || !spec.trigger_principal_matches
        || !spec.interactive
        || spec.action_count != 1
        || spec.trigger_count != 1
        || (kind == ScheduledKind::Daily && spec.daily_interval != Some(1))
    {
        return None;
    }
    if spec.source.is_empty()
        && spec.level == TASK_RUNLEVEL_HIGHEST
        && spec.arguments == LEGACY_ARG
        && spec.working_directory.is_empty()
    {
        return Some(true);
    }
    if spec.source == TASK_SOURCE
        && spec.level == TASK_RUNLEVEL_LUA
        && spec.arguments == kind.argument()
        && spec.working_directory.is_empty()
    {
        return Some(false);
    }
    None
}

fn validate_task(task: &IRegisteredTask, name: &str) -> Result<TaskStatus> {
    let identity = crate::win::unelevated::CurrentTaskUser::read()?;
    let kind = ScheduledKind::from_name(name)?;
    let definition = unsafe { task.Definition()? };
    let principal = unsafe { definition.Principal()? };
    let registration = unsafe { definition.RegistrationInfo()? };
    let actions = unsafe { definition.Actions()? };
    let triggers = unsafe { definition.Triggers()? };
    let mut action_count = 0;
    let mut trigger_count = 0;
    unsafe {
        actions.Count(&mut action_count)?;
        triggers.Count(&mut trigger_count)?;
    }
    if action_count != 1 || trigger_count != 1 {
        bail!(
            "Задача {name} не распознана как созданная ChipClean; проверьте её в Планировщике заданий."
        );
    }
    let action = unsafe { actions.get_Item(1)? };
    let mut action_type = TASK_ACTION_TYPE::default();
    unsafe { action.Type(&mut action_type)? };
    if action_type != TASK_ACTION_EXEC {
        bail!("Задача {name} не распознана; действие не изменено.");
    }
    let exec = action.cast::<IExecAction>()?;
    let trigger = unsafe { triggers.get_Item(1)? };
    let mut trigger_type = TASK_TRIGGER_TYPE2::default();
    let mut trigger_enabled = VARIANT_BOOL::default();
    unsafe {
        trigger.Type(&mut trigger_type)?;
        trigger.Enabled(&mut trigger_enabled)?;
    }
    let mut daily_interval = None;
    let mut daily_time = None;
    let mut logon_user = BSTR::new();
    let mut end_boundary = BSTR::new();
    let repetition = unsafe { trigger.Repetition()? };
    let mut repeat_interval = BSTR::new();
    let mut repeat_duration = BSTR::new();
    unsafe {
        trigger.EndBoundary(&mut end_boundary)?;
        repetition.Interval(&mut repeat_interval)?;
        repetition.Duration(&mut repeat_duration)?;
    }
    if !end_boundary.is_empty() || !no_delay(&repeat_interval) || !no_delay(&repeat_duration) {
        bail!("Задача {name}: ограничение или повторение триггера не подтверждено");
    }
    if trigger_type == TASK_TRIGGER_DAILY {
        let daily = trigger.cast::<IDailyTrigger>()?;
        let mut days = 0;
        let mut start = BSTR::new();
        let mut delay = BSTR::new();
        unsafe {
            daily.DaysInterval(&mut days)?;
            trigger.StartBoundary(&mut start)?;
            daily.RandomDelay(&mut delay)?;
        }
        daily_interval = Some(days);
        daily_time = Some(
            local_hour_minute(&start.to_string(), chrono::Local::now().date_naive())
                .context("Unsupported daily time")?,
        );
        if !no_delay(&delay) {
            bail!("Unsupported daily delay");
        }
    } else if trigger_type == TASK_TRIGGER_LOGON {
        let logon = trigger.cast::<ILogonTrigger>()?;
        let mut start = BSTR::new();
        let mut delay = BSTR::new();
        unsafe {
            logon.UserId(&mut logon_user)?;
            logon.Delay(&mut delay)?;
            trigger.StartBoundary(&mut start)?;
        }
        if !start.is_empty() || !no_delay(&delay) {
            bail!("Unsupported logon start boundary or delay");
        }
    }
    let (mut path, mut arguments, mut working_directory, mut source, mut author, mut user) = (
        BSTR::new(),
        BSTR::new(),
        BSTR::new(),
        BSTR::new(),
        BSTR::new(),
        BSTR::new(),
    );
    let mut level = TASK_RUNLEVEL_TYPE::default();
    let mut logon_type = TASK_LOGON_TYPE::default();
    unsafe {
        exec.Path(&mut path)?;
        exec.Arguments(&mut arguments)?;
        exec.WorkingDirectory(&mut working_directory)?;
        registration.Source(&mut source)?;
        registration.Author(&mut author)?;
        principal.UserId(&mut user)?;
        principal.RunLevel(&mut level)?;
        principal.LogonType(&mut logon_type)?;
    }
    let source = source.to_string();
    let author = author.to_string();
    let logon_user = logon_user.to_string();
    let owner = unsafe { task.GetSecurityDescriptor(OWNER_SECURITY_INFORMATION.0 as i32)? };
    let spec = TaskDefinitionIdentity {
        source: &source,
        path: &path.to_string(),
        arguments: &arguments.to_string(),
        working_directory: &working_directory.to_string(),
        trigger: trigger_type,
        daily_interval,
        action_count,
        trigger_count,
        interactive: logon_type == TASK_LOGON_INTERACTIVE_TOKEN,
        same_principal: identity.matches(&user.to_string()),
        same_owner: identity.owns_descriptor(&owner.to_string())?,
        author_matches: identity.matches(&author) || (source.is_empty() && author.is_empty()),
        trigger_principal_matches: kind != ScheduledKind::Logon
            || identity.matches(&logon_user)
            || (source.is_empty() && logon_user.is_empty()),
        level,
    };
    let legacy = recognized_definition(&spec, kind, &current_executable()?).with_context(
        || format!("Задача {name} не совпадает с текущей установкой ChipClean; проверьте владельца и действие в Планировщике заданий.")
    )?;
    let enabled = unsafe { task.Enabled()? }.0 != 0 && trigger_enabled.0 != 0;
    Ok(TaskStatus {
        enabled,
        legacy,
        daily_time,
    })
}

fn task_missing(code: i32) -> bool {
    code == ERROR_FILE_NOT_FOUND.to_hresult().0 || code == ERROR_PATH_NOT_FOUND.to_hresult().0
}

fn find_task(folder: &ITaskFolder, name: &str) -> Result<Option<IRegisteredTask>> {
    match unsafe { folder.GetTask(&BSTR::from(name)) } {
        Ok(task) => Ok(Some(task)),
        Err(err) if task_missing(err.code().0) => Ok(None),
        Err(err) => Err(err).with_context(|| format!("не удалось проверить задачу {name}")),
    }
}

/// None means explicitly not found; anything unknown is an error.
pub(crate) fn task_status(name: &str) -> Result<Option<TaskStatus>> {
    let _com = ComGuard::new()?;
    let service = connect()?;
    let folder = root_folder(&service)?;
    find_task(&folder, name)?
        .map(|task| validate_task(&task, name))
        .transpose()
}

/// Создаёт или обновляет ежедневную задачу очистки.
fn register(hour: u32, minute: u32, guard: &impl Fn() -> Result<()>) -> Result<()> {
    let _com = ComGuard::new()?;
    let service = connect()?;
    let folder = root_folder(&service)?;
    let definition = new_definition(&service)?;

    let triggers =
        unsafe { definition.Triggers() }.context("не удалось получить коллекцию триггеров")?;
    let trigger = unsafe { triggers.Create(TASK_TRIGGER_DAILY) }
        .context("не удалось создать ежедневный триггер")?;
    let daily: IDailyTrigger = trigger.cast().context("неверный тип триггера")?;

    if hour > 23 || minute > 59 {
        bail!("Invalid daily time");
    }
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let boundary = format!("{date}T{hour:02}:{minute:02}:00");
    unsafe { daily.SetStartBoundary(&BSTR::from(boundary)) }
        .context("не удалось задать время запуска")?;
    unsafe { daily.SetDaysInterval(1) }.context("не удалось задать интервал")?;

    set_action(&definition, DAILY_ARG)?;
    set_principal(&definition)?;

    register_definition(&folder, TASK_NAME, &definition, Some((hour, minute)), guard)
}

/// Регистрирует задачу проверки при входе в систему.
fn register_startup_check(guard: &impl Fn() -> Result<()>) -> Result<()> {
    let _com = ComGuard::new()?;
    let service = connect()?;
    let folder = root_folder(&service)?;
    let definition = new_definition(&service)?;

    let triggers =
        unsafe { definition.Triggers() }.context("не удалось получить коллекцию триггеров")?;
    let logon: ILogonTrigger = unsafe { triggers.Create(TASK_TRIGGER_LOGON) }
        .context("не удалось создать триггер входа")?
        .cast()
        .context("неверный тип триггера")?;
    let identity = crate::win::unelevated::CurrentTaskUser::read()?;
    unsafe { logon.SetUserId(&BSTR::from(identity.sid.as_str())) }
        .context("не удалось задать владельца триггера")?;

    set_action(&definition, LOGON_ARG)?;
    set_principal(&definition)?;

    register_definition(&folder, TASK_STARTUP_NAME, &definition, None, guard)
}

fn new_definition(service: &ITaskService) -> Result<ITaskDefinition> {
    unsafe { service.NewTask(0) }.context("не удалось создать определение задачи")
}

fn set_action(definition: &ITaskDefinition, arguments: &str) -> Result<()> {
    let actions =
        unsafe { definition.Actions() }.context("не удалось получить коллекцию действий")?;
    let action =
        unsafe { actions.Create(TASK_ACTION_EXEC) }.context("не удалось создать действие")?;
    let exec: IExecAction = action.cast().context("неверный тип действия")?;

    let exe = current_executable()?;
    unsafe { exec.SetPath(&BSTR::from(exe.as_str())) }
        .context("не удалось задать путь к исполняемому файлу")?;
    unsafe { exec.SetArguments(&BSTR::from(arguments)) }.context("не удалось задать аргументы")?;
    Ok(())
}

fn set_principal(definition: &ITaskDefinition) -> Result<()> {
    let principal =
        unsafe { definition.Principal() }.context("не удалось получить учётную запись задачи")?;
    let identity = crate::win::unelevated::CurrentTaskUser::read()?;
    let registration = unsafe { definition.RegistrationInfo()? };
    unsafe {
        principal.SetUserId(&BSTR::from(identity.sid.as_str()))?;
        registration.SetSource(&BSTR::from(TASK_SOURCE))?;
        registration.SetAuthor(&BSTR::from(identity.sid.as_str()))?;
    }
    unsafe { principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN) }
        .context("не удалось задать тип входа")?;
    unsafe { principal.SetRunLevel(TASK_RUNLEVEL_LUA) }
        .context("не удалось задать уровень прав")?;
    Ok(())
}

fn checked_mutation<T>(
    guard: &impl Fn() -> Result<()>,
    mutation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    guard()?;
    mutation()
}

fn replace_registration<T>(
    delete: impl FnOnce() -> Result<()>,
    guard: &impl Fn() -> Result<()>,
    create: impl FnOnce() -> Result<T>,
) -> Result<T> {
    delete()?;
    checked_mutation(guard, create)
}

fn register_definition(
    folder: &ITaskFolder,
    name: &str,
    definition: &ITaskDefinition,
    expected_time: Option<(u32, u32)>,
    guard: &impl Fn() -> Result<()>,
) -> Result<()> {
    // Creation (not upsert) prevents replacing a conflicting registration
    // appearing after the check. The guard is checked again after the old
    // registration's deletion and just before the second external mutation.
    let empty = VARIANT::default();
    let registered = replace_registration(
        || delete_owned_task(folder, name, guard),
        guard,
        || {
            unsafe {
                folder.RegisterTaskDefinition(
                    &BSTR::from(name),
                    definition,
                    TASK_CREATE.0,
                    &empty,
                    &empty,
                    TASK_LOGON_INTERACTIVE_TOKEN,
                    &empty,
                )
            }
            .with_context(|| format!("не удалось зарегистрировать задачу {name}"))
        },
    )?;
    let status = validate_task(&registered, name)?;
    let fresh = find_task(folder, name)?.context("Registered task missing on readback")?;
    if !status.expected(expected_time) || !validate_task(&fresh, name)?.expected(expected_time) {
        bail!("Новая задача {name} не подтверждена как активная в указанное время.");
    }
    Ok(())
}

/// Удаляет задачу очистки.
fn unregister(guard: &impl Fn() -> Result<()>) -> Result<()> {
    delete_task(TASK_NAME, guard)
}

/// Удаляет задачу проверки при входе.
fn unregister_startup_check(guard: &impl Fn() -> Result<()>) -> Result<()> {
    delete_task(TASK_STARTUP_NAME, guard)
}

fn delete_task(name: &str, guard: &impl Fn() -> Result<()>) -> Result<()> {
    let _com = ComGuard::new()?;
    let service = connect()?;
    let folder = root_folder(&service)?;
    delete_owned_task(&folder, name, guard)
}

fn delete_owned_task(
    folder: &ITaskFolder,
    name: &str,
    guard: &impl Fn() -> Result<()>,
) -> Result<()> {
    let Some(task) = find_task(folder, name)? else {
        return Ok(());
    };
    validate_task(&task, name)?;
    // A definition read or owner check may block; revalidate actual
    // accepted policy and actor immediately before the external deletion.
    checked_mutation(guard, || {
        match unsafe { folder.DeleteTask(&BSTR::from(name), 0) } {
            Ok(()) => Ok(()),
            Err(err) if task_missing(err.code().0) => Ok(()),
            Err(err) => Err(err).with_context(|| format!("не удалось удалить задачу {name}")),
        }
    })?;
    if find_task(folder, name)?.is_some() {
        bail!("Задача {name} всё ещё зарегистрирована; отключение не подтверждено.");
    }
    Ok(())
}

/// Синхронизирует задачу очистки с настройками.
pub(crate) fn apply_enabled(
    enabled: bool,
    hour: u32,
    minute: u32,
    guard: &impl Fn() -> Result<()>,
) -> Result<()> {
    if enabled {
        register(hour, minute, guard)
    } else {
        unregister(guard)
    }
}

/// Синхронизирует задачу проверки при входе с настройками.
pub(crate) fn apply_startup_check_enabled(
    enabled: bool,
    guard: &impl Fn() -> Result<()>,
) -> Result<()> {
    if enabled {
        register_startup_check(guard)
    } else {
        unregister_startup_check(guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_not_found_can_count_as_missing_task() {
        assert!(task_missing(ERROR_FILE_NOT_FOUND.to_hresult().0));
        assert!(task_missing(ERROR_PATH_NOT_FOUND.to_hresult().0));
        assert!(!task_missing(
            windows::Win32::Foundation::ERROR_ACCESS_DENIED
                .to_hresult()
                .0
        ));
    }

    #[test]
    fn exact_task_identity_is_required() {
        let mut spec = TaskDefinitionIdentity {
            source: "",
            path: r"C:\ChipClean\chipclean.exe",
            arguments: LEGACY_ARG,
            working_directory: "",
            trigger: TASK_TRIGGER_DAILY,
            daily_interval: Some(1),
            action_count: 1,
            trigger_count: 1,
            interactive: true,
            same_principal: true,
            same_owner: true,
            author_matches: true,
            trigger_principal_matches: true,
            level: TASK_RUNLEVEL_HIGHEST,
        };
        let path = spec.path;
        assert_eq!(
            recognized_definition(&spec, ScheduledKind::Daily, path),
            Some(true)
        );
        spec.same_owner = false;
        assert_eq!(
            recognized_definition(&spec, ScheduledKind::Daily, path),
            None
        );
        spec.same_owner = true;
        spec.same_principal = false;
        assert_eq!(
            recognized_definition(&spec, ScheduledKind::Daily, path),
            None
        );
        spec.same_principal = true;
        spec.arguments = "--other";
        assert_eq!(
            recognized_definition(&spec, ScheduledKind::Daily, path),
            None
        );
        spec.arguments = LEGACY_ARG;
        assert_eq!(
            recognized_definition(&spec, ScheduledKind::Logon, path),
            None
        );
        spec.source = TASK_SOURCE;
        spec.level = TASK_RUNLEVEL_LUA;
        spec.arguments = DAILY_ARG;
        assert_eq!(
            recognized_definition(&spec, ScheduledKind::Daily, path),
            Some(false)
        );
        spec.trigger_count = 2;
        assert_eq!(
            recognized_definition(&spec, ScheduledKind::Daily, path),
            None
        );
    }

    #[test]
    fn only_a_local_exact_daily_time_is_recognized() {
        let today = chrono::NaiveDate::from_ymd_opt(2027, 1, 2).unwrap();
        assert_eq!(
            local_hour_minute("2027-01-02T03:45:00", today),
            Some((3, 45))
        );
        for unexpected in [
            "",
            "2027-01-03T03:45:00",
            "2027-01-02T03:45:05",
            "2027-01-02T03:45:00Z",
            "2027-01-02T03:45:00+03:00",
            "2027-01-02T24:45:00",
            "2027-02-31T03:45:00",
        ] {
            assert!(local_hour_minute(unexpected, today).is_none());
        }
        assert_eq!(
            local_hour_minute("2026-12-01T03:45:00", today),
            Some((3, 45))
        );
        let status = TaskStatus {
            enabled: true,
            legacy: false,
            daily_time: Some((3, 45)),
        };
        assert!(status.expected(Some((3, 45))));
        assert!(!status.expected(Some((4, 45))));
        assert!(
            !TaskStatus {
                legacy: true,
                ..status
            }
            .expected(Some((3, 45)))
        );
        assert!(
            !TaskStatus {
                enabled: false,
                ..status
            }
            .expected(Some((3, 45)))
        );
    }
    #[test]
    fn policy_changed_after_delete_prevents_actual_replacement_creation() {
        use std::cell::Cell;
        let off = Cell::new(true);
        let deletes = Cell::new(0);
        let creates = Cell::new(0);
        let guard = || {
            if off.get() {
                Ok(())
            } else {
                anyhow::bail!("fixture: policy changed")
            }
        };
        let delete = || {
            checked_mutation(&guard, || {
                deletes.set(deletes.get() + 1);
                off.set(false);
                Ok(())
            })
        };
        let create = || {
            creates.set(creates.get() + 1);
            Ok(())
        };
        assert!(replace_registration(delete, &guard, create).is_err());
        assert_eq!((deletes.get(), creates.get()), (1, 0));
        assert!(
            checked_mutation(&guard, || {
                deletes.set(2);
                Ok(())
            })
            .is_err()
        );
        assert_eq!(deletes.get(), 1);
    }
    #[test]
    fn task_names_are_stable() {
        assert_eq!(TASK_NAME, "ChipClean Background Cleanup");
        assert_eq!(TASK_STARTUP_NAME, "ChipClean Startup Check");
    }
}
