use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Instant, SystemTime},
};

use anyhow::{Result, bail};
use crossbeam_channel::Sender;
use walkdir::WalkDir;

use super::{
    model::{CategoryId, CleanupCategory, ScanTarget},
    path_guard::{FileIdentity, FileStamp, GuardedPath},
};

#[derive(Debug, Clone, Copy, Default)]
pub struct ScanOutcome {
    pub bytes: u64,
    pub files: u64,
    pub errors: u64,
}

#[derive(Debug)]
pub(crate) struct PlannedFile {
    pub path: PathBuf,
    pub stamp: FileStamp,
    pub root: FileIdentity,
}

#[derive(Debug)]
pub(crate) struct CategoryPlan {
    pub id: CategoryId,
    pub outcome: ScanOutcome,
    pub files: Vec<PlannedFile>,
    pub recycle_bin: Option<crate::win::recycle_bin::RecycleBinInfo>,
    pub warnings: Vec<String>,
}

impl CategoryPlan {
    pub(crate) fn empty(id: CategoryId) -> Self {
        Self {
            id,
            outcome: ScanOutcome::default(),
            files: Vec::new(),
            recycle_bin: None,
            warnings: Vec::new(),
        }
    }
}

/// One budget per scan, across all categories. Exceeding it invalidates the
/// scan instead of silently constructing a partial deletion plan.
pub(crate) struct PlanBudget {
    records: usize,
    bytes: usize,
    max_records: usize,
    max_bytes: usize,
    exceeded: bool,
}

impl Default for PlanBudget {
    fn default() -> Self {
        Self::new(200_000, 64 * 1024 * 1024)
    }
}

impl PlanBudget {
    pub(crate) fn new(max_records: usize, max_bytes: usize) -> Self {
        Self {
            records: 0,
            bytes: 0,
            max_records,
            max_bytes,
            exceeded: false,
        }
    }

    fn add(&mut self, path: &Path) -> bool {
        self.records = self.records.saturating_add(1);
        self.bytes = self
            .bytes
            .saturating_add(path.as_os_str().len())
            .saturating_add(std::mem::size_of::<PlannedFile>());
        self.exceeded |= self.records > self.max_records || self.bytes > self.max_bytes;
        !self.exceeded
    }
}

#[derive(Debug)]
pub enum ScanEvent {
    Started {
        total: usize,
    },
    CategoryStarted {
        id: CategoryId,
    },
    CategoryFinished {
        id: CategoryId,
        plan: CategoryPlan,
    },
    Failed(String),
    Finished {
        total_bytes: u64,
        total_files: u64,
        total_errors: u64,
        elapsed: std::time::Duration,
        cancelled: bool,
    },
}

pub(crate) struct WalkStats {
    pub errors: u64,
    pub cancelled: bool,
    pub warnings: Vec<String>,
}

pub fn spawn(
    categories: Vec<CleanupCategory>,
    downloads_days: u32,
    cutoff: SystemTime,
    cancel: Arc<AtomicBool>,
    tx: Sender<ScanEvent>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("chipclean-scan".to_owned())
        .spawn(move || {
            let started = Instant::now();
            let total = categories.len();
            let _ = tx.send(ScanEvent::Started { total });

            let mut total_bytes = 0_u64;
            let mut total_files = 0_u64;
            let mut total_errors = 0_u64;
            let mut cancelled = false;
            let mut budget = PlanBudget::default();

            for category in &categories {
                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }

                if tx
                    .send(ScanEvent::CategoryStarted { id: category.id })
                    .is_err()
                {
                    return;
                }

                let plan = match collect_plan(
                    category,
                    downloads_days,
                    Some(cutoff),
                    &cancel,
                    &mut budget,
                    true,
                ) {
                    Ok(plan) => plan,
                    Err(err) => {
                        let _ = tx.send(ScanEvent::Failed(err.to_string()));
                        return;
                    }
                };
                total_bytes = total_bytes.saturating_add(plan.outcome.bytes);
                total_files = total_files.saturating_add(plan.outcome.files);
                total_errors = total_errors.saturating_add(plan.outcome.errors);
                if tx
                    .send(ScanEvent::CategoryFinished {
                        id: category.id,
                        plan,
                    })
                    .is_err()
                {
                    return;
                }

                if cancel.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
            }

            let _ = tx.send(ScanEvent::Finished {
                total_bytes,
                total_files,
                total_errors,
                elapsed: started.elapsed(),
                cancelled,
            });
        })
        .expect("не удалось создать поток сканирования")
}

