//! The subset of Winapp2 file rules ChipClean can evaluate without widening scope.
use glob::{MatchOptions, Pattern};

#[derive(Debug, Clone)]
pub(crate) struct Masks(Vec<Pattern>);

impl Masks {
    fn parse(raw: &str) -> Option<Self> {
        let masks: Option<Vec<_>> = raw
            .split(';')
            .map(|mask| {
                // Winapp2 masks name a file, never a path. Reject rather than let
                // Rust's glob language reinterpret a literal Win32 filename.
                if mask.is_empty()
                    || mask.trim() != mask
                    || mask.ends_with([' ', '.'])
                    || mask
                        .chars()
                        .any(|c| c.is_control() || r#"<>:"/\|[]%"#.contains(c))
                    || mask.contains("**")
                {
                    return None;
                }
                let mask = if mask == "*.*" { "*" } else { mask };
                Pattern::new(&mask.to_lowercase()).ok()
            })
            .collect();
        Some(Self(masks?))
    }

    pub(crate) fn matches(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        self.0.iter().any(|p| p.matches(&name))
    }
}

/// Only accept an ordinary, absolute drive path. Expansion inputs have already
/// been resolved through known Windows folders, not process-controlled variables.
pub(crate) fn directory(raw: &str, resolve: &impl Fn(&str) -> Option<String>) -> Option<String> {
    if raw.trim() != raw || raw.contains('/') {
        return None;
    }
    let expanded = if let Some(after) = raw.strip_prefix('%') {
        let (var, rest) = after.split_once('%')?;
        if rest.contains('%') || (!rest.is_empty() && !rest.starts_with('\\')) {
            return None;
        }
        format!("{}{}", resolve(var)?.trim_end_matches('\\'), rest)
    } else {
        raw.to_owned()
    };
    if expanded.len() < 3
        || !expanded.as_bytes()[0].is_ascii_alphabetic()
        || !expanded[1..].starts_with(":\\")
    {
        return None;
    }
    let path = expanded.trim_end_matches('\\');
    // Do not enumerate a volume root, UNC, ADS, empty/dot or namespace paths.
    if path.len() < 4
        || path[3..].split('\\').any(|p| {
            p.is_empty()
                || p.ends_with([' ', '.'])
                || p.chars()
                    .any(|c| c.is_control() || r#"<>:"/|[]%;"#.contains(c))
                || p.contains("**")
        })
    {
        return None;
    }
    Some(path.to_owned())
}

pub(crate) fn file_rule(
    raw: &str,
    resolve: &impl Fn(&str) -> Option<String>,
) -> Option<(String, Masks, bool)> {
    let mut parts = raw.split('|');
    let dir = directory(parts.next()?, resolve)?;
    let masks = Masks::parse(parts.next()?)?;
    let recurse = match parts.next() {
        None => false,
        Some(flag) if flag.eq_ignore_ascii_case("RECURSE") => true,
        // REMOVESELF includes directories: the file-only engine may not emulate it.
        _ => return None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((dir, masks, recurse))
}

#[derive(Clone, Debug)]
pub(crate) struct FileExclusion {
    directory: Vec<Pattern>,
    masks: Option<Masks>,
}

impl FileExclusion {
    pub(crate) fn parse(raw: &str, resolve: &impl Fn(&str) -> Option<String>) -> Option<Self> {
        let mut parts = raw.split('|');
        let flag = parts.next()?;
        if !(flag.eq_ignore_ascii_case("PATH") || flag.eq_ignore_ascii_case("FILE")) {
            return None;
        }
        let path = directory(parts.next()?, resolve)?;
        let directory = path
            .split('\\')
            .map(|c| Pattern::new(&c.to_lowercase()).ok())
            .collect::<Option<_>>()?;
        let masks = match parts.next() {
            Some(m) => Some(Masks::parse(m)?),
            None => None,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(Self { directory, masks })
    }

    pub(crate) fn protects(&self, path: &str) -> bool {
        let path = path.replace('/', "\\").to_lowercase();
        let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
        let mut parts = path.split('\\');
        for p in &self.directory {
            if !parts.next().is_some_and(|c| p.matches(c)) {
                return false;
            }
        }
        // Check descendant components as well: exclusion of a directory also
        // protects its contents. When unsure, retaining more files is preferable.
        self.masks
            .as_ref()
            .is_none_or(|m| parts.any(|c| m.matches(c)))
    }
}

pub(crate) fn glob_options() -> MatchOptions {
    MatchOptions {
        case_sensitive: false,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn resolve(key: &str) -> Option<String> {
        key.eq_ignore_ascii_case("LOCALAPPDATA")
            .then(|| r"C:\Fixture".into())
    }
    #[test]
    fn protects_folders_and_literal_filenames_with_trailing_separator() {
        let x = FileExclusion::parse(r"PaTh|%LocalAppData%\App*\Keep\|*", &resolve).unwrap();
        assert!(x.protects(r"c:\fixture\APP1\Keep\inner\no-extension"));
        assert!(!x.protects(r"c:\fixture\APP1\keeper\inner\no-extension"));
        let f =
            FileExclusion::parse(r"FILE|C:\Fixture\cache\|pinned.db;state.ini", &resolve).unwrap();
        assert!(f.protects(r"\\?\C:\Fixture\cache\PINNED.DB"));
        assert!(f.protects(r"C:\Fixture\cache\state.ini"));
        assert!(!f.protects(r"C:\Fixture\cache-other\state.ini"));
    }
    #[test]
    fn separates_directory_components_and_filename_masks() {
        let (dir, masks, recursive) = file_rule(
            r"%LocalAppData%\fixture\*|*.log;cache.tmp|RECURSE",
            &resolve,
        )
        .unwrap();
        assert_eq!(dir, r"C:\Fixture\fixture\*");
        assert!(recursive && masks.matches("cache.tmp") && masks.matches("NEW.LOG"));
        assert!(!masks.matches("cache.tmp.bak"));
        assert!(
            file_rule(r"C:\Fixture|*.*", &resolve)
                .unwrap()
                .1
                .matches("README")
        );
    }
    #[test]
    fn declines_unimplemented_or_ambiguous_rules() {
        for v in [
            r"C:\Fixture|*|REMOVESELF",
            r"C:\Fixture|*.dat|REGEX",
            r"C:\Fixture|*.log|RECURSE|oops",
            r"C:\Fixture|..\*",
            r"C:\Fixture|*.log;",
            r"%Unknown%\Foo|*",
            r"C:\Fixture\..\Other|*",
            r"C:\Fixture\\Sub|*",
            r"C:\Fixture|[xy]*",
        ] {
            assert!(file_rule(v, &resolve).is_none(), "{v}");
        }
        for v in [
            r"UNKNOWN|C:\Fixture|*",
            r"PATH|%Unknown%\foo|*",
            r"FILE|C:\Fixture|keep.ini|REGEX",
            r"FILE|C:\Fixture|",
        ] {
            assert!(FileExclusion::parse(v, &resolve).is_none(), "{v}");
        }
    }
}
