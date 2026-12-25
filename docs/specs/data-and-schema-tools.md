# Data and schema tools

These are the tools that work on whole databases rather than on a single result: backing up and restoring with the database's own command-line programs, moving rows between any two Endpoints, generating test data, comparing two schemas and producing a migration script, drawing an ER diagram, and reading a statement's Explain plan. Every tool runs as an Operation or a Job away from the UI thread, reports progress while it runs, and can be stopped.

## Concepts

- A **Data transfer** moves rows between two Endpoints through sqlr's own drivers. Import and Export are presets of the same engine.
- An **Endpoint** is one side of a Data transfer. As a source it is a table, a query, a delimited or JSON file, a workbook sheet, a Parquet file, a document collection, a set of key-value keys, or the Test-data generator. As a target it is an existing table, a new table created from generated DDL, a file, a workbook sheet, a Parquet file, or a document collection.
- A **Column mapping** pairs each source column with a target column or skips it, and carries an optional Transform and an optional target type.
- A **Transform** rewrites a value on the way through: trim whitespace, upper case, lower case, blank text to NULL, or a constant text for every row.
- A **Conversion** adapts a value to the type of its target column: integer, decimal number, boolean, binary, date and time, or text.
- A **Batch** is the set of rows written between two commits.
- A **Rejected row** is a row that a conversion or the target refused. Its position, reason and source values are recorded.
- A **Dump** writes a database to a file with the database's native dump program. A **Restore** reads such a file back with the native program.
- The **Archive info** is what sqlr detected in a file to restore: its kind (SQL script, PostgreSQL custom, tar or directory archive, SQLite database file), whether it is gzip-compressed, its size, and for a plain PostgreSQL script the dump program's version and the database the script creates, if any.
- The **Restore filter** is the line filter a script passes through on its way to the client program: it can leave out ownership statements, privilege statements and MySQL definers.
- A **Tool diagnosis** is sqlr's reading of a failed Dump or Restore: the error that stopped the tool, an optional hint, and an optional Retry fix that changes one option and starts again.
- A **Schema snapshot** is the object list of one schema, with each object's definition and dependencies.
- A **Diff** classifies each object as added, removed or changed between two snapshots, with the changed pieces of a definition.
- A **Migration script** is SQL generated from a Diff that transforms the target schema into the source schema.
- An **ER diagram** is a drawing of the tables of one schema and their foreign keys.
- An **Explain plan** is the tree of operators a database used or would use for one statement. An **operator** has a role (scan, join, sort, aggregate, other), a cost, a row estimate, an actual row count, a time, and child operators.
- The **hot path** is the chain of operators that carries most of the work, measured by self time when the plan was analyzed and by cost otherwise.
- The **Test-data generator** fills a table with generated rows through a Data transfer.

## Behaviour

### Where the tools start

The Tools menu and the Palette hold every tool: Data transfer, Compare, Export result, and Import data, Generate data, ER diagram, Dump and Restore. Compare starts from the selected schema or Connection. The last five act on the Explorer's selection, as the Explorer's context menus do (with nothing selected, ER diagram, Dump and Restore act on the Connection of the tab in front, when it has a single database or schema to act on): Import and Generate on the selected table, the others on the database or schema the selection is in, or on the Connection's own database when the Connection itself is selected. When the selection does not fit, the menu entry is disabled with what to select as its hint; the Palette shows the target or that hint beside the command, and the macOS menu answers with a Toast.

### Dump

A Dump starts from the database node in the Explorer, or from SQLite's `main` schema, when the Driver declares native dump support. The dialog shows the native program it will use and the formats that program supports:

- PostgreSQL: plain SQL, custom archive, directory, tar.
- MySQL and MariaDB: a SQL script. `mysqldump` always gets `--no-tablespaces`, and `--column-statistics=0` and `--set-gtid-purged=OFF` when the program knows them, so a recent `mysqldump` works against MariaDB, MySQL 5.7 and managed servers, and its script restores on another server. On a MariaDB server the programs are MariaDB's own, `mariadb-dump` and `mariadb`, and MySQL's when those are not installed; a MySQL server prefers MySQL's. MariaDB's programs get their own TLS options, because they do not know `--ssl-mode`. Without Clean the script gets `--skip-add-drop-table` (the program would otherwise write a `DROP TABLE` before each table), and without triggers `--skip-triggers`.
- SQLite: a SQL script written by its dump command, or a binary copy of the database file taken through its online backup interface.
- MongoDB, through the MongoDB Database Tools: one archive file written by `mongodump --archive`, gzip-compressed by default, or a directory of BSON files written by `mongodump --out`, optionally gzip-compressed. Either holds the chosen database only.

The user picks the output. A suggested name combines the database and the date, and the extension follows the format: `sql` for a plain script, `dump` for a custom archive, `tar`, `dir` for a directory, `db` for a SQLite binary copy, `archive` for a MongoDB archive (`archive.gz` compressed). Choosing another format changes that extension in the chosen path too. A directory dump writes into a directory that is new or empty.

The options are:

- Schema only or data only, never both.
- Clean, which drops each object before creating it again, with an optional if-exists qualifier.
- Create, which includes the statements that create the database.
- Parallel jobs, from 1 to 64, for a PostgreSQL directory dump.
- Compression from 0 to 9 for PostgreSQL custom and directory archives.
- Encoding for the resulting script.
- No owner and no privileges, which leave ownership and grants out.
- For MySQL, stored routines, events and triggers included by default, and a single-transaction snapshot of InnoDB tables on by default.
- For MongoDB, compress with gzip, on by default.
- Extra arguments appended to the command line, split on whitespace with quotes honoured.
- An executable path that overrides tool discovery.

A clean dump asks for confirmation first, because the resulting script drops every object it recreates. A dump to a file that already exists stops before it writes anything and asks whether to replace it, unless the path comes from the save dialog, where the system has just asked.

The dump runs as one Job. A SQLite binary copy also reports pages copied out of the total. The tool's standard output and standard error stream into the Job log, which keeps the last 5,000 lines. The dialog shows the log as read-only text the user can select, with a Copy log action for the whole of it. The log starts with the full command line, with the password left out. Progress shows a bar with a percentage when the Job knows its total, bytes written when the tool reports them, and log lines otherwise.

