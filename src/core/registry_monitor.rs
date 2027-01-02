use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

use anyhow::Result;
use crossbeam_channel::{Receiver, TryRecvError, unbounded};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Registry::{
    HKEY, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, RegNotifyChangeKeyValue,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::PCWSTR;

use super::registry_editor::{self, EditorHive};

#[derive(Debug)]
pub enum MonitorEvent {
    Changed,
    Failed(String),
}

pub struct RegistryMonitor {
    rx: Receiver<MonitorEvent>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

#[derive(Debug, PartialEq, Eq)]
enum RegisteredWait {
    Changed,
    Cancelled,
    Failed,
}

fn await_registered_event(
    stop: &AtomicBool,
    mut wait: impl FnMut() -> WAIT_EVENT,
) -> RegisteredWait {
    loop {
        if stop.load(Ordering::Relaxed) {
            return RegisteredWait::Cancelled;
        }
        match wait() {
            WAIT_OBJECT_0 => return RegisteredWait::Changed,
            WAIT_TIMEOUT => {}
            _ => return RegisteredWait::Failed,
        }
    }
}

impl RegistryMonitor {
    pub fn spawn(hive: EditorHive, path: &str) -> Result<Self> {
        let key = registry_editor::open_key(hive, path)?;
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let (tx, rx) = unbounded();
        let handle = thread::Builder::new()
            .name("chipclean-registry-monitor".to_owned())
            .spawn(move || {
                let event = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
                    Ok(event) => event,
                    Err(err) => {
                        let _ = tx.send(MonitorEvent::Failed(format!(
                            "не удалось создать событие монитора: {err}"
                        )));
                        return;
                    }
                };
                while !worker_stop.load(Ordering::Relaxed) {
                    let result = unsafe {
                        RegNotifyChangeKeyValue(
                            HKEY(key.as_raw()),
                            true,
                            REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
                            Some(event),
                            true,
                        )
                    };
                    if result != ERROR_SUCCESS {
                        let _ = tx.send(MonitorEvent::Failed(format!(
                            "RegNotifyChangeKeyValue: {}",
                            result.0
                        )));
                        break;
                    }
                    match await_registered_event(&worker_stop, || unsafe {
                        WaitForSingleObject(event, 500)
                    }) {
                        RegisteredWait::Changed => {
                            if tx.send(MonitorEvent::Changed).is_err() {
                                break;
                            }
                        }
                        RegisteredWait::Cancelled => break,
                        RegisteredWait::Failed => {
                            let _ = tx.send(MonitorEvent::Failed(
                                "WaitForSingleObject failed".to_owned(),
                            ));
                            break;
                        }
                    }
                }
                // Closing the registry key cancels outstanding registration
                // before closing the event handle.
                drop(key);
                let _ = unsafe { CloseHandle(event) };
            })?;

        Ok(Self {
            rx,
            stop,
            handle: Some(handle),
        })
    }

    pub fn try_recv(&self) -> Result<MonitorEvent, TryRecvError> {
        self.rx.try_recv()
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub fn stop(&mut self) {
        self.request_stop();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RegistryMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::registry_test_guard;
    use windows_registry::CURRENT_USER;

    #[test]
    fn timeout_waits_on_the_same_registration() {
        let stop = AtomicBool::new(false);
        let mut waits = 0;
        let result = await_registered_event(&stop, || {
            waits += 1;
            if waits == 6 {
                WAIT_OBJECT_0
            } else {
                WAIT_TIMEOUT
            }
        });
        assert_eq!(result, RegisteredWait::Changed);
        assert_eq!(waits, 6);
    }

    #[test]
    fn reports_registry_changes() {
        let _guard = registry_test_guard();
        let unique = format!(
            "ChipCleanMonitor-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        );
        let path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&path).unwrap();
        key.set_string("Value", "before").unwrap();
        drop(key);

        let mut monitor = RegistryMonitor::spawn(EditorHive::Hkcu, &path).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let key = CURRENT_USER.options().read().write().open(&path).unwrap();
        key.set_string("Value", "after").unwrap();
        drop(key);

        let mut changed = false;
        for _ in 0..50 {
            match monitor.try_recv() {
                Ok(MonitorEvent::Changed) => {
                    changed = true;
                    break;
                }
                Ok(MonitorEvent::Failed(err)) => panic!("monitor failed: {err}"),
                Err(TryRecvError::Empty) => {
                    std::thread::sleep(std::time::Duration::from_millis(100))
                }
                Err(TryRecvError::Disconnected) => break,
            }
        }
        monitor.stop();
        assert!(changed, "monitor did not report a registry change");
        let _ = CURRENT_USER.remove_tree(&path);
    }
}
