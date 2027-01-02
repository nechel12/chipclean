use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::{
    config,
    core::{
        fs_atomic, hash, reg_file,
        registry_editor::{
            self, EditorHive, RegistryView, full_path, join_path, open_key, preview_value,
        },
        registry_export::{self, ExportView},
        registry_import::{self, ImportPreview},
    },
};

const SNAPSHOT_KEY_LIMIT: usize = 120_000;
const DIFF_LIMIT: usize = 5_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRoot {
    pub hive: String,
    pub path: String,
    pub label: String,
}

impl SnapshotRoot {
    pub fn display(&self) -> String {
        if self.path.trim().is_empty() {
            self.hive.clone()
        } else {
            format!("{}\\{}", self.hive, self.path)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotMeta {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub roots: Vec<SnapshotRoot>,
    pub file: String,
    pub keys: usize,
    pub values: usize,
    pub truncated: bool,
    #[serde(default)]
    pub incomplete: bool,
    #[serde(default)]
    pub errors: usize,
    /// UTF-16 `.reg` snapshots used for restoration, one per root.
    #[serde(default)]
    pub backups: Vec<String>,
    #[serde(default)]
    pub backup_hashes: Vec<hash::Sha256Digest>,
    #[serde(default)]
    pub data_hash: Option<hash::Sha256Digest>,
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default)]
    pub backup_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotValue {
    pub name: String,
    pub ty: u32,
    pub hash: u64,
    #[serde(default)]
    pub digest: Option<hash::Sha256Digest>,
    pub size: usize,
    pub preview: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotKey {
    pub path: String,
    pub values: Vec<SnapshotValue>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SnapshotIndex {
    entries: Vec<SnapshotMeta>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SnapshotData {
    entries: Vec<SnapshotKey>,
    truncated: bool,
    #[serde(default)]
    incomplete: bool,
    #[serde(default)]
    errors: usize,
}

#[derive(Debug, Clone)]
pub struct ValueDiff {
    pub path: String,
    pub name: String,
    pub before: Option<SnapshotValue>,
    pub after: Option<SnapshotValue>,
}

#[derive(Debug, Default, Clone)]
pub struct SnapshotDiff {
    pub added_keys: Vec<String>,
    pub removed_keys: Vec<String>,
    pub added_values: Vec<ValueDiff>,
    pub removed_values: Vec<ValueDiff>,
    pub changed_values: Vec<ValueDiff>,
    pub truncated: bool,
    pub lists_truncated: bool,
}

impl SnapshotDiff {
    pub fn is_empty(&self) -> bool {
        self.added_keys.is_empty()
            && self.removed_keys.is_empty()
            && self.added_values.is_empty()
            && self.removed_values.is_empty()
            && self.changed_values.is_empty()
    }
}

pub fn root_options() -> Vec<SnapshotRoot> {
    vec![
        SnapshotRoot {
            hive: "HKCU".to_owned(),
            path: r"Software".to_owned(),
            label: "Настройки пользователя".to_owned(),
        },
        SnapshotRoot {
            hive: "HKLM".to_owned(),
            path: r"Software".to_owned(),
            label: "Настройки программ".to_owned(),
        },
        SnapshotRoot {
            hive: "HKLM".to_owned(),
            path: r"System\CurrentControlSet\Services".to_owned(),
            label: "Службы".to_owned(),
        },
    ]
}

pub fn list_snapshots() -> Result<Vec<SnapshotMeta>> {
    let path = index_path();
    let mut index = load_index(&path)?;
    index
        .entries
        .sort_by(|left, right| right.created_at.cmp(&left.created_at));
    Ok(index.entries)
}

fn snapshot_file_name(meta: &SnapshotMeta) -> Result<String> {
    let id = meta.id.as_str();
    let valid_id = !id.is_empty()
        && id.len() <= 128
        && id.starts_with("snapshot-")
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'));
    if !valid_id {
        bail!("некорректный идентификатор снимка");
    }

    let expected = format!("{id}.json");
    if meta.file != expected {
        bail!("некорректное имя файла снимка");
    }
    Ok(expected)
}

fn snapshot_path(meta: &SnapshotMeta) -> Result<PathBuf> {
    let name = snapshot_file_name(meta)?;
    let dir = config::snapshots_dir();
    let path = dir.join(name);

    if path.exists() {
        let canonical_dir = fs::canonicalize(&dir)
            .with_context(|| format!("не удалось проверить {}", dir.display()))?;
        let canonical_path = fs::canonicalize(&path)
            .with_context(|| format!("не удалось проверить {}", path.display()))?;
        if !crate::core::path_guard::is_within(&canonical_path, &canonical_dir) {
            bail!("файл снимка находится вне каталога снимков");
        }
    }

    Ok(path)
}

fn snapshot_backup_path(name: &str) -> Result<PathBuf> {
    let valid = name.starts_with("snapshot-")
        && name.ends_with(".reg")
        && name.len() <= 160
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'));
    if !valid {
        bail!("некорректное имя файла снимка");
    }
    let dir = config::snapshots_dir();
    let path = dir.join(name);
    if path.exists() {
        let canonical_dir = fs::canonicalize(&dir)
            .with_context(|| format!("не удалось проверить {}", dir.display()))?;
        let canonical_path = fs::canonicalize(&path)
            .with_context(|| format!("не удалось проверить {}", path.display()))?;
        if !crate::core::path_guard::is_within(&canonical_path, &canonical_dir) {
            bail!("файл снимка находится вне каталога снимков");
        }
    }
    Ok(path)
}

pub fn create_snapshot(
    name: &str,
    roots: &[SnapshotRoot],
    cancel: &AtomicBool,
) -> Result<SnapshotMeta> {
    if roots.is_empty() {
        bail!("Выберите хотя бы один раздел");
    }
    let name = name.trim();
    let name = if name.is_empty() {
        format!("Снимок {}", Utc::now().format("%d.%m.%Y %H:%M"))
    } else {
        name.to_owned()
    };

    if roots.len() > 32 {
        bail!("Слишком много корней снимка.");
    }
    let id = format!("snapshot-{}", crate::core::unique_stamp());
    let file = format!("{id}.json");
    let dir = config::snapshots_dir();
    fs::create_dir_all(&dir).with_context(|| format!("не удалось создать {}", dir.display()))?;
    let path = dir.join(&file);
    let view = ExportView::Native.concrete();
    let mut created = Vec::new();
    let result = (|| -> Result<SnapshotMeta> {
        let mut data = SnapshotData::default();
        let mut backups = Vec::new();
        let mut backup_hashes = Vec::new();
        let mut total_bytes = 0_usize;
        let mut total_values = 0_usize;

        for (index, root) in roots.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                bail!("Операция отменена");
            }
            let hive = parse_hive(&root.hive)?;
            let keys = registry_export::capture_keys_view(
                hive.root(),
                root.path.trim_matches('\\'),
                true,
                view,
            )?;
            if cancel.load(Ordering::Relaxed) {
                bail!("Операция отменена");
            }
            // Both diff metadata and the .reg are derived from the exact same
            // captured typed data, never from a second traversal.
            for captured in &keys {
                total_values = total_values.saturating_add(captured.values.len());
                data.entries.push(SnapshotKey {
                    path: full_path(hive, &captured.path),
                    values: captured
                        .values
                        .iter()
                        .map(|(name, value)| {
                            let ty = u32::from(value.ty());
                            SnapshotValue {
                                name: name.clone(),
                                ty,
                                hash: hash_bytes(ty, value.as_ref()),
                                digest: Some(hash::sha256_bytes(value.as_ref())),
                                size: value.len(),
                                preview: preview_value(value),
                            }
                        })
                        .collect(),
                });
            }
            if data.entries.len() > SNAPSHOT_KEY_LIMIT || total_values > 500_000 {
                bail!("Снимок превышает лимит разделов или значений.");
            }
            let text = registry_export::render_captured_keys(hive.reg_name(), &keys, view)?;
            let encoded = registry_export::encode_reg_file(&text);
            total_bytes = total_bytes.saturating_add(encoded.len());
            if total_bytes > 128 * 1024 * 1024 {
                bail!("Снимок превышает общий лимит резервных копий.");
            }
            let backup_name = format!("{id}-{index:02}.reg");
            let backup_path = dir.join(&backup_name);
            fs_atomic::write_bytes_atomic(&backup_path, &encoded)?;
            created.push(backup_path);
            backups.push(backup_name);
            backup_hashes.push(hash::sha256_bytes(&encoded));
        }

        data.entries.sort_by_key(|key| key.path.to_lowercase());
        // Two selected roots may overlap. If the overlap was changed between
        // their reads, a single diff would be misleading; abort instead.
        for pair in data.entries.windows(2) {
            if pair[0].path.eq_ignore_ascii_case(&pair[1].path)
                && !same_snapshot_values(&pair[0], &pair[1])
            {
                bail!("Перекрывающиеся корни снимка изменились во время чтения.");
            }
        }
        data.entries
            .dedup_by(|left, right| left.path.eq_ignore_ascii_case(&right.path));
        let raw = serde_json::to_vec(&data)?;
        let data_hash = hash::sha256_bytes(&raw);
        fs_atomic::write_bytes_atomic(&path, &raw)?;
        created.push(path.clone());

        let meta = SnapshotMeta {
            id,
            name,
            created_at: Utc::now().to_rfc3339(),
            roots: roots.to_vec(),
            file,
            keys: data.entries.len(),
            values: data.entries.iter().map(|key| key.values.len()).sum(),
            truncated: false,
            incomplete: false,
            errors: 0,
            backups,
            backup_hashes,
            data_hash: Some(data_hash),
            view: Some(view.provenance().to_owned()),
            backup_error: None,
        };
        let mut index = load_index(&index_path())?;
        index.entries.push(meta.clone());
        save_index(&index)?;
        Ok(meta)
    })();
    if result.is_err() {
        for path in created {
            let _ = fs::remove_file(path);
        }
    }
    result
}

fn same_snapshot_values(left: &SnapshotKey, right: &SnapshotKey) -> bool {
    left.values.len() == right.values.len()
        && left
            .values
            .iter()
            .zip(&right.values)
            .all(|(a, b)| a.name == b.name && a.ty == b.ty && a.hash == b.hash && a.size == b.size)
}

fn snapshot_view(meta: &SnapshotMeta) -> Option<RegistryView> {
    match meta.view.as_deref() {
        Some("wow32") => Some(RegistryView::Wow32),
        Some("wow64") => Some(RegistryView::Wow64),
        _ => None,
    }
}

/// Validate and pin every file before deleting the first one. A stale
/// index entry must never authorize removal of another snapshot or a link.
fn delete_snapshot_files_at(meta: &SnapshotMeta, dir: &Path) -> Result<usize> {
    use crate::core::path_guard::GuardedPath;

    let name = snapshot_file_name(meta)?;
    if !meta.backup_hashes.is_empty() && meta.backup_hashes.len() != meta.backups.len() {
        bail!("Неполный список контрольных сумм снимка.");
    }
    let mut files = vec![(name, meta.data_hash)];
    for (index, name) in meta.backups.iter().enumerate() {
        if *name != format!("{}-{index:02}.reg", meta.id) {
            bail!("копия не относится к выбранному снимку");
        }
        files.push((name.clone(), meta.backup_hashes.get(index).copied()));
    }

    let root = GuardedPath::pin(dir)?;
    if !root.metadata()?.is_dir() {
        bail!("Каталог снимков недоступен.");
    }
    let root_id = root.identity()?;
    let mut pending = Vec::new();
    for (name, digest) in files {
        let path = dir.join(name);
        let guard = match GuardedPath::mutate(&path) {
            Ok(guard) => guard,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("не удалось проверить {}", path.display()));
            }
        };
        let metadata = guard.metadata()?;
        if !metadata.is_file() || !guard.parent_in_scope(root_id, true)? {
            bail!("Файл не относится к каталогу снимков.");
        }
        if let Some(expected) = digest
            && (metadata.len() > 256 * 1024 * 1024 || hash::sha256_file(&path)? != expected)
        {
            bail!("Файл снимка изменился; удаление отменено.");
        }
        let identity = guard.identity()?;
        pending.push((path, guard, identity));
    }
    let mut removed = 0;
    for (path, guard, identity) in pending {
        guard.remove(false, identity).with_context(|| {
            format!(
                "Удаление снимка остановлено после {removed} файлов; не удалось удалить {}",
                path.display()
            )
        })?;
        removed += 1;
    }
    Ok(removed)
}

/// Windows filenames are normally case-insensitive. Validate the entire
/// index (including legacy entries) before removing any file, so corrupt
/// metadata cannot make two snapshots claim the same physical filename.
fn validate_snapshot_delete_index(index: &SnapshotIndex, meta: &SnapshotMeta) -> Result<()> {
    let mut ids = HashSet::new();
    let mut files = HashSet::new();
    for entry in &index.entries {
        let data = snapshot_file_name(entry).with_context(|| {
            crate::i18n::tr(
                "Повреждён индекс снимков; удаление отменено, файлы сохранены.",
                "Snapshot index is invalid; deletion canceled and files preserved.",
            )
        })?;
        if !ids.insert(entry.id.to_ascii_lowercase()) || !files.insert(data.to_ascii_lowercase()) {
            bail!(crate::i18n::tr(
                "Индекс содержит совпадающие имена снимков; удаление отменено.",
                "Snapshot index contains colliding names; deletion canceled."
            ));
        }
        for (i, name) in entry.backups.iter().enumerate() {
            if *name != format!("{}-{i:02}.reg", entry.id)
                || !files.insert(name.to_ascii_lowercase())
            {
                bail!(crate::i18n::tr(
                    "Индекс содержит неверные или совпадающие имена копий; удаление отменено.",
                    "Snapshot index contains invalid or colliding backup names; deletion canceled."
                ));
            }
        }
    }
    if !index.entries.iter().any(|entry| entry == meta) {
        bail!("Запись снимка изменилась; обновите список.");
    }
    Ok(())
}

pub fn delete_snapshot(meta: &SnapshotMeta) -> Result<()> {
    // Refuse stale or ambiguous metadata. Validate before any file is removed.
    let mut index = load_index(&index_path())?;
    validate_snapshot_delete_index(&index, meta)?;
    let removed = delete_snapshot_files_at(meta, &config::snapshots_dir())?;
    index.entries.retain(|entry| entry.id != meta.id);
    save_index(&index)
        .with_context(|| format!("Удалено файлов снимка: {removed}; не удалось обновить индекс."))
}

pub(crate) fn snapshot_restore_bound(
    meta: &SnapshotMeta,
    actor: super::registry_policy::Actor,
) -> Result<super::registry_policy::BoundView> {
    let view =
        snapshot_view(meta).context("Snapshot has no physical view; restore is unavailable.")?;
    if meta.roots.is_empty() || meta.roots.len() > 32 {
        bail!(super::registry_policy::manual_blocked());
    }
    let mut scopes: Vec<(EditorHive, &str)> = Vec::new();
    for root in &meta.roots {
        let hive = parse_hive(&root.hive)?;
        let path = root.path.trim_matches('\\');
        if !actor.manual_target(hive, path) {
            bail!(super::registry_policy::manual_blocked());
        }
        registry_export::check_key_path(path)?;
        let (hive, path) = registry_import::physical_scope(hive, path);
        for (previous_hive, previous_path) in &scopes {
            if hive == *previous_hive
                && (registry_import::registry_path_may_contain(previous_path, path)?
                    || registry_import::registry_path_may_contain(path, previous_path)?)
            {
                bail!(crate::i18n::tr(
                    "Корни снимка пересекаются в физическом реестре. Восстановление отменено до изменений.",
                    "Snapshot roots overlap in the physical registry. Nothing was changed.",
                ));
            }
        }
        scopes.push((hive, path));
    }
    super::registry_policy::BoundView::new(actor, view)
}

pub(crate) fn restore_snapshot(
    meta: &SnapshotMeta,
    bound: &super::registry_policy::BoundView,
) -> Result<(usize, usize)> {
    restore_snapshot_with(meta, bound, &super::registry_policy::Actor::current)
}

fn restore_snapshot_with(
    meta: &SnapshotMeta,
    bound: &super::registry_policy::BoundView,
    read_actor: &dyn Fn() -> Result<super::registry_policy::Actor>,
) -> Result<(usize, usize)> {
    let Some(view) = snapshot_view(meta) else {
        bail!("Устаревший снимок не содержит представления реестра и проверяемых резервных копий.");
    };
    bound.verify(read_actor(), view)?;
    snapshot_restore_bound(meta, bound.actor.clone())?;
    if meta.backups.is_empty()
        || meta.backups.len() != meta.roots.len()
        || meta.backups.len() != meta.backup_hashes.len()
        || meta.data_hash.is_none()
    {
        bail!("Снимок не содержит полных проверяемых резервных копий.");
    }

    let data = fs::read(snapshot_path(meta)?)?;
    if meta.data_hash != Some(hash::sha256_bytes(&data)) {
        bail!("Данные сравнения снимка изменились.");
    }

    // Validate every file and every target before the first write.
    let mut plans: Vec<ImportPreview> = Vec::new();
    let mut total_bytes = 0_u64;
    for (index, (root, name)) in meta.roots.iter().zip(&meta.backups).enumerate() {
        if *name != format!("{}-{index:02}.reg", meta.id) {
            bail!("копия не относится к выбранному снимку");
        }
        let path = snapshot_backup_path(name)?;
        let plan = registry_import::preview(&path)?;
        if plan.cleanup_candidate_backup {
            bail!(reg_file::cleanup_backup_notice());
        }
        if plan.hash != meta.backup_hashes[index]
            || plan.provenance != Some(view)
            || plan.skipped_keys > 0
            || plan.skipped_values > 0
            || plan.delete_count() > 0
            || plan.deleted_value_count() > 0
        {
            bail!("Резервная копия снимка изменена или неполна: {name}");
        }
        let hive = parse_hive(&root.hive)?;
        let expected = root.path.trim_matches('\\');
        let mut has_root = false;
        for key in &plan.keys {
            if !bound.actor.manual_target(key.hive, &key.path)
                || key.hive != hive
                || !registry_import::registry_path_contains(expected, &key.path)?
            {
                bail!("Снимок содержит раздел вне заявленной области: {name}");
            }
            if registry_import::registry_path_contains(&key.path, expected)? {
                has_root = true;
            }
        }
        if !has_root {
            bail!("В копии отсутствует заявленный корень: {name}");
        }
        total_bytes = total_bytes.saturating_add(plan.size);
        if total_bytes > 128 * 1024 * 1024 {
            bail!("Снимок превышает общий лимит резервных копий.");
        }
        plans.push(plan);
    }

    registry_import::validate_manual_scope_batch(&plans, bound)?;
    registry_editor::with_view(view, || -> Result<()> {
        for plan in &plans {
            for key in &plan.keys {
                if !registry_editor::key_exists_checked(key.hive, &key.path)? {
                    bail!(
                        "Снимок содержит удалённый раздел {}; восстановление его исходных прав из .reg невозможно.",
                        full_path(key.hive, &key.path)
                    );
                }
            }
        }
        Ok(())
    })?;

    let mut restored = 0;
    let mut errors = 0;
    for plan in plans {
        match registry_import::import_bound_at(
            &plan,
            &config::backups_dir(),
            false,
            bound,
            read_actor,
        ) {
            Ok(_) => restored += 1,
            Err(err) => {
                tracing::warn!(%err, path = %plan.path.display(), "failed to restore snapshot root");
                errors += 1;
                // Do not continue writing after a partial failure.
                break;
            }
        }
    }
    if restored == 0 && errors > 0 {
        bail!("Не удалось безопасно восстановить снимок; проверьте страховые копии и журнал.");
    }
    Ok((restored, errors))
}

pub fn compare(meta: &SnapshotMeta, cancel: &AtomicBool) -> Result<SnapshotDiff> {
    let path = snapshot_path(meta)?;
    let raw =
        fs::read(&path).with_context(|| format!("не удалось прочитать {}", path.display()))?;
    if let Some(expected) = meta.data_hash
        && hash::sha256_bytes(&raw) != expected
    {
        bail!("Данные сравнения снимка изменились.");
    }
    let before: SnapshotData = serde_json::from_slice(&raw)
        .with_context(|| format!("не удалось разобрать {}", path.display()))?;
    let after_data =
        registry_editor::with_view(snapshot_view(meta).unwrap_or(RegistryView::Native), || {
            capture(&meta.roots, cancel)
        })?;
    let after_truncated = after_data.truncated;
    let incomplete =
        meta.incomplete || before.incomplete || after_data.incomplete || meta.data_hash.is_none();

    let before = key_map(before.entries);
    let after = key_map(after_data.entries);
    let mut diff = SnapshotDiff {
        truncated: meta.truncated || after_truncated || incomplete,
        ..SnapshotDiff::default()
    };

    for path in after.keys() {
        if !before.contains_key(path) && diff.added_keys.len() < DIFF_LIMIT {
            diff.added_keys.push(path.clone());
        }
    }
    for path in before.keys() {
        if !after.contains_key(path) && diff.removed_keys.len() < DIFF_LIMIT {
            diff.removed_keys.push(path.clone());
        }
    }

    for (path, after_values) in &after {
        let Some(before_values) = before.get(path) else {
            continue;
        };
        for (name, after_value) in after_values {
            match before_values.get(name) {
                None if diff.added_values.len() < DIFF_LIMIT => {
                    diff.added_values.push(ValueDiff {
                        path: path.clone(),
                        name: name.clone(),
                        before: None,
                        after: Some(after_value.clone()),
                    });
                }
                Some(before_value)
                    if (before_value.ty != after_value.ty
                        || before_value
                            .digest
                            .zip(after_value.digest)
                            .map_or(before_value.hash != after_value.hash, |(left, right)| {
                                left != right
                            }))
                        && diff.changed_values.len() < DIFF_LIMIT =>
                {
                    diff.changed_values.push(ValueDiff {
                        path: path.clone(),
                        name: name.clone(),
                        before: Some(before_value.clone()),
                        after: Some(after_value.clone()),
                    });
                }
                _ => {}
            }
        }
        for (name, before_value) in before_values {
            if !after_values.contains_key(name) && diff.removed_values.len() < DIFF_LIMIT {
                diff.removed_values.push(ValueDiff {
                    path: path.clone(),
                    name: name.clone(),
                    before: Some(before_value.clone()),
                    after: None,
                });
            }
        }
    }

    diff.lists_truncated = diff.added_keys.len() >= DIFF_LIMIT
        || diff.removed_keys.len() >= DIFF_LIMIT
        || diff.added_values.len() >= DIFF_LIMIT
        || diff.removed_values.len() >= DIFF_LIMIT
        || diff.changed_values.len() >= DIFF_LIMIT;
    diff.added_keys.sort();
    diff.removed_keys.sort();
    Ok(diff)
}

fn capture(roots: &[SnapshotRoot], cancel: &AtomicBool) -> Result<SnapshotData> {
    let mut entries = Vec::new();
    let mut total = 0_usize;
    let mut truncated = false;
    let mut errors = 0_usize;

    for root in roots {
        let hive = parse_hive(&root.hive)?;
        let root_path = root.path.trim_matches('\\').to_owned();
        let mut queue = VecDeque::from([root_path.clone()]);

        while let Some(path) = queue.pop_front() {
            if cancel.load(Ordering::Relaxed) {
                bail!("Операция отменена");
            }
            if total >= SNAPSHOT_KEY_LIMIT {
                truncated = true;
                break;
            }
            let Ok(key) = open_key(hive, &path) else {
                errors += 1;
                continue;
            };
            let (values, children) = match registry_export::strict_contents(&key, true) {
                Ok(data) => data,
                Err(_) => {
                    errors += 1;
                    continue;
                }
            };
            let values = values
                .into_iter()
                .map(|(name, value)| {
                    let ty = u32::from(value.ty());
                    SnapshotValue {
                        name,
                        ty,
                        hash: hash_bytes(ty, value.as_ref()),
                        digest: Some(hash::sha256_bytes(value.as_ref())),
                        size: value.len(),
                        preview: preview_value(&value),
                    }
                })
                .collect();
            entries.push(SnapshotKey {
                path: full_path(hive, &path),
                values,
            });
            total += 1;

            for child in children {
                queue.push_back(join_path(&path, &child));
            }
        }
        if truncated {
            break;
        }
    }

    entries.sort_by(|left, right| left.path.cmp(&right.path));
    entries.dedup_by(|left, right| left.path == right.path);
    Ok(SnapshotData {
        entries,
        truncated,
        incomplete: errors > 0,
        errors,
    })
}

fn key_map(entries: Vec<SnapshotKey>) -> HashMap<String, BTreeMap<String, SnapshotValue>> {
    entries
        .into_iter()
        .map(|key| {
            (
                key.path,
                key.values
                    .into_iter()
                    .map(|value| (value.name.clone(), value))
                    .collect(),
            )
        })
        .collect()
}

fn parse_hive(value: &str) -> Result<EditorHive> {
    reg_file::parse_hive(value).ok_or_else(|| anyhow!("неизвестная ветка снимка: {value}"))
}

fn hash_bytes(ty: u32, bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in ty.to_le_bytes().iter().chain(bytes) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn index_path() -> PathBuf {
    config::snapshots_dir().join("index.json")
}

fn load_index(path: &Path) -> Result<SnapshotIndex> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(SnapshotIndex::default()),
        Err(err) => {
            return Err(err).with_context(|| format!("не удалось прочитать {}", path.display()));
        }
    };
    serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .with_context(|| format!("не удалось разобрать {}", path.display()))
}

