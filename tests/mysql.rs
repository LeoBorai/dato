//! MySQL client tests against a real server.
//!
//! Gated on `DATO_MYSQL_URL` (e.g. `mysql://root:secret@127.0.0.1:3306`). The
//! user must be able to create and drop databases: each test works in its own
//! `dato_test_*` database. Without the variable every test returns early.

use std::time::{Duration, Instant};

use dato::client::{
    self, Client, ClientError, ConnectOptions, MySqlOptions, StatementResult, Value,
};
use dato::render::Format;
use dato::tui::session::Session;

/// Parses `mysql://user[:pass]@host[:port][/db]`.
fn options_from_url(url: &str) -> MySqlOptions {
    let rest = url
        .strip_prefix("mysql://")
        .expect("DATO_MYSQL_URL must start with mysql://");
    let (auth, rest) = rest.rsplit_once('@').unwrap_or(("root", rest));
    let (user, password) = match auth.split_once(':') {
        Some((u, p)) => (u.to_string(), Some(p.to_string())),
        None => (auth.to_string(), None),
    };
    let (hostport, database) = match rest.split_once('/') {
        Some((h, d)) if !d.is_empty() => (h, Some(d.to_string())),
        Some((h, _)) => (h, None),
        None => (rest, None),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().expect("port")),
        None => (hostport.to_string(), 3306),
    };
    MySqlOptions {
        host,
        port,
        user,
        password,
        password_required: false,
        socket: None,
        database,
        vault: None,
    }
}

fn base_options() -> Option<MySqlOptions> {
    match std::env::var("DATO_MYSQL_URL") {
        Ok(url) => Some(options_from_url(&url)),
        Err(_) => {
            eprintln!("DATO_MYSQL_URL not set; skipping MySQL test");
            None
        }
    }
}

/// Options for a fresh, empty database `dato_test_<name>`.
fn fresh_db(name: &str) -> Option<MySqlOptions> {
    let mut opts = base_options()?;
    opts.database = None;
    let db = format!("dato_test_{name}");
    let mut admin = client::open(&ConnectOptions::MySql(opts.clone())).unwrap();
    admin
        .execute(&format!(
            "drop database if exists {db}; create database {db};"
        ))
        .unwrap();
    opts.database = Some(db);
    Some(opts)
}

fn connect(name: &str) -> Option<Box<dyn Client>> {
    let opts = fresh_db(name)?;
    Some(client::open(&ConnectOptions::MySql(opts)).unwrap())
}

fn rows(r: &StatementResult) -> &Vec<Vec<Value>> {
    match r {
        StatementResult::Rows(rs) => &rs.rows,
        other => panic!("expected rows, got {other:?}"),
    }
}

fn text(out: &[dato::tui::session::Output]) -> String {
    format!("{out:?}")
}

#[test]
fn connect_with_database() {
    let Some(mut c) = connect("connect") else {
        return;
    };
    let r = c.execute("select database()").unwrap();
    assert_eq!(rows(&r[0])[0][0], Value::Text("dato_test_connect".into()));
    assert!(c.prompt_label().ends_with("/dato_test_connect"));
}

#[test]
fn wrong_password() {
    let Some(mut opts) = base_options() else {
        return;
    };
    opts.password = Some("definitely-not-the-password".into());
    let err = client::open(&ConnectOptions::MySql(opts)).err().unwrap();
    assert!(err.to_string().contains("Access denied"), "{err}");
}

#[test]
fn two_statements_and_update_count() {
    let Some(mut c) = connect("two") else { return };
    let r = c
        .execute("create table t(a int); insert into t values (1), (2), (3);")
        .unwrap();
    assert_eq!(r.len(), 2);
    assert_eq!(r[1], StatementResult::Affected(3));
    let r = c.execute("update t set a = a + 1;").unwrap();
    assert_eq!(r, vec![StatementResult::Affected(3)]);
}

