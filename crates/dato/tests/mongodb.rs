//! MongoDB client tests against a real server.
//!
//! Gated on `DATO_MONGODB_URL` (e.g. `mongodb://127.0.0.1:27017`). Each test
//! works in its own `dato_test_*` database and drops it at the end. Without the
//! variable every test returns early.

use dato::client::{self, Client, ConnectOptions, MongoOptions, StatementResult, Value};

fn open(database: &str) -> Option<Box<dyn Client>> {
    let Ok(uri) = std::env::var("DATO_MONGODB_URL") else {
        eprintln!("DATO_MONGODB_URL not set; skipping MongoDB test");
        return None;
    };
    let opts = ConnectOptions::MongoDb(MongoOptions {
        uri: Some(uri),
        database: Some(database.into()),
        ..Default::default()
    });
    Some(client::open(&opts).expect("connect"))
}

fn rows(c: &mut dyn Client, stmt: &str) -> Vec<Vec<Value>> {
    match c.execute(stmt).expect(stmt).pop().unwrap() {
        StatementResult::Rows(rs) => rs.rows,
        other => panic!("not rows: {other:?}"),
    }
}

#[test]
fn insert_find_update_delete() {
    let Some(mut c) = open("dato_test_crud") else {
        return;
    };
    c.execute("db.dropDatabase()").unwrap();
    let r = c
        .execute(
            "db.people.insertMany([{_id: 1, name: 'Ann', age: 30}, {_id: 2, name: 'Bob', age: 25}, {_id: 3, name: 'Cy', age: 41}])",
        )
        .unwrap();
    assert_eq!(r, [StatementResult::Affected(3)]);
    assert_eq!(
        rows(
            &mut *c,
            "db.people.find({age: {$gt: 28}}, {name: 1, _id: 0}).sort({age: -1})"
        ),
        [[Value::Text("Cy".into())], [Value::Text("Ann".into())]]
    );
    assert_eq!(
        rows(&mut *c, "db.people.countDocuments({})"),
        [[Value::Integer(3)]]
    );
    assert_eq!(
        c.execute("db.people.updateMany({age: {$lt: 40}}, {$inc: {age: 1}})")
            .unwrap(),
        [StatementResult::Affected(2)]
    );
    assert_eq!(
        c.execute("db.people.deleteOne({_id: 3})").unwrap(),
        [StatementResult::Affected(1)]
    );
    assert_eq!(c.tables(None).unwrap(), ["people"]);
    let cols: Vec<_> = c
        .columns("people")
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(cols, ["_id", "name", "age"]);
    c.execute("db.dropDatabase()").unwrap();
}

#[test]
fn errors_keep_earlier_results() {
    let Some(mut c) = open("dato_test_errors") else {
        return;
    };
    let err = c.execute("show collections; db.t.find({a: })").unwrap_err();
    assert_eq!(err.partial().len(), 1);
    assert!(c.execute("select 1").is_err());
}

#[test]
fn use_switches_database() {
    let Some(mut c) = open("dato_test_use_a") else {
        return;
    };
    assert_eq!(c.database().as_deref(), Some("dato_test_use_a"));
    c.execute("use dato_test_use_b").unwrap();
    assert_eq!(c.database().as_deref(), Some("dato_test_use_b"));
}
