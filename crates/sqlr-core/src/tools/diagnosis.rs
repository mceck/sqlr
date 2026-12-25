//! The Tool diagnosis (spec §8.5, Failures): what stopped a failed Dump or Restore, read
//! from its log, with a hint and a Retry fix when the failure is a known one.
//!
//! Server messages follow the server's language, so the reading leans on SQLSTATE codes
//! (psql runs with `VERBOSITY=verbose`), the failing statement and MySQL's numeric error
//! codes; the clients' own messages are in English because they run with `LC_MESSAGES=C`.

use super::{ArchiveKind, RestoreOptions};

/// Which Job failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolJob {
    /// A Dump.
    Dump,
    /// A Restore of an archive of this kind.
    Restore(ArchiveKind),
}

/// A change to the restore options that may get past a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolFix {
    /// Recreate the database before a plain script runs.
    RecreateDatabase,
    /// Drop existing objects first, with IF EXISTS (an archive).
    DropExisting,
    /// Drop each MongoDB collection before restoring it.
    DropCollections,
    /// Leave out owners and privileges.
    LeaveOutOwnership,
    /// Leave out MySQL definers.
    LeaveOutDefiners,
    /// Keep going after an error: on-error-stop and single transaction off.
    ContinuePastErrors,
}

impl ToolFix {
    /// The Retry button's text after "Retry: ".
    pub fn label(self) -> &'static str {
        match self {
            ToolFix::RecreateDatabase => "Recreate the database first",
            ToolFix::DropExisting => "Drop existing objects first",
            ToolFix::DropCollections => "Drop existing collections first",
            ToolFix::LeaveOutOwnership => "Leave out owners and privileges",
            ToolFix::LeaveOutDefiners => "Leave out definers",
            ToolFix::ContinuePastErrors => "Continue past errors",
        }
    }

    /// Whether the fix destroys data in the target, so the restore asks for confirmation.
    pub fn destructive(self) -> bool {
        matches!(
            self,
            ToolFix::RecreateDatabase | ToolFix::DropExisting | ToolFix::DropCollections
        )
    }

    /// Changes `opts` so the next run applies the fix.
    pub fn apply(self, opts: &mut RestoreOptions) {
        match self {
            ToolFix::RecreateDatabase => opts.recreate = true,
            ToolFix::DropExisting => {
                opts.clean = true;
                opts.if_exists = true;
            }
            ToolFix::DropCollections => opts.clean = true,
            ToolFix::LeaveOutOwnership => {
                opts.no_owner = true;
                opts.no_privileges = true;
            }
            ToolFix::LeaveOutDefiners => opts.mysql_no_definers = true,
            ToolFix::ContinuePastErrors => {
                opts.exit_on_error = false;
                opts.single_transaction = false;
            }
        }
    }
}

/// sqlr's reading of a failed Dump or Restore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolDiagnosis {
    /// The error line that stopped the tool.
    pub message: String,
    /// A plain-language explanation, when the failure is a known one.
    pub hint: Option<String>,
    /// The option change that may get past it.
    pub fix: Option<ToolFix>,
}

/// Reads a failed Job's log; `None` when the log holds no error line.
pub fn diagnose_tool_failure(driver: &str, job: ToolJob, log: &[String]) -> Option<ToolDiagnosis> {
    let at = log.iter().rposition(|line| is_error_line(line))?;
    let line = log[at].trim();
    let statement = failing_statement(&log[at + 1..]);
    let failure = Failure {
        line,
        lower: line.to_ascii_lowercase(),
        sqlstate: sqlstate(line),
        statement: statement.to_ascii_uppercase(),
        after: &log[at + 1..],
        before: at.checked_sub(1).map(|i| &log[i]),
    };
    let (hint, fix) = match driver {
        "postgres" => postgres(&failure, job),
        "mysql" => mysql(&failure, job),
        "mongodb" => mongodb(&failure, job),
        "sqlite" => sqlite(&failure, job),
        _ => (None, None),
    };
    Some(ToolDiagnosis {
        message: line.to_string(),
        hint,
        fix,
    })
}

struct Failure<'a> {
    line: &'a str,
    lower: String,
    sqlstate: Option<&'a str>,
    /// The failing statement, upper-cased (empty when the log does not show it).
    statement: String,
    /// The log lines after the error line.
    after: &'a [String],
    /// The line before the error line.
    before: Option<&'a String>,
}

