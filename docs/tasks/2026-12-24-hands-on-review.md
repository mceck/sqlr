---
status: done
---

# Hands-on review of every feature

## Specs

- [Connections](../specs/connections.md)
- [Explorer and objects](../specs/explorer-and-objects.md)
- [Query editor](../specs/query-editor.md)
- [Query execution](../specs/query-execution.md)
- [Results and editing](../specs/results-and-editing.md)
- [Data and schema tools](../specs/data-and-schema-tools.md)
- [Settings and workspace](../specs/settings-and-workspace.md)
- [Agents and terminal](../specs/agents-and-terminal.md)
- [Drivers](../specs/drivers.md)
- [Diagnostics](../specs/diagnostics.md)

## Problem Statement

The tests drive the app's loop but nobody had gone through every feature in the installed app, in a real window, looking for friction. This task does it and fixes what it finds.

## Checklist

A line is ticked only after the feature was used in the running app and **every state it names** was seen to be right, not after reading its code or its tests. An earlier version of this list had one line per area and ticked it after the normal case, mostly on SQLite; those ticks were withdrawn, and each line below is tried on the current code.

Every surface is also looked at for: empty, loading, error, disabled (with its reason), read-only, cancelled, disconnected, very long names and texts, many rows, a narrow window, the light theme, and the keyboard alone.

### Workspace

- [x] W1 Welcome: first start, with recent connections (one, many, a long name), without sidecar drivers, narrow
- [x] W2 Toolbar: connection chip (none, selected, connecting, connected, failed), buttons enabled and disabled with their tooltips, narrow window
- [x] W3 Breadcrumb: connection, database, schema, object; copying; a tab without a connection
- [x] W4 Status bar: each connection state, rows and time, selection of one and many cells, sum, stopped early, transaction, running export with Cancel
- [x] W5 Toasts: success, error, long text, several at once, an action in them, closing
- [x] W6 Tabs: open, close, reorder, split, close others, reopen, more tabs than fit, rename, dirty marks
- [x] W7 Closing with pending work: edits, open transaction, running query, running job, several at once
- [x] W8 Session restore: every kind of tab, split layout, a tab whose connection was deleted
- [x] W9 Command palette: search, no match, disabled commands, shortcuts shown, connections
- [x] W10 Go to a table: recent objects, closed connection, loading, no match, long names, views
- [x] W11 Native menu bar: every entry, enabled state, agreement with the in-window menus
- [x] W12 Side panels: explorer, value, history hidden and shown, resized, remembered
- [x] W13 UI scale 0.75, 1.5 and 2; smallest window
- [x] W14 Light theme and System theme on every main surface; accent color
- [x] W15 Command line: version, help, a wrong argument, an option without its value (it opens no file and no URL: that is not a feature)

### Connections

- [x] C1 New connection by form, for every driver: defaults, required fields, port out of range, alignment, order of Tab
- [x] C2 Connection URL: every scheme, password moved to its field, unknown parameter, wrong scheme, malformed
- [x] C3 Test connection: running, success with version, failure, cancelled, required fields empty
- [x] C4 Save; Save and connect; Save password off
- [x] C5 Changing driver in the form keeps what is common; drafts of several connections; Discard changes
- [x] C6 Edit a connected connection; rename; color; profile; agent access
- [x] C7 Duplicate, delete (with tabs open), copy URL
- [x] C8 Folders: create, nest, rename, delete with content, drag connection and folder, move from the menu
- [x] C9 Failed connection: refused port, unknown host, wrong database, wrong password then the right one, timeout, cancelled; Retry, Edit, Details, Copy error
- [x] C10 Lost connection while idle, while running and with an open transaction; the server comes back
- [x] C11 SSH: password, key, agent, jump host, unknown and changed host key, wrong login
- [x] C12 TLS: each mode, missing file, untrusted certificate
- [x] C13 Demo database: first time, again, reset
- [x] C14 Import from every client, with a wrong file, with nothing to import, with duplicates
- [x] C15 Export in every format, with and without credentials
- [x] C16 Profiles: edit, reset, add, delete one in use
- [x] C17 Vault: password asked, saved once it works, vault that cannot be read

### Explorer and objects

- [x] E1 Tree: expand, collapse, loading, empty, failed and Retry, long names, counts, thousands of tables
- [x] E2 Keyboard: arrows, Home, End, Enter, F2, and who has the keys after a click elsewhere
- [x] E3 Filter: match, no match, clear, objects not loaded yet
- [x] E4 Double-click on every kind of node
- [x] E5 Context menu of every kind of node, connected and not, read-only
- [x] E6 Show empty folders; refresh of each level; refresh after DDL
- [x] E7 Table editor, Columns: add, change, rename, delete, reorder, undo, unknown type
- [x] E8 Table editor: Indexes, Constraints, Foreign keys, Triggers, Partitions
- [x] E9 Table editor: Data, Properties, Permissions, DDL
- [x] E10 Preview DDL, Apply, failing Apply, Revert, Refresh with pending edits, open transaction, read-only
- [x] E11 View, materialized view, function, procedure, sequence, index, trigger, schema and database editors
- [x] E12 New ▸ every kind: valid, invalid, name already taken
- [x] E13 Rename, truncate, drop: confirmed, cancelled, failing because of dependents
- [x] E14 Drop of a database in use: Terminate session, Retry drop
- [x] E15 DDL viewer: open, copy, reload, dropped object
- [x] E16 Generate SQL: every template on every kind; it runs as written