#[test]
fn error_halts_remaining_statements() {
    let Some(mut c) = connect("halt") else { return };
    let err = c
        .execute("select 1; select * from missing; select 2;")
        .unwrap_err();
    assert!(err.to_string().contains("doesn't exist"), "{err}");
    assert_eq!(err.partial().len(), 1);
    assert_eq!(rows(&err.partial()[0])[0][0], Value::Integer(1));
}

#[test]
fn value_mapping_keeps_precision() {
    let Some(mut c) = connect("values") else {
        return;
    };
    let r = c
        .execute(
            "select cast(18446744073709551615 as unsigned) as u, cast(1.10 as decimal(5,2)) as d, \
             cast('2026-01-02 03:04:05' as datetime) as t, 2.5e0 as f, null as n, x'00ff' as b",
        )
        .unwrap();
    assert_eq!(
        rows(&r[0])[0],
        vec![
            Value::Numeric("18446744073709551615".into()),
            Value::Numeric("1.10".into()),
            Value::Text("2026-01-02 03:04:05".into()),
            Value::Real(2.5),
            Value::Null,
            Value::Blob(vec![0, 255]),
        ]
    );

    let mut s = Session::new(c, Format::Psql, false);
    let out = text(&s.handle("select cast(1.10 as decimal(5,2)) as d;"));
    assert!(out.contains("\\n 1.10 \\n"), "{out}");
}

#[test]
fn tables_views_and_columns() {
    let Some(mut c) = connect("schema") else {
        return;
    };
    c.execute(
        "create table orders(id int primary key, total decimal(10,2) not null); \
         create view big_orders as select * from orders where total > 100;",
    )
    .unwrap();
    assert_eq!(c.tables(None).unwrap(), ["big_orders", "orders"]);
    assert_eq!(c.views(None).unwrap(), ["big_orders"]);
    assert_eq!(c.tables(Some("ord")).unwrap(), ["orders"]);
    let cols = c.columns("orders").unwrap();
    assert_eq!(cols[0].name, "id");
    // MySQL 8 reports `int`, MariaDB `int(11)`.
    assert!(cols[0].type_name.starts_with("int"), "{:?}", cols[0]);
    assert!(cols[0].primary_key);
    assert_eq!(
        (cols[1].name.as_str(), cols[1].type_name.as_str()),
        ("total", "decimal(10,2)")
    );
    assert!(cols[1].not_null && !cols[1].primary_key);

    let rels = c.relations().unwrap();
    let names: Vec<_> = rels.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["big_orders", "orders"]);
    assert_eq!(rels[1].columns.len(), 2);

    assert!(c.schema(Some("orders")).unwrap()[0].contains("CREATE TABLE `orders`"));
    let idx = c.indexes(Some("orders")).unwrap();
    assert_eq!(idx.columns, ["name", "sql"]);
    assert_eq!(idx.rows[0][0], Value::Text("PRIMARY".into()));
}

#[test]
fn databases_command_lists_schemas() {
    let Some(opts) = fresh_db("dblist") else {
        return;
    };
    let mut s = Session::disconnected(Format::Tsv, false);
    s.connect(&ConnectOptions::MySql(opts)).unwrap();
    let out = text(&s.handle("\\l"));
    assert!(out.contains("dato_test_dblist"), "{out}");
    assert!(text(&s.handle(".databases")).contains("dato_test_dblist"));
}

#[test]
fn use_switches_current_database() {
    let Some(opts) = fresh_db("use_a") else {
        return;
    };
    let other = fresh_db("use_b").unwrap();
    let mut s = Session::disconnected(Format::Tsv, false);
    s.connect(&ConnectOptions::MySql(other)).unwrap();
    s.handle("create table contacts(id int);");
    s.connect(&ConnectOptions::MySql(opts)).unwrap();
    assert!(s.prompt_label().ends_with("/dato_test_use_a"));
    assert!(s.schema().read().unwrap().find("contacts").is_none());

    s.handle("use dato_test_use_b;");
    assert!(
        s.prompt_label().ends_with("/dato_test_use_b"),
        "{}",
        s.prompt_label()
    );
    assert!(s.schema().read().unwrap().find("contacts").is_some());
}

