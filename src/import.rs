//! `\import`: loads a CSV, JSON or Parquet file, or an SQL dump, into the
//! connection.
//!
//! CSV, JSON and Parquet files hold one table each. It is created when missing and
//! appended to otherwise. SQL dumps are run statement by statement.

pub(crate) mod data;
mod dump;
pub(crate) mod parquet;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::client::{Client, ClientError, Interrupt};

pub use data::Data;
pub use dump::Dump;

/// File extensions `\import` reads, lower case.
pub const EXTENSIONS: [&str; 4] = ["csv", "json", "parquet", "sql"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFormat {
    Csv,
    Json,
    Parquet,
    Sql,
}

impl FileFormat {
    /// The format named by the file's extension, ignoring case.
    pub fn of(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "csv" => Some(Self::Csv),
            "json" => Some(Self::Json),
            "parquet" => Some(Self::Parquet),
            "sql" => Some(Self::Sql),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Client(#[from] ClientError),
}

/// Tells the user how far an import is. The default methods show nothing.
pub trait Progress {
    /// The file is being read; how long that takes is not known.
    fn reading(&mut self) {}
    /// `done` of `total` `unit`s (rows, statements or tables) are done.
    fn advance(&mut self, _done: usize, _total: usize, _unit: &str) {}
    /// Removes whatever is shown, before anything else is printed.
    fn clear(&mut self) {}
}

/// Shows no progress: for scripts and exports.
pub struct Silent;

impl Progress for Silent {}

/// Reads a UTF-8 file, without its byte order mark.
pub fn read(path: &Path) -> Result<String, ImportError> {
    let mut text = std::fs::read_to_string(path).map_err(|source| ImportError::Read {
        path: path.display().to_string(),
        source,
    })?;
    if text.starts_with('\u{feff}') {
        text.drain(..'\u{feff}'.len_utf8());
    }
    Ok(text)
}

/// The table a file imports into when none is given: its name without the
/// extension, with anything but letters, digits and `_` replaced by `_`.
pub fn table_name(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect()
}

/// Remembers Ctrl-C between statements, where the server has nothing to cancel.
pub struct Cancel {
    server: Arc<dyn Interrupt>,
    requested: AtomicBool,
}

impl Cancel {
    pub fn new(server: Arc<dyn Interrupt>) -> Arc<Self> {
        Arc::new(Self {
            server,
            requested: AtomicBool::new(false),
        })
    }

    pub(crate) fn check(&self) -> Result<(), ImportError> {
        if self.requested.load(Ordering::SeqCst) {
            return Err(ClientError::Interrupted {
                partial: Vec::new(),
            }
            .into());
        }
        Ok(())
    }
}

impl Interrupt for Cancel {
    fn interrupt(&self) {
        self.requested.store(true, Ordering::SeqCst);
        self.server.interrupt();
    }
}

/// Reads the table held by a CSV, JSON or Parquet file.
pub fn read_table(format: FileFormat, path: &Path) -> Result<Data, ImportError> {
    let parsed = match format {
        FileFormat::Csv => data::parse_csv(&read(path)?),
        FileFormat::Json => data::parse_json(&read(path)?),
        FileFormat::Parquet => return parquet::read(path),
        FileFormat::Sql => Err("an SQL dump is not a table".into()),
    };
    parsed.map_err(ImportError::Invalid)
}

/// Writes `data` into `table` in one transaction. Returns what was done, for
/// the user.
pub fn load(
    client: &mut dyn Client,
    data: &Data,
    table: &str,
    cancel: &Cancel,
    progress: &mut dyn Progress,
) -> Result<String, ImportError> {
    data::insert(client, data, table, cancel, progress)
}
