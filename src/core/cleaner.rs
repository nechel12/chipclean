use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

use crossbeam_channel::Sender;

use super::{
    journal::Journal,
    model::{CategoryId, CleanupCategory, Risk},
    path_guard,
    scanner::{self, CategoryPlan, PlanBudget},
};

#[derive(Debug, Clone, Copy, Default)]
pub struct CleanOutcome {
    pub bytes: u64,
    pub files: u64,
    pub errors: u64,
}

#[derive(Debug)]
pub enum CleanEvent {
    Started {
        total_categories: usize,
    },
    CategoryStarted {
        id: CategoryId,
    },
    Progress {
        bytes: u64,
        files: u64,
        errors: u64,
        done_categories: usize,
        total_categories: usize,
        current: Option<CategoryId>,
    },
    Finished {
        bytes: u64,
        files: u64,
        errors: u64,
        elapsed: Duration,
        cancelled: bool,
    },
    Failed(String),
}

type ApprovedCategories = Vec<(CleanupCategory, Arc<CategoryPlan>)>;

enum CleanupInput {
    Scheduled {
        cutoff: Option<SystemTime>,
    },
    Approved {
        categories: ApprovedCategories,
        bulk_confirmed: bool,
        scan_errors: u64,
    },
}

/// The scheduled operation builds a fresh plan of safe defaults, without any
/// bulk or sensitive targets. The GUI always calls spawn_approved instead.
pub fn spawn(
    downloads_days: u32,
    not_modified_after: Option<SystemTime>,
    cancel: Arc<AtomicBool>,
    tx: Sender<CleanEvent>,
) -> JoinHandle<()> {
    spawn_worker(
        CleanupInput::Scheduled {
            cutoff: not_modified_after,
        },
        downloads_days,
        cancel,
        tx,
    )
}

pub(crate) fn spawn_approved(
    categories: ApprovedCategories,
    downloads_days: u32,
    bulk_confirmed: bool,
    scan_errors: u64,
    cancel: Arc<AtomicBool>,
    tx: Sender<CleanEvent>,
) -> JoinHandle<()> {
    spawn_worker(
        CleanupInput::Approved {
            categories,
            bulk_confirmed,
            scan_errors,
        },
        downloads_days,
        cancel,
        tx,
    )
}

