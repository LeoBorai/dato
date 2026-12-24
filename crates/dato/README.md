# dato

Database CLI for your Terminal

## Install

Prebuilt binary (Linux, macOS):

```sh
curl --proto '=https' --tlsv1.2 -sSf https://raw.githubusercontent.com/LeoBorai/dato/main/install.sh | sh
```

Set `DATO_VERSION` (e.g. `v0.1.0`) or `DATO_INSTALL_DIR` (default `~/.local/bin`) to override. Windows: download the `.zip` from the releases page.

From source:

```sh
cargo install dato
```

## Usage

```sh
dato app.db                                 # SQLite shell; creates app.db if missing
dato sqlite app.db                          # same, with the explicit subcommand
dato :memory:                               # in-memory SQLite database
dato file orders.csv users.json            # query static files with SQL (JSON, BSON, XML, CSV, Parquet)
dato mysql -h db.local -u app -p db shop    # MySQL shell; asks for the password
dato psql -h db.local -U app -W db shop     # PostgreSQL shell; asks for the password
dato                                        # shell without a connection; use \connect
dato app.db -e "select * from users;"       # run SQL and exit
echo "select 1 as n;" | dato :memory:       # run SQL from stdin
dato app.db -T csv -e "select * from t;"    # choose the output format (--format)
```

When output is piped, the default format is `tsv`; on a terminal it is `ascii`.
In batch mode the first failing statement stops the run with exit status 1.
`-e` and piped input need a database target.

### Safeguards

A saved connection can have a safeguard level, chosen in the connect wizard
("Safeguard level"), that applies before `UPDATE` and `DELETE` statements are sent:

| Level | Behavior |
|---|---|
| `none` | Send right away (default) |
| `1` | Ask for confirmation |
| `2` | Ask for the connection password; with any other authentication (Vault, no password, SQLite) the query is blocked |

Connections made from command-line arguments or `\connect <server> <args>` have no
safeguard. Safeguards help against mistakes, not against attackers: they read the
statement text only, so writes made by functions or procedures are not detected,
and `DROP` and `TRUNCATE` are not covered. Use database permissions to forbid writes.

### Servers

| Server | Arguments |
|---|---|
| `sqlite` | `[FILE]`: database file, or `:memory:` (default) |
| `file` | `PATH...`: JSON, BSON, XML, CSV or Parquet files, or directories of them; each file is a table named after it. Read-only; `CREATE TABLE ... AS` keeps results in memory |
| `mysql` | `-h/--host` (default `localhost`), `-P/--port` (default `3306`), `-u/--user` `-p/--password` (prompt, no echo), `-S/--socket`; the database is an optional trailing `DB` argument |
| `psql` | `-h/--host` (default `localhost`, or a socket directory), `-p/--port` (default `5432`), `-U/--username` `-W/--password` (prompt, no echo), `--sslmode`, `--sslrootcert`; the database is `-d/--dbname` (default: the user name) |
| `mongodb` | `-h/--host` (default `localhost`), `-P/--port` (default `27017`), `-u/--user` `-p/--password` (prompt, no echo), `--auth-source`; the trailing `TARGET` is a `mongodb://` or `mongodb+srv://` connection string, or the database to start in (default `test`) |

Each server has its own arguments, so a letter can mean different things: `-P` is the
MySQL port, `-p` the PostgreSQL one. Login arguments follow the `mysql` and `psql`
clients. Use `dato <server> --help` for help: `-h` is the host.

### MongoDB

MongoDB has no SQL, so statements are written as in `mongosh`; collections are the tables:

```
show dbs                                   -- or: show databases
show collections
use shop
db.orders.find({status: 'open', total: {$gt: 100}}, {total: 1}).sort({total: -1}).limit(10)
db.orders.aggregate([{$group: {_id: '$status', n: {$sum: 1}}}])
db.orders.insertOne({status: 'open', at: ISODate('2024-05-01T00:00:00Z')})
db.orders.updateMany({status: 'open'}, {$set: {status: 'closed'}})
```

