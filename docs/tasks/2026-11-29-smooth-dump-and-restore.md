---
status: in-progress
---

# Dump and restore that work the first time, and explain and fix their own failures

## Specs

- [Data and schema tools](../specs/data-and-schema-tools.md)

## Problem Statement

Dump and Restore stop the user in situations the app could avoid or fix. A PostgreSQL plain dump from a staging or production server carries `ALTER … OWNER TO` and `GRANT` statements for roles that do not exist locally, so the restore aborts on the first one; psql has no option to leave them out, and the dialog offers none for a plain script. The archive kind is guessed from the file extension, so a custom archive named `.sql`, a plain script named `.dump` or `.backup`, and every gzip-compressed dump (`.sql.gz`) fail with a message about the wrong program. The first `pg_dump`, `pg_restore` or `psql` found is used whatever its version: an older client refuses a newer server or archive, Postgres.app and Linux versioned folders are sorted as text (`9.6` before `17`), and Homebrew's versioned kegs are never searched. `mysqldump` 8 fails against MariaDB and MySQL 5.7 on `COLUMN_STATISTICS`, against managed servers on the `PROCESS` privilege, and writes `GTID_PURGED` and `DEFINER` clauses that a restore elsewhere refuses. Every failure ends with "The tool exited with code N; see the log", and the user has to read a log that a plain restore fills with `SET` and `CREATE TABLE` lines. A plain restore shows no progress beyond a count of log lines.

## Solution

- The archive kind comes from the file's content, including gzip-compressed dumps, and the dialog shows what it detected and the options that apply.
- A plain PostgreSQL script is streamed to psql through standard input; the stream can leave out ownership and privilege statements, and for MySQL the definers. The stream also gives a percentage.
- psql runs quietly and echoes the failing statement; pg_restore reports a percentage of the archive's items.
- The newest installed PostgreSQL client is chosen, across PATH, Homebrew kegs, Postgres.app and versioned folders.
- `mysqldump` gets the compatibility flags its version supports.
- A failed Job ends with the error that stopped it and, when the error is known, a plain-language hint and a "Retry with …" action that changes the option and starts again.

## User Stories

1. As a user restoring a staging dump locally, I want to leave out owners and privileges of a plain script, so that missing roles do not abort the restore.
2. As a user, I want a custom archive named `.sql` or a plain script named `.dump` to restore anyway, so that I do not have to rename files.
3. As a user, I want to restore a `.sql.gz`, `.dump.gz` or `.tar.gz` without unpacking it first, so that large backups do not need twice the disk space.
4. As a user, I want the dialog to tell me what kind of backup it found, so that I know which options matter.
5. As a user with several PostgreSQL clients installed, I want sqlr to use the newest one, so that a newer server or archive does not fail with a version error.
6. As a user whose installed clients are all too old, I want to be told which version to install, so that I can fix it in one step.
7. As a user dumping MariaDB, MySQL 5.7 or a managed MySQL with a recent mysqldump, I want the dump to succeed without adding flags by hand.
8. As a user restoring a MySQL dump whose definer does not exist here, I want to leave the definers out, so that views, triggers and routines are created for my user.
9. As a user whose restore failed, I want to see the error that stopped it instead of an exit code, so that I do not have to search the log.
10. As a user whose restore failed on objects that already exist, I want a "Retry with Recreate the database first" (plain) or "Retry dropping existing objects first" (archive) action, so that I can fix it in one click.
11. As a user whose restore failed on a missing role, I want a "Retry leaving out owners and privileges" action.
12. As a user whose MySQL restore failed on a definer, I want a "Retry leaving out definers" action.
13. As a user whose restore failed on an extension that needs a superuser, I want to understand why and be able to retry without stopping at errors.
14. As a user whose tool is too old for the server or the archive, I want the hint to name the version needed and where to set another executable.
15. As a user restoring a plain script, I want a percentage, so that I can tell how long a large restore will take.
16. As a user restoring an archive, I want a percentage of the archive's items.
17. As a user, I want the restore log to show notices and errors rather than one line per statement, so that the useful lines stand out.
18. As a user restoring a plain script that creates and connects to its own database, I want a warning that it restores into that database and not the one I chose.
19. As a user who recreated the database, I want my open tabs on it to keep working, so that the restore does not leave them broken.

