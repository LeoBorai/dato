//! A session: runs inputs (SQL or special commands) and produces outputs.
//! Shared by the interactive shell and by batch mode. A session may be
//! disconnected; `connect` opens or replaces its connection.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use super::interrupt;
use crate::client::{self as db, Client, ClientError, ConnectOptions, ResultSet, StatementResult};
pub use crate::client::{Relation, RelationKind};
use crate::dialect::{Dialect, Qualifier};
use crate::export;
use crate::import::{self, Cancel, Dump, FileFormat, ImportError, Progress};
use crate::paging::{self, ResultPage};
use crate::render::{Format, render_to_string_with};
use crate::safeguard::{self, Prompter, Safeguard};
use crate::server::Server;
use crate::store::{Tag, default_name, prompt_detail};
use crate::{settings, special, sql};

/// What the editor completes from.
#[derive(Debug, Default, Clone)]
pub struct SchemaCache {
    /// The connected server; `None` while disconnected.
    pub server: Option<Server>,
    /// Tables and views of the current database, sorted by name.
    pub relations: Vec<Relation>,
    /// Databases on the server (servers with `db.` qualifiers only).
    pub databases: Vec<String>,
    /// `(qualifier, table)` pairs across the server's user databases (MySQL) or
    /// schemas (PostgreSQL), for `qualifier.` completion.
    pub qualified: Vec<(String, String)>,
    /// Relations of every user schema with their columns, for `schema.table.`
    /// completion (schema-qualifying servers only).
    pub schema_relations: Vec<Relation>,
}

impl SchemaCache {
    /// The server whose dialect applies; SQLite rules while disconnected.
    pub fn dialect(&self) -> Server {
        self.server.unwrap_or(Server::Sqlite)
    }

    /// Whether `name` is a database on the server, ignoring case.
    pub fn has_database(&self, name: &str) -> bool {
        self.databases.iter().any(|d| d.eq_ignore_ascii_case(name))
    }

    /// Whether `name` can qualify a table on this server: a database (MySQL) or
    /// a schema (PostgreSQL), ignoring case.
    pub fn has_qualifier(&self, name: &str) -> bool {
        match self.dialect().qualifier() {
            Qualifier::None => false,
            Qualifier::Database => self.has_database(name),
            Qualifier::Schema => self
                .qualified
                .iter()
                .any(|(s, _)| s.eq_ignore_ascii_case(name)),
        }
    }

    /// Finds a relation of `schema` by name, ignoring case.
    pub fn find_in(&self, schema: &str, name: &str) -> Option<&Relation> {
        self.schema_relations.iter().find(|r| {
            r.schema
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(schema))
                && r.name.eq_ignore_ascii_case(name)
        })
    }

    /// Finds a relation by name, ignoring case.
    pub fn find(&self, name: &str) -> Option<&Relation> {
        self.relations
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(name))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// Rendered result or informational text, for stdout.
    Text(String),
    /// A result that got a row limit; the shell can page through it.
    Page(Box<ResultPage>),
    /// Row-count/timing line, for stdout. Only produced when `show_status` is set.
    Status(String),
    /// Error message, for stderr.
    Error(String),
    /// `\\disconnect` closed this connection; for stdout (`⚠`, yellow).
    Disconnected(Target),
    /// `\\reconnect` is about to reopen this connection; for stdout (gray).
    Reconnecting(Target),
    /// The user asked to leave the shell.
    Quit,
    /// `\\last [n]`: the shell reopens its n-th newest result in the pager.
    Recall(usize),
    /// `\\connect` without arguments: the shell should run the connect wizard.
    ConnectWizard,
    /// `\\connect <server> <args>`: the shell should connect with these options
    /// (asking for the password first when the options require it).
    Connect(Box<ConnectOptions>),
    /// `\\refresh <interval>`: the shell repeats its last `SELECT` this often.
    Refresh(Duration),
    /// `\\refresh_stop`: the shell stops repeating it.
    RefreshStop,
}

/// A connection as the user knows it: its name and, in parentheses, where it
/// points (`user@host:port` or the SQLite file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub name: String,
    pub detail: String,
}

/// Returned when a command or query needs a connection and there is none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not connected to a database; use \\connect")]
pub struct NotConnected;

/// Prompt label while disconnected.
pub const DISCONNECTED_LABEL: &str = "(none)";

/// The parts of the prompt's first line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptInfo {
    pub name: String,
    /// The environment the connection points at.
    pub tag: Option<Tag>,
    /// `user@host:port` or the SQLite file.
    pub detail: Option<String>,
    pub database: Option<String>,
    pub server: Option<Server>,
    /// How long the last statement took.
    pub took: Option<Duration>,
    /// The connection was closed with `\\disconnect`; `name` and `detail` are
    /// the ones it had.
    pub disconnected: bool,
}