Output is first written to a hidden partial file next to the destination and renamed only when the tool succeeds. A failure or a cancel deletes the partial file, so the destination never holds a truncated dump. Cancel terminates the tool's whole process group, so no child of the dump program keeps running.

The tool is searched on `PATH` and in the usual install locations: Homebrew and `/usr/local/bin` on macOS, Homebrew's versioned `postgresql@N` and `libpq` kegs, every Postgres.app version, the versioned PostgreSQL folders of Linux distributions (`/usr/lib/postgresql/N`, `/usr/pgsql-N`), `/usr/bin`, `/bin`, and the Windows program folders. For PostgreSQL every candidate answers `--version` once (cached by path and modification time) and the newest is used, because a newer client handles older servers and archives while an older one refuses newer ones; equal versions keep the search order. MySQL and SQLite programs keep the search order, with versioned folders sorted by number. The log names the program and the version it uses. When none is found the Job fails with an install hint: the PostgreSQL client through Homebrew with `libpq` or Postgres.app, through the system package manager on Linux, the MySQL or MariaDB client through Homebrew or the package manager, or the SQLite program that ships with the system. The per-Connection executable, when set, is used as it is.

Every native program runs with `LC_MESSAGES=C`; an inherited `LC_ALL` is removed and kept as `LC_CTYPE`. The client's own messages are then in English and can be recognised, while its character encoding stays the user's.

### Credentials and the command line

Passwords reach the native tools without appearing on the command line, in the log, or in the display of the command:

- PostgreSQL tools receive the password in their environment. With an SSH tunnel, the tool's host stays the name the user gave, which TLS verifies, and the tunnel's numeric address goes into the connection string as `hostaddr` next to the quoted database name, so the tool dials through the tunnel. The PostgreSQL programs have no host-address option, so it never appears as one.
- MySQL tools receive a temporary defaults file with owner-only permissions, deleted when the Job ends. Values inside it are escaped.
- MongoDB tools receive a temporary YAML configuration file with owner-only permissions, deleted when the Job ends, holding the connection string and the password. The connection string carries host, port, user, authentication database, replica set, direct connection and TLS options, percent-encoded, and never the password; the command line names only the file.
- SQLite needs no credentials.

The command display omits the password, and the environment and file contents never enter the log.

### Restore

A Restore starts from the same database nodes, on a Driver that declares native dump support. The dialog opens with the keyboard in the file field. The file's content, not its name, determines the path. The engine reads its start: `PGDMP` is a PostgreSQL custom archive, `ustar` at offset 257 a tar archive, `SQLite format 3` a SQLite database file, a directory holding `toc.dat` a PostgreSQL directory archive, and anything else a SQL script. A gzip header marks the file as compressed, and the kind is read again from the decompressed start. When the user picks a file, the dialog asks the engine for its Archive info and shows "Detected: …" with the options that apply; until the answer arrives it goes by the extension. The restore itself detects the kind again when it starts.

- A PostgreSQL plain SQL script runs through the client program; a custom archive, tar or directory runs through the restore program. A SQL script for MySQL runs through the MySQL client.
- A SQLite SQL script runs through the SQLite program with bail-on-error on the database as it is, with no confirmation. A SQLite binary copy replaces the database file through the online backup interface, after a confirmation.
- A MongoDB archive starts with mongodump's archive magic number, possibly inside a whole-file gzip; it always reaches `mongorestore --archive` through standard input, decompressed on the way, which gives the Job a percentage. A MongoDB directory holds `.bson` or `.bson.gz` files, directly or in one level of database folders, and is passed as it is, with `--gzip` when its files are compressed. Every collection is restored into the target database, whatever database it was dumped from: namespaces are renamed with `$db$.$coll$` patterns, or with the target database name for a directory of one database's files. A backup of several databases therefore lands entirely in the target.
- A plain PostgreSQL script, a MySQL script and every compressed file reach the program through its standard input: the engine reads the file, decompresses gzip on the fly, passes it through the Restore filter and counts the bytes read against the file's size, which gives the Job a percentage. A compressed custom or tar archive goes to the restore program the same way, so it cannot use parallel jobs.
- The client program runs a plain PostgreSQL script quietly and echoes each failing statement with its SQLSTATE, so the log holds notices and errors rather than one line per statement.
- Before an uncompressed archive is restored, the engine lists it and takes its number of entries as the Job's total; each item the restore program starts counts as one done.

The Restore filter works on the layout the dump programs write, where the statements it removes are single lines, and never touches the data rows of a `COPY … FROM stdin` block:

- PostgreSQL Leave out owners drops `ALTER … OWNER TO …;` and `SET SESSION AUTHORIZATION …;` lines. For an archive the restore program's own no-owner option does the same.
- PostgreSQL Leave out privileges drops `GRANT`, `REVOKE` and `ALTER DEFAULT PRIVILEGES` lines. For an archive the restore program's own option does the same.
- MySQL Leave out definers removes `DEFINER=user@host` clauses outside `INSERT` lines, so views, triggers and routines belong to the restoring user.

A line of that shape inside a function body is removed too; that is a known limit.

When a plain PostgreSQL script creates a database other than the target, the dialog warns that the script connects to that database and restores into it.

The options are clean, if exists, create, schema only or data only, no owner, no privileges, exit on error on by default, single transaction on by default, parallel jobs from 1 to 64, extra arguments, and the executable path. A create-database restore never uses a single transaction or parallel jobs, because those cannot create a database. A plain PostgreSQL script gets single transaction, on-error-stop, leave out owners, leave out privileges, and recreate the database, off by default. A MySQL script gets leave out definers. A MongoDB restore offers drop each collection before restoring it (the clean option), stop at the first error on by default, leave out indexes, and parallel collections from 1 to 64.

A plain script takes its drops from the file itself, so a script dumped without clean fails on the first object the target already holds. Recreate the database covers that case: before the script runs, the client program connects to the `postgres` database, reads the target's owner, drops the target with `FORCE`, which closes every session on it including sqlr's own, and creates it again empty for the same owner. The database name reaches that step as a client variable the client quotes itself, never as text of the script. A failed recreate stops the Job before the script runs. The new database takes the server's default encoding and locale. It needs PostgreSQL 13 or later and the right to drop and create the database.

