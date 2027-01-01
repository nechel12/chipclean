#[cfg(test)]
mod firefox;

use std::{
    collections::{HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use walkdir::WalkDir;
use windows_registry::Key;

use crate::{
    config,
    core::{
        community::rules::{FileExclusion, Masks},
        journal::Journal,
        registry_editor::{self, EditorHive, full_path, join_path},
        safety::{self, Risk, expand_env},
    },
};

#[derive(Debug, Clone)]
pub struct FileSpec {
    pub(crate) masks: Option<Masks>,
    pub pattern: String,
    pub recurse: bool,
}

#[derive(Debug, Clone)]
pub struct HistorySpec {
    pub pattern: String,
}

#[derive(Debug, Clone)]
pub struct RegSpec {
    pub hive: EditorHive,
    pub path: String,
    pub value: Option<String>,
    pub recurse: bool,
    pub remove_self: bool,
}

#[derive(Debug, Clone)]
pub struct DataTarget {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub group: String,
    pub warning: Option<String>,
    pub default_enabled: bool,
    pub files: Vec<FileSpec>,
    pub history: Vec<HistorySpec>,
    pub registry: Vec<RegSpec>,
    pub(crate) exclude_files: Vec<FileExclusion>,
    pub exclude_registry: Vec<String>,
}

pub(crate) const FIREFOX_MANUAL: &str = "История Firefox не изменяется. В Firefox нажмите Ctrl+Shift+Delete и выберите историю посещений; проверьте остальные флажки перед подтверждением.";

impl DataTarget {
    pub(crate) fn supports_cleanup(&self) -> bool {
        self.history.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
pub struct TargetScan {
    pub files: u64,
    pub bytes: u64,
    pub history: u64,
    pub registry: u64,
    pub registry_items: Vec<String>,
    pub risky_count: u64,
    pub risky_items: Vec<String>,
    pub blocked_count: u64,
    pub blocked_items: Vec<String>,
    pub errors: u64,
}

#[derive(Debug, Default)]
pub struct CleanReport {
    pub files: u64,
    pub bytes: u64,
    pub history: u64,
    pub registry: u64,
    pub errors: Vec<String>,
}

impl CleanReport {
    pub fn merge(&mut self, other: CleanReport) {
        self.files += other.files;
        self.bytes += other.bytes;
        self.history += other.history;
        self.registry += other.registry;
        self.errors.extend(other.errors);
    }
}

fn record_blocked(scan: &mut TargetScan, item: String) {
    scan.blocked_count += 1;
    push_preview(&mut scan.blocked_items, item);
}

fn record_risky(scan: &mut TargetScan, item: String) {
    scan.risky_count += 1;
    push_preview(&mut scan.risky_items, item);
}

fn push_preview(list: &mut Vec<String>, item: String) {
    if list.len() < safety::PREVIEW_LIMIT {
        list.push(item);
    }
}

pub fn personal_targets() -> Vec<DataTarget> {
    vec![
        target(
            "recent",
            "Недавние документы",
            "Ярлыки и история недавних файлов",
            "Система и Проводник",
            true,
            None,
            vec![file(r"%APPDATA%\Microsoft\Windows\Recent", false)],
            vec![],
        ),
        target(
            "jumplists",
            "Списки переходов",
            "Jump Lists приложений и Explorer",
            "Система и Проводник",
            true,
            None,
            vec![
                file(
                    r"%APPDATA%\Microsoft\Windows\Recent\AutomaticDestinations",
                    true,
                ),
                file(
                    r"%APPDATA%\Microsoft\Windows\Recent\CustomDestinations",
                    true,
                ),
            ],
            vec![],
        ),
        target(
            "runmru",
            "История «Выполнить»",
            "Команды, введённые в окне Win+R",
            "Система и Проводник",
            true,
            None,
            vec![],
            vec![reg_key(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\RunMRU",
            )],
        ),
        target(
            "typedpaths",
            "Введённые пути",
            "Адреса, введённые в проводнике",
            "Система и Проводник",
            true,
            None,
            vec![],
            vec![reg_key(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\TypedPaths",
            )],
        ),
        target(
            "recentdocs",
            "Список недавних документов",
            "RecentDocs в реестре пользователя",
            "Система и Проводник",
            true,
            None,
            vec![],
            vec![reg_key(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\RecentDocs",
            )],
        ),
        target(
            "search_history",
            "История поиска",
            "Поисковые запросы проводника",
            "Система и Проводник",
            true,
            None,
            vec![],
            vec![reg_key(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\WordWheelQuery",
            )],
        ),
        target(
            "notifications",
            "Кэш уведомлений",
            "База уведомлений Центра уведомлений",
            "Система и Проводник",
            false,
            Some("Уведомления могут пропасть до следующего входа в систему."),
            vec![
                file(
                    r"%LOCALAPPDATA%\Microsoft\Windows\Notifications\wpndatabase.db",
                    false,
                ),
                file(
                    r"%LOCALAPPDATA%\Microsoft\Windows\Notifications\wpndatabase.db-wal",
                    false,
                ),
                file(
                    r"%LOCALAPPDATA%\Microsoft\Windows\Notifications\wpndatabase.db-shm",
                    false,
                ),
            ],
            vec![],
        ),
        target(
            "edge_history",
            "Edge: история",
            "История посещений Microsoft Edge",
            "Браузеры",
            false,
            Some("Закройте браузер перед очисткой; активный профиль может воссоздать файл."),
            vec![
                file(r"%LOCALAPPDATA%\Microsoft\Edge\User Data\*\History", false),
                file(
                    r"%LOCALAPPDATA%\Microsoft\Edge\User Data\*\History-journal",
                    false,
                ),
                file(
                    r"%LOCALAPPDATA%\Microsoft\Edge\User Data\*\History-wal",
                    false,
                ),
                file(
                    r"%LOCALAPPDATA%\Microsoft\Edge\User Data\*\History-shm",
                    false,
                ),
            ],
            vec![],
        ),
        target(
            "edge_cookies",
            "Edge: куки",
            "Сессии сайтов Microsoft Edge",
            "Браузеры",
            false,
            Some("Все сайты потребуют повторного входа."),
            vec![
                file(
                    r"%LOCALAPPDATA%\Microsoft\Edge\User Data\*\Network\Cookies",
                    false,
                ),
                file(
                    r"%LOCALAPPDATA%\Microsoft\Edge\User Data\*\Network\Cookies-wal",
                    false,
                ),
                file(
                    r"%LOCALAPPDATA%\Microsoft\Edge\User Data\*\Network\Cookies-shm",
                    false,
                ),
            ],
            vec![],
        ),
        target(
            "chrome_history",
            "Chrome: история",
            "История посещений Google Chrome",
            "Браузеры",
            false,
            Some("Закройте браузер перед очисткой; активный профиль может воссоздать файл."),
            vec![
                file(r"%LOCALAPPDATA%\Google\Chrome\User Data\*\History", false),
                file(
                    r"%LOCALAPPDATA%\Google\Chrome\User Data\*\History-journal",
                    false,
                ),
                file(
                    r"%LOCALAPPDATA%\Google\Chrome\User Data\*\History-wal",
                    false,
                ),
                file(
                    r"%LOCALAPPDATA%\Google\Chrome\User Data\*\History-shm",
                    false,
                ),
            ],
            vec![],
        ),
        target(
            "chrome_cookies",
            "Chrome: куки",
            "Сессии сайтов Google Chrome",
            "Браузеры",
            false,
            Some("Все сайты потребуют повторного входа."),
            vec![
                file(
                    r"%LOCALAPPDATA%\Google\Chrome\User Data\*\Network\Cookies",
                    false,
                ),
                file(
                    r"%LOCALAPPDATA%\Google\Chrome\User Data\*\Network\Cookies-wal",
                    false,
                ),
                file(
                    r"%LOCALAPPDATA%\Google\Chrome\User Data\*\Network\Cookies-shm",
                    false,
                ),
            ],
            vec![],
        ),
        history_target(
            "firefox_history",
            "Firefox: история",
            "Только проверка · удаление доступно в Firefox",
            "Браузеры",
            false,
            Some(FIREFOX_MANUAL),
            vec![r"%APPDATA%\Mozilla\Firefox\Profiles\*\places.sqlite"],
        ),
        target(
            "firefox_cookies",
            "Firefox: куки",
            "Сессии сайтов Mozilla Firefox",
            "Браузеры",
            false,
            Some("Все сайты потребуют повторного входа."),
            vec![
                file(
                    r"%APPDATA%\Mozilla\Firefox\Profiles\*\cookies.sqlite",
                    false,
                ),
                file(
                    r"%APPDATA%\Mozilla\Firefox\Profiles\*\cookies.sqlite-wal",
                    false,
                ),
                file(
                    r"%APPDATA%\Mozilla\Firefox\Profiles\*\cookies.sqlite-shm",
                    false,
                ),
            ],
            vec![],
        ),
    ]
}

pub fn scan_target(target: &DataTarget) -> TargetScan {
    let mut scan = TargetScan::default();
    let mut seen = HashSet::new();
    for spec in &target.files {
        let pattern_risk = safety::classify_file_pattern(&spec.pattern);
        if pattern_risk == Risk::Blocked {
            record_blocked(&mut scan, format!("{} (путь защищён)", spec.pattern));
            continue;
        }
        match collect_files(target, spec) {
            Ok(files) => {
                for (path, size) in files {
                    if !seen.insert(path.clone()) {
                        continue;
                    }
                    let file_risk = safety::classify_file(&path);
                    if file_risk == Risk::Blocked {
                        record_blocked(&mut scan, format!("{} (путь защищён)", path.display()));
                        continue;
                    }
                    if file_risk == Risk::Outside {
                        record_risky(&mut scan, path.display().to_string());
                    }
                    scan.files += 1;
                    scan.bytes += size;
                }
            }
            Err(_) => scan.errors += 1,
        }
    }
    for spec in &target.history {
        let (visits, errors) = scan_history(spec);
        scan.history += visits;
        scan.errors += errors;
    }
    for spec in &target.registry {
        let risk = safety::classify_registry(spec.hive, &spec.path, spec.remove_self);
        if risk == Risk::Blocked {
            record_blocked(
                &mut scan,
                format!("{} (раздел защищён)", full_path(spec.hive, &spec.path)),
            );
            continue;
        }
        match scan_registry(spec, &target.exclude_registry) {
            Ok((count, items)) => {
                scan.registry += count;
                if risk == Risk::Outside {
                    scan.risky_count += count;
                    for item in &items {
                        push_preview(&mut scan.risky_items, item.clone());
                    }
                }
                let remaining = REGISTRY_PREVIEW_LIMIT.saturating_sub(scan.registry_items.len());
                scan.registry_items
                    .extend(items.into_iter().take(remaining));
            }
            Err(_) => scan.errors += 1,
        }
    }
    scan
}

pub fn clean_target(target: &DataTarget) -> CleanReport {
    if !super::community_state::CAN_APPLY_RULES && target.id.starts_with("winapp2-") {
        return CleanReport {
            errors: vec!["Очистка базы сообщества временно отключена: только проверка.".into()],
            ..Default::default()
        };
    }
    if !target.supports_cleanup() {
        return CleanReport {
            errors: vec![FIREFOX_MANUAL.into()],
            ..Default::default()
        };
    }
    let mut report = CleanReport::default();
    let mut seen = HashSet::new();
    for spec in &target.files {
        if safety::classify_file_pattern(&spec.pattern) == Risk::Blocked {
            report
                .errors
                .push(format!("{}: защищённый путь пропущен", spec.pattern));
            continue;
        }
        match collect_files(target, spec) {
            Ok(files) => {
                for (path, size) in files {
                    if !seen.insert(path.clone()) {
                        continue;
                    }
                    if safety::classify_file(&path) == Risk::Blocked {
                        report
                            .errors
                            .push(format!("{}: защищённый путь пропущен", path.display()));
                        continue;
                    }
                    let Ok(meta) = fs::symlink_metadata(&path) else {
                        report
                            .errors
                            .push(format!("{}: нет доступа", path.display()));
                        continue;
                    };
                    if !meta.file_type().is_file() {
                        continue;
                    }
                    match fs::remove_file(&path) {
                        Ok(()) => {
                            report.files += 1;
                            report.bytes += size;
                        }
                        Err(err) => report.errors.push(format!("{}: {err}", path.display())),
                    }
                }
            }
            Err(err) => report.errors.push(err.to_string()),
        }
    }

    for spec in &target.registry {
        if safety::classify_registry(spec.hive, &spec.path, spec.remove_self) == Risk::Blocked {
            report.errors.push(format!(
                "{}: защищённый раздел пропущен",
                full_path(spec.hive, &spec.path)
            ));
            continue;
        }
        let (deleted, errors) = clean_registry(spec, &target.exclude_registry);
        report.registry += deleted;
        report.errors.extend(errors);
    }

    if let Some(err) = journal(json!({
        "ts": chrono::Utc::now().to_rfc3339(),
        "event": "privacy_clean",
        "target": target.id,
        "files": report.files,
        "bytes": report.bytes,
        "history": report.history,
        "registry": report.registry,
        "errors": report.errors.len(),
    })) {
        report
            .errors
            .push(format!("не удалось записать журнал: {err}"));
    }
    report
}

pub fn expand_pattern(pattern: &str) -> Vec<PathBuf> {
    let expanded = expand_env(pattern);
    if expanded.contains('*') || expanded.contains('?') {
        let pattern = expanded.replace('\\', "/");
        return glob::glob(&pattern)
            .map(|entries| entries.filter_map(|entry| entry.ok()).collect())
            .unwrap_or_default();
    }
    let path = PathBuf::from(expanded);
    path.exists().then_some(path).into_iter().collect()
}

fn collect_files(target: &DataTarget, spec: &FileSpec) -> Result<Vec<(PathBuf, u64)>> {
    if let Some(masks) = &spec.masks {
        return collect_rule_files(&spec.pattern, masks, spec.recurse, &target.exclude_files);
    }
    let mut files = Vec::new();
    let expanded = expand_env(&spec.pattern).replace('/', "\\");
    if let Some((base, mask)) = split_dir_mask(&expanded) {
        let base_path = PathBuf::from(base);
        if base_path.is_dir()
            && let Ok(pattern) = glob::Pattern::new(&mask.to_lowercase())
        {
            let walker = if spec.recurse {
                WalkDir::new(&base_path).follow_root_links(false)
            } else {
                WalkDir::new(&base_path)
                    .max_depth(1)
                    .follow_root_links(false)
            };
            for entry in walker.into_iter().filter_map(|entry| entry.ok()) {
                let path = entry.path();
                if !entry.file_type().is_file() {
                    continue;
                }
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                if !pattern.matches(&name) || is_excluded(path, &target.exclude_files) {
                    continue;
                }
                let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
                files.push((path.to_path_buf(), size));
            }
        }
        return Ok(files);
    }

    for root in expand_pattern(&spec.pattern) {
        if root.is_file() {
            if !is_excluded(&root, &target.exclude_files) {
                let size = fs::metadata(&root).map(|meta| meta.len()).unwrap_or(0);
                files.push((root, size));
            }
            continue;
        }
        if !root.is_dir() {
            continue;
        }
        let walker = if spec.recurse {
            WalkDir::new(&root).follow_root_links(false)
        } else {
            WalkDir::new(&root).max_depth(1).follow_root_links(false)
        };
        for entry in walker.into_iter().filter_map(|entry| entry.ok()) {
            let path = entry.path();
            if !entry.file_type().is_file() || is_excluded(path, &target.exclude_files) {
                continue;
            }
            let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            files.push((path.to_path_buf(), size));
        }
    }
    Ok(files)
}

// A Winapp2 FileKey always consists of a DIRECTORY followed by FILENAME masks.
// A directory whose name matches a file mask is not another cleaning root.
fn collect_rule_files(
    directory: &str,
    masks: &Masks,
    recurse: bool,
    excludes: &[FileExclusion],
) -> Result<Vec<(PathBuf, u64)>> {
    let mut out = Vec::new();
    let mut visited = 0usize;
    for root in rule_roots(directory, false)? {
        let meta = fs::symlink_metadata(&root)?;
        if !meta.is_dir() || reparse(&meta) || is_excluded(&root, excludes) {
            continue;
        }
        let mut walk = WalkDir::new(&root)
            .min_depth(1)
            .follow_links(false)
            .follow_root_links(false);
        if !recurse {
            walk = walk.max_depth(1);
        }
        let mut entries = walk.into_iter();
        while let Some(entry) = entries.next() {
            visited += 1;
            if visited > RULE_VISIT_LIMIT || out.len() >= RULE_VISIT_LIMIT {
                bail!("Слишком много объектов в правиле; проверка остановлена");
            }
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            if reparse(&meta) || is_excluded(entry.path(), excludes) {
                if entry.file_type().is_dir() {
                    entries.skip_current_dir();
                }
                continue;
            }
            if meta.is_file() && entry.file_name().to_str().is_some_and(|n| masks.matches(n)) {
                out.push((entry.into_path(), meta.len()));
            }
        }
    }
    Ok(out)
}

// Do not ask a glob engine to enumerate inside an unchecked wildcard ancestor.
// This bounds and filters the read-only preview; mutation has a separate gate.
const RULE_VISIT_LIMIT: usize = 200_000;
pub(super) fn rule_roots(pattern: &str, detect_files: bool) -> Result<Vec<PathBuf>> {
    let (drive, rest) = pattern
        .split_at_checked(3)
        .context("Некорректный абсолютный путь")?;
    if !drive.as_bytes()[0].is_ascii_alphabetic() || !drive.ends_with(":\\") {
        bail!("Недопустимый корень пути");
    }
    let mut roots = vec![PathBuf::from(drive)];
    let mut visits = 0usize;
    let mut components = rest.split('\\').peekable();
    while let Some(part) = components.next() {
        let mut next = Vec::new();
        let want_dir = components.peek().is_some() || !detect_files;
        let mut inspect = |p: PathBuf| -> Result<()> {
            match fs::symlink_metadata(&p) {
                Ok(m) if !reparse(&m) && (m.is_dir() || (!want_dir && m.is_file())) => next.push(p),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            Ok(())
        };
        for root in roots {
            if part.contains(['*', '?']) {
                let mask = glob::Pattern::new(&part.to_lowercase())?;
                for entry in fs::read_dir(root)? {
                    count_rule_entry(&mut visits)?;
                    let entry = entry?;
                    if entry
                        .file_name()
                        .to_str()
                        .is_some_and(|s| mask.matches(&s.to_lowercase()))
                    {
                        inspect(entry.path())?;
                    }
                }
            } else {
                count_rule_entry(&mut visits)?;
                inspect(root.join(part))?;
            }
        }
        roots = next;
    }
    Ok(roots)
}

fn count_rule_entry(n: &mut usize) -> Result<()> {
    *n += 1;
    if *n > RULE_VISIT_LIMIT {
        bail!("Слишком много объектов в правиле; проверка остановлена");
    }
    Ok(())
}

fn reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0
}

fn split_dir_mask(pattern: &str) -> Option<(String, String)> {
    if !pattern.contains('*') && !pattern.contains('?') {
        return None;
    }
    let (base, mask) = pattern.rsplit_once('\\')?;
    if base.is_empty() || base.contains('*') || base.contains('?') {
        return None;
    }
    if !mask.contains('*') && !mask.contains('?') {
        return None;
    }
    Some((base.to_owned(), mask.to_owned()))
}

fn scan_history(spec: &HistorySpec) -> (u64, u64) {
    let mut visits = 0;
    let mut errors = 0;
    let paths = match history_candidates(&spec.pattern) {
        Ok(p) => p,
        Err(err) => {
            tracing::warn!(%err,"cannot enumerate Firefox profiles");
            return (0, 1);
        }
    };
    for path in paths {
        match count_visits(&path) {
            Ok(count) => visits += count,
            Err(err) => {
                tracing::warn!(path=%path.display(),%err,"failed to scan Firefox history");
                errors += 1;
            }
        }
    }
    (visits, errors)
}

fn history_candidates(pattern: &str) -> Result<Vec<PathBuf>> {
    use std::os::windows::fs::MetadataExt;
    fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
        match fs::symlink_metadata(path) {
            Ok(m) if m.file_attributes() & 0x400 != 0 => {
                bail!("Ссылки или точки повторного анализа в пути профиля не поддерживаются")
            }
            Ok(m) => Ok(Some(m)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("Не удалось проверить {}", path.display())),
        }
    }
    fn db(path: PathBuf) -> Result<Option<PathBuf>> {
        match metadata(&path)? {
            None => Ok(None),
            Some(m) if m.is_file() => Ok(Some(path)),
            Some(_) => bail!("Ожидался файл базы: {}", path.display()),
        }
    }
    let resolved = expand_env(pattern);
    if pattern.starts_with('%') && resolved == pattern {
        bail!("Не удалось определить каталог профилей Firefox");
    }
    let path = Path::new(&resolved);
    if !path.is_absolute() {
        bail!("Ожидался полный путь");
    }
    let (parent, search) = if let Some(root) = resolved.strip_suffix(r"\*\places.sqlite") {
        (Path::new(root), true)
    } else if resolved.contains(['*', '?']) {
        bail!("Неподдерживаемая маска профилей");
    } else {
        (path.parent().context("Нет каталога для базы")?, false)
    };
    let components: Vec<_> = parent.ancestors().collect();
    for p in components.into_iter().rev() {
        match metadata(p)? {
            Some(m) if m.is_dir() => {}
            None => return Ok(vec![]),
            Some(_) => bail!("Путь профиля не является каталогом: {}", p.display()),
        }
    }
    if !search {
        return Ok(db(path.to_owned())?.into_iter().collect());
    }
    let mut found = vec![];
    for (i, entry) in fs::read_dir(parent)?.enumerate() {
        if i >= 4096 {
            bail!("Слишком много каталогов профилей Firefox");
        }
        let entry = entry?;
        if metadata(&entry.path())?.is_some_and(|m| m.is_dir())
            && let Some(file) = db(entry.path().join("places.sqlite"))?
        {
            found.push(file);
        }
    }
    Ok(found)
}

// A plain READ_ONLY SQLite connection can still open or create shared-memory
// files in WAL mode. Only read an immutable, apparently closed standalone DB;
// the result is an estimate, never an authorization to write the profile.
fn count_visits(path: &Path) -> Result<u64> {
    use std::{fmt::Write as _, os::windows::fs::MetadataExt};
    let standalone = || -> Result<()> {
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut p = path.as_os_str().to_os_string();
            p.push(suffix);
            if Path::new(&p).try_exists()? {
                bail!("Закройте Firefox: найдены рабочие файлы SQLite");
            }
        }
        Ok(())
    };
    if !path.is_absolute() {
        bail!("Ожидался полный локальный путь");
    }
    for component in path.ancestors() {
        if fs::symlink_metadata(component)?.file_attributes() & 0x400 != 0 {
            bail!("Переходы по ссылкам не поддерживаются");
        }
    }
    let raw = path.to_str().context("Путь к базе не является Unicode")?;
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(raw).replace('\\', "/");
    if !raw.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        || raw.as_bytes().get(1..3) != Some(b":/")
    {
        bail!("Сетевой или специальный путь не поддерживается");
    }
    let mut uri = String::from("file:///");
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~:".contains(&b) {
            uri.push(b as char);
        } else {
            write!(uri, "%{b:02X}")?;
        }
    }
    uri.push_str("?mode=ro&immutable=1");
    standalone()?;
    let before = fs::metadata(path)?;
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(2))?;
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM moz_historyvisits", [], |r| r.get(0))?;
    drop(conn);
    standalone()?;
    let after = fs::metadata(path)?;
    if before.len() != after.len()
        || before.last_write_time() != after.last_write_time()
        || before.creation_time() != after.creation_time()
    {
        bail!("База изменилась во время проверки");
    }
    Ok(count.max(0) as u64)
}