pub(crate) fn collect_plan(
    category: &CleanupCategory,
    downloads_days: u32,
    cutoff: Option<SystemTime>,
    cancel: &AtomicBool,
    budget: &mut PlanBudget,
    allow_bulk: bool,
) -> Result<CategoryPlan> {
    let mut plan = CategoryPlan::empty(category.id);
    for target in &category.targets {
        if matches!(target, ScanTarget::RecycleBin) {
            if allow_bulk {
                match crate::win::recycle_bin::query() {
                    Ok(info) => {
                        plan.outcome.bytes = plan.outcome.bytes.saturating_add(info.bytes);
                        plan.outcome.files = plan.outcome.files.saturating_add(info.items);
                        plan.recycle_bin = Some(info);
                    }
                    Err(err) => {
                        tracing::debug!(%err, "recycle bin query failed");
                        plan.outcome.errors += 1;
                    }
                }
            } else {
                plan.outcome.errors += 1;
            }
        }
        if matches!(target, ScanTarget::ChipCleanQuarantine) {
            let stats = crate::core::quarantine::stats();
            plan.outcome.errors = plan
                .outcome
                .errors
                .saturating_add(stats.errors)
                .saturating_add(u64::from(stats.files > 0 || stats.bytes > 0));
        }
    }
    let stats = walk_category_files(
        category,
        downloads_days,
        cancel,
        cutoff,
        |path, metadata, stamp, root| {
            if !budget.add(path) {
                return false;
            }
            plan.outcome.bytes = plan.outcome.bytes.saturating_add(metadata.len());
            plan.outcome.files = plan.outcome.files.saturating_add(1);
            plan.files.push(PlannedFile {
                path: path.to_path_buf(),
                stamp,
                root,
            });
            true
        },
    );
    if budget.exceeded {
        bail!(crate::i18n::tr(
            "Превышен лимит плана очистки. Уменьшите число выбранных разделов и повторите сканирование.",
            "The cleanup plan exceeded its safety limit. Select fewer categories and scan again."
        ));
    }
    plan.outcome.errors = plan.outcome.errors.saturating_add(stats.errors);
    plan.warnings = stats.warnings;
    Ok(plan)
}

pub(crate) fn walk_category_files(
    category: &CleanupCategory,
    downloads_days: u32,
    cancel: &AtomicBool,
    not_modified_after: Option<SystemTime>,
    mut visit: impl FnMut(&Path, &std::fs::Metadata, FileStamp, FileIdentity) -> bool,
) -> WalkStats {
    let mut stats = WalkStats {
        errors: 0,
        cancelled: false,
        warnings: Vec::new(),
    };

    'targets: for target in &category.targets {
        let ScanTarget::Path {
            source,
            min_age_days,
            max_depth,
        } = target
        else {
            continue;
        };

        if cancel.load(Ordering::Relaxed) {
            stats.cancelled = true;
            break;
        }

        let days = if category.id == CategoryId::Downloads {
            downloads_days
        } else {
            *min_age_days
        };

        let roots = match source.resolve() {
            Ok(roots) => roots,
            Err(err) => {
                stats.errors += 1;
                stats.warnings.push(err.to_string());
                tracing::warn!(%err, "cleanup source rejected");
                continue;
            }
        };
        for root in roots {
            // Reject redirected roots before resolving or traversing them. Keep
            // a directory root pinned while walking, and a single-file target's
            // original identity for the callback below.
            let Ok(observed) = GuardedPath::observe(&root) else {
                stats.errors += 1;
                continue;
            };
            let (Ok(root_meta), Ok(root_stamp)) = (observed.metadata(), observed.stamp()) else {
                stats.errors += 1;
                continue;
            };
            if root_meta.is_dir()
                && !root
                    .components()
                    .any(|component| matches!(component, std::path::Component::Normal(_)))
            {
                stats.errors += 1;
                continue;
            }
            let _root_guard = if root_meta.is_dir() {
                drop(observed);
                match GuardedPath::pin(&root) {
                    Ok(guard) if guard.identity().ok() == Some(root_stamp.identity) => guard,
                    _ => {
                        stats.errors += 1;
                        continue;
                    }
                }
            } else {
                observed
            };

            let mut walker = WalkDir::new(&root)
                .follow_links(false)
                .follow_root_links(false);
            if *max_depth > 0 {
                walker = walker.max_depth(*max_depth);
            }

            for (index, entry) in walker.into_iter().filter_entry(should_visit).enumerate() {
                if index % 256 == 0 && cancel.load(Ordering::Relaxed) {
                    stats.cancelled = true;
                    break 'targets;
                }

                let entry = match entry {
                    Ok(entry) => entry,
                    Err(err) => {
                        tracing::trace!(path = %root.display(), %err, "walk error");
                        stats.errors += 1;
                        continue;
                    }
                };

                if !entry.file_type().is_file() || entry.file_type().is_symlink() {
                    continue;
                }

                // Take the metadata and file identity from one pinned handle.
                // The cleanup callback must recheck this stamp on the handle
                // it will actually delete through; a replacement is not eligible.
                let Ok(guard) = GuardedPath::pin(entry.path()) else {
                    stats.errors += 1;
                    continue;
                };
                let (Ok(metadata), Ok(stamp)) = (guard.metadata(), guard.stamp()) else {
                    stats.errors += 1;
                    continue;
                };
                if !metadata.is_file() || (!root_meta.is_dir() && stamp != root_stamp) {
                    stats.errors += 1;
                    continue;
                }

                if days > 0 && !is_older_than(metadata.modified().ok(), days) {
                    continue;
                }

                if let Some(cutoff) = not_modified_after
                    && metadata
                        .modified()
                        .map(|modified| modified > cutoff)
                        .unwrap_or(true)
                {
                    continue;
                }

                drop(guard);
                if !visit(entry.path(), &metadata, stamp, root_stamp.identity) {
                    stats.cancelled = true;
                    break 'targets;
                }
            }

            if cancel.load(Ordering::Relaxed) {
                stats.cancelled = true;
                break 'targets;
            }
        }
    }

    stats
}