fn save_index(index: &SnapshotIndex) -> Result<()> {
    let dir = config::snapshots_dir();
    fs::create_dir_all(&dir).with_context(|| format!("не удалось создать {}", dir.display()))?;
    fs_atomic::write_json_atomic(&index_path(), index)
}

pub fn snapshot_size(meta: &SnapshotMeta) -> Result<u64> {
    let path = snapshot_path(meta)?;
    fs::metadata(&path)
        .map(|metadata| metadata.len())
        .map_err(|err| anyhow!("не удалось прочитать {}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::registry_editor::{REG_DWORD, REG_SZ};
    use windows_registry::CURRENT_USER;

    #[test]
    fn hash_changes_with_type() {
        assert_ne!(hash_bytes(REG_SZ, b"a"), hash_bytes(REG_SZ, b"b"));
        assert_ne!(hash_bytes(REG_SZ, b"a"), hash_bytes(REG_DWORD, b"a"));
    }

    #[test]
    fn parses_every_supported_hive() {
        assert_eq!(parse_hive("hkcu").unwrap(), EditorHive::Hkcu);
        assert_eq!(parse_hive("HKLM").unwrap(), EditorHive::Hklm);
        assert_eq!(parse_hive("HKCR").unwrap(), EditorHive::Hkcr);
        assert_eq!(parse_hive("HKEY_USERS").unwrap(), EditorHive::Hku);
        assert_eq!(parse_hive("HKCC").unwrap(), EditorHive::Hkcc);
        assert!(parse_hive("HKXX").is_err());
    }

    #[test]
    fn displays_a_full_hive_without_a_trailing_slash() {
        let root = SnapshotRoot {
            hive: "HKLM".to_owned(),
            path: String::new(),
            label: "Весь улей".to_owned(),
        };
        assert_eq!(root.display(), "HKLM");
    }

    fn meta_with(id: &str, file: &str) -> SnapshotMeta {
        SnapshotMeta {
            id: id.to_owned(),
            name: "test".to_owned(),
            created_at: Utc::now().to_rfc3339(),
            roots: Vec::new(),
            file: file.to_owned(),
            keys: 0,
            values: 0,
            truncated: false,
            incomplete: false,
            errors: 0,
            backups: Vec::new(),
            backup_hashes: Vec::new(),
            data_hash: None,
            view: None,
            backup_error: None,
        }
    }

    #[test]
    fn snapshot_scope_rejects_overlapping_physical_roots() {
        use crate::core::registry_policy::Actor;
        let root = |hive: &str, path: &str| SnapshotRoot {
            hive: hive.into(),
            path: path.into(),
            label: String::new(),
        };
        let mut meta = meta_with("snapshot-test", "snapshot-test.json");
        meta.view = Some("wow64".into());
        let first = root("HKCU", r"Software\Demo");
        let second = root("HKCU", r"SOFTWARE\Demo\Child");
        let alias = root("HKU", r"S-1-5-21-1-2-3-1001\software\demo");
        let other = root("HKCU", r"Software\Demo2");
        for conflict in [second, alias] {
            for roots in [
                vec![first.clone(), conflict.clone()],
                vec![conflict, first.clone()],
            ] {
                meta.roots = roots;
                assert!(snapshot_restore_bound(&meta, Actor::fixture_user()).is_err());
            }
        }
        meta.roots = vec![first.clone(), other];
        assert!(snapshot_restore_bound(&meta, Actor::fixture_user()).is_ok());
        meta.roots = vec![first, root("HKLM", r"Software\Demo")];
        assert!(snapshot_restore_bound(&meta, Actor::fixture_admin()).is_ok());
        assert!(snapshot_restore_bound(&meta, Actor::fixture_user()).is_err());
    }

    #[test]
    fn snapshot_scope_vetoes_ambiguous_unicode_roots_but_accepts_distinct_roots() {
        use crate::core::registry_policy::Actor;
        let root = |hive: &str, path: &str| SnapshotRoot {
            hive: hive.into(),
            path: path.into(),
            label: String::new(),
        };
        let mut meta = meta_with("snapshot-test", "snapshot-test.json");
        meta.view = Some("wow64".into());
        let first = root("HKCU", r"Software\Σ");
        let alias = root("HKU", r"S-1-5-21-1-2-3-1001\software\ς\Child");
        meta.roots = vec![first.clone(), alias];
        assert!(snapshot_restore_bound(&meta, Actor::fixture_user()).is_err());
        meta.roots = vec![first, root("HKCU", r"Software\τ")];
        assert!(snapshot_restore_bound(&meta, Actor::fixture_user()).is_ok());
    }

    #[test]
    fn validates_snapshot_file_names() {
        let valid = meta_with("snapshot-ok", "snapshot-ok.json");
        assert_eq!(snapshot_file_name(&valid).unwrap(), "snapshot-ok.json");

        let invalid = [
            ("../snapshot-ok", "../snapshot-ok.json"),
            (" snapshot-ok", "snapshot-ok.json"),
            ("snapshot-ok ", "snapshot-ok.json"),
            ("snapshot-ok", r"C:\evil.json"),
            ("snapshot-ok", "other.json"),
            ("index", "index.json"),
            ("snapshot-ok", "snapshot-ok.json:stream"),
            ("snapshot-ok", r"snapshot-ok.json\..\evil.json"),
        ];
        for (id, file) in invalid {
            let meta = meta_with(id, file);
            assert!(
                snapshot_file_name(&meta).is_err(),
                "должно быть отклонено: id={id:?}, file={file:?}"
            );
        }
    }

    #[test]
    fn snapshot_delete_rejects_case_collisions_and_invalid_legacy_names() {
        let mut selected = meta_with("snapshot-test", "snapshot-test.json");
        selected.backups = vec!["snapshot-test-00.reg".to_owned()];
        let unrelated = meta_with("snapshot-other", "snapshot-other.json");
        let mut index = SnapshotIndex {
            entries: vec![selected.clone(), unrelated.clone()],
        };
        assert!(validate_snapshot_delete_index(&index, &selected).is_ok());

        // Valid but colliding names on case-insensitive Windows volumes.
        index.entries[1] = meta_with("snapshot-Test", "snapshot-Test.json");
        assert!(validate_snapshot_delete_index(&index, &selected).is_err());
        index.entries[1] = meta_with("snapshot-test ", "snapshot-test.json");
        assert!(validate_snapshot_delete_index(&index, &selected).is_err());

        // Malformed legacy index claims another entry's primary or backup.
        index.entries[1] = meta_with("snapshot-other", "snapshot-TEST.json");
        assert!(validate_snapshot_delete_index(&index, &selected).is_err());
        index.entries[1] = unrelated;
        index.entries[1].backups = vec!["snapshot-TEST-00.reg".to_owned()];
        assert!(validate_snapshot_delete_index(&index, &selected).is_err());
    }

    #[test]
    fn snapshot_delete_validates_every_file_before_removing_any() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("snapshot-test.json");
        let backup = dir.path().join("snapshot-test-00.reg");
        let foreign = dir.path().join("snapshot-other-01.reg");
        fs::write(&data, b"data").unwrap();
        fs::write(&backup, b"backup").unwrap();
        fs::write(&foreign, b"foreign").unwrap();
        let mut meta = meta_with("snapshot-test", "snapshot-test.json");
        meta.backups = vec![
            "snapshot-test-00.reg".to_owned(),
            "snapshot-other-01.reg".to_owned(),
        ];
        assert!(delete_snapshot_files_at(&meta, dir.path()).is_err());
        assert!(data.is_file() && backup.is_file() && foreign.is_file());
        meta.backups.pop();
        meta.backup_hashes = vec![hash::sha256_bytes(b"not backup")];
        assert!(delete_snapshot_files_at(&meta, dir.path()).is_err());
        assert!(data.is_file() && backup.is_file());
        meta.backup_hashes = vec![hash::sha256_bytes(b"backup")];
        meta.data_hash = Some(hash::sha256_bytes(b"data"));
        assert_eq!(delete_snapshot_files_at(&meta, dir.path()).unwrap(), 2);
        assert!(!data.exists() && !backup.exists() && foreign.is_file());
    }

    #[test]
    fn restores_values_from_a_snapshot() {
        let _guard = crate::core::registry_test_guard();
        use windows_registry::CURRENT_USER;

        let unique = format!(
            "ChipCleanSnapshotRestore-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&path).unwrap();
        key.set_string("Value", "before").unwrap();
        drop(key);

        let root = SnapshotRoot {
            hive: "HKCU".to_owned(),
            path: path.clone(),
            label: "test".to_owned(),
        };
        let meta = create_snapshot(
            "restore-test",
            std::slice::from_ref(&root),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(!meta.backups.is_empty());

        let key = CURRENT_USER.options().read().write().open(&path).unwrap();
        key.set_string("Value", "after").unwrap();
        drop(key);

        let actor = super::super::registry_policy::Actor::fixture_user();
        let bound = snapshot_restore_bound(&meta, actor.clone()).unwrap();
        let (restored, errors) =
            restore_snapshot_with(&meta, &bound, &|| Ok(actor.clone())).unwrap();
        assert_eq!(restored, 1);
        assert_eq!(errors, 0);
        let key = CURRENT_USER.open(&path).unwrap();
        assert_eq!(key.get_string("Value").unwrap(), "before");
        drop(key);

        delete_snapshot(&meta).unwrap();
        let _ = CURRENT_USER.remove_tree(&path);
    }

    #[test]
    fn captures_a_small_root() {
        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanSnapshot-{}-{}",
            std::process::id(),
            Utc::now().timestamp_micros()
        );
        let path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&path).unwrap();
        key.set_string("Test", "value").unwrap();

        let root = SnapshotRoot {
            hive: "HKCU".to_owned(),
            path: path.clone(),
            label: "test".to_owned(),
        };
        let data = capture(&[root], &AtomicBool::new(false)).unwrap();
        assert!(!data.entries.is_empty());
        assert!(
            data.entries
                .iter()
                .any(|entry| entry.values.iter().any(|value| value.name == "Test"))
        );

        drop(key);
        let _ = CURRENT_USER.remove_tree(&path);
    }
}