### Query editor

- [x] Q1 Typing, selection, word moves, long lines, large file, paste of a large text
- [x] Q2 Undo and redo by groups; undo of cursors
- [x] Q3 Pairs, auto-indent, indent and outdent, line commands, comment
- [x] Q4 Format: statement, script, selection, invalid SQL, each formatting setting
- [x] Q5 Find and replace: case, whole word, no match, replace one and all, wrap
- [x] Q6 Multiple cursors: click, above and below, line ends, next and all occurrences
- [x] Q7 Completion: keyword, table, alias member, schema, quoted names, loading, no connection, Tab, Enter, Esc
- [x] Q8 Run target and statement tint: caret, selection, blank line, comment, `;` in a string, function body
- [x] Q9 Parameters (`:name`): asked, remembered, cancelled, NULL, in a script
- [x] Q10 Error underline: position, long statement, gone after an edit
- [x] Q11 Soft wrap, line numbers, font size
- [x] Q12 History: search, filter, reopen, insert, copy, save as snippet, clear, empty; statements with secrets left out
- [x] Q13 Snippets: new, edit, delete, folder, scope, search, insert, open in new tab, empty

### Execution

- [x] X1 Run statement, selection, script; no connection; connection still connecting
- [x] X2 Stop: before the first row, while fetching, a script; a server that does not answer
- [x] X3 Script: stops at an error, goes on, output, several results, many results
- [x] X4 Messages and notices; rows affected; warnings
- [x] X5 Commit modes Auto, Manual, Smart: switch, switch with an open transaction
- [x] X6 Commit, Rollback, Savepoint, Rollback to; a failed transaction
- [x] X7 Read-only: switch, refused write, results not editable
- [x] X8 Confirm writes and destructive statements: confirmed, cancelled; Production profile
- [x] X9 Idle transaction timeout and its warning
- [x] X10 Per-tab session and shared session; database of the tab
- [x] X11 Explain and Explain Analyze: plan, warnings, hot path, raw text, error, a statement that cannot be explained

### Results

- [x] R1 Grid: no rows, one row, many columns, very long and multi-line values, NULL, empty text
- [x] R2 Paging, Load all rows, row limit, memory limit, custom fetch size
- [x] R3 Sort: local and on the server, by keyboard; no order
- [x] R4 Filter: valid, invalid, no match, completion, clear, with a sort, from a cell
- [x] R5 Selection: cell, range, row, column, several areas, all, by keyboard
- [x] R6 Copy, and Copy as every format; large copy; cancelled
- [x] R7 Column resize, fit, order kept after a new run
- [x] R8 Inline edit of every type; NULL, default, invalid value, multi-line, long text
- [x] R9 Add, duplicate and delete rows; paste cells; paste as new rows
- [x] R10 Undo, redo, revert cells, discard; preview; apply; failing apply; row changed elsewhere
- [x] R11 Read-only results and the reason given in each case
- [x] R12 Value panel: text, JSON, XML, binary, image, array, geometry; edit; wrap; large value
- [x] R13 Export: each format and option, file exists, all rows, cancelled, folder not writable

### Tools

- [x] T1 Import: CSV, TSV, JSON, JSON Lines, XLSX, Parquet; wrong file, empty file, mapping, new table, upsert, rejected rows
- [x] T2 Transfer: between every pair of families once; same connection; query source; new table (presets do not exist: see the open points)
- [x] T3 Transfer and import: progress, cancel, run in background, failure in the middle
- [x] T4 Generate data: each generator, foreign keys, unique columns, preview
- [x] T5 Compare schemas: equal, different, filters, migration script, different drivers refused
- [x] T6 ER diagram: none, one, many tables, drag, relayout, export, refresh, failure
- [x] T7 Dump: each format, options, tool missing, wrong executable, cancelled, file exists
- [x] T8 Restore: each format, objects that exist, hints and retries, cancelled
- [x] T9 Operations: running, finished, failed, cancel, details, empty
- [x] T10 Users and roles: list, new, edit, privileges, drop, no rights
- [x] T11 Sessions and locks: refresh, pause, filter, cancel query, terminate, a blocking tree
- [x] T12 Server properties: search, edit, database sizes, table statistics

### Settings, help, agents

- [x] S1 Each section: every control, its description, limits, wrong value, reset
- [x] S2 Search; levels (global, profile, connection) and where a value comes from
- [x] S3 Data formats: presets, custom, wrong pattern, example
- [x] S4 Keymap: search, record, conflict, reset; Shortcuts window
- [x] S5 About, updates (none, failure without network)
- [x] S6 Driver Manager: installed, available, install, update, remove, failure, archive from disk with review
- [x] S7 Diagnostics: list, details, review of a bundle, kinds in words; old incidents go by themselves, there is no delete; Report a Problem
- [x] S8 Terminal: open, several tabs, colors, copy and paste, resize, exit, wrong shell
- [x] S9 Agents: enable, port in use, copy endpoint, rotate token, install and remove for an agent
- [x] S10 Agent requests: approve, refuse, expire, window in the background, several waiting

### Every driver