const MAX_REGISTRY_KEYS: usize = 20_000;
const MAX_REGISTRY_OBJECTS: usize = 50_000;
const REGISTRY_PREVIEW_LIMIT: usize = 200;

#[derive(Default)]
struct RegistryPreview {
    count: u64,
    items: Vec<String>,
}

impl RegistryPreview {
    fn add(&mut self, item: String) {
        if self.is_full() {
            return;
        }
        self.count += 1;
        if self.items.len() < REGISTRY_PREVIEW_LIMIT {
            self.items.push(item);
        }
    }

    fn is_full(&self) -> bool {
        self.count >= MAX_REGISTRY_OBJECTS as u64
    }
}

fn scan_registry(spec: &RegSpec, excludes: &[String]) -> Result<(u64, Vec<String>)> {
    if is_excluded_registry(spec, excludes) {
        return Ok((0, Vec::new()));
    }
    let mut preview = RegistryPreview::default();
    if spec.remove_self {
        if has_excluded_descendant(spec.hive, &spec.path, excludes) {
            return Ok((0, Vec::new()));
        }
        for (path, key) in collect_registry_keys(spec.hive, &spec.path, true, excludes) {
            if preview.is_full() {
                break;
            }
            preview.add(format!("{} (раздел)", full_path(spec.hive, &path)));
            add_key_values(&mut preview, spec.hive, &path, &key);
        }
    } else {
        for (path, key) in collect_registry_keys(spec.hive, &spec.path, spec.recurse, excludes) {
            if preview.is_full() {
                break;
            }
            if let Some(value) = &spec.value {
                if key.get_value(value).is_ok() {
                    preview.add(registry_value_path(spec.hive, &path, value));
                }
            } else {
                add_key_values(&mut preview, spec.hive, &path, &key);
            }
        }
    }
    Ok((preview.count, preview.items))
}

