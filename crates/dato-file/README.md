# dato-file

The query engine behind `dato`'s file connections: SQL over static JSON, BSON,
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
