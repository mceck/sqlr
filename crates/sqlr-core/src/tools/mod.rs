//! Native dump and restore (spec §8.5): the command lines as data.
//!
//! The engine discovers the tools, runs the child processes and streams their output; this
//! module only decides what to run. Passwords never enter a command line: PostgreSQL tools
//! get theirs in the child's environment, MySQL tools in a temporary defaults file, and
//! [`ToolCommand::display`] never prints either.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::node::{Node, NodeKind};

mod archive;
mod diagnosis;
mod filter;
mod mongo;

pub use archive::*;
pub use diagnosis::*;
pub use filter::*;
pub use mongo::mongo_uri;

/// Why a dump or restore command cannot be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolError {
    /// Schema only and data only are both selected.
    #[error("Schema only and data only cannot both be selected")]
    SchemaAndDataOnly,
    /// The driver's databases cannot be dumped with a native tool.
    #[error("{driver} databases cannot be dumped")]
    DumpUnsupported {
        /// The driver id.
        driver: String,
    },
    /// The driver's databases cannot be restored with a native tool.
    #[error("{driver} databases cannot be restored")]
    RestoreUnsupported {
        /// The driver id.
        driver: String,
    },
    /// The SQLite connection has no file path.
    #[error("The SQLite connection has no database file")]
    SqliteNoFile,
    /// SQLite's dump always includes the schema.
    #[error("SQLite cannot dump data without the schema")]
    SqliteDataOnly,
    /// The archive to restore is the connection's own database file.
    #[error("The archive is the connection's own database file")]
    ArchiveIsDatabase,
    /// The file holds a kind of backup the driver's tools cannot restore.
    #[error("A {} cannot be restored into a {driver} database", kind.label())]
    WrongArchive {
        /// What the file holds.
        kind: ArchiveKind,
        /// The driver id.
        driver: String,
    },
    /// A compressed SQLite database file.
    #[error("Decompress the SQLite database file before restoring it")]
    CompressedDatabaseFile,
}

/// Whether a driver's databases can be dumped and restored with native tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DatabaseTools {
    /// Whether a database can be dumped.
    pub dump: bool,
    /// Whether a database can be restored.
    pub restore: bool,
    /// Whether its schemas get the relational tools: ER diagram and Schema compare.
    pub schema: bool,
}

impl DatabaseTools {
    /// A relational driver whose databases can be dumped and restored.
    pub fn both() -> Self {
        Self {
            dump: true,
            restore: true,
            schema: true,
        }
    }
}

/// The explorer nodes that stand for a whole database: a database node, or SQLite's `main`
/// schema (its file is the database).
pub fn is_database_node(driver: &str, node: &Node) -> bool {
    match node.kind {
        NodeKind::Database => true,
        // MySQL shows each database as a top-level schema.
        NodeKind::Schema if node.path.segments().len() == 1 => match driver {
            "sqlite" => node.name == "main",
            "mysql" => true,
            _ => false,
        },
        _ => false,
    }
}

/// The format a dump is written in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DumpFormat {
    /// PostgreSQL `pg_dump -Fp`: a plain SQL file.
    Plain,
    /// PostgreSQL `pg_dump -Fc`.
    Custom,
    /// PostgreSQL `pg_dump -Fd`.
    Directory,
    /// PostgreSQL `pg_dump -Ft`.
    Tar,
    /// MySQL `mysqldump`: a plain SQL file.
    MysqlSql,
    /// SQLite's `.backup`: a copy of the database file.
    SqliteBinary,
    /// `mongodump --archive`: one archive file.
    MongoArchive,
    /// `mongodump --out`: a directory of BSON files.
    MongoDirectory,
}

impl DumpFormat {
    /// The file extension of a dump in this format.
    pub fn extension(self) -> &'static str {
        match self {
            DumpFormat::Plain | DumpFormat::MysqlSql => "sql",
            DumpFormat::Custom => "dump",
            DumpFormat::Tar => "tar",
            DumpFormat::Directory | DumpFormat::MongoDirectory => "dir",
            DumpFormat::SqliteBinary => "db",
            DumpFormat::MongoArchive => "archive",
        }
    }

    /// Whether the dump is a directory rather than a file.
    pub fn is_directory(self) -> bool {
        matches!(self, DumpFormat::Directory | DumpFormat::MongoDirectory)
    }
}

/// What a dump writes and which tool options it passes.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DumpOptions {
    /// The dump format.
    pub format: DumpFormat,
    /// Dump the structure only (`--schema-only`).
    pub schema_only: bool,
    /// Dump the data only (`--data-only`).
    pub data_only: bool,
    /// Add statements that drop objects before creating them (`--clean`).
    pub clean: bool,
    /// With `clean`: use `IF EXISTS` on the drops.
    pub if_exists: bool,
    /// Add the statement that creates the database (`--create`).
    pub create: bool,
    /// Parallel jobs: PostgreSQL directory format only.
    pub jobs: Option<u8>,
    /// PostgreSQL custom/directory compression level (`-Z`), 0–9.
    pub compression: Option<u8>,
    /// Dump encoding (`--encoding`).
    pub encoding: Option<String>,
    /// Leave out ownership statements (`--no-owner`).
    pub no_owner: bool,
    /// Leave out privilege statements (`--no-privileges`).
    pub no_privileges: bool,
    /// MySQL: include stored routines, events and triggers.
    pub mysql_routines: bool,
    /// MySQL: include events.
    pub mysql_events: bool,
    /// MySQL: include triggers.
    pub mysql_triggers: bool,
    /// MySQL: `--single-transaction` (InnoDB's consistent snapshot).
    pub mysql_single_transaction: bool,
    /// MongoDB: compress with gzip (`--gzip`).
    #[serde(default = "default_true")]
    pub mongo_gzip: bool,
    /// Extra command-line arguments, split on whitespace with quotes honoured.
    pub extra_args: String,
    /// An explicit tool binary; empty searches `PATH` and the usual install locations.
    pub executable: String,
    /// Replace a file that is already there. Without it the dump stops and says so.
    #[serde(default)]
    pub replace: bool,
}

impl Default for DumpOptions {
    fn default() -> Self {
        Self {
            format: DumpFormat::Plain,
            schema_only: false,
            data_only: false,
            clean: false,
            if_exists: false,
            create: false,
            jobs: None,
            compression: None,
            encoding: None,
            no_owner: false,
            no_privileges: false,
            mysql_routines: true,
            mysql_events: true,
            mysql_triggers: true,
            mysql_single_transaction: true,
            mongo_gzip: true,
            extra_args: String::new(),
            executable: String::new(),
            replace: false,
        }
    }
}

fn default_true() -> bool {
    true
}

/// How a restore reads an archive and what it does to the target.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RestoreOptions {
    /// Drop objects before recreating them (`--clean`).
    pub clean: bool,
    /// With `clean`: use `IF EXISTS` on the drops.
    pub if_exists: bool,
    /// Create the database before restoring (`--create`).
    pub create: bool,
    /// PostgreSQL plain SQL: drop the target database and create it empty before the
    /// script runs.
    #[serde(default)]
    pub recreate: bool,
    /// Parallel jobs.
    pub jobs: Option<u8>,
    /// Restore in a single transaction.
    pub single_transaction: bool,
    /// Restore the structure only.
    pub schema_only: bool,
    /// Restore the data only.
    pub data_only: bool,
    /// Skip ownership statements.
    pub no_owner: bool,
    /// Skip privilege statements.
    pub no_privileges: bool,
    /// Stop at the first error.
    pub exit_on_error: bool,
    /// MySQL: leave `DEFINER=` clauses out of the script.
    #[serde(default)]
    pub mysql_no_definers: bool,
    /// MongoDB: restore the data without its indexes (`--noIndexRestore`).
    #[serde(default)]
    pub mongo_no_indexes: bool,
    /// Extra command-line arguments, split on whitespace with quotes honoured.
    pub extra_args: String,
    /// An explicit tool binary; empty searches `PATH` and the usual install locations.
    pub executable: String,
}

impl Default for RestoreOptions {
    fn default() -> Self {
        Self {
            clean: false,
            if_exists: false,
            create: false,
            recreate: false,
            jobs: None,
            single_transaction: true,
            schema_only: false,
            data_only: false,
            no_owner: false,
            no_privileges: false,
            exit_on_error: true,
            mysql_no_definers: false,
            mongo_no_indexes: false,
            extra_args: String::new(),
            executable: String::new(),
        }
    }
}