fn clean_registry(spec: &RegSpec, excludes: &[String]) -> (u64, Vec<String>) {
    if !matches!(spec.hive, EditorHive::Hkcu | EditorHive::Hklm) {
        return (
            0,
            vec!["очистка поддерживается только для HKCU и HKLM".to_owned()],
        );
    }
    if is_excluded_registry(spec, excludes) {
        return (0, Vec::new());
    }
    if spec.remove_self {
        if has_excluded_descendant(spec.hive, &spec.path, excludes) {
            return (
                0,
                vec![format!(
                    "{}: раздел не удалён, потому что содержит исключённые подключи",
                    full_path(spec.hive, &spec.path)
                )],
            );
        }
        let count = scan_registry(spec, excludes)
            .map(|(count, _)| count)
            .unwrap_or(0);
        if registry_editor::open_key(spec.hive, &spec.path).is_err() {
            return (0, Vec::new());
        }
        return match registry_editor::delete_key(spec.hive, &spec.path, &config::backups_dir()) {
            Ok(_) => (count, Vec::new()),
            Err(err) => (0, vec![format!("{}: {err}", spec.path)]),
        };
    }

    let items = collect_value_deletions(spec, excludes);
    if items.is_empty() {
        return (0, Vec::new());
    }
    if let Err(err) =
        registry_editor::backup_key_to(spec.hive, &spec.path, &config::backups_dir(), false)
    {
        return (0, vec![format!("{}: {err}", spec.path)]);
    }

    let mut deleted = 0;
    let mut errors = Vec::new();
    for (path, name) in items {
        match registry_editor::remove_value_raw(spec.hive, &path, &name) {
            Ok(()) => deleted += 1,
            Err(err) => errors.push(format!(
                "{}: {err}",
                registry_value_path(spec.hive, &path, &name)
            )),
        }
    }
    (deleted, errors)
}

