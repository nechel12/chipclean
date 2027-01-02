use std::{
    ffi::OsStr,
    io::{self, Read},
    sync::Arc,
};

use egui::{Align2, CornerRadius, FontFamily, FontId, Frame, Margin, RichText, Stroke, Ui, Vec2};
use egui_phosphor::regular as ph;
use serde::Deserialize;

use crate::{
    app::Page,
    core::{
        privacy_state::PrivacyState,
        source_list::SourceList,
        startup_state::{StartupState, StartupTab},
        state::CleanupState,
        tweaks_state::TweaksState,
    },
    i18n::tr,
    theme::*,
    ui::{common, format, widgets},
};

const MAX_BACKGROUND_BYTES: u64 = 128 * 1024;
const MAX_BACKGROUND_MESSAGE_CHARS: usize = 2_048;

#[derive(Debug, Deserialize)]
struct LastBackground {
    ts: String,
    #[serde(flatten)]
    result: BackgroundResult,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "event")]
enum BackgroundResult {
    #[serde(rename = "background_finished")]
    Finished {
        #[serde(flatten)]
        counts: BackgroundCounts,
    },
    #[serde(rename = "background_partial")]
    Partial {
        #[serde(flatten)]
        counts: BackgroundCounts,
    },
    #[serde(rename = "background_cancelled")]
    Cancelled {
        #[serde(flatten)]
        counts: BackgroundCounts,
    },
    #[serde(rename = "background_failed")]
    Failed { message: String },
}

#[derive(Debug, Deserialize)]
struct BackgroundCounts {
    bytes: u64,
    files: u64,
    errors: u64,
    cancelled: bool,
    elapsed_ms: u64,
}

#[derive(Debug)]
enum BackgroundRead {
    Present(LastBackground),
    Missing,
    Unavailable,
    Invalid,
}

fn load_last_background() -> BackgroundRead {
    match crate::config::verified_log_dir(false) {
        Ok(Some(parent)) => read_last_background(&parent, OsStr::new("last-background.json")),
        Ok(None) | Err(_) => BackgroundRead::Unavailable,
    }
}

fn read_last_background(
    parent: &crate::core::path_guard::GuardedPath,
    name: &OsStr,
) -> BackgroundRead {
    let file = match parent.pin_child(name) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return BackgroundRead::Missing,
        Err(_) => return BackgroundRead::Unavailable,
    };
    match file.metadata() {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_BACKGROUND_BYTES => (),
        Ok(_) => return BackgroundRead::Invalid,
        Err(_) => return BackgroundRead::Unavailable,
    }
    let mut raw = Vec::new();
    if file
        .file()
        .try_clone()
        .and_then(|f| f.take(MAX_BACKGROUND_BYTES + 1).read_to_end(&mut raw))
        .is_err()
    {
        return BackgroundRead::Unavailable;
    }
    parse_background(&raw)
}

fn parse_background(raw: &[u8]) -> BackgroundRead {
    if raw.len() as u64 > MAX_BACKGROUND_BYTES {
        return BackgroundRead::Invalid;
    }
    let Ok(mut summary) = serde_json::from_slice::<LastBackground>(raw) else {
        return BackgroundRead::Invalid;
    };
    if chrono::DateTime::parse_from_rfc3339(&summary.ts).is_err() {
        return BackgroundRead::Invalid;
    }
    let valid = match &mut summary.result {
        BackgroundResult::Finished { counts } => !counts.cancelled && counts.errors == 0,
        BackgroundResult::Partial { counts } => !counts.cancelled && counts.errors > 0,
        BackgroundResult::Cancelled { counts } => counts.cancelled,
        BackgroundResult::Failed { message } => {
            if message.is_empty() {
                return BackgroundRead::Invalid;
            }
            if let Some((end, _)) = message.char_indices().nth(MAX_BACKGROUND_MESSAGE_CHARS) {
                message.truncate(end);
                message.push('…');
            }
            true
        }
    };
    if valid {
        BackgroundRead::Present(summary)
    } else {
        BackgroundRead::Invalid
    }
}

