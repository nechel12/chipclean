use std::time::Duration;

use crate::i18n::{self, Lang};

pub fn bytes(bytes: u64) -> String {
    bytes_in(i18n::current(), bytes)
}

fn bytes_in(lang: Lang, bytes: u64) -> String {
    let units = lang.pick(
        ["Б", "КБ", "МБ", "ГБ", "ТБ"],
        ["B", "KiB", "MiB", "GiB", "TiB"],
    );

    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }

    if unit == 0 {
        format!("{bytes} {}", units[unit])
    } else {
        format!("{value:.1} {}", units[unit])
    }
}

pub fn files(count: u64) -> String {
    files_in(i18n::current(), count)
}

fn files_in(lang: Lang, count: u64) -> String {
    match lang {
        Lang::Ru => plural(count, "файл", "файла", "файлов"),
        Lang::En => english_plural(count, "file", "files"),
    }
}

pub fn records(count: u64) -> String {
    records_in(i18n::current(), count)
}

fn records_in(lang: Lang, count: u64) -> String {
    match lang {
        Lang::Ru => plural(count, "запись", "записи", "записей"),
        Lang::En => english_plural(count, "record", "records"),
    }
}

pub fn visits(count: u64) -> String {
    visits_in(i18n::current(), count)
}

fn visits_in(lang: Lang, count: u64) -> String {
    match lang {
        Lang::Ru => plural(count, "посещение", "посещения", "посещений"),
        Lang::En => english_plural(count, "visit", "visits"),
    }
}

fn english_plural(count: u64, one: &str, many: &str) -> String {
    let word = if count == 1 { one } else { many };
    format!("{count} {word}")
}

fn plural(count: u64, one: &str, few: &str, many: &str) -> String {
    let word = if (11..=14).contains(&(count % 100)) {
        many
    } else {
        match count % 10 {
            1 => one,
            2..=4 => few,
            _ => many,
        }
    };

    format!("{count} {word}")
}

pub fn elapsed(duration: Duration) -> String {
    elapsed_in(i18n::current(), duration)
}

fn elapsed_in(lang: Lang, duration: Duration) -> String {
    if duration.as_secs() < 1 {
        format!("{} {}", duration.as_millis(), lang.pick("мс", "ms"))
    } else {
        format!("{:.1} {}", duration.as_secs_f64(), lang.pick("с", "s"))
    }
}

/// Distinguish an unavailable or incomplete target from a complete empty scan.
/// Zero-length files still count as files; blocked paths and failed reads must
/// not be represented by the same dash as an empty result.
pub fn target_scan_summary(scan: Option<&crate::core::privacy::TargetScan>) -> String {
    target_scan_summary_in(i18n::current(), scan)
}

fn target_scan_summary_in(lang: Lang, scan: Option<&crate::core::privacy::TargetScan>) -> String {
    let Some(scan) = scan else {
        return lang.pick("Не проверено", "Not scanned").to_owned();
    };
    let mut parts = Vec::new();
    if scan.files > 0 {
        parts.push(files_in(lang, scan.files));
        parts.push(bytes_in(lang, scan.bytes));
    } else if scan.bytes > 0 {
        parts.push(bytes_in(lang, scan.bytes));
    }
    if scan.history > 0 {
        parts.push(visits_in(lang, scan.history));
    }
    if scan.registry > 0 {
        parts.push(records_in(lang, scan.registry));
    }
    if scan.errors > 0 || scan.blocked_count > 0 {
        parts.push(
            lang.pick("Не полностью проверено", "Incomplete scan")
                .to_owned(),
        );
        if scan.errors > 0 {
            parts.push(format!(
                "{}: {}",
                lang.pick("Ошибок", "Errors"),
                scan.errors
            ));
        }
        if scan.blocked_count > 0 {
            parts.push(format!(
                "{}: {}",
                lang.pick("Заблокированных путей", "Blocked paths"),
                scan.blocked_count
            ));
        }
    }
    if scan.risky_count > 0 {
        parts.push(format!(
            "{}: {}",
            lang.pick("Путей для проверки", "Paths needing review"),
            scan.risky_count
        ));
    }
    if parts.is_empty() {
        lang.pick("Пусто", "Empty").to_owned()
    } else {
        parts.join(" · ")
    }
}