A restore that replaces a SQLite database file warns that the current contents are replaced, and a clean archive restore or a recreating plain restore asks for confirmation; an option hidden for the chosen file never asks. Cancelling stops the tool but leaves whatever it already wrote to the target database, and the dialog says so: "Stopped: what was already restored stays in shop", or "nothing was restored" when the restore ran in a single transaction. The Explorer is read again after a restore however it ended. The Sessions sqlr holds on a recreated database were closed by the server and reconnect on their next statement.

### Failures

A failed Dump or Restore ends with a Tool diagnosis instead of an exit code. Its message is the error line that stopped the tool. The diagnosis relies on SQLSTATE codes, the failing statement and MySQL's numeric error codes, because server messages follow the server's language:

| Failure | Shown | Retry |
|---|---|---|
| Objects already exist | the error | Recreate the database first (plain script), or drop existing objects first with IF EXISTS (archive) |
| Objects already exist, on MySQL and MariaDB | a hint: an empty database, or a backup written with DROP statements | — |
| Objects already exist, on SQLite | a hint: a new database file, or a copy of the database file, which replaces everything | — |
| A role does not exist, on an ownership or privilege statement | the error | Leave out owners and privileges |
| An extension needs a superuser or its owner | a hint naming the extension | Continue past errors, with on-error-stop and single transaction off |
| The client is older than the server, or than the archive or script | a hint naming the client version needed and the executable option | — |
| A MySQL definer the user cannot set | the error | Leave out definers |
| MySQL's `PROCESS` privilege | a hint explaining the privilege | — |
| Password authentication, including MongoDB's `AuthenticationFailed` | a hint that the tool uses the Connection's saved password | — |
| MongoDB duplicate keys (`E11000`) | the error | Drop existing collections first |
| MongoDB cannot reach the server | a hint to check the host, the replica set and the SSH tunnel | — |
| No program found | the install hint | — |
| MySQL's program cannot log in because it lacks the server's authentication plugin (error 2059), as MySQL 9 programs on MariaDB | use the server's own client tools, with how to install them | — |
| A script written by MariaDB's client given to MySQL's | restore it with MariaDB's client, or delete the first line | — |

Any other failure shows its last error line. A Retry applies the fix to the options and starts the Job again; a destructive fix still asks for confirmation.

### Data transfer

A Data transfer reads a source Endpoint chunk by chunk and writes the target in batches. It never holds the whole data set in memory.

```mermaid
flowchart LR
  S[Source Endpoint] --> P[Probe: columns, types, row count]
  P --> M[Column mapping, transforms, conversions]
  M --> D[Target: existing table, new table, file, collection]
  D --> R[Summary: read, written, rejected]
```

#### Sources

- A table or view, read through the Driver.
- A query, which must be a read statement. A query source that is not read-only is refused before any row moves.
- A delimited file in CSV or TSV, with or without a header row.
- A JSON file holding an array of objects, or a JSON Lines file holding one object per line.
- A workbook sheet, with an optional sheet name and a header row.
- A Parquet file.
- A document collection.
- A set of key-value keys, selected by database and pattern.
- The Test-data generator.

A UTF-8 byte-order mark is accepted even when the input arrives in separate buffers. For CSV and TSV, blank lines before a header are preamble. Without a header, leading blank lines are rows only when the data has one column; a file consisting entirely of blank lines is one column of blank fields. Every delimited row has the discovered column count, with short records padded by NULLs.

In a JSON or JSON Lines file, a string that goes to a JSON column is stored as a JSON string; a string that holds a whole object or array is stored as that document, since other tools export JSON columns so. A file with no data is refused with "The file is empty". A refused row is named by its line in a delimited or JSON Lines file, and by its place in a JSON array.

A source on a file, a collection or the generator is probed to discover its columns and types, with up to 100 rows for a preview. A connection-backed source is probed from the live connection. The wizard probes automatically shortly after the source and its connection are complete, and offers a Load preview action otherwise. A source that cannot be read keeps its error in the step and the wizard waits there; Load preview tries again. A source read that fails because the server closed the connection while idle is re-run once on a new connection, as an editor read is; the preview then loads without another click.

When the Connection lists databases above its schemas (PostgreSQL with **Show all databases**), the table and query source and the table target offer a **Database** picker beside Schema, defaulting to the connection's own database. Choosing another database reads its schemas and tables through that database's own connection. MySQL-like Drivers list databases as schemas, so the Schema field names them and there is no separate picker.

#### Targets

- An existing table.
- A new table, whose DDL is generated from the source columns and can be edited before running.
- A delimited, JSON, JSON Lines or SQL INSERT file.
- A workbook sheet.
- A Parquet file.
- A document collection.

A transfer whose table or query source sits on the same Connection as its target reads every row into temporary storage first and then writes: one connection cannot read a statement and write at the same time, and a query that reads the target sees it as it was. The wizard refuses the source table itself as the target, and a new table's name that is taken. Opened for a table with only one Connection saved, it proposes a new table named after the source with `_copy` (`_COPY` for a name in capitals). Its steps share one height, so Next stays in place. The wizard and Compare list the Connections to relational databases only. A document collection is moved with Export and Import instead (the engine also runs a transfer between two collections).

#### Column mapping

The mapping step lists every source column with a chosen target column of the same name, matched without regard to case. Columns with no match start skipped. A target column takes at most one source column: a repeated source header leaves the later source column skipped. The user can map any source column to any target column, skip a column, apply a Transform (trim, upper, lower, blank to NULL, constant), and set an explicit target type for the conversion. A target column that receives no source column is left to its default or nullability rules.

When the target is an existing table, the target columns and their types come from the table itself. When the target is a new table, the target types come from the type mapping below and every generated column is nullable.

#### New tables and type mapping

A table source gives its declared types, with their length and precision. A query gives the types of its result, which on SQL Server and MySQL have no length: those become the unbounded text, binary or decimal-as-text type, never the server's default of one character or no decimals. A Parquet file gives the types it declares; lists and structures are text, and a file with an interval column is refused, because it cannot be read. The columns of the other files are text.

A Driver without object editing (DuckDB) gets a plain `CREATE TABLE`: the columns with their types.

For a new table, the source column types are mapped to the target Driver's own types, with these losses reported as warnings next to the generated DDL:

- PostgreSQL to MySQL: a time-zone timestamp becomes `datetime(6)` with its values stored as UTC and the zone dropped; an interval becomes `varchar(64)`; an enum becomes `varchar(255)`; an array becomes `json`.
- From ClickHouse: a `DateTime` with a zone other than UTC becomes a timestamp without one, its values on that zone's clock.
- MySQL unsigned integers widen to the next signed type that holds their range, and an unsigned 64-bit integer becomes `decimal(20,0)`.
- To SQLite: integers become `integer`, small and double floats become `real`, booleans become `boolean`, bytes become `blob`, and a decimal with more than 15 digits stays `text` so its value remains exact.
- SQL Server uses its integer widths, Unicode strings, binary, date, time and timestamp types. Oracle uses numbers, character types, CLOBs and BLOBs; its sized strings count characters (`varchar2(40 char)`), as the other databases' do. DuckDB, ClickHouse, Snowflake, SAP HANA and the generic JDBC target each use their own type mappings.
- A sized Unicode string over 4000 units on SQL Server becomes `nvarchar(max)`. Oracle character strings over 4000 units, or fixed strings over 2000, become CLOBs, as do those without a length (no warning: nothing is lost); HANA strings over 5000 units become NCLOBs. Each widening reports a warning.
- Decimals beyond a destination's precision or scale limits become text with a warning, preserving the source digits. The precision limits are 38 for SQL Server, Oracle, DuckDB, Snowflake and HANA, and 76 for ClickHouse. An unconstrained source decimal also becomes text on those targets.
- A source type the mapping does not recognize becomes text, with a warning naming the original type. A destination without a mapping keeps the source type and reports that it needs review.
- Between two Connections of the same Driver the type is kept as written.

The DDL is shown in the Review step with its warnings and is editable; an edited DDL is used instead of the generated one. The target table is created before any row is written. When the transfer fails or is cancelled before any row is committed, the table it created is dropped again, so the same transfer can run again; a table that was already there stays.

#### Conversions

Values are converted only when their target column type requires it:

- A PostgreSQL array written to a JSON column: a JSON array, nested as the array is, whose numbers, booleans and documents stay what they are. A number that JSON readers would round is written as a string.
- Integer: text is trimmed and parsed, a float with no fraction is accepted, a boolean becomes 0 or 1. A text prefixed with `0x` is read as hexadecimal.
- Decimal number: text is trimmed and parsed; `NaN` and infinities are accepted.
- Boolean: `true`, `false`, `yes`, `no`, `1` and `0`, compared without regard to case.
- Binary: text that starts with `0x` is read as hexadecimal bytes; other text is stored as its UTF-8 bytes.
- Date and time without a zone: an instant with a time-zone offset is folded to UTC.
- Date and time with a zone: the offset is written as `+02:00` right after the time, the one form every server reads (PostgreSQL writes `+02`, Oracle ` +02:00`).
- Text: the value as it is.
- A NULL stays NULL at every type.

A value that cannot be converted rejects its row, naming the column, the value and the expected type.

#### Options and writing

- Rows per batch, from 1 to 100,000 in the dialog, default 500. The engine writes at most 10,000 rows per batch.
- Commit after each batch, off by default. When off, one commit covers the whole transfer. When on, a cancel keeps the batches already committed, and the summary says how many rows were committed before stopping.
- Truncate the target first.
- Upsert by key columns, which updates a row when its key already exists.
- Disable constraints and indexes during the load, restored when the transfer ends, including when it is cancelled.
- Skip bad rows, which then go to the rejected rows file instead of failing the transfer.

For a table target the engine requires a connection that supports transactions, that is not read-only, and that has no transaction already open; otherwise the transfer is refused with the reason. A Driver without transactions (ClickHouse, Snowflake) is not offered: its tables have no Import data and Generate data, and the transfer wizard leaves its Connections out of the targets and says so. The wizard names the Connections its lists leave out and says why: those without tables (documents, keys) at the source and at the target, and those rows cannot be loaded into at the target.

On PostgreSQL, MySQL and MariaDB one `INSERT` carries up to 100 rows (and about 1 MiB), so a load does not pay a trip to the server for each row. A group the server refuses is undone to its savepoint and written again row by row: the rows left out, their numbers and their reasons are the same as if every row had been sent alone. A MySQL table that cannot undo a statement (MyISAM) and a session outside strict mode, where a group accepts what a single row does not, get one row at a time.

Writes are grouped into batches and flushed to the Driver in pieces of up to 256 KiB. A loaded Result used as a source is read in pieces of up to 1,000 rows; a file or collection export uses chunks of up to 500 rows. Memory stays bounded whatever the size of the data set.

The transfer takes its turn on the target Session as any other Operation does.

#### Rejected rows

With Skip bad rows on, a rejected row is written to the chosen CSV file with a header and one line per rejection holding the line number, the reason and the source values under their own column names, quoted for a spreadsheet. The transfer stops once 1,000 rows have been rejected, with a summary saying so. The first 100 rejections are also listed, with their reasons, in the import dialog and in the wizard while the transfer runs.

A line of a CSV or TSV file with more values than the file has columns is a bad row too, and the reading goes on after it: "Line 3: 3 fields, expected 2". Its values are saved whole. A line with fewer values has the last ones empty. The preview cuts the long line.

On SQL Server a value that does not convert to its column ends the whole transaction, savepoints included. With Skip bad rows on, each row is first checked with `TRY_CONVERT`, and one that does not fit is rejected without being sent: "The value does not fit credit (money)". When a row ends the transaction for another reason, as a trigger that rolls back does, the load stops, names the line and the server's reason, and says that the row cannot be skipped.

On a database without savepoints (DuckDB) only the rows whose values do not convert are skipped. A row the server refuses cannot be undone alone: it stops the load, and the message says why.

Document targets with Skip bad rows enabled insert each document once, reporting individual failures. A bulk request may have applied part of its batch before an error, so an unsuccessful bulk request is reported without replaying it.

#### Summary and cancellation

The transfer ends with a summary of rows read, written and rejected, and the name of the rejected rows file when one was written. It also says when it moved the server's own counter of a column on (see the PostgreSQL Driver). A cancel stops at the next batch boundary and says what stays: "Stopped: nothing was written", or "Stopped: 500 rows already written stay" when batches were committed one by one or the target has no transactions. The dialog keeps a running log and a Stop action.

#### Export preset

