//! Обновление базы правил сообщества (winapp2.ini) из интернета.
//!
//! База скачивается с официального открытого репозитория сообщества
//! (MoscaDotTo/Winapp2) и сохраняется локально атомарной заменой.
//! Скачанный файл — это только данные правил; он никогда не выполняется.
//! Никакие локальные данные наружу не отправляются.

use std::{
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde_json::json;

use crate::config;
use crate::core::{fs_atomic, journal::Journal};

/// Официальный источник актуальной базы правил.
pub const WINAPP2_URL: &str =
    "https://raw.githubusercontent.com/MoscaDotTo/Winapp2/master/Winapp2.ini";

/// Верхняя граница размера базы (защита от аномального ответа).
pub const MAX_BYTES: usize = 20 * 1024 * 1024;

/// Результат успешного обновления.
#[derive(Debug)]
pub struct UpdateOutcome {
    /// Размер сохранённой базы в байтах.
    pub bytes: u64,
    pub path: PathBuf,
    pub journal_warning: Option<String>,
}

/// Скачивает свежую базу winapp2.ini и атомарно заменяет локальный файл.
pub fn download_winapp2() -> Result<UpdateOutcome> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(30)))
        .build();
    let agent = config.new_agent();
    let response = agent
        .get(WINAPP2_URL)
        .call()
        .context("не удалось подключиться к серверу базы")?;

    let status = response.status();
    if status != 200 {
        bail!("сервер ответил кодом {status}");
    }

    let mut body = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .context("не удалось прочитать ответ сервера")?;

    if body.is_empty() {
        bail!("пустой ответ сервера");
    }
    if body.len() > MAX_BYTES {
        bail!("база слишком большая (больше 20 МБ)");
    }
    validate_ini(&body)?;

    install(&config::community_db_path(), &body, |path, bytes| {
        let mut journal = Journal::open()?;
        journal.record(json!({"ts":Utc::now().to_rfc3339(),"event":"community_db_updated","source":WINAPP2_URL,"bytes":bytes,"path":path.display().to_string()}))?;
        journal.flush()
    })
}

/// The atomic rename is the commit point. A journal error afterwards is not a
/// failed install: the UI must drop previews of the previous database.
fn install(
    path: &Path,
    body: &[u8],
    record: impl FnOnce(&Path, usize) -> Result<()>,
) -> Result<UpdateOutcome> {
    fs_atomic::write_bytes_atomic(path, body)
        .with_context(|| format!("не удалось сохранить базу в {}", path.display()))?;
    let journal_warning = record(path, body.len()).err().map(|e| format!("{e:#}"));
    Ok(UpdateOutcome {
        path: path.to_owned(),
        bytes: body.len() as u64,
        journal_warning,
    })
}

/// Минимальная проверка, что ответ действительно является базой правил,
/// а не HTML-страницей ошибки или произвольным текстом.
fn validate_ini(body: &[u8]) -> Result<()> {
    let text = String::from_utf8_lossy(body);
    if text.contains("<html") || text.starts_with("404") || text.contains("Not Found") {
        bail!("ответ сервера не похож на базу правил");
    }
    if !text.contains('[') {
        bail!("в ответе нет секций базы правил");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_html_and_404_responses() {
        assert!(validate_ini(b"<html><body>Not Found</body></html>").is_err());
        assert!(validate_ini(b"404: Not Found").is_err());
        assert!(validate_ini(b"hello world").is_err());
    }

    #[test]
    fn journal_error_after_replacement_is_a_committed_warning() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("rules.ini");
        std::fs::write(&target, b"old fixture").unwrap();
        let result = install(&target, b"new fixture", |_, _| {
            anyhow::bail!("fixture journal closed")
        })
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new fixture");
        assert_eq!(result.path, target);
        assert_eq!(result.bytes, 11);
        assert!(
            result
                .journal_warning
                .unwrap()
                .contains("fixture journal closed")
        );
    }

    #[test]
    fn accepts_section_like_ini() {
        assert!(validate_ini(b"[Temporary Files]\nFileKey1=%TEMP%\\|*").is_ok());
    }
}