/// The common instance lock excludes normal background cleanup while this
/// window is alive. Read once per UI session, never reopen from each frame.
fn cached_background(ctx: &egui::Context) -> Arc<BackgroundRead> {
    let id = egui::Id::new("last-background-summary");
    if let Some(cached) = ctx.data(|data| data.get_temp::<Arc<BackgroundRead>>(id)) {
        return cached;
    }
    let result = Arc::new(load_last_background());
    ctx.data_mut(|data| data.insert_temp(id, Arc::clone(&result)));
    result
}

fn show_background(ui: &mut Ui) {
    match cached_background(ui.ctx()).as_ref() {
        BackgroundRead::Present(summary) => background_summary_card(ui, summary),
        BackgroundRead::Missing => {
            ui.label(tr(
                "Нет сохранённого итога фоновой очистки",
                "No saved background cleanup result",
            ));
        }
        BackgroundRead::Unavailable => {
            ui.colored_label(
                ERROR_TEXT,
                tr(
                    "Итог фоновой очистки недоступен",
                    "Background cleanup result is unavailable",
                ),
            );
        }
        BackgroundRead::Invalid => {
            ui.colored_label(
                ERROR_TEXT,
                tr(
                    "Сохранённый итог фоновой очистки повреждён или слишком велик",
                    "Saved background cleanup result is invalid or too large",
                ),
            );
        }
    }
}

fn background_summary_card(ui: &mut Ui, summary: &LastBackground) {
    Frame::new()
        .fill(ACCENT_SOFT)
        .stroke(Stroke::new(1.0, ACCENT))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(ph::CLOCK)
                        .font(FontId::new(17.0, FontFamily::Proportional))
                        .color(ACCENT),
                );
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    let (headline, counts) = match &summary.result {
                        BackgroundResult::Failed { .. } => (
                            tr(
                                "Последняя фоновая очистка не удалась",
                                "Last background cleanup failed",
                            ),
                            None,
                        ),
                        BackgroundResult::Cancelled { counts } => (
                            tr(
                                "Последняя фоновая очистка была отменена",
                                "Last background cleanup cancelled",
                            ),
                            Some(counts),
                        ),
                        BackgroundResult::Partial { counts } => (
                            tr(
                                "Последняя фоновая очистка завершилась частично",
                                "Last background cleanup partially completed",
                            ),
                            Some(counts),
                        ),
                        BackgroundResult::Finished { counts } => (
                            tr("Последняя фоновая очистка", "Last background cleanup"),
                            Some(counts),
                        ),
                    };
                    ui.label(
                        RichText::new(headline)
                            .font(font_semibold(12.5))
                            .color(TEXT),
                    );
                    let detail = match &summary.result {
                        BackgroundResult::Failed { message } => message.clone(),
                        _ => {
                            let counts = counts.expect("counts on non-failed result");
                            crate::trf!(
                                "Удалено {} · {} · ошибок: {} · {} · {}",
                                "Removed {} · {} · errors: {} · {} · {}",
                                format::bytes(counts.bytes),
                                format::files(counts.files),
                                counts.errors,
                                format::elapsed(std::time::Duration::from_millis(
                                    counts.elapsed_ms
                                )),
                                summary.ts.replace('T', " ").trim_end_matches('Z'),
                            )
                        }
                    };
                    ui.label(RichText::new(detail).font(font(9.5)).color(TEXT_MUTED));
                });
            });
        });
}