Export is offered from a result's status bar, from a table or view in the Explorer, and from a document collection, a key-value database, a key prefix or a single key. It writes CSV, TSV, JSON array, JSON Lines, SQL INSERT or Markdown, chosen in a small dialog:

- CSV and TSV: delimiter, quote character, header row, the text used for NULL, and CRLF line endings. A text that a spreadsheet would run as a formula (it starts with `=`, `+`, `-`, `@`, a tab or a line break) gets an apostrophe in front; numbers, decimals, dates, times and intervals are written as they are. For CSV the "Keep spreadsheets from running formulas" switch, on by default, turns this off for a file that another program reads.
- JSON array and JSON Lines write one object per row with the column names as keys.
- SQL INSERT writes one insert per row for the chosen table name. For rows of a table the name offered is `schema.table`; without the schema the script goes to whatever schema is current where it runs. A name typed in its place is read as `schema.table` when it holds a dot; the name offered for other rows (a collection called `fs.files`) stays one name. As long as either is the name of the table the rows come from, and sqlr could read its description, the script is written so that it runs:
  - a computed column is left out, since every server refuses a value for it;
  - an identity column the server always numbers keeps its values, because other tables point at them: PostgreSQL gets `OVERRIDING SYSTEM VALUE` in each statement, SQL Server a `SET IDENTITY_INSERT … ON` before the rows and an `OFF` after them. Where the server has no such way in (Oracle), the column is left out and the rows get new numbers;
  - an identity column that accepts values (`BY DEFAULT`, `AUTO_INCREMENT`) is a column like the others;
  - the dialog names the columns it leaves out. A selection made only of such columns keeps them, and so does a script for a table with another name, about which nothing is known.
- Markdown writes a table.

A sample of the first rows shows exactly what the file will contain, and the suggested file name combines the source name and the current time. When the source is a result that holds only some rows, the dialog offers the loaded rows alone or a rerun of the whole statement; a rerun is refused for a statement that is not a read. The file is written to a hidden partial name and renamed on success, as a dump is.

Workbook exports keep integers outside the exact double range (absolute value greater than 2^53) as text. A text cell over 32,767 characters fails the export with its row and column. Workbook date imports account for Excel's fictitious leap day before March 1900. Workbook and Parquet exports publish their partial file only after a final cancellation check; cancellation before the first batch also removes the partial file. An export that cannot be written names the file the user chose, not the partial one: "Could not write `path`: `reason`".

#### Import preset

Import is offered from a table or view in the Explorer and from a document collection. Into a collection, a JSON file brings its documents in whole: Extended JSON types (`$oid`, `$date`, `$numberDecimal`, …) and nested values are kept, a field a document lacks stays absent, and the mapping renames or skips top-level fields; CSV and TSV rows become flat documents. It reads CSV, TSV, JSON array or JSON Lines (for a workbook or a Parquet file it names Data transfer), shows the first rows and the columns it found, and lets the user map each file column to a table column (proposed by name as soon as both are known; a table that cannot be described says why), with the same batch, commit, skip-bad-rows, truncate and rejected-file options as the wizard. The batch range is 1 to 100,000 and the default is 500, with the engine writing at most 10,000 rows per batch.

#### The transfer wizard

The wizard runs in five steps: Source, Target, Mapping, Options and Review. Mapping appears for a table target. The defaults are the Explorer's current schema on each side (`public` for PostgreSQL, `main` for SQLite), the same table name on the target, and another connected Connection as the target when one exists. A new table keeps its name when the target connection changes; an existing one goes back to the source's name there. The extension of a file's name chooses its format, whether the file is picked or its name is typed; the format can be changed after. A source column that is ticked goes to the target column of its name, or else to the first that is still free; two source columns for one target column stop the Mapping step. "Update rows that exist, by key" starts from the primary key of the target, or else its first unique key; Options is not complete while no key column is chosen. What the target cannot do, updating by key (a sidecar driver such as DuckDB) or switching foreign keys off (those and Oracle), is disabled there and named under the options. Steps are shown as a row of five, each marked complete or missing something; Next is enabled only when the current step is complete, and Back keeps every choice. The Review step lists both Endpoints, the mapped column count, the row estimate, the batch count, whether it is an upsert, the bad-row handling, the rejected rows file, the source encoding, and the DDL of a new table with its warnings. For an Oracle target it says that empty text and bytes are written as NULL. A file target has no batches. A path typed by hand, or used again, asks before the file there is replaced; the system asks for a path chosen in its save dialog. A transfer run from elsewhere replaces the file. SQL INSERT files are written with the literals of the source's own dialect. The rows a run refused are listed below its outcome with their reasons. After a run, Back returns to the choices; a transfer that failed can also run again as it is.

Truncate and disabling constraints are marked as risky and ask for confirmation before the transfer starts. A running transfer shows its log, which holds the statement of a new table in place of its editor, a progress line and a Stop action, and ends with the same summary as the Import preset.

### Test-data generator

The generator opens from a table in the Explorer. It reads the table's columns and picks a generator for each from the column name and type; ranges, digits and text lengths stay within the declared size:

- Sequence, integer range, float range, decimal, boolean, date range, timestamp range, UUID (also for a SQL Server `uniqueidentifier`).
- First name, last name, full name, email, phone, city, country, company, lorem text.
- A JSON object for a JSON or JSONB column, with a chosen number of generated members.
- A pattern where `#` is a digit, `?` a letter and `*` a letter or digit.
- One of a list (the values of an `enum` or `set` column, or a few times of day for a `time` column), a constant, the column default, or a value from a table and column: this last one starts as the foreign-key pick for a real foreign key (the referenced table and key), and can be chosen for any other column too.

The dialog sets the row count, default 100 and up to 100,000,000, and the seed, default 42. Each column row carries its generator and parameters, a NULL ratio in percent, and a unique switch. The NULL ratio is disabled for a column that does not accept NULL, both are disabled for a column left to the database, and a column taken out and included again gets its first generator back. Uniqueness is offered and starts on for a single-column primary key, unique constraint or unique index. A value-from-table generator reads up to 100,000 values of the chosen column once at the start and picks among them; when the table lives in a database other than the connection's own, the values are read from that database.

A unique sequence that starts inside the values already in the table goes on after the highest one (the lowest, for a negative step), so filling a table a second time does not repeat its keys.