pub struct Session {
    client: Option<Box<dyn Client>>,
    pub(crate) format: Format,
    show_status: bool,
    /// Paint result tables (settings, terminal and `NO_COLOR` decide).
    colors: bool,
    schema: Arc<RwLock<SchemaCache>>,
    /// Server whose dialect the editor uses; SQLite while disconnected.
    dialect: Arc<RwLock<Server>>,
    /// Names the connection in the prompt.
    connection_name: Option<String>,
    /// `user@host:port` or the SQLite file, shown after the name.
    connection_detail: String,
    last_elapsed: Option<Duration>,
    /// Options of the last successful `connect`, kept across `\\disconnect`
    /// so `\\reconnect` can reopen it.
    last_options: Option<ConnectOptions>,
    /// The environment the connection is tagged with.
    tag: Option<Tag>,
    /// Checks made before `UPDATE` and `DELETE`.
    safeguard: Option<Safeguard>,
    /// Asks the user on behalf of the safeguard.
    prompter: Box<dyn Prompter>,
    /// Shows how far an `\\import` is.
    progress: Box<dyn Progress>,
    /// The rows behind the `Text` and `Page` outputs of the last statement, in order.
    sets: Vec<ResultSet>,
    /// Rows per page; `0` means no limit. Applied in the interactive shell
    /// only, so scripts and exports always get every row.
    row_limit: u64,
    /// Where `\\settings` saves changes.
    settings_file: Option<PathBuf>,
    /// What opening the connection has to tell the user, for the shell to show.
    notices: Vec<String>,
    /// Every statement sent to the server through `execute`, in order, exactly
    /// as sent (with the row limit and the row counts the shell adds), until
    /// the shell takes them to list in its log.
    sent: Vec<String>,
}

/// `Loaded table orders from ~/data/orders.csv`.
fn loaded_line(s: &db::Source) -> String {
    format!(
        "Loaded table {} from {}",
        s.table,
        crate::paths::collapse_home(&s.path.to_string_lossy())
    )
}

/// The lines telling which files a file client has loaded.
fn files_loaded(client: &dyn Client) -> Vec<String> {
    client.sources().iter().map(loaded_line).collect()
}

pub fn status_line(result: &StatementResult, elapsed: Duration) -> String {
    let secs = elapsed.as_secs_f64();
    let plural = |n: u64| if n == 1 { "row" } else { "rows" };
    match result {
        StatementResult::Rows(rs) => {
            let n = rs.rows.len() as u64;
            format!("{n} {} in set, {secs:.3}s", plural(n))
        }
        StatementResult::Affected(n) => {
            format!("Query OK, {n} {} affected, {secs:.3}s", plural(*n))
        }
    }
}

impl Session {
    /// A session connected through `client`.
    pub fn new(client: Box<dyn Client>, format: Format, show_status: bool) -> Self {
        let mut s = Self::disconnected(format, show_status);
        s.replace_client(client);
        s
    }

    /// A session without a connection.
    pub fn disconnected(format: Format, show_status: bool) -> Self {
        Self {
            client: None,
            format,
            show_status,
            colors: false,
            schema: Arc::default(),
            dialect: Arc::new(RwLock::new(Server::Sqlite)),
            connection_name: None,
            connection_detail: String::new(),
            last_elapsed: None,
            last_options: None,
            tag: None,
            safeguard: None,
            prompter: Box::new(safeguard::Deny),
            progress: Box::new(import::Silent),
            sets: Vec::new(),
            row_limit: 0,
            settings_file: None,
            notices: Vec::new(),
            sent: Vec::new(),
        }
    }

    /// Opens a connection for `opts` and, only if that succeeds, replaces the
    /// current one. On failure the current connection is kept.
    pub fn connect(&mut self, opts: &ConnectOptions) -> Result<(), ClientError> {
        let client = db::open(opts)?;
        self.replace_client(client);
        // Reconnecting to the same target keeps its name.
        if self.last_options.as_ref() != Some(opts) || self.connection_name.is_none() {
            self.connection_name = Some(default_name(opts));
        }
        // Reconnecting to the same target keeps its tag and safeguard too.
        if self.last_options.as_ref() != Some(opts) {
            self.tag = None;
            self.safeguard = None;
        }
        self.last_options = Some(opts.clone());
        self.connection_detail = prompt_detail(opts);
        self.last_elapsed = None;
        self.notices = self.client.as_deref().map(files_loaded).unwrap_or_default();
        Ok(())
    }

    /// What opening the connection has to tell, taken: a file connection lists
    /// the files it loaded.
    /// The statements sent to the server since the last call, as sent.
    pub fn take_sent(&mut self) -> Vec<String> {
        std::mem::take(&mut self.sent)
    }

    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    /// `\load`: adds a file to the file connection as a table, and keeps it
    /// for the next time the connection is opened.
    pub fn load(&mut self, path: &Path) -> Vec<Output> {
        let Some(client) = self.client.as_deref_mut() else {
            return vec![Output::Error(NotConnected.to_string())];
        };
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let added = match client.load(&path) {
            Ok(added) => added,
            Err(e) => return vec![Output::Error(e.to_string())],
        };
        self.refresh_schema();
        if let Some(ConnectOptions::File(old)) = self.last_options.clone() {
            let mut new = old.clone();
            new.paths.push(path.to_string_lossy().into_owned());
            self.keep_options(&ConnectOptions::File(old), ConnectOptions::File(new));
        }
        let text: String = added
            .iter()
            .map(|s| format!("{}\n", loaded_line(s)))
            .collect();
        vec![Output::Text(text)]
    }

    /// Makes `new` the options of the connection, here and in the saved
    /// connection it was opened from.
    fn keep_options(&mut self, old: &ConnectOptions, new: ConnectOptions) {
        if let Some(name) = &self.connection_name {
            let mut store = crate::tui::welcome::open_store(&mut std::io::sink());
            if store.replace_options(name, old, &new) {
                let _ = store.save();
            }
        }
        self.connection_detail = prompt_detail(&new);
        self.last_options = Some(new);
    }

    /// Closes the connection, leaving the session disconnected. Returns whether
    /// there was one. The last options are kept for `\\reconnect`.
    pub fn disconnect(&mut self) -> bool {
        let was = self.client.take().is_some();
        *self.dialect.write().unwrap() = Server::Sqlite;
        self.last_elapsed = None;
        self.refresh_schema();
        was
    }