Supported on a collection: `find`, `findOne` (with `.sort()`, `.limit()`, `.skip()`), `aggregate`,
`countDocuments`, `estimatedDocumentCount`, `distinct`, `insertOne`, `insertMany`, `updateOne`,
`updateMany`, `replaceOne`, `deleteOne`, `deleteMany`, `getIndexes` and `drop`. On `db`:
`runCommand`, `createCollection`, `getCollectionNames`, `stats` and `dropDatabase`.
Arguments are relaxed JSON (unquoted keys, single quotes, `/regex/i`) with `ObjectId`, `ISODate`,
`NumberLong`, `NumberInt`, `NumberDecimal` and `UUID`; Extended JSON works too.

Each top-level field of the documents is a column; nested documents and arrays show as JSON.
`\d` lists a collection's fields from a sample of 100 documents. `\export`, `\import` and the
safeguard levels are not supported (the safeguard reads SQL). Ctrl-C stops a statement between
two documents of its result, not a command already running on the server.

### PostgreSQL and TLS

`--sslmode` takes the same values as libpq, default `prefer`:

| Mode | Behavior |
|---|---|
| `disable` | Never use TLS |
| `prefer` | Use TLS when the server offers it, else connect unencrypted |
| `require` | Require TLS; the certificate is not checked |
| `verify-full` | Require TLS with a certificate that chains to a trusted root and matches the host name |

`verify-full` trusts the system roots, or the PEM file given as `--sslrootcert`.
`prefer` can be downgraded by someone on the network path; use `require` or
`verify-full` when that matters.

Compared with `psql`: only the shell commands below, not psql's full set of backslash
meta-commands, and no `PGPASSWORD`, `.pgpass` or connection strings.
A PostgreSQL connection is bound to one database: switch with `\connect psql -U app db other`.
`.schema` rebuilds `CREATE TABLE` from the catalog (columns, defaults, constraints); it
is not `pg_dump`.

### Connecting from the shell

`\connect` opens a wizard: pick a server with the arrow keys, then fill in its fields
(the password is masked). A connection can carry an environment tag, shown next to it on
the welcome screen: `local` (gray), `testing` (cyan), `development` (blue), `staging` (green)
or `production` (red). To edit a saved
connection, select it on the welcome screen and press `e`; an empty password keeps the saved one. Press `d` to remove a saved connection (after a confirmation: `y` removes it, any other key keeps it). `\connect <server> <args>` connects directly with the same
arguments as the CLI, e.g. `\connect mysql -u root -p db shop`, `\connect psql -U app -W db shop`
or `\connect sqlite other.db`.
A successful connect replaces the current connection; a failed one keeps it.

### Migrating from 0.0.1

- `-f FORMAT` is now `-T FORMAT` / `--format FORMAT`.
- `dato` with no target starts disconnected instead of opening an in-memory database;
  use `dato :memory:` for the old behavior.
- URL targets are not accepted: use `dato mysql -h HOST -u USER -p NAME` or
  `dato psql -h HOST -U USER -W -d NAME` instead of `mysql://` and `postgres://` URLs.

## Shell commands

| Command | Description |
|---|---|
| `.tables [prefix]`, `\dt` | List tables and views |
| `.views [prefix]`, `\dv` | List views |
| `.schema [table]` | Show `CREATE` statements |
| `.indexes [table]`, `\di` | List indexes |
| `.databases`, `\l` | List databases (SQLite: attached; MySQL: schemas; PostgreSQL: databases) |
| `\d [table]`, `describe` | Describe a table's columns |
| `\structure` | Show every table and view with columns, nullability, checks, defaults and foreign keys |
| `\load @file` | File connections only (hidden elsewhere); `@` completes to absolute paths. Add a CSV, JSON, BSON, XML or Parquet file (or a directory of them) as a table. Kept in the saved connection, so the next connect loads it again and lists the files in the console |
| `\import @file [table]` | Import a CSV, JSON, Parquet or SQL dump file |
| `\export @file [table]` | Export to a CSV, JSON, Parquet or SQL dump file |
| `\T [format]` | Show or set the output format |
| `\settings [row_limit [value]]` | Show or change a setting |
| `\connect [server [args]]` | Connect to a database; without arguments, choose interactively |
| `\disconnect` | Close the current connection |
| `\reconnect` | Reopen the last connection |
| `<sql>\G` | Run a query in vertical format |
| `help`, `\?` | List commands |
| `quit`, `exit`, `\q` | Leave the shell |

