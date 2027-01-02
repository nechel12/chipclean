#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cli;
mod close_guard;
mod config;
mod core;
mod i18n;
mod theme;
mod ui;
mod win;

use anyhow::{Context, Result};
use crossbeam_channel::unbounded;
use single_instance::SingleInstance;
use std::sync::{Arc, atomic::AtomicBool};
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let mode = match cli::parse(&args) {
        Ok(mode) => mode,
        Err(err) => {
            win::dialog::error(
                "ChipClean",
                &format!("Некорректные параметры запуска.\n{err:#}"),
            );
            return Err(err);
        }
    };
    let (background, preview) = match mode {
        cli::Mode::Gui(preview) => (None, preview),
        cli::Mode::Background { logon } => (Some(logon), None),
        cli::Mode::OldTask => return Ok(()),
    };

    let instance = match SingleInstance::new("ru.chipclean.single-instance") {
        Ok(instance) => instance,
        Err(err) => {
            if background.is_some() {
                return Err(err).context("не удалось получить блокировку фоновой очистки");
            }
            win::dialog::error(
                "ChipClean",
                &format!("Не удалось инициализировать проверку единственного экземпляра:\n{err}"),
            );
            return Ok(());
        }
    };

    if !instance.is_single() {
        if background.is_some() {
            return Ok(());
        }
        // No legacy disk spool: the user may open the file manually in the editor.
        if preview.is_some() {
            win::dialog::error(
                "ChipClean",
                "Передача файла открытому окну временно отключена. Откройте .reg вручную в редакторе реестра.\nForwarding to an open window is temporarily disabled. Open the .reg manually in the registry editor.",
            );
        }
        return Ok(());
    }

    // Keep local singleton semantics for forwarding same-session UI requests,
    // and separately block conflicting system operations across Windows logon
    // sessions. Unable to open the global mutex means no mutations.
    let machine_instance = match SingleInstance::new(r"Global\ru.chipclean.system-operations") {
        Ok(instance) => instance,
        Err(err) if background.is_some() => {
            return Err(err).context("не удалось получить глобальную блокировку очистки");
        }
        Err(err) => {
            win::dialog::error(
                "ChipClean",
                &format!("Не удалось получить глобальную блокировку:\n{err}"),
            );
            return Ok(());
        }
    };
    if !machine_instance.is_single() {
        if background.is_none() {
            win::dialog::error(
                "ChipClean",
                "ChipClean уже работает в другом сеансе. Закройте другой экземпляр.",
            );
        }
        return Ok(());
    }

    // A manually supplied task flag is not evidence that the caller has the
    // scheduler's ordinary token. Check it before opening any settings or log.
    let verified_actor = if background.is_some() {
        win::unelevated::verify_current_interactive_medium()
    } else {
        win::unelevated::verify_current_interactive_actor()
    };
    if let Err(err) = verified_actor {
        if background.is_some() {
            return Err(err).context(
                "Не удалось подтвердить интерактивного пользователя; очистка не запущена",
            );
        }
        win::dialog::error(
            "ChipClean",
            &format!(
                "Не удалось подтвердить текущего пользователя Windows. Данные профиля не изменены.\n{err:#}"
            ),
        );
        return Err(err);
    }

    if let Some(logon) = background {
        // The ordinary interactive actor was verified above. Pin both
        // application roots before reading settings or opening logs.
        config::initialize_paths().context(
            "Фоновая очистка не запущена: каталоги данных недоступны или перенаправлены",
        )?;
        let settings = config::load_checked()?;
        if !background_enabled(&settings, logon) {
            return Ok(());
        }
        return run_background_cleanup(settings);
    }

    let elevated = win::elevation::is_elevated();
    if !elevated && !dev_elevation_bypass() {
        drop(machine_instance);
        drop(instance);
        if let Err(err) = win::elevation::relaunch_elevated(preview.as_deref()) {
            tracing::warn!(%err, "elevation failed");
            win::dialog::error(
                "ChipClean",
                "Для работы программы нужны права администратора.\nЗапрос UAC был отменён или завершился ошибкой.",
            );
        }
        return Ok(());
    }

    // A normal UAC relaunch must happen before any profile/log operation.
    // The chosen process verifies the same interactive actor (including SID
    // and session) before resolving or creating the trusted app directories.
    let (settings, _log_guard) = match checked_gui_startup() {
        Ok(startup) => startup,
        Err(err) => {
            win::dialog::error(
                "ChipClean",
                &format!(
                    "Не удалось подтвердить пользователя или открыть настройки ChipClean. Существующие данные не изменены. Проверьте обычные папки AppData текущего пользователя. Если settings.json повреждён, сначала сохраните его копию и исправьте или переместите файл вручную.\nCould not verify the current user or read ChipClean settings. Existing data was preserved. Check the current user's standard AppData folders. If settings.json is corrupt, back it up before repairing or moving it manually.\n{err:#}"
                ),
            );
            return Err(err);
        }
    };
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        elevated,
        "ChipClean starting"
    );

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ChipClean")
            .with_app_id("ru.chipclean.app")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([1000.0, 660.0]),
        ..Default::default()
    };

    let result = eframe::run_native(
        "ChipClean",
        options,
        Box::new(move |cc| {
            let mut app = app::ChipCleanApp::new(cc, settings);
            if let Some(path) = preview {
                app.preview_registry_file(path);
            }
            Ok(Box::new(app))
        }),
    );

    if let Err(err) = result {
        tracing::error!(%err, "eframe failed");
        win::dialog::error(
            "ChipClean",
            &format!("Не удалось запустить интерфейс:\n{err}"),
        );
    }

    Ok(())
}

