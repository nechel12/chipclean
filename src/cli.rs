//! Parse once at startup. No free-form arguments are forwarded across UAC.
use crate::{core::schedule, win::launch_path::local_drive_root};
use anyhow::{Context, Result, bail};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Gui(Option<PathBuf>),
    Background { logon: bool },
    OldTask,
}

pub(crate) fn parse(args: &[OsString]) -> Result<Mode> {
    match args {
        [] => Ok(Mode::Gui(None)),
        [arg] if arg == schedule::DAILY_ARG => Ok(Mode::Background { logon: false }),
        [arg] if arg == schedule::LOGON_ARG => Ok(Mode::Background { logon: true }),
        [arg] if arg == schedule::LEGACY_ARG => Ok(Mode::OldTask),
        [flag, file] if flag == "--preview-reg" => {
            let path = Path::new(file);
            validate_preview(path)?;
            Ok(Mode::Gui(Some(path.to_owned())))
        }
        _ => bail!(
            "Unsupported arguments. Start ChipClean without arguments or with --preview-reg and one local .reg file."
        ),
    }
}

pub(crate) fn validate_preview(path: &Path) -> Result<()> {
    let _root = local_drive_root(path)?;
    let value = path.to_str().context("Unsupported .reg path encoding")?;
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("reg"))
        || value.ends_with('\\')
        || value.encode_utf16().count() > 32000
    {
        bail!("Expected one absolute local .reg file");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsStr, os::windows::ffi::OsStringExt};
    fn args(parts: &[&str]) -> Vec<OsString> {
        parts.iter().map(OsString::from).collect()
    }

    #[test]
    fn exact_modes_or_fail_before_reading_settings() {
        assert_eq!(parse(&[]).unwrap(), Mode::Gui(None));
        assert_eq!(
            parse(&args(&[schedule::DAILY_ARG])).unwrap(),
            Mode::Background { logon: false }
        );
        assert_eq!(
            parse(&args(&[schedule::LOGON_ARG])).unwrap(),
            Mode::Background { logon: true }
        );
        assert_eq!(
            parse(&args(&[schedule::LEGACY_ARG])).unwrap(),
            Mode::OldTask
        );
        let path = r"C:\Example Files\пример.REG";
        assert_eq!(
            parse(&args(&["--preview-reg", path])).unwrap(),
            Mode::Gui(Some(PathBuf::from(path)))
        );
        for parts in [
            vec!["--preview-reg"],
            vec!["--other"],
            vec![schedule::DAILY_ARG, "extra"],
            vec!["before", "--preview-reg", path],
            vec!["--preview-reg", path, "after"],
        ] {
            assert!(parse(&args(&parts)).is_err());
        }
        for file in [
            r"relative.reg",
            r"C:no.reg",
            r"\\remote\x\a.reg",
            r"\\?\C:\a.reg",
            r"C:\temp\a.reg:stream.reg",
            r"C:\temp\..\a.reg",
            r"C:\temp\.\a.reg",
            r"C:\NUL.reg",
            r"C:\file.cmd",
            r"C:\a*.reg",
            r"C:\a.reg\",
            "C:\\bad\u{0}.reg",
            "C:\\bad\nname.reg",
            r#"C:\bad"name.reg"#,
        ] {
            assert!(parse(&args(&["--preview-reg", file])).is_err(), "{file:?}");
        }
        let invalid = OsString::from_wide(&[67, 58, 92, 0xD800, 46, 114, 101, 103]);
        assert!(parse(&[OsStr::new("--preview-reg").into(), invalid]).is_err());
    }
}