fn collect_value_deletions(spec: &RegSpec, excludes: &[String]) -> Vec<(String, String)> {
    let mut items = Vec::new();
    for (path, key) in collect_registry_keys(spec.hive, &spec.path, spec.recurse, excludes) {
        if items.len() >= MAX_REGISTRY_OBJECTS {
            break;
        }
        if let Some(value) = &spec.value {
            if key.get_value(value).is_ok() {
                items.push((path, value.clone()));
            }
        } else if let Ok(values) = key.values() {
            for (name, _) in values {
                if items.len() >= MAX_REGISTRY_OBJECTS {
                    break;
                }
                items.push((path.clone(), name));
            }
        }
    }
    items
}

fn collect_registry_keys(
    hive: EditorHive,
    root: &str,
    recurse: bool,
    excludes: &[String],
) -> Vec<(String, Key)> {
    let mut keys = Vec::new();
    let mut queue = VecDeque::from([root.to_owned()]);
    let mut visited = HashSet::new();
    while let Some(path) = queue.pop_front() {
        if keys.len() >= MAX_REGISTRY_KEYS || !visited.insert(path.clone()) {
            break;
        }
        if is_excluded_registry_path(hive, &path, excludes) {
            continue;
        }
        let Ok(key) = registry_editor::open_key(hive, &path) else {
            continue;
        };
        if recurse && let Ok(children) = key.keys() {
            for child in children {
                queue.push_back(join_path(&path, &child));
            }
        }
        keys.push((path, key));
    }
    keys
}