fn dev_elevation_bypass() -> bool {
    cfg!(debug_assertions) && std::env::var_os("CHIPCLEAN_SKIP_ELEVATION").is_some()
}

fn checked_gui_startup() -> Result<(
    config::Settings,
    tracing_appender::non_blocking::WorkerGuard,
)> {
    config::initialize_paths()?;
    let settings = config::load_checked()?;
    let log = init_logging()?;
    Ok((settings, log))
}

fn init_logging() -> Result<tracing_appender::non_blocking::WorkerGuard> {
    let file =
        config::new_session_log().context("Не удалось создать журнал диагностики ChipClean")?;
    let (writer, guard) = tracing_appender::non_blocking(file);
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("chipclean=info,warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_ansi(false)
        .with_target(false)
        .init();
    Ok(guard)
}

fn background_enabled(settings: &config::Settings, logon: bool) -> bool {
    if logon {
        settings.startup_check_enabled
    } else {
        settings.background_cleanup_enabled
    }
}

// Use only reviewed, disposable user-profile targets. New categories and
// unexpected paths are excluded even if a future catalog marks them Safe.
fn background_categories() -> Vec<core::model::CleanupCategory> {
    use crate::core::model::{CategoryId, PathSource, Risk, ScanTarget};
    let allowed_subpaths = |id| -> &'static [&'static str] {
        match id {
            CategoryId::EdgeCache => &[
                r"Microsoft\Edge\User Data\*\Cache\Cache_Data",
                r"Microsoft\Edge\User Data\*\Code Cache",
                r"Microsoft\Edge\User Data\*\GPUCache",
            ],
            CategoryId::ChromeCache => &[
                r"Google\Chrome\User Data\*\Cache\Cache_Data",
                r"Google\Chrome\User Data\*\Code Cache",
                r"Google\Chrome\User Data\*\GPUCache",
            ],
            CategoryId::FirefoxCache => &[
                r"Mozilla\Firefox\Profiles\*\cache2",
                r"Mozilla\Firefox\Profiles\*\startupCache",
                r"Mozilla\Firefox\Profiles\*\shader-cache",
            ],
            CategoryId::NvidiaDx => &[r"NVIDIA\DXCache"],
            CategoryId::NvidiaGl => &[r"NVIDIA\GLCache"],
            CategoryId::DirectXShader => &["D3DSCache", r"Microsoft\DirectX Shader Cache"],
            _ => &[],
        }
    };
    core::catalog::catalog()
        .into_iter()
        .filter(|category| {
            category.default_enabled
                && category.risk == Risk::Safe
                && !category.requires_admin
                && !category.extra_confirmation
                && !category.max_only
        })
        .filter_map(|mut category| {
            if category.id == CategoryId::TempUser {
                category.targets = category
                    .targets
                    .into_iter()
                    .filter_map(|target| match target {
                        ScanTarget::Path {
                            source: PathSource::UserTemp,
                            min_age_days,
                            max_depth,
                        } => Some(ScanTarget::Path {
                            source: PathSource::Env {
                                var: "LOCALAPPDATA",
                                sub: "Temp",
                            },
                            min_age_days: min_age_days.max(7),
                            max_depth,
                        }),
                        _ => None,
                    })
                    .collect();
            } else {
                let allowed = allowed_subpaths(category.id);
                category.targets.retain(|target| {
                    matches!(target,
                    ScanTarget::Path { source: PathSource::Env { var: "LOCALAPPDATA", sub }, .. }
                    if allowed.contains(sub))
                });
            }
            // The same minimum applies to every scheduled cache, not just Temp.
            for target in &mut category.targets {
                if let ScanTarget::Path { min_age_days, .. } = target {
                    *min_age_days = (*min_age_days).max(7);
                }
            }
            (!category.targets.is_empty()).then_some(category)
        })
        .collect()
}

struct BackgroundOutcome {
    summary: serde_json::Value,
    error: Option<String>,
}

