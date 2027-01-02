use std::{cell::Cell, mem::ManuallyDrop};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde_json::json;
use windows::{
    Win32::{
        Foundation::{VARIANT_FALSE, VARIANT_TRUE},
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
            TaskScheduler::{
                IExecAction, IRegisteredTask, ITaskFolder, ITaskService, TASK_ACTION_EXEC,
                TASK_ACTION_TYPE, TASK_ENUM_HIDDEN, TASK_RUNLEVEL_TYPE, TASK_STATE,
                TASK_STATE_DISABLED, TASK_STATE_QUEUED, TASK_STATE_READY, TASK_STATE_RUNNING,
                TaskScheduler,
            },
            Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4},
        },
    },
    core::{BSTR, Interface},
};

use crate::core::{hash, journal::Journal};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEntry {
    pub title: String,
    pub path: String,
    pub command: String,
    pub status: String,
    pub enabled: bool,
    pub system: bool,
    pub(crate) definition: Option<hash::Sha256Digest>,
}

impl TaskEntry {
    pub fn can_toggle(&self) -> bool {
        self.definition.is_some() && !self.command.is_empty()
    }
    pub(crate) fn same_reviewed_action(&self, latest: &Self, desired: bool) -> bool {
        self.can_toggle()
            && latest.can_toggle()
            && self.path == latest.path
            && self.title == latest.title
            && self.command == latest.command
            && self.definition == latest.definition
            && self.enabled == latest.enabled
            && desired != self.enabled
            && self.system == latest.system
    }
}

thread_local! {
    static COM_INIT: Cell<bool> = const { Cell::new(false) };
}

pub fn scan_tasks() -> Result<Vec<TaskEntry>> {
    init_com();
    let service = connect()?;
    let root = unsafe { service.GetFolder(&BSTR::from("\\")) }
        .context("не удалось открыть корневую папку планировщика")?;
    let mut entries = Vec::new();
    collect_folder(&root, &mut entries, 0);
    entries.sort_by(|left, right| {
        left.system
            .cmp(&right.system)
            .then_with(|| right.enabled.cmp(&left.enabled))
            .then_with(|| left.title.to_lowercase().cmp(&right.title.to_lowercase()))
    });
    Ok(entries)
}