## Implementation Decisions

- **Archive kind from content.** A pure core function sniffs a header: `PGDMP` is a PostgreSQL custom archive, `ustar` at offset 257 is a tar archive, `SQLite format 3\0` is a SQLite database file, a directory holding `toc.dat` is a PostgreSQL directory archive, anything else is a SQL script. A gzip header (`1f 8b`) marks the file as compressed, and the kind is sniffed again on the decompressed start. The engine reads the file; the core decides. A compressed directory does not exist; a compressed custom or tar archive is fed to `pg_restore` through standard input, which rules out parallel jobs.
- **Archive probe.** The restore dialog asks the engine to probe the chosen file as a Job whose outcome carries the Archive info: kind, compressed, size on disk, for a plain PostgreSQL script the `pg_dump` version from its header comment, and the database a plain script creates (`CREATE DATABASE` within its first 64 KiB). The UI thread never reads the file. Until the probe answers, the dialog falls back on the extension. The restore runs with the kind the engine detects again at start, never one the UI passed.
- **Restore command input.** `restore_command` takes the detected kind and whether the input is compressed, instead of reading the extension. An input that goes through standard input is marked on the command, and the engine streams it.
- **Restore stream.** For a plain PostgreSQL script, a MySQL script and every compressed input, the engine reads the file (decompressing gzip on the fly), passes it line by line through the restore filter of the core, writes it to the tool's standard input and counts the bytes read from disk against the file size for progress. The filter:
  - PostgreSQL, Leave out owners: drops lines `ALTER … OWNER TO …;` and `SET SESSION AUTHORIZATION …;`.
  - PostgreSQL, Leave out privileges: drops lines that start `GRANT `, `REVOKE ` or `ALTER DEFAULT PRIVILEGES ` and end with `;`.
  - MySQL, Leave out definers: removes `DEFINER=<user>@<host>` clauses, quoted with backticks, single quotes or bare, from every line that is not an `INSERT`.
  - It never touches the data rows between a `COPY … FROM stdin;` line and its `\.` terminator.
  - It works on pg_dump's layout, where these statements are single lines; a function body with a line of that shape is a known limit.
- **psql flags.** A plain restore runs psql with `--quiet`, `--echo-errors` and `--set=VERBOSITY=verbose`, so the log holds notices, errors with their SQLSTATE and the failing statements.
- **pg_restore progress.** Before a non-compressed archive is restored the engine lists it with `pg_restore --list` and counts its entries as the Job's total. Each verbose line that starts work on an item (`creating`, `processing data for table`, `executing`) counts as one item done. A compressed archive reports bytes read instead.
- **Messages in English.** Every child process gets `LC_MESSAGES=C`; an inherited `LC_ALL` is removed and its value kept as `LC_CTYPE`, so the client's own messages are stable for the diagnosis while its character encoding does not change. Server messages follow the server's language; the diagnosis relies on SQLSTATE codes, the failing statement and MySQL's numeric error codes where it can.
- **Tool choice by version.** For a bare PostgreSQL program name the engine collects every candidate:
  - from PATH;
  - Homebrew `/opt/homebrew/opt/postgresql@*/bin`, `/usr/local/opt/postgresql@*/bin` and `…/opt/libpq/bin`;
  - every Postgres.app version;
  - `/usr/lib/postgresql/*/bin`, `/usr/pgsql-*/bin`;
  - the Windows PostgreSQL folders.
