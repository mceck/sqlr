---
status: done
---

# Dump and Restore for MongoDB, and for MySQL databases in the explorer

## Specs

- [Data and schema tools](../specs/data-and-schema-tools.md)
- [Explorer and objects](../specs/explorer-and-objects.md)

## Problem Statement

Dump and Restore exist for PostgreSQL, MySQL, MariaDB and SQLite, but in practice only PostgreSQL offers them. The MySQL explorer shows each database as a top-level schema node, and the menu offers Dump and Restore only on database nodes, so MySQL and MariaDB users never see the actions unless their Connection names a default database. MongoDB has native tools that every MongoDB user installs, `mongodump` and `mongorestore`, but sqlr does not use them, so a MongoDB database cannot be backed up or restored from the app.

## Solution

- The MySQL and MariaDB database nodes offer Dump database… and Restore database….
- A MongoDB database node offers both, through the MongoDB Database Tools.
- A Dump writes one archive file, gzip-compressed by default, or a directory of BSON files.
- A Restore reads an archive, compressed or not, or such a directory, into the database the user chose, whatever database the backup came from.
- Credentials never reach the command line: the tools read the connection string and the password from a temporary configuration file that only the user can read.
- Failures are diagnosed like the other drivers' failures.

## User Stories

1. As a MySQL or MariaDB user, I want Dump database… and Restore database… on a database node, so that I can back up any database of the server.
2. As a MongoDB user, I want to dump a database to a single archive file, so that I can keep or move it as one file.
3. As a MongoDB user, I want the archive gzip-compressed by default, so that it takes less space.
4. As a MongoDB user, I want to dump to a directory of BSON files instead, so that I can inspect or restore single collections with other tools.
5. As a MongoDB user, I want to restore an archive or a directory into the database I chose, even when it was dumped from a database with another name.
6. As a MongoDB user, I want to drop each collection before restoring it, with a confirmation, so that a restore replaces the data instead of colliding with it.
7. As a MongoDB user, I want the restore to stop at the first error by default, so that I notice a partial restore.
8. As a MongoDB user, I want to leave out index creation, so that I can restore data quickly and build indexes later.
9. As a MongoDB user, I want progress while a restore runs, so that I can tell how long it will take.
10. As a MongoDB user, I want my password and connection options kept off the command line, so that other users of the machine cannot read them.
11. As a MongoDB user whose restore collided with existing documents, I want a "Retry: Drop existing collections first" action.
12. As a MongoDB user whose password was refused, I want a hint that points at the saved password.
13. As a MongoDB user without the Database Tools, I want an install hint.

## Implementation Decisions

- **MySQL database nodes.** `is_database_node` also accepts a top-level schema node of the `mysql` driver, which is how the MySQL explorer shows a database.
- **MongoDB capability.** The MongoDB sidecar's manifest declares native dump support.
- **Tool connection.** The tool connection also carries the MongoDB authentication database, the replica set name and whether to connect directly. The TLS mode comes from the `tls` field and the CA file from `tls_ca`.
- **Connection string.** The core builds a MongoDB connection string from host, port, user, database options, TLS and replica set, with every value percent-encoded and without the password. It writes it, with the password, to a YAML configuration file with owner-only permissions in the Job's temporary directory. The tools read the file through `--config`, so the command line holds neither. YAML values are double-quoted and escaped.
- **Dump formats.**
  - Mongo archive: `mongodump --archive=<file>`, with `--gzip` on by default and extension `archive`.
  - Mongo directory: `mongodump --out=<dir>`, with `--gzip` optional and extension `dir`.
  - Both dump only the chosen database (`--db`), write to the hidden partial path and are renamed on success, as other dumps are.
  - The dump dialog offers the format, Compress with gzip, extra arguments and the executable.
- **Archive kinds.** The archive info gains Mongo archive and Mongo directory:
  - A file starting with mongodump's archive magic number (`6d e2 99 81`) is a Mongo archive.
  - A whole-file gzip whose decompressed start has the magic is a compressed Mongo archive.
  - A directory holding `.bson` or `.bson.gz` files, directly or in one level of database folders, is a Mongo directory.
  - `mongodump --archive --gzip` writes a whole-file gzip, so a compressed archive is decompressed by sqlr on its way to `mongorestore` and needs no `--gzip`. A directory dumped with `--gzip` holds `.bson.gz` files and is restored with `--gzip`.
- **Restore.**
  - An archive always reaches `mongorestore --archive` through standard input. A whole-file gzip is decompressed on the way, and the Job reports bytes read against the file size.
  - A directory is passed with `--dir`.
  - Every namespace is renamed into the target database with `--nsFrom=$db$.$coll$` and `--nsTo=<target>.$coll$`. A directory of a single database's files uses `--db=<target>` instead.
  - Clean maps to `--drop`.
  - Exit on error maps to `--stopOnError` and is on by default.
  - Parallel jobs map to `--numParallelCollections`.
  - A new option, Leave out indexes, maps to `--noIndexRestore`.
  - Restoring a dump of several databases puts them all into the target; this is documented.
- **Tool discovery.** `mongodump` and `mongorestore` are searched like the MySQL programs, in search order. The missing-program hint names the MongoDB Database Tools (macOS: `brew install mongodb-database-tools`; Debian/Ubuntu: the `mongodb-database-tools` package).
- **Progress.** The dump reports bytes written to the archive, or to the directory.
- **Diagnosis.** The Tool diagnosis reads the tools' `Failed:` lines:
  - an authentication failure gives the password hint;
  - a duplicate key (`E11000`) on a restore gives the Drop existing collections first fix;
  - a server selection or connection failure gives a hint to check the host, the replica set and the SSH tunnel.

- **Schema tools.** `DatabaseTools` gains `schema`, true for relational Drivers with `dump`. ER diagram and Compare with… follow it, so MongoDB's `dump` capability does not bring the relational tools along.

## Testing Decisions

- **Core**:
  - the connection string's encoding and the YAML escaping;
  - the dump and restore command lines for each format and option;
  - the archive sniffing of both Mongo kinds and of compression;
  - the diagnosis of captured `Failed:` lines;
  - `is_database_node` for MySQL schemas.

  Prior art: the tests in `crates/sqlr-core/src/tools/`.
- **Engine, stand-in programs** (prior art: `crates/sqlr-engine/tests/tools.rs`):
  - a dump writes the configuration file with owner-only permissions, and its command line holds no password;
  - a restore streams a compressed archive through standard input with the rename arguments.
- **Engine, real tools**: the round trip of a database with an index into another database was verified by hand with the MongoDB Database Tools 100.20.1 inside the `mongo:7` test container. That covered the rename patterns, the whole-file gzip of `--archive --gzip`, a `--gzip` directory, `--config` with the connection string and password, and the `Failed:` lines the diagnosis reads. No automated test runs the real tools, because they are not installed on the development machine.
- **UI** (`egui_kittest`):
  - the MongoDB dump and restore dialogs and their options;
  - the MySQL schema node menu offering Dump and Restore.

  Prior art: `crates/sqlr-app/src/database_tools.rs` and the tree menu tests in `crates/sqlr-ui`.
- Tests are written first and fail before the change (TDD).

## Out of Scope

- SQL Server. `sqlpackage` takes passwords only on its command line, which the credential rule forbids; a sqlr-native script dump is a separate decision.
- Oracle, ClickHouse, Redis, Elasticsearch, DuckDB and SAP HANA.
- Dumping or restoring single collections, oplog and point-in-time options.
