# dato-file

The query engine behind `dato`'s file connections: SQL over static JSON, BSON, XML,
CSV and Parquet files. One file is one table; files of different formats can be
joined.

```rust
use dato_file::{Engine, Outcome};

let mut engine = Engine::open(&["orders.csv".into(), "users.json".into()])?;
if let Outcome::Rows { schema, rows } =
    engine.run("select u.name, o.total from orders o join users u on u.id = o.user_id")?
{
    println!("{} columns, {} rows", schema.fields.len(), rows.len());
}
# Ok::<(), dato_file::types::FileError>(())
```

The engine does no terminal I/O; it is the library, and `dato` is the client.

## XML

The rows are the children of the root element when they share one name and have
attributes or child elements (`<users><user id="1"><name>Ann</name></user>…</users>`);
otherwise the root element is a single row. Attributes and child elements are the
columns. Text that reads back the same as an integer, a real or a boolean is typed
as one. Nested or repeated elements are kept as JSON text (`@name` for attributes,
`#text` for mixed text). An attribute named like a child element is called `@name`.
