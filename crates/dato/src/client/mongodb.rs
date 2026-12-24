//! MongoDB client built on the sync `mongodb` driver.
//!
//! MongoDB has no SQL, so statements are read in the shell's syntax (see
//! [`shell`]): `show collections`, `use app`, `db.users.find({age: {$gt: 30}})`.
//! Collections play the role of tables; their columns are the fields of a
//! sample of documents.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ::mongodb::bson::{Bson, Document, doc};
use ::mongodb::options::{ClientOptions, Credential, ServerAddress};
use ::mongodb::results::CollectionType;
use ::mongodb::sync::{Client as Mongo, Collection, Database};

use crate::dialect::mongodb::RULES;
use crate::server::Server;
use crate::sql::split_statements_with;

use super::{
    Client, ClientError, ColumnInfo, Constraints, Export, ExportPlan, Interrupt, ResultSet,
    StatementResult, Value,
};

pub use options::MongoOptions;
use shell::{Call, Statement};

mod options;
pub mod shell;
mod value;

/// Documents read to find the fields of a collection.
const SAMPLE: i64 = 100;

/// Databases that hold server metadata, left out of `db.` completion.
const SYSTEM_DATABASES: &[&str] = &["admin", "config", "local"];

pub struct MongoClient {
    client: Mongo,
    database: String,
    label: String,
    interrupted: Arc<AtomicBool>,
}

/// Stops the running statement between two documents of its cursor. The
/// driver cannot cancel a command that is already on the wire.
struct MongoInterrupt(Arc<AtomicBool>);

