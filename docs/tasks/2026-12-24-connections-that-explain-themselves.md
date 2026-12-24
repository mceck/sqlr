---
status: done
---

# Connections that explain themselves

## Specs

- [Connections](../specs/connections.md)
- [Query execution](../specs/query-execution.md)
- [Results and editing](../specs/results-and-editing.md)
- [Explorer and objects](../specs/explorer-and-objects.md)
- [Agents and terminal](../specs/agents-and-terminal.md)
- [Architecture](../specs/architecture.md)

## Problem Statement

A run that cannot connect says "not connected" and logs in up to three times. A saved password that stopped working is never asked again. Tabs on the explorer session stay broken after a lost connection. A failed Apply is told by a toast that disappears. PostgreSQL's `DETAIL` is dropped. A busy MCP port looks like a server that is off.

## Solution

- Every caller reports the error the session failed with, after one attempt.
- A refused login opens the secrets prompt with the server's message, saves the new password once it worked, and runs what was waiting.
- Jobs on the explorer session reopen it after a lost connection, never after a refused login.
- The error panel offers Reconnect and Edit connection; a failed Apply stays above the grid.
- The MCP server shows its failure and tries a busy port again.

## User Stories

1. As a person whose password changed, I want to be asked for the new one, so that I do not need to look for the setting.
2. As a person with an account that locks, I want one login per action.
3. As a person who edits rows, I want the reason an Apply failed to stay until I dealt with it.
4. As a person behind an SSH server, I want to know which hop failed and which file holds the host key.

## Implementation Decisions

- **`Session::connect_failed`** separates a connect that failed from a connection that was lost; only the second is replaced on its own.
- **`Inner::absence`** is the one answer to "why is there no connection".
- **`DriverError::detail`** is a field of its own because it can quote row values: the message is logged and kept in the History, the detail is not.
- **`login.rs` in `sqlr-app`** follows the connects the user started. New secrets are used from memory first and saved after the connect.

## Testing Decisions

- Engine tests count the connects of the fake driver; smoke tests drive the prompt, the panel and the strip.
- The SSH fixture refuses a forward to a closed port. The MCP test holds a port, then frees it.