A preview of 20 rows shows the result before anything is written; value-from-table generators in the preview use small stand-in values, and the dialog says so. The dialog scrolls to the rows and to the outcome when they come. With every column left to the database there is nothing to preview or insert, and both buttons are disabled. Insert asks for confirmation and writes through the Data transfer engine in batches of 1,000, then reports rows written and rejected. It is one transaction, so an insert that is stopped says that nothing was written. A failure with unique values after 200 attempts stops with an error saying the domain is too small. The generator is deterministic: the same specification and seed produce the same rows. After an insert the seed moves on by one, so that a second insert does not repeat the values of a unique column, and a failure because a value repeats advises to change it. A column whose type takes no words and has no generator of its own (an interval, a point, an array, bytes, a type of the user) starts as left to the database, unless it is required; a required array starts as the empty array. The bounds of a date and of a timestamp are shown and typed as `YYYY-MM-DD` and `YYYY-MM-DD HH:MM:SS`.

### Schema compare

Compare takes a source and a target Schema side: a Connection, an optional database and a schema. Where a database is a schema (MySQL, MariaDB) each side has one Database field instead of the two. A schema that does not exist fails the comparison; only one that exists and holds nothing counts as empty. The two sides must be Connections of the same Driver. The dialog proposes another connected Connection of the same Driver as the target, or else the source's own Connection with its schema left to fill in: one that is down would ask for its password at once. It offers Swap, and enables Compare once both sides are complete, are of the same Driver and are not the same schema.

A compare reads both schemas into snapshots and computes the Diff without writing to either database. The result shows:

- Which schema changes to be like which, in the place of the form, with Change… to go back to it.
- Counts of the objects to create, change and drop, which are also the filters of the tree.
- What was not compared: Oracle and SQL Server give only tables and views, so the result says that sequences, routines and triggers are left out.
- The partitions left out: between two schemas of one database, those that live in a third schema are not compared, because a table can be a partition of one parent only. Between two databases they are compared, and the script attaches the table of the same name, which must be there. The script's first line names them too.
- A tree of differences grouped by object kind, each with a checkbox; unchecking an object leaves it out of the migration script.
- A side-by-side definition diff for the selected object, with the target on the left and the source on the right; a line longer than its half goes on below.

Objects are matched by kind, name and, for routines, signature. The objects an extension brings are left out: they come with `CREATE EXTENSION`. A column too is matched by its name alone: one with another name is dropped and another is added, never taken for a rename, as nothing says that it was one. Definitions are compared after normalizing type names and whitespace, so a formatting difference is not a change. Neither is the name of a constraint that the server made up (Oracle `SYS_C008936`, SQL Server `PK__orders__3213E83F5EBF139D`): a new table lets the target server make up its own, and a name chosen in the target stays. The normalized text is only for comparing: the migration script carries the source's own, with its line breaks, comments and type names. The diff reports the pieces of a definition that changed, marks the changes that lose data, and lists the dependencies of each object. A schema rename is applied to the target snapshot by requalifying its objects, while string literals and name-taking casts stay as written.

Opening the migration script closes the dialog and shows the script in its Editor tab, on the target's Connection and in the target's database; its first line names both sides in full. The script transforms the target into the source:

1. A header comment, then a warning block listing every destructive step.
2. New and changed sequences. A changed one is altered in place, so it keeps its counter and the columns that read it.
3. New tables without foreign keys or triggers.
4. Removed views first, so their dependents can go.
5. Changed tables. A change the database cannot make is a comment with its reason; the other changes of the table are still written.
6. Attach partitions after their tables exist and table changes have applied.
7. Views in dependency order.
8. Routines.
9. Triggers.
10. Foreign keys added last.
11. Removed objects in reverse dependency order.

The sequence of a PostgreSQL `serial` column belongs to its table and is not listed on its own: the column is written as `serial` (`smallserial`, `bigserial`), so the new table gets a sequence of its own.

A partition is created from its own complete table definition before it is attached. Nested partitions, child checks, indexes, comments and local triggers survive the migration. Parent triggers and foreign keys propagate through attachment or their later creation, so inherited definitions are emitted once. Creating the parent index before attachment lets PostgreSQL reuse the matching child indexes.

Excluded objects are skipped. The script is deterministic for the same pair of snapshots, uses the target Driver's DDL generator, and opens in an editor tab as a new unsaved script. The compare itself changes no database.

ER diagrams are described next; the ER model is built from the same snapshots.

### ER diagrams

An ER diagram opens from a schema in the Explorer, the Tools menu or the Palette. The source snapshot is read in a Job, and the diagram shows every table of the schema as a box of column names and types, with the primary key and foreign keys marked. A foreign key draws an edge from the referencing column to the referenced column with a crow's foot at the many end, a single stroke when the referencing column is unique, and a loop for a table that references itself. The edge joins the rows of the two columns, and its vertical part runs in the free space beside the box on the right instead of behind a table that sits between the two; boxes one above the other are joined around their right side. The exported SVG draws the same lines.

The layout is layered from the foreign-key graph: tables are placed in layers so that a referenced table sits before its referencing tables, sibling order is settled over four barycenter passes, cycles are broken by reversing the edge to the later-named table, and the result is deterministic. Table order within a layer is alphabetical before the passes. Tables with no foreign key to another table fill rows below the layers, in alphabetical order.

The scroll wheel and a pinch zoom around the pointer. Zoomed out below 45%, a box shows only the name of its table, at a size that can still be read, and a tooltip says it whole. A schema without tables says so.

The user can drag a table; the layout is saved per Connection, database and schema, keyed also by the sorted table names, so a diagram reopens where it was left; a table that has grown over another since then moves that one down. Relayout discards the saved positions for that diagram. Export writes an SVG file through the save dialog, and a Toast says where it is or why it failed. A double-click on a table opens its data. Refresh (`⌘R`) reads the tables again and keeps the saved layout; a diagram that did not load shows the error with **Retry**. An identical set of tables opens the same diagram tab instead of a second one.

### Explain plans

Explain runs on the current statement of an Editor tab, using the statement at the caret, from the Explain split button in the strip above the results, from the Query menu, or from the keyboard: Explain and Explain Analyze. It needs a SQL tab on a connected Driver that declares Explain support.

The plan is computed on the tab's own Session, reopening it when needed, and takes its turn there like any other Operation. The Driver builds the engine's own Explain command:

