#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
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
    let args: Vec<String> = std::env::args().collect();
    let background = match args.as_slice() {
        [_, arg] if arg == core::schedule::DAILY_ARG => Some(false),
        [_, arg] if arg == core::schedule::LOGON_ARG => Some(true),
        [_, arg] if arg == core::schedule::LEGACY_ARG => return Ok(()),
        _ => None,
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
        // The context-menu entry starts a second process. Hand the file to the
        // already running instance instead of silently exiting.
        if let Some(path) = preview_reg_argument(&args)
            && let Err(err) = config::queue_preview(std::path::Path::new(&path))
        {
            win::dialog::error(
                "ChipClean",
                &format!("Не удалось передать файл открытому экземпляру ChipClean:\n{err}"),
            );
        }
        return Ok(());
    }

    if let Some(logon) = background {
        // A scheduled task never elevates and must share the GUI's instance lock.
        let settings = config::load();
        if win::elevation::is_elevated() || !background_enabled(&settings, logon) {
            return Ok(());
        }
        return run_background_cleanup(settings);
    }

    let _log_guard = init_logging()?;
    let elevated = win::elevation::is_elevated();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        elevated,
        "ChipClean starting"
    );

    if !elevated && !dev_elevation_bypass() {
        drop(instance);
        if let Err(err) = win::elevation::relaunch_elevated() {
            tracing::warn!(%err, "elevation failed");
            win::dialog::error(
                "ChipClean",
                "Для работы программы нужны права администратора.\nЗапрос UAC был отменён или завершился ошибкой.",
            );
        }
        return Ok(());
    }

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
        Box::new(|cc| Ok(Box::new(app::ChipCleanApp::new(cc)))),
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

fn preview_reg_argument(args: &[String]) -> Option<String> {
    args.iter()
        .position(|arg| arg == "--preview-reg")
        .and_then(|position| args.get(position + 1))
        .cloned()
        .filter(|path| !path.is_empty())
}

fn init_logging() -> Result<tracing_appender::non_blocking::WorkerGuard> {
    let dir = config::log_dir();
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("не удалось создать каталог логов {}", dir.display()))?;
    let appender = tracing_appender::rolling::daily(&dir, "chipclean.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);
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

/// Запускает фоновую очистку (планировщик задач) без графического интерфейса.
fn run_background_cleanup(settings: config::Settings) -> Result<()> {
    let _log_guard = init_logging()?;

    let categories: Vec<_> = core::catalog::catalog()
        .into_iter()
        .filter(|category| category.default_enabled)
        .collect();

    tracing::info!(categories = categories.len(), "background cleanup start");

    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = unbounded();
    let handle = core::cleaner::spawn(
        categories,
        settings.downloads_older_than_days,
        None,
        cancel,
        tx,
    );

    for event in rx {
        match event {
            core::cleaner::CleanEvent::Finished {
                bytes,
                files,
                errors,
                elapsed,
                cancelled,
                ..
            } => {
                tracing::info!(
                    %bytes,
                    %files,
                    milliseconds = elapsed.as_millis(),
                    %cancelled,
                    "background cleanup finished"
                );
                let summary = serde_json::json!({
                    "ts": chrono::Utc::now().to_rfc3339(),
                    "event": "background_finished",
                    "bytes": bytes,
                    "files": files,
                    "errors": errors,
                    "cancelled": cancelled,
                    "elapsed_ms": elapsed.as_millis(),
                });
                let _ =
                    core::fs_atomic::write_json_atomic(&config::background_result_path(), &summary);
                if cancelled {
                    anyhow::bail!("фоновая очистка была отменена");
                }
                break;
            }
            core::cleaner::CleanEvent::Failed(message) => {
                tracing::error!(%message, "background cleanup failed");
                let summary = serde_json::json!({
                    "ts": chrono::Utc::now().to_rfc3339(),
                    "event": "background_failed",
                    "message": message,
                });
                let _ =
                    core::fs_atomic::write_json_atomic(&config::background_result_path(), &summary);
                anyhow::bail!("фоновая очистка не удалась: {message}");
            }
            _ => {}
        }
    }

    let _ = handle.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