fn add_key_values(preview: &mut RegistryPreview, hive: EditorHive, path: &str, key: &Key) {
    let Ok(values) = key.values() else {
        return;
    };
    for (name, _) in values {
        if preview.is_full() {
            break;
        }
        preview.add(registry_value_path(hive, path, &name));
    }
}

fn registry_value_path(hive: EditorHive, path: &str, name: &str) -> String {
    let label = if name.is_empty() {
        "(По умолчанию)"
    } else {
        name
    };
    format!("{}\\{label}", full_path(hive, path))
}

fn has_excluded_descendant(hive: EditorHive, root: &str, excludes: &[String]) -> bool {
    let root = full_path(hive, root).trim_end_matches('\\').to_lowercase();
    let prefix = format!("{root}\\");
    excludes.iter().any(|exclude| {
        let exclude = exclude.trim().trim_end_matches('\\').to_lowercase();
        exclude.starts_with(&prefix)
    })
}

fn is_excluded(path: &Path, excludes: &[FileExclusion]) -> bool {
    if path.to_str().is_none() {
        return true;
    }
    if excludes.is_empty() {
        return false;
    }
    // Never approximate an exclusion if either Win32 spelling can't be read.
    let Some((long, short)) = windows_spellings(path) else {
        return true;
    };
    excludes.iter().any(|rule| rule.protects(&long, &short))
}

