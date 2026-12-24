---
status: done
---

# Clear procedures

## Specs

- [Connections](../specs/connections.md)
- [Data and schema tools](../specs/data-and-schema-tools.md)
- [Results and editing](../specs/results-and-editing.md)
- [Settings and workspace](../specs/settings-and-workspace.md)

## Problem Statement

Saving a new connection closes the dialog and leaves the user to find it. A pasted URL with a password is refused. Several buttons do nothing: Export PNG, a double-click in the ER diagram, the SQL filter over MongoDB documents. Import, Generate, ER diagram, Dump and Restore exist only behind a right-click. News is shown as red errors.

## Solution

- A new connection is saved and connected in one click, named after its database, and revealed in the explorer.
- The URL box moves the password to its field and picks the driver from the scheme.
- Buttons without an effect are gone or work; what cannot run says what to do first.
- The data tools are in the Tools menu and the palette, on the explorer's selection.

## User Stories

1. As a person who received a connection URL, I want to paste it and connect.
2. As a person who closed the connection dialog by mistake, I want to be asked before losing what I typed.
3. As a person who does not right-click, I want to find Import and Dump in a menu.
4. As a person whose transfer failed, I want to run it again without filling the wizard again.

## Implementation Decisions

- **`split_url_secrets`** takes the password out before `parse_connection_url`, which goes on refusing one: imports keep their rule. An ambiguous password is refused, never guessed.
- **`FormState::mark_clean` / `is_changed`** compare content, so entries drawing adds and secrets read later are not edits.
- **`DataTool`** resolves to the explorer's own `TreeAction`, so the menus cannot drift apart.
- **`GridState::fixed_rows`** marks rows no query can produce again; the grid drops what needs one.
- **`TreeState::reveal`** scrolls to a node once its row is there.

## Testing Decisions

- Unit tests for the URL split, the suggested name, the change tracking and the driver switch.
- Smoke tests for Save, Save and connect, Discard, and the Tools menu on a selection.

## Out of Scope

- A PNG export of the ER diagram, and the server sort of documents from the grid header.
- `⌘T` keeps opening a tab without a connection; `⌘N` and "+" pick one.
