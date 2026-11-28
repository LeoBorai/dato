//! User settings, read on startup from `~/.dato/settings.toml`.

use std::io;
use std::path::Path;

use crate::paths;

const DEFAULT_FILE: &str = "\
# dato settings

# Color table output: header, numbers, booleans and primary keys.
colors = true

# Rows per page for queries without a LIMIT in the shell; 0 disables it.
row_limit = 200
";

/// Default of `row_limit`.
pub const DEFAULT_ROW_LIMIT: u64 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub colors: bool,
    /// Rows per page; `0` means no limit.
    pub row_limit: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            colors: true,
            row_limit: DEFAULT_ROW_LIMIT,
        }
    }
}

impl Settings {
    /// Reads `key = value` lines; unknown keys and bad values are ignored.
    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for (key, value) in text.lines().filter_map(entry) {
            match key {
                "colors" => s.colors = value.parse().unwrap_or(s.colors),
                "row_limit" => s.row_limit = value.parse().unwrap_or(s.row_limit),
                _ => {}
            }
        }
        s
    }

    /// Loads `path`, creating it with the defaults when missing and adding
    /// `row_limit` when the file lacks it. Failures fall back to the defaults.
    pub fn load_or_init_at(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                if !text
                    .lines()
                    .filter_map(entry)
                    .any(|(k, _)| k == "row_limit")
                {
                    let _ = set_at(path, "row_limit", &DEFAULT_ROW_LIMIT.to_string());
                }
                Self::parse(&text)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let _ = write_default(path);
                Self::default()
            }
            Err(_) => Self::default(),
        }
    }

    /// Loads `~/.dato/settings.toml`, creating it with the defaults when missing.
    pub fn load_or_init() -> Self {
        paths::settings_file().map_or_else(Self::default, |p| Self::load_or_init_at(&p))
    }
}

/// The `key = value` of a line, ignoring comments.
fn entry(line: &str) -> Option<(&str, &str)> {
    let line = line.split('#').next().unwrap_or("");
    let (key, value) = line.split_once('=')?;
    Some((key.trim(), value.trim()))
}

/// Writes `key = value` to `path`, keeping every other line. Creates the file
/// with the defaults first when missing.
pub fn set_at(path: &Path, key: &str, value: &str) -> io::Result<()> {
    if !path.exists() {
        write_default(path)?;
    }
    let text = std::fs::read_to_string(path)?;
    let setting = format!("{key} = {value}");
    let mut found = false;
    let mut lines: Vec<&str> = text
        .lines()
        .map(|line| {
            if entry(line).is_some_and(|(k, _)| k == key) {
                found = true;
                setting.as_str()
            } else {
                line
            }
        })
        .collect();
    if !found {
        lines.push(&setting);
    }
    std::fs::write(path, lines.join("\n") + "\n")
}

fn write_default(path: &Path) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        paths::ensure_dir(dir)?;
    }
    std::fs::write(path, DEFAULT_FILE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_default_on() {
        assert!(Settings::parse("").colors);
        assert!(Settings::parse("colors = maybe").colors);
    }

    #[test]
    fn colors_can_be_disabled() {
        assert!(!Settings::parse("colors = false # no\n").colors);
        assert!(Settings::parse("# colors = false\n").colors);
    }

    #[test]
    fn missing_file_is_created_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".dato").join("settings.toml");
        assert!(Settings::load_or_init_at(&path).colors);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DEFAULT_FILE);
        std::fs::write(&path, "colors = false\n").unwrap();
        assert!(!Settings::load_or_init_at(&path).colors);
    }

    #[test]
    fn row_limit_parses() {
        assert_eq!(Settings::parse("").row_limit, 200);
        assert_eq!(Settings::parse("row_limit = 0").row_limit, 0);
        assert_eq!(Settings::parse("row_limit = 50 # c").row_limit, 50);
        assert_eq!(Settings::parse("row_limit = -1").row_limit, 200);
    }

    #[test]
    fn row_limit_is_added_and_updated_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        std::fs::write(&path, "# mine\ncolors = false").unwrap();
        assert_eq!(Settings::load_or_init_at(&path).row_limit, 200);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# mine\ncolors = false\nrow_limit = 200\n"
        );
        set_at(&path, "row_limit", "0").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# mine\ncolors = false\nrow_limit = 0\n"
        );
        assert_eq!(Settings::load_or_init_at(&path).row_limit, 0);
    }
}