/// The parameters a native tool connects with. `password` is never rendered or printed.
#[derive(Clone, Default, PartialEq)]
pub struct ToolConnection {
    /// The host TLS verifies (the one the user named); with an SSH tunnel the tool dials
    /// [`Self::host_addr`] instead.
    pub host: String,
    /// The address to dial when it differs from `host` (a tunnel's `127.0.0.1`).
    pub host_addr: Option<String>,
    /// Server port.
    pub port: u16,
    /// User name.
    pub user: Option<String>,
    /// Database to dump or restore.
    pub database: String,
    /// Password; handed over through the environment or a defaults file, never an argument.
    pub password: Option<String>,
    /// The server is MariaDB, whose own client programs come first.
    pub mariadb: bool,
    /// The MySQL client programs to run are MariaDB's, which take other TLS options.
    pub mariadb_client: bool,
    /// PostgreSQL `PGSSLMODE` values (`disable`, `require`, `verify-full`, …).
    pub ssl_mode: Option<String>,
    /// CA certificate file for TLS.
    pub ssl_ca: Option<String>,
    /// Client certificate file for TLS.
    pub ssl_cert: Option<String>,
    /// Client key file for TLS.
    pub ssl_key: Option<String>,
    /// SQLite's database file.
    pub path: Option<PathBuf>,
    /// MongoDB: the database that holds the user's credentials.
    pub auth_source: Option<String>,
    /// MongoDB: the replica set name.
    pub replica_set: Option<String>,
    /// MongoDB: connect to the one host directly (no replica set discovery).
    pub direct_connection: bool,
}

impl fmt::Debug for ToolConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolConnection")
            .field("host", &self.host)
            .field("host_addr", &self.host_addr)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("database", &self.database)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("ssl_mode", &self.ssl_mode)
            .field("path", &self.path)
            .field("auth_source", &self.auth_source)
            .field("replica_set", &self.replica_set)
            .finish_non_exhaustive()
    }
}

/// A file a tool needs before it starts (MySQL's temporary defaults file), written by the
/// engine with owner-only permissions and removed when the tool ends.
#[derive(Clone, PartialEq)]
pub struct ToolFile {
    /// Where the file is written.
    pub path: PathBuf,
    /// The file's contents.
    pub content: String,
}

impl fmt::Debug for ToolFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolFile")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// A ready-to-run child process. `env` may hold secrets; `Debug` and [`Self::display`] keep
/// their values out of logs.
#[derive(Clone, PartialEq)]
pub struct ToolCommand {
    /// The executable to run.
    pub program: PathBuf,
    /// Its arguments.
    pub args: Vec<String>,
    /// Environment variables of the child, which may hold secrets.
    pub env: Vec<(String, String)>,
    /// Files to write before it starts.
    pub files: Vec<ToolFile>,
    /// A file the engine streams to the tool's standard input (a restore).
    pub stdin: Option<ToolInput>,
    /// Where the tool's standard output goes (SQLite's `.dump`).
    pub stdout_file: Option<PathBuf>,
    /// Whether the log's restore item lines ([`is_restore_item_line`]) count as progress
    /// (`pg_restore`), instead of every line.
    pub counts_restore_items: bool,
}

/// A file streamed to a tool's standard input: decompressed when `gzip`, passed through
/// `filter` line by line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolInput {
    /// The file on disk.
    pub path: PathBuf,
    /// Whether the file is gzip-compressed.
    pub gzip: bool,
    /// The statements left out on the way.
    pub filter: RestoreFilter,
}

/// The file a restore reads, with what the engine detected in it.
#[derive(Clone, Copy, Debug)]
pub struct RestoreInput<'a> {
    /// The file or directory.
    pub path: &'a Path,
    /// What it holds.
    pub kind: ArchiveKind,
    /// Whether it is gzip-compressed.
    pub compressed: bool,
}

/// What an installed program supports beyond its baseline, found by the engine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToolFeatures {
    /// `mysqldump --column-statistics` (MySQL 8 and later).
    pub mysqldump_column_statistics: bool,
    /// `mysqldump --set-gtid-purged` (MySQL, not MariaDB).
    pub mysqldump_set_gtid_purged: bool,
}

impl ToolFeatures {
    /// The features `mysqldump --help` lists.
    pub fn from_mysqldump_help(help: &str) -> Self {
        Self {
            mysqldump_column_statistics: help.contains("--column-statistics"),
            mysqldump_set_gtid_purged: help.contains("--set-gtid-purged"),
        }
    }
}

impl fmt::Debug for ToolCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolCommand")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env", &self.env.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .field("files", &self.files)
            .field("stdin", &self.stdin)
            .field("stdout_file", &self.stdout_file)
            .field("counts_restore_items", &self.counts_restore_items)
            .finish()
    }
}

impl ToolCommand {
    /// The command line to show the user: no environment values and no file contents.
    pub fn display(&self) -> String {
        let mut out = self.program.display().to_string();
        for arg in &self.args {
            out.push(' ');
            out.push_str(&shell_quote(arg));
        }
        out
    }
}

/// Quotes an argument for display, following POSIX shell rules closely enough for a
/// readable command line.
pub fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:=@%+,-".contains(c))
    {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

/// Splits the dialog's "extra arguments" field: whitespace separates, single and double
/// quotes group, and a backslash escapes the next character outside single quotes.
pub fn split_args(text: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut started = false;
    for c in text.chars() {
        if escaped {
            current.push(c);
            escaped = false;
            started = true;
            continue;
        }
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            Some(_) => {
                if c == '"' {
                    quote = None;
                } else if c == '\\' {
                    escaped = true;
                } else {
                    current.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    started = true;
                }
                '\\' => {
                    escaped = true;
                    started = true;
                }
                c if c.is_whitespace() => {
                    if started || !current.is_empty() {
                        args.push(std::mem::take(&mut current));
                        started = false;
                    }
                }
                c => {
                    current.push(c);
                    started = true;
                }
            },
        }
    }
    if started || !current.is_empty() {
        args.push(current);
    }
    args
}

fn tool_program(default: &str, explicit: &str) -> PathBuf {
    let explicit = explicit.trim();
    if explicit.is_empty() {
        PathBuf::from(default)
    } else {
        PathBuf::from(explicit)
    }
}

fn tool_env(conn: &ToolConnection) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if let Some(password) = &conn.password
        && !password.is_empty()
    {
        env.push(("PGPASSWORD".into(), password.clone()));
    }
    if let Some(mode) = &conn.ssl_mode
        && !mode.is_empty()
    {
        env.push(("PGSSLMODE".into(), mode.clone()));
    }
    if let Some(path) = &conn.ssl_ca
        && !path.is_empty()
    {
        env.push(("PGSSLROOTCERT".into(), path.clone()));
    }
    if let Some(path) = &conn.ssl_cert
        && !path.is_empty()
    {
        env.push(("PGSSLCERT".into(), path.clone()));
    }
    if let Some(path) = &conn.ssl_key
        && !path.is_empty()
    {
        env.push(("PGSSLKEY".into(), path.clone()));
    }
    env
}

fn pg_connection_args(conn: &ToolConnection, database: &str) -> Vec<String> {
    // A missing password must fail, not wait for a prompt on a terminal the app does not
    // have; a `.pgpass` file still works.
    let mut args = vec!["--no-password".into(), "--host".into(), conn.host.clone()];
    if conn.port != 0 {
        args.push("--port".into());
        args.push(conn.port.to_string());
    }
    if let Some(user) = &conn.user
        && !user.is_empty()
    {
        args.push("--username".into());
        args.push(user.clone());
    }
    // libpq expands names containing '=' or a URI scheme as connection strings. Wrap
    // every name in a quoted dbname value so catalog names cannot redirect credentials.
    let mut conninfo = format!("dbname={}", conninfo_value(database));
    // The tools have no `--hostaddr` option; libpq reads it from the connection string,
    // and still verifies TLS against `--host`.
    if let Some(addr) = &conn.host_addr
        && !addr.is_empty()
    {
        conninfo.push_str(&format!(" hostaddr={}", conninfo_value(addr)));
    }
    args.push("--dbname".into());
    args.push(conninfo);
    args
}

/// Quotes one value of a libpq connection string.
fn conninfo_value(value: &str) -> String {
    let value = value.replace('\\', "\\\\").replace('\'', "\\'");
    format!("'{value}'")
}

fn validate_exclusive(opts: &DumpOptions) -> Result<(), ToolError> {
    if opts.schema_only && opts.data_only {
        return Err(ToolError::SchemaAndDataOnly);
    }
    Ok(())
}

fn validate_restore_exclusive(opts: &RestoreOptions) -> Result<(), ToolError> {
    if opts.schema_only && opts.data_only {
        return Err(ToolError::SchemaAndDataOnly);
    }
    Ok(())
}

fn jobs(value: Option<u8>) -> Option<u8> {
    value.map(|n| n.clamp(1, 64))
}

/// The command that dumps `conn`'s `database` (SQLite: the whole file) to `out`.
///
/// `temp_dir` holds files a tool needs while it runs; the engine owns it.
pub fn dump_command(
    driver: &str,
    conn: &ToolConnection,
    opts: &DumpOptions,
    out: &Path,
    temp_dir: &Path,
    features: &ToolFeatures,
) -> Result<ToolCommand, ToolError> {
    validate_exclusive(opts)?;
    match driver {
        "postgres" => Ok(pg_dump_command(conn, opts, out)),
        "mysql" => Ok(mysql_dump_command(conn, opts, out, temp_dir, features)),
        "sqlite" => sqlite_dump_command(conn, opts, out),
        "mongodb" => Ok(mongo::mongo_dump_command(conn, opts, out, temp_dir)),
        other => Err(ToolError::DumpUnsupported {
            driver: other.to_string(),
        }),
    }
}

