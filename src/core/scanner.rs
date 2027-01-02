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
    limit_exceeded: bool,
    examined: usize,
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
            // Legacy bulk quarantine purge is disabled. Do not enumerate
            // unapproved recovery folders merely to show a misleading total.
            plan.outcome.errors = plan.outcome.errors.saturating_add(1);
            plan.warnings.push(crate::i18n::tr("Карантин не сканируется в общей очистке: требуется отдельный проверенный режим. Файлы и записи восстановления сохранены.","Quarantine is unavailable in general cleanup: it requires a separate verified mode. Recovery files and records are preserved.").to_owned());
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
    if budget.exceeded || stats.limit_exceeded {
        bail!(crate::i18n::tr(
            "Превышен лимит плана очистки. Уменьшите число выбранных разделов и повторите сканирование.",
            "The cleanup plan exceeded its safety limit. Select fewer categories and scan again."
        ));
    }
    plan.outcome.errors = plan.outcome.errors.saturating_add(stats.errors);
    plan.warnings.extend(stats.warnings);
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
        limit_exceeded: false,
        examined: 0,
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

        let roots = match source.resolve(cancel) {
            Ok(roots) => roots,
            Err(err) => {
                stats.errors += 1;
                stats.warnings.push(err.to_string());
                tracing::warn!(%err, "cleanup source rejected");
                continue;
            }
        };
        for root in roots {
            let (Ok(root_meta), Ok(root_id)) = (root.guard.metadata(), root.guard.identity())
            else {
                stats.errors += 1;
                continue;
            };
            if root_meta.is_dir()
                && !root
                    .path
                    .components()
                    .any(|component| matches!(component, std::path::Component::Normal(_)))
            {
                stats.errors += 1;
                continue;
            }
            // Every directory is pinned during its own enumeration, and each
            // child is opened without following reparse points. The held root
            // guard comes from literal/guarded source resolution above: no
            // unchecked wildcard or root replacement gap.
            let mut context = GuardedWalk {
                stats: &mut stats,
                cancel,
                root_id,
                days,
                cutoff: not_modified_after,
                max_depth: *max_depth,
                visit: &mut visit,
            };
            if !context.walk(&root.path, &root.guard, 0) {
                break 'targets;
            }
        }
    }
    stats
}

struct GuardedWalk<'a, F> {
    stats: &'a mut WalkStats,
    cancel: &'a AtomicBool,
    root_id: FileIdentity,
    days: u32,
    cutoff: Option<SystemTime>,
    max_depth: usize,
    visit: &'a mut F,
}

impl<F> GuardedWalk<'_, F>
where
    F: FnMut(&Path, &std::fs::Metadata, FileStamp, FileIdentity) -> bool,
{
    fn walk(&mut self, path: &Path, guard: &GuardedPath, depth: usize) -> bool {
        if self.cancel.load(Ordering::Relaxed) {
            self.stats.cancelled = true;
            return false;
        }
        self.stats.examined = self.stats.examined.saturating_add(1);
        if self.stats.examined > 500_000 || depth > 128 {
            self.stats.limit_exceeded = true;
            return false;
        }
        if !guard.within_root(self.root_id).unwrap_or(false) {
            self.stats.errors += 1;
            return true;
        }
        let Ok(metadata) = guard.metadata() else {
            self.stats.errors += 1;
            return true;
        };
        if metadata.is_file() {
            if self.days > 0 && !is_older_than(metadata.modified().ok(), self.days) {
                return true;
            }
            if let Some(cutoff) = self.cutoff
                && metadata
                    .modified()
                    .map(|modified| modified > cutoff)
                    .unwrap_or(true)
            {
                return true;
            }
            let Ok(stamp) = guard.stamp() else {
                self.stats.errors += 1;
                return true;
            };
            return (self.visit)(path, &metadata, stamp, self.root_id);
        }
        if !metadata.is_dir() || (self.max_depth > 0 && depth >= self.max_depth) {
            return true;
        }
        let Ok(parent_id) = guard.identity() else {
            self.stats.errors += 1;
            return true;
        };
        let result = guard.for_each_child_name(|name| {
            if self.cancel.load(Ordering::Relaxed) {
                self.stats.cancelled = true;
                return Ok(false);
            }
            let child_path = path.join(&name);
            let Ok(child_guard) = guard.pin_child(&name) else {
                self.stats.examined = self.stats.examined.saturating_add(1);
                if self.stats.examined > 500_000 {
                    self.stats.limit_exceeded = true;
                    return Ok(false);
                }
                self.stats.errors += 1;
                return Ok(true);
            };
            if !child_guard
                .parent_in_scope(parent_id, true)
                .unwrap_or(false)
            {
                self.stats.errors += 1;
                return Ok(true);
            }
            Ok(self.walk(&child_path, &child_guard, depth + 1))
        });
        match result {
            Ok(complete) => complete,
            Err(err) => {
                tracing::trace!(%err,path=%path.display(),"directory scan unavailable");
                self.stats.errors += 1;
                true
            }
        }
    }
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
    fn plan_budget_accepts_exact_limits_and_never_resumes_after_rejection() {
        // ASCII fixture, so the path's encoded length is exactly eight bytes.
        let path = Path::new("one.file");
        let cost = std::mem::size_of::<PlannedFile>() + 8;
        let mut exact = PlanBudget::new(1, cost);
        assert!(exact.add(path));

        // Isolate each cap: relaxing one must not disable the other.
        let mut bytes_only = PlanBudget::new(8, cost - 1);
        assert!(!bytes_only.add(path));
        let mut records_only = PlanBudget::new(1, usize::MAX);
        assert!(records_only.add(path));
        assert!(!records_only.add(path));

        // Even if capacity is raised after failure the partial plan stays invalid.
        bytes_only.max_bytes = usize::MAX;
        records_only.max_records = usize::MAX;
        assert!(!bytes_only.add(path));
        assert!(!records_only.add(path));
    }

    #[test]
    fn scan_age_refuses_future_times_and_distinguishes_either_side_of_a_week() {
        let now = SystemTime::now();
        let week = Duration::from_secs(7 * 86_400);
        let margin = Duration::from_secs(3_600);
        assert!(!is_older_than(Some(now + week), 0));
        assert!(!is_older_than(Some(now - week + margin), 7));
        assert!(is_older_than(Some(now - week - margin), 7));
    }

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
    fn disabled_quarantine_plan_never_claims_an_available_total() {
        let category = crate::core::catalog::catalog()
            .into_iter()
            .find(|category| category.id == CategoryId::Quarantine)
            .unwrap();
        let plan = collect_plan(
            &category,
            7,
            None,
            &AtomicBool::new(false),
            &mut PlanBudget::default(),
            true,
        )
        .unwrap();
        assert_eq!(plan.outcome.files, 0);
        assert_eq!(plan.outcome.bytes, 0);
        assert_eq!(plan.outcome.errors, 1);
        assert!(plan.files.is_empty() && plan.recycle_bin.is_none() && !plan.warnings.is_empty());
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