fn spawn_worker(
    input: CleanupInput,
    downloads_days: u32,
    cancel: Arc<AtomicBool>,
    tx: Sender<CleanEvent>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("chipclean-clean".to_owned())
        .spawn(move || {
            let started = Instant::now();
            let (mut categories, bulk_confirmed, scan_errors) = match input {
                CleanupInput::Approved {
                    categories,
                    bulk_confirmed,
                    scan_errors,
                } => (categories, bulk_confirmed, scan_errors),
                CleanupInput::Scheduled { cutoff } => {
                    // Materialize the reviewed path allowlist here; this worker
                    // never accepts caller-supplied paths or category descriptors.
                    let categories = crate::background_categories();
                    if categories.is_empty() {
                        let _ = tx.send(CleanEvent::Failed(
                            crate::i18n::tr(
                                "Нет разрешённых правил фоновой очистки.",
                                "No categories are approved for scheduled cleanup.",
                            )
                            .to_owned(),
                        ));
                        return;
                    }
                    tracing::info!(categories = categories.len(), "background cleanup start");
                    let mut budget = PlanBudget::default();
                    let mut approved = Vec::new();
                    let cutoff = Some(cutoff.unwrap_or_else(SystemTime::now));
                    for category in categories.into_iter().filter(|category| {
                        category.default_enabled
                            && category.risk == Risk::Safe
                            && !category.max_only
                            && !category.extra_confirmation
                    }) {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        match scanner::collect_plan(
                            &category,
                            downloads_days,
                            cutoff,
                            &cancel,
                            &mut budget,
                            false,
                        ) {
                            Ok(plan) => approved.push((category, Arc::new(plan))),
                            Err(err) => {
                                let _ = tx.send(CleanEvent::Failed(err.to_string()));
                                return;
                            }
                        }
                    }
                    let errors = approved.iter().fold(0u64, |errors, (_, plan)| {
                        errors.saturating_add(plan.outcome.errors)
                    });
                    (approved, false, errors)
                }
            };
            if cancel.load(Ordering::Relaxed) {
                let _ = tx.send(CleanEvent::Finished {
                    bytes: 0,
                    files: 0,
                    errors: scan_errors,
                    elapsed: started.elapsed(),
                    cancelled: true,
                });
                return;
            }
            if categories.iter().any(|(category, plan)| {
                category.id != plan.id || (plan.recycle_bin.is_some() && !bulk_confirmed)
            }) {
                let _ = tx.send(CleanEvent::Failed(
                    crate::i18n::tr(
                        "План очистки не подтверждён",
                        "The cleanup plan was not confirmed.",
                    )
                    .to_owned(),
                ));
                return;
            }
            // SHEmptyRecycleBin operates on the whole current bin; execute that
            // separate, acknowledged operation first and recheck its totals.
            categories.sort_by_key(|(_, plan)| plan.recycle_bin.is_none());
            let total_categories = categories.len();
            let journal_categories: Vec<_> = categories
                .iter()
                .map(|(category, _)| category.clone())
                .collect();

            let mut journal = match Journal::open() {
                Ok(journal) => journal,
                Err(err) => {
                    let _ = tx.send(CleanEvent::Failed(format!(
                        "Не удалось открыть журнал операций: {err}"
                    )));
                    return;
                }
            };

            if let Err(err) = journal
                .started(&journal_categories, downloads_days)
                .and_then(|()| journal.flush())
            {
                let _ = tx.send(CleanEvent::Failed(format!(
                    "Не удалось записать начало очистки: {err}"
                )));
                return;
            }

            let _ = tx.send(CleanEvent::Started { total_categories });

            let mut outcome = CleanOutcome {
                errors: scan_errors,
                ..Default::default()
            };
            let mut cancelled = false;
            let mut fatal: Option<String> = None;
            let mut last_emit = Instant::now();

            for (index, (category, plan)) in categories.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }

                if tx
                    .send(CleanEvent::CategoryStarted { id: category.id })
                    .is_err()
                {
                    cancel.store(true, Ordering::Relaxed);
                    return;
                }

                let category_outcome = clean_planned_category(
                    category,
                    plan,
                    bulk_confirmed,
                    &cancel,
                    &mut journal,
                    &tx,
                    total_categories,
                    index,
                    outcome,
                    &mut last_emit,
                    &mut fatal,
                );

                outcome.bytes = outcome.bytes.saturating_add(category_outcome.bytes);
                outcome.files = outcome.files.saturating_add(category_outcome.files);
                outcome.errors = outcome.errors.saturating_add(category_outcome.errors);

                if let Err(err) = journal.flush() {
                    fatal = Some(format!("Журнал операций недоступен: {err}"));
                    cancel.store(true, Ordering::Relaxed);
                }

                let _ = tx.send(CleanEvent::Progress {
                    bytes: outcome.bytes,
                    files: outcome.files,
                    errors: outcome.errors,
                    done_categories: index + 1,
                    total_categories,
                    current: Some(category.id),
                });

                if fatal.is_some() {
                    break;
                }

                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
            }

            let elapsed = started.elapsed();

            if let Some(message) = fatal {
                let _ = journal.finished(&outcome, elapsed, true);
                let _ = tx.send(CleanEvent::Failed(message));
                return;
            }

            if let Err(err) = journal.finished(&outcome, elapsed, cancelled) {
                let _ = tx.send(CleanEvent::Failed(format!(
                    "Не удалось завершить журнал операций: {err}"
                )));
                return;
            }

            let _ = tx.send(CleanEvent::Finished {
                bytes: outcome.bytes,
                files: outcome.files,
                errors: outcome.errors,
                elapsed,
                cancelled,
            });
        })
        .expect("не удалось создать поток очистки")
}