    /// The current connection, or the last one while disconnected.
    pub fn target(&self) -> Option<Target> {
        let name = self
            .connection_name
            .clone()
            .or_else(|| self.client.as_ref().map(|c| c.prompt_label()))
            .or_else(|| self.last_options.as_ref().map(default_name))?;
        Some(Target {
            name,
            detail: self.connection_detail.clone(),
        })
    }

    /// Options of the last successful connect, if any.
    pub fn last_options(&self) -> Option<&ConnectOptions> {
        self.last_options.as_ref()
    }

    /// Names the current connection in the prompt.
    pub fn set_connection_name(&mut self, name: String) {
        self.connection_name = Some(name);
    }

    /// Sets the environment tag of the current connection.
    pub fn set_tag(&mut self, tag: Option<Tag>) {
        self.tag = tag;
    }

    /// Sets the safeguard of the current connection.
    pub fn set_safeguard(&mut self, level: Option<Safeguard>) {
        self.safeguard = level;
    }

    pub fn set_prompter(&mut self, prompter: Box<dyn Prompter>) {
        self.prompter = prompter;
    }

    /// The rows behind the last outputs, for a shell that shows them itself.
    pub fn take_sets(&mut self) -> Vec<ResultSet> {
        std::mem::take(&mut self.sets)
    }

    pub fn set_progress(&mut self, progress: Box<dyn Progress>) {
        self.progress = progress;
    }

    /// What the prompt's first line shows.
    pub fn prompt_info(&self) -> PromptInfo {
        let Some(client) = &self.client else {
            // After `\\disconnect` the prompt keeps naming the old connection.
            if let (Some(_), Some(t)) = (&self.last_options, self.target()) {
                return PromptInfo {
                    name: t.name,
                    tag: self.tag,
                    disconnected: true,
                    ..Default::default()
                };
            }
            return PromptInfo {
                name: DISCONNECTED_LABEL.to_string(),
                ..Default::default()
            };
        };
        PromptInfo {
            name: self
                .connection_name
                .clone()
                .unwrap_or_else(|| client.prompt_label()),
            tag: self.tag,
            detail: Some(self.connection_detail.clone()).filter(|d| !d.is_empty()),
            database: client.database(),
            server: Some(client.server()),
            took: self.last_elapsed,
            disconnected: false,
        }
    }

    fn replace_client(&mut self, client: Box<dyn Client>) {
        *self.dialect.write().unwrap() = client.server();
        // Drop the previous client (closing its connection) before refreshing.
        self.client = Some(client);
        self.refresh_schema();
    }

    pub fn is_connected(&self) -> bool {
        self.client.is_some()
    }

    /// The connected server, if any.
    pub fn server(&self) -> Option<Server> {
        self.client.as_ref().map(|c| c.server())
    }

    /// The client, or [`NotConnected`].
    pub fn client_mut(&mut self) -> Result<&mut (dyn Client + 'static), NotConnected> {
        self.client.as_deref_mut().ok_or(NotConnected)
    }

    /// Shared handle to the server whose dialect the editor should use.
    pub fn dialect(&self) -> Arc<RwLock<Server>> {
        Arc::clone(&self.dialect)
    }

    fn current_dialect(&self) -> Server {
        *self.dialect.read().unwrap()
    }

    pub fn schema(&self) -> Arc<RwLock<SchemaCache>> {
        Arc::clone(&self.schema)
    }

    pub fn set_colors(&mut self, on: bool) {
        self.colors = on;
    }

    pub fn row_limit(&self) -> u64 {
        self.row_limit
    }

    /// Applies the row limit and remembers where to save it.
    pub fn use_settings(&mut self, row_limit: u64, file: Option<PathBuf>) {
        self.row_limit = row_limit;
        self.settings_file = file;
    }

    /// Changes the row limit and saves it to the settings file.
    pub fn save_row_limit(&mut self, row_limit: u64) -> std::io::Result<()> {
        if let Some(path) = &self.settings_file {
            settings::set_at(path, "row_limit", &row_limit.to_string())?;
        }
        self.row_limit = row_limit;
        Ok(())
    }

    /// Reads the page of `page`'s query that starts at `offset`. On failure
    /// `page` is left as it was.
    pub fn turn_page(&mut self, page: &mut ResultPage, offset: u64) -> Result<(), String> {
        let sql = paging::limited(&page.sql, page.limit, offset);
        let client = self.client.as_deref_mut().ok_or(NotConnected.to_string())?;
        self.sent.push(sql.clone());
        let results = {
            let _armed = interrupt::arm(client.interrupt_handle());
            client.execute(&sql)
        }
        .map_err(|e| e.to_string())?;
        let Some(StatementResult::Rows(rs)) = results.first() else {
            return Err("the query returned no rows".into());
        };
        page.offset = offset;
        page.rows = rs.rows.len() as u64;
        page.text = render_to_string_with(rs, page.format, self.colors);
        self.sets = vec![rs.clone()];
        Ok(())
    }

    /// Rows `stmt` returns without a limit, when the server can count them.
    fn count_rows(&mut self, stmt: &str) -> Option<u64> {
        let sql = paging::count_query(stmt);
        let client = self.client.as_deref_mut()?;
        self.sent.push(sql.clone());
        let _armed = interrupt::arm(client.interrupt_handle());
        let results = client.execute(&sql).ok()?;
        let Some(StatementResult::Rows(rs)) = results.first() else {
            return None;
        };
        match rs.rows.first()?.first()? {
            db::Value::Integer(n) => u64::try_from(*n).ok(),
            _ => None,
        }
    }

