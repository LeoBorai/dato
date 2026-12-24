//! Saved connections, kept in `~/.dato/connections.json`.
//!
//! Connection details are stored without the password. The password is kept
//! only when the user ticks "Save password" in the connect wizard, in which
//! case it is written in clear text to a file only the user can read (`0600`).

use std::io;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::auth::vault::{SecretType, VaultConfig};
use crate::client::psql::SslMode;
use crate::client::{ConnectOptions, FileOptions, MongoOptions, MySqlOptions, PsqlOptions};
use crate::safeguard::Safeguard;
use crate::server::Server;

/// The environment a connection points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    Local,
    Testing,
    Development,
    Staging,
    Production,
}

impl Tag {
    const ALL: [Tag; 5] = [
        Tag::Local,
        Tag::Testing,
        Tag::Development,
        Tag::Staging,
        Tag::Production,
    ];

    /// The name stored in the file and shown to the user.
    pub fn name(self) -> &'static str {
        match self {
            Tag::Local => "local",
            Tag::Testing => "testing",
            Tag::Development => "development",
            Tag::Staging => "staging",
            Tag::Production => "production",
        }
    }

    /// The tag called `name`; `None` for any other value.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.name() == name)
    }
}

/// One entry of the saved connections list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedConnection {
    pub name: String,
    /// Holds a password only when the user chose to save it. Otherwise
    /// `password_required` tells whether to ask for one when connecting.
    pub opts: ConnectOptions,
    /// Seconds since the Unix epoch.
    pub last_used: u64,
    /// `None` for an untagged connection.
    pub tag: Option<Tag>,
    /// `None` for a connection without safeguards.
    pub safeguard: Option<Safeguard>,
}

/// Characters of a host the welcome screen shows.
const HOST_SHOWN: usize = 128;

impl SavedConnection {
    pub fn server(&self) -> Server {
        self.opts.server()
    }

    /// `user@host:port`, or the database file for SQLite.
    pub fn detail(&self) -> String {
        match &self.opts {
            ConnectOptions::Sqlite { path } => path
                .as_deref()
                .map_or_else(|| ":memory:".into(), crate::paths::collapse_home),
            ConnectOptions::File(o) => files_summary(&o.paths),
            ConnectOptions::MySql(o) => {
                format!(
                    "{}@{}:{}",
                    shown_user(&o.user, o.vault.as_ref()),
                    o.host,
                    o.port
                )
            }
            ConnectOptions::Psql(o) => {
                format!(
                    "{}@{}:{}",
                    shown_user(&o.user, o.vault.as_ref()),
                    o.host,
                    o.port
                )
            }
            ConnectOptions::MongoDb(o) => mongo_detail(o),
        }
    }

    /// What it opens: the database's name, or the file for SQLite.
    pub fn database(&self) -> String {
        match &self.opts {
            ConnectOptions::Sqlite { .. } | ConnectOptions::File(_) => self.detail(),
            ConnectOptions::MySql(o) => o.database.clone().unwrap_or_else(|| "(default)".into()),
            ConnectOptions::Psql(o) => o.dbname.clone().unwrap_or_else(|| "(default)".into()),
            ConnectOptions::MongoDb(o) => o.database.clone().unwrap_or_else(|| "(default)".into()),
        }
    }

    /// Where it connects and as whom: `host:port` and the user. The host is cut
    /// to 128 characters. `None` for SQLite, which opens a file.
    pub fn endpoint(&self) -> Option<(String, String)> {
        let (host, port, user, vault) = match &self.opts {
            ConnectOptions::Sqlite { .. } | ConnectOptions::File(_) => return None,
            ConnectOptions::MySql(o) => (&o.host, o.port, &o.user, o.vault.as_ref()),
            ConnectOptions::Psql(o) => (&o.host, o.port, &o.user, o.vault.as_ref()),
            ConnectOptions::MongoDb(o) => {
                return Some((o.endpoint(), o.user_name()));
            }
        };
        let host = if host.chars().count() > HOST_SHOWN {
            let cut: String = host.chars().take(HOST_SHOWN).collect();
            format!("{cut}…")
        } else {
            host.clone()
        };
        Some((
            format!("{host}:{port}"),
            shown_user(user, vault).to_string(),
        ))
    }

    fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("name".into(), json!(self.name));
        m.insert("server".into(), json!(self.server().name()));
        m.insert("last_used".into(), json!(self.last_used));
        m.insert("tag".into(), json!(self.tag.map(Tag::name)));
        m.insert(
            "safeguard".into(),
            json!(self.safeguard.map(Safeguard::name)),
        );
        match &self.opts {
            ConnectOptions::Sqlite { path } => {
                m.insert("path".into(), json!(path));
            }
            ConnectOptions::File(o) => {
                m.insert("paths".into(), json!(o.paths));
            }
            ConnectOptions::MySql(o) => {
                m.insert("host".into(), json!(o.host));
                m.insert("port".into(), json!(o.port));
                m.insert("user".into(), json!(o.user));
                m.insert("database".into(), json!(o.database));
                m.insert("socket".into(), json!(o.socket));
                m.insert("password".into(), json!(o.password));
                m.insert("password_required".into(), json!(o.password_required));
                m.insert("vault".into(), vault_to_json(o.vault.as_ref()));
            }
            ConnectOptions::MongoDb(o) => {
                m.insert("uri".into(), json!(o.uri));
                m.insert("host".into(), json!(o.host));
                m.insert("port".into(), json!(o.port));
                m.insert("user".into(), json!(o.user));
                m.insert("database".into(), json!(o.database));
                m.insert("auth_source".into(), json!(o.auth_source));
                m.insert("password".into(), json!(o.password));
                m.insert("password_required".into(), json!(o.password_required));
            }
            ConnectOptions::Psql(o) => {
                m.insert("host".into(), json!(o.host));
                m.insert("port".into(), json!(o.port));
                m.insert("user".into(), json!(o.user));
                m.insert("database".into(), json!(o.dbname));
                m.insert("sslmode".into(), json!(o.sslmode.name()));
                m.insert("sslrootcert".into(), json!(o.sslrootcert));
                m.insert("password".into(), json!(o.password));
                m.insert("password_required".into(), json!(o.password_required));
                m.insert("vault".into(), vault_to_json(o.vault.as_ref()));
            }
        }
        Value::Object(m)
    }

    fn from_json(v: &Value) -> Option<Self> {
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
        let port = |default: u16| {
            v.get("port")
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok())
                .unwrap_or(default)
        };
        let opts = match Server::parse(&text("server")?)? {
            Server::Sqlite => ConnectOptions::Sqlite { path: text("path") },
            Server::File => ConnectOptions::File(FileOptions {
                paths: v
                    .get("paths")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|p| p.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
            }),
            Server::MongoDb => {
                let d = MongoOptions::default();
                ConnectOptions::MongoDb(MongoOptions {
                    uri: text("uri"),
                    host: text("host").unwrap_or(d.host),
                    port: port(d.port),
                    user: text("user").unwrap_or_default(),
                    password: text("password"),
                    password_required: flag("password_required"),
                    auth_source: text("auth_source"),
                    database: text("database"),
                })
            }
            Server::MySql => {
                let d = MySqlOptions::default();
                ConnectOptions::MySql(MySqlOptions {
                    host: text("host").unwrap_or(d.host),
                    port: port(d.port),
                    user: text("user").unwrap_or_default(),
                    password: text("password"),
                    password_required: flag("password_required"),
                    socket: text("socket"),
                    database: text("database"),
                    vault: vault_from_json(v.get("vault")),
                })
            }
            Server::PostgreSql => {
                let d = PsqlOptions::default();
                ConnectOptions::Psql(PsqlOptions {
                    host: text("host").unwrap_or(d.host),
                    port: port(d.port),
                    user: text("user").unwrap_or_default(),
                    password: text("password"),
                    password_required: flag("password_required"),
                    dbname: text("database"),
                    sslmode: text("sslmode")
                        .and_then(|m| m.parse::<SslMode>().ok())
                        .unwrap_or(SslMode::Disable),
                    sslrootcert: text("sslrootcert"),
                    vault: vault_from_json(v.get("vault")),
                })
            }
        };
        Some(SavedConnection {
            name: text("name")?,
            opts,
            last_used: v.get("last_used").and_then(Value::as_u64).unwrap_or(0),
            tag: text("tag").and_then(|t| Tag::parse(&t)),
            // An unrecognized level gets the strictest one.
            safeguard: v.get("safeguard").filter(|s| !s.is_null()).map(|s| {
                s.as_str()
                    .and_then(Safeguard::parse)
                    .unwrap_or(Safeguard::Password)
            }),
        })
    }
}