pub fn set_task_enabled(expected: &TaskEntry, enabled: bool) -> Result<String> {
    if !expected.can_toggle() || expected.path.trim().is_empty() || expected.enabled == enabled {
        bail!("Нет подтверждённого изменения задачи; обновите список");
    }
    init_com();
    let service = connect()?;
    let root = unsafe { service.GetFolder(&BSTR::from("\\")) }
        .context("не удалось открыть корневую папку планировщика")?;
    let task = unsafe { root.GetTask(&BSTR::from(&expected.path)) }
        .with_context(|| format!("не удалось открыть задачу {}", expected.path))?;
    let latest = verified_task(&task)?;
    if !expected.same_reviewed_action(&latest, enabled) {
        bail!("Задача, её действие или состояние изменились; обновите список и подтвердите заново");
    }
    // Task Scheduler does not expose a compare-and-set API. We verify the
    // exact definition immediately before setting only the requested flag.
    unsafe { task.SetEnabled(if enabled { VARIANT_TRUE } else { VARIANT_FALSE }) }
        .with_context(|| format!("не удалось изменить состояние задачи {}", expected.path))?;
    let current = unsafe { task.Enabled() }
        .context("Не удалось подтвердить состояние задачи после изменения")?
        .0
        != 0;
    if current != enabled {
        bail!("Изменение состояния задачи не подтверждено; обновите список");
    }
    journal(
        json!({"ts":Utc::now().to_rfc3339(),"event":if enabled {"task_enabled"} else {"task_disabled"},"path":expected.path}),
    );
    Ok(if enabled {
        "Задача включена.".to_owned()
    } else {
        "Задача отключена. Уже запущенный экземпляр не останавливается.".to_owned()
    })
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

fn init_com() {
    COM_INIT.with(|initialized| {
        if !initialized.get() {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            initialized.set(true);
        }
    });
}

fn collect_folder(folder: &ITaskFolder, entries: &mut Vec<TaskEntry>, depth: u32) {
    if depth > 8 {
        return;
    }

    if let Ok(tasks) = unsafe { folder.GetTasks(TASK_ENUM_HIDDEN.0) } {
        let count = unsafe { tasks.Count() }.unwrap_or(0);
        // Task Scheduler collections are 1-based; index 0 is invalid.
        for index in 1..=count {
            let Ok(task) = (unsafe { tasks.get_Item(&index_variant(index)) }) else {
                continue;
            };
            match verified_task(&task) {
                Ok(entry) => entries.push(entry),
                Err(err) => {
                    // A failed definition/action read is never an editable row.
                    let path = unsafe { task.Path() }
                        .map(|v| v.to_string())
                        .unwrap_or_default();
                    if path.is_empty() {
                        continue;
                    }
                    let name = unsafe { task.Name() }
                        .map(|v| v.to_string())
                        .unwrap_or_default();
                    let enabled = unsafe { task.Enabled() }.map(|v| v.0 != 0).unwrap_or(false);
                    entries.push(TaskEntry {
                        title: task_title(&path, &name),
                        system: is_windows_task(&path),
                        path,
                        command: String::new(),
                        status: format!("Только просмотр: {err}"),
                        enabled,
                        definition: None,
                    });
                }
            }
        }
    }

    if let Ok(folders) = unsafe { folder.GetFolders(0) } {
        let count = unsafe { folders.Count() }.unwrap_or(0);
        for index in 1..=count {
            let Ok(child) = (unsafe { folders.get_Item(&index_variant(index)) }) else {
                continue;
            };
            collect_folder(&child, entries, depth + 1);
        }
    }
}

fn task_definition(task: &IRegisteredTask) -> Result<BSTR> {
    let xml = unsafe { task.Xml() }.context("Не удалось прочитать определение задачи")?;
    if xml.is_empty() || xml.len() > 512 * 1024 {
        bail!("Недопустимый размер определения задачи");
    }
    Ok(xml)
}

fn verified_task(task: &IRegisteredTask) -> Result<TaskEntry> {
    let first = task_definition(task)?;
    let path = String::try_from(unsafe { task.Path() }?)?;
    if path.is_empty() {
        bail!("Не указан путь задачи");
    }
    let name = String::try_from(unsafe { task.Name() }?)?;
    let enabled = unsafe { task.Enabled() }?.0 != 0;
    let command = task_command(task)?;
    if task_definition(task)? != first || (unsafe { task.Enabled() }?.0 != 0) != enabled {
        bail!("Определение задачи изменилось при чтении");
    }
    let bytes: Vec<u8> = first.iter().flat_map(|word| word.to_le_bytes()).collect();
    let status = unsafe { task.State() }
        .map(task_state_label)
        .unwrap_or("Неизвестно");
    Ok(TaskEntry {
        title: task_title(&path, &name),
        system: is_windows_task(&path),
        path,
        command,
        status: status.to_owned(),
        enabled,
        definition: Some(hash::sha256_bytes(&bytes)),
    })
}

/// Editing is limited to tasks for which all of the single executable action
/// and principal can be shown; complex or unreadable definitions are read-only.
fn task_command(task: &IRegisteredTask) -> Result<String> {
    let definition = unsafe { task.Definition() }?;
    let actions = unsafe { definition.Actions() }?;
    let mut count = 0;
    unsafe { actions.Count(&mut count) }?;
    if count != 1 {
        bail!("Неподдерживаемое число действий задачи");
    }
    let action = unsafe { actions.get_Item(1) }?;
    let mut action_type = TASK_ACTION_TYPE::default();
    unsafe { action.Type(&mut action_type) }?;
    if action_type != TASK_ACTION_EXEC {
        bail!("Неподдерживаемый тип действия задачи");
    }
    let exec = action.cast::<IExecAction>()?;
    let mut path = BSTR::new();
    let mut arguments = BSTR::new();
    let mut working_dir = BSTR::new();
    unsafe { exec.Path(&mut path) }?;
    unsafe { exec.Arguments(&mut arguments) }?;
    unsafe { exec.WorkingDirectory(&mut working_dir) }?;
    let path = String::try_from(path)?;
    let arguments = String::try_from(arguments)?;
    let working_dir = String::try_from(working_dir)?;
    if path.trim().is_empty()
        || path.contains('\0')
        || arguments.contains('\0')
        || working_dir.contains('\0')
    {
        bail!("Неподдерживаемый формат действия задачи");
    }
    let principal = unsafe { definition.Principal() }?;
    let mut user = BSTR::new();
    let mut group = BSTR::new();
    let mut level = TASK_RUNLEVEL_TYPE::default();
    unsafe { principal.UserId(&mut user) }?;
    unsafe { principal.GroupId(&mut group) }?;
    unsafe { principal.RunLevel(&mut level) }?;
    let user = String::try_from(user)?;
    let group = String::try_from(group)?;
    if user.is_empty() && group.is_empty() {
        bail!("Не удалось подтвердить учётную запись задачи");
    }
    if !matches!(level.0, 0 | 1) {
        bail!("Неизвестный уровень запуска задачи");
    }
    Ok(format!(
        "{} {}\nРабочий каталог: {}\nПользователь: {} | Группа: {} | Уровень: {}",
        crate::win::quote_arg(&path),
        arguments,
        working_dir,
        user,
        group,
        if level.0 == 1 {
            "Наивысший"
        } else {
            "Обычный"
        }
    ))
}

fn task_state_label(state: TASK_STATE) -> &'static str {
    if state == TASK_STATE_DISABLED {
        "Отключена"
    } else if state == TASK_STATE_QUEUED {
        "В очереди"
    } else if state == TASK_STATE_READY {
        "Готова"
    } else if state == TASK_STATE_RUNNING {
        "Выполняется"
    } else {
        "Неизвестно"
    }
}