The same tour on each server. A cell is `✓` when tried and right, `✓*` when seen right on an earlier build of this review and not looked at again since, `–` when the driver does not have the feature (and the app does not offer it), `open` when a defect or a state is left (see Findings).

| | SQLite | PostgreSQL | MySQL | MariaDB | SQL Server | Oracle | ClickHouse | DuckDB | MongoDB | Redis | Elastic |
|---|---|---|---|---|---|---|---|---|---|---|---|
| Form, URL, test, connect | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓* |
| Wrong password, server gone, retry | ✓ | ✓ | ✓ | ✓ | ✓* | ✓* | ✓* | ✓ | ✓* | ✓* | ✓* |
| Tree: every folder and node | ✓ | open | ✓ | ✓ | ✓* | open | ✓* | ✓ | ✓ | ✓ | ✓ |
| Menus of every node | ✓ | ✓ | ✓ | ✓ | ✓* | ✓* | ✓* | ✓ | ✓ | ✓ | ✓ |
| Open data, paging, sort, filter | ✓* | ✓ | ✓ | ✓ | ✓* | ✓* | ✓* | open | ✓* | ✓ | ✓* |
| Every data type shown | ✓ | ✓ | ✓ | open | open | open | ✓ | ✓ | open | ✓* | open |
| Edit, add, delete, apply | ✓ | ✓ | ✓ | ✓ | ✓* | ✓* | – | ✓ | ✓ | ✓ | ✓* |
| Error message and position | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓* | ✓ |
| Script, notices, rows affected | ✓ | ✓ | open | open | ✓* | ✓* | ✓* | ✓ | ✓ | – | ✓* |
| Stop a running statement | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓* | ✓* |
| Transactions, savepoints | ✓ | ✓ | ✓ | ✓ | ✓* | ✓* | – | open | – | – | – |
| Read-only | ✓ | ✓ | ✓ | ✓ | ✓* | ✓* | ✓* | ✓ | ✓ | ✓ | ✓* |
| Completion and highlighting | ✓ | ✓ | ✓ | open | ✓* | ✓* | ✓* | ✓ | ✓ | ✓* | ✓ |
| Explain, Explain Analyze | ✓ | ✓ | ✓ | ✓ | ✓* | open | – | – | – | – | – |
| Object editors, create, drop | open | ✓ | open | open | open | ✓* | – | – | ✓ | ✓* | ✓* |
| DDL viewer, Generate SQL | ✓ | ✓ | ✓ | ✓ | ✓* | open | ✓* | – | – | – | – |
| Import, export, transfer | ✓ | open | open | open | ✓* | ✓* | ✓* | ✓ | ✓* | ✓ | ✓* |
| Dump, restore | ✓* | ✓ | ✓ | ✓ | – | – | – | – | ✓* | – | – |
| Compare, ER diagram | ✓ | open | ✓ | ✓ | ✓* | ✓* | – | – | – | – | – |
| Administration panels | ✓ | ✓ | open | open | – | – | – | – | – | – | – |

#### Only in one driver

- [x] SQLite: attached databases, table rebuild, file missing or locked or not a database, create if missing, integrity check, properties
- [x] PostgreSQL: Show all databases; partitions; materialized view and its refresh; enum, domain, array, jsonb, range, uuid, bytea, interval, geometry; identity and generated columns; partial and expression index; functions, procedures with notices, triggers; `COPY`; roles, grants on each kind; `LISTEN`; extension objects; custom, directory and tar dumps
- [x] MySQL: Show all databases and System folder; `AFTER` column order; engine and collation; unsigned, enum, set, bit, year, zero dates, json; functions, procedures, triggers, `DELIMITER`; users `user@host`; tree plan; definers
- [x] MariaDB: roles without a host, sequences, its JSON, its plan
- [x] SQL Server: `GO` batches, `PRINT` messages, `IDENTITY`, schemas, `money`, `datetimeoffset`, `uniqueidentifier`, `xml`, stop that ends the session, showplan, several results of one statement
- [x] Oracle: `/` and PL/SQL blocks, `DBMS_OUTPUT`, no server cancel, upper-case names, `NUMBER`, `CLOB`, `TIMESTAMP WITH TIME ZONE`, empty string as NULL, service and SID, text plan
- [x] ClickHouse: no transactions, read-only grid and its reason, arrays, tuples, maps, `Nullable`, `LowCardinality`, wide integers, engines, `SETTINGS`, written rows
- [x] DuckDB: driver not installed, install, in-memory, file, read-only file, nested types, reading a CSV and a Parquet file, transactions
- [ ] MongoDB: install, `find`, chains, `aggregate`, counts, writes, `runCommand`, unsupported syntax and its position, table, tree and JSON views, edit, insert and delete a document, wrong JSON, indexes, views, system collections, dump and restore, server with login
- [x] Redis: databases, prefixes, each value type, edit, add and remove elements, TTL, rename, new key, delete several, more than 10,000 keys, console, read-only, server with login
- [x] Elasticsearch: indices, aliases, data streams, search with paging, aggregations, bulk, ES|QL and SQL, versions 7 and 8, login, three views, edit and delete, wrong request and its error
- [x] Snowflake, SAP HANA, Db2, H2 and generic JDBC: form, required fields, URL and the failure of a connection; there is no server to test against

## Findings

Ticked when fixed.