#[test]
fn interrupt_stops_query_and_keeps_connection() {
    let Some(mut c) = connect("interrupt") else {
        return;
    };
    let handle = c.interrupt_handle();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        handle.interrupt();
    });
    let started = Instant::now();
    let err = c.execute("select sleep(30);").unwrap_err();
    t.join().unwrap();
    assert!(matches!(err, ClientError::Interrupted { .. }), "{err}");
    assert!(started.elapsed() < Duration::from_secs(5));
    let r = c.execute("select 1").unwrap();
    assert_eq!(rows(&r[0])[0][0], Value::Integer(1));
}

#[test]
fn interrupt_stops_long_running_select() {
    let Some(mut c) = connect("interrupt_heavy") else {
        return;
    };
    let handle = c.interrupt_handle();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        handle.interrupt();
    });
    let started = Instant::now();
    let err = c
        .execute("select benchmark(10000000000, md5('x'));")
        .unwrap_err();
    t.join().unwrap();
    assert!(matches!(err, ClientError::Interrupted { .. }), "{err}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(c.execute("select 1").is_ok());
}

mod export {
    use dato::client::{self, ConnectOptions};
    use dato::render::Format;
    use dato::tui::session::{Output, Session};

    use super::fresh_db;

    const SETUP: &str = "\
        create table parent(id int primary key, name varchar(50), ok boolean, score double);
        create table child(id int auto_increment primary key, parent_id int, data blob,
            twice int generated always as (parent_id * 2) stored,
            constraint child_parent foreign key (parent_id) references parent(id));
        create index child_twice on child(twice);
        create view names as select name from parent;
        create view shouted as select upper(name) as name from names;
        insert into parent values (1, concat('a,\"b\"', char(10), 'x;'), 1, 2.5),
            (2, '', 0, null), (3, null, null, 1.5);
        insert into child(parent_id, data) values (1, x'00ff'), (2, null);";

    const PARENT: &str = "select id, name, hex(name), name is null, ok, score \
                          from parent order by id;";

    fn session(name: &str, sql: &str) -> Option<Session> {
        let opts = fresh_db(name)?;
        let c = client::open(&ConnectOptions::MySql(opts)).unwrap();
        let mut s = Session::new(c, Format::Tsv, false);
        if !sql.is_empty() {
            run(&mut s, sql);
        }
        Some(s)
    }

    fn run(s: &mut Session, input: &str) -> String {
        s.handle(input)
            .into_iter()
            .map(|o| match o {
                Output::Text(t) => t,
                Output::Error(e) => panic!("{input}: {e}"),
                _ => String::new(),
            })
            .collect()
    }

    #[test]
    fn sql_dump_recreates_the_database() {
        let Some(mut from) = session("export_dump_from", SETUP) else {
            return;
        };
        let mut to = session("export_dump_to", "").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("all.sql");

        let done = run(&mut from, &format!("\\export @{}", file.display()));
        assert!(done.starts_with("Exported 2 tables and 5 rows"), "{done}");
        run(&mut to, "set foreign_key_checks = 0;");
        run(&mut to, &format!("\\import @{}", file.display()));

        for query in [
            PARENT,
            "select id, parent_id, hex(data), twice from child order by id;",
            "select * from shouted order by 1;",
            "select table_name, table_type from information_schema.tables \
             where table_schema = database() order by 1;",
            "select index_name, column_name from information_schema.statistics \
             where table_schema = database() order by 1, 2;",
        ] {
            assert_eq!(run(&mut to, query), run(&mut from, query), "{query}");
        }
        // The dump gives back the setting of the session that loaded it.
        assert!(run(&mut to, "select @@foreign_key_checks;").contains('0'));
    }