    pub fn format(&self) -> Format {
        self.format
    }

    pub fn prompt_label(&self) -> String {
        self.client
            .as_ref()
            .map_or_else(|| DISCONNECTED_LABEL.to_string(), |c| c.prompt_label())
    }

    pub fn render(&self, rs: &ResultSet) -> String {
        render_to_string_with(rs, self.format, self.colors)
    }

    pub fn refresh_schema(&mut self) {
        let cache = match self.client.as_deref_mut() {
            Some(c) => {
                let server = c.server();
                let (databases, qualified) = if server.qualifier() != Qualifier::None {
                    (
                        c.database_names().unwrap_or_default(),
                        c.qualified_tables().unwrap_or_default(),
                    )
                } else {
                    Default::default()
                };
                let schema_relations = if server.qualifier() == Qualifier::Schema {
                    c.schema_relations().unwrap_or_default()
                } else {
                    Vec::new()
                };
                SchemaCache {
                    server: Some(server),
                    relations: c.relations().unwrap_or_default(),
                    databases,
                    qualified,
                    schema_relations,
                }
            }
            None => SchemaCache::default(),
        };
        *self.schema.write().unwrap() = cache;
    }

    /// Whether the safeguard lets `statements` be sent.
    fn allowed(&mut self, statements: &[&str]) -> bool {
        let rules = self.current_dialect().lex_rules();
        let Some(level) = self.safeguard else {
            return true;
        };
        !statements.iter().any(|s| safeguard::is_guarded(s, &rules))
            || safeguard::allows(level, self.last_options.as_ref(), self.prompter.as_mut())
    }

    /// Imports the file at `path`; `table` names the table of a data file.
    pub fn import(&mut self, path: &Path, table: Option<&str>) -> Vec<Output> {
        let result = self.try_import(path, table);
        self.progress.clear();
        match result {
            Ok(done) => vec![Output::Text(format!("{done}\n"))],
            Err(e) => vec![Output::Error(e.to_string())],
        }
    }

    fn try_import(&mut self, path: &Path, table: Option<&str>) -> Result<String, ImportError> {
        let Some(format) = FileFormat::of(path) else {
            return Err(ImportError::Invalid(format!(
                "unsupported file: {} (supported: .{})",
                path.display(),
                import::EXTENSIONS.join(", .")
            )));
        };
        if format == FileFormat::Sql && table.is_some() {
            return Err(ImportError::Invalid(
                "an SQL dump names its own tables".into(),
            ));
        }
        let server = self
            .server()
            .ok_or(ImportError::Invalid(NotConnected.to_string()))?;
        // The whole file is read before anything is sent.
        self.progress.reading();
        let (dump, data) = match format {
            FileFormat::Sql => (Some(Dump::parse(server, &import::read(path)?)?), None),
            _ => (None, Some(import::read_table(format, path)?)),
        };
        // The safeguard may ask a question.
        self.progress.clear();
        if let Some(dump) = &dump
            && !self.allowed(&dump.statements(server))
        {
            return Err(ImportError::Invalid("import aborted by safeguard".into()));
        }
        let Some(client) = self.client.as_deref_mut() else {
            return Err(ImportError::Invalid(NotConnected.to_string()));
        };
        let cancel = Cancel::new(client.interrupt_handle());
        let started = Instant::now();
        let result = {
            let _armed = interrupt::arm(cancel.clone());
            match (&dump, &data) {
                (Some(dump), _) => dump.run(client, &cancel, self.progress.as_mut()),
                (None, Some(data)) => {
                    let table = table.map_or_else(|| import::table_name(path), String::from);
                    import::load(client, data, &table, &cancel, self.progress.as_mut())
                }
                (None, None) => Err(ImportError::Invalid("nothing to import".into())),
            }
        };
        self.last_elapsed = Some(started.elapsed());
        // Even a failed dump may have changed the schema.
        self.refresh_schema();
        result
    }

    /// Exports the database, or `table`, to the file at `path`.
    pub fn export(&mut self, path: &Path, table: Option<&str>) -> Vec<Output> {
        let Some(client) = self.client.as_deref_mut() else {
            return vec![Output::Error(NotConnected.to_string())];
        };
        let cancel = Cancel::new(client.interrupt_handle());
        let started = Instant::now();
        let result = {
            let _armed = interrupt::arm(cancel.clone());
            export::run(client, path, table, &cancel, self.progress.as_mut())
        };
        self.last_elapsed = Some(started.elapsed());
        self.progress.clear();
        match result {
            Ok(done) => vec![Output::Text(format!("{done}\n"))],
            Err(e) => vec![Output::Error(e.to_string())],
        }
    }

    /// Runs a statement for `\\refresh`: only a plain `SELECT` (or MongoDB
    /// `find`), checked again here, inside a read-only transaction, so the
    /// server refuses a write even if the check missed one. Fails, running
    /// nothing, when the transaction cannot start (one is already open).
    pub fn handle_read_only(&mut self, sql: &str) -> Vec<Output> {
        let server = self.current_dialect();
        if !crate::refresh::is_refreshable(sql, server) {
            return vec![Output::Error(
                "\\refresh only repeats a SELECT or find".into(),
            )];
        }
        let Some(client) = self.client.as_deref_mut() else {
            return vec![Output::Error(NotConnected.to_string())];
        };
        if let Err(e) = client.exporter().begin_read_only() {
            return vec![Output::Error(format!("cannot refresh: {e}"))];
        }
        let outputs = self.handle(sql);
        if let Some(client) = self.client.as_deref_mut() {
            client.exporter().end_read_only();
        }
        outputs
    }