- [x] A SQLite result with rows left locks the file: a change from another tab waits 5 s and fails with "database is locked".
- [x] A line break in a grid cell shows as an empty box: the font has no `⏎`.
- [x] "Add row" moves when pending changes appear, and another button takes its place under the pointer.
- [x] A failed Apply or filter ends paging of the result that stays on screen.
- [x] The Apply error stays after the edit that caused it was undone.
- [x] Settings › Editor: descriptions that belong to other settings, one text for every formatter setting.
- [x] Settings: the unit after the "No limit" checkbox, a truncated label, "0 means no cap" next to a checkbox.
- [x] Driver settings show literal backticks; SQLite speaks of a "server default".
- [x] The toolbar cuts the connection name with free space next to it.
- [x] Welcome: "More databases…" is cut at 1280 px.
- [x] The toolbar says "No connection" while one is selected in the explorer.
- [x] The only schema of a new connection stays collapsed.
- [x] Accessibility: unnamed form fields, checkboxes and colour dots; dock tabs missing from the tree.
- [x] Transfer says "Reading the source preview…" while it shows "Load preview".
- [x] Operations entries do not say what the operation was, or show the connection's internal id.
- [x] "Go to a table" and completion show fewer rows than they found; completion is too wide.
- [x] Import says "Map at least one column" while the columns load; a file read before the table was described was never mapped by name, and a table that could not be described kept a spinner for ever.
- [x] The filter bar loses the focus after Enter, also when the filter failed.
- [x] Applying a filter drops the sort.
- [x] A script with a failed statement looks successful.
- [x] Output, Messages and "N rows affected" have no left margin.
- [x] The find bar has no match count and no close button.
- [x] The error mark stays after the failing line changed.
- [x] The editor's context menu has no "Run statement"; Cut and Copy are enabled without a selection.
- [x] "Open table to edit" for a result that comes from no table.
- [x] Tab context menu: odd order, "Eject" is unclear, no "Close others".
- [x] Running without a connection only shows a toast instead of offering the choice.
- [x] Commit-mode menu: names and descriptions are misaligned.
- [x] A right-click on a column header opens the menu of the selected cell.
- [x] "Revert selected cells" is enabled with nothing to revert.
- [x] The value panel does not offer JSON for JSON kept in a text column.
- [x] Smaller: snippets search alignment, "No saved connections yet." above "New connection", form field widths, "New query tab" and "New editor tab", "Test connection" with required fields empty.
- [x] A notice above the grid took the keyboard from it: ⌘Z did nothing after a failed Apply.
- [x] Table editor: a new column was called "column1" and what was typed next was lost.
- [x] Generate data fails on a table that already has rows: the key sequence starts again from 1. Values from another table could not be read on SQL Server and Oracle (`LIMIT`).
- [x] Compare schemas from the Tools menu says "needs a connection" with one selected.
- [x] ER diagram: a line passes behind the table between the two it joins, and does not reach the columns.
- [x] View menu ends with an empty separator; Operations sat in File beside Quit; "New connection" without "…".
- [x] "Add row" with rows still to load: the next page came in under the new row and what was typed landed on a row of the table.
- [x] The time of a result counted the pauses between its pages: 1 ms became 1404 ms.
- [x] Status bar: "Load all rows" and the caret's position overlap at 1280 px.
- [x] Tab in the grid left it instead of going to the next cell.
- [x] A new query started scrolled where the last one was, loading pages nobody asked for.
- [x] The completion list stays open over the statement after ⌘↵.
- [x] "Applied 1 change" covers Export…
- [x] The restored tab of a table editor has a query's icon.
- [x] A right-click in the explorer leaves another row selected.
- [x] Import and transfer only find out at the first row that a required column has no value.
- [x] Transfer on one connection could never work: five steps, then "use INSERT … SELECT". The target it proposed was the source itself.
- [x] Transfer: options for a new table that make no sense, cut hints, a window that changes height at every step.
- [x] A table made by a transfer does not appear in the explorer.
- [x] The index, foreign key and trigger forms offer parts the database does not have; an empty check could be applied.
- [x] A table without a key only said "Read-only": it now offers "Add a key…".
- [x] The result bar said "No pending changes" before it knew whether the table can be edited.
- [x] ER diagram, Dump and Restore are off with a connection's tab in front and nothing selected in the explorer.
- [x] Restore warned that it replaces the whole SQLite database, and asked to confirm it, for a script that only runs on it.
- [x] Compare proposed to compare a schema with itself, or with another kind of database.
- [x] The result of a comparison was unreadable: objects side by side over the filters, definitions one letter wide.
- [x] The driver list of the connection form showed 7 of 9 databases, without their marks.
- [x] A snippet with no SQL could be saved; using it did nothing.
- [x] Cmd+T opened a tab with no connection where "+" takes the one in front.
- [x] The Operations count included the reads the app does by itself.
- [x] Connection form: fields out of line, "Show secrets" on tabs without secrets, SSH fields shown with the tunnel off.
- [x] PostgreSQL arrays are called `_text` instead of `text[]`.
- [x] A double-click on a function, a procedure or a sequence did nothing.
- [x] "Add a key…" is offered on a view and a materialized view.
- [x] An empty read-only result showed a blank grid.
- [x] A long name in the explorer went past the panel and hid the count.
- [x] The explorer could not be walked with the arrow keys.
- [x] With more tabs than fit, a new tab opened out of sight, and the active tab's mark was drawn over the "+".
- [x] A restored tab not yet looked at did not count as open: the same object opened a second time.
- [x] Object options asked for a key and a value nobody can guess ("Add option").
- [x] An object that cannot be changed showed its fields off without a reason.
- [x] Permissions of an object: no margin, and the roles listed under "Object".
- [x] A context menu could start with a line.
- [x] "Open table to edit" on a result whose table has no key opened the same read-only rows.
- [x] `CALL` and `CREATE` said "0 rows affected"; a server's notice went unnoticed behind the Messages pane.
- [x] A short binary value ended with "…" as if it were cut.
- [x] Dock tabs had no accessible name.
- [x] Menu commands with nothing to act on (Commit, Run, Export connections…) looked enabled and did nothing.
- [x] The tab menu had "Close tab" last, no way to rename a tab, and splitting only by dragging. "Reopen closed tab" was in no menu.
- [x] The only schema of a connection stayed closed; the demo's connection too.
- [x] In a narrow tab "Export…" was drawn over "No pending changes".
- [x] Go to a table said "No matches" without telling that a closed connection's tables are not listed; "1 matches"; no Page Up and Page Down.
- [x] The split groups were lost at a restart.
- [x] In a split below, the editor kept its height and left no row of the result in sight.
- [x] A strip with more tabs than fit pushed the tab's content down by a scroll bar.
- [x] "Open transactions on …" for a single one.
- [x] Importing connections never recognised one made in sqlr as already saved: the form writes the switch and the port of a tunnel that is off.
- [x] The profile window dropped the edits, and a new profile, when another one was chosen; a user profile was deleted without asking; the reset question was far from its button.
- [x] A connection test started with a wrong port, could not be stopped, and its old outcome stayed after the values changed.
- [x] "Connection refused (os error 61)" and the like did not name the server nor say what to check; the tree cut the reason off.
- [x] A wrong value was named at the end of the form, not under its field; free properties were out of the form's columns.
- [x] Export and import: driver ids in place of names, "TLS" for a mode that may go without it, boxes without a name, Select all beyond the search, "1 migration notes", a recognised format named for a file that was not.
- [x] The explorer's filter was silent when nothing matched, did not tell that schemas not opened are left out, and Esc did not clear it.
- [x] Table editor, Columns: a message pushed the whole table down while typing; every row repeated "default expression" and "generated expression"; long types were cut with no way to read them; Tab reached a field out of sight; the controls had no accessible name; a wide window stayed half empty.
- [x] "This will ALTER … DROP on …" and "This will dropIndex drops an index on …" were not sentences.
- [x] Table editor: the DDL preview offered Apply for a definition with errors; an error on another page did not say where; line numbers were wrong next to wrapped lines; "index1" collided with another table's.
- [x] A table could only be chosen in the object's own schema and without a filter, also among thousands; a schema without tables said "Loading tables…" for ever, and one that failed was read again on every frame.
- [x] With Read-only switched on in the toolbar, a table editor, its Permissions and the administration tabs still changed the server: the switch was about the tab's session, the apply ran on the explorer's.
- [x] The status bar spoke of rows and pages on every page of a table editor; the DDL page used half of its height with nothing pending.
- [x] After Rollback the grid went on showing (and would have edited) the values that were undone.
- [x] PostgreSQL: a row changed in a large table left the page after Apply, because the rows were read again without an order.
- [x] The status bar's "Load all rows" was drawn over "Terminal" while a transaction was open.
- [x] Partitions page: the list of tables to attach was always empty (nothing asked for the tables); the example of the bounds was a range's whatever the partitioning.
- [x] A view's query and a routine's body had a small fixed box with half a page empty under it, and a long one could not be scrolled; the fields of Properties were out of line; most fields of the object forms had no accessible name; "written as is" captions.
- [x] Applying a change to a table whose Data page (or an Open data tab) had more rows to load waited for ever: the app's own open cursor kept the table locked. The same with a DDL typed in another tab, and with a clean Manual transaction. "Applying…" had no way out.
- [x] A refused Drop said "other objects depend on it" without naming them, closed the question and left the user to start again to choose Cascade. Failed single statements said "Statement 1 of 1 failed".
- [x] An editor left open on an object renamed or dropped in the explorer kept the old name and then showed a bare "not found" stuck to the window's edge; the renamed row lost its selection.
- [x] A new index or trigger opened with a red error, showed its name twice and had its Table field out of line with the others.
- [x] MariaDB: an edit of a result over a derived table was prepared for the table named like its alias.
- [x] Elasticsearch: saving a document found by a partial search dropped its other fields.
- [x] An empty password could not replace a refused saved one.
- [x] PostgreSQL before 18: a generated column made in the form was written as virtual and refused.
- [x] A run on a server that went away said that the connection is up.
- [x] Documents stopped at the first page, could not be edited from the table, and stayed editable in a read-only session.
- [x] Oracle: results were cut, some types missing, Stop did not reach the server; SQL Server ids and lengths were lost in a load; ClickHouse offered an import that cannot run.
- [x] A comparison reported constraint names that the server had made up.
- [x] PostgreSQL: after a load that brings its own ids the next insert failed on a duplicate key.
- [x] PostgreSQL: a comparison proposed to drop or detach partitions of a third schema.
- [x] MySQL, MariaDB: `ZEROFILL` and `YEAR` 0 lost their zeros; `CREATE TABLE … AS` did not say how many rows it wrote; PRIMARY offered a rename the server refuses.
- [x] MySQL, MariaDB: a new function did not work with the form's defaults; a moved new column took two statements.
- [x] Transfer: one statement per row; one very long CSV line refused the whole file; an INSERT export without the schema.
- [x] Triggers were not in the tree; completion did not offer tables of other schemas; no key went from the editor to the grid or the tree (F6).
- [x] The transfer wizard went on saying "Reading the source…" after the source had failed.
- [x] With the work area split, a change of tab, a click on its title or a restart left the keyboard in another tab's editor, or nowhere: what was typed went to a tab that ⌘↵ did not run.
- [x] The size of the window and of the panels was lost at every start.
- [x] The history showed the internal id of a deleted connection.
- [x] The panes of a script with many results went out of the window: Output, Messages and Explain could not be reached.
- [x] In a narrow group Explain covered "Messages", "Export…" the read-only reason, and the ER diagram's last button was cut.
- [x] At a UI scale of 200% the window could be made too small for its dialogs' buttons.
- [x] The question before a write said "modifies data" of a misspelled SELECT.
- [ ] MariaDB: JSON is plain text in results, since the server does not mark it; before the first connection the editor uses MySQL's dialect. By design.
- [x] MySQL, MariaDB: only the first result set of a procedure was shown.
- [ ] MySQL, MariaDB: no choice between stored and virtual for a generated column; global privileges are not listed (the page says so).
- [ ] PostgreSQL: no folder for types. Two profiles of one database count as two databases in a comparison.
- [ ] Files: dates and decimals go to Parquet as text; an empty text comes back as NULL from CSV and XLSX.
- [x] SQLite: renaming a column, changing its type and adding a column in one Apply failed on a table with a partial index, view or trigger that names the column.
- [x] SQLite: a rebuild that also deletes a column did not name it in the question.
- [x] MongoDB: collections could not be created or renamed from the menus; UUIDs showed as base64; the Tree view had no keyboard; a failed Fetch more replaced the documents already loaded; after the driver process died each tab failed once.
- [x] MongoDB: a save did not check whether the document changed meanwhile; UUIDs of the old subtype 3 were base64.
- [ ] MongoDB: a tab open on a renamed collection keeps its text; with the server away a run takes about 30 seconds to say so.
- [x] Elasticsearch: saving did not check whether the document changed meanwhile and dropped a changed `_id` without a word; numbers above signed 64 bits showed as text; the tree did not refresh after a script created an index.
- [x] MongoDB, Redis: "Connected" while the server is gone, until something is run.
- [x] Redis: a New key draft was lost when the name is taken; Escape dropped the focus of the console.
- [x] The Delete key did nothing on selected rows; a restored active tab was not scrolled into view.
- [x] On a document tab Explain, Format SQL, Commit and Rollback look enabled.
- [x] No New sequence on MariaDB, no folder for MySQL events, no functions in completion; a dump replaces a file without asking.
- [x] Any edit of a connection, even its color, asked for the password again; one typed in the form with "Save password" off was dropped.
- [x] Drop of a database: PostgreSQL offered a Cascade it does not have; its sessions could only be ended one by one, each with a question; the old error stayed after they were gone; the editor of the dropped database stayed open.
- [x] DDL tab: its bar did not look like the object editor's; a failure was a line in red with nothing to do about it.
- [x] The explorer's scroll bar, wider under the pointer, covered the row counts.
- [x] PostgreSQL: the DDL of a partition described a plain table, and gave its parent's triggers as its own.
- [x] Formatter: `CREATE OR REPLACE` and `INSERT OR UPDATE` were broken before `OR`.
- [x] **"Search every table" and ⌘P opened two connections per database of the server and kept them: on a server with a hundred databases every other client was refused ("too many clients already").**
- [x] ⌘P said "No matches" while the tables were still loading, showed views as tables, and put the caret before a text brought from the explorer.
- [x] Explorer menus: "Copy name" on `tables`, "Refresh" on a function, a submenu for a single kind.
- [x] Generate SQL: a wide table's INSERT and UPDATE were one endless line, and INSERT wrote NULL into the id the database numbers.
- [x] The notice of an unclean shutdown covered the menus, the connection and Run until it was dismissed: it is a strip under the toolbar.
- [x] A reconnect read the catalogs of every other database again; "too many clients already" did not say what to do.
- [x] Settings: descriptions at uneven distances from their controls, an eye for Agents, a disabled Apply that looked enabled.
- [x] "Operations (1)" appeared in the toolbar and pushed the icons and the connection aside, under the pointer: it is at the end of the status bar's right group, and hides the panel too.
- [x] Read-only switched on in the settings or in a profile did nothing until the next connect: open sessions, menus and grids kept offering writes. It reaches them at once.
- [x] The breadcrumb's list of databases hid the one in use among hundreds and had no filter.
- [x] A tab moved to another database could not go back to the connection's own: its list left it out.
- [x] At 800 pixels the menus unfolded and cut the connection's name: they fold before the transaction controls.
- [x] Settings at a UI scale of 2: the last sections could not be reached, the list ran out of the dialog, and choices stood in a column.
- [x] **SQL Server: after some errors the server ends the whole transaction, and the app still showed it open: the next writes were committed at once.** MySQL and MariaDB after a deadlock are to be checked.
- [x] DuckDB: results could not be edited, JSON and Parquet were missing, errors had no place, savepoints were offered.
- [x] A URL whose driver was missing was lost; Db2 and H2 had no field for the jar; Snowflake said "HTTPS request failed" for everything; a connection kept the old driver after a new install.
- [x] ClickHouse: numbers inside JSON, arrays and maps were strings. Oracle: the table editor and the DDL took up to 13 seconds.
- [ ] SQL Server: hierarchyid, geography and geometry show as hex; `money` above 900 billion shows only the digits its client delivers; triggers have no form.
- [ ] Oracle: no packages, synonyms or row counts in the tree; named time zones show in UTC; collections, objects and cursors are placeholders.
- [ ] DuckDB: a syntax error marks a manual transaction as failed; no object editors, DDL or Compare (the sidecar protocol does not carry them).
- [x] Dialogs: a white strip between the header or the footer and its line.
- [x] In a small window, or at a UI scale of 2, New connection ran out of the screen on both sides and the palette past its bottom; the window had no smallest size.
- [x] Diagnostics, Report a problem and About could not be found in the command palette.
- [x] Closing the history from its own list, or a tab from the File menu, gave the keyboard back to a widget that was gone; with an accessibility client the app could stop.
- [x] A result that is not complete did not say so; the run controls moved while something started or stopped.
- [x] Pasted rows went to the wrong columns when their header named others.
- [x] A stopped statement stayed listed as running after its connection was given up.
- [x] Running a statement again lost the widths given to its columns.
- [x] A dump and the import wizard replaced a file without asking.
- [x] MySQL: events were not in the tree; a transaction undone by a deadlock still showed as open.
- [x] A load into a GENERATED ALWAYS identity gave the rows new ids.
- [x] `:name` parameters (Q9) did not exist: the user wanted them, see [Named parameters](2026-12-25-named-parameters.md).
- [x] A lost server still shows as connected after a statement failed because of it.
- [x] SQL INSERT export and copy name generated columns, so the script fails.
- [x] No keyboard command sorts a column.
- [x] Soft wrap cuts words in two.
- [x] Smaller, in execution: Explain offers Retry where it cannot help; a `select` without columns says "1 row affected"; Explain errors have no position; the first password question says "The server refused the login"; History ▸ Insert glues the text at the caret; the "Cancelled" toast of an export does not say what.
- [x] A tall window opened a few pixels off and moved under the pointer in its first frames.
- [x] A tab dropped in a window of its own lost the focus (Run and the status bar were about the tab behind it), and nothing in its menu brought it back.
- [x] "Close all tabs" with several edited tabs asked about the last one only and left the others open; with a transaction as well, two questions lay over each other.
- [x] Settings: Escape dropped unsaved changes without a question; Save stayed enabled with two actions on one shortcut and the notice did not name them; a wrong date pattern was accepted in silence; "-1" decimals; the unsaved-changes note changed side.
- [x] Terminal: with the history on screen the cursor was drawn over an old line; its settings said twice when they apply.
- [x] ClickHouse: a connection without TLS read the certificates of the computer first, and failed when they could not be read.
- [x] Palette: "New connection" offered "New query tab on the current connection" first; the demo database was only on the welcome screen.
- [x] Connection form: it opened scrolled where it was left; unknown URL parameters vanished in silence; an unknown scheme was said to be for another driver; "Discard changes" did not say which connection; "+" on a new connection did nothing.
- [x] Agent requests: the one waiting next opened under the pointer, so a double click on Allow allowed it unread; Deny had no focus on it and nothing said that more were waiting.
- [x] Toasts covered the buttons of an open dialog, or went behind it after a click.
- [x] Settings: Enter in a number or in the search saved and closed the window; the mark of a changed value was a hollow square; a busy MCP port was told twice.
- [x] Results: numbers of a column without a type (SQLite `count(*)`) stood on the left.
- [x] Agent requests: one that expired while the person was away left no trace; a notice now stays until it is dismissed.
- [x] Reconnect after a lost server put a tab in Manual commit back to Auto-commit, and dropped its read-only switch, without a word.
- [x] Table editor: deleting a column and renaming the next one dropped the renamed one and gave its name, and its place, to the values of the deleted one; a column added after deleting the last one took over its values. Compare schemas took two unrelated columns in one position for a rename.
- [x] Compare schemas: the side-by-side definitions cut the ends of the lines, where they differ, and marked an equal last line as changed.
- [x] ER diagram: no way to read a name when zoomed out far; no pinch.
- [x] **Settings: the first character typed in a field took the keyboard away from it, and the rest was lost.**
- [x] **Grid: a double click on a NULL and a click elsewhere left an empty text as a pending change.**
- [x] About did nothing on Windows and Linux, and was not in their Help menu; Report a Problem did not focus its note.
- [x] The explorer could not be hidden; failed and cancelled operations had the same mark; the last lines of a compared definition were cut.
- [x] The lists of the administration panels were blank when a search found nothing.
- [x] A diagram or a compare failed for good once the server had closed the connection; Compare proposed a connection that is down.
- [x] PostgreSQL: the CREATE TABLE of a serial column named a sequence that did not exist. Import called a workbook "not UTF-8".
- [x] The dot of a connection stays green while a tab says that nothing is listening.
- [x] No key goes from the SQL editor to the grid or the tree.
- [x] Settings: the safety flags of a profile looked off at the level of a connection; a section that is the same for every connection could not be edited there.
- [x] The search of the Shortcuts window did not take the keyboard; ⌘F did nothing from the grid.
- [x] Terminal: closing it, restarting it or quitting ended a running command without a question.
- [x] Diagnostics: incidents were named by their internal kind. A damaged driver archive was "not usable" with a technical reason.
- [x] Agents that went away without a word held their session: after eight, every new one was refused for up to 30 minutes.
- [x] Without a network the update check showed the address of a request, and a driver download said that the release has no driver files.
- [x] Agent requests: a destructive one had the color of any write.
- [x] macOS: no Window menu, so ⌘M, Zoom and full screen were missing from the menus; Explorer and Terminal did not show their keys.
- [x] "Delete" in the menus of a connection and of a snippet did not tell that it asks first; the Driver Manager was titled "Drivers"; the setting for destructive statements did not name UPDATE without WHERE; About had the icon of a warning.
- [x] The question before quitting read "Quit and stop: an export?".
- [x] Oracle: a large page took seconds (20 MB: 13 s), because its answer was read again from the start at every packet.
- [x] A URL pasted after one with `sslmode=require` kept that mode without showing it; PostgreSQL did not say where the SSL mode is changed when the server has no TLS.
- [x] Transfer: every time with a zone failed from PostgreSQL to SQL Server and from Oracle to MySQL and DuckDB; a ClickHouse table with bytes that are not text could not be read; new Oracle tables counted bytes instead of characters; a column mapped twice, or an option the target does not have, was told only after the run; the connections left out of the lists were not named.
- [x] **SQL Server: "Skip bad rows" lost the whole load at the first value that does not convert.**
- [x] "Copy as INSERT" did not name the schema and wrote NULL where a new row shows DEFAULT; the CSV formula guard could not be switched off.
- [x] A statement inserted from the history split the one at the caret.
- [x] Generate data: a comma could not be typed in "One of", arrays started with a value no server takes, a column taken out and put back lost its generator.
- [x] Small windows: the outcome of a dump, a restore and of generated data was out of sight; the actions and privileges of Users and roles could not be reached; the locks covered the sessions.
- [x] PostgreSQL: a login without rights did not see that other sessions exist, and "No session waits" was said when the locks could not be read.
- [x] Oracle: a block that only prints said "1 row affected". Oracle, SQL Server: comparing with a schema that does not exist showed it as empty, with everything to create.
- [x] MongoDB, Elasticsearch: ⌘T beside such a connection opened a SQL tab with no connection to choose. Elasticsearch: with the server gone the tab showed the HTTP client's text.
- [ ] Transfer: a saved transfer (preset) does not exist; DuckDB and SAP HANA cannot update rows by key (the sidecar protocol does not carry it).
- [ ] Not seen: MongoDB dump and restore, since its tools are not on this machine.
- [x] Elasticsearch: `POST /_query` and `POST /_sql`, as Kibana writes them, showed raw JSON instead of the grid, and the manual did not tell of `ESQL …` and `SQL …`.
- [x] A cell that cannot be edited said nothing when it was double-clicked; a menu opened with the mouse did not take the arrow keys.
- [x] Oracle: `VARCHAR2(40 CHAR)` was shown as `VARCHAR2(40)`.
- [x] A failed SQLite restore did not show the line that stopped it; a stopped restore, load or data generation did not say what it left behind.
- [x] MySQL: a mistyped user was answered with an unknown authentication plugin. A JDBC driver jar that is not there was reported as a missing class. Deleting a connection did not say which staged edits go with it.
- [x] **Oracle: every load of about 300 rows or more failed (ORA-01000) and wrote nothing**; so did a long list in the explorer.
- [x] **Users and roles: the privilege grid moved while it was edited, so a second click could grant on the wrong table.** After a change refused halfway MySQL and MariaDB ran the applied statements again; the role form lost the keyboard after an error.
- [x] The explorer kept the old row counts after an import, a transfer or generated data; a double click on "Stop restore" started the restore again.
- [x] MySQL, MariaDB: "Member of" granted a role but did not make it active at login.
- [x] **macOS: Quit in the Dock and a logout ended the app without asking, and lost staged edits and open transactions.** A quit or a menu command with the window minimized did nothing until the window came back; so did closing a minimized window skip the question.
- [x] After such a quit the next start said that the session "did not close cleanly", and the file that tells agents about the server stayed.
- [x] A connection without secrets (a SQLite file imported from another client) opened an empty "Connect to" prompt.
- [x] Redis over TLS: a slow first read of the system's certificates passed for a server that does not answer.
- [x] Rename… in the Edit menu was on with any tab open, and did nothing there. In full screen the Window menu still said "Enter Full Screen".
- [ ] SQL Server has no Users and roles, nor Sessions and locks.
- [ ] A combo box opened with the mouse does not take the arrow keys (egui's own).