/// Vault settings as stored; `null` when the password is used instead.
fn vault_to_json(vault: Option<&VaultConfig>) -> Value {
    let Some(c) = vault else {
        return Value::Null;
    };
    json!({
        "secret": c.secret,
        "address": c.address,
        "token_file": c.token_file,
        "ca_cert": c.ca_cert,
        "namespace": c.namespace,
        "secret_type": c.secret_type.name(),
        "username_key": c.username_key,
        "password_key": c.password_key,
    })
}

fn vault_from_json(v: Option<&Value>) -> Option<VaultConfig> {
    let v = v.filter(|v| v.is_object())?;
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let d = VaultConfig::default();
    Some(VaultConfig {
        secret: text("secret").unwrap_or_default(),
        address: text("address"),
        token_file: text("token_file"),
        ca_cert: text("ca_cert"),
        namespace: text("namespace"),
        secret_type: text("secret_type")
            .and_then(|t| t.parse::<SecretType>().ok())
            .unwrap_or(d.secret_type),
        username_key: text("username_key").unwrap_or(d.username_key),
        password_key: text("password_key").unwrap_or(d.password_key),
    })
}

/// The files of a connection: the path itself, or the first one and a count.
fn files_summary(paths: &[String]) -> String {
    match paths {
        [] => "(no files)".into(),
        [one] => crate::paths::collapse_home(one),
        [first, rest @ ..] => format!("{} +{}", crate::paths::collapse_home(first), rest.len()),
    }
}

/// The user shown for a connection: `vault` when Vault provides it.
fn shown_user<'a>(user: &'a str, vault: Option<&VaultConfig>) -> &'a str {
    if user.is_empty() && vault.is_some() {
        "vault"
    } else {
        user
    }
}

/// A name for a connection the user did not name: the database, else the host.
pub fn default_name(opts: &ConnectOptions) -> String {
    match opts {
        ConnectOptions::Sqlite { path } => path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).file_name())
            .map_or_else(|| "memory".into(), |f| f.to_string_lossy().into_owned()),
        // Any file can be loaded later, so no file name describes it.
        ConnectOptions::File(_) => "files".into(),
        ConnectOptions::MySql(o) => o.database.clone().unwrap_or_else(|| o.host.clone()),
        ConnectOptions::Psql(o) => o.dbname.clone().unwrap_or_else(|| o.host.clone()),
        ConnectOptions::MongoDb(o) => o.database.clone().unwrap_or_else(|| o.endpoint()),
    }
}

/// What the prompt shows after the connection name: `user@host:port`, or for
/// SQLite the file and the directory it is in (`dir/app.db`).
pub fn prompt_detail(opts: &ConnectOptions) -> String {
    match opts {
        ConnectOptions::Sqlite { path: None } => ":memory:".into(),
        ConnectOptions::Sqlite { path: Some(p) } => {
            let path = std::path::Path::new(p);
            let file = path.file_name().map(|f| f.to_string_lossy().into_owned());
            let dir = path
                .parent()
                .and_then(|d| d.file_name())
                .map(|d| d.to_string_lossy().into_owned());
            match (dir, file) {
                (Some(d), Some(f)) => format!("{d}/{f}"),
                (None, Some(f)) => f,
                _ => p.clone(),
            }
        }
        ConnectOptions::File(o) => files_summary(&o.paths),
        ConnectOptions::MySql(o) => {
            format!(
                "{}@{}:{}",
                shown_user(&o.user, o.vault.as_ref()),
                o.host,
                o.port
            )
        }
        ConnectOptions::Psql(o) => {
            format!(
                "{}@{}:{}",
                shown_user(&o.user, o.vault.as_ref()),
                o.host,
                o.port
            )
        }
        ConnectOptions::MongoDb(o) => mongo_detail(o),
    }
}

/// `user@host:port` of a MongoDB connection; just the host without a user.
fn mongo_detail(o: &MongoOptions) -> String {
    match o.user_name().as_str() {
        "" => o.endpoint(),
        user => format!("{user}@{}", o.endpoint()),
    }
}