pub fn show(
    ui: &mut Ui,
    cleanup: &mut CleanupState,
    privacy: &mut PrivacyState,
    startup: &mut StartupState,
    tweaks: &mut TweaksState,
    downloads_days: u32,
    page: &mut Page,
) {
    common::page_header(ui, Page::Express);

    let busy = cleanup.is_scanning()
        || cleanup.is_cleaning()
        || privacy.is_scanning()
        || privacy.is_cleaning()
        || startup.has_active_jobs()
        || startup.pending.is_some()
        || tweaks.busy;
    let pending = tweaks.pending_count() > 0 || tweaks.editing.is_some();

    ui.horizontal(|ui| {
        if widgets::primary_button(
            ui,
            tr("Все сканы", "Run all scans"),
            ph::LIGHTNING,
            !busy && !pending,
        )
        .clicked()
        {
            run_all(cleanup, privacy, startup, tweaks, downloads_days);
        }
        ui.vertical(|ui| {
            ui.label(
                RichText::new(tr(
                    "Одной кнопкой: скан системы, личные данные и автозагрузка.",
                    "Scan system files, privacy data and startup together.",
                ))
                .font(font(10.0))
                .color(TEXT_MUTED),
            );
        });
    });

    if pending {
        ui.label(tr(
            "Сначала примените или отмените изменения твиков.",
            "Apply or discard pending tweaks before scanning again.",
        ));
    }
    if busy {
        ui.spinner();
    }

    ui.add_space(18.0);

    egui::ScrollArea::vertical()
        .id_salt("express-results")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            show_background(ui);
            ui.add_space(10.0);

            if card_cleanup(ui, cleanup) {
                *page = Page::Cleanup;
            }
            ui.add_space(10.0);
            if card_privacy(ui, privacy) {
                *page = Page::Privacy;
            }
            ui.add_space(10.0);
            if card_startup(ui, startup) {
                *page = Page::Startup;
            }
            ui.add_space(10.0);
            if card_tweaks(ui, tweaks) {
                *page = Page::Tweaks;
            }
        });
}

fn run_all(
    cleanup: &mut CleanupState,
    privacy: &mut PrivacyState,
    startup: &mut StartupState,
    tweaks: &mut TweaksState,
    downloads_days: u32,
) {
    cleanup.start_scan(downloads_days);
    privacy.scan();
    startup.refresh();
    if crate::core::tweaks::legacy_edit_enabled() {
        tweaks.scan();
    }
}

fn card_cleanup(ui: &mut Ui, cleanup: &CleanupState) -> bool {
    let (bytes, files) = cleanup
        .results
        .values()
        .fold((0u64, 0u64), |(b, f), outcome| {
            (b + outcome.bytes, f + outcome.files)
        });
    let status = if cleanup.is_cleaning() {
        tr("Идёт очистка…", "Cleaning…")
    } else if cleanup.is_scanning() {
        tr("Идёт сканирование…", "Scanning…")
    } else if cleanup.results.is_empty() {
        tr("Нет результатов сканирования", "No scan results")
    } else {
        tr("Есть результаты сканирования", "Scan results available")
    };

    summary_card(
        ui,
        ph::BROOM,
        tr("Очистка системы", "System cleanup"),
        &crate::trf!(
            "Просканировано категорий: {}",
            "Categories scanned: {}",
            cleanup.results.len()
        ),
        status,
        bytes,
        files,
    )
}

fn card_privacy(ui: &mut Ui, privacy: &PrivacyState) -> bool {
    let (bytes, files) = privacy.scans.values().fold((0u64, 0u64), |(b, f), scan| {
        (b + scan.bytes, f + scan.files)
    });
    let status = if privacy.is_cleaning() {
        tr("Идёт очистка…", "Cleaning…")
    } else if privacy.is_scanning() {
        tr("Идёт сканирование…", "Scanning…")
    } else if privacy.scans.is_empty() {
        tr("Нет результатов сканирования", "No scan results")
    } else {
        tr("Есть результаты сканирования", "Scan results available")
    };

    summary_card(
        ui,
        ph::FINGERPRINT,
        tr("Личные данные", "Privacy"),
        &crate::trf!(
            "Просканировано целей: {}",
            "Targets scanned: {}",
            privacy.scans.len()
        ),
        status,
        bytes,
        files,
    )
}

