---
status: done
---

# Never lose work

## Specs

- [Settings and workspace](../specs/settings-and-workspace.md)
- [Results and editing](../specs/results-and-editing.md)
- [Query editor](../specs/query-editor.md)
- [Data and schema tools](../specs/data-and-schema-tools.md)
- [Agents and terminal](../specs/agents-and-terminal.md)

## Problem Statement

Typed SQL disappears when sqlr quits. Row edits that were not applied disappear without a question on Run, on closing an Editor tab, on Read-only, and when a table's description fails to reload. Closing the dialog of a running dump, restore, transfer or data generation stops it silently, while an import goes on with no outcome. After the first CJK character the editor draws unreadable text.

## Solution

- The open tabs come back after a restart, a crash included.
- Every action that drops unapplied edits asks first, quitting included; Undo brings back a Changeset discarded from the result bar.
- Closing the dialog of a running job hides it. The status bar follows the job, and its end is told.
- The editor lays its lines out again when the font atlas is rebuilt.

## User Stories

1. As a person who quits or loses sqlr to a crash, I want my tabs and their SQL back, so that I do not need to save scratch queries.
2. As a person opening sqlr, I want restored tabs not to connect or run anything by themselves.
3. As a person with staged edits, I want to be asked before a Run, a close, Read-only or a quit drops them.
4. As a person who discarded a Changeset by mistake, I want Undo to bring it back.
5. As a person who closes the dialog of a long restore, I want it to go on, and to know how it ended.

## Implementation Decisions

- **`open_tabs.rs` in `sqlr-app`** writes `open-tabs.json` from the recipes of Reopen closed tab, on its own thread, two seconds after a change and at exit. A lock file gives the file to one window.
- **Text tabs return at once; the others wait** for a click on "Connect and open", or for their Connection to be live.
- **`Discard` in `objects/mod.rs`** gains Run, Read-only and Quit. `QueryTab::unapplied` is the one count of what a close drops.
- **`background.rs`** holds the rule of the five job dialogs: the dialog stays in its slot, hidden, so a failure shows it again with its message and log.
- **Galley cache:** a fixed probe text laid out through egui each frame; a different galley means a new atlas, and the cache is emptied.

## Testing Decisions

- `smoke.rs` drives each question, the restart, the crash, a deleted Connection and an unreadable file through the real window loop.
- The background rule has a unit test and an end-to-end one with a job that does not end.
- The layout cache test installs other fonts between two frames.
