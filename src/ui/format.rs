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