fn should_visit(entry: &walkdir::DirEntry) -> bool {
    if entry.depth() == 0 {
        return true;
    }

    if entry.file_type().is_symlink() {
        return false;
    }

    if !entry.file_type().is_dir() {
        return true;
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;

        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

        if let Ok(metadata) = std::fs::symlink_metadata(entry.path())
            && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return false;
        }
    }

    true
}

fn is_older_than(modified: Option<SystemTime>, days: u32) -> bool {
    let Some(modified) = modified else {
        return false;
    };

    match SystemTime::now().duration_since(modified) {
        Ok(age) => age.as_secs() >= u64::from(days) * 86_400,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn age_filter_keeps_recent_files() {
        let now = SystemTime::now();
        assert!(!is_older_than(Some(now), 1));
        assert!(!is_older_than(None, 7));
    }

    #[test]
    fn age_filter_accepts_old_files() {
        let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
        assert!(is_older_than(Some(old), 7));
        assert!(!is_older_than(Some(old), 30));
    }

    #[test]
    fn root_junction_is_not_scanned() {
        use crate::core::{
            model::{Group, PathSource, Risk},
            path_guard::tests::create_test_junction,
        };
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), b"keep").unwrap();
        let link = dir.path().join("cache");
        create_test_junction(&link, &outside);
        let category = CleanupCategory {
            id: CategoryId::TempUser,
            title: "test",
            summary: "test",
            icon: "",
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![ScanTarget::path(PathSource::Literal(link.clone()))],
        };
        let outcome = collect_plan(
            &category,
            7,
            None,
            &AtomicBool::new(false),
            &mut PlanBudget::default(),
            false,
        )
        .unwrap()
        .outcome;
        assert_eq!(outcome.files, 0);
        assert!(outcome.errors > 0);
        assert_eq!(std::fs::read(outside.join("keep.txt")).unwrap(), b"keep");
        std::fs::remove_dir(&link).unwrap();
    }

    #[test]
    fn manifest_budget_fails_instead_of_truncating_the_approved_list() {
        use crate::core::model::{Group, PathSource, Risk};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), b"a").unwrap();
        std::fs::write(dir.path().join("b"), b"b").unwrap();
        let category = CleanupCategory {
            id: CategoryId::TempUser,
            title: "test",
            summary: "test",
            icon: "",
            group: Group::System,
            risk: Risk::Safe,
            requires_admin: false,
            extra_confirmation: false,
            default_enabled: true,
            max_only: false,
            targets: vec![ScanTarget::path(PathSource::Literal(
                dir.path().to_path_buf(),
            ))],
        };
        assert!(
            collect_plan(
                &category,
                7,
                None,
                &AtomicBool::new(false),
                &mut PlanBudget::new(1, usize::MAX),
                false
            )
            .is_err()
        );
        assert!(dir.path().join("a").exists());
        assert!(dir.path().join("b").exists());
    }
}