    /// Runs one complete input and returns what to print, in order.
    pub fn handle(&mut self, input: &str) -> Vec<Output> {
        self.sets.clear();
        self.sent.clear();
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        if special::is_special(trimmed) {
            return special::dispatch(self, trimmed);
        }
        let dialect = self.current_dialect();
        if self.client.is_none() {
            return vec![Output::Error(NotConnected.to_string())];
        }
        let (body, vertical) = sql::split_vertical(input);
        let statements = sql::split_statements_with(body, &dialect.lex_rules());
        // Checked before running anything, so an abort leaves no partial work.
        if !self.allowed(&statements) {
            return vec![Output::Error("query aborted by safeguard".into())];
        }
        let mut outputs = Vec::new();
        let mut refresh = false;
        let last = statements.len().saturating_sub(1);
        for (i, stmt) in statements.iter().enumerate() {
            let limit = self.row_limit;
            let paged =
                self.show_status && limit > 0 && paging::can_limit(stmt, &dialect.lex_rules());
            let sql = if paged {
                paging::limited(stmt, limit, 0)
            } else {
                stmt.to_string()
            };
            let Some(client) = self.client.as_deref_mut() else {
                break;
            };
            self.sent.push(sql.clone());
            let started = Instant::now();
            let result = {
                let _armed = interrupt::arm(client.interrupt_handle());
                client.execute(&sql)
            };
            let elapsed = started.elapsed();
            self.last_elapsed = Some(elapsed);
            match result {
                Ok(results) => {
                    for r in &results {
                        match r {
                            StatementResult::Rows(rs) => {
                                let fmt = if vertical && i == last {
                                    Format::Vertical
                                } else {
                                    self.format
                                };
                                let text = render_to_string_with(rs, fmt, self.colors);
                                self.sets.push(rs.clone());
                                if !paged {
                                    outputs.push(Output::Text(text));
                                } else {
                                    let rows = rs.rows.len() as u64;
                                    // A short page is the whole result.
                                    let total = if rows < limit {
                                        Some(rows)
                                    } else {
                                        self.count_rows(stmt)
                                    };
                                    outputs.push(Output::Page(Box::new(ResultPage {
                                        sql: stmt.to_string(),
                                        format: fmt,
                                        limit,
                                        offset: 0,
                                        rows,
                                        total,
                                        text,
                                    })));
                                }
                            }
                            StatementResult::Affected(_) => {}
                        }
                        if self.show_status {
                            outputs.push(Output::Status(status_line(r, elapsed)));
                        }
                    }
                    refresh |= dialect.changes_schema(stmt);
                }
                Err(e) => {
                    outputs.push(Output::Error(e.to_string()));
                    refresh |= dialect.changes_schema(stmt);
                    break;
                }
            }
        }
        if refresh {
            self.refresh_schema();
        }
        outputs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::sqlite::SqliteClient;

    fn session(status: bool) -> Session {
        Session::new(Box::new(SqliteClient::open_memory()), Format::Ascii, status)
    }

    fn texts(out: &[Output]) -> String {
        out.iter()
            .map(|o| match o {
                Output::Text(t) | Output::Status(t) | Output::Error(t) => t.clone(),
                Output::Page(p) => format!("{}{}", p.text, p.summary()),
                Output::Quit => "<quit>".into(),
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn prompt_shows_the_connection_name() {
        let mut s = Session::disconnected(Format::Tsv, false);
        s.connect(&ConnectOptions::sqlite(Some("/x/app.db"))).ok();
        // Not opened (no such directory), so still disconnected.
        assert_eq!(s.prompt_info().name, "(none)");
        s.connect(&ConnectOptions::sqlite(None)).unwrap();
        assert_eq!(s.prompt_info().name, "memory");
        assert_eq!(s.prompt_info().detail.as_deref(), Some(":memory:"));
        s.set_connection_name("shopify".into());
        assert_eq!(s.prompt_info().name, "shopify");
        assert_eq!(s.prompt_info().took, None);
        s.handle("select 1;");
        assert!(s.prompt_info().took.is_some());
    }

    #[test]
    fn recovers_after_error() {
        let mut s = session(false);
        let out = s.handle("select * from missing;");
        assert!(matches!(&out[0], Output::Error(e) if e.contains("no such table: missing")));
        let out = s.handle("select 1 as n;");
        assert!(texts(&out).contains("│ n │"));
    }

    #[test]
    fn status_line_after_select() {
        let mut s = session(true);
        let out = s.handle("select 1 union select 2 union select 3;");
        assert!(texts(&out).contains("3 rows in set"));
        let out = s.handle("create table t(a); insert into t values (1);");
        assert!(texts(&out).contains("Query OK, 1 row affected"));
    }

    #[test]
    fn no_status_in_batch_mode() {
        let mut s = session(false);
        let out = s.handle("select 1;");
        assert!(out.iter().all(|o| !matches!(o, Output::Status(_))));
    }

    #[test]
    fn vertical_suffix_keeps_session_format() {
        let mut s = session(false);
        let out = s.handle("select 1 as a, 2 as b\\G");
        let t = texts(&out);
        assert!(t.contains("1. row") && t.contains("a | 1"), "{t}");
        assert_eq!(s.format(), Format::Ascii);
    }

    #[test]
    fn schema_cache_refreshes_after_ddl() {
        let mut s = session(false);
        let cache = s.schema();
        assert!(cache.read().unwrap().relations.is_empty());
        s.handle("create table orders(id integer, total real);");
        s.handle("create view big as select * from orders;");
        let c = cache.read().unwrap();
        let names: Vec<_> = c.relations.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["big", "orders"]);
        let orders = c.find("ORDERS").unwrap();
        assert_eq!(orders.kind, RelationKind::Table);
        assert_eq!(c.find("big").unwrap().kind, RelationKind::View);
        let cols: Vec<_> = orders
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str()))
            .collect();
        assert_eq!(cols, vec![("id", "INTEGER"), ("total", "REAL")]);
    }

    #[test]
    fn schema_cache_sees_added_column() {
        let mut s = session(false);
        let cache = s.schema();
        s.handle("create table orders(id);");
        s.handle("alter table orders add column note text;");
        let c = cache.read().unwrap();
        let names: Vec<_> = c
            .find("orders")
            .unwrap()
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, vec!["id", "note"]);
    }

