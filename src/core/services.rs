use std::{
    ffi::c_void,
    io::{ErrorKind, Read},
    mem::size_of,
    path::Path,
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use windows::{
    Win32::{
        Foundation::{ERROR_MORE_DATA, ERROR_SERVICE_DOES_NOT_EXIST},
        System::Services::{
            ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle,
            ENUM_SERVICE_STATUS_PROCESSW, ENUM_SERVICE_TYPE, EnumServicesStatusExW, OpenSCManagerW,
            OpenServiceW, QUERY_SERVICE_CONFIGW, QueryServiceConfig2W, QueryServiceConfigW,
            SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE,
            SERVICE_AUTO_START, SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
            SERVICE_DELAYED_AUTO_START_INFO, SERVICE_DEMAND_START, SERVICE_DISABLED, SERVICE_ERROR,
            SERVICE_NO_CHANGE, SERVICE_QUERY_CONFIG, SERVICE_START_TYPE, SERVICE_STATE_ALL,
            SERVICE_WIN32,
        },
    },
    core::{BOOL, HRESULT, PCWSTR, PWSTR},
};

use crate::{
    config,
    core::{fs_atomic, journal::Journal},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceEntry {
    pub name: String,
    pub title: String,
    pub command: String,
    pub status: String,
    pub start_label: String,
    pub enabled: bool,
    pub system: bool,
    pub managed: bool,
    observed: Option<ServiceConfig>,
    recovery: Option<DisabledService>,
}

impl ServiceEntry {
    pub(crate) fn can_toggle(&self) -> bool {
        let Some(config) = self.observed.as_ref() else {
            return false;
        };
        if config.binary_path.is_empty() || config.account.is_empty() {
            return false;
        }
        if self.enabled {
            self.recovery.is_none()
                && !self.managed
                && valid_restore(config.start_type, config.delayed)
        } else if self.managed {
            self.recovery
                .as_ref()
                .is_some_and(|record| record.matches_disabled(&self.name, config))
        } else {
            self.recovery.is_none() && config.start_type == SERVICE_DISABLED.0
        }
    }
    pub(crate) fn confirmation_command(&self) -> String {
        let desired = if self.enabled {
            "Отключена"
        } else if let Some(record) = &self.recovery {
            start_type_label(record.original_start_type, record.delayed)
        } else {
            "Вручную"
        };
        let account = self
            .observed
            .as_ref()
            .map(|config| config.account.as_str())
            .unwrap_or_default();
        format!(
            "{}\nУчётная запись: {}\nТип запуска: {} → {}",
            self.command, account, self.start_label, desired
        )
    }
    pub(crate) fn same_reviewed_action(&self, latest: &Self, desired: bool) -> bool {
        self.can_toggle()
            && latest.can_toggle()
            && self.name == latest.name
            && self.title == latest.title
            && self.command == latest.command
            && self.enabled == latest.enabled
            && self.managed == latest.managed
            && self.observed == latest.observed
            && self.recovery == latest.recovery
            && desired != self.enabled
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisabledService {
    pub name: String,
    pub display_name: String,
    pub binary_path: String,
    pub original_start_type: u32,
    pub delayed: bool,
    pub disabled_at: String,
    // Preserve unrecognized future payloads verbatim when saving other records.
    // Missing or uninterpretable provenance is display-only, never inferred.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<StoredOrigin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum StoredOrigin {
    Known(Box<ServiceOrigin>),
    Unrecognized(serde_json::Value),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceOrigin {
    version: u32,
    service_name: String,
    config: ServiceConfig,
}

impl DisabledService {
    fn new(name: &str, observed: &ServiceConfig, disabled_at: String) -> Self {
        Self {
            name: name.to_owned(),
            display_name: observed.display_name.clone(),
            binary_path: observed.binary_path.clone(),
            original_start_type: observed.start_type,
            delayed: observed.delayed,
            disabled_at,
            origin: Some(StoredOrigin::Known(Box::new(ServiceOrigin {
                version: 1,
                service_name: name.to_owned(),
                config: observed.clone(),
            }))),
        }
    }

    fn matches_disabled(&self, name: &str, live: &ServiceConfig) -> bool {
        let Some(StoredOrigin::Known(origin)) = &self.origin else {
            return false;
        };
        let original = &origin.config;
        if origin.version != 1
            || !self.name.eq_ignore_ascii_case(name)
            || origin.service_name != self.name
            || original.display_name != self.display_name
            || original.binary_path != self.binary_path
            || original.start_type != self.original_start_type
            || original.delayed != self.delayed
            || !valid_restore(original.start_type, original.delayed)
            || original.account.is_empty()
            || original.binary_path.is_empty()
        {
            return false;
        }
        live.start_type == SERVICE_DISABLED.0 && !live.delayed && original.same_definition(live)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DisabledServiceStore {
    entries: Vec<DisabledService>,
}

impl DisabledServiceStore {
    fn path() -> std::path::PathBuf {
        config::disabled_services_path()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceConfig {
    display_name: String,
    binary_path: String,
    start_type: u32,
    delayed: bool,
    account: String,
    service_type: u32,
    error_control: u32,
    load_group: String,
    tag_id: u32,
    dependencies: Vec<u16>,
}

impl ServiceConfig {
    // All configured fields except the two ChipClean actually changes. An added
    // service field forces an explicit decision here through exhaustive matching.
    fn same_definition(&self, other: &Self) -> bool {
        let Self {
            display_name,
            binary_path,
            account,
            service_type,
            error_control,
            load_group,
            tag_id,
            dependencies,
            start_type: _,
            delayed: _,
        } = self;
        display_name == &other.display_name
            && binary_path == &other.binary_path
            && account == &other.account
            && *service_type == other.service_type
            && *error_control == other.error_control
            && load_group == &other.load_group
            && *tag_id == other.tag_id
            && dependencies == &other.dependencies
    }
}

fn unique_recovery(store: &DisabledServiceStore, name: &str) -> Result<Option<DisabledService>> {
    let mut records = store
        .entries
        .iter()
        .filter(|record| record.name.eq_ignore_ascii_case(name));
    let entry = records.next().cloned();
    if records.next().is_some() {
        bail!("Неоднозначные записи восстановления службы");
    }
    Ok(entry)
}

fn valid_restore(start_type: u32, delayed: bool) -> bool {
    start_type == SERVICE_AUTO_START.0 || (start_type == SERVICE_DEMAND_START.0 && !delayed)
}

fn change_verified_start(
    expected: &ServiceConfig,
    start_type: u32,
    delayed: bool,
    mut query: impl FnMut() -> Result<ServiceConfig>,
    write: impl FnOnce(SERVICE_START_TYPE, bool) -> Result<()>,
) -> Result<()> {
    let disabling = start_type == SERVICE_DISABLED.0 && !delayed;
    if !(disabling || valid_restore(start_type, delayed)) {
        bail!("Недопустимый тип запуска службы");
    }
    let before = query()?;
    if before != *expected {
        bail!("Конфигурация службы изменилась; обновите список и подтвердите заново");
    }
    write(SERVICE_START_TYPE(start_type), delayed)?;
    let mut desired = expected.clone();
    desired.start_type = start_type;
    desired.delayed = delayed;
    if query()? != desired {
        bail!(
            "Изменение типа запуска не подтверждено; проверьте состояние службы. Данные восстановления сохранены."
        );
    }
    Ok(())
}

pub fn scan_services() -> Result<Vec<ServiceEntry>> {
    let scm = open_scm()?;
    let store = load_store(&DisabledServiceStore::path())?;
    let mut entries = Vec::new();
    let mut seen_names = Vec::new();

    for (name, display_name, state) in enumerate_services(&scm)? {
        let Ok(service) = open_service(&scm, &name, SERVICE_QUERY_CONFIG) else {
            continue;
        };
        let Ok(config) = query_config(service.0) else {
            continue;
        };

        let disabled = config.start_type == SERVICE_DISABLED.0;
        let known_record = store
            .entries
            .iter()
            .any(|entry| entry.name.eq_ignore_ascii_case(&name));
        let recovery = unique_recovery(&store, &name);
        let managed = disabled && known_record;
        let ambiguous = recovery.is_err();
        let recovery = recovery.ok().flatten();
        let unverified_origin = managed
            && !recovery
                .as_ref()
                .is_some_and(|r| r.matches_disabled(&name, &config));
        seen_names.push(name.clone());
        entries.push(ServiceEntry {
            title: if display_name.trim().is_empty() {
                if config.display_name.trim().is_empty() {
                    name.clone()
                } else {
                    config.display_name.clone()
                }
            } else {
                display_name
            },
            name,
            command: config.binary_path.clone(),
            status: if ambiguous {
                "Неоднозначные записи восстановления"
            } else if unverified_origin {
                crate::i18n::tr(
                    "Исходная конфигурация не подтверждена; запись только для чтения",
                    "Original configuration not verified; recovery record is read-only",
                )
            } else if known_record && !disabled {
                "Есть прежняя запись восстановления"
            } else if disabled {
                if managed {
                    "Отключена ChipClean"
                } else {
                    "Отключена вне ChipClean"
                }
            } else {
                service_state_label(state)
            }
            .to_owned(),
            start_label: start_type_label(config.start_type, config.delayed).to_owned(),
            enabled: !disabled,
            system: is_system_path(&config.binary_path),
            managed,
            observed: (!ambiguous).then_some(config),
            recovery,
        });
    }

    // Reading the service list must not delete recovery information. Missing
    // or inaccessible records remain visible but have no mutation authority.
    for disabled in &store.entries {
        if seen_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&disabled.name))
        {
            continue;
        }
        entries.push(ServiceEntry {
            title: disabled.display_name.clone(),
            name: disabled.name.clone(),
            command: disabled.binary_path.clone(),
            status: if service_definitely_missing(&scm, &disabled.name) {
                "Служба не найдена; запись восстановления сохранена"
            } else {
                "Состояние службы неизвестно; запись восстановления сохранена"
            }
            .to_owned(),
            start_label: start_type_label(disabled.original_start_type, disabled.delayed)
                .to_owned(),
            enabled: false,
            system: is_system_path(&disabled.binary_path),
            managed: true,
            observed: None,
            recovery: Some(disabled.clone()),
        });
    }

    entries.sort_by(|left, right| {
        left.system
            .cmp(&right.system)
            .then_with(|| right.enabled.cmp(&left.enabled))
            .then_with(|| left.title.to_lowercase().cmp(&right.title.to_lowercase()))
    });
    Ok(entries)
}

pub fn toggle_service(entry: &ServiceEntry, desired: bool) -> Result<String> {
    if !entry.can_toggle() || desired == entry.enabled {
        bail!("Нет подтверждённого изменения службы; обновите список");
    }
    if !desired {
        disable_service(entry)
    } else if entry.managed {
        enable_service(entry)
    } else {
        restore_manual_start(entry)
    }
}

fn expected_config(entry: &ServiceEntry) -> Result<&ServiceConfig> {
    entry
        .observed
        .as_ref()
        .context("Конфигурация службы не проверена")
}

fn disable_service(entry: &ServiceEntry) -> Result<String> {
    let expected = expected_config(entry)?;
    if !valid_restore(expected.start_type, expected.delayed) {
        bail!("Неподдерживаемый исходный тип запуска службы");
    }
    let scm = open_scm()?;
    let service = open_service(
        &scm,
        &entry.name,
        SERVICE_QUERY_CONFIG | SERVICE_CHANGE_CONFIG,
    )?;
    if query_config(service.0)? != *expected {
        bail!("Конфигурация службы изменилась; обновите список");
    }
    let store_path = DisabledServiceStore::path();
    let mut store = load_store(&store_path)?;
    if unique_recovery(&store, &entry.name)?.is_some() {
        bail!("Существует прежняя запись восстановления; операция отменена");
    }
    let disabled = DisabledService::new(&entry.name, expected, Utc::now().to_rfc3339());
    let prior = store.clone();
    store.entries.push(disabled.clone());
    persist_store(&store_path, &prior, &store)
        .context("не удалось сохранить состояние службы; служба не изменена")?;
    if unique_recovery(&load_store(&store_path)?, &entry.name)?.as_ref() != Some(&disabled) {
        bail!("Запись восстановления изменилась; служба не изменена");
    }
    change_verified_start(
        expected,
        SERVICE_DISABLED.0,
        false,
        || query_config(service.0),
        |mode, delayed| change_start_type(service.0, mode, delayed),
    )
    .context("Не удалось подтвердить отключение; запись восстановления сохранена")?;
    journal(
        json!({"ts":Utc::now().to_rfc3339(),"event":"service_startup_disabled","name":entry.name,"display":entry.title,"original_start_type":expected.start_type,"delayed":expected.delayed}),
    );
    Ok("Автозапуск службы отключён. Работающая служба не останавливается.".to_owned())
}

fn enable_service(entry: &ServiceEntry) -> Result<String> {
    let expected = expected_config(entry)?;
    let original = entry
        .recovery
        .as_ref()
        .context("Запись восстановления не подтверждена")?;
    if !original.matches_disabled(&entry.name, expected) {
        bail!("Запись восстановления не соответствует службе");
    }
    let store_path = DisabledServiceStore::path();
    let mut store = load_store(&store_path)?;
    if unique_recovery(&store, &entry.name)?.as_ref() != Some(original) {
        bail!("Запись восстановления изменилась; обновите список");
    }
    let scm = open_scm()?;
    let service = open_service(
        &scm,
        &entry.name,
        SERVICE_QUERY_CONFIG | SERVICE_CHANGE_CONFIG,
    )?;
    change_verified_start(
        expected,
        original.original_start_type,
        original.delayed,
        || query_config(service.0),
        |mode, delayed| change_start_type(service.0, mode, delayed),
    )
    .context("Восстановление не подтверждено; запись восстановления сохранена")?;
    // Do not undo a successful live change if later index persistence fails.
    // An external owner may already have changed the service again.
    let prior = store.clone();
    let position = store
        .entries
        .iter()
        .position(|record| record == original)
        .context("Запись восстановления не найдена")?;
    store.entries.remove(position);
    persist_store(&store_path,&prior,&store).context("Тип запуска восстановлен, но обновление записи восстановления не подтверждено; проверьте службу")?;
    journal(
        json!({"ts":Utc::now().to_rfc3339(),"event":"service_startup_enabled","name":original.name,"display":original.display_name}),
    );
    Ok("Автозапуск службы восстановлен.".to_owned())
}

fn restore_manual_start(entry: &ServiceEntry) -> Result<String> {
    let expected = expected_config(entry)?;
    if expected.start_type != SERVICE_DISABLED.0
        || unique_recovery(&load_store(&DisabledServiceStore::path())?, &entry.name)?.is_some()
    {
        bail!("Состояние службы или запись восстановления изменились; обновите список");
    }
    let scm = open_scm()?;
    let service = open_service(
        &scm,
        &entry.name,
        SERVICE_QUERY_CONFIG | SERVICE_CHANGE_CONFIG,
    )?;
    change_verified_start(
        expected,
        SERVICE_DEMAND_START.0,
        false,
        || query_config(service.0),
        |mode, delayed| change_start_type(service.0, mode, delayed),
    )?;
    journal(
        json!({"ts":Utc::now().to_rfc3339(),"event":"service_restored_manual","name":entry.name,"display":entry.title,"previous_start_type":expected.start_type}),
    );
    Ok("Служба переведена в ручной запуск. Автозапуск не включён.".to_owned())
}

fn open_scm() -> Result<ScmHandle> {
    let handle = unsafe {
        OpenSCManagerW(
            PCWSTR::null(),
            PCWSTR::null(),
            SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE,
        )
    }
    .context("не удалось открыть менеджер служб")?;
    Ok(ScmHandle(handle))
}

fn open_service(scm: &ScmHandle, name: &str, access: u32) -> Result<ServiceHandle> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe { OpenServiceW(scm.0, PCWSTR(wide.as_ptr()), access) }
        .with_context(|| format!("не удалось открыть службу {name}"))?;
    Ok(ServiceHandle(handle))
}

fn service_definitely_missing(scm: &ScmHandle, name: &str) -> bool {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    match unsafe { OpenServiceW(scm.0, PCWSTR(wide.as_ptr()), SERVICE_QUERY_CONFIG) } {
        Ok(handle) => {
            let _ = unsafe { CloseServiceHandle(handle) };
            false
        }
        // Only treat an explicit does-not-exist as a phantom; access errors keep
        // the entry so a protected service is not dropped by mistake.
        Err(err) => err.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult(),
    }
}

fn enumerate_services(scm: &ScmHandle) -> Result<Vec<(String, String, u32)>> {
    const BUFFER_BYTES: usize = 256 * 1024;
    let mut resume = 0_u32;
    let mut services = Vec::new();

    loop {
        let mut buffer = vec![0_u64; BUFFER_BYTES.div_ceil(8)];
        let mut needed = 0_u32;
        let mut returned = 0_u32;
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(buffer.as_mut_ptr() as *mut u8, buffer.len() * 8)
        };

        let previous_resume = resume;
        let result = unsafe {
            EnumServicesStatusExW(
                scm.0,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                Some(bytes),
                &mut needed,
                &mut returned,
                Some(&mut resume),
                PCWSTR::null(),
            )
        };

        let more = match result {
            Ok(()) => false,
            Err(err) if err.code() == HRESULT::from_win32(ERROR_MORE_DATA.0) => true,
            Err(err) => return Err(err).context("не удалось перечислить службы"),
        };
        // EnumServicesStatusEx returns real rows even when MORE_DATA advances
        // the resume handle. Never discard such a page, or exceed the API limit.
        ensure_enum_progress(more, returned, previous_resume, resume)?;

        let items = buffer.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW;
        for index in 0..returned as usize {
            let item = unsafe { &*items.add(index) };
            let name = pwstr_to_string(item.lpServiceName);
            if name.is_empty() {
                continue;
            }
            services.push((
                name,
                pwstr_to_string(item.lpDisplayName),
                item.ServiceStatusProcess.dwCurrentState.0,
            ));
        }

        if !more && resume == 0 {
            return Ok(services);
        }
    }
}

fn ensure_enum_progress(
    more: bool,
    returned: u32,
    previous_resume: u32,
    resume: u32,
) -> Result<()> {
    if more && (returned == 0 || resume == 0 || resume == previous_resume) {
        bail!("перечисление служб не продвинулось");
    }
    Ok(())
}

fn query_config(service: SC_HANDLE) -> Result<ServiceConfig> {
    let mut needed = 0_u32;
    let _ = unsafe { QueryServiceConfigW(service, None, 0, &mut needed) };
    let size = (needed as usize).max(1024);
    let mut buffer = vec![0_u64; size.div_ceil(8) + 8];
    let mut needed_again = 0_u32;
    unsafe {
        QueryServiceConfigW(
            service,
            Some(buffer.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW),
            (buffer.len() * 8) as u32,
            &mut needed_again,
        )
    }
    .context("не удалось прочитать конфигурацию службы")?;

    let config = unsafe { &*(buffer.as_ptr() as *const QUERY_SERVICE_CONFIGW) };
    let start_type = config.dwStartType.0;
    let delayed = if start_type == SERVICE_AUTO_START.0 {
        query_delayed(service)?
    } else {
        false
    };

    Ok(ServiceConfig {
        display_name: strict_pwstr(config.lpDisplayName)?,
        binary_path: strict_pwstr(config.lpBinaryPathName)?,
        start_type,
        delayed,
        account: strict_pwstr(config.lpServiceStartName)?,
        service_type: config.dwServiceType.0,
        error_control: config.dwErrorControl.0,
        load_group: strict_pwstr(config.lpLoadOrderGroup)?,
        tag_id: config.dwTagId,
        dependencies: dependency_units(config.lpDependencies, &buffer)?,
    })
}

fn dependency_units(value: PWSTR, buffer: &[u64]) -> Result<Vec<u16>> {
    if value.0.is_null() {
        return Ok(Vec::new());
    }
    let start = buffer.as_ptr() as usize;
    let end = start
        .checked_add(std::mem::size_of_val(buffer))
        .context("Некорректный буфер службы")?;
    let ptr = value.0 as usize;
    if ptr < start || ptr >= end || !ptr.is_multiple_of(2) {
        bail!("Некорректный список зависимостей службы");
    }
    // QueryServiceConfigW returns a null-terminated multi-string pointing
    // inside its caller-owned initialized buffer. Never read beyond it.
    let units = unsafe { std::slice::from_raw_parts(value.0, (end - ptr) / 2) };
    if units.first() == Some(&0) {
        return Ok(vec![0]);
    }
    let last = units
        .windows(2)
        .position(|pair| pair == [0, 0])
        .context("Некорректный список зависимостей службы")?;
    Ok(units[..last + 2].to_vec())
}

fn query_delayed(service: SC_HANDLE) -> Result<bool> {
    let mut info = SERVICE_DELAYED_AUTO_START_INFO::default();
    let mut needed = 0_u32;
    let bytes = unsafe {
        std::slice::from_raw_parts_mut(
            &mut info as *mut SERVICE_DELAYED_AUTO_START_INFO as *mut u8,
            size_of::<SERVICE_DELAYED_AUTO_START_INFO>(),
        )
    };
    unsafe {
        QueryServiceConfig2W(
            service,
            SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
            Some(bytes),
            &mut needed,
        )
    }
    .context("не удалось прочитать задержку запуска службы")?;
    Ok(info.fDelayedAutostart.as_bool())
}

fn change_start_type(
    service: SC_HANDLE,
    start_type: SERVICE_START_TYPE,
    delayed: bool,
) -> Result<()> {
    unsafe {
        ChangeServiceConfigW(
            service,
            ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
            start_type,
            SERVICE_ERROR(SERVICE_NO_CHANGE),
            PCWSTR::null(),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    }
    .context("не удалось изменить тип запуска службы")?;

    if start_type == SERVICE_AUTO_START {
        let info = SERVICE_DELAYED_AUTO_START_INFO {
            fDelayedAutostart: BOOL::from(delayed),
        };
        unsafe {
            ChangeServiceConfig2W(
                service,
                SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
                Some(&info as *const SERVICE_DELAYED_AUTO_START_INFO as *const c_void),
            )
        }
        .context("не удалось изменить задержку запуска службы")?;
    }

    Ok(())
}

fn service_state_label(state: u32) -> &'static str {
    match state {
        4 => "Работает",
        3 => "Останавливается",
        2 => "Запускается",
        7 => "Приостановлена",
        6 => "Приостанавливается",
        5 => "Продолжается",
        _ => "Остановлена",
    }
}

fn start_type_label(start_type: u32, delayed: bool) -> &'static str {
    if start_type == SERVICE_AUTO_START.0 {
        if delayed {
            "Авто (задержка)"
        } else {
            "Авто"
        }
    } else if start_type == SERVICE_DISABLED.0 {
        "Отключена"
    } else if start_type == SERVICE_DEMAND_START.0 {
        "Вручную"
    } else {
        "Неизвестный тип"
    }
}

fn is_system_path(path: &str) -> bool {
    let lower = path.trim_matches('"').to_ascii_lowercase();
    let root = std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".to_owned())
        .to_ascii_lowercase();
    lower == root || lower.starts_with(&format!("{root}\\"))
}

fn strict_pwstr(value: PWSTR) -> Result<String> {
    if value.0.is_null() {
        return Ok(String::new());
    }
    unsafe { value.to_string() }.context("Некорректная строка конфигурации службы")
}

fn pwstr_to_string(value: PWSTR) -> String {
    if value.0.is_null() {
        return String::new();
    }
    unsafe { value.to_string() }.unwrap_or_default()
}

fn load_store(path: &Path) -> Result<DisabledServiceStore> {
    let guard = match crate::core::path_guard::GuardedPath::pin(path) {
        Ok(guard) => guard,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(DisabledServiceStore::default()),
        Err(err) => return Err(err.into()),
    };
    const MAX: u64 = 16 * 1024 * 1024;
    if !guard.metadata()?.is_file() || guard.metadata()?.len() > MAX {
        bail!("Недопустимый файл восстановления служб");
    }
    let mut raw = String::new();
    guard.file().take(MAX + 1).read_to_string(&mut raw)?;
    if raw.len() as u64 > MAX {
        bail!("Файл восстановления слишком большой");
    }
    serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .with_context(|| format!("не удалось разобрать {}", path.display()))
}

fn save_store(path: &Path, store: &DisabledServiceStore) -> Result<()> {
    let raw = serde_json::to_vec_pretty(store)?;
    if raw.len() > 16 * 1024 * 1024 {
        bail!("Файл восстановления слишком большой");
    }
    fs_atomic::write_bytes_atomic(path, &raw)
}

fn persist_store(
    path: &Path,
    before: &DisabledServiceStore,
    after: &DisabledServiceStore,
) -> Result<()> {
    // External edits are not atomic with SCM or filesystem writes; never
    // knowingly replace a changed recovery index with an older snapshot.
    if load_store(path)? != *before {
        bail!("Хранилище восстановления служб изменилось; обновите список");
    }
    save_store(path, after)
}

struct ScmHandle(SC_HANDLE);

impl Drop for ScmHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

struct ServiceHandle(SC_HANDLE);

impl Drop for ServiceHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

fn journal(event: serde_json::Value) {
    match Journal::open() {
        Ok(mut journal) => {
            if let Err(err) = journal.record(event) {
                tracing::warn!(%err, "failed to write service journal event");
            } else {
                let _ = journal.flush();
            }
        }
        Err(err) => tracing::warn!(%err, "failed to open operations journal"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Services::{SERVICE_RUNNING, SERVICE_STOPPED};

    #[test]
    fn store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disabled-services.json");
        let mut store = DisabledServiceStore::default();
        store.entries.push(DisabledService {
            name: "TestService".to_owned(),
            display_name: "Test Service".to_owned(),
            binary_path: r"C:\Test\test.exe".to_owned(),
            original_start_type: SERVICE_AUTO_START.0,
            delayed: false,
            disabled_at: Utc::now().to_rfc3339(),
            origin: None,
        });
        save_store(&path, &store).unwrap();
        let loaded = load_store(&path).unwrap();
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].name, "TestService");
    }

    #[test]
    fn only_a_matching_complete_service_origin_can_restore() {
        let before = ServiceConfig {
            display_name: "Example".into(),
            binary_path: r"C:\App\service.exe".into(),
            start_type: SERVICE_AUTO_START.0,
            delayed: true,
            account: "NT SERVICE\\Example".into(),
            service_type: 16,
            error_control: 1,
            load_group: "Group A".into(),
            tag_id: 3,
            dependencies: vec![65, 0, 0],
        };
        let record = DisabledService::new("Example", &before, "test".into());
        let mut disabled = before.clone();
        disabled.start_type = SERVICE_DISABLED.0;
        disabled.delayed = false;
        assert!(record.matches_disabled("Example", &disabled));
        assert!(!record.matches_disabled("Elsewhere", &disabled));
        for change in [
            (|c: &mut ServiceConfig| c.account.push('x')) as fn(&mut ServiceConfig),
            |c| c.binary_path.push('x'),
            |c| c.display_name.push('x'),
            |c| c.service_type += 1,
            |c| c.error_control += 1,
            |c| c.load_group.clear(),
            |c| c.tag_id += 1,
            |c| c.dependencies.clear(),
            |c| c.delayed = true,
            |c| c.start_type = SERVICE_DEMAND_START.0,
        ] {
            let mut other = disabled.clone();
            change(&mut other);
            assert!(!record.matches_disabled("Example", &other));
        }
        let mut inconsistent = record.clone();
        inconsistent.delayed = false;
        assert!(!inconsistent.matches_disabled("Example", &disabled));
        let mut legacy = serde_json::to_value(&record).unwrap();
        legacy.as_object_mut().unwrap().remove("origin");
        let retained: DisabledService = serde_json::from_value(legacy.clone()).unwrap();
        assert!(!retained.matches_disabled("Example", &disabled));
        assert_eq!(serde_json::to_value(retained).unwrap(), legacy);
        let mut future = record;
        future.origin = Some(StoredOrigin::Unrecognized(
            serde_json::json!({"version": 29, "unknown": [3, 5]}),
        ));
        assert!(!future.matches_disabled("Example", &disabled));
        let round: DisabledService =
            serde_json::from_value(serde_json::to_value(&future).unwrap()).unwrap();
        assert_eq!(future, round);
    }
    #[test]
    fn labels_are_human_readable() {
        assert_eq!(start_type_label(SERVICE_AUTO_START.0, false), "Авто");
        assert_eq!(
            start_type_label(SERVICE_AUTO_START.0, true),
            "Авто (задержка)"
        );
        assert_eq!(start_type_label(SERVICE_DISABLED.0, false), "Отключена");
        assert_eq!(start_type_label(3, false), "Вручную");
        assert_eq!(service_state_label(SERVICE_RUNNING.0), "Работает");
        assert_eq!(service_state_label(SERVICE_STOPPED.0), "Остановлена");
    }

    #[test]
    fn enumeration_requires_progress_without_rejecting_partial_pages() {
        assert!(ensure_enum_progress(true, 12, 0, 12).is_ok());
        assert!(ensure_enum_progress(true, 7, 12, 19).is_ok());
        assert!(ensure_enum_progress(false, 0, 19, 0).is_ok());
        assert!(ensure_enum_progress(true, 0, 12, 12).is_err());
        assert!(ensure_enum_progress(true, 12, 7, 7).is_err());
    }

    #[test]
    fn system_paths_are_detected() {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
        assert!(is_system_path(&format!(r"{root}\System32\svchost.exe")));
        assert!(!is_system_path(r"C:\Program Files\Vendor\service.exe"));
    }
    #[test]
    fn service_restore_requires_valid_mode_and_verified_postcondition() {
        use std::{
            cell::{Cell, RefCell},
            collections::VecDeque,
        };
        let original = ServiceConfig {
            display_name: "Fixture".into(),
            binary_path: r"C:\Fixture\service.exe".into(),
            start_type: SERVICE_DISABLED.0,
            delayed: false,
            account: "FixtureAccount".into(),
            service_type: 16,
            error_control: 1,
            load_group: String::new(),
            tag_id: 0,
            dependencies: vec![0],
        };
        assert!(!valid_restore(SERVICE_DISABLED.0, false));
        assert!(!valid_restore(SERVICE_NO_CHANGE, false));
        assert!(!valid_restore(SERVICE_DEMAND_START.0, true));
        assert!(valid_restore(SERVICE_AUTO_START.0, true));
        let calls = Cell::new(0);
        assert!(
            change_verified_start(
                &original,
                SERVICE_NO_CHANGE,
                false,
                || Ok(original.clone()),
                |_, _| {
                    calls.set(calls.get() + 1);
                    Ok(())
                }
            )
            .is_err()
        );
        assert_eq!(calls.get(), 0);
        let mut changed = original.clone();
        changed.binary_path = "other.exe".into();
        assert!(
            change_verified_start(
                &original,
                SERVICE_DEMAND_START.0,
                false,
                || Ok(changed.clone()),
                |_, _| {
                    calls.set(calls.get() + 1);
                    Ok(())
                }
            )
            .is_err()
        );
        assert_eq!(calls.get(), 0);
        assert!(
            change_verified_start(
                &original,
                SERVICE_DEMAND_START.0,
                false,
                || Ok(original.clone()),
                |_, _| {
                    calls.set(calls.get() + 1);
                    Ok(())
                }
            )
            .is_err()
        );
        assert_eq!(calls.get(), 1);
        let mut desired = original.clone();
        desired.start_type = SERVICE_DEMAND_START.0;
        let reads = RefCell::new(VecDeque::from([original.clone(), desired]));
        assert!(
            change_verified_start(
                &original,
                SERVICE_DEMAND_START.0,
                false,
                || Ok(reads.borrow_mut().pop_front().unwrap()),
                |mode, delayed| {
                    assert_eq!(mode, SERVICE_DEMAND_START);
                    assert!(!delayed);
                    Ok(())
                }
            )
            .is_ok()
        );
        let mut partial = original.clone();
        partial.start_type = SERVICE_AUTO_START.0;
        partial.delayed = false;
        let reads = RefCell::new(VecDeque::from([original.clone(), partial]));
        assert!(
            change_verified_start(
                &original,
                SERVICE_AUTO_START.0,
                true,
                || Ok(reads.borrow_mut().pop_front().unwrap()),
                |_, _| Ok(())
            )
            .is_err()
        );
    }
    #[test]
    fn stale_service_recovery_index_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service-recovery.json");
        let before = DisabledServiceStore::default();
        let mut external = before.clone();
        external.entries.push(DisabledService {
            name: "Other".into(),
            display_name: "Other".into(),
            binary_path: "fixture.exe".into(),
            original_start_type: SERVICE_AUTO_START.0,
            delayed: false,
            disabled_at: "fixture".into(),
            origin: None,
        });
        save_store(&path, &external).unwrap();
        assert!(persist_store(&path, &before, &before).is_err());
        assert_eq!(load_store(&path).unwrap(), external);
    }
}