### Importing files

Type `\import @` and pick a file from the suggestions; the extension selects the format.

```
\import @data/users.csv            # into table users
\import @orders.json sales         # into table sales
\import @backup.sql                # run an SQL dump
\import @"my files/users.csv"      # quote paths with spaces
```

- **CSV**: the first line names the columns. An empty field is `NULL`; `""` is an empty string.
- **JSON**: an array of objects. Keys become columns; nested values are stored as JSON text.
- **Parquet**: column types follow the file's schema; nested values are stored as JSON text.
  Legacy `INT96` timestamps keep milliseconds only. PostgreSQL and MySQL round nanoseconds.
- CSV, JSON and Parquet create the table when it is missing (`BIGINT`, `DOUBLE PRECISION`, `BOOLEAN` or
  `TEXT` columns, plus date, time, decimal and binary types for Parquet) and append to it otherwise. Either every row is imported or none.
- **SQL dump**: statements run in order and stop at the first error; those already run stay
  applied. `COPY ... FROM stdin` (use `pg_dump --inserts`) and MySQL `DELIMITER` are not
  supported. Session settings made by the dump stay in effect until `\reconnect`.

The interactive shell shows a progress bar (rows, or statements for a dump).
Text files must be UTF-8. Every file is read into memory. Do not import while a transaction is open:
MySQL and PostgreSQL would commit it.

### Exporting files

`\export` writes files that `\import` reads; the extension selects the format.

```
\export @backup.sql                # dump every table and view
\export @users.sql users           # dump one table
\export @users.csv                 # table users, named by the file
\export @all.json sales            # table sales
\export @backup/*.parquet          # one file per table, into backup/
```

- Existing files are never overwritten. New files are readable by you only.
- **SQL dump**: tables, rows, indexes and views (SQLite also triggers). It loads into an
  empty database of the same server type. MySQL triggers and routines, SQLite virtual
  tables and PostgreSQL custom types are not exported; the result message names them.
  PostgreSQL covers the tables on the search path, not extensions or other objects.
  It is not a replacement for `pg_dump` or `mysqldump`.
- **CSV** and **JSON** cannot hold binary data. CSV cannot hold a `NULL` in a one-column
  table, and JSON cannot hold an empty table.
- CSV, JSON and Parquet keep rows, not the schema. To keep column types, import into a
  table that already exists, or use an SQL dump.
- Export reads through one read-only transaction: it cannot write to the database, and
  every table comes from the same snapshot. It refuses to start while a transaction is
  open. Each table is read into memory.

## Output formats

`ascii`, `psql`, `markdown`, `csv`, `tsv`, `json`, `vertical`.

`json` is pretty-printed, and syntax highlighted when colors are on. Type `\T ` to pick a format from the suggestions.

## Key bindings