impl Failure<'_> {
    fn state_in(&self, states: &[&str]) -> bool {
        self.sqlstate.is_some_and(|s| states.contains(&s))
    }
}

const NEWER_CLIENT: &str = "Install a newer PostgreSQL client (macOS: brew install libpq or \
     Postgres.app; Debian/Ubuntu: apt install postgresql-client), or give its executable's \
     path under Advanced.";

fn postgres(f: &Failure<'_>, job: ToolJob) -> (Option<String>, Option<ToolFix>) {
    if f.lower.contains("server version mismatch") {
        let detail = f
            .after
            .iter()
            .chain(f.before)
            .find_map(|l| l.split_once("server version: ").map(|(_, v)| v.trim()));
        let hint = match detail.and_then(|d| d.split_once(';')) {
            Some((server, client)) => format!(
                "The server runs PostgreSQL {server}, newer than the client found ({}). \
                 {NEWER_CLIENT}",
                client.trim().trim_start_matches("pg_dump version: ")
            ),
            None => format!("The server is newer than the PostgreSQL client found. {NEWER_CLIENT}"),
        };
        return (Some(hint), None);
    }
    if f.lower.contains("unsupported version") && f.lower.contains("file header") {
        return (
            Some(format!(
                "The archive was written by a newer pg_dump than the pg_restore found. \
                 {NEWER_CLIENT}"
            )),
            None,
        );
    }
    if f.line.contains("\\restrict") {
        return (
            Some(format!(
                "The script was written by pg_dump 17.6 or later, newer than the psql found. \
                 {NEWER_CLIENT}"
            )),
            None,
        );
    }
    if f.state_in(&["28P01"])
        || f.lower.contains("password authentication failed")
        || f.lower.contains("no password supplied")
    {
        return (Some(PASSWORD_HINT.into()), None);
    }
    let ToolJob::Restore(kind) = job else {
        return (None, None);
    };
    if f.state_in(&["42P07", "42710", "42723", "42P06"]) || f.lower.contains("already exists") {
        let fix = if kind == ArchiveKind::Sql {
            ToolFix::RecreateDatabase
        } else {
            ToolFix::DropExisting
        };
        return (None, Some(fix));
    }
    let ownership_statement = f.statement.contains(" OWNER TO ")
        || f.statement.starts_with("GRANT ")
        || f.statement.starts_with("REVOKE ")
        || f.statement.starts_with("SET SESSION AUTHORIZATION");
    if (f.state_in(&["42704"]) && ownership_statement)
        || (f.lower.contains("role \"") && f.lower.contains("does not exist"))
    {
        return (None, Some(ToolFix::LeaveOutOwnership));
    }
    let on_extension = f.statement.contains(" EXTENSION ") || f.lower.contains("extension");
    if on_extension && (f.state_in(&["42501"]) || f.lower.contains("must be owner")) {
        let name = extension_name(f.line).or_else(|| extension_name(&f.statement));
        let what = name.map_or_else(
            || "An extension".to_string(),
            |n| format!("The extension {n}"),
        );
        return (
            Some(format!(
                "{what} needs a superuser or the extension's owner. Ask an administrator to \
                 create it in the target database, or continue past errors to restore \
                 everything else."
            )),
            Some(ToolFix::ContinuePastErrors),
        );
    }
    (None, None)
}

const PASSWORD_HINT: &str = "The tool connects with the Connection's saved password. Check the \
     password in the Connection's settings and save it, so the tool can use it.";

const OTHER_CLIENT: &str = "This client program cannot log in to the server: it does not \
     know how the user's password is checked there. Use the client tools of the server: for \
     MariaDB, mariadb-dump and mariadb (macOS: brew install mariadb; Debian/Ubuntu: apt \
     install mariadb-client), for an older MySQL, those of its version. Give the path under \
     Advanced if sqlr does not find them.";

const ALREADY_THERE: &str = "The database already holds objects of this backup. Restore into \
     an empty database, or write the backup again with \"Add DROP statements\", which \
     replaces them.";

const MARIADB_SCRIPT: &str = "This script was written by MariaDB's client, which MySQL's \
     client cannot read. Restore it with MariaDB's own client (macOS: brew install mariadb; \
     Debian/Ubuntu: apt install mariadb-client), or delete the script's first line.";