fn validate_recycle_bin(
    expected: crate::win::recycle_bin::RecycleBinInfo,
    actual: crate::win::recycle_bin::RecycleBinInfo,
    consent: bool,
) -> Result<(), String> {
    if !consent {
        return Err(crate::i18n::tr(
            "Полная очистка корзины не подтверждена",
            "Emptying the Recycle Bin was not confirmed.",
        )
        .to_owned());
    }
    if expected != actual {
        return Err(crate::i18n::tr(
            "Содержимое корзины изменилось. Повторите сканирование и подтверждение.",
            "The Recycle Bin contents changed. Scan again and confirm.",
        )
        .to_owned());
    }
    Ok(())
}

fn validate_general_plan(
    category: CategoryId,
    plan: CategoryId,
    includes_bin: bool,
) -> Result<(), &'static str> {
    if let Some(reason) = category.general_guidance() {
        return Err(reason);
    }
    if plan != category || (includes_bin && category != CategoryId::RecycleBin) {
        return Err(crate::i18n::tr(
            "Раздел плана не совпадает с выбранным. Повторите сканирование.",
            "The plan does not match the selected category. Scan again.",
        ));
    }
    Ok(())
}

fn validate_retention(
    stamp: path_guard::FileStamp,
    days: u32,
    now: SystemTime,
) -> std::io::Result<()> {
    if scanner::classify_times(stamp.basic_times(), days, None, now) == scanner::FileAge::Eligible {
        Ok(())
    } else {
        Err(std::io::Error::other(crate::i18n::tr(
            "Срок хранения файла больше не подтверждён. Файл пропущен.",
            "File age could not be confirmed again. The file was skipped.",
        )))
    }
}