fn windows_spellings(path: &Path) -> Option<(String, String)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::Storage::FileSystem::{GetLongPathNameW, GetShortPathNameW},
        core::PCWSTR,
    };
    let encoded: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let raw = PCWSTR(encoded.as_ptr());
    let spelling = |long: bool| {
        let mut buffer = vec![0u16; 512];
        loop {
            let n = unsafe {
                if long {
                    GetLongPathNameW(raw, Some(&mut buffer))
                } else {
                    GetShortPathNameW(raw, Some(&mut buffer))
                }
            } as usize;
            if n == 0 || n > 32768 {
                return None;
            }
            if n < buffer.len() {
                return String::from_utf16(&buffer[..n]).ok();
            }
            buffer.resize(n.checked_add(1)?, 0);
        }
    };
    Some((spelling(true)?, spelling(false)?))
}

fn is_excluded_registry(spec: &RegSpec, excludes: &[String]) -> bool {
    is_excluded_registry_path(spec.hive, &spec.path, excludes)
}

fn is_excluded_registry_path(hive: EditorHive, path: &str, excludes: &[String]) -> bool {
    let full = full_path(hive, path).trim_end_matches('\\').to_lowercase();
    excludes.iter().any(|exclude| {
        let exclude = exclude.trim().trim_end_matches('\\').to_lowercase();
        if exclude.is_empty() {
            return false;
        }
        full == exclude || full.starts_with(&format!("{exclude}\\"))
    })
}

fn file(pattern: &str, recurse: bool) -> FileSpec {
    FileSpec {
        masks: None,
        pattern: pattern.to_owned(),
        recurse,
    }
}