impl Interrupt for MongoInterrupt {
    fn interrupt(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn sql_err(e: impl std::fmt::Display) -> ClientError {
    ClientError::Sql {
        message: e.to_string(),
        partial: Vec::new(),
    }
}

fn fail(message: impl Into<String>) -> ClientError {
    ClientError::Sql {
        message: message.into(),
        partial: Vec::new(),
    }
}

pub fn open(opts: &MongoOptions) -> Result<Box<dyn Client>, ClientError> {
    Ok(Box::new(MongoClient::open(opts)?))
}

impl MongoClient {
    pub fn open(opts: &MongoOptions) -> Result<Self, ClientError> {
        let open_err = |e: ::mongodb::error::Error| ClientError::Open(e.to_string());
        let mut co = match &opts.uri {
            Some(uri) => {
                let mut co = ClientOptions::parse(uri).run().map_err(open_err)?;
                // A password kept apart from the string (saved connections, `-p`).
                if let (Some(c), Some(p)) = (co.credential.as_mut(), &opts.password) {
                    c.password.get_or_insert_with(|| p.clone());
                }
                co
            }
            None => {
                let mut co = ClientOptions::default();
                co.hosts = vec![ServerAddress::Tcp {
                    host: opts.host.clone(),
                    port: Some(opts.port),
                }];
                if !opts.user.is_empty() {
                    co.credential = Some(
                        Credential::builder()
                            .username(opts.user.clone())
                            .password(opts.password.clone())
                            .source(opts.auth_source.clone())
                            .build(),
                    );
                }
                co
            }
        };
        co.app_name.get_or_insert_with(|| "dato".into());
        co.server_selection_timeout
            .get_or_insert(Duration::from_secs(10));
        let database = opts
            .database
            .clone()
            .or_else(|| co.default_database.clone())
            .unwrap_or_else(|| "test".into());
        let label = match co.hosts.first() {
            Some(ServerAddress::Tcp { host, port }) => match port {
                Some(p) => format!("{host}:{p}"),
                None => host.clone(),
            },
            #[allow(unreachable_patterns)]
            _ => "mongodb".into(),
        };
        let client = Mongo::with_options(co).map_err(open_err)?;
        // The driver connects lazily: fail now, not on the first statement.
        client
            .database(&database)
            .run_command(doc! { "ping": 1 })
            .run()
            .map_err(open_err)?;
        Ok(Self {
            client,
            database,
            label,
            interrupted: Arc::new(AtomicBool::new(false)),
        })
    }

    fn db(&self) -> Database {
        self.client.database(&self.database)
    }

    fn coll(&self, name: &str) -> Collection<Document> {
        self.db().collection(name)
    }

    fn check_interrupt(&self) -> Result<(), ClientError> {
        if self.interrupted.load(Ordering::SeqCst) {
            Err(ClientError::Interrupted {
                partial: Vec::new(),
            })
        } else {
            Ok(())
        }
    }

    fn run_one(&mut self, stmt: &str) -> Result<StatementResult, ClientError> {
        match shell::parse(stmt).map_err(fail)? {
            Statement::ShowDatabases => self.databases().map(StatementResult::Rows),
            Statement::ShowCollections => {
                let mut rs = ResultSet::new(&["name"]);
                rs.rows = self
                    .tables(None)?
                    .into_iter()
                    .map(|n| vec![Value::Text(n)])
                    .collect();
                Ok(StatementResult::Rows(rs))
            }
            Statement::Use(db) => {
                self.database = db;
                Ok(StatementResult::Affected(0))
            }
            Statement::Call(call) => self.call(call),
        }
    }

    fn call(&mut self, call: Call) -> Result<StatementResult, ClientError> {
        match call.collection.clone() {
            None => self.db_call(call),
            Some(name) => self.coll_call(&name, call),
        }
    }

    fn db_call(&mut self, call: Call) -> Result<StatementResult, ClientError> {
        let db = self.db();
        match (call.method.as_str(), call.args.as_slice()) {
            ("getCollectionNames", []) => {
                let mut rs = ResultSet::new(&["name"]);
                rs.rows = self
                    .tables(None)?
                    .into_iter()
                    .map(|n| vec![Value::Text(n)])
                    .collect();
                Ok(StatementResult::Rows(rs))
            }
            ("getName", []) => {
                let mut rs = ResultSet::new(&["name"]);
                rs.rows.push(vec![Value::Text(self.database.clone())]);
                Ok(StatementResult::Rows(rs))
            }
            ("stats", []) => one_doc(
                db.run_command(doc! { "dbStats": 1 })
                    .run()
                    .map_err(sql_err)?,
            ),
            ("runCommand", [Bson::Document(cmd)]) => {
                one_doc(db.run_command(cmd.clone()).run().map_err(sql_err)?)
            }
            ("runCommand", [Bson::String(cmd)]) => one_doc(
                db.run_command(doc! { cmd.as_str(): 1 })
                    .run()
                    .map_err(sql_err)?,
            ),
            ("createCollection", [Bson::String(name)]) => {
                db.create_collection(name).run().map_err(sql_err)?;
                Ok(StatementResult::Affected(0))
            }
            ("dropDatabase", []) => {
                db.drop().run().map_err(sql_err)?;
                Ok(StatementResult::Affected(0))
            }
            (m, _) => Err(fail(format!("unsupported call: db.{m}(...)"))),
        }
    }

    fn collect(
        &self,
        cursor: impl Iterator<Item = ::mongodb::error::Result<Document>>,
    ) -> Result<Vec<Document>, ClientError> {
        let mut docs = Vec::new();
        for d in cursor {
            self.check_interrupt()?;
            docs.push(d.map_err(sql_err)?);
        }
        Ok(docs)
    }

    fn coll_call(&mut self, name: &str, call: Call) -> Result<StatementResult, ClientError> {
        let coll = self.coll(name);
        let args = call.args.as_slice();
        let filter = |i: usize| -> Result<Document, ClientError> { arg_doc(args, i) };
        match call.method.as_str() {
            "find" | "findOne" => {
                let one = call.method == "findOne";
                let mut find = coll.find(filter(0)?);
                if args.len() > 1 {
                    find = find.projection(arg_doc(args, 1)?);
                }
                for (name, a) in &call.chain {
                    find = match (name.as_str(), a.as_slice()) {
                        ("sort", _) => find.sort(arg_doc(a, 0)?),
                        ("projection" | "project", _) => find.projection(arg_doc(a, 0)?),
                        ("limit", _) => find.limit(arg_int(a, 0)?),
                        ("skip", _) => find.skip(
                            u64::try_from(arg_int(a, 0)?)
                                .map_err(|_| fail("skip must not be negative"))?,
                        ),
                        ("pretty" | "toArray", []) => find,
                        _ => return Err(fail(format!("unsupported cursor method: {name}(...)"))),
                    };
                }
                if one {
                    find = find.limit(-1);
                }
                let docs = self.collect(find.run().map_err(sql_err)?)?;
                Ok(StatementResult::Rows(value::result_set(&docs)))
            }
            "aggregate" => {
                let pipeline = match args.first() {
                    Some(Bson::Array(stages)) => stages
                        .iter()
                        .map(|s| match s {
                            Bson::Document(d) => Ok(d.clone()),
                            _ => Err(fail("pipeline stages must be documents")),
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                    _ => return Err(fail("aggregate takes a pipeline array")),
                };
                let docs = self.collect(coll.aggregate(pipeline).run().map_err(sql_err)?)?;
                Ok(StatementResult::Rows(value::result_set(&docs)))
            }
            "countDocuments" | "count" => {
                let n = coll.count_documents(filter(0)?).run().map_err(sql_err)?;
                Ok(count(n))
            }
            "estimatedDocumentCount" => Ok(count(
                coll.estimated_document_count().run().map_err(sql_err)?,
            )),
            "distinct" => {
                let Some(Bson::String(field)) = args.first() else {
                    return Err(fail("distinct takes a field name"));
                };
                let values = coll.distinct(field, filter(1)?).run().map_err(sql_err)?;
                let mut rs = ResultSet::new(&[field]);
                rs.rows = values.iter().map(|b| vec![value::value_of(b)]).collect();
                Ok(StatementResult::Rows(rs))
            }
            "insertOne" => {
                coll.insert_one(filter(0)?).run().map_err(sql_err)?;
                Ok(StatementResult::Affected(1))
            }
            "insertMany" => {
                let docs = match args.first() {
                    Some(Bson::Array(items)) => items
                        .iter()
                        .map(|d| match d {
                            Bson::Document(d) => Ok(d.clone()),
                            _ => Err(fail("insertMany takes an array of documents")),
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                    _ => return Err(fail("insertMany takes an array of documents")),
                };
                let n = coll
                    .insert_many(docs)
                    .run()
                    .map_err(sql_err)?
                    .inserted_ids
                    .len();
                Ok(StatementResult::Affected(n as u64))
            }
            m @ ("updateOne" | "updateMany") => {
                let update = update_arg(args)?;
                let upsert = upsert(args);
                let r = if m == "updateOne" {
                    coll.update_one(filter(0)?, update).upsert(upsert).run()
                } else {
                    coll.update_many(filter(0)?, update).upsert(upsert).run()
                }
                .map_err(sql_err)?;
                Ok(StatementResult::Affected(
                    r.modified_count + u64::from(r.upserted_id.is_some()),
                ))
            }
            "replaceOne" => {
                let r = coll
                    .replace_one(filter(0)?, arg_doc(args, 1)?)
                    .upsert(upsert(args))
                    .run()
                    .map_err(sql_err)?;
                Ok(StatementResult::Affected(
                    r.modified_count + u64::from(r.upserted_id.is_some()),
                ))
            }
            "deleteOne" => Ok(StatementResult::Affected(
                coll.delete_one(filter(0)?)
                    .run()
                    .map_err(sql_err)?
                    .deleted_count,
            )),
            "deleteMany" => Ok(StatementResult::Affected(
                coll.delete_many(filter(0)?)
                    .run()
                    .map_err(sql_err)?
                    .deleted_count,
            )),
            "getIndexes" => self.indexes(Some(name)).map(StatementResult::Rows),
            "drop" => {
                coll.drop().run().map_err(sql_err)?;
                Ok(StatementResult::Affected(0))
            }
            m => Err(fail(format!("unsupported call: db.{name}.{m}(...)"))),
        }
    }

    /// Documents read to describe `table`.
    fn sample(&self, table: &str) -> Result<Vec<Document>, ClientError> {
        let cursor = self
            .coll(table)
            .find(doc! {})
            .limit(SAMPLE)
            .run()
            .map_err(sql_err)?;
        self.collect(cursor)
    }

    fn collection_specs(&self) -> Result<Vec<(String, CollectionType)>, ClientError> {
        let mut out = Vec::new();
        for spec in self.db().list_collections().run().map_err(sql_err)? {
            let spec = spec.map_err(sql_err)?;
            out.push((spec.name, spec.collection_type));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }
}

fn count(n: u64) -> StatementResult {
    let mut rs = ResultSet::new(&["count"]);
    rs.rows
        .push(vec![Value::Integer(i64::try_from(n).unwrap_or(i64::MAX))]);
    StatementResult::Rows(rs)
}

fn one_doc(d: Document) -> Result<StatementResult, ClientError> {
    Ok(StatementResult::Rows(value::result_set(&[d])))
}

/// Argument `i` as a document; a missing one is `{}`.
fn arg_doc(args: &[Bson], i: usize) -> Result<Document, ClientError> {
    match args.get(i) {
        None | Some(Bson::Null) => Ok(Document::new()),
        Some(Bson::Document(d)) => Ok(d.clone()),
        Some(_) => Err(fail(format!("argument {} must be a document", i + 1))),
    }
}

fn arg_int(args: &[Bson], i: usize) -> Result<i64, ClientError> {
    match args.get(i) {
        Some(Bson::Int32(n)) => Ok(i64::from(*n)),
        Some(Bson::Int64(n)) => Ok(*n),
        Some(Bson::Double(n)) if n.fract() == 0.0 => Ok(*n as i64),
        _ => Err(fail(format!("argument {} must be an integer", i + 1))),
    }
}

/// The update of `updateOne`/`updateMany`: an operator document or a pipeline.
fn update_arg(args: &[Bson]) -> Result<::mongodb::options::UpdateModifications, ClientError> {
    match args.get(1) {
        Some(Bson::Document(d)) => Ok(d.clone().into()),
        Some(Bson::Array(stages)) => Ok(stages
            .iter()
            .filter_map(|s| s.as_document().cloned())
            .collect::<Vec<_>>()
            .into()),
        _ => Err(fail("the update must be a document or a pipeline array")),
    }
}

/// `{upsert: true}` in the last argument.
fn upsert(args: &[Bson]) -> bool {
    matches!(args.get(2), Some(Bson::Document(o)) if o.get_bool("upsert").unwrap_or(false))
}

impl Client for MongoClient {
    fn server(&self) -> Server {
        Server::MongoDb
    }

    fn execute(&mut self, sql: &str) -> Result<Vec<StatementResult>, ClientError> {
        self.interrupted.store(false, Ordering::SeqCst);
        let mut results = Vec::new();
        for stmt in split_statements_with(sql, &RULES) {
            match self.run_one(stmt) {
                Ok(r) => results.push(r),
                Err(ClientError::Sql { message, .. }) => {
                    return Err(ClientError::Sql {
                        message,
                        partial: results,
                    });
                }
                Err(ClientError::Interrupted { .. }) => {
                    return Err(ClientError::Interrupted { partial: results });
                }
                Err(e) => return Err(e),
            }
        }
        Ok(results)
    }

    fn tables(&mut self, prefix: Option<&str>) -> Result<Vec<String>, ClientError> {
        let prefix = prefix.unwrap_or("");
        Ok(self
            .collection_specs()?
            .into_iter()
            .map(|(n, _)| n)
            .filter(|n| n.starts_with(prefix) && !n.starts_with("system."))
            .collect())
    }

    fn views(&mut self, prefix: Option<&str>) -> Result<Vec<String>, ClientError> {
        let prefix = prefix.unwrap_or("");
        Ok(self
            .collection_specs()?
            .into_iter()
            .filter(|(n, t)| *t == CollectionType::View && n.starts_with(prefix))
            .map(|(n, _)| n)
            .collect())
    }

    fn indexes(&mut self, table: Option<&str>) -> Result<ResultSet, ClientError> {
        let names = match table {
            Some(t) => vec![t.to_string()],
            None => self.tables(None)?,
        };
        let mut rs = ResultSet::new(&["name", "sql"]);
        for table in names {
            for index in self.coll(&table).list_indexes().run().map_err(sql_err)? {
                let index = index.map_err(sql_err)?;
                let opts = index.options.unwrap_or_default();
                let key = value::json(&Bson::Document(index.keys));
                let mut text = format!("db.{table}.createIndex({key}");
                if opts.unique == Some(true) {
                    text.push_str(", {unique: true}");
                }
                text.push(')');
                rs.rows.push(vec![
                    Value::Text(opts.name.unwrap_or_default()),
                    Value::Text(text),
                ]);
            }
        }
        Ok(rs)
    }

    fn schema(&mut self, table: Option<&str>) -> Result<Vec<String>, ClientError> {
        let names = match table {
            Some(t) => vec![self.resolve_table(t)?],
            None => self.tables(None)?,
        };
        Ok(names
            .into_iter()
            .map(|n| format!("db.createCollection({})", value::json(&Bson::String(n))))
            .collect())
    }

    fn databases(&mut self) -> Result<ResultSet, ClientError> {
        let mut rs = ResultSet::new(&["name", "size_on_disk"]);
        for d in self.client.list_databases().run().map_err(sql_err)? {
            rs.rows.push(vec![
                Value::Text(d.name),
                Value::Integer(i64::try_from(d.size_on_disk).unwrap_or(i64::MAX)),
            ]);
        }
        Ok(rs)
    }

    /// The fields of a sample of documents, with the type seen first.
    fn columns(&mut self, table: &str) -> Result<Vec<ColumnInfo>, ClientError> {
        let table = self.resolve_table(table)?;
        let docs = self.sample(&table)?;
        let rs = value::result_set(&docs);
        Ok(rs
            .columns
            .into_iter()
            .zip(rs.meta)
            .map(|(name, m)| ColumnInfo {
                primary_key: m.primary_key,
                type_name: m.type_name.unwrap_or_else(|| "null".into()),
                not_null: !docs.is_empty()
                    && docs
                        .iter()
                        .all(|d| !matches!(d.get(&name), None | Some(Bson::Null))),
                default: None,
                name,
            })
            .collect())
    }

    fn constraints(&mut self, _table: &str) -> Result<Constraints, ClientError> {
        Ok(Constraints::default())
    }

    fn exporter(&mut self) -> &mut dyn Export {
        self
    }

    fn interrupt_handle(&self) -> Arc<dyn Interrupt> {
        Arc::new(MongoInterrupt(self.interrupted.clone()))
    }

    fn prompt_label(&self) -> String {
        self.label.clone()
    }

    fn database(&self) -> Option<String> {
        Some(self.database.clone())
    }

    fn database_names(&mut self) -> Result<Vec<String>, ClientError> {
        let mut names = self.client.list_database_names().run().map_err(sql_err)?;
        names.retain(|n| !SYSTEM_DATABASES.contains(&n.as_str()));
        names.sort();
        Ok(names)
    }

    fn qualified_tables(&mut self) -> Result<Vec<(String, String)>, ClientError> {
        let mut out = Vec::new();
        for db in self.database_names()? {
            let mut names = self
                .client
                .database(&db)
                .list_collection_names()
                .run()
                .map_err(sql_err)?;
            names.sort();
            out.extend(names.into_iter().map(|n| (db.clone(), n)));
        }
        Ok(out)
    }
}

impl Export for MongoClient {
    fn begin_read_only(&mut self) -> Result<(), ClientError> {
        Ok(())
    }

    fn end_read_only(&mut self) {}

    fn export_plan(&mut self, _table: Option<&str>) -> Result<ExportPlan, ClientError> {
        Err(ClientError::Unsupported(
            "\\export is not supported for MongoDB connections".into(),
        ))
    }
}