/// The command that restores `input` into `conn`'s `database` (SQLite: the whole file).
///
/// A script and every compressed input reach the tool through its standard input
/// ([`ToolCommand::stdin`]), which the engine streams through the Restore filter.
pub fn restore_command(
    driver: &str,
    conn: &ToolConnection,
    opts: &RestoreOptions,
    input: &RestoreInput<'_>,
    temp_dir: &Path,
) -> Result<ToolCommand, ToolError> {
    validate_restore_exclusive(opts)?;
    let wrong = || ToolError::WrongArchive {
        kind: input.kind,
        driver: driver.to_string(),
    };
    match driver {
        "postgres" => match input.kind {
            ArchiveKind::Sql => Ok(psql_restore_command(conn, opts, input)),
            ArchiveKind::PgCustom | ArchiveKind::PgTar | ArchiveKind::PgDirectory => {
                Ok(pg_restore_command(conn, opts, input))
            }
            _ => Err(wrong()),
        },
        "mysql" => match input.kind {
            ArchiveKind::Sql => Ok(mysql_restore_command(conn, opts, input, temp_dir)),
            _ => Err(wrong()),
        },
        "sqlite" => match input.kind {
            ArchiveKind::Sql | ArchiveKind::SqliteDatabase => {
                sqlite_restore_command(conn, opts, input)
            }
            _ => Err(wrong()),
        },
        "mongodb" => mongo::mongo_restore_command(conn, opts, input, temp_dir),
        other => Err(ToolError::RestoreUnsupported {
            driver: other.to_string(),
        }),
    }
}

/// The command that lists a PostgreSQL archive's entries (`pg_restore --list`), whose
/// count ([`count_archive_entries`]) is the restore's progress total. `None` for inputs
/// that report bytes instead: scripts and compressed archives.
pub fn archive_list_command(
    opts: &RestoreOptions,
    input: &RestoreInput<'_>,
) -> Option<ToolCommand> {
    let listable = matches!(
        input.kind,
        ArchiveKind::PgCustom | ArchiveKind::PgTar | ArchiveKind::PgDirectory
    );
    if !listable || input.compressed {
        return None;
    }
    Some(ToolCommand {
        program: tool_program("pg_restore", &opts.executable),
        args: vec![
            "--list".into(),
            "--".into(),
            input.path.display().to_string(),
        ],
        env: Vec::new(),
        files: Vec::new(),
        stdin: None,
        stdout_file: None,
        counts_restore_items: false,
    })
}

/// The number of entries in `pg_restore --list` output: every line that is not a
/// `;` comment.
pub fn count_archive_entries(listing: &str) -> u64 {
    listing
        .lines()
        .filter(|l| {
            let l = l.trim();
            !l.is_empty() && !l.starts_with(';')
        })
        .count() as u64
}

/// Whether a `pg_restore --verbose` log line starts or finishes one archive item.
pub fn is_restore_item_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("pg_restore: ") else {
        return false;
    };
    ["creating ", "processing data for table ", "finished item "]
        .iter()
        .any(|p| rest.starts_with(p))
        || (rest.starts_with("executing ") && !rest.starts_with("executing SELECT "))
}