fn card_startup(ui: &mut Ui, startup: &StartupState) -> bool {
    let counts = [StartupTab::Run, StartupTab::Tasks, StartupTab::Services]
        .map(|tab| startup.total_count(tab));
    let total: Option<usize> = counts.iter().copied().sum();
    let status = if startup.run.failed() || startup.tasks.failed() || startup.services.failed() {
        tr("Часть списков недоступна", "Some lists are unavailable")
    } else if matches!(startup.run, SourceList::Loading)
        || matches!(startup.tasks, SourceList::Loading)
        || matches!(startup.services, SourceList::Loading)
    {
        tr("Загрузка…", "Loading…")
    } else if total.is_some() {
        tr("Списки прочитаны", "Lists read")
    } else {
        tr("Нет полных результатов", "Incomplete results")
    };
    let display = |n: Option<usize>| n.map_or_else(|| "—".into(), |n| n.to_string());
    let [run, tasks, services] = counts.map(display);
    summary_card(
        ui,
        ph::ROCKET_LAUNCH,
        tr("Автозагрузка", "Startup"),
        &crate::trf!(
            "Записи: {} · Задачи: {} · Службы: {} · Всего: {}",
            "Entries: {} · Tasks: {} · Services: {} · Total: {}",
            run,
            tasks,
            services,
            display(total)
        ),
        status,
        0,
        0,
    )
}

fn card_tweaks(ui: &mut Ui, tweaks: &TweaksState) -> bool {
    let active = tweaks
        .entries
        .iter()
        .filter(|entry| entry.current == Some(true))
        .count();
    let changed = tweaks.pending_count();
    let status = if !crate::core::tweaks::legacy_edit_enabled() {
        tr(
            "Старый каталог: только просмотр",
            "Legacy catalogue: read-only",
        )
    } else if tweaks.error.is_some() {
        tr("Ошибка сканирования", "Scan error")
    } else if !tweaks.scanned {
        tr("Нет результатов сканирования", "No scan results")
    } else if changed > 0 {
        tr("Есть ожидающие изменения", "Pending changes")
    } else {
        tr("Есть результаты сканирования", "Scan results available")
    };

    summary_card(
        ui,
        ph::SLIDERS_HORIZONTAL,
        tr("Твики", "Tweaks"),
        &crate::trf!(
            "Всего: {} · Включено: {}",
            "Total: {} · Enabled: {}",
            tweaks.entries.len(),
            active
        ),
        status,
        0,
        0,
    )
}

#[allow(clippy::too_many_arguments)]
fn summary_card(
    ui: &mut Ui,
    icon: &str,
    title: &str,
    detail: &str,
    status: &str,
    bytes: u64,
    files: u64,
) -> bool {
    let mut open = false;
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(13))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(42.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, CornerRadius::same(10), ACCENT_SOFT);
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    icon,
                    FontId::new(20.0, FontFamily::Proportional),
                    ACCENT,
                );
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).font(font_semibold(13.5)).color(TEXT));
                    ui.add_space(2.0);
                    ui.label(RichText::new(detail).font(font(10.0)).color(TEXT_MUTED));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.vertical(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::secondary_button(ui, tr("Открыть", "Open")).clicked()
                            {
                                open = true;
                            }
                            ui.add_space(8.0);
                            widgets::badge(ui, status, TEXT_MUTED);
                        });
                        if bytes > 0 {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · {}",
                                            format::bytes(bytes),
                                            format::files(files)
                                        ))
                                        .font(font(9.5))
                                        .color(TEXT_DIM),
                                    );
                                },
                            );
                        }
                    });
                });
            });
        });
    open
}

#[cfg(test)]
mod background_tests {
    use super::*;
    use std::fs;