fn history_spec(pattern: &str) -> HistorySpec {
    HistorySpec {
        pattern: pattern.to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
fn history_target(
    id: &str,
    title: &str,
    summary: &str,
    group: &str,
    default_enabled: bool,
    warning: Option<&str>,
    patterns: Vec<&str>,
) -> DataTarget {
    let mut target = target(
        id,
        title,
        summary,
        group,
        default_enabled,
        warning,
        Vec::new(),
        Vec::new(),
    );
    target.history = patterns.into_iter().map(history_spec).collect();
    target
}

fn reg_key(path: &str) -> RegSpec {
    RegSpec {
        hive: EditorHive::Hkcu,
        path: path.to_owned(),
        value: None,
        recurse: true,
        remove_self: true,
    }
}

#[allow(clippy::too_many_arguments)]
fn target(
    id: &str,
    title: &str,
    summary: &str,
    group: &str,
    default_enabled: bool,
    warning: Option<&str>,
    files: Vec<FileSpec>,
    registry: Vec<RegSpec>,
) -> DataTarget {
    DataTarget {
        id: id.to_owned(),
        title: title.to_owned(),
        summary: summary.to_owned(),
        group: group.to_owned(),
        warning: warning.map(str::to_owned),
        default_enabled,
        files,
        history: Vec::new(),
        registry,
        exclude_files: Vec::new(),
        exclude_registry: Vec::new(),
    }
}

fn journal(event: serde_json::Value) -> Option<String> {
    match Journal::open() {
        Ok(mut journal) => journal
            .record(event)
            .and_then(|()| journal.flush())
            .err()
            .map(|err| {
                tracing::warn!(%err, "failed to write privacy journal event");
                err.to_string()
            }),
        Err(err) => {
            tracing::warn!(%err, "failed to open operations journal");
            Some(err.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_only_verified_user_temp() {
        let pattern = r"%TEMP%\ChipCleanTest";
        let expanded = expand_env(pattern);
        if let Some(temp) = crate::win::paths::user_temp() {
            assert_eq!(expanded, format!(r"{}\ChipCleanTest", temp.display()));
        } else {
            // CI can put TEMP outside the ordinary user Temp. An unresolved
            // placeholder is the intended fail-closed result in that case.
            assert_eq!(expanded, pattern);
            assert_ne!(safety::classify_file_pattern(pattern), Risk::Safe);
        }
    }

    #[test]
    fn target_scan_finds_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        fs::write(&path, b"data").unwrap();
        let target = target(
            "test",
            "Test",
            "Test",
            "Test",
            true,
            None,
            vec![file(&path.display().to_string(), false)],
            vec![],
        );
        let scan = scan_target(&target);
        assert_eq!(scan.files, 1);
        assert_eq!(scan.bytes, 4);
    }

    #[test]
    fn missing_history_is_distinct_from_unusable_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let pattern = format!(r"{}\*\places.sqlite", tmp.path().display());
        assert_eq!(scan_history(&history_spec(&pattern)), (0, 0));
        fs::create_dir_all(tmp.path().join("profile").join("places.sqlite")).unwrap();
        assert_eq!(scan_history(&history_spec(&pattern)), (0, 1));
    }

    #[test]
    fn closed_fixture_reads_without_sidecars_and_live_sidecar_blocks_preview() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Profile #1 %");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("places.sqlite");
        let c = Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE moz_historyvisits(id INTEGER);INSERT INTO moz_historyvisits VALUES(1)",
        )
        .unwrap();
        drop(c);
        assert_eq!(count_visits(&path).unwrap(), 1);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let side = dir.join("places.sqlite-wal");
        fs::write(&side, b"fixture marker").unwrap();
        assert!(count_visits(&path).is_err());
        assert_eq!(fs::read(&side).unwrap(), b"fixture marker");
    }

    #[test]
    fn firefox_history_is_never_opened_for_writing_by_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("places.sqlite");
        let input = b"fixture placeholder, not a live browser profile";
        fs::write(&path, input).unwrap();
        let pattern = path.display().to_string();
        let target = history_target(
            "firefox_history",
            "Fixture",
            "Fixture",
            "Fixture",
            false,
            None,
            vec![pattern.as_str()],
        );
        assert!(!target.supports_cleanup());
        let report = clean_target(&target);
        assert_eq!(report.history, 0);
        assert_eq!(report.errors, [FIREFOX_MANUAL]);
        assert_eq!(fs::read(path).unwrap(), input);
    }

    #[test]
    fn refuses_to_clean_a_foreign_sqlite_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("foreign.sqlite");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT);")
            .unwrap();
        drop(conn);

        let pattern = path.display().to_string();
        let target = history_target(
            "test",
            "Test",
            "Test",
            "Test",
            true,
            None,
            vec![pattern.as_str()],
        );
        let report = clean_target(&target);
        assert_eq!(report.history, 0);
        assert_eq!(report.errors.len(), 1);
        assert!(path.exists());
    }

    #[test]
    fn cleans_a_file_and_registry_value() {
        use windows_registry::CURRENT_USER;

        let _guard = crate::core::registry_test_guard();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("personal.dat");
        fs::write(&path, b"personal").unwrap();
        let unique = format!(
            "ChipCleanPrivacy-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        );
        let key_path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&key_path).unwrap();
        key.set_string("Value", "test").unwrap();
        let target = target(
            "test",
            "Test",
            "Test",
            "Test",
            true,
            None,
            vec![file(&path.display().to_string(), false)],
            vec![RegSpec {
                hive: EditorHive::Hkcu,
                path: key_path.clone(),
                value: Some("Value".to_owned()),
                recurse: false,
                remove_self: false,
            }],
        );

        let report = clean_target(&target);
        assert_eq!(report.files, 1);
        assert_eq!(report.registry, 1);
        assert!(!path.exists());
        assert!(key.get_value("Value").is_err());

        drop(key);
        let _ = CURRENT_USER.remove_tree(&key_path);
    }

    #[test]
    fn deletes_all_values_without_removing_the_key() {
        use windows_registry::CURRENT_USER;

        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanPrivacyAll-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        );
        let key_path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&key_path).unwrap();
        key.set_string("One", "1").unwrap();
        key.set_string("Two", "2").unwrap();
        let target = target(
            "test",
            "Test",
            "Test",
            "Test",
            true,
            None,
            vec![],
            vec![RegSpec {
                hive: EditorHive::Hkcu,
                path: key_path.clone(),
                value: None,
                recurse: false,
                remove_self: false,
            }],
        );

        let scan = scan_target(&target);
        assert_eq!(scan.registry, 2);
        assert_eq!(scan.registry_items.len(), 2);

        let report = clean_target(&target);
        assert_eq!(report.registry, 2);
        assert!(report.errors.is_empty());
        assert!(key.get_value("One").is_err());
        assert!(key.get_value("Two").is_err());
        assert!(CURRENT_USER.open(&key_path).is_ok());

        drop(key);
        let _ = CURRENT_USER.remove_tree(&key_path);
    }

    #[test]
    fn recurses_into_subkeys_for_a_specific_value() {
        use windows_registry::CURRENT_USER;

        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanPrivacyRecurse-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        );
        let key_path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&key_path).unwrap();
        key.set_string("Target", "root").unwrap();
        let child = key.create("Child").unwrap();
        child.set_string("Target", "child").unwrap();
        child.set_string("Keep", "1").unwrap();
        let target = target(
            "test",
            "Test",
            "Test",
            "Test",
            true,
            None,
            vec![],
            vec![RegSpec {
                hive: EditorHive::Hkcu,
                path: key_path.clone(),
                value: Some("Target".to_owned()),
                recurse: true,
                remove_self: false,
            }],
        );

        let scan = scan_target(&target);
        assert_eq!(scan.registry, 2);

        let report = clean_target(&target);
        assert_eq!(report.registry, 2);
        assert!(key.get_value("Target").is_err());
        assert!(child.get_value("Target").is_err());
        assert!(child.get_value("Keep").is_ok());

        drop(child);
        drop(key);
        let _ = CURRENT_USER.remove_tree(&key_path);
    }

    #[test]
    fn remove_self_refuses_to_delete_the_key_tree() {
        use windows_registry::CURRENT_USER;

        let _guard = crate::core::registry_test_guard();
        let unique = format!(
            "ChipCleanPrivacyTree-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        );
        let key_path = format!(r"Software\{unique}");
        let key = CURRENT_USER.create(&key_path).unwrap();
        key.set_string("One", "1").unwrap();
        let child = key.create("Child").unwrap();
        child.set_string("Keep", "1").unwrap();
        drop(child);
        drop(key);

        let target = target(
            "test",
            "Test",
            "Test",
            "Test",
            true,
            None,
            vec![],
            vec![RegSpec {
                hive: EditorHive::Hkcu,
                path: key_path.clone(),
                value: None,
                recurse: true,
                remove_self: true,
            }],
        );

        let scan = scan_target(&target);
        assert_eq!(scan.registry, 4);

        let report = clean_target(&target);
        assert_eq!(report.registry, 0);
        assert!(!report.errors.is_empty());
        let parent = CURRENT_USER.open(&key_path).unwrap();
        assert_eq!(parent.get_string("One").unwrap(), "1");
        let child = parent.open("Child").unwrap();
        assert_eq!(child.get_string("Keep").unwrap(), "1");
        drop(child);
        drop(parent);
        let _ = CURRENT_USER.remove_tree(&key_path);
    }

    #[test]
    fn splits_trailing_mask_from_directory() {
        assert_eq!(
            split_dir_mask(r"C:\App\cache\*.log"),
            Some((r"C:\App\cache".to_owned(), "*.log".to_owned()))
        );
        assert_eq!(split_dir_mask(r"C:\App\cache"), None);
        assert_eq!(split_dir_mask(r"C:\*\cache\*.log"), None);
    }

    #[test]
    fn recurse_mask_walks_subdirectories() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.log"), b"a").unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("b.log"), b"b").unwrap();
        fs::write(sub.join("c.txt"), b"c").unwrap();

        let target = target(
            "test",
            "Test",
            "Test",
            "Test",
            true,
            None,
            vec![file(&format!("{}\\*.log", dir.path().display()), true)],
            vec![],
        );
        let files = collect_files(&target, &target.files[0]).unwrap();
        let names: Vec<String> = files
            .iter()
            .map(|(path, _)| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files.len(), 2);
        assert!(names.contains(&"a.log".to_owned()));
        assert!(names.contains(&"b.log".to_owned()));
    }

    #[test]
    fn non_recurse_mask_stays_top_level() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.log"), b"a").unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("b.log"), b"b").unwrap();

        let target = target(
            "test",
            "Test",
            "Test",
            "Test",
            true,
            None,
            vec![file(&format!("{}\\*.log", dir.path().display()), false)],
            vec![],
        );
        let files = collect_files(&target, &target.files[0]).unwrap();
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn community_scans_only_named_files_in_approved_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("profiles");
        let profile = parent.join("one");
        let protected = profile.join("prefs");
        fs::create_dir_all(&protected).unwrap();
        fs::create_dir(profile.join("folder.log")).unwrap();
        for path in [
            parent.join("not-in-profile.log"),
            profile.join("one.log"),
            profile.join("two.tmp"),
            profile.join("keep.log"),
            protected.join("private.log"),
            profile.join("folder.log").join("not-a-match.txt"),
        ] {
            fs::write(path, b"fixture").unwrap();
        }
        let value = format!("{}\\*|*.log;*.tmp|RECURSE", parent.display());
        let (dir, masks, recurse) =
            crate::core::community::rules::file_rule(&value, &|_| None).unwrap();
        let exclusions = [
            FileExclusion::parse(&format!("PATH|{}\\|*", protected.display()), &|_| None).unwrap(),
            FileExclusion::parse(&format!("FILE|{}\\|keep.log", profile.display()), &|_| None)
                .unwrap(),
        ];
        let mut found: Vec<_> = collect_rule_files(&dir, &masks, recurse, &exclusions)
            .unwrap()
            .into_iter()
            .map(|(p, _)| p.file_name().unwrap().to_os_string())
            .collect();
        found.sort();
        assert_eq!(found, ["one.log", "two.tmp"]);
    }

    #[test]
    fn exclude_mask_protects_a_file() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("keep.log"), b"k").unwrap();
        fs::write(dir.path().join("drop.log"), b"d").unwrap();

        let mut target = target(
            "test",
            "Test",
            "Test",
            "Test",
            true,
            None,
            vec![file(&format!("{}\\*.log", dir.path().display()), true)],
            vec![],
        );
        target.exclude_files = vec![
            FileExclusion::parse(&format!("FILE|{}|keep.log", dir.path().display()), &|_| {
                None
            })
            .unwrap(),
        ];
        let files = collect_files(&target, &target.files[0]).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(
            files[0].0.file_name().unwrap().to_string_lossy(),
            "drop.log"
        );
    }
}
