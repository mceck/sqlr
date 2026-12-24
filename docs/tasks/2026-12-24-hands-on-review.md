---
status: in-progress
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

Each line is ticked after the feature was used in the running app, not after reading its code.

### Workspace

- [ ] Welcome screen, empty and with recent connections
- [ ] Toolbar, breadcrumb, status bar, toasts
- [x] Tabs: open, close, reorder, split, reopen, close all
- [x] Session restore after quitting
- [ ] Command palette and Go to a table
- [ ] Native menu bar
- [ ] Narrow window and UI scale
- [ ] Light theme

### Connections

- [ ] New connection: form, URL, test, save, save and connect
- [ ] Edit, duplicate, delete, copy URL
- [ ] Folders, order, drag
- [ ] Failed connection and wrong password
- [ ] Demo database
- [ ] Import and export of connections
- [ ] Profiles

### Explorer and objects

- [x] Tree, filter, refresh, keyboard
- [x] Context menus of connection, schema, folder, table, view, index
- [x] Table editor: columns, keys, indexes, preview, apply
- [x] Create, rename, truncate, drop
- [x] DDL viewer and Generate SQL

### Query

- [ ] Typing, completion, format, comment, find and replace, multiple cursors
- [x] Run statement, selection, script; stop
- [x] Errors and their position
- [ ] Commit modes, transaction, savepoints
- [ ] Confirmations and read-only
- [x] History and snippets
- [x] Explain and Explain Analyze

### Results

- [x] Paging, fetch all, sort, filter
- [x] Selection, copy, copy as, paste
- [x] Inline edit, add, delete, undo, apply, conflict
- [x] Value panel
- [x] Export

### Tools

- [x] Import a file
- [x] Transfer
- [x] Generate data
- [x] Compare schemas
- [x] ER diagram
- [x] Dump and restore
- [x] Operations panel
- [ ] Administration: sessions, users, server properties

### Settings and help

- [ ] Every Settings section, search, levels
- [ ] Keymap
- [ ] Shortcuts window, About, updates
- [ ] Driver Manager
- [ ] Diagnostics and report
- [ ] Terminal
- [ ] Agents (MCP)

### Other databases (Docker services)

Each one with the features only that driver has.

- [ ] PostgreSQL
- [ ] MySQL and MariaDB
- [ ] SQL Server
- [ ] Oracle
- [ ] ClickHouse
- [ ] MongoDB (sidecar)
- [ ] Redis
- [ ] Elasticsearch
- [ ] DuckDB (sidecar)
- [ ] Snowflake and SAP HANA: the forms only, there is no server to test against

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
- [ ] Welcome: "More databases…" is cut at 1280 px.
- [x] The toolbar says "No connection" while one is selected in the explorer.
- [ ] The only schema of a new connection stays collapsed.
- [ ] Accessibility: unnamed form fields, checkboxes and colour dots; dock tabs missing from the tree.
- [x] Transfer says "Reading the source preview…" while it shows "Load preview".
- [x] Operations entries do not say what the operation was, or show the connection's internal id.
- [x] "Go to a table" and completion show fewer rows than they found; completion is too wide.
- [ ] Import says "Map at least one column" while the columns load.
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
- [ ] Commit-mode menu: names and descriptions are misaligned.
- [x] A right-click on a column header opens the menu of the selected cell.
- [x] "Revert selected cells" is enabled with nothing to revert.
- [x] The value panel does not offer JSON for JSON kept in a text column.
- [ ] Smaller: snippets search alignment, "No saved connections yet." above "New connection", form field widths, "New query tab" and "New editor tab", "Test connection" with required fields empty.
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