- **Version check.** It runs each candidate's `--version` with a short timeout, caches the answer by path and modification time, and uses the newest version. Ties keep the search order. The log says which program and version it uses. MySQL and SQLite programs keep the search order, and their versioned folders are sorted by number. An explicit executable is used as it is.
- **mysqldump compatibility.** The engine reads `mysqldump --help` once per program (cached like the version) and passes `--column-statistics=0` and `--set-gtid-purged=OFF` when the program knows them. Every dump passes `--no-tablespaces`. The core takes these as a capability value, so the command stays a pure function.
- **Failure diagnosis.** A pure core function reads the Job's log and the Job kind and returns a Tool diagnosis:
  - the error line that stopped the tool, used as the failure message instead of the exit code;
  - an optional hint;
  - an optional Retry fix.

  It recognises:

  | Failure | Hint | Retry fix |
  |---|---|---|
  | Objects that already exist (SQLSTATE `42P07`, `42710`, `42723`, `42P06`, or "already exists") | — | Recreate the database first (plain), Drop existing objects first with IF EXISTS (archive) |
  | A missing role (SQLSTATE `42704` on an `OWNER TO`, `GRANT`, `REVOKE` or `SET SESSION AUTHORIZATION` statement, or `role "…" does not exist`) | — | Leave out owners and privileges |
  | An extension or object that needs a superuser or ownership (`42501` on `CREATE EXTENSION` or `COMMENT ON EXTENSION`, "must be owner of extension", "permission denied to create extension") | Names the extension | Continue past errors: exit on error and single transaction off |
  | `server version mismatch` | Names the server version and the client needed | — |
  | `unsupported version … in file header` | Names the client needed | — |
  | `invalid command \restrict` | Names the client needed | — |
  | MySQL `1227` on a restore with a definer in the failing statement or `SUPER`, `SET_USER_ID` or `SYSTEM_USER` in the message | — | Leave out definers |
  | MySQL `1227` naming `PROCESS` | Explains the privilege | — |
  | Password authentication failures (`28P01`, MySQL `1045`) | — | — |
  | A missing program | The existing install hint | — |

  Unknown failures keep the last error line and no hint.
- **Dialog.**
  - A failed Job shows the diagnosis: the message, the hint, and a "Retry with …" button that applies the fix to the options and starts again. A destructive fix (recreate, clean) still goes through the confirmation.
  - The restore dialog shows "Detected: …" under the file, the options of the detected kind, Leave out owners and Leave out privileges for a plain script, Leave out definers for MySQL, and the `CREATE DATABASE` warning when the script creates a database other than the target.
  - Progress shows a bar with a percentage when the Job has a total.
  - The file pickers also accept `.gz`.
- **Recreate and open tabs.** After a recreate the engine's Sessions on the target database were terminated by the server; the existing connection recovery reconnects them on the next statement. This is covered by a test.
- **Glossary.** Archive info, Restore filter and Tool diagnosis are added to `docs/CONTEXT.md`.

## Testing Decisions

- **Core, pure functions**:
  - the sniffing table;
  - the restore filter: ownership and privilege lines, COPY blocks left untouched, MySQL definer forms;
  - the diagnosis of every row above from captured logs, with a localized client line and an English one;
  - the command lines for detected kinds, compressed inputs and mysqldump capabilities;
  - version parsing and ordering.

  Prior art: the tests in `crates/sqlr-core/src/tools.rs`.
- **Engine, stand-in programs** (prior art: `crates/sqlr-engine/tests/tools.rs`, `fake_tool` and `recording_psql`):
  - the restore stream feeds the filtered, decompressed file through standard input and reports bytes against the file size;
  - the newest of several stand-in `pg_dump --version` answers is chosen;
  - the archive probe outcome.
- **Engine, real PostgreSQL** (containers profile):
  - a plain dump with an unknown owner restores with Leave out owners;
  - a gzip plain dump and a custom archive named `.sql` restore;
  - a Session on the target database runs a statement after a recreate restore.
- **App, `egui_kittest`**:
  - the detected kind and its options;
  - the diagnosis with its Retry button, which changes the options and asks for confirmation when destructive;
  - the progress bar with a total;
  - the `CREATE DATABASE` warning.

  Prior art: the tests at the bottom of `crates/sqlr-app/src/database_tools.rs`.
- Tests are written first and fail before the change (TDD).

## Out of Scope

- A lock wait timeout for `pg_dump`.
- Restoring into a new database from the Connection node.
- Compressed output for plain dumps.
- Rewriting function bodies in the restore filter.