    #[test]
    fn dump_keeps_foreign_key_checks_of_the_loading_session() {
        let Some(mut from) = session("export_fk_from", SETUP) else {
            return;
        };
        let mut to = session("export_fk_to", "").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("all.sql");
        run(&mut from, &format!("\\export @{}", file.display()));

        // On: the dump switches them off for the load and back on after it.
        run(&mut to, "set foreign_key_checks = 1;");
        run(&mut to, &format!("\\import @{}", file.display()));
        assert!(run(&mut to, "select @@foreign_key_checks;").contains('1'));
    }

    #[test]
    fn data_files_round_trip() {
        let Some(mut from) = session("export_files_from", SETUP) else {
            return;
        };
        run(
            &mut from,
            "delete from child; delete from parent where id = 3;",
        );
        let dir = tempfile::tempdir().unwrap();
        let schema = "create table parent(id int primary key, name varchar(50), \
                      ok boolean, score double);";
        for ext in ["csv", "json", "parquet"] {
            let file = dir.path().join(format!("parent.{ext}"));
            run(&mut from, &format!("\\export @{}", file.display()));
            let mut to = session(&format!("export_files_to_{ext}"), schema).unwrap();
            run(&mut to, &format!("\\import @{}", file.display()));
            assert_eq!(run(&mut to, PARENT), run(&mut from, PARENT), "{ext}");
        }
    }

    #[test]
    fn star_writes_a_file_per_table() {
        let Some(mut from) = session("export_star", SETUP) else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let done = run(&mut from, &format!("\\export @{}/*.parquet", out.display()));
        assert!(done.starts_with("Exported 2 tables and 5 rows"), "{done}");
        assert!(out.join("parent.parquet").is_file());
        assert!(out.join("child.parquet").is_file());
    }

    #[test]
    fn export_reads_only() {
        let Some(mut from) = session("export_readonly", SETUP) else {
            return;
        };
        let before = run(&mut from, "select count(*) from parent;");
        let dir = tempfile::tempdir().unwrap();
        run(
            &mut from,
            &format!("\\export @{}", dir.path().join("a.sql").display()),
        );
        assert_eq!(run(&mut from, "select count(*) from parent;"), before);
        // The session's own setting is untouched.
        assert!(run(&mut from, "select @@foreign_key_checks;").contains('1'));
    }
}

#[test]
fn export_transaction_is_read_only_and_one_snapshot() {
    let Some(opts) = fresh_db("readonly") else {
        return;
    };
    let open = || client::open(&ConnectOptions::MySql(opts.clone())).unwrap();
    let (mut c, mut other) = (open(), open());
    c.execute("create table t(a int); insert into t values (1);")
        .unwrap();
    let count = |c: &mut Box<dyn Client>| {
        let r = c.execute("select count(*) from t").unwrap();
        rows(&r[0])[0][0].clone()
    };

    c.exporter().begin_read_only().unwrap();
    assert_eq!(count(&mut c), Value::Integer(1));
    let e = c.execute("insert into t values (2)").unwrap_err();
    assert!(e.to_string().to_lowercase().contains("read only"), "{e}");
    // What others commit meanwhile stays out of it.
    other.execute("insert into t values (3)").unwrap();
    assert_eq!(count(&mut c), Value::Integer(1));
    c.exporter().end_read_only();

    // Back to a normal session that sees and writes.
    assert_eq!(count(&mut c), Value::Integer(2));
    c.execute("insert into t values (4)").unwrap();

    // An open transaction is refused, and left open.
    c.execute("start transaction; insert into t values (5);")
        .unwrap();
    let e = c.exporter().begin_read_only().unwrap_err();
    assert!(e.to_string().contains("transaction is open"), "{e}");
    assert_eq!(count(&mut c), Value::Integer(4));
    c.execute("rollback").unwrap();
    assert_eq!(count(&mut c), Value::Integer(3));
}