fn mysql(f: &Failure<'_>, job: ToolJob) -> (Option<String>, Option<ToolFix>) {
    let code = mysql_code(f.line);
    if code == Some(1045) || f.lower.contains("access denied for user") {
        return (Some(PASSWORD_HINT.into()), None);
    }
    if code == Some(1227) || f.lower.contains("you need (at least one of)") {
        if f.lower.contains("process privilege") {
            return (
                Some(
                    "The MySQL user lacks the PROCESS privilege. Ask an administrator to \
                     grant it, or dump with a user that has it."
                        .into(),
                ),
                None,
            );
        }
        let definer = f.statement.contains("DEFINER")
            || ["super", "set_user_id", "system_user", "set_any_definer"]
                .iter()
                .any(|p| f.lower.contains(p));
        if definer && matches!(job, ToolJob::Restore(_)) {
            return (None, Some(ToolFix::LeaveOutDefiners));
        }
    }
    if code == Some(2059) || f.lower.contains("authentication plugin") {
        return (Some(OTHER_CLIENT.into()), None);
    }
    // MariaDB's dumps start with a line only its own client reads.
    if f.lower.contains("unknown command '\\-'") {
        return (Some(MARIADB_SCRIPT.into()), None);
    }
    if matches!(code, Some(1050 | 1304 | 1359)) && matches!(job, ToolJob::Restore(_)) {
        return (Some(ALREADY_THERE.into()), None);
    }
    if code == Some(1109) && f.lower.contains("column_statistics") {
        return (
            Some(
                "This mysqldump is newer than the server. Use a mysqldump of the server's \
                 version, or add --column-statistics=0 to the extra arguments."
                    .into(),
            ),
            None,
        );
    }
    (None, None)
}

fn mongodb(f: &Failure<'_>, job: ToolJob) -> (Option<String>, Option<ToolFix>) {
    if f.lower.contains("authenticationfailed") || f.lower.contains("authentication failed") {
        return (Some(PASSWORD_HINT.into()), None);
    }
    if f.line.contains("E11000") && matches!(job, ToolJob::Restore(_)) {
        return (None, Some(ToolFix::DropCollections));
    }
    if [
        "server selection error",
        "no reachable servers",
        "connection refused",
    ]
    .iter()
    .any(|p| f.lower.contains(p))
    {
        return (
            Some(
                "The tool could not reach the server. Check the host and port, the replica \
                 set name and, for a Connection through SSH, that the tunnel is up."
                    .into(),
            ),
            None,
        );
    }
    (None, None)
}

const SQLITE_ALREADY_THERE: &str = "The database already holds objects of this backup. Restore \
     into a new database file, or restore a copy of the database file, which replaces everything.";

fn sqlite(f: &Failure<'_>, job: ToolJob) -> (Option<String>, Option<ToolFix>) {
    if f.lower.ends_with("already exists") && matches!(job, ToolJob::Restore(_)) {
        return (Some(SQLITE_ALREADY_THERE.into()), None);
    }
    (None, None)
}

/// Whether a log line reports an error: a server error with its SQLSTATE (any language),
/// a client's `error:` line, a MySQL error, or a line of sqlite3 (`Parse error near line 3`).
fn is_error_line(line: &str) -> bool {
    let line = line.trim();
    if sqlstate(line).is_some() {
        return true;
    }
    let lower = line.to_ascii_lowercase();
    lower.starts_with("error:")
        || lower.ends_with("aborting because of server version mismatch")
        || lower.starts_with("fatal:")
        || lower.contains(": error:")
        || lower.contains(": fatal:")
        || lower.contains(" error:  ")
        || line.starts_with("ERROR ")
        || [
            "error near line ",
            "parse error near line ",
            "runtime error near line ",
        ]
        .iter()
        .any(|said| lower.starts_with(said))
        || ["mysqldump: ", "mariadb-dump: "].iter().any(|program| {
            lower.strip_prefix(program).is_some_and(|said| {
                ["couldn't execute", "got error", "error"]
                    .iter()
                    .any(|e| said.starts_with(e))
            })
        })
        || lower.starts_with("invalid command \\")
        || line.starts_with("Failed: ")
        || line.contains("\tFailed: ")
        || lower.contains(": invalid command \\")
}