    #[test]
    fn distinguishes_missing_invalid_valid_and_inaccessible_background_files() {
        let temp = tempfile::tempdir().unwrap();
        let parent = crate::core::path_guard::GuardedPath::pin(temp.path()).unwrap();
        let name = OsStr::new("last-background.json");
        let target = temp.path().join(name);
        assert!(matches!(
            read_last_background(&parent, name),
            BackgroundRead::Missing
        ));
        fs::write(&target, br#"{}"#).unwrap();
        assert!(matches!(
            read_last_background(&parent, name),
            BackgroundRead::Invalid
        ));
        fs::write(
            &target,
            br#"{"ts":"2027-01-02T00:00:00Z","event":"background_failed","message":"fixture"}"#,
        )
        .unwrap();
        assert!(matches!(
            read_last_background(&parent, name),
            BackgroundRead::Present(_)
        ));
        use std::os::windows::fs::OpenOptionsExt;
        let held = fs::OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(&target)
            .unwrap();
        assert!(matches!(
            read_last_background(&parent, name),
            BackgroundRead::Unavailable
        ));
        drop(held);
        fs::write(&target, vec![b' '; MAX_BACKGROUND_BYTES as usize + 1]).unwrap();
        assert!(matches!(
            read_last_background(&parent, name),
            BackgroundRead::Invalid
        ));
    }

    #[test]
    fn rejects_unknown_missing_or_contradictory_summary_fields() {
        let mut data = serde_json::json!({
            "ts": "2027-01-02T00:00:00Z", "event": "background_finished",
            "bytes": 14, "files": 2, "errors": 0, "cancelled": false, "elapsed_ms": 3
        });
        let parse =
            |value: &serde_json::Value| parse_background(&serde_json::to_vec(value).unwrap());
        assert!(matches!(parse(&data), BackgroundRead::Present(_)));
        data["event"] = serde_json::json!("unknown");
        assert!(matches!(parse(&data), BackgroundRead::Invalid));
        data["event"] = serde_json::json!("background_partial");
        assert!(matches!(parse(&data), BackgroundRead::Invalid));
        data["errors"] = serde_json::json!(1);
        assert!(matches!(parse(&data), BackgroundRead::Present(_)));
        data["ts"] = serde_json::json!("not a timestamp");
        assert!(matches!(parse(&data), BackgroundRead::Invalid));
        data["ts"] = serde_json::json!("2027-01-02T00:00:00Z");
        data.as_object_mut().unwrap().remove("bytes");
        assert!(matches!(parse(&data), BackgroundRead::Invalid));
    }
}

#[cfg(test)]
mod source_status_tests {
    use super::*;
    use crate::core::startup_state::Message;
    #[test]
    fn startup_card_requires_three_ready_sources_and_ignores_action_reports() {
        let mut startup = StartupState::new();
        startup.run = SourceList::Ready(vec![]);
        startup.tasks = SourceList::Failed("fixture".into());
        startup.services = SourceList::Loading;
        startup.message = Some(Message {
            is_error: false,
            text: "unrelated operation succeeded".into(),
        });
        let labels = crate::ui::painted_labels(|ui| {
            card_startup(ui, &startup);
        });
        assert!(
            labels.contains("Часть списков недоступна")
                || labels.contains("Some lists are unavailable")
        );
        assert!(labels.contains("Всего: —") || labels.contains("Total: —"));
        startup.tasks = SourceList::Ready(vec![]);
        let labels = crate::ui::painted_labels(|ui| {
            card_startup(ui, &startup);
        });
        assert!(labels.contains("Загрузка…") || labels.contains("Loading…"));
        startup.services = SourceList::Ready(vec![]);
        startup.message = Some(Message {
            is_error: true,
            text: "unrelated action failed".into(),
        });
        let labels = crate::ui::painted_labels(|ui| {
            card_startup(ui, &startup);
        });
        assert!(labels.contains("Списки прочитаны") || labels.contains("Lists read"));
        assert!(labels.contains("Всего: 0") || labels.contains("Total: 0"));
    }
}