#[allow(clippy::too_many_arguments)]
fn clean_planned_category(
    category: &CleanupCategory,
    plan: &CategoryPlan,
    bulk_confirmed: bool,
    cancel: &AtomicBool,
    journal: &mut Journal,
    tx: &Sender<CleanEvent>,
    total_categories: usize,
    done_categories: usize,
    base: CleanOutcome,
    last_emit: &mut Instant,
    fatal: &mut Option<String>,
) -> CleanOutcome {
    let mut outcome = CleanOutcome::default();
    if let Err(reason) = validate_general_plan(category.id, plan.id, plan.recycle_bin.is_some()) {
        *fatal = Some(reason.to_owned());
        return outcome;
    }
    if let Some(expected) = plan.recycle_bin {
        if cancel.load(Ordering::Relaxed) {
            return outcome;
        }
        let result = crate::win::recycle_bin::query()
            .map_err(|err| err.to_string())
            .and_then(|actual| validate_recycle_bin(expected, actual, bulk_confirmed));
        if let Err(err) = result {
            *fatal = Some(err);
            let _ = journal.failure(
                category.id,
                Path::new("<recycle-bin>"),
                crate::i18n::tr("Корзина не очищена: подтверждение устарело или проверка недоступна", "The Recycle Bin was not emptied: confirmation is stale or verification is unavailable."),
            );
            return outcome;
        }
        if cancel.load(Ordering::Relaxed) {
            return outcome;
        }
        if let Err(err) = crate::win::recycle_bin::empty() {
            *fatal = Some(crate::trf!(
                "Не удалось полностью очистить корзину: {}",
                "Could not empty the Recycle Bin completely: {}",
                err
            ));
            let _ = journal.failure(category.id, Path::new("<recycle-bin>"), &err.to_string());
            return outcome;
        }
        outcome.bytes = expected.bytes;
        outcome.files = expected.items;
        if let Err(err) = journal.recycle_bin(category.id, expected.items, expected.bytes) {
            *fatal = Some(crate::trf!(
                "Корзина очищена, но журнал недоступен: {}",
                "The Recycle Bin was emptied, but the operation log is unavailable: {}",
                err
            ));
            return outcome;
        }
    }
    for entry in &plan.files {
        if fatal.is_some() || cancel.load(Ordering::Relaxed) {
            break;
        }
        // The plan freezes the stricter target / Downloads / scheduled floor.
        // Recheck wall time using the actual held stamp after the final identity
        // check, as close to disposition as possible. A backward clock step
        // during path opening cannot make the scan's old approval sufficient.
        let days = category.id.manual_minimum_days(entry.minimum_days, 0);
        let result = path_guard::delete_file_scoped_checked(
            &entry.path,
            entry.stamp,
            Some(entry.root),
            |actual| validate_retention(actual, days, SystemTime::now()),
        );
        match result {
            Ok(()) => {
                outcome.bytes = outcome.bytes.saturating_add(entry.stamp.size);
                outcome.files = outcome.files.saturating_add(1);
                if let Err(err) = journal.delete(category.id, &entry.path, entry.stamp.size) {
                    *fatal = Some(format!("Журнал операций недоступен: {err}"));
                    cancel.store(true, Ordering::Relaxed);
                }
            }
            Err(err) => {
                outcome.errors = outcome.errors.saturating_add(1);
                if let Err(journal_err) =
                    journal.failure(category.id, &entry.path, &err.to_string())
                {
                    *fatal = Some(format!("Журнал операций недоступен: {journal_err}"));
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        }
        if last_emit.elapsed() >= Duration::from_millis(120) {
            let _ = tx.send(CleanEvent::Progress {
                bytes: base.bytes.saturating_add(outcome.bytes),
                files: base.files.saturating_add(outcome.files),
                errors: base.errors.saturating_add(outcome.errors),
                done_categories,
                total_categories,
                current: Some(category.id),
            });
            *last_emit = Instant::now();
        }
    }
    outcome
}

// The original regression fixtures also exercise the new plan builder. They
// never call the real background entrypoint or the recycle-bin shell operation.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn clean_category(
    category: &CleanupCategory,
    downloads_days: u32,
    cutoff: Option<SystemTime>,
    cancel: &AtomicBool,
    journal: &mut Journal,
    tx: &Sender<CleanEvent>,
    total_categories: usize,
    done_categories: usize,
    base: CleanOutcome,
    last_emit: &mut Instant,
    fatal: &mut Option<String>,
) -> CleanOutcome {
    let plan = scanner::collect_plan(
        category,
        downloads_days,
        cutoff,
        cancel,
        &mut PlanBudget::default(),
        false,
    )
    .unwrap();
    clean_planned_category(
        category,
        &plan,
        false,
        cancel,
        journal,
        tx,
        total_categories,
        done_categories,
        base,
        last_emit,
        fatal,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::{Group, PathSource, Risk, ScanTarget};
    #[test]
    fn applying_a_plan_still_checks_the_category_and_bulk_kind() {
        for id in CategoryId::WINDOWS_MANAGED
            .into_iter()
            .chain([CategoryId::Quarantine])
        {
            assert!(validate_general_plan(id, id, false).is_err());
            assert!(validate_general_plan(id, id, true).is_err());
            assert!(validate_general_plan(CategoryId::TempUser, id, false).is_err());
        }
        assert!(validate_general_plan(CategoryId::TempUser, CategoryId::TempUser, true).is_err());
        assert!(validate_general_plan(CategoryId::TempUser, CategoryId::TempUser, false).is_ok());
        assert!(
            validate_general_plan(CategoryId::RecycleBin, CategoryId::RecycleBin, true).is_ok()
        );
    }

    #[test]
    fn held_age_recheck_vetoes_clock_rollback_without_removing_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("age-fixture.tmp");
        std::fs::write(&file, b"fixture").unwrap();
        let stamp = path_guard::GuardedPath::observe(&file)
            .unwrap()
            .stamp()
            .unwrap();
        let root = path_guard::GuardedPath::pin(dir.path())
            .unwrap()
            .identity()
            .unwrap();
        let future = SystemTime::now() + Duration::from_secs(8 * 86_400);
        assert!(validate_retention(stamp, 7, future).is_ok());
        // Inject a rollback between approval and the actual held-handle gate.
        // No real clock, file timestamps or data outside the fixture are changed.
        let called = std::cell::Cell::new(false);
        let err = path_guard::delete_file_scoped_checked(&file, stamp, Some(root), |actual| {
            called.set(true);
            assert_eq!(actual, stamp);
            validate_retention(actual, 7, SystemTime::UNIX_EPOCH)
        })
        .unwrap_err();
        assert!(called.get());
        assert_eq!(
            err.to_string(),
            crate::i18n::tr(
                "Срок хранения файла больше не подтверждён. Файл пропущен.",
                "File age could not be confirmed again. The file was skipped.",
            )
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"fixture");
        path_guard::delete_file_scoped_checked(&file, stamp, Some(root), |actual| {
            validate_retention(actual, 7, future)
        })
        .unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn recycle_consent_does_not_cover_a_byte_change_with_the_same_item_count() {
        use crate::win::recycle_bin::RecycleBinInfo;

        let approved = RecycleBinInfo {
            items: 2,
            bytes: 42,
        };
        for bytes in [0, 41, 43] {
            let actual = RecycleBinInfo { bytes, ..approved };
            assert!(validate_recycle_bin(approved, actual, true).is_err());
        }
        assert!(validate_recycle_bin(approved, approved, true).is_ok());
    }

    #[test]
    fn deletes_regular_files_and_refuses_directories() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cache.tmp");
        std::fs::write(&file, b"temporary").unwrap();

        let stamp = path_guard::GuardedPath::observe(&file)
            .unwrap()
            .stamp()
            .unwrap();
        assert!(path_guard::delete_regular_file(&file, stamp).is_ok());
        assert!(!file.exists());

        let subdir = dir.path().join("subdir");
        std::fs::create_dir(&subdir).unwrap();
        let stamp = path_guard::GuardedPath::observe(&subdir)
            .unwrap()
            .stamp()
            .unwrap();
        assert!(path_guard::delete_regular_file(&subdir, stamp).is_err());
        assert!(subdir.exists());
    }

    #[test]
    fn shared_reader_uses_independent_oracle_for_confirmed_cleanup_counts() {
        use std::{
            fs,
            os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        };
        use windows::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{
                FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_STANDARD_INFO,
                FileStandardInfo, GetFileInformationByHandleEx,
            },
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.tmp");
        fs::write(&path, b"old").unwrap();
        let root = path_guard::GuardedPath::pin(dir.path()).unwrap();
        let mut category = crate::core::catalog::catalog()
            .into_iter()
            .find(|category| category.id == CategoryId::Thumbnails)
            .unwrap();
        category.targets = vec![crate::core::model::ScanTarget::path(PathSource::Literal(
            dir.path().to_path_buf(),
        ))];
        let cancel = AtomicBool::new(false);
        let plan = scanner::collect_plan(
            &category,
            7,
            None,
            &cancel,
            &mut PlanBudget::default(),
            false,
        )
        .unwrap();
        assert_eq!(plan.files.len(), 1);
        let reader = fs::OpenOptions::new()
            .read(true)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
            .open(&path)
            .unwrap();
        let journal_dir = tempfile::tempdir().unwrap();
        let journal_path = journal_dir.path().join("journal.jsonl");
        let mut journal = Journal::open_at(journal_path.clone()).unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut fatal = None;
        let out = clean_planned_category(
            &category,
            &plan,
            false,
            &cancel,
            &mut journal,
            &tx,
            1,
            0,
            CleanOutcome::default(),
            &mut Instant::now(),
            &mut fatal,
        );
        assert!(fatal.is_none());
        journal.flush().unwrap();
        // Independent observations: enumerate the known synthetic parent and
        // query the already-open original reader, never repeat the postcondition
        // helper whose result the cleaner used.
        let mut listed = false;
        root.for_each_child_name(|name| {
            listed |= name == "shared.tmp";
            Ok(true)
        })
        .unwrap();
        let fixture_listed = fs::read_dir(dir.path())
            .unwrap()
            .any(|entry| entry.unwrap().file_name() == "shared.tmp");
        assert_eq!(listed, fixture_listed);
        let mut info = FILE_STANDARD_INFO::default();
        unsafe {
            GetFileInformationByHandleEx(
                HANDLE(reader.as_raw_handle()),
                FileStandardInfo,
                (&mut info as *mut FILE_STANDARD_INFO).cast(),
                std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
            )
        }
        .unwrap();
        let marked = info.DeletePending;
        let events = fs::read_to_string(&journal_path).unwrap();
        let event: serde_json::Value =
            serde_json::from_str(events.lines().next().unwrap()).unwrap();
        if listed {
            assert_eq!(out.files, 0);
            assert_eq!(out.bytes, 0);
            assert!(out.errors > 0);
        }
        if out.files > 0 {
            assert!(!listed);
            assert_eq!(out.files, 1);
            assert_eq!(out.bytes, 3);
            assert_eq!(out.errors, 0);
            assert_eq!(event["result"], "ok");
        } else {
            assert_eq!(out.bytes, 0);
            assert!(out.errors > 0);
            assert_eq!(event["result"], "error");
            assert_eq!(event["bytes"], 0);
        }
        drop(reader);
        if marked || out.files > 0 {
            assert!(!path.try_exists().unwrap());
        } else {
            assert_eq!(fs::read(&path).unwrap(), b"old");
        }
    }

    #[test]
    fn cleans_a_temporary_tree_and_writes_journal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("a.tmp"), b"1234").unwrap();
        std::fs::create_dir(root.join("nested")).unwrap();
        std::fs::write(root.join("nested").join("b.tmp"), b"123456").unwrap();

        let category = CleanupCategory {
            id: CategoryId::Thumbnails,
            title: "test",
            summary: "test",
            icon: "",
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![ScanTarget::path(PathSource::Literal(root.clone()))],
        };

        let cancel = AtomicBool::new(false);
        let (tx, _rx) = crossbeam_channel::unbounded();
        let journal_dir = tempfile::tempdir().unwrap();
        let journal_path = journal_dir.path().join("journal.jsonl");
        let mut journal = Journal::open_at(journal_path.clone()).unwrap();
        let mut last_emit = Instant::now();
        let mut fatal = None;

        let outcome = clean_category(
            &category,
            7,
            None,
            &cancel,
            &mut journal,
            &tx,
            1,
            0,
            CleanOutcome::default(),
            &mut last_emit,
            &mut fatal,
        );
        journal.flush().unwrap();

        assert!(fatal.is_none());
        assert_eq!(outcome.files, 2);
        assert_eq!(outcome.bytes, 10);
        assert!(!root.join("a.tmp").exists());
        assert!(!root.join("nested").join("b.tmp").exists());
        assert!(root.join("nested").exists());

        let journal = std::fs::read_to_string(journal_path).unwrap();
        assert_eq!(journal.lines().count(), 2);
    }

    #[test]
    fn cleans_a_single_file_target() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("single.log");
        std::fs::write(&file, b"log").unwrap();

        let category = CleanupCategory {
            id: CategoryId::UpdateLogs,
            title: "test",
            summary: "test",
            icon: "",
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![ScanTarget::path(PathSource::Literal(file.clone()))],
        };

        let cancel = AtomicBool::new(false);
        let (tx, _rx) = crossbeam_channel::unbounded();
        let journal_dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::open_at(journal_dir.path().join("journal.jsonl")).unwrap();
        let mut last_emit = Instant::now();
        let mut fatal = None;
        let outcome = clean_category(
            &category,
            7,
            None,
            &cancel,
            &mut journal,
            &tx,
            1,
            0,
            CleanOutcome::default(),
            &mut last_emit,
            &mut fatal,
        );

        assert!(fatal.is_none());
        assert_eq!(outcome.files, 1);
        assert!(!file.exists());
    }

    #[test]
    fn approved_plan_never_deletes_new_or_replaced_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let unchanged = root.join("unchanged");
        let replaced = root.join("replaced");
        std::fs::write(&unchanged, b"old").unwrap();
        std::fs::write(&replaced, b"old").unwrap();
        let category = CleanupCategory {
            id: CategoryId::Thumbnails,
            title: "test",
            summary: "test",
            icon: "",
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![ScanTarget::path(PathSource::Literal(root.clone()))],
        };
        let cancel = AtomicBool::new(false);
        let plan = scanner::collect_plan(
            &category,
            7,
            None,
            &cancel,
            &mut PlanBudget::default(),
            false,
        )
        .unwrap();
        assert_eq!(plan.files.len(), 2);
        std::fs::rename(&replaced, root.join("saved-original")).unwrap();
        std::fs::write(&replaced, b"new").unwrap();
        let new_file = root.join("new");
        let file = std::fs::File::create(&new_file).unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(86_400)),
        )
        .unwrap();
        drop(file);
        let journal_dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::open_at(journal_dir.path().join("journal.jsonl")).unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut fatal = None;
        let outcome = clean_planned_category(
            &category,
            &plan,
            false,
            &cancel,
            &mut journal,
            &tx,
            1,
            0,
            CleanOutcome::default(),
            &mut Instant::now(),
            &mut fatal,
        );
        assert!(fatal.is_none());
        assert_eq!(outcome.files, 1);
        assert_eq!(outcome.errors, 1);
        assert!(!unchanged.exists());
        assert_eq!(std::fs::read(&replaced).unwrap(), b"new");
        assert!(new_file.exists());
        assert_eq!(std::fs::read(root.join("saved-original")).unwrap(), b"old");
    }

    #[test]
    fn recycle_bin_requires_explicit_consent_and_same_totals() {
        let expected = crate::win::recycle_bin::RecycleBinInfo {
            items: 2,
            bytes: 42,
        };
        assert!(validate_recycle_bin(expected, expected, true).is_ok());
        assert!(validate_recycle_bin(expected, expected, false).is_err());
        let changed = crate::win::recycle_bin::RecycleBinInfo {
            items: 3,
            bytes: 42,
        };
        assert!(validate_recycle_bin(expected, changed, true).is_err());
    }

    #[test]
    fn skips_files_modified_after_scan_cutoff() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let file = root.join("fresh.tmp");
        std::fs::write(&file, b"1234").unwrap();

        let category = CleanupCategory {
            id: CategoryId::Thumbnails,
            title: "test",
            summary: "test",
            icon: "",
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![ScanTarget::path(PathSource::Literal(root.clone()))],
        };
        let cancel = AtomicBool::new(false);
        let (tx, _rx) = crossbeam_channel::unbounded();
        let journal_dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::open_at(journal_dir.path().join("journal.jsonl")).unwrap();
        let mut last_emit = Instant::now();
        let mut fatal = None;
        let cutoff = SystemTime::now() - Duration::from_secs(3600);

        let outcome = clean_category(
            &category,
            7,
            Some(cutoff),
            &cancel,
            &mut journal,
            &tx,
            1,
            0,
            CleanOutcome::default(),
            &mut last_emit,
            &mut fatal,
        );

        assert_eq!(outcome.files, 0);
        assert!(file.exists());
    }
}