#[cfg(test)]
mod target_scan_tests {
    use super::*;
    use crate::core::privacy::TargetScan;
    #[test]
    fn complete_empty_zero_length_incomplete_and_unscanned_are_distinct() {
        for lang in [Lang::Ru, Lang::En] {
            let missing = target_scan_summary_in(lang, None);
            let empty = target_scan_summary_in(lang, Some(&TargetScan::default()));
            let zero = target_scan_summary_in(
                lang,
                Some(&TargetScan {
                    files: 3,
                    ..Default::default()
                }),
            );
            let partial = target_scan_summary_in(
                lang,
                Some(&TargetScan {
                    files: 3,
                    errors: 2,
                    blocked_count: 1,
                    ..Default::default()
                }),
            );
            let failed = target_scan_summary_in(
                lang,
                Some(&TargetScan {
                    errors: 1,
                    ..Default::default()
                }),
            );
            assert_ne!(missing, empty);
            assert_ne!(zero, empty);
            assert_ne!(partial, zero);
            assert_ne!(failed, empty);
            assert!(partial.contains(&files_in(lang, 3)));
            assert!(partial.contains(lang.pick("Ошибок: 2", "Errors: 2")));
            assert!(partial.contains(lang.pick("Заблокированных путей: 1", "Blocked paths: 1")));
            assert!(zero.contains(&bytes_in(lang, 0)));
            assert!(failed.contains(lang.pick("Не полностью проверено", "Incomplete scan")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_word_forms() {
        assert_eq!(files_in(Lang::Ru, 0), "0 файлов");
        assert_eq!(files_in(Lang::Ru, 1), "1 файл");
        assert_eq!(files_in(Lang::Ru, 2), "2 файла");
        assert_eq!(files_in(Lang::Ru, 5), "5 файлов");
        assert_eq!(files_in(Lang::Ru, 11), "11 файлов");
        assert_eq!(files_in(Lang::Ru, 21), "21 файл");
        assert_eq!(files_in(Lang::Ru, 111), "111 файлов");
    }

    #[test]
    fn record_word_forms() {
        assert_eq!(records_in(Lang::Ru, 0), "0 записей");
        assert_eq!(records_in(Lang::Ru, 1), "1 запись");
        assert_eq!(records_in(Lang::Ru, 2), "2 записи");
        assert_eq!(records_in(Lang::Ru, 5), "5 записей");
        assert_eq!(records_in(Lang::Ru, 11), "11 записей");
        assert_eq!(records_in(Lang::Ru, 21), "21 запись");
    }

    #[test]
    fn visit_word_forms() {
        assert_eq!(visits_in(Lang::Ru, 0), "0 посещений");
        assert_eq!(visits_in(Lang::Ru, 1), "1 посещение");
        assert_eq!(visits_in(Lang::Ru, 2), "2 посещения");
        assert_eq!(visits_in(Lang::Ru, 5), "5 посещений");
        assert_eq!(visits_in(Lang::Ru, 11), "11 посещений");
        assert_eq!(visits_in(Lang::Ru, 21), "21 посещение");
    }

    #[test]
    fn size_units() {
        assert_eq!(bytes_in(Lang::Ru, 0), "0 Б");
        assert_eq!(bytes_in(Lang::Ru, 512), "512 Б");
        assert_eq!(bytes_in(Lang::Ru, 1024), "1.0 КБ");
        assert_eq!(bytes_in(Lang::Ru, 1024 * 1024), "1.0 МБ");
    }

    #[test]
    fn english_units_and_plurals() {
        assert_eq!(bytes_in(Lang::En, 0), "0 B");
        assert_eq!(bytes_in(Lang::En, 512), "512 B");
        assert_eq!(bytes_in(Lang::En, 1024), "1.0 KiB");
        assert_eq!(bytes_in(Lang::En, 1024 * 1024), "1.0 MiB");
        for count in [0, 1, 2, 4, 11, 21, 100, u64::MAX] {
            let suffix = if count == 1 { "" } else { "s" };
            assert_eq!(files_in(Lang::En, count), format!("{count} file{suffix}"));
            assert_eq!(
                records_in(Lang::En, count),
                format!("{count} record{suffix}")
            );
            assert_eq!(visits_in(Lang::En, count), format!("{count} visit{suffix}"));
        }
    }

    #[test]
    fn elapsed_units() {
        assert_eq!(elapsed_in(Lang::Ru, Duration::from_millis(32)), "32 мс");
        assert_eq!(elapsed_in(Lang::En, Duration::from_millis(32)), "32 ms");
        assert_eq!(elapsed_in(Lang::Ru, Duration::from_millis(1200)), "1.2 с");
        assert_eq!(elapsed_in(Lang::En, Duration::from_millis(1200)), "1.2 s");
    }
}
