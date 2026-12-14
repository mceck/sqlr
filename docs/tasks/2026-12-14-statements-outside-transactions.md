---
status: done
---

# Statements that cannot run inside a transaction

## Specs

- [Query execution](../specs/query-execution.md)
- [Agents and terminal](../specs/agents-and-terminal.md)

## Problem Statement

In Manual and Smart commit mode the engine runs the Dialect's begin statement before a write or a schema change. PostgreSQL refuses some statements inside a transaction block: `CREATE DATABASE` fails with "CREATE DATABASE cannot run inside a transaction block", and so do `DROP DATABASE`, `VACUUM`, `CREATE INDEX CONCURRENTLY` and others. The person cannot run them at all unless they switch the Session to Auto first. SQL Server (`CREATE DATABASE`, `BACKUP`, `RESTORE`, …) and SQLite (`VACUUM`, switching the journal mode to WAL) have the same problem.

## Solution

- The Dialect names the statements its server refuses inside a transaction.
- The engine never begins a transaction for them, in any commit mode, and says in the Messages that the statement ran outside a transaction.
- With a transaction open, a Clean or Failed one is rolled back silently first (with a note); one with writes or savepoints refuses the statement locally with "commit or roll back first", so the person's pending changes are neither committed nor lost.
- An Agent's such statement under a Manual or Smart profile waits for an Approval: it takes effect without the person's commit.

## User Stories

1. As a person on a Test (Smart) profile, I want `CREATE DATABASE` to run, so that I do not have to switch to Auto for it.
2. As a person in Manual mode, I want `VACUUM`, `CREATE INDEX CONCURRENTLY` and `DROP DATABASE` to run outside the transaction, with a note that they took effect at once.
3. As a person in Manual mode who only read so far, I want such a statement to end the clean transaction by itself, so that I do not have to press Rollback first.
4. As a person with uncommitted writes, I want such a statement refused before it reaches the server, so that my transaction is not touched.
5. As a SQL Server user, I want `CREATE DATABASE`, `BACKUP` and `RESTORE` to run in Manual and Smart mode.
6. As a SQLite user, I want `VACUUM` and `PRAGMA journal_mode = WAL` to run in Manual mode.
7. As a person whose Agent works under a Manual profile, I want its `CREATE DATABASE` to wait for my Approval, so that nothing takes effect without my decision.

## Implementation Decisions

- **`TransactionImpact::Outside`.** A new answer of `Dialect::transaction_impact`: the server refuses the statement inside a transaction. `TxState::needs_begin` returns false for it.
- **Engine.** Before the begin, a statement whose impact is Outside, with a transaction open on the Session:
  - needs a decision (writes or user savepoints): refused with "This statement cannot run inside a transaction; commit or roll back first", before the previous Result's stream is closed;
  - is Clean or Failed: `ROLLBACK` runs on the transaction's connection, the state closes and the Messages say "The open transaction had no changes and was rolled back" (or the failed-transaction note).
  After the statement ran, when the commit mode is Manual or Smart, the Messages say "Ran outside a transaction: the server does not allow this statement inside one, so it took effect at once".
- **PostgreSQL** (checked against PostgreSQL 17): `CREATE`/`DROP DATABASE`, `CREATE`/`DROP TABLESPACE`, `ALTER DATABASE … SET TABLESPACE`, `ALTER SYSTEM`, `VACUUM`, `CLUSTER` without a table, `REINDEX DATABASE`/`SYSTEM`/`SCHEMA`, `REINDEX … CONCURRENTLY`, `CREATE [UNIQUE] INDEX CONCURRENTLY`, `DROP INDEX CONCURRENTLY`, `ALTER TABLE … DETACH PARTITION … CONCURRENTLY`, `DISCARD ALL`, `CREATE`/`DROP SUBSCRIPTION` and `ALTER SUBSCRIPTION` that names or refreshes publications. The rule lives in `sqlr-core` (`postgres_transaction_impact`), like MySQL's, so the testkit's PostgreSQL-like fake uses it.
- **SQL Server**: `CREATE`/`ALTER`/`DROP DATABASE`, `CREATE`/`ALTER`/`DROP FULLTEXT CATALOG`/`INDEX`, `BACKUP`, `RESTORE`, `RECONFIGURE`.
- **SQLite**: `VACUUM` (also `VACUUM INTO`) and `PRAGMA journal_mode` with a value.
- **Agents.** `policy::ends_manual_transaction` takes the Dialect and also counts statements whose impact is Outside.
- **The person's own runs** get no new confirmation: the statement commits nothing pending (a transaction with writes refuses it), and `DROP DATABASE` is already Destructive.

## Testing Decisions

- `sqlr-core`: unit tests of `postgres_transaction_impact` on every listed statement and on look-alikes that run inside a transaction (`ANALYZE`, `CLUSTER t`, `REINDEX TABLE t`, `REFRESH MATERIALIZED VIEW CONCURRENTLY`, `DISCARD PLANS`, comments and strings).
- `sqlr-engine` `tx.rs` with the PostgreSQL-like fake: no begin in Smart and Manual, the note, the silent rollback of a Clean transaction, the refusal with writes (nothing sent), and Auto unchanged.
- `sqlr-engine` against PostgreSQL 17: `CREATE DATABASE` and `DROP DATABASE` in Smart and Manual mode succeed.
- Dialect unit tests for SQL Server and SQLite; an `sqlr-mcp` policy test for the Approval.

## Out of Scope

- Sidecar Dialects (DuckDB, SAP HANA): their Dialect spec has no per-statement rule.
- `COMMIT PREPARED` and `ROLLBACK PREPARED`, which the classifier treats as transaction verbs.