    #[test]
    fn prompt_keeps_the_name_after_disconnect() {
        let mut s = session(false);
        s.connect(&ConnectOptions::sqlite(None)).unwrap();
        s.set_connection_name("shop".into());
        s.disconnect();
        let info = s.prompt_info();
        assert_eq!(info.name, "shop");
        assert_eq!(info.detail, None);
        assert!(info.disconnected && info.server.is_none());
        s.connect(&ConnectOptions::sqlite(None)).unwrap();
        assert!(!s.prompt_info().disconnected);
    }

    #[test]
    fn sql_while_disconnected_suggests_connect() {
        let mut s = Session::disconnected(Format::Ascii, false);
        assert!(!s.is_connected());
        assert_eq!(s.prompt_label(), "(none)");
        assert_eq!(s.prompt_info().name, "(none)");
        let out = s.handle("select 1;");
        assert!(
            matches!(&out[0], Output::Error(e) if e.contains("\\connect")),
            "{out:?}"
        );
    }

    #[test]
    fn connect_replaces_and_failure_keeps_connection() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.db");
        let mut s = Session::disconnected(Format::Tsv, false);
        s.connect(&ConnectOptions::sqlite(a.to_str())).unwrap();
        s.handle("create table only_in_a(x);");
        assert!(s.schema().read().unwrap().find("only_in_a").is_some());

        let bad = dir.path().join("missing-dir").join("b.db");
        assert!(s.connect(&ConnectOptions::sqlite(bad.to_str())).is_err());
        assert!(s.prompt_label().ends_with("a.db"));
        assert!(s.schema().read().unwrap().find("only_in_a").is_some());

