//! Queries typed before, kept in `~/.dato/history` (one per line, line breaks
//! written as `<\n>`) and browsed with Up and Down.

use std::io::Write;
use std::path::PathBuf;

const NEWLINE: &str = "<\\n>";
/// Most entries kept.
const KEPT: usize = 1000;

#[derive(Debug, Default)]
pub struct InputHistory {
    entries: Vec<String>,
    file: Option<PathBuf>,
    /// Which entry is shown while browsing, counting from the oldest.
    at: Option<usize>,
    /// What was being typed before browsing began.
    draft: String,
}

impl InputHistory {
    pub fn load_where(file: Option<PathBuf>, keep: fn(&str) -> bool) -> Self {
        let entries = file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .map(|s| {
                let all: Vec<String> = s
                    .lines()
                    .filter(|l| !l.is_empty())
                    .filter(|l| keep(l))
                    .map(|l| l.replace(NEWLINE, "\n"))
                    .collect();
                all[all.len().saturating_sub(KEPT)..].to_vec()
            })
            .unwrap_or_default();
        Self {
            entries,
            file,
            ..Self::default()
        }
    }

    /// Remembers `entry` unless it repeats the newest one.
    pub fn push(&mut self, entry: &str) {
        self.at = None;
        if entry.trim().is_empty() || self.entries.last().is_some_and(|e| e == entry) {
            return;
        }
        self.entries.push(entry.to_string());
        if let Some(file) = &self.file
            && let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(file)
        {
            let _ = writeln!(f, "{}", entry.replace('\n', NEWLINE));
        }
    }

    /// The next older entry; `current` is kept as the draft on the first step.
    pub fn previous(&mut self, current: &str) -> Option<&str> {
        let at = match self.at {
            None if self.entries.is_empty() => return None,
            None => {
                self.draft = current.to_string();
                self.entries.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.at = Some(at);
        self.entries.get(at).map(String::as_str)
    }

    /// The next newer entry, or the draft after the newest.
    pub fn next(&mut self) -> Option<&str> {
        let at = self.at?;
        if at + 1 < self.entries.len() {
            self.at = Some(at + 1);
            self.entries.get(at + 1).map(String::as_str)
        } else {
            self.at = None;
            Some(self.draft.as_str())
        }
    }

    pub fn reset(&mut self) {
        self.at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browses_back_and_forth_with_the_draft() {
        let mut h = InputHistory::default();
        h.push("select 1;");
        h.push("select 2;");
        h.push("select 2;");
        assert_eq!(h.previous("dra"), Some("select 2;"));
        assert_eq!(h.previous("x"), Some("select 1;"));
        assert_eq!(h.previous("x"), Some("select 1;"));
        assert_eq!(h.next(), Some("select 2;"));
        assert_eq!(h.next(), Some("dra"));
        assert_eq!(h.next(), None);
    }

    #[test]
    fn saves_and_reloads_multiline_entries() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("history");
        let mut h = InputHistory::load_where(Some(file.clone()), |_| true);
        h.push("select a,\nb from t;");
        let again = InputHistory::load_where(Some(file), |_| true);
        assert_eq!(again.entries, ["select a,\nb from t;"]);
    }
}