/// Options as they are stored: the password is dropped unless `keep_password`.
/// A dropped password makes the next connect ask for one.
fn sanitize(opts: &ConnectOptions, keep_password: bool) -> ConnectOptions {
    let mut opts = opts.clone();
    let (password, required) = match &mut opts {
        ConnectOptions::Sqlite { .. } | ConnectOptions::File(_) => return opts,
        ConnectOptions::MySql(o) => (&mut o.password, &mut o.password_required),
        ConnectOptions::Psql(o) => (&mut o.password, &mut o.password_required),
        ConnectOptions::MongoDb(o) => {
            // A password inside the connection string must not be stored with it.
            o.take_uri_password();
            (&mut o.password, &mut o.password_required)
        }
    };
    if keep_password && password.is_some() {
        *required = false;
    } else {
        *required |= password.take().is_some();
    }
    opts
}

/// The saved connections, most recently used first.
#[derive(Debug, Clone, Default)]
pub struct Store {
    /// `None` keeps the store in memory only.
    path: Option<PathBuf>,
    items: Vec<SavedConnection>,
}

impl Store {
    pub fn empty(path: Option<PathBuf>) -> Self {
        Self {
            path,
            items: Vec::new(),
        }
    }

    /// Reads the store at `path`; a missing file is an empty store.
    pub fn load(path: PathBuf) -> io::Result<Self> {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Self::empty(Some(path)));
            }
            Err(e) => return Err(e),
        };
        let doc: Value = serde_json::from_str(&text)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let items = doc
            .get("connections")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(SavedConnection::from_json).collect())
            .unwrap_or_default();
        let mut store = Self {
            path: Some(path),
            items,
        };
        store.sort();
        Ok(store)
    }

    pub fn items(&self) -> &[SavedConnection] {
        &self.items
    }

    fn sort(&mut self) {
        self.items.sort_by_key(|c| std::cmp::Reverse(c.last_used));
    }

    /// Adds or replaces the connection called `name`, used at `now`.
    pub fn remember(
        &mut self,
        name: &str,
        opts: &ConnectOptions,
        tag: Option<Tag>,
        keep_password: bool,
        now: u64,
    ) {
        self.items.retain(|c| c.name != name);
        self.items.insert(
            0,
            SavedConnection {
                name: name.to_string(),
                opts: sanitize(opts, keep_password),
                last_used: now,
                tag,
                safeguard: None,
            },
        );
        self.sort();
    }

    /// Replaces the connection called `old`, which may be renamed to `name`.
    /// When it was last used does not change.
    pub fn update(
        &mut self,
        old: &str,
        name: &str,
        opts: &ConnectOptions,
        tag: Option<Tag>,
        keep_password: bool,
    ) {
        if let Some(c) = self.items.iter_mut().find(|c| c.name == old) {
            c.name = name.to_string();
            c.opts = sanitize(opts, keep_password);
            c.tag = tag;
        }
    }

    /// Gives the connection called `name` the options `to`, when it still has
    /// `from`. Returns whether it did.
    pub fn replace_options(
        &mut self,
        name: &str,
        from: &ConnectOptions,
        to: &ConnectOptions,
    ) -> bool {
        match self
            .items
            .iter_mut()
            .find(|c| c.name == name && c.opts == *from)
        {
            Some(c) => {
                c.opts = to.clone();
                true
            }
            None => false,
        }
    }

    /// Removes the connection called `name`. Returns whether there was one.
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|c| c.name != name);
        self.items.len() != before
    }

    /// Sets the safeguard of the connection called `name`.
    pub fn set_safeguard(&mut self, name: &str, safeguard: Option<Safeguard>) {
        if let Some(c) = self.items.iter_mut().find(|c| c.name == name) {
            c.safeguard = safeguard;
        }
    }

    /// Marks the connection called `name` as used at `now`.
    pub fn touch(&mut self, name: &str, now: u64) {
        if let Some(c) = self.items.iter_mut().find(|c| c.name == name) {
            c.last_used = now;
        }
        self.sort();
    }

    /// Writes the store. The file is private to the user on Unix.
    pub fn save(&self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            crate::paths::ensure_dir(dir)?;
        }
        let doc = json!({ "connections": self.items.iter().map(SavedConnection::to_json).collect::<Vec<_>>() });
        let text = serde_json::to_string_pretty(&doc).map_err(io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        write_private(&tmp, text.as_bytes())?;
        std::fs::rename(&tmp, path)
    }
}

