//! What `\export` needs from a client, and the type that lets it read and nothing else.
//!
//! A client implements [`Export`] to say how its server is exported: what to
//! recreate, how SQL is written for it, and how to read in a transaction that
//! cannot write. `\export` itself only ever holds a [`ReadOnlyClient`], which
//! has no way to run an arbitrary statement.

use crate::import::data::{Cell, ColumnType, literal, quote_ident};
use crate::server::Server;

use super::{Client, ClientError, ExportPlan, ExportTable, ResultSet, StatementResult, Value};

/// The server-specific steps of an export. Every client implements it; a new
/// client gets a compile error until it supplies the required ones.
pub trait Export: Client {
    /// Starts a read-only transaction that sees one snapshot: nothing can be
    /// written through it, and writes by others stay out of it. Fails, changing
    /// nothing, when a transaction is already open.
    fn begin_read_only(&mut self) -> Result<(), ClientError>;

    /// Ends the transaction of [`Export::begin_read_only`], whatever came of it.
    fn end_read_only(&mut self);

    /// How to recreate every table and view of the current database, or only
    /// `table`. Fails when `table` is not a table.
    fn export_plan(&mut self, table: Option<&str>) -> Result<ExportPlan, ClientError>;

    /// The table that `name` refers to, as the server spells it. Names are
    /// matched ignoring case unless the server tells them apart.
    fn resolve_table(&mut self, name: &str) -> Result<String, ClientError> {
        let tables = self.tables(None)?;
        if tables.iter().any(|t| t == name) {
            return Ok(name.to_string());
        }
        let other = tables.into_iter().find(|t| t.eq_ignore_ascii_case(name));
        Ok(other.unwrap_or_else(|| name.to_string()))
    }

    /// `name` quoted as an identifier.
    fn quote_ident(&self, name: &str) -> String {
        quote_ident(self.server(), name)
    }

    /// How a `NaN` or infinite `REAL` is written: the server has no number for it.
    fn non_finite(&self, value: f64) -> Value {
        Value::Text(
            if value.is_nan() {
                "NaN"
            } else if value > 0.0 {
                "Infinity"
            } else {
                "-Infinity"
            }
            .into(),
        )
    }

    /// The SQL literal that gives `value` back. `boolean` is whether its column
    /// is declared boolean.
    fn sql_literal(&self, value: &Value, boolean: bool) -> Result<String, String> {
        let replacement;
        let value = match value {
            Value::Real(r) if !r.is_finite() => {
                replacement = self.non_finite(*r);
                &replacement
            }
            v => v,
        };
        let cell = match value {
            Value::Null => Cell::Null,
            v if boolean && as_bool(v).is_some() => Cell::Bool(as_bool(v) == Some(true)),
            Value::Integer(i) => Cell::Number(i.to_string()),
            Value::Real(r) if r.is_finite() => Cell::Number(format!("{r:?}")),
            Value::Real(_) => unreachable!("a real that is not finite was replaced"),
            Value::Numeric(n) => Cell::Number(n.clone()),
            Value::Text(t) if t.contains('\0') => {
                return Err("text with NUL characters cannot be written as SQL".into());
            }
            Value::Text(t) => Cell::Text(t.clone()),
            Value::Blob(b) => Cell::Bytes(b.clone()),
        };
        // Any type but `Text` leaves numbers unquoted.
        Ok(literal(self.server(), ColumnType::Integer, &cell))
    }
}

/// The value of a boolean column as a boolean: `0`/`1`, or PostgreSQL's `f`/`t`.
pub(crate) fn as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Integer(0) => Some(false),
        Value::Integer(1) => Some(true),
        Value::Text(t) if t == "f" => Some(false),
        Value::Text(t) if t == "t" => Some(true),
        _ => None,
    }
}

/// A client inside a read-only transaction. It offers what an export reads and
/// nothing that runs SQL of the caller's choosing, so it cannot write: the type
/// is the guarantee, the transaction is the backstop. Dropping it ends the
/// transaction, on success, on error and on cancel alike.
///
/// ```compile_fail
/// fn write(client: &mut dato::client::ReadOnlyClient) {
///     let _ = client.execute("DROP TABLE t");
/// }
/// ```
pub struct ReadOnlyClient<'a> {
    inner: &'a mut dyn Export,
}

impl<'a> ReadOnlyClient<'a> {
    /// Starts the transaction. Fails when one is already open.
    pub fn begin(client: &'a mut dyn Client) -> Result<Self, ClientError> {
        let inner = client.exporter();
        inner.begin_read_only()?;
        Ok(Self { inner })
    }

    pub fn server(&self) -> Server {
        self.inner.server()
    }

    pub fn resolve_table(&mut self, name: &str) -> Result<String, ClientError> {
        self.inner.resolve_table(name)
    }

    pub fn plan(&mut self, table: Option<&str>) -> Result<ExportPlan, ClientError> {
        self.inner.export_plan(table)
    }

    pub fn quote_ident(&self, name: &str) -> String {
        self.inner.quote_ident(name)
    }

    pub fn sql_literal(&self, value: &Value, boolean: bool) -> Result<String, String> {
        self.inner.sql_literal(value, boolean)
    }

    /// Every row of the columns `table` can be given back.
    pub fn rows(&mut self, table: &ExportTable) -> Result<ResultSet, ClientError> {
        let columns: Vec<String> = table
            .columns
            .iter()
            .map(|c| self.inner.quote_ident(c))
            .collect();
        let sql = format!(
            "SELECT {} FROM {}",
            columns.join(", "),
            self.inner.quote_ident(&table.name)
        );
        match self.inner.execute(&sql)?.pop() {
            Some(StatementResult::Rows(rs)) => Ok(rs),
            _ => Err(ClientError::Unsupported(format!(
                "cannot read table {}",
                table.name
            ))),
        }
    }
}

impl Drop for ReadOnlyClient<'_> {
    fn drop(&mut self) {
        self.inner.end_read_only();
    }
}