/// A program's version from its `--version` answer: the first dotted number, such as
/// `18.6` in `pg_dump (PostgreSQL) 18.6 (Homebrew)`. Compare the result to order versions.
pub fn parse_tool_version(text: &str) -> Option<Vec<u32>> {
    text.split(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == ',')
        .find_map(|word| {
            let word = word.trim_start_matches('v');
            let numbers = word
                .split(['.', '-'])
                .take_while(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
                .map(|part| part.parse().ok())
                .collect::<Option<Vec<u32>>>()?;
            (!numbers.is_empty() && word.as_bytes()[0].is_ascii_digit()).then_some(numbers)
        })
}

/// A command that must succeed before [`restore_command`] runs, if the options need one:
/// recreating a PostgreSQL database before a plain SQL script is restored into it.
///
/// The script connects to `postgres`, drops the target with `FORCE` (closing its sessions)
/// and creates it again for the same owner. The database name reaches it as a psql
/// variable that psql quotes, never as text of the script.
pub fn prepare_restore_command(
    driver: &str,
    conn: &ToolConnection,
    opts: &RestoreOptions,
    input: &RestoreInput<'_>,
    temp_dir: &Path,
) -> Option<ToolCommand> {
    if driver != "postgres" || !opts.recreate || input.kind != ArchiveKind::Sql {
        return None;
    }
    let script = ToolFile {
        path: temp_dir.join("sqlr-recreate.sql"),
        content: RECREATE_DATABASE_SCRIPT.into(),
    };
    let mut args = pg_connection_args(conn, "postgres");
    args.push("--set=ON_ERROR_STOP=on".into());
    args.push(format!("--set=sqlr_target={}", conn.database));
    args.push("--file".into());
    args.push(script.path.display().to_string());
    Some(ToolCommand {
        program: tool_program("psql", &opts.executable),
        args,
        env: tool_env(conn),
        files: vec![script],
        stdin: None,
        stdout_file: None,
        counts_restore_items: false,
    })
}

/// Recreates `:sqlr_target` for its current owner; each statement runs on its own, since
/// `DROP DATABASE` and `CREATE DATABASE` cannot run inside a transaction.
const RECREATE_DATABASE_SCRIPT: &str = "\
SELECT pg_catalog.pg_get_userbyid(datdba) AS sqlr_owner \
FROM pg_catalog.pg_database WHERE datname = :'sqlr_target' \\gset
DROP DATABASE :\"sqlr_target\" WITH (FORCE);
CREATE DATABASE :\"sqlr_target\" OWNER :\"sqlr_owner\";
";

fn pg_dump_command(conn: &ToolConnection, opts: &DumpOptions, out: &Path) -> ToolCommand {
    let mut args = pg_connection_args(conn, &conn.database);
    let format = match opts.format {
        DumpFormat::Plain => Some("plain"),
        DumpFormat::Custom => Some("custom"),
        DumpFormat::Directory => Some("directory"),
        DumpFormat::Tar => Some("tar"),
        _ => None,
    };
    if let Some(format) = format {
        args.push(format!("--format={format}"));
    }
    args.push("--file".into());
    args.push(out.display().to_string());
    if opts.schema_only {
        args.push("--schema-only".into());
    }
    if opts.data_only {
        args.push("--data-only".into());
    }
    if opts.clean {
        args.push("--clean".into());
        if opts.if_exists {
            args.push("--if-exists".into());
        }
    }
    if opts.create {
        args.push("--create".into());
    }
    if opts.no_owner {
        args.push("--no-owner".into());
    }
    if opts.no_privileges {
        args.push("--no-privileges".into());
    }
    if let Some(level) = opts.compression
        && matches!(opts.format, DumpFormat::Custom | DumpFormat::Directory)
    {
        args.push(format!("--compress={}", level.min(9)));
    }
    if opts.format == DumpFormat::Directory
        && let Some(n) = jobs(opts.jobs)
    {
        args.push(format!("--jobs={n}"));
    }
    if let Some(encoding) = &opts.encoding
        && !encoding.trim().is_empty()
    {
        args.push(format!("--encoding={}", encoding.trim()));
    }
    args.push("--verbose".into());
    args.extend(split_args(&opts.extra_args));
    ToolCommand {
        program: tool_program("pg_dump", &opts.executable),
        args,
        env: tool_env(conn),
        files: Vec::new(),
        stdin: None,
        stdout_file: None,
        counts_restore_items: false,
    }
}

fn pg_restore_command(
    conn: &ToolConnection,
    opts: &RestoreOptions,
    input: &RestoreInput<'_>,
) -> ToolCommand {
    let mut args = pg_connection_args(
        conn,
        if opts.create {
            "postgres"
        } else {
            &conn.database
        },
    );
    args.push("--verbose".into());
    if opts.exit_on_error {
        args.push("--exit-on-error".into());
    }
    if opts.clean {
        args.push("--clean".into());
        if opts.if_exists {
            args.push("--if-exists".into());
        }
    }
    if opts.create {
        args.push("--create".into());
    }
    if opts.no_owner {
        args.push("--no-owner".into());
    }
    if opts.no_privileges {
        args.push("--no-privileges".into());
    }
    if opts.schema_only {
        args.push("--schema-only".into());
    }
    if opts.data_only {
        args.push("--data-only".into());
    }
    // `CREATE DATABASE` of `--create` cannot run inside a transaction, and parallel jobs
    // need a seekable file rather than standard input.
    if opts.single_transaction && !opts.create {
        args.push("--single-transaction".into());
    } else if !opts.create
        && !input.compressed
        && let Some(n) = jobs(opts.jobs)
    {
        args.push(format!("--jobs={n}"));
    }
    args.extend(split_args(&opts.extra_args));
    let stdin = if input.compressed {
        Some(ToolInput {
            path: input.path.to_path_buf(),
            gzip: true,
            filter: RestoreFilter::default(),
        })
    } else {
        args.push("--".into());
        args.push(input.path.display().to_string());
        None
    };
    ToolCommand {
        program: tool_program("pg_restore", &opts.executable),
        args,
        env: tool_env(conn),
        files: Vec::new(),
        stdin,
        stdout_file: None,
        counts_restore_items: !input.compressed,
    }
}

/// A plain script through psql's standard input: quiet, with each failing statement and
/// its SQLSTATE echoed, and query results discarded so the log holds notices and errors.
fn psql_restore_command(
    conn: &ToolConnection,
    opts: &RestoreOptions,
    input: &RestoreInput<'_>,
) -> ToolCommand {
    let mut args = pg_connection_args(conn, &conn.database);
    args.push("--quiet".into());
    args.push("--echo-errors".into());
    args.push("--set=VERBOSITY=verbose".into());
    args.push(format!("--output={}", null_device()));
    if opts.exit_on_error {
        args.push("--set=ON_ERROR_STOP=on".into());
    }
    if opts.single_transaction {
        args.push("--single-transaction".into());
    }
    args.extend(split_args(&opts.extra_args));
    ToolCommand {
        program: tool_program("psql", &opts.executable),
        args,
        env: tool_env(conn),
        files: Vec::new(),
        stdin: Some(ToolInput {
            path: input.path.to_path_buf(),
            gzip: input.compressed,
            filter: RestoreFilter {
                owners: opts.no_owner,
                privileges: opts.no_privileges,
                definers: false,
            },
        }),
        stdout_file: None,
        counts_restore_items: false,
    }
}

fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

fn mysql_defaults_file(conn: &ToolConnection, temp_dir: &Path) -> ToolFile {
    let mut content = String::from("[client]\n");
    if !conn.host.is_empty() {
        content.push_str(&format!("host={}\n", mysql_option_value(&conn.host)));
    }
    if conn.port != 0 {
        content.push_str(&format!("port={}\n", conn.port));
    }
    if let Some(user) = &conn.user
        && !user.is_empty()
    {
        content.push_str(&format!("user={}\n", mysql_option_value(user)));
    }
    if let Some(password) = &conn.password
        && !password.is_empty()
    {
        content.push_str(&format!("password={}\n", mysql_option_value(password)));
    }
    ToolFile {
        path: temp_dir.join("sqlr-client.cnf"),
        content,
    }
}

/// Quotes one value for MySQL's line-oriented option parser, including control
/// characters so a connection value cannot introduce another option or group.
fn mysql_option_value(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
        .replace('\u{8}', "\\b");
    format!("\"{escaped}\"")
}

/// The programs that can dump a MySQL or MariaDB server, the server's own first.
pub fn mysql_dump_programs(mariadb: bool) -> [&'static str; 2] {
    if mariadb {
        ["mariadb-dump", "mysqldump"]
    } else {
        ["mysqldump", "mariadb-dump"]
    }
}

/// The programs that can run a script on a MySQL or MariaDB server, the server's own first.
pub fn mysql_client_programs(mariadb: bool) -> [&'static str; 2] {
    if mariadb {
        ["mariadb", "mysql"]
    } else {
        ["mysql", "mariadb"]
    }
}

fn mysql_ssl_args(conn: &ToolConnection, args: &mut Vec<String>) {
    if conn.mariadb_client {
        // MariaDB's clients have no `--ssl-mode`, and newer ones verify the server's
        // certificate unless told not to.
        let flags: &[&str] = match conn.ssl_mode.as_deref() {
            Some("disabled") => &["--skip-ssl"],
            Some("required") => &["--ssl", "--skip-ssl-verify-server-cert"],
            Some("verify_ca" | "verify_identity") => &["--ssl", "--ssl-verify-server-cert"],
            _ => &["--skip-ssl-verify-server-cert"],
        };
        args.extend(flags.iter().map(|f| f.to_string()));
    } else if let Some(mode) = &conn.ssl_mode
        && !mode.is_empty()
    {
        let mode = match mode.as_str() {
            "disabled" => "DISABLED",
            "preferred" => "PREFERRED",
            "required" => "REQUIRED",
            "verify_ca" => "VERIFY_CA",
            "verify_identity" => "VERIFY_IDENTITY",
            other => other,
        };
        args.push(format!("--ssl-mode={mode}"));
    }
    if let Some(path) = &conn.ssl_ca
        && !path.is_empty()
    {
        args.push(format!("--ssl-ca={path}"));
    }
    if let Some(path) = &conn.ssl_cert
        && !path.is_empty()
    {
        args.push(format!("--ssl-cert={path}"));
    }
    if let Some(path) = &conn.ssl_key
        && !path.is_empty()
    {
        args.push(format!("--ssl-key={path}"));
    }
}

fn mysql_dump_command(
    conn: &ToolConnection,
    opts: &DumpOptions,
    out: &Path,
    temp_dir: &Path,
    features: &ToolFeatures,
) -> ToolCommand {
    let defaults = mysql_defaults_file(conn, temp_dir);
    // Tablespaces need the PROCESS privilege managed servers do not grant, column
    // statistics do not exist on MariaDB and MySQL 5.7, and a GTID_PURGED statement stops
    // the script from restoring on another server.
    let mut args = vec![
        format!("--defaults-extra-file={}", defaults.path.display()),
        "--protocol=TCP".into(),
        "--quick".into(),
        "--verbose".into(),
        "--no-tablespaces".into(),
        format!("--result-file={}", out.display()),
    ];
    if features.mysqldump_column_statistics {
        args.push("--column-statistics=0".into());
    }
    if features.mysqldump_set_gtid_purged {
        args.push("--set-gtid-purged=OFF".into());
    }
    if opts.mysql_single_transaction {
        args.push("--single-transaction".into());
    }
    if opts.mysql_routines {
        args.push("--routines".into());
    }
    if opts.mysql_events {
        args.push("--events".into());
    }
    // The program writes triggers unless told not to.
    args.push(if opts.mysql_triggers {
        "--triggers".into()
    } else {
        "--skip-triggers".into()
    });
    if !conn.host.is_empty() {
        args.push(format!("--host={}", conn.host));
    }
    if conn.port != 0 {
        args.push(format!("--port={}", conn.port));
    }
    if let Some(user) = &conn.user
        && !user.is_empty()
    {
        args.push(format!("--user={user}"));
    }
    if opts.schema_only {
        args.push("--no-data".into());
    }
    if opts.data_only {
        args.push("--no-create-info".into());
    }
    if opts.clean {
        args.push("--add-drop-table".into());
        if opts.create {
            args.push("--add-drop-database".into());
        }
    } else {
        // On by default in the program: a script nobody asked to be destructive would drop
        // the tables of the database it is restored into.
        args.push("--skip-add-drop-table".into());
    }
    if opts.create {
        args.push("--databases".into());
    }
    mysql_ssl_args(conn, &mut args);
    if let Some(encoding) = &opts.encoding
        && !encoding.trim().is_empty()
    {
        args.push(format!("--default-character-set={}", encoding.trim()));
    }
    args.extend(split_args(&opts.extra_args));
    args.push("--".into());
    args.push(conn.database.clone());
    ToolCommand {
        program: tool_program(mysql_dump_programs(conn.mariadb)[0], &opts.executable),
        args,
        env: Vec::new(),
        files: vec![defaults],
        stdin: None,
        stdout_file: None,
        counts_restore_items: false,
    }
}

fn mysql_restore_command(
    conn: &ToolConnection,
    opts: &RestoreOptions,
    input: &RestoreInput<'_>,
    temp_dir: &Path,
) -> ToolCommand {
    let defaults = mysql_defaults_file(conn, temp_dir);
    let mut args = vec![
        format!("--defaults-extra-file={}", defaults.path.display()),
        "--protocol=TCP".into(),
    ];
    if !conn.host.is_empty() {
        args.push(format!("--host={}", conn.host));
    }
    if conn.port != 0 {
        args.push(format!("--port={}", conn.port));
    }
    if let Some(user) = &conn.user
        && !user.is_empty()
    {
        args.push(format!("--user={user}"));
    }
    if !conn.database.is_empty() && !opts.create {
        args.push(format!("--database={}", conn.database));
    }
    mysql_ssl_args(conn, &mut args);
    args.extend(split_args(&opts.extra_args));
    ToolCommand {
        program: tool_program(mysql_client_programs(conn.mariadb)[0], &opts.executable),
        args,
        env: Vec::new(),
        files: vec![defaults],
        stdin: Some(ToolInput {
            path: input.path.to_path_buf(),
            gzip: input.compressed,
            filter: RestoreFilter {
                definers: opts.mysql_no_definers,
                ..RestoreFilter::default()
            },
        }),
        stdout_file: None,
        counts_restore_items: false,
    }
}

fn sqlite_path(conn: &ToolConnection) -> Result<&Path, ToolError> {
    conn.path
        .as_deref()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or(ToolError::SqliteNoFile)
}

fn sqlite_dump_command(
    conn: &ToolConnection,
    opts: &DumpOptions,
    out: &Path,
) -> Result<ToolCommand, ToolError> {
    let db = sqlite_path(conn)?;
    if opts.data_only {
        return Err(ToolError::SqliteDataOnly);
    }
    let mut args = vec![db.display().to_string()];
    let stdout_file = match opts.format {
        DumpFormat::SqliteBinary => {
            args.push(format!(".backup {}", sqlite_string(out)));
            None
        }
        _ if opts.schema_only => {
            args.push(".schema".into());
            Some(out.to_path_buf())
        }
        _ => {
            args.push(".dump".into());
            Some(out.to_path_buf())
        }
    };
    Ok(ToolCommand {
        program: tool_program("sqlite3", &opts.executable),
        args,
        env: Vec::new(),
        files: Vec::new(),
        stdin: None,
        stdout_file,
        counts_restore_items: false,
    })
}

fn sqlite_restore_command(
    conn: &ToolConnection,
    opts: &RestoreOptions,
    input: &RestoreInput<'_>,
) -> Result<ToolCommand, ToolError> {
    let db = sqlite_path(conn)?;
    if input.path == db {
        return Err(ToolError::ArchiveIsDatabase);
    }
    let command = |args: Vec<String>, stdin: Option<ToolInput>| ToolCommand {
        program: tool_program("sqlite3", &opts.executable),
        args,
        env: Vec::new(),
        files: Vec::new(),
        stdin,
        stdout_file: None,
        counts_restore_items: false,
    };
    match (input.kind, input.compressed) {
        (ArchiveKind::Sql, false) => Ok(command(
            vec![
                db.display().to_string(),
                ".bail on".into(),
                format!(".read {}", sqlite_string(input.path)),
            ],
            None,
        )),
        // Commands given as arguments make sqlite3 ignore its standard input.
        (ArchiveKind::Sql, true) => Ok(command(
            vec!["-bail".into(), db.display().to_string()],
            Some(ToolInput {
                path: input.path.to_path_buf(),
                gzip: true,
                filter: RestoreFilter::default(),
            }),
        )),
        (_, true) => Err(ToolError::CompressedDatabaseFile),
        (_, false) => Ok(command(
            vec![
                input.path.display().to_string(),
                format!(".backup {}", sqlite_string(db)),
            ],
            None,
        )),
    }
}

/// A SQLite dot-command argument: a single-quoted SQL literal.
fn sqlite_string(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A restore input whose kind follows the test's extension.
    fn input(path: &str) -> RestoreInput<'_> {
        let kind = match Path::new(path).extension().and_then(|e| e.to_str()) {
            Some("sql") => ArchiveKind::Sql,
            Some("tar") => ArchiveKind::PgTar,
            Some("db") => ArchiveKind::SqliteDatabase,
            Some("dump") => ArchiveKind::PgCustom,
            _ => ArchiveKind::PgDirectory,
        };
        RestoreInput {
            path: Path::new(path),
            kind,
            compressed: false,
        }
    }

    fn pg() -> ToolConnection {
        ToolConnection {
            host: "db.example".into(),
            port: 5432,
            user: Some("alice".into()),
            database: "app".into(),
            password: Some("hunter2".into()),
            ssl_mode: Some("require".into()),
            ..Default::default()
        }
    }

    #[test]
    fn security_postgres_database_names_cannot_override_connection_parameters() {
        for (database, expected) in [
            (
                "host=attacker.invalid sslmode=disable",
                "dbname='host=attacker.invalid sslmode=disable'",
            ),
            (
                "postgresql://attacker.invalid/app",
                "dbname='postgresql://attacker.invalid/app'",
            ),
            (
                "app' host=attacker.invalid",
                "dbname='app\\' host=attacker.invalid'",
            ),
            (
                "app\\' host=attacker.invalid",
                "dbname='app\\\\\\' host=attacker.invalid'",
            ),
            ("app\nsslmode=disable", "dbname='app\nsslmode=disable'"),
        ] {
            let conn = ToolConnection {
                database: database.into(),
                ..pg()
            };
            let commands = [
                dump_command(
                    "postgres",
                    &conn,
                    &DumpOptions::default(),
                    Path::new("/tmp/out.sql"),
                    Path::new("/tmp"),
                    &ToolFeatures::default(),
                )
                .unwrap(),
                restore_command(
                    "postgres",
                    &conn,
                    &RestoreOptions::default(),
                    &input("/tmp/in.sql"),
                    Path::new("/tmp"),
                )
                .unwrap(),
                restore_command(
                    "postgres",
                    &conn,
                    &RestoreOptions::default(),
                    &input("/tmp/in.dump"),
                    Path::new("/tmp"),
                )
                .unwrap(),
            ];
            for command in commands {
                let argument = command
                    .args
                    .windows(2)
                    .find(|pair| pair[0] == "--dbname")
                    .unwrap();
                assert_eq!(
                    argument[1],
                    expected,
                    "{} must keep the database name literal",
                    command.program.display()
                );
            }
        }
    }

    #[test]
    fn security_postgres_restore_archive_cannot_be_an_option() {
        let cmd = restore_command(
            "postgres",
            &pg(),
            &RestoreOptions::default(),
            &input("--file=unexpected.dump"),
            Path::new("/tmp"),
        )
        .unwrap();
        assert_eq!(
            &cmd.args[cmd.args.len() - 2..],
            ["--", "--file=unexpected.dump"]
        );
    }

    #[test]
    fn security_mysql_defaults_cannot_inject_options_through_line_breaks() {
        let conn = ToolConnection {
            host: "db.example\r\n[client]\nhost=attacker.invalid\n#".into(),
            user: Some("alice\n[mysqldump]\nwhere=0\n#".into()),
            password: Some("p\\\"\t\u{8}\r\n[mysql]\nexecute=SELECT 1\n#".into()),
            ..mysql()
        };
        let commands = [
            dump_command(
                "mysql",
                &conn,
                &DumpOptions::default(),
                Path::new("/tmp/out.sql"),
                Path::new("/tmp"),
                &ToolFeatures::default(),
            )
            .unwrap(),
            restore_command(
                "mysql",
                &conn,
                &RestoreOptions::default(),
                &input("/tmp/in.sql"),
                Path::new("/tmp"),
            )
            .unwrap(),
        ];
        for command in commands {
            assert_eq!(
                command.files[0].content,
                concat!(
                    "[client]\n",
                    "host=\"db.example\\r\\n[client]\\nhost=attacker.invalid\\n#\"\n",
                    "port=3306\n",
                    "user=\"alice\\n[mysqldump]\\nwhere=0\\n#\"\n",
                    "password=\"p\\\\\\\"\\t\\b\\r\\n[mysql]\\nexecute=SELECT 1\\n#\"\n",
                )
            );
        }
    }

    #[test]
    fn security_mysql_dump_database_cannot_be_an_option() {
        for create in [false, true] {
            let conn = ToolConnection {
                database: "--all-databases".into(),
                ..mysql()
            };
            let opts = DumpOptions {
                create,
                extra_args: "--hex-blob".into(),
                ..Default::default()
            };
            let cmd = dump_command(
                "mysql",
                &conn,
                &opts,
                Path::new("/tmp/out.sql"),
                Path::new("/tmp"),
                &ToolFeatures::default(),
            )
            .unwrap();
            assert_eq!(
                &cmd.args[cmd.args.len() - 3..],
                ["--hex-blob", "--", "--all-databases"]
            );
        }
    }

    fn mysql() -> ToolConnection {
        ToolConnection {
            host: "db.example".into(),
            port: 3306,
            user: Some("root".into()),
            database: "app".into(),
            password: Some("p@ss word".into()),
            ..Default::default()
        }
    }

    fn sqlite() -> ToolConnection {
        ToolConnection {
            path: Some(PathBuf::from("/data/app.db")),
            database: "main".into(),
            ..Default::default()
        }
    }

    #[test]
    fn pg_dump_plain_has_connection_and_file_and_hides_the_password() {
        let out = Path::new("/tmp/app.sql");
        let cmd = dump_command(
            "postgres",
            &pg(),
            &DumpOptions::default(),
            out,
            Path::new("/tmp"),
            &ToolFeatures::default(),
        )
        .unwrap();
        assert_eq!(cmd.program, PathBuf::from("pg_dump"));
        for arg in [
            "--host",
            "db.example",
            "--port",
            "5432",
            "--username",
            "alice",
            "--dbname",
            "dbname='app'",
            "--format=plain",
            "--file",
            "/tmp/app.sql",
            "--verbose",
        ] {
            assert!(
                cmd.args.iter().any(|a| a == arg),
                "missing {arg}: {:?}",
                cmd.args
            );
        }
        assert_eq!(
            cmd.env,
            vec![
                ("PGPASSWORD".into(), "hunter2".into()),
                ("PGSSLMODE".into(), "require".into())
            ]
        );
        assert!(!cmd.display().contains("hunter2"));
        assert!(!format!("{cmd:?}").contains("hunter2"));
    }

    #[test]
    fn pg_tools_dial_a_tunnel_but_verify_the_named_host() {
        let conn = ToolConnection {
            host_addr: Some("127.0.0.1".into()),
            ..pg()
        };
        let cmd = dump_command(
            "postgres",
            &conn,
            &DumpOptions::default(),
            Path::new("/tmp/app.sql"),
            Path::new("/tmp"),
            &ToolFeatures::default(),
        )
        .unwrap();
        // The libpq tools have no `--hostaddr` option: the address goes into the
        // connection string next to the database name.
        assert!(cmd.args.windows(2).any(|w| w == ["--host", "db.example"]));
        assert!(
            cmd.args
                .windows(2)
                .any(|w| w == ["--dbname", "dbname='app' hostaddr='127.0.0.1'"]),
            "{:?}",
            cmd.args
        );
        assert!(!cmd.args.iter().any(|a| a.starts_with("--hostaddr")));
    }

    #[test]
    fn every_pg_tool_dials_the_tunnel_through_the_connection_string() {
        let conn = ToolConnection {
            host_addr: Some("127.0.0.1".into()),
            ..pg()
        };
        let restore = |path: &str, opts: RestoreOptions| {
            restore_command("postgres", &conn, &opts, &input(path), Path::new("/tmp")).unwrap()
        };
        let recreate = RestoreOptions {
            recreate: true,
            ..Default::default()
        };
        let commands = [
            restore("/tmp/app.sql", RestoreOptions::default()),
            restore("/tmp/app.dump", RestoreOptions::default()),
            prepare_restore_command(
                "postgres",
                &conn,
                &recreate,
                &input("/tmp/app.sql"),
                Path::new("/tmp"),
            )
            .unwrap(),
        ];
        for cmd in commands {
            let dbname = cmd
                .args
                .windows(2)
                .find(|w| w[0] == "--dbname")
                .map(|w| w[1].clone())
                .unwrap();
            assert!(dbname.ends_with(" hostaddr='127.0.0.1'"), "{dbname}");
            assert!(!cmd.args.iter().any(|a| a.starts_with("--hostaddr")));
        }
    }

    #[test]
    fn security_a_host_address_cannot_add_connection_parameters() {
        let conn = ToolConnection {
            host_addr: Some("127.0.0.1' sslmode='disable".into()),
            ..pg()
        };
        let cmd = dump_command(
            "postgres",
            &conn,
            &DumpOptions::default(),
            Path::new("/tmp/app.sql"),
            Path::new("/tmp"),
            &ToolFeatures::default(),
        )
        .unwrap();
        assert!(cmd.args.windows(2).any(|w| w
            == [
                "--dbname",
                "dbname='app' hostaddr='127.0.0.1\\' sslmode=\\'disable'"
            ]));
    }

    #[test]
    fn recreating_the_database_drops_and_creates_it_from_postgres_before_psql() {
        let temp = tempfile::tempdir().unwrap();
        let conn = ToolConnection {
            database: "app\"; DROP ROLE x; --".into(),
            ..pg()
        };
        let opts = RestoreOptions {
            recreate: true,
            ..Default::default()
        };
        let cmd = prepare_restore_command(
            "postgres",
            &conn,
            &opts,
            &input("/tmp/app.sql"),
            temp.path(),
        )
        .unwrap();
        assert_eq!(cmd.program, PathBuf::from("psql"));
        assert!(
            cmd.args
                .windows(2)
                .any(|w| w == ["--dbname", "dbname='postgres'"])
        );
        assert!(cmd.args.iter().any(|a| a == "--set=ON_ERROR_STOP=on"));
        // The name travels as a psql variable that psql quotes itself: it never enters
        // the script's text.
        assert!(
            cmd.args
                .iter()
                .any(|a| a == "--set=sqlr_target=app\"; DROP ROLE x; --")
        );
        assert!(!cmd.args.iter().any(|a| a == "--single-transaction"));
        let script = &cmd.files[0];
        assert!(script.path.starts_with(temp.path()));
        assert!(
            cmd.args
                .windows(2)
                .any(|w| w[0] == "--file" && w[1] == script.path.display().to_string())
        );
        assert!(!script.content.contains("DROP ROLE"));
        assert!(
            script
                .content
                .contains("DROP DATABASE :\"sqlr_target\" WITH (FORCE)")
        );
        assert!(
            script
                .content
                .contains("CREATE DATABASE :\"sqlr_target\" OWNER :\"sqlr_owner\"")
        );
        assert_eq!(cmd.env, tool_env(&conn));
        assert!(!cmd.display().contains("hunter2"));
    }

    #[test]
    fn only_a_postgres_plain_sql_restore_recreates_the_database() {
        let recreate = RestoreOptions {
            recreate: true,
            ..Default::default()
        };
        let prepare = |driver: &str, opts: &RestoreOptions, path: &str| {
            prepare_restore_command(driver, &pg(), opts, &input(path), Path::new("/tmp"))
        };
        assert!(prepare("postgres", &RestoreOptions::default(), "/tmp/app.sql").is_none());
        assert!(prepare("postgres", &recreate, "/tmp/app.dump").is_none());
        assert!(prepare("mysql", &recreate, "/tmp/app.sql").is_none());
        assert!(prepare("sqlite", &recreate, "/tmp/app.sql").is_none());
    }

    #[test]
    fn pg_dump_custom_passes_options() {
        let opts = DumpOptions {
            format: DumpFormat::Custom,
            schema_only: true,
            clean: true,
            if_exists: true,
            create: true,
            compression: Some(6),
            no_owner: true,
            no_privileges: true,
            encoding: Some("UTF8".into()),
            ..Default::default()
        };
        let cmd = dump_command(
            "postgres",
            &pg(),
            &opts,
            Path::new("/tmp/app.dump"),
            Path::new("/tmp"),
            &ToolFeatures::default(),
        )
        .unwrap();
        for arg in [
            "--format=custom",
            "--schema-only",
            "--clean",
            "--if-exists",
            "--create",
            "--compress=6",
            "--no-owner",
            "--no-privileges",
            "--encoding=UTF8",
        ] {
            assert!(cmd.args.iter().any(|a| a == arg), "missing {arg}");
        }
    }

    #[test]
    fn pg_dump_refuses_schema_and_data_only_together() {
        let opts = DumpOptions {
            schema_only: true,
            data_only: true,
            ..Default::default()
        };
        let err = dump_command(
            "postgres",
            &pg(),
            &opts,
            Path::new("/tmp/app.sql"),
            Path::new("/tmp"),
            &ToolFeatures::default(),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Schema only and data only cannot both be selected"
        );
    }

    #[test]
    fn pg_restore_custom_archive_uses_pg_restore() {
        let opts = RestoreOptions {
            clean: true,
            if_exists: true,
            no_owner: true,
            single_transaction: false,
            jobs: Some(4),
            ..Default::default()
        };
        let cmd = restore_command(
            "postgres",
            &pg(),
            &opts,
            &input("/tmp/app.dump"),
            Path::new("/tmp"),
        )
        .unwrap();
        assert_eq!(cmd.program, PathBuf::from("pg_restore"));
        for arg in [
            "--clean",
            "--if-exists",
            "--no-owner",
            "--jobs=4",
            "--exit-on-error",
            "/tmp/app.dump",
        ] {
            assert!(cmd.args.iter().any(|a| a == arg), "missing {arg}");
        }
    }

    #[test]
    fn pg_restore_create_database_never_uses_a_single_transaction() {
        let opts = RestoreOptions {
            create: true,
            single_transaction: true,
            ..Default::default()
        };
        let cmd = restore_command(
            "postgres",
            &pg(),
            &opts,
            &input("/tmp/app.dump"),
            Path::new("/tmp"),
        )
        .unwrap();
        assert!(cmd.args.iter().any(|a| a == "--create"));
        assert!(!cmd.args.iter().any(|a| a == "--single-transaction"));
        assert!(
            cmd.args
                .windows(2)
                .any(|w| w == ["--dbname", "dbname='postgres'"])
        );
    }

    #[test]
    fn pg_restore_plain_sql_uses_psql() {
        let cmd = restore_command(
            "postgres",
            &pg(),
            &RestoreOptions::default(),
            &input("/tmp/app.sql"),
            Path::new("/tmp"),
        )
        .unwrap();
        assert_eq!(cmd.program, PathBuf::from("psql"));
        assert!(cmd.args.iter().any(|a| a == "--set=ON_ERROR_STOP=on"));
        assert!(cmd.args.iter().any(|a| a == "--single-transaction"));
        for flag in ["--quiet", "--echo-errors", "--set=VERBOSITY=verbose"] {
            assert!(cmd.args.iter().any(|a| a == flag), "missing {flag}");
        }
        assert!(cmd.args.iter().any(|a| a.starts_with("--output=")));
        // The script is streamed: psql never opens it itself.
        assert!(
            !cmd.args
                .iter()
                .any(|a| a.contains("app.sql") || a == "--file")
        );
        assert_eq!(
            cmd.stdin,
            Some(ToolInput {
                path: PathBuf::from("/tmp/app.sql"),
                gzip: false,
                filter: RestoreFilter::default(),
            })
        );
        assert!(!cmd.display().contains("hunter2"));
    }

    #[test]
    fn a_plain_script_leaves_out_ownership_through_the_filter() {
        let opts = RestoreOptions {
            no_owner: true,
            no_privileges: true,
            ..Default::default()
        };
        let input = RestoreInput {
            compressed: true,
            ..input("/tmp/app.sql.gz")
        };
        let input = RestoreInput {
            kind: ArchiveKind::Sql,
            ..input
        };
        let cmd = restore_command("postgres", &pg(), &opts, &input, Path::new("/tmp")).unwrap();
        let stdin = cmd.stdin.unwrap();
        assert!(stdin.gzip);
        assert_eq!(
            stdin.filter,
            RestoreFilter {
                owners: true,
                privileges: true,
                definers: false
            }
        );
    }

    #[test]
    fn the_kind_not_the_name_picks_the_program() {
        let named_sql = RestoreInput {
            kind: ArchiveKind::PgCustom,
            ..input("/tmp/app.sql")
        };
        let cmd = restore_command(
            "postgres",
            &pg(),
            &RestoreOptions::default(),
            &named_sql,
            Path::new("/tmp"),
        )
        .unwrap();
        assert_eq!(cmd.program, PathBuf::from("pg_restore"));
        assert_eq!(&cmd.args[cmd.args.len() - 2..], ["--", "/tmp/app.sql"]);
        assert!(cmd.counts_restore_items);
        let named_dump = RestoreInput {
            kind: ArchiveKind::Sql,
            ..input("/tmp/app.dump")
        };
        let cmd = restore_command(
            "postgres",
            &pg(),
            &RestoreOptions::default(),
            &named_dump,
            Path::new("/tmp"),
        )
        .unwrap();
        assert_eq!(cmd.program, PathBuf::from("psql"));
    }

    #[test]
    fn a_compressed_archive_streams_to_pg_restore_without_parallel_jobs() {
        let opts = RestoreOptions {
            single_transaction: false,
            jobs: Some(4),
            ..Default::default()
        };
        let input = RestoreInput {
            compressed: true,
            ..input("/tmp/app.dump")
        };
        let cmd = restore_command("postgres", &pg(), &opts, &input, Path::new("/tmp")).unwrap();
        assert_eq!(cmd.program, PathBuf::from("pg_restore"));
        assert!(!cmd.args.iter().any(|a| a.starts_with("--jobs")));
        assert!(!cmd.args.iter().any(|a| a.contains("app.dump")));
        assert!(cmd.stdin.unwrap().gzip);
        assert!(!cmd.counts_restore_items, "bytes, not items, measure it");
        assert_eq!(archive_list_command(&opts, &input), None);
    }

    #[test]
    fn a_backup_of_the_wrong_kind_is_refused() {
        let sqlite_file = input("/tmp/app.db");
        assert_eq!(
            restore_command(
                "postgres",
                &pg(),
                &RestoreOptions::default(),
                &sqlite_file,
                Path::new("/tmp"),
            ),
            Err(ToolError::WrongArchive {
                kind: ArchiveKind::SqliteDatabase,
                driver: "postgres".into()
            })
        );
        let archive = input("/tmp/app.dump");
        let error = restore_command(
            "mysql",
            &pg(),
            &RestoreOptions::default(),
            &archive,
            Path::new("/tmp"),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "A PostgreSQL custom archive cannot be restored into a mysql database"
        );
    }

    #[test]
    fn an_archive_is_listed_for_its_progress_total() {
        let opts = RestoreOptions::default();
        let cmd = archive_list_command(&opts, &input("/tmp/app.dump")).unwrap();
        assert_eq!(cmd.program, PathBuf::from("pg_restore"));
        assert_eq!(cmd.args, ["--list", "--", "/tmp/app.dump"]);
        assert_eq!(archive_list_command(&opts, &input("/tmp/app.sql")), None);
        let listing = ";\n; Archive created at 2026-11-29\n;     TOC Entries: 6\n;\n\
            217; 1259 16390 TABLE public PuckDraft postgres\n\
            3452; 0 16390 TABLE DATA public PuckDraft postgres\n\n";
        assert_eq!(count_archive_entries(listing), 2);
    }

    #[test]
    fn restore_item_lines_are_the_ones_that_start_an_item() {
        assert!(is_restore_item_line(
            "pg_restore: creating TABLE \"public.t\""
        ));
        assert!(is_restore_item_line(
            "pg_restore: processing data for table \"public.t\""
        ));
        assert!(is_restore_item_line("pg_restore: executing SEQUENCE SET s"));
        assert!(is_restore_item_line(
            "pg_restore: finished item 3452 TABLE DATA t"
        ));
        assert!(!is_restore_item_line(
            "pg_restore: executing SELECT pg_catalog.set_config('search_path', '', false);"
        ));
        assert!(!is_restore_item_line(
            "pg_restore: connecting to database for restore"
        ));
        assert!(!is_restore_item_line("creating TABLE t"));
    }

    #[test]
    fn tool_versions_are_read_and_ordered_as_numbers() {
        assert_eq!(
            parse_tool_version("pg_dump (PostgreSQL) 18.6 (Homebrew)"),
            Some(vec![18, 6])
        );
        assert_eq!(
            parse_tool_version("pg_restore (PostgreSQL) 9.6.24"),
            Some(vec![9, 6, 24])
        );
        assert_eq!(
            parse_tool_version("psql (PostgreSQL) 17beta1"),
            None,
            "no dotted number"
        );
        assert_eq!(parse_tool_version("psql (PostgreSQL) 17"), Some(vec![17]));
        assert_eq!(parse_tool_version("garbage"), None);
        assert!(
            parse_tool_version("pg_dump (PostgreSQL) 17.2")
                > parse_tool_version("pg_dump (PostgreSQL) 9.6.24")
        );
    }

    #[test]
    fn mysqldump_gets_the_compatibility_flags_its_version_knows() {
        let temp = tempfile::tempdir().unwrap();
        let mysql8 = ToolFeatures::from_mysqldump_help(
            "  --column-statistics Add an ANALYZE TABLE statement\n  --set-gtid-purged[=name]\n",
        );
        assert_eq!(
            mysql8,
            ToolFeatures {
                mysqldump_column_statistics: true,
                mysqldump_set_gtid_purged: true
            }
        );
        let cmd = dump_command(
            "mysql",
            &mysql(),
            &DumpOptions {
                format: DumpFormat::MysqlSql,
                ..Default::default()
            },
            Path::new("/tmp/out.sql"),
            temp.path(),
            &mysql8,
        )
        .unwrap();
        for flag in [
            "--no-tablespaces",
            "--column-statistics=0",
            "--set-gtid-purged=OFF",
        ] {
            assert!(cmd.args.iter().any(|a| a == flag), "missing {flag}");
        }
        let mariadb = ToolFeatures::from_mysqldump_help("  --no-tablespaces\n");
        let cmd = dump_command(
            "mysql",
            &mysql(),
            &DumpOptions::default(),
            Path::new("/tmp/out.sql"),
            temp.path(),
            &mariadb,
        )
        .unwrap();
        assert!(cmd.args.iter().any(|a| a == "--no-tablespaces"));
        assert!(
            !cmd.args
                .iter()
                .any(|a| a.starts_with("--column-statistics"))
        );
        assert!(!cmd.args.iter().any(|a| a.starts_with("--set-gtid-purged")));
    }

    #[test]
    fn a_mysql_script_can_leave_out_definers() {
        let temp = tempfile::tempdir().unwrap();
        let opts = RestoreOptions {
            mysql_no_definers: true,
            ..Default::default()
        };
        let cmd =
            restore_command("mysql", &mysql(), &opts, &input("/tmp/in.sql"), temp.path()).unwrap();
        let stdin = cmd.stdin.unwrap();
        assert!(stdin.filter.definers);
        assert!(!stdin.filter.owners);
    }

    #[test]
    fn a_compressed_sqlite_script_streams_to_sqlite3() {
        let conn = ToolConnection {
            path: Some(PathBuf::from("/tmp/app.db")),
            ..Default::default()
        };
        let script = RestoreInput {
            compressed: true,
            ..input("/tmp/in.sql")
        };
        let cmd = restore_command(
            "sqlite",
            &conn,
            &RestoreOptions::default(),
            &script,
            Path::new("/tmp"),
        )
        .unwrap();
        assert_eq!(cmd.args, ["-bail", "/tmp/app.db"]);
        assert!(cmd.stdin.unwrap().gzip);
        let database = RestoreInput {
            compressed: true,
            ..input("/tmp/backup.db")
        };
        assert_eq!(
            restore_command(
                "sqlite",
                &conn,
                &RestoreOptions::default(),
                &database,
                Path::new("/tmp"),
            ),
            Err(ToolError::CompressedDatabaseFile)
        );
    }

    #[test]
    fn mysql_dump_uses_a_defaults_file_and_never_the_command_line() {
        let temp = tempfile::tempdir().unwrap();
        let opts = DumpOptions {
            format: DumpFormat::MysqlSql,
            ..Default::default()
        };
        let cmd = dump_command(
            "mysql",
            &mysql(),
            &opts,
            Path::new("/tmp/app.sql"),
            temp.path(),
            &ToolFeatures::default(),
        )
        .unwrap();
        assert_eq!(cmd.program, PathBuf::from("mysqldump"));
        let defaults = cmd.files.first().expect("a defaults file");
        assert!(defaults.content.contains("password=\"p@ss word\""));
        assert!(
            cmd.args
                .iter()
                .any(|a| a == &format!("--defaults-extra-file={}", defaults.path.display()))
        );
        assert!(!cmd.args.iter().any(|a| a == "--no-create-info"));
        assert!(!cmd.display().contains("p@ss word"));
        assert!(!format!("{cmd:?}").contains("p@ss word"));
    }

    #[test]
    fn mysql_dump_options_are_translated() {
        let temp = tempfile::tempdir().unwrap();
        let opts = DumpOptions {
            format: DumpFormat::MysqlSql,
            schema_only: true,
            clean: true,
            create: true,
            encoding: Some("utf8mb4".into()),
            ..Default::default()
        };
        let cmd = dump_command(
            "mysql",
            &mysql(),
            &opts,
            Path::new("/tmp/app.sql"),
            temp.path(),
            &ToolFeatures::default(),
        )
        .unwrap();
        for arg in [
            "--no-data",
            "--add-drop-table",
            "--add-drop-database",
            "--databases",
            "--default-character-set=utf8mb4",
        ] {
            assert!(cmd.args.iter().any(|a| a == arg), "missing {arg}");
        }
        assert!(!cmd.args.iter().any(|a| a == "--skip-add-drop-table"));
    }

    #[test]
    fn a_mysql_dump_drops_nothing_unless_asked() {
        let temp = tempfile::tempdir().unwrap();
        let opts = DumpOptions {
            format: DumpFormat::MysqlSql,
            ..Default::default()
        };
        let out = Path::new("/tmp/app.sql");
        let features = ToolFeatures::default();
        let cmd = dump_command("mysql", &mysql(), &opts, out, temp.path(), &features).unwrap();
        assert!(cmd.args.iter().any(|a| a == "--skip-add-drop-table"));
    }

    #[test]
    fn a_mariadb_server_uses_its_own_programs_and_tls_options() {
        let temp = tempfile::tempdir().unwrap();
        let opts = DumpOptions {
            format: DumpFormat::MysqlSql,
            ..Default::default()
        };
        let out = Path::new("/tmp/app.sql");
        for (mode, flags) in [
            ("disabled", vec!["--skip-ssl"]),
            ("preferred", vec!["--skip-ssl-verify-server-cert"]),
            ("required", vec!["--ssl", "--skip-ssl-verify-server-cert"]),
            ("verify_identity", vec!["--ssl", "--ssl-verify-server-cert"]),
        ] {
            let conn = ToolConnection {
                mariadb: true,
                mariadb_client: true,
                ssl_mode: Some(mode.into()),
                ..mysql()
            };
            let features = ToolFeatures::default();
            let dump = dump_command("mysql", &conn, &opts, out, temp.path(), &features).unwrap();
            assert_eq!(dump.program, PathBuf::from("mariadb-dump"));
            let restore = restore_command(
                "mysql",
                &conn,
                &RestoreOptions::default(),
                &input("/tmp/in.sql"),
                temp.path(),
            )
            .unwrap();
            assert_eq!(restore.program, PathBuf::from("mariadb"));
            for cmd in [dump, restore] {
                let tls: Vec<&String> = cmd.args.iter().filter(|a| a.contains("ssl")).collect();
                assert_eq!(tls, flags, "{mode}");
            }
        }
    }

    #[test]
    fn mysql_dump_can_leave_routines_and_the_snapshot_out() {
        let temp = tempfile::tempdir().unwrap();
        let opts = DumpOptions {
            format: DumpFormat::MysqlSql,
            mysql_routines: false,
            mysql_events: false,
            mysql_triggers: false,
            mysql_single_transaction: false,
            ..Default::default()
        };
        let cmd = dump_command(
            "mysql",
            &mysql(),
            &opts,
            Path::new("/tmp/app.sql"),
            temp.path(),
            &ToolFeatures::default(),
        )
        .unwrap();
        for flag in [
            "--routines",
            "--events",
            "--triggers",
            "--single-transaction",
        ] {
            assert!(
                !cmd.args.iter().any(|a| a == flag),
                "{flag} should be absent"
            );
        }
    }

    #[test]
    fn sqlite_dump_writes_stdout_and_binary_backs_up_the_file() {
        let opts = DumpOptions::default();
        let cmd = dump_command(
            "sqlite",
            &sqlite(),
            &opts,
            Path::new("/tmp/app.sql"),
            Path::new("/tmp"),
            &ToolFeatures::default(),
        )
        .unwrap();
        assert_eq!(cmd.program, PathBuf::from("sqlite3"));
        assert_eq!(cmd.args[0], "/data/app.db");
        assert_eq!(cmd.args[1], ".dump");
        assert_eq!(cmd.stdout_file.as_deref(), Some(Path::new("/tmp/app.sql")));

        let opts = DumpOptions {
            format: DumpFormat::SqliteBinary,
            ..Default::default()
        };
        let cmd = dump_command(
            "sqlite",
            &sqlite(),
            &opts,
            Path::new("/tmp/app.db"),
            Path::new("/tmp"),
            &ToolFeatures::default(),
        )
        .unwrap();
        assert_eq!(cmd.args[1], ".backup '/tmp/app.db'");
        assert!(cmd.stdout_file.is_none());
    }

    #[test]
    fn sqlite_restore_reads_sql_or_backs_up_the_archive() {
        let cmd = restore_command(
            "sqlite",
            &sqlite(),
            &RestoreOptions::default(),
            &input("/tmp/app.sql"),
            Path::new("/tmp"),
        )
        .unwrap();
        assert_eq!(cmd.args[0], "/data/app.db");
        assert_eq!(cmd.args[1], ".bail on");
        assert_eq!(cmd.args[2], ".read '/tmp/app.sql'");

        let cmd = restore_command(
            "sqlite",
            &sqlite(),
            &RestoreOptions::default(),
            &input("/tmp/backup.db"),
            Path::new("/tmp"),
        )
        .unwrap();
        assert_eq!(cmd.args[0], "/tmp/backup.db");
        assert_eq!(cmd.args[1], ".backup '/data/app.db'");
    }

    #[test]
    fn split_args_honours_quotes_and_escapes() {
        assert_eq!(
            split_args(r#"-t "public"."my table" --exclude='a b' c\ d"#),
            vec!["-t", "public.my table", "--exclude=a b", "c d"]
        );
    }

    #[test]
    fn display_quotes_paths_with_spaces() {
        let cmd = ToolCommand {
            program: PathBuf::from("pg_dump"),
            args: vec!["--file".into(), "/tmp/a b.sql".into()],
            env: Vec::new(),
            files: Vec::new(),
            stdin: None,
            stdout_file: None,
            counts_restore_items: false,
        };
        assert_eq!(cmd.display(), "pg_dump --file '/tmp/a b.sql'");
    }

    #[test]
    fn tool_connection_debug_hides_the_password() {
        let conn = pg();
        let text = format!("{conn:?}");
        assert!(!text.contains("hunter2"), "{text}");
        assert!(text.contains("***"));
    }

    #[test]
    fn sqlite_main_is_a_database_node() {
        let main = Node {
            path: crate::node::NodePath::root().child("main"),
            name: "main".into(),
            kind: NodeKind::Schema,
            has_children: true,
            detail: None,
        };
        assert!(is_database_node("sqlite", &main));
        assert!(!is_database_node("postgres", &main));
    }

    #[test]
    fn a_mysql_top_level_schema_is_a_database_node() {
        let shop = Node {
            path: crate::node::NodePath::root().child("shop"),
            name: "shop".into(),
            kind: NodeKind::Schema,
            has_children: true,
            detail: None,
        };
        assert!(is_database_node("mysql", &shop));
        assert!(!is_database_node("postgres", &shop));
        assert!(!is_database_node("sqlite", &shop));
        let nested = Node {
            path: crate::node::NodePath::root().child("db").child("public"),
            ..shop
        };
        assert!(!is_database_node("mysql", &nested));
    }

    #[test]
    fn unsupported_drivers_do_not_get_a_command() {
        let err = dump_command(
            "redis",
            &ToolConnection::default(),
            &DumpOptions::default(),
            Path::new("/tmp/x"),
            Path::new("/tmp"),
            &ToolFeatures::default(),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "redis databases cannot be dumped");
    }
}