        s.connect(&ConnectOptions::sqlite(None)).unwrap();
        assert_eq!(s.prompt_label(), ":memory:");
        assert!(s.schema().read().unwrap().relations.is_empty());
        assert_eq!(s.server(), Some(Server::Sqlite));
    }

    #[test]
    fn read_only_runs_selects_and_nothing_else() {
        let mut s = session(false);
        s.handle("create table t(a); insert into t values (1);");
        let out = s.handle_read_only("select a from t");
        assert!(
            matches!(&out[0], Output::Text(t) if t.contains('1')),
            "{out:?}"
        );
        for bad in [
            "delete from t",
            "select 1; delete from t",
            "insert into t values (2)",
            "\\refresh 1s",
        ] {
            let out = s.handle_read_only(bad);
            assert!(matches!(&out[..], [Output::Error(_)]), "{bad}: {out:?}");
        }
        // The transaction ended: writes work again, and nothing was lost.
        s.handle("insert into t values (3)");
        let out = s.handle("select count(*) from t");
        assert!(
            matches!(&out[0], Output::Text(t) if t.contains('2')),
            "{out:?}"
        );
        let mut off = Session::disconnected(Format::Ascii, false);
        assert!(matches!(
            &off.handle_read_only("select 1")[..],
            [Output::Error(_)]
        ));
    }

    #[test]
    fn safeguard_stops_the_whole_input() {
        let mut s = Session::disconnected(Format::Tsv, false);
        s.connect(&ConnectOptions::sqlite(None)).unwrap();
        s.handle("create table t(a);");
        s.set_safeguard(Some(Safeguard::Confirm));
        // The default prompter refuses.
        let out = s.handle("insert into t values (1); delete from t;");
        assert!(matches!(&out[0], Output::Error(e) if e.contains("safeguard")));
        assert!(!texts(&s.handle("select count(*) from t;")).contains('1'));
        // Kept on reconnect, dropped for another target.
        s.connect(&ConnectOptions::sqlite(None)).unwrap();
        assert_eq!(s.safeguard, Some(Safeguard::Confirm));
        let dir = tempfile::tempdir().unwrap();
        s.connect(&ConnectOptions::sqlite(dir.path().join("a.db").to_str()))
            .unwrap();
        assert_eq!(s.safeguard, None);
    }

    fn import(s: &mut Session, dir: &Path, name: &str, content: &str, table: &str) -> String {
        let path = dir.join(name);
        std::fs::write(&path, content).unwrap();
        texts(&s.handle(&format!("\\import @{} {table}", path.display())))
    }

    #[test]
    fn load_adds_files_to_a_file_session_and_joins_them() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("people.csv"), "id,name\n1,Ann\n2,Bob\n").unwrap();
        std::fs::write(d.join("pets.json"), r#"[{"owner": 2, "pet": "cat"}]"#).unwrap();
        let mut s = Session::disconnected(Format::Tsv, false);
        s.connect(&ConnectOptions::file([d
            .join("people.csv")
            .to_str()
            .unwrap()]))
            .unwrap();
        assert_eq!(s.take_notices().len(), 1);
        assert!(s.take_notices().is_empty());

        let out = texts(&s.handle(&format!("\\load @{}", d.join("pets.json").display())));
        assert!(out.starts_with("Loaded table pets from "), "{out}");
        assert!(s.schema().read().unwrap().find("pets").is_some());
        assert_eq!(
            texts(&s.handle("select name, pet from people join pets on owner = id;")),
            "name\tpet\nBob\tcat\n"
        );
        // Kept for \reconnect.
        let Some(ConnectOptions::File(o)) = s.last_options() else {
            panic!("not a file connection");
        };
        assert_eq!(o.paths.len(), 2);
        // Twice is refused.
        let again = texts(&s.handle(&format!("\\load {}", d.join("pets.json").display())));
        assert!(again.contains("already loaded"), "{again}");
    }

    #[test]
    fn load_needs_a_file_connection() {
        let out = texts(&session(false).handle("\\load x.csv"));
        assert!(out.contains("only available on file connections"), "{out}");
    }

    #[test]
    fn imports_csv_json_and_sql() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut s = session(false);
        s.format = Format::Tsv;

        let csv = "id,code,note\n1,007,\"a;b 'c' \\d\"\n2,8,\n";
        let out = import(&mut s, d, "my-users.csv", csv, "");
        assert_eq!(out, "Imported 2 rows into new table my_users.\n");
        assert!(s.schema().read().unwrap().find("my_users").is_some());
        assert_eq!(
            texts(&s.handle("select id + 1 as i, code, note from my_users;")),
            "i\tcode\tnote\n2\t007\ta;b 'c' \\d\n3\t8\t\n"
        );

        // Appends to an existing table, whatever the case of its name.
        let out = import(
            &mut s,
            d,
            "more.json",
            r#"[{"id":3,"code":"x"}]"#,
            "MY_USERS",
        );
        assert_eq!(out, "Imported 1 row into table my_users.\n");

        let dump = "BEGIN;\ncreate table d(a);\ninsert into d values (';');\nCOMMIT;\n";
        assert_eq!(
            import(&mut s, d, "dump.sql", dump, ""),
            "Ran 4 statements.\n"
        );
        assert!(s.schema().read().unwrap().find("d").is_some());
    }

    /// One required column per entry of `schema`, written by `write`.
    fn parquet_file(path: &Path) {
        use parquet::data_type::{ByteArray, ByteArrayType, Int32Type, Int64Type};
        use parquet::file::writer::SerializedFileWriter;
        use parquet::schema::parser::parse_message_type;

        let schema = "message m { \
            required int64 id; \
            optional binary name (UTF8); \
            required binary raw; \
            required int32 day (DATE); \
            required int64 at (TIMESTAMP(NANOS,false)); \
            required int64 price (DECIMAL(10,2)); }";
        let mut writer = SerializedFileWriter::new(
            std::fs::File::create(path).unwrap(),
            Arc::new(parse_message_type(schema).unwrap()),
            Default::default(),
        )
        .unwrap();
        let mut group = writer.next_row_group().unwrap();
        let mut index = 0;
        while let Some(mut column) = group.next_column().unwrap() {
            let bytes = |v: &[&str]| v.iter().map(|s| ByteArray::from(*s)).collect::<Vec<_>>();
            match index {
                0 => column.typed::<Int64Type>().write_batch(&[1, 2], None, None),
                1 => column.typed::<ByteArrayType>().write_batch(
                    &bytes(&["it's"]),
                    Some(&[1, 0]),
                    None,
                ),
                2 => column
                    .typed::<ByteArrayType>()
                    .write_batch(&bytes(&["A", "B"]), None, None),
                3 => column.typed::<Int32Type>().write_batch(&[0, 1], None, None),
                4 => column
                    .typed::<Int64Type>()
                    .write_batch(&[1, 2_000_000_000], None, None),
                _ => column
                    .typed::<Int64Type>()
                    .write_batch(&[1250, -5], None, None),
            }
            .unwrap();
            column.close().unwrap();
            index += 1;
        }
        group.close().unwrap();
        writer.close().unwrap();
    }

    #[test]
    fn imports_parquet() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("items.parquet");
        parquet_file(&path);
        let mut s = session(false);
        s.format = Format::Tsv;
        let out = texts(&s.handle(&format!("\\import @{}", path.display())));
        assert_eq!(out, "Imported 2 rows into new table items.\n");
        assert_eq!(
            texts(&s.handle("select id, name, hex(raw) as raw, day, at, price from items;")),
            "id\tname\traw\tday\tat\tprice\n\
             1\tit's\t41\t1970-01-01\t1970-01-01 00:00:00.000000001\t12.5\n\
             2\t\t42\t1970-01-02\t1970-01-01 00:00:02.000000000\t-0.05\n"
        );

        std::fs::write(&path, "not parquet").unwrap();
        let out = texts(&s.handle(&format!("\\import @{}", path.display())));
        assert!(out.contains("cannot read Parquet file"), "{out}");
    }

    #[test]
    fn failed_import_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut s = session(false);
        s.format = Format::Tsv;
        s.handle("create table t(a integer unique);");
        let out = import(&mut s, d, "t.csv", "a\n1\n1\n", "");
        assert!(out.contains("UNIQUE"), "{out}");
        assert_eq!(texts(&s.handle("select count(*) as n from t;")), "n\n0\n");
        // The table made for a failed import is gone too.
        s.handle("begin;");
        assert!(import(&mut s, d, "n.csv", "a\n1\n", "").contains("transaction"));
        s.handle("rollback;");
        assert!(s.schema().read().unwrap().find("n").is_none());

        let out = import(&mut s, d, "bad.sql", "select 1; select * from nope;", "");
        assert!(out.contains("statement 2 of 2"), "{out}");
        assert!(import(&mut s, d, "x.txt", "", "").contains("unsupported"));
        assert!(texts(&s.handle("\\import @/no/such.csv")).contains("cannot read"));
        assert!(texts(&s.handle("\\import")).contains("usage"));
    }

    struct Recorder(Arc<RwLock<Vec<String>>>);

    impl Progress for Recorder {
        fn advance(&mut self, done: usize, total: usize, unit: &str) {
            self.0
                .write()
                .unwrap()
                .push(format!("{done}/{total} {unit}"));
        }
        fn clear(&mut self) {
            self.0.write().unwrap().push("clear".into());
        }
    }

    #[test]
    fn import_reports_progress() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = session(false);
        let seen = Arc::default();
        s.set_progress(Box::new(Recorder(Arc::clone(&seen))));
        let take = || std::mem::take(&mut *seen.write().unwrap());

        let csv = format!("a\n{}", "1\n".repeat(1200));
        import(&mut s, dir.path(), "n.csv", &csv, "");
        assert_eq!(
            take(),
            [
                "clear",
                "0/1200 rows",
                "500/1200 rows",
                "1000/1200 rows",
                "1200/1200 rows",
                "clear"
            ]
        );
        import(&mut s, dir.path(), "d.sql", "select 1; select 2;", "");
        assert_eq!(
            take(),
            [
                "clear",
                "0/2 statements",
                "1/2 statements",
                "2/2 statements",
                "clear"
            ]
        );
    }

    #[test]
    fn safeguard_covers_sql_dumps() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = session(false);
        s.set_safeguard(Some(Safeguard::Confirm));
        let sql = "create table t(a); delete from t;";
        let out = import(&mut s, dir.path(), "d.sql", sql, "");
        assert!(out.contains("safeguard"), "{out}");
        assert!(s.schema().read().unwrap().find("t").is_none());
    }

    fn numbers(status: bool, row_limit: u64) -> Session {
        let mut s = session(status);
        s.handle("create table t(n); insert into t values (1),(2),(3),(4),(5);");
        s.use_settings(row_limit, None);
        s
    }

    fn page(out: &[Output]) -> ResultPage {
        match &out[0] {
            Output::Page(p) => (**p).clone(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn row_limit_pages_through_a_query() {
        let mut s = numbers(true, 2);
        s.format = Format::Tsv;
        let mut p = page(&s.handle("select n from t order by n;"));
        assert_eq!(p.text, "n\n1\n2\n");
        assert_eq!(p.summary(), "showing 2 out of 5 rows");
        s.turn_page(&mut p, 4).unwrap();
        assert_eq!(p.text, "n\n5\n");
        assert_eq!(p.summary(), "showing 5-5 out of 5 rows");
        assert!(p.has_previous() && !p.has_next());
    }

    #[test]
    fn sent_statements_are_listed_as_sent_to_the_server() {
        let mut s = numbers(true, 2);
        let mut p = page(&s.handle("select n from t order by n;"));
        // The limit added and the count that followed are both listed.
        let sent = s.take_sent();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent[0].to_lowercase().contains("limit 2"), "{sent:?}");
        assert!(sent[1].to_lowercase().contains("count"), "{sent:?}");
        assert!(s.take_sent().is_empty());
        // So is each page turned to.
        s.turn_page(&mut p, 2).unwrap();
        let sent = s.take_sent();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].to_lowercase().contains("offset 2"), "{sent:?}");
        // Without a limit, what was typed is what was sent; a failed
        // statement was still sent; a command sends nothing.
        let mut s = numbers(false, 2);
        s.handle("select n from t; select * from nope;");
        assert_eq!(s.take_sent().len(), 2);
        s.handle("\\help");
        assert!(s.take_sent().is_empty());
    }

    #[test]
    fn row_limit_is_off_for_zero_batch_and_own_limit() {
        for (mut s, sql) in [
            (numbers(true, 0), "select n from t;"),
            (numbers(false, 2), "select n from t;"),
            (numbers(true, 2), "select n from t limit 4;"),
        ] {
            assert!(matches!(&s.handle(sql)[0], Output::Text(_)), "{sql}");
        }
    }

    #[test]
    fn status_line_formats() {
        let d = Duration::from_millis(1500);
        assert_eq!(
            status_line(&StatementResult::Affected(1), d),
            "Query OK, 1 row affected, 1.500s"
        );
        assert_eq!(
            status_line(&StatementResult::Rows(ResultSet::new(&["a"])), d),
            "0 rows in set, 1.500s"
        );
    }

    #[test]
    fn interrupt_slot_cancels_running_query() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut s = session(false);
        // The interrupt slot is process-wide and other tests running in parallel
        // re-arm and clear it, so re-arm this session's handle before each trigger
        // until the query has returned.
        let handle = s.client_mut().unwrap().interrupt_handle();
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        let t = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
                let _armed = interrupt::arm(Arc::clone(&handle));
                interrupt::trigger();
            }
        });
        let out = s.handle(
            "with recursive c(x) as (select 1 union all select x+1 from c) select count(*) from c;",
        );
        done.store(true, Ordering::Relaxed);
        t.join().unwrap();
        assert!(matches!(&out[0], Output::Error(e) if e.contains("interrupted")));
        assert!(texts(&s.handle("select 1;")).contains("│ 1 │"));
    }
}