- PostgreSQL: `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` or, without Analyze, `EXPLAIN (FORMAT JSON)`. A statement using numbered parameters is refused, because the plan needs the real statement.
- MySQL: a tree plan; MariaDB: its JSON plan, with every step (sorts, temporary tables, joins, subqueries, unions) as an operator, whose cost and time are the sum of the tables below when the server gives none; Analyze is refused for a statement that is not a read.
- SQLite: `EXPLAIN QUERY PLAN`; Analyze is refused.
- Oracle: its text plan. SQL Server: its showplan. Analyze is refused by both.

Where the Driver refuses Analyze for the statement, the menu item is disabled with the reason, the shortcut says it, and the plan does not offer it.

Only one statement is accepted: a read, a statement that writes, or `TABLE`/`VALUES`. A script with several statements, or a statement the tab cannot select, reports that Explain is not available for it.

Analyze executes the statement. When the statement writes and the Dialect can analyze it, the tab asks inline before running and the Driver wraps the analyzed statement in a transaction that is always rolled back; the plan is real, and the writes leave no trace. The tab refuses Analyze while a transaction is open.

A running Explain shows progress and can be stopped; Stop cancels it on the server where the Driver supports cancellation. While a new plan runs, the previous plan is dimmed; when the new one fails, the previous plan stays, under its own statement. The error stands above it with the server's detail and hint and, when the server placed it, a link to its line and column in the editor, where the place is marked as after a failed run. Retry is offered only when the same statement can end differently: not for a statement that has no plan, nor when the server objects to a place in its text.

The plan is a snapshot of the statement as it was: editing the statement marks the shown plan as changed instead of replacing it, and Recompute runs it again. Retry does the same after a failure. The result stays until the tab closes.

The Plan pane shows:

- The statement's first line, an Estimated or Analyzed chip, a Text changed chip when the statement has been edited, Copy of the raw plan, a Raw plan toggle, Collapse all and Expand all, and Recompute.
- Execution time and planning time where the plan reports them, total cost, estimated rows, actual rows, and the warning count.
- Up to four plain-language warnings in full, then a count for the rest.
- The operator mix by role: scans, joins, sorts, aggregates and other.
- An Explain Analyze action when the plan is estimated and the database can measure one. Where it cannot (SQLite, Oracle, SQL Server) the action is absent, the entry in the Explain menu is off with the reason, and the shortcut shows that reason.
- The hot path as a horizontal bar of the operators that carry the most work, in plan order, each selectable.
- The operator tree as cards with a HOT badge for the three hottest operators, self time, total time and percentage, cost, rows and loops. Selecting a card reveals it in the tree and shows its inspector: cost, estimated and actual rows, loops, timing, issues, extra properties and buffer counters.
- The raw plan as text.

The warnings are raised when:

- The estimated rows are off from the actual rows by a factor of 10 or more.
- A sequential scan returns or processes more than 10,000 rows.
- An operator runs 1,000 times or more.
- The plan spills: a temporary block, an external sort, or MySQL's temporary table or filesort.

A plan without Analyze is labelled as estimated and carries a note that the times and actual rows are missing.

```mermaid
stateDiagram-v2
  [*] --> Planned
  Planned --> Running
  Running --> Shown
  Shown --> Stale: statement edited
  Stale --> Running: Recompute
  Shown --> Running: Recompute
```

### Closing the dialog of a running Job

One rule covers the dump, restore, import, transfer and data generation dialogs. While the Job runs, the footer offers **Stop …** and **Run in background**; ✕ and Escape do the same as Run in background.

- The dialog hides and the Job goes on. The status bar shows it ("Restore of shop…") with its Cancel, and Operations lists it.
- A Job that succeeds, or is stopped, ends in a Toast with its outcome; for a stopped one, what it left behind. After a failure, or an import that rejected rows, the dialog shows itself again with its message, log and actions.
- When the Job ends the dialog scrolls to its outcome, which in a small window is below the options.
- Opening the same tool while one is hidden shows the running one.
- Quitting names the running Jobs and asks before stopping them. They are then cancelled like with Cancel, and have up to 2 s to end their tool and remove their partial file.

## Architecture

The core holds the pure parts: the Endpoint and transfer specification, column mapping, transforms and type mapping; the generator specification and the deterministic row generator; the schema snapshot, the Diff, the migration script, the ER model and its layout; the plan tree with its warnings, roles and hot path; the Dump and Restore specifications; and the command lines for the native tools, built as data.

The engine executes them. It discovers the native tool, resolves the real Connection including credentials and any SSH tunnel, runs the child process with a dedicated process group, streams its output into the Job log and turns Cancel into a signal for that process group. It probes transfer sources, reads foreign-key pools, creates new tables, writes the target in batches with savepoints for bad rows, and writes the rejected rows file. It reads schema snapshots through the Drivers, computes the Diff in the core, and generates the migration script with the target Driver's DDL. It loads and saves ER layouts through the store worker. It runs Explain on the tab's Session and hands the raw plan to the core parser.

The app owns the dialogs: Dump and Restore with their tool options and logs, Export and Import as presets, the five-step transfer wizard, the generator, the compare view with its tree and side-by-side definitions, the ER canvas, and the Plan pane with its cards and hot path. Dialogs follow the Job they started and show its progress, log and result. File and folder pickers are native dialogs opened asynchronously and polled, so the UI thread never blocks on them.

The Drivers supply what differs per database: whether databases can be dumped and restored, the native program names and their arguments, the DDL generator and type names, the Explain command and the parser for its output.

## Data model

- **Transfer specification**: source Endpoint, target Endpoint, column mappings with transforms and target types, import options, and a transform list.
- **Import options**: batch size, commit per batch, truncate, upsert key columns, disable constraints, skip bad rows, rejected rows file, maximum rejected rows, and file encoding.
- **Endpoint**: a role and its details: connection and table for a table; connection, database and SQL for a query; path and format for a file; path, sheet and header for a workbook; path for Parquet; connection, database and collection for a collection; connection, database and pattern for key-value keys; the table for a new table with optional DDL.
- **Generator specification**: table, row count, seed, and one entry per column with its generator, NULL ratio, unique switch and optional target name.
- **Schema snapshot**: engine, schema, objects with kind, name, signature, definition and dependencies.
- **Diff**: object kind, name, added, removed or changed, the changed parts, the destructive flag, and dependencies.
- **Plan tree**: planning time, execution time, the raw plan text and a root operator. Each operator has a role, cost, estimated rows, actual rows, loops, self time, total time, extra properties, buffers and children.
- **ER layout**: a position per table, keyed by Connection, database, schema and the sorted table names.