fn failed_background(message: String) -> BackgroundOutcome {
    BackgroundOutcome {
        summary: serde_json::json!({ "ts": chrono::Utc::now().to_rfc3339(), "event": "background_failed", "message": message }),
        error: Some(message),
    }
}

fn background_outcome(
    events: impl IntoIterator<Item = core::cleaner::CleanEvent>,
) -> BackgroundOutcome {
    for event in events {
        match event {
            core::cleaner::CleanEvent::Finished {
                bytes,
                files,
                errors,
                elapsed,
                cancelled,
                ..
            } => {
                let (event, error) = if cancelled {
                    (
                        "background_cancelled",
                        Some("Фоновая очистка была отменена".to_owned()),
                    )
                } else if errors > 0 {
                    (
                        "background_partial",
                        Some(format!(
                            "Фоновая очистка завершилась частично: ошибок {errors}"
                        )),
                    )
                } else {
                    ("background_finished", None)
                };
                return BackgroundOutcome {
                    summary: serde_json::json!({
                        "ts": chrono::Utc::now().to_rfc3339(), "event": event,
                        "bytes": bytes, "files": files, "errors": errors,
                        "cancelled": cancelled, "elapsed_ms": elapsed.as_millis(),
                    }),
                    error,
                };
            }
            core::cleaner::CleanEvent::Failed(message) => return failed_background(message),
            _ => {}
        }
    }
    failed_background("Поток очистки завершился без итогового события".to_owned())
}

/// Запускает фоновую очистку (планировщик задач) без графического интерфейса.
fn run_background_cleanup(settings: config::Settings) -> Result<()> {
    let _log_guard = init_logging()?;

    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = unbounded();
    let handle = core::cleaner::spawn(settings.downloads_older_than_days, None, cancel, tx);

    let mut outcome = background_outcome(rx);
    if handle.join().is_err() {
        outcome = failed_background("Поток фоновой очистки аварийно завершился".to_owned());
    }
    core::fs_atomic::write_json_atomic(&config::background_result_path(), &outcome.summary)
        .context("не удалось записать итог фоновой очистки")?;
    if let Some(message) = outcome.error {
        tracing::error!(%message, "background cleanup not confirmed");
        anyhow::bail!("{message}");
    }
    tracing::info!("background cleanup finished");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn background_policy_only_allows_reviewed_local_cache_targets() {
        use crate::core::model::{CategoryId, PathSource, Risk, ScanTarget};
        let categories = background_categories();
        let ids: Vec<_> = categories.iter().map(|category| category.id).collect();
        assert_eq!(
            ids,
            vec![
                CategoryId::TempUser,
                CategoryId::EdgeCache,
                CategoryId::ChromeCache,
                CategoryId::FirefoxCache,
                CategoryId::NvidiaDx,
                CategoryId::NvidiaGl,
                CategoryId::DirectXShader
            ]
        );
        for category in categories {
            assert_eq!(category.risk, Risk::Safe);
            assert!(!category.requires_admin && !category.extra_confirmation && !category.max_only);
            for target in category.targets {
                assert!(
                    matches!(target, ScanTarget::Path { source: PathSource::Env { var: "LOCALAPPDATA", sub }, min_age_days, .. }
                    if min_age_days >= 7 && !sub.contains("CacheStorage"))
                );
            }
        }
    }

    #[test]
    fn background_worker_needs_a_successful_terminal_event() {
        use crate::core::cleaner::CleanEvent;
        assert!(
            background_outcome([CleanEvent::Started {
                total_categories: 1
            }])
            .error
            .is_some()
        );
        assert_eq!(
            background_outcome([CleanEvent::Failed("test".into())]).summary["event"],
            "background_failed"
        );
        let done = |errors, cancelled| CleanEvent::Finished {
            bytes: 42,
            files: 1,
            errors,
            elapsed: std::time::Duration::ZERO,
            cancelled,
        };
        assert_eq!(
            background_outcome([done(1, false)]).summary["event"],
            "background_partial"
        );
        assert!(background_outcome([done(1, false)]).error.is_some());
        assert!(background_outcome([done(0, true)]).error.is_some());
        assert!(background_outcome([done(0, false)]).error.is_none());
    }

    #[test]
    fn scheduled_triggers_require_independent_consent() {
        let mut settings = config::Settings::default();
        assert!(!background_enabled(&settings, false));
        assert!(!background_enabled(&settings, true));
        settings.background_cleanup_enabled = true;
        assert!(background_enabled(&settings, false));
        assert!(!background_enabled(&settings, true));
        settings.background_cleanup_enabled = false;
        settings.startup_check_enabled = true;
        assert!(!background_enabled(&settings, false));
        assert!(background_enabled(&settings, true));
    }
}