/// The SQLSTATE of a verbose psql error line (`ERROR:  42P07: …`, in any language), or
/// `None` for successful-completion, warning and no-data classes.
fn sqlstate(line: &str) -> Option<&str> {
    let (severity, rest) = line.split_once(':')?;
    if severity.is_empty() || severity.contains(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    let code = rest.get(..5)?;
    let valid = code
        .bytes()
        .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
        && rest[5..].starts_with(':');
    (valid && !["00", "01", "02"].contains(&&code[..2])).then_some(code)
}

/// The statement psql echoes (`STATEMENT:  …`) or pg_restore quotes (`Command was: …`)
/// after an error, as one line.
fn failing_statement(after: &[String]) -> String {
    let Some(start) = after.iter().position(|l| {
        let l = l.trim_start();
        statement_start(l).is_some()
    }) else {
        return String::new();
    };
    let first = statement_start(after[start].trim_start()).unwrap_or_default();
    let mut statement = first.trim().to_string();
    for line in &after[start + 1..] {
        if line.trim().is_empty() || is_error_line(line) {
            break;
        }
        statement.push(' ');
        statement.push_str(line.trim());
    }
    statement
}

fn statement_start(line: &str) -> Option<&str> {
    if let Some(rest) = line.strip_prefix("Command was:") {
        return Some(rest);
    }
    // psql's `STATEMENT:` follows the server's language: any single word before a colon.
    let (word, rest) = line.split_once(':')?;
    (word.eq_ignore_ascii_case("statement") || word.eq_ignore_ascii_case("istruzione"))
        .then_some(rest)
}

/// The number in a MySQL error: `ERROR 1227 (42000) at line 3: …` or `… (1109)`.
fn mysql_code(line: &str) -> Option<u32> {
    if let Some(rest) = line.trim().strip_prefix("ERROR ") {
        return rest.split_whitespace().next()?.parse().ok();
    }
    let open = line.rfind('(')?;
    line[open + 1..].strip_suffix(')')?.parse().ok()
}

/// The extension named in a message or statement: `extension "file_fdw"`,
/// `extension plpgsql` or `CREATE EXTENSION IF NOT EXISTS x`.
fn extension_name(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let at = lower.find("extension ")? + "extension ".len();
    let mut rest = text[at..].trim_start();
    if rest.to_ascii_uppercase().starts_with("IF NOT EXISTS ") {
        rest = rest["IF NOT EXISTS ".len()..].trim_start();
    }
    let name: String = rest
        .trim_start_matches('"')
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    fn restore(driver: &str, kind: ArchiveKind, text: &str) -> ToolDiagnosis {
        diagnose_tool_failure(driver, ToolJob::Restore(kind), &log(text)).unwrap()
    }

    #[test]
    fn a_log_without_an_error_line_has_no_diagnosis() {
        let text = "$ psql …\nRestoring from /tmp/a.sql\n";
        assert_eq!(
            diagnose_tool_failure("postgres", ToolJob::Dump, &log(text)),
            None
        );
    }

    #[test]
    fn existing_objects_in_a_plain_script_suggest_recreating_the_database() {
        let d = restore(
            "postgres",
            ArchiveKind::Sql,
            " set_config \n------------\n \n(1 row)\n\n\
             ERROR:  42P07: relation \"PuckDraft\" already exists\n\
             LOCATION:  heap_create_with_catalog, heap.c:1470\n\
             STATEMENT:  CREATE TABLE public.\"PuckDraft\" (\n    id integer\n);\n",
        );
        assert_eq!(
            d.message,
            "ERROR:  42P07: relation \"PuckDraft\" already exists"
        );
        assert_eq!(d.fix, Some(ToolFix::RecreateDatabase));
        assert_eq!(d.hint, None);
    }

    #[test]
    fn the_sqlstate_is_read_whatever_the_server_language() {
        let d = restore(
            "postgres",
            ArchiveKind::Sql,
            "ERRORE:  42P07: la relazione \"PuckDraft\" esiste già\n\
             ISTRUZIONE:  CREATE TABLE public.\"PuckDraft\" (id integer);\n",
        );
        assert_eq!(d.fix, Some(ToolFix::RecreateDatabase));
    }

    #[test]
    fn existing_objects_in_an_archive_suggest_dropping_them_first() {
        let d = restore(
            "postgres",
            ArchiveKind::PgCustom,
            "pg_restore: creating TABLE \"public.PuckDraft\"\n\
             pg_restore: while PROCESSING TOC:\n\
             pg_restore: from TOC entry 217; 1259 16390 TABLE PuckDraft postgres\n\
             pg_restore: error: could not execute query: ERROR:  relation \"PuckDraft\" already exists\n\
             Command was: CREATE TABLE public.\"PuckDraft\" (\n    id integer\n);\n",
        );
        assert!(
            d.message
                .starts_with("pg_restore: error: could not execute query")
        );
        assert_eq!(d.fix, Some(ToolFix::DropExisting));
    }

    #[test]
    fn a_missing_role_suggests_leaving_out_ownership() {
        let plain = restore(
            "postgres",
            ArchiveKind::Sql,
            "ERROR:  42704: role \"ghost\" does not exist\n\
             LOCATION:  get_role_oid, acl.c:5471\n\
             STATEMENT:  ALTER TABLE g OWNER TO ghost;\n",
        );
        assert_eq!(plain.fix, Some(ToolFix::LeaveOutOwnership));
        // A localized message: the SQLSTATE and the statement decide.
        let localized = restore(
            "postgres",
            ArchiveKind::Sql,
            "ERRORE:  42704: il ruolo \"ghost\" non esiste\n\
             ISTRUZIONE:  GRANT SELECT ON TABLE g TO ghost;\n",
        );
        assert_eq!(localized.fix, Some(ToolFix::LeaveOutOwnership));
        let archive = restore(
            "postgres",
            ArchiveKind::PgTar,
            "pg_restore: error: could not execute query: ERROR:  role \"ghost\" does not exist\n\
             Command was: ALTER TABLE public.g OWNER TO ghost;\n",
        );
        assert_eq!(archive.fix, Some(ToolFix::LeaveOutOwnership));
    }

    #[test]
    fn an_undefined_object_that_is_not_about_ownership_has_no_fix() {
        let d = restore(
            "postgres",
            ArchiveKind::Sql,
            "ERROR:  42704: type \"citext\" does not exist\n\
             STATEMENT:  CREATE TABLE t (name citext);\n",
        );
        assert_eq!(d.fix, None);
    }

    #[test]
    fn an_extension_that_needs_a_superuser_is_named_and_can_be_skipped() {
        let created = restore(
            "postgres",
            ArchiveKind::Sql,
            "ERROR:  42501: permission denied to create extension \"file_fdw\"\n\
             HINT:  Must be superuser to create this extension.\n\
             LOCATION:  execute_extension_script, extension.c:1126\n\
             STATEMENT:  CREATE EXTENSION file_fdw;\n",
        );
        assert_eq!(created.fix, Some(ToolFix::ContinuePastErrors));
        assert!(
            created
                .hint
                .unwrap()
                .starts_with("The extension file_fdw needs a superuser")
        );
        let comment = restore(
            "postgres",
            ArchiveKind::PgCustom,
            "pg_restore: error: could not execute query: ERROR:  must be owner of extension plpgsql\n\
             Command was: COMMENT ON EXTENSION plpgsql IS 'PL/pgSQL procedural language';\n",
        );
        assert_eq!(comment.fix, Some(ToolFix::ContinuePastErrors));
        assert!(comment.hint.unwrap().contains("plpgsql"));
    }

    #[test]
    fn a_client_older_than_the_server_names_both_versions() {
        let d = diagnose_tool_failure(
            "postgres",
            ToolJob::Dump,
            &log(
                "pg_dump: error: aborting because of server version mismatch\n\
                  pg_dump: detail: server version: 17.2; pg_dump version: 16.4\n",
            ),
        )
        .unwrap();
        assert_eq!(
            d.message,
            "pg_dump: error: aborting because of server version mismatch"
        );
        let hint = d.hint.unwrap();
        assert!(hint.contains("PostgreSQL 17.2"), "{hint}");
        assert!(hint.contains("(16.4)"), "{hint}");
        assert!(hint.contains("Advanced"), "{hint}");
        assert_eq!(d.fix, None);
        // Clients up to 12 say it without "error:", the versions first.
        let d = diagnose_tool_failure(
            "postgres",
            ToolJob::Dump,
            &log(
                "pg_dump: server version: 17.12 (Debian 17.12-1.pgdg13+1); pg_dump version: 9.6.24\n\
                  pg_dump: aborting because of server version mismatch\n",
            ),
        )
        .unwrap();
        let hint = d.hint.unwrap();
        assert!(hint.contains("PostgreSQL 17.12"), "{hint}");
        assert!(hint.contains("(9.6.24)"), "{hint}");
    }

    #[test]
    fn an_archive_or_script_newer_than_the_client_asks_for_a_newer_client() {
        let archive = restore(
            "postgres",
            ArchiveKind::PgCustom,
            "pg_restore: error: unsupported version (1.16) in file header\n",
        );
        assert!(archive.hint.unwrap().contains("newer pg_dump"));
        let script = restore("postgres", ArchiveKind::Sql, "invalid command \\restrict\n");
        assert!(script.hint.unwrap().contains("17.6"));
    }

    #[test]
    fn a_rejected_password_points_at_the_saved_password() {
        let d = diagnose_tool_failure(
            "postgres",
            ToolJob::Dump,
            &log(
                "pg_dump: error: connection to server at \"127.0.0.1\", port 5432 failed: \
                  FATAL:  password authentication failed for user \"kep\"\n",
            ),
        )
        .unwrap();
        assert!(d.hint.unwrap().contains("saved password"));
        let mysql = diagnose_tool_failure(
            "mysql",
            ToolJob::Dump,
            &log("mysqldump: Got error: 1045: Access denied for user 'kep'@'10.0.0.2' (using password: YES) when trying to connect\n"),
        )
        .unwrap();
        assert!(mysql.hint.unwrap().contains("saved password"));
    }

    #[test]
    fn a_mysql_definer_the_user_cannot_set_suggests_leaving_definers_out() {
        let d = restore(
            "mysql",
            ArchiveKind::Sql,
            "ERROR 1227 (42000) at line 1043: Access denied; you need (at least one of) the SUPER or SET_USER_ID privilege(s) for this operation\n",
        );
        assert_eq!(d.fix, Some(ToolFix::LeaveOutDefiners));
        assert!(d.message.starts_with("ERROR 1227"));
    }

    #[test]
    fn a_client_of_another_server_says_which_one_to_install() {
        for program in ["mysqldump", "mariadb-dump"] {
            let d = diagnose_tool_failure(
                "mysql",
                ToolJob::Dump,
                &log(&format!(
                    "{program}: Got error: 2059: Authentication plugin 'mysql_native_password' cannot be loaded: no such file when trying to connect\n"
                )),
            )
            .unwrap();
            assert!(d.hint.unwrap().contains("mariadb-dump"));
        }
        let d = restore(
            "mysql",
            ArchiveKind::Sql,
            "ERROR at line 1: Unknown command '\\-'.\n",
        );
        assert!(d.hint.unwrap().contains("written by MariaDB"));
        let d = restore(
            "mysql",
            ArchiveKind::Sql,
            "ERROR 1050 (42S01) at line 23: Table 's1' already exists\n",
        );
        assert!(d.hint.unwrap().contains("empty database"));
    }

    #[test]
    fn mysql_process_and_column_statistics_failures_explain_themselves() {
        let process = diagnose_tool_failure(
            "mysql",
            ToolJob::Dump,
            &log("mysqldump: Error: 'Access denied; you need (at least one of) the PROCESS privilege(s) for this operation' when trying to dump tablespaces\n"),
        )
        .unwrap();
        assert!(process.hint.unwrap().contains("PROCESS"));
        assert_eq!(process.fix, None);
        let stats = diagnose_tool_failure(
            "mysql",
            ToolJob::Dump,
            &log("mysqldump: Couldn't execute 'SELECT COLUMN_NAME, JSON_EXTRACT(HISTOGRAM, '$.\"number-of-buckets-specified\"') FROM information_schema.COLUMN_STATISTICS': Unknown table 'COLUMN_STATISTICS' in information_schema (1109)\n"),
        )
        .unwrap();
        assert!(stats.hint.unwrap().contains("--column-statistics=0"));
    }

    #[test]
    fn mongodb_failures_explain_themselves() {
        let dup = restore(
            "mongodb",
            ArchiveKind::MongoArchive,
            "2026-11-29T15:42:21.440+0000\tfinished restoring `copy.items` (0 documents, 2 failures)\n\
             2026-11-29T15:42:21.440+0000\tFailed: copy.items: error restoring from archive on stdin: bulk write exception: write errors: [E11000 duplicate key error collection: copy.items index: _id_ dup key: { _id: ObjectId('6b0c47d0a4223f67eede0de8') }]\n\
             2026-11-29T15:42:21.440+0000\t0 document(s) restored successfully. 2 document(s) failed to restore.\n",
        );
        assert!(
            dup.message.contains("Failed: copy.items"),
            "{}",
            dup.message
        );
        assert_eq!(dup.fix, Some(ToolFix::DropCollections));
        assert!(ToolFix::DropCollections.destructive());
        let auth = diagnose_tool_failure(
            "mongodb",
            ToolJob::Dump,
            &log("2026-11-29T15:42:22.727+0000\tFailed: can't create session: failed to connect to mongodb://[**REDACTED**]@127.0.0.1:27017/?authSource=admin: connection() error occurred during connection handshake: auth error: sasl conversation error: unable to authenticate using mechanism \"SCRAM-SHA-1\": (AuthenticationFailed) Authentication failed.\n"),
        )
        .unwrap();
        assert!(auth.hint.unwrap().contains("saved password"));
        let unreachable = diagnose_tool_failure(
            "mongodb",
            ToolJob::Dump,
            &log("2026-11-29T15:42:22.716+0000\tFailed: can't create session: failed to connect to mongodb://127.0.0.1:1/: server selection error: context deadline exceeded\n"),
        )
        .unwrap();
        assert!(unreachable.hint.unwrap().contains("SSH"));
        let mut opts = RestoreOptions::default();
        ToolFix::DropCollections.apply(&mut opts);
        assert!(opts.clean);
    }

    #[test]
    fn sqlite_failures_show_the_line_that_stopped_the_script() {
        for line in [
            "Parse error near line 2 of /tmp/a.sql: near \"selec\": syntax error",
            "Error near line 3 of /tmp/a.sql: UNIQUE constraint failed: a.id",
            "Runtime error near line 3: UNIQUE constraint failed: a.id (19)",
            "Error: near line 3: no such table: nope",
        ] {
            let d = restore(
                "sqlite",
                ArchiveKind::Sql,
                &format!("Using /usr/bin/sqlite3\n{line}\n  selec 1;\n  ^--- error here\n"),
            );
            assert_eq!(d.message, line);
            assert_eq!((d.hint, d.fix), (None, None), "{line}");
        }
        let d = restore(
            "sqlite",
            ArchiveKind::Sql,
            "Parse error near line 3 of /tmp/a.sql: table src already exists\n  CREATE TABLE src(\n",
        );
        assert!(d.hint.unwrap().contains("a new database file"));
    }

    #[test]
    fn an_unknown_failure_keeps_its_last_error_line() {
        let d = restore(
            "postgres",
            ArchiveKind::Sql,
            "ERROR:  23505: duplicate key value violates unique constraint \"t_pkey\"\n\
             NOTICE:  00000: something after\n",
        );
        assert_eq!(
            d.message,
            "ERROR:  23505: duplicate key value violates unique constraint \"t_pkey\""
        );
        assert_eq!((d.hint, d.fix), (None, None));
    }

    #[test]
    fn notices_and_warnings_are_not_errors() {
        assert!(!is_error_line(
            "NOTICE:  00000: database \"r2\" does not exist, skipping"
        ));
        assert!(!is_error_line("WARNING:  01000: something"));
        assert!(!is_error_line("pg_restore: creating TABLE \"public.t\""));
        assert!(is_error_line("pg_dump: error: query failed"));
    }

    #[test]
    fn fixes_change_the_options_they_name() {
        let mut opts = RestoreOptions::default();
        ToolFix::RecreateDatabase.apply(&mut opts);
        assert!(opts.recreate);
        ToolFix::DropExisting.apply(&mut opts);
        assert!(opts.clean && opts.if_exists);
        ToolFix::LeaveOutOwnership.apply(&mut opts);
        assert!(opts.no_owner && opts.no_privileges);
        ToolFix::LeaveOutDefiners.apply(&mut opts);
        assert!(opts.mysql_no_definers);
        ToolFix::ContinuePastErrors.apply(&mut opts);
        assert!(!opts.exit_on_error && !opts.single_transaction);
        assert!(ToolFix::RecreateDatabase.destructive());
        assert!(ToolFix::DropExisting.destructive());
        assert!(!ToolFix::LeaveOutOwnership.destructive());
    }
}