## Non-functional requirements

- A transfer holds bounded memory: 500-row chunks from files and collections, 1,000-row reads from a loaded Result, and 256 KiB write flushes. A dump streams tool output rather than buffering it.
- A Job log keeps the last 5,000 lines.
- The generator is deterministic for a given specification and seed, and holds at most 100,000 values per referenced table or table lookup.
- Rejected rows are capped at 1,000 per transfer.
- The Compare, ER and Explain tools read only. A migration script is generated and opened, never applied; an analyzed write runs inside a transaction that is rolled back.
- Passwords, passphrases and tokens stay out of command lines, logs, displays and temporary files with wider permissions than the user.
- Native tools and every Job run off the UI thread. Cancel reaches the server or the process group within 100 ms of the request.
- The migration script is deterministic for the same pair of snapshots; the ER layout is deterministic for the same schema.
- Explain never executes a write without the user's confirmation, and the confirmation is inline in the tab.

## Decisions

- **The database's own tools for Dump and Restore instead of reimplementing them.** A native dump covers every object kind, privilege, extension and encoding detail of its server, and a restore is the vendor's own tested path. Reimplementing it in sqlr would lag behind each server version and would still not produce archives the server's tools accept.
- **Closing a dialog never stops its Job.** A half-done restore or transfer is worse than one that ends, so stopping is always its own button; the dialog closes because the user wants the window back.
- **Dump after the tool succeeds, through a partial file.** Writing to a hidden partial name and renaming on success means a cancelled or failed dump never leaves a file that looks complete.
- **Passwords through the environment or a temporary defaults file.** PostgreSQL tools read the password from the environment and MySQL tools from a defaults file; neither form appears on the command line where other users of the machine could read it.
- **Tool discovery that includes the usual macOS locations.** A GUI app started from the Finder inherits a minimal `PATH`, so a PostgreSQL dump program from Homebrew or Postgres.app is invisible unless those folders are searched explicitly. The per-Connection executable covers the rest.
- **The newest PostgreSQL client, not the first one found.** PostgreSQL's dump and restore programs read every older server and archive version and refuse newer ones, so the newest installed client is the one that works in the most cases; the first one on `PATH` is often an old system copy.
- **Archive kind from the content.** Dumps travel under many names (`.sql`, `.dump`, `.backup`, `.gz`), and the programs refuse the wrong kind with a message about the other program. Reading a few bytes is reliable where the extension is a guess.
- **Scripts through standard input.** Streaming the file lets sqlr filter it, decompress it and measure progress without a temporary copy, which psql's own file option allows none of.
- **A diagnosis with one Retry instead of automatic retries.** Each fix changes what the restore does to the target (recreating, dropping, skipping ownership or errors), so the user chooses it; sqlr only names the cause and prepares the change.
- **Transfers through sqlr's own drivers instead of the native tools.** The native loaders understand only their own server and file formats. The driver-based engine crosses databases, file formats, collections and key-value sources with one mapping model, shows a preview and rejects rows individually.
- **Import and Export as presets of the transfer engine.** One write path means one place for batching, conversions, cancellation and rejected rows; the small dialogs only fix the Endpoints the user already chose.
- **Type mapping with warnings instead of a refusal.** Some pairs of types have no exact equivalent across databases. Mapping to the nearest type and reporting the loss lets a transfer proceed while the user sees what changed; the DDL stays editable for the cases where the user knows better.
- **Row-by-row savepoints only when bad rows are skipped.** Savepoints per row cost a round trip each, so a group of rows has one, and rows get their own only where one of a group was refused and the user asked for a transfer that survives individual failures.
- **A rejected rows CSV with the source values.** The user can fix the file and import it again, which a summary count alone would not allow.
- **Snapshots and a pure diff for Schema compare.** Reading both schemas once and comparing data structures keeps the comparison fast, deterministic and independent of either server's current state, and guarantees that comparing writes nothing.
- **The migration script targets the target schema.** Generating the SQL that turns the target into the source matches the direction the user picked and can be reviewed before it runs.
- **The migration script is opened, never applied.** DDL that drops and recreates objects is exactly the kind of change that needs a human reading it first, and it may need edits for data that cannot be converted.
- **ER layout from the foreign keys, with a saved manual layout.** The foreign keys already contain the graph a reader expects to see; saving the user's drags per schema keeps a diagram recognizable across sessions.
- **SVG as the ER export format.** SVG stays sharp at any zoom and opens in browsers, design tools and documents, while a raster copy can be produced from it by any of those tools.
- **Explain on the tab's own Session.** A plan must reflect the settings and the transaction state the statement would run with, so it runs where the statement itself runs rather than on a shared Session.
- **Analyzed writes inside a transaction that is rolled back.** The measured plan is what the user wants, and the rollback makes it safe to ask for it on a statement that writes.
- **The plan stays as a snapshot.** A plan describes one statement at one moment; keeping it and marking it changed lets the user compare it with the edited statement without losing it.
- **The generator is deterministic from a seed.** The same specification can be reproduced and shared, and a failing run can be repeated exactly.

## Related specs

- [Explorer and objects](explorer-and-objects.md): where Dump, Restore, Data transfer, the generator, Compare and ER diagrams are started, and how object definitions feed them.
- [Query execution](query-execution.md): Sessions, Operations, Jobs, cancellation, commit modes and the transactions a transfer or an analyzed write uses.
- [Results and editing](results-and-editing.md): Results as transfer sources and the status bar actions that open Export.
- [Query editor](query-editor.md): the statement at the caret that Explain runs, and the editor tab a migration script opens in.
- [Drivers](drivers.md): dump and restore support, DDL generation, type names, Explain commands and their parsers.
- [Connections](connections.md): the Connection, its credentials and SSH tunnel that the native tools and transfers use.
- [Agents and terminal](agents-and-terminal.md): `explain_query` and the `explain` and `er_diagram` views that Agents use, with the same Explain rules.
- [Settings and workspace](settings-and-workspace.md): the Operations panel, panels and layout, and the settings that affect these tools.