The shell has three numbered panels: **[1]** the editor, for SQL, **[2]** the results and
**[3]** the console, for the commands that start with `\` (`\d`, `\T csv`, `\connect`...; `help`
and `quit` work too). Ctrl+1, Ctrl+2 and Ctrl+3 focus them from anywhere (plain `1`, `2`, `3` from the
results), and clicking a panel does too. The top row is split evenly between the editor and the
console; the one with the focus takes 70% of it and the other 30%.

Suggestions follow the panel: the editor completes SQL (keywords, schemas, tables, columns) and the
console completes commands and their arguments (formats, files, databases).

| Key (editor) | Action |
|---|---|
| Enter | New line, keeping the indentation (accepts a suggestion when the list is open) |
| Alt+Enter, F5, Ctrl+Enter | Run the statement (Ctrl+Enter needs a terminal with the kitty keyboard protocol) |
| Ctrl+Up / Ctrl+Down (⌥+↑ / ⌥+↓ on macOS, where Ctrl+arrows belong to Mission Control) | Earlier / later statements from the history (Up/Down in the console) |
| Tab | Complete keywords, schemas, tables, columns and commands |
| Ctrl+Z / Ctrl+Y | Undo / redo |
| Shift+arrows, Shift+Home/End, Ctrl+Shift+←/→ (word), Alt+A (all), drag with the mouse | Select text. Alt+Enter / F5 then runs only the selection; typing or Backspace replaces or removes it; Esc drops it |
| Ctrl-J | New line (same as Enter) |
| Ctrl-O, or end the input with `\e` | Edit in `$VISUAL` / `$EDITOR` (default `vi`) |
| F2, Ctrl-F | Panel 1 full screen, and back |
| Ctrl-C | Cancel a running query; otherwise ask to close and disconnect (Enter), press again to force quit |
| Ctrl-D | Delete the current line (Ctrl+Z undoes it) |
| Ctrl-X | Delete the whole text (Ctrl+Z undoes it) |
| PageUp / PageDown | Scroll the results (the console, when it has the focus) |
| Esc | Focus the results |

The console lists the commands run in this session and every statement sent to the server, exactly as sent: with the row limit, the page offset and the row-count query dato adds, which can differ from what you typed. It also prints the output of the commands (`\d`, `\T`, `help`...) under them; the results panel shows only what statements return. Entries read `YYYY-MM-DD HH:MM │ text`, the newest next to the input line; PageUp/PageDown scroll
them. Enter runs the line, or writes the highlighted suggestion when the list is open and the typed
word is not complete yet. Up/Down browse earlier commands, Tab completes, and a
backslash is added for you when you start typing. Commands are kept in `~/.dato/history` along with the
editor's statements, each panel browsing only its own.

The interactive shell is a full-screen app with three panels: the editor and the console on top (30% of
the height) and the result of the statement on the bottom (70%). Running a statement focuses the results, which then take 80%; `1`, `Esc`, `i` or `q` bring the editor back to 30%. The query stays in
its panel after it runs, so you can edit it and run it again; Ctrl-X clears it. F2 (or
Ctrl-F) turns the query panel into a full-screen modal, and running a statement closes it.
Tables scroll sideways when wider than the panel, and `w` wraps them to its width. They are compact (no frame around them and no lines between rows) and
the header stays in place while the rows scroll. Column types are printed under the names in muted italics. With the results focused and the
default table format, the arrows (or `h`/`j`/`k`/`l`) move a highlighted cell (clicking a row selects it; the mouse is not
tracked otherwise, and the wheel does nothing). Enter opens the cell in a modal: a JSON document shows
pretty-printed, and Tab switches to the raw text; `/` finds text (`n` / `N` for the next and previous
match), `y` copies the cell, Esc closes. In the table, `y` copies the selected cell and `Y` the selected row as JSON.
Ctrl+y (or Alt+y) asks for a format (CSV, JSON or SQL `INSERT`s) and copies every row,
through the terminal's clipboard support (OSC 52) and the system clipboard tool when one is
installed. `f` filters the table behind the result by the selected cell: a modal shows the
`SELECT <same fields> FROM <same table> WHERE <column> = <value>` about to run, with the value
(the cell's, as a SQL literal) as text to edit; the arrows switch between Yes and No, Enter confirms
and Esc cancels. `F` runs the same statement at once, with the cell's value. It works on results of a
single-table `SELECT … FROM table` (any `WHERE`, `ORDER BY` or `LIMIT` of the original is replaced);
a NULL compares with `IS NULL`, and binary values cannot be filtered by. Ctrl+Left / Ctrl+Right (⌥+← / ⌥+→ on macOS, like the history keys) turn the pages of a limited result; one request runs at a time,
and keys typed while a page loads are dropped. With the results focused (Esc), arrows or
`h`/`j`/`k`/`l` scroll, `g`/`G` jump to the top or bottom, `w` switches wrapping off and
on, and `[` / `]` show the previous or next result. `\last [n]` shows the n-th newest
table. Suggestions open next to the cursor. Both panels
are laid out again when the terminal is resized.

### Refresh

`\refresh <interval>` (`1s`, `30s`, `5m`, `2h`; at least `1s`) reruns the last statement
at that interval, replacing its result. On MongoDB, only a `find` or `findOne` (with `sort`, `limit`, `skip`, `projection`) is accepted. Elsewhere only a single plain `SELECT` is accepted: no
`UPDATE`, `DELETE`, `INTO` or `FOR` clause, no second statement. The interval is counted from
the end of each run. A warning shows when a run takes over half of the interval, or longer than
it. Each run happens in a read-only transaction, so the server refuses writes. The refresh only starts when you type `\refresh`, repeats a statement you typed (not one the shell built), and stops on its own when the `SELECT` fails or the connection changes or closes.
`\refresh_stop` stops it. Interactive shell only.

### Row limit

In the interactive shell, a `SELECT` (or read-only `WITH`) query without a `LIMIT`
is read one page at a time: dato appends `LIMIT 200` and counts the total rows with
a second `COUNT(*)` query. The status line shows `showing 200 out of 123,456 rows`,
and Ctrl+Right / Ctrl+Left (⌥+→ / ⌥+← on macOS; results focused) move to the next or previous page. Each
page runs the query again; add an `ORDER BY` to keep pages stable.

Queries with their own `LIMIT`, `OFFSET`, `FETCH`, `FOR ...` or `INTO` are sent
unchanged, and so is everything run with `-e` or piped input.

Set the page size with `\settings row_limit 100` or in `~/.dato/settings.toml`;
`0` disables the limit:

```toml
row_limit = 200
```

Application data lives in `~/.dato` (created with mode `0700` on Unix):

| File | Contents |
|---|---|
| `~/.dato/settings.toml` | Settings: `colors`, `row_limit` |
| `~/.dato/history` | Shell history (last 1000 entries) |
| `~/.dato/edit.sql`, `~/.dato/edit-*.sql` | Buffers for the external editor (Ctrl-O, `\e`) |

History from the previous location (`<data dir>/dato/history`) is copied to
`~/.dato/history` on first start; the old file is left in place.

## Development

```sh
cargo install cargo-nextest --locked
just test
```

The MySQL integration tests (`tests/mysql.rs`) run only when `DATO_MYSQL_URL` is set.
The user must be able to create and drop databases (each test uses its own `dato_test_*`):

```sh
docker run -d --name dato-mysql -e MYSQL_ROOT_PASSWORD=dato -p 3306:3306 mysql:8.4
DATO_MYSQL_URL=mysql://root:dato@127.0.0.1:3306 cargo nextest run --test mysql
```

The MongoDB integration tests (`tests/mongodb.rs`) run only when `DATO_MONGODB_URL` is set;
each test uses its own `dato_test_*` database:

```sh
docker run -d --name dato-mongo -p 27017:27017 mongo:8
DATO_MONGODB_URL=mongodb://127.0.0.1:27017 cargo nextest run --test mongodb
```

The PostgreSQL integration tests (`tests/psql.rs`) run only when `DATO_PSQL_URL` is set,
with the same rule about creating and dropping databases:

```sh
docker run -d --name dato-pg -e POSTGRES_PASSWORD=dato -p 5432:5432 postgres:17
DATO_PSQL_URL=postgres://postgres:dato@127.0.0.1:5432 cargo nextest run --test psql
```

Against a server with TLS, also set `DATO_PSQL_CA` to the CA certificate file that signed the
server certificate (an end-entity certificate, not a self-signed CA); see the `psql` job in
`.github/workflows/ci.yml` for how CI generates one.

## License

MIT OR Apache-2.0