fn task_title(path: &str, name: &str) -> String {
    if !name.trim().is_empty() {
        return name.to_owned();
    }
    path.rsplit('\\')
        .find(|part| !part.is_empty())
        .unwrap_or(path)
        .to_owned()
}

fn is_windows_task(path: &str) -> bool {
    path.to_ascii_lowercase().starts_with("\\microsoft\\")
}

fn index_variant(index: i32) -> VARIANT {
    let value = VARIANT_0_0 {
        vt: VT_I4,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: VARIANT_0_0_0 { lVal: index },
    };

    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(value),
        },
    }
}

fn journal(event: serde_json::Value) {
    match Journal::open() {
        Ok(mut journal) => {
            if let Err(err) = journal.record(event) {
                tracing::warn!(%err, "failed to write task journal event");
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

    #[test]
    fn detects_windows_tasks() {
        assert!(is_windows_task(
            r"\Microsoft\Windows\Defrag\ScheduledDefrag"
        ));
        assert!(!is_windows_task(r"\MyVendor\Updater"));
    }

    #[test]
    fn falls_back_to_path_title() {
        assert_eq!(task_title(r"\MyVendor\Updater", ""), "Updater");
        assert_eq!(
            task_title(r"\MyVendor\Updater", "Vendor Update"),
            "Vendor Update"
        );
    }
    #[test]
    fn task_confirmation_rejects_replaced_definition_and_reversed_direction() {
        let entry = TaskEntry {
            title: "Fixture".into(),
            path: r"\Fixture".into(),
            command: "fixture.exe /once".into(),
            status: "Ready".into(),
            enabled: true,
            system: false,
            definition: Some([1; 32]),
        };
        let mut current = entry.clone();
        assert!(entry.same_reviewed_action(&current, false));
        assert!(!entry.same_reviewed_action(&current, true));
        current.definition = Some([2; 32]);
        assert!(!entry.same_reviewed_action(&current, false));
        current = entry.clone();
        current.command = "fixture.exe /other".into();
        assert!(!entry.same_reviewed_action(&current, false));
        current = entry.clone();
        current.definition = None;
        assert!(!entry.same_reviewed_action(&current, false));
        current = entry.clone();
        current.enabled = false;
        assert!(!entry.same_reviewed_action(&current, false));
    }
}
