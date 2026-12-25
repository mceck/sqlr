---
status: done
---

# Named parameters in the SQL editor

## Specs

- [Query editor](../specs/query-editor.md)

## Problem Statement

A statement written for an application holds `:name` parameters. sqlr colors them and sends them to the server, which refuses them, so the user edits the statement by hand for each value.

## Solution

Running a statement, a script or an Explain asks for the value of each Parameter in one dialog and sends the statement with the values written in it.

## User Stories

1. As a user, I want to be asked for `:customer` when I run, so that I can keep the statement as the application has it.
2. As a user who runs a statement again, I want the last values offered, so that I change only one.
3. As a user, I want to give a text, a number, NULL or an expression, so that `IN (:ids)` and dates work too.
4. As a user whose colon is not a parameter, I want to run the text as it is.
5. As a user, I want an error marked where I wrote the statement, not where the server counted it.

## Implementation Decisions

- **`sqlr-core/src/parameters.rs`** finds the Parameters with the Dialect's lexer, makes the literals through `Dialect::string_literal`, fills the statement and maps the places back.
- **`sqlr-app/src/parameters.rs`** holds the dialog and is the one way from the editor to a run or an Explain. It fills before the confirmations, so they classify what really runs.
- **Logs:** the engine is told the statement as written and puts it in failure lines in place of the one sent, also inside a sort or a filter.

## Testing Decisions

- Unit tests of the finder, the kinds, the literals and the places; `smoke.rs` drives the dialog by keyboard and by mouse, a script, a cancel and an error's place; `operations.rs` checks the failure line.

## Out of Scope

- `?`, `$1` and `@name`, and parameters of document databases and Redis.
- Keeping values between App sessions; asking for them when an Agent runs a tab.