fn write_private(path: &std::path::Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)?.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pg(db: &str, password: Option<&str>) -> ConnectOptions {
        ConnectOptions::Psql(PsqlOptions {
            user: "app".into(),
            password: password.map(String::from),
            dbname: Some(db.into()),
            sslmode: SslMode::Require,
            ..Default::default()
        })
    }

    #[test]
    fn password_is_dropped_unless_kept() {
        let mut s = Store::empty(None);
        s.remember("a", &pg("shop", Some("pw")), None, false, 1);
        s.remember("b", &pg("shop", Some("pw")), None, true, 2);
        s.remember("c", &pg("shop", None), None, false, 3);
        let get = |n: &str| match &s.items().iter().find(|c| c.name == n).unwrap().opts {
            ConnectOptions::Psql(o) => (o.password.clone(), o.password_required),
            _ => unreachable!(),
        };
        assert_eq!(get("a"), (None, true));
        assert_eq!(get("b"), (Some("pw".into()), false));
        assert_eq!(get("c"), (None, false));
    }

    #[test]
    fn most_recently_used_first() {
        let mut s = Store::empty(None);
        s.remember("a", &pg("a", None), None, false, 1);
        s.remember("b", &pg("b", None), None, false, 2);
        let names = |s: &Store| s.items().iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&s), ["b", "a"]);
        s.touch("a", 3);
        assert_eq!(names(&s), ["a", "b"]);
        // Same name replaces instead of duplicating.
        s.remember("b", &pg("b2", None), None, false, 4);
        assert_eq!(names(&s), ["b", "a"]);
        assert_eq!(s.items().len(), 2);
    }

    #[test]
    fn round_trips_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        assert!(Store::load(path.clone()).unwrap().items().is_empty());
        let mut s = Store::empty(Some(path.clone()));
        s.remember("shop", &pg("shop", Some("pw")), None, false, 5);
        s.remember(
            "lite",
            &ConnectOptions::sqlite(Some("app.db")),
            None,
            false,
            7,
        );
        s.remember(
            "my",
            &ConnectOptions::MySql(MySqlOptions {
                user: "root".into(),
                database: Some("d".into()),
                ..Default::default()
            }),
            None,
            false,
            6,
        );
        s.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("\"pw\""), "{text}");
        let loaded = Store::load(path.clone()).unwrap();
        assert_eq!(loaded.items(), s.items());
        assert_eq!(loaded.items()[0].name, "lite");
        assert_eq!(loaded.items()[1].detail(), "root@localhost:3306");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn vault_settings_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        let vault = VaultConfig {
            secret: "kv/data/shop".into(),
            address: Some("https://vault:8200".into()),
            token_file: Some("~/.dato/.vault-token".into()),
            ca_cert: Some("/etc/ca.pem".into()),
            namespace: None,
            secret_type: SecretType::Kv2,
            username_key: "user".into(),
            password_key: "pass".into(),
        };
        let opts = ConnectOptions::Psql(PsqlOptions {
            vault: Some(vault.clone()),
            dbname: Some("shop".into()),
            ..Default::default()
        });
        let mut s = Store::empty(Some(path.clone()));
        s.remember("v", &opts, None, false, 1);
        s.save().unwrap();
        let loaded = Store::load(path).unwrap();
        assert_eq!(loaded.items(), s.items());
        let c = &loaded.items()[0];
        assert!(matches!(&c.opts, ConnectOptions::Psql(o) if o.vault.as_ref() == Some(&vault)));
        assert_eq!(c.detail(), "vault@localhost:5432");
        assert_eq!(prompt_detail(&c.opts), "vault@localhost:5432");
        assert_eq!(c.opts.needs_password(), None);
    }

    #[test]
    fn tags_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        let mut s = Store::empty(Some(path.clone()));
        for (i, tag) in Tag::ALL.into_iter().enumerate() {
            let name = tag.name();
            s.remember(name, &pg(name, None), Some(tag), false, i as u64);
        }
        s.remember("untagged", &pg("u", None), None, false, 9);
        s.save().unwrap();
        let loaded = Store::load(path).unwrap();
        assert_eq!(loaded.items(), s.items());
        for c in loaded.items() {
            let expected = Some(c.name.as_str()).filter(|n| *n != "untagged");
            assert_eq!(c.tag.map(Tag::name), expected);
        }
    }

    #[test]
    fn missing_or_unknown_tag_is_untagged() {
        for tag in ["", r#","tag":null"#, r#","tag":"qa""#] {
            let text = format!(r#"{{"name":"a","server":"sqlite"{tag}}}"#);
            let v: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(SavedConnection::from_json(&v).unwrap().tag, None);
        }
    }

    #[test]
    fn safeguard_round_trips_and_fails_closed() {
        let mut s = Store::empty(None);
        s.remember("a", &pg("a", None), None, false, 1);
        s.set_safeguard("a", Some(Safeguard::Confirm));
        let json = s.items()[0].to_json();
        assert_eq!(
            SavedConnection::from_json(&json).as_ref(),
            Some(&s.items()[0])
        );
        for (value, expected) in [("null", None), (r#""9""#, Some(Safeguard::Password))] {
            let text = format!(r#"{{"name":"a","server":"sqlite","safeguard":{value}}}"#);
            let v: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(SavedConnection::from_json(&v).unwrap().safeguard, expected);
        }
    }

    #[test]
    fn update_renames_in_place() {
        let mut s = Store::empty(None);
        s.remember("a", &pg("a", None), None, false, 1);
        s.remember("b", &pg("b", None), None, false, 2);
        s.update("a", "c", &pg("c", Some("pw")), Some(Tag::Staging), false);
        let c = &s.items()[1];
        assert_eq!((c.name.as_str(), c.last_used), ("c", 1));
        assert_eq!(c.tag, Some(Tag::Staging));
        assert!(matches!(&c.opts, ConnectOptions::Psql(o)
            if o.password.is_none() && o.password_required));
        assert_eq!(s.items().len(), 2);
    }

    #[test]
    fn remove_drops_only_that_connection() {
        let mut s = Store::empty(None);
        s.remember("a", &pg("a", None), None, false, 1);
        s.remember("b", &pg("b", None), None, false, 2);
        assert!(s.remove("a"));
        assert!(!s.remove("a"));
        let names: Vec<_> = s.items().iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["b"]);
    }

    #[test]
    fn corrupt_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        std::fs::write(&path, "{nope").unwrap();
        assert!(Store::load(path).is_err());
    }

    #[test]
    fn welcome_lines_name_the_database_and_where_it_is() {
        let c = |opts| SavedConnection {
            name: "x".into(),
            opts,
            last_used: 0,
            tag: None,
            safeguard: None,
        };
        let long = c(pg("shop", None));
        assert_eq!(long.database(), "shop");
        let (at, _) = long.endpoint().unwrap();
        assert_eq!(at, "localhost:5432");
        let mut o = pg("shop", None);
        if let ConnectOptions::Psql(p) = &mut o {
            p.host = "h".repeat(300);
        }
        let (at, _) = c(o).endpoint().unwrap();
        assert_eq!(at.chars().count(), 128 + 1 + ":5432".len());
        assert!(at.contains('…'));
        assert_eq!(c(ConnectOptions::sqlite(None)).endpoint(), None);
    }

    #[test]
    fn prompt_details() {
        assert_eq!(prompt_detail(&pg("shop", None)), "app@localhost:5432");
        let lite = |p| prompt_detail(&ConnectOptions::sqlite(Some(p)));
        assert_eq!(
            lite("/home/u/Code/scout/scout.sqlite3"),
            "scout/scout.sqlite3"
        );
        assert_eq!(lite("app.db"), "app.db");
        assert_eq!(lite("./app.db"), "app.db");
        assert_eq!(lite("data/app.db"), "data/app.db");
        assert_eq!(prompt_detail(&ConnectOptions::sqlite(None)), ":memory:");
    }

    #[test]
    fn default_names() {
        assert_eq!(default_name(&pg("shop", None)), "shop");
        assert_eq!(
            default_name(&ConnectOptions::sqlite(Some("/x/app.db"))),
            "app.db"
        );
        assert_eq!(default_name(&ConnectOptions::sqlite(None)), "memory");
    }
}
