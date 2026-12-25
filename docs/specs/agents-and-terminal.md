# Agents and terminal

sqlr exposes a local MCP server while it runs, so AI agents can inspect the connections the person has exposed, run statements, page results, work in open editor tabs, show objects in the app, save snippets and manage configuration. sqlr installs its server entry into the agents it finds on the machine and ships a set of sqlr skills that teach agents its workflows. The same workspace holds an integrated terminal where the person runs an agent, Claude Code or any other shell tool. This spec describes the server, its security and exposure model, Agent installations, the sqlr skills, the tool surface, approvals, and the terminal. Agents act with the person's rights, so every capability is gated by explicit consent, the existing profile safeguards, or both.

## Concepts

- An **Agent** is an AI client connected to the MCP server. Agents are external clients: sqlr has no built-in chat and no built-in MCP client.
- The **MCP server** is the loopback HTTP endpoint the app hosts for the length of one App session. It has no daemon and outlives nothing.
- **Agent access** is the level a Connection grants to Agents: `None`, `Read` or `Write`. `None` is the default and means the Connection is invisible to Agents.
- An **MCP session** is one Agent's connection to the server. Its Sessions, Results and open transactions end with it.
- An **Agent Session** is an engine Session opened for one MCP session on one Connection. It is separate from the explorer's Session and from every Editor session, so an Agent never shares a transaction with the person or with another Agent.
- An **Approval** is the in-app dialog where the person allows or denies a statement or a configuration delete that an Agent requested.
- A **Safety flag** is a setting or profile field that can be tightened but not relaxed through the Agent surface.
- The **Integrated terminal** is the PTY-backed shell docked at the bottom of the workspace. It is available to the person only.
- The **Terminal workspace** is the persistent folder the Integrated terminal starts in. It holds the agent guidance and the sqlr skills.
- A **Detected agent** is a supported agent client whose configuration or installation sqlr finds on the machine.
- An **Agent installation** is sqlr's server entry in a Detected agent's user-level configuration. The person creates it with Install, and sqlr keeps it current.
- A **sqlr skill** is one of the `sqlr-*` agent skills. Each teaches an Agent one sqlr workflow; they live in the repository, the app embeds them, and the Terminal workspace holds a copy.

## Behaviour

### Enabling and server lifecycle

The MCP server is off by default. Settings → Agents turns it on, and clicking the MCP status dot in the status bar toggles it. Enabling the server exposes no Connection: exposure is a separate per-Connection decision.

The server binds `127.0.0.1` on a configurable port, default `47821`, in the range 1024 to 65535. It speaks MCP Streamable HTTP at `/mcp`. There is no wildcard binding, no IPv6 wildcard and no Unix socket option, and no TLS: the listener is loopback-only and authenticated.

Starting the server:

1. Read the persistent bearer token from the Credential vault, generating and storing one when absent.
2. Create the data directory when needed and bind the listener.
3. Build the session manager and router.
4. Write the discovery file.
5. Report `Running`.

A failure at any step leaves the rest of the app running and reports a precise status:

- `Port busy` when the address is already in use, with no discovery file left behind;
- `Keychain error` when the vault or its key cannot be read;
- `Error` for an unavailable data directory or any other startup failure.

A busy port is tried again every 30 seconds, because the program holding it is often another sqlr about to quit; the status stays `Port busy` meanwhile. Any failure is retried when the port changes, when the server is disabled and enabled again, or on request: **Retry** beside the error in Settings → Agents, or a click on the status dot, which is red while the server is on but not running, with the error in its tooltip.

Stopping the server stops accepting requests, cancels in-flight tool calls, denies pending Approvals, drops every MCP session together with its Agent Sessions and Results, removes the discovery file, and reports `Stopped`. Disabling the server at runtime does the same, and quitting the app stops the server before the process exits.

Changing the port restarts the listener and drops active MCP sessions. Rotating the token replaces its vault value, updates the in-memory verifier, drops every MCP session and Agent Session, and keeps the listener bound. Both actions are explicit Settings actions that state their effect before they run.

The server accepts at most eight MCP sessions at once. A ninth takes the place of the session unused for longest when that has had no call for five minutes, since an agent that was closed seldom says so; otherwise it receives a structured error. Only session identifiers issued by the capped session manager select a managed MCP session; unregistered identifiers share the stateless context and its tab budget. A session is idle when it has no in-flight tool call and no recent Result activity for 30 minutes; the end of a tool call counts as activity, so a call that ran longer than that does not get its session closed right after it returns; an idle sweep runs every 60 seconds, closes idle sessions, and closes Results older than their TTL.

### Endpoint security

Every HTTP request carries `Authorization: Bearer <token>`, including the initialize request. The token comparison is constant-time. A missing or wrong token receives `401 Unauthorized` with `WWW-Authenticate: Bearer`.

`Host` is accepted only as `127.0.0.1:<port>` or `localhost:<port>`. An `Origin` header is accepted only as `http://127.0.0.1:<port>` or `http://localhost:<port>`; a request without `Origin` is accepted for ordinary non-browser clients. Every other value, including `null`, receives `403 Forbidden`. No CORS preflight is served.

Only MCP tools are exposed. The server implements no resources, prompts, sampling, elicitation or server-initiated requests.

Tokens carry 256 bits of OS randomness, encoded as unpadded base64url (43 characters). The token lives in the shared Credential vault, under a namespace separate from connection credentials. Its only stored form is the encrypted vault value; TOML files, the discovery file, logs, Incidents, tool results and `Debug` output carry everything else. Rotating the token is the containment action for a leaked token.

The initialize response carries the server instructions described under [Initialize instructions](#initialize-instructions).

### Discovery file

A running server publishes `mcp.json` in the data directory with the URL, process id, protocol version, application version and start time. The file carries endpoint metadata only, and the token stays in the Credential vault.

The file is written atomically through a private temporary file and a rename. On Unix it is mode `0600`; on Windows it inherits a user-scoped access list. A stale file is overwritten on the next successful start and removed on stop or disable. The server does not start when the data directory is unavailable.

### Agent access

Each Connection stores an Agent access level:

- `None`: Agent-facing lists include only exposed Connections, and every data tool that names this one returns `not_exposed`.
- `Read`: Agents browse and query with reads only. The Agent Session is read-only on the server, and the family classifier rejects modifying statements before execution.
- `Write`: Agents browse and run modifying statements, while the Connection profile still decides commit mode, read-only mode, write confirmation and destructive confirmation.

The person sets the level in three places that share one store path: the connection dialog, which shows Agent access directly below the Connection details, the Explorer context menu, and the connection list in Settings → Agents. Changes apply immediately and are saved even while the server is off. `None` is the default for a new Connection, an Agent-created Connection and a duplicated Connection, and imports keep it at `None`. The Agent write path rejects a payload that contains it.

Agent access is stored with the Connection and serialized with a default so existing `connections.toml` files load unchanged.

An exposure change applies to new Agent Sessions. Setting a Connection back to `None` also closes its open Agent Sessions at once.

### Agent sessions and connection lifecycle

The engine keeps a third kind of Session beside the explorer's Session and Editor Sessions: an Agent Session per MCP session and Connection. Two MCP clients on one Connection have separate transactions, and an Editor tab has a third.

Connections open lazily on the first catalog read or query. The app connects the explorer's Session when needed, so the Explorer shows the Connection, and opens the Agent Session for the work. The tool surface offers no connect or disconnect operation, so a Connection the person is using stays up.

Catalog tools (`browse`, `describe_object`, `get_ddl`, `search_objects`) read through the explorer's catalog state and use it for the catalog query. `run_query` runs on the Agent Session. A Connection the person already had open stays open after the Agent is gone.

When credentials are missing, for example because the Connection does not save secrets and no in-memory secret exists, the tool returns `secret_required` naming the Connection and the secret field keys, never their values. The Agent may write the secrets through the configuration tools.

On MCP session end, idle timeout, token rotation, server stop or application quit, the app cancels in-flight queries, closes the session's Results, closes every Agent Session for that MCP session and rolls back its open transactions. A metadata Session opened only for that Agent is closed too; a Connection the person had open remains open.

Agent Sessions follow the Connection profile exactly: commit mode, savepoints, read-only flag and idle transaction timeout. A `Read` exposure forces a read-only Session regardless of profile.

Paged Results read inside an open transaction, as the editor's do. Agent queries appear in the Operations panel with their Connection, kind, target, elapsed time and a Cancel action. Completed queries are recorded in History like any other. There is no separate Agent marker in History.

### Configuration access

Connection values are write-only. For each exposed Connection, `config_list` returns only its id, name, driver, folder, profile and Agent access, plus a map that says, for each secret field declared by the driver, whether a value is stored. Hosts, ports, users, TLS and SSH options, driver properties and secret values stay inside the app.

Profiles, settings and keymap are readable, because they are policy and definitions rather than credentials. Settings values stored at the Connection level are listed for exposed Connections only, so the listing reveals no other Connection. A driver's manifest is readable so an Agent can learn the field keys, types, defaults and secret flags needed to create a Connection.

The following are human-only:

- installing, removing or rolling back drivers;
- `agents.enabled` and `agents.port`, and the token lifecycle;
- application updates;
- `terminal.shell` and `terminal.launcher`, which stay outside the Agent surface;
- the update-check and diagnostics privacy settings, which Agents may read but not write.

Safety flags are tighten-only for Agents:

- a profile's `read_only`, `confirm_writes` and `confirm_destructive` flags that are on stay on;
- a profile's `idle_tx_timeout_min` can only decrease;
- a profile's `commit_mode` can only become stricter, from `auto` to `smart` to `manual`;
- a `tighten_only` setting that is currently on can be neither turned off nor reset;
- a Connection can move only to a profile at least as strict on read-only, write confirmation, destructive confirmation, idle transaction timeout and commit mode; clearing the profile selects Development and passes the same comparison;
- driver fields that weaken transport security can only be tightened. The SSL mode field follows the Driver's ordered modes: PostgreSQL `disable`, `allow`, `prefer`, `require`, `verify-ca`, `verify-full`, and MySQL `disabled`, `preferred`, `required`, `verify_ca`, `verify_identity`. An existing Connection with an omitted field uses its manifest default for the comparison. Field keys containing `tls_verify`, `verify_cert`, `verify_server`, `check_hostname`, `host_key`, `insecure`, `strict_host` or `validate` are treated this way when their current value is a safe one; removing one of these values is rejected.

An SSL mode change accepts the current protection level or a stronger one; removing the field returns `invalid`. A rejected relaxation returns `invalid` with a message naming the flag.

A configuration write or delete reaches an existing Connection when that Connection is exposed, or when the same MCP session created it. Any other id answers `not_exposed`, the same answer an unknown id receives. A setting written at the Connection level follows the same rule. The exception for created Connections lets an Agent finish the Connection it just made, which starts at `None`, by writing its secrets and correcting its fields.

Configuration writes are partial: only the provided fields change, and omitted fields stay. Connection colors, profile colors and color settings accept exactly three integer RGB channels in the range 0 to 255. `remove_values` and `remove_secrets` name keys to delete. A Connection's driver is immutable after creation, and `agent_access` is rejected rather than ignored. Writes are serialized by the app, the last write wins per field, and `save_secrets` keeps its existing meaning: secrets for a Connection with it off stay in memory for the session and are written neither to the vault nor to `connections.toml`.

Configuration changes apply to the running app rather than to files behind it. Connection and folder changes go through the store worker; profile, setting and keymap changes go through the in-memory stores and their save paths. A write is acknowledged only after the store confirms it, so the UI is current before the tool returns. A store failure returns an error without applying a half-written change.

Driver manifests are readable in full: id, name, family, dialect, default port, capabilities, and fields with key, label, type, default, required, secret, group and tighten-only flag.

### The tool surface

The server exposes 24 tools with flat names. The tool catalogue is generated from one registry, and the sqlr skills are checked against the same registry, so tools and skills stay in step. Data and configuration tools return structured JSON.

| Tool | Request | Response and semantics |
| --- | --- | --- |
| `config_list` | `target`: `connections`, `folders`, `profiles`, `settings`, `keymap`, `drivers`; optional `driver_id` | Configuration metadata. Connections are exposed Connections only, with names, drivers, folders, profile, exposure and secret presence and no values. Settings carry definition, default, allowed levels, safety, and stored values by global, profile and exposed Connection level; `terminal.shell` and `terminal.launcher` have no values. Drivers are manifests. Secrets stay in the vault. |
| `config_write` | `target`: `connection`, `folder`, `profile`, `setting`, `keymap`; target payload | Create or patch. Connections create or update, patch values, remove values, write and remove secrets and set `save_secrets`, for exposed Connections and those created by the session; `agent_access`, a changed `driver` and protected keys are rejected. Folders create, rename or move. Profiles create or update with tighten-only safety. Settings set or reset at global, profile or Connection level, validated against the setting definition and its allowed levels. Keymap sets or resets one action. |
| `config_delete` | `target`: `connection`, `folder`, `profile`; `id` | Deletes after an Approval. A Connection, exposed or created by the session, is disconnected and its secrets removed. A folder is removed and its Connections and subfolders move to the parent. A profile in use is rejected before the dialog. |
| `test_connection` | `connection_id` | Opens a temporary test Session, as the connection dialog's Test does, and closes it. Answers `{ok: true, server_version, product}` or `{ok: false, error}` with `auth`, `connection`, `tls` or `timeout`, or `secret_required` with the missing field keys. Accepts exposed Connections and those created by the session. |
| `browse` | `connection_id`, optional `path` segments | Returns child Nodes with name, kind, path, has-children flag and detail, plus whether the catalog answer came from the cache. Works for every family. |
| `describe_object` | `connection_id`, `name`, optional `database`, `schema` | Relational table details: columns with type, nullability, default and generated flag, primary key, unique keys, indexes (name, columns, unique, method, predicate) and foreign keys (name, columns, referenced table and columns, update and delete actions). Indexes and foreign keys come from the Driver's object definitions and are empty lists for a Driver that reads none and for a view. A definition read that fails answers `catalog`, and one that takes more than 20 seconds answers `timeout`. Non-relational Connections return `unsupported`; `browse` is the generic path. |
| `get_ddl` | `connection_id`, `path` from `browse` | The `CREATE` script of the Node, as the DDL viewer shows it. |
| `search_objects` | `query`, optional `connection_id`, optional `limit` | Case-insensitive search of relation names across the default databases of exposed relational Connections, with at most 200 matches, 50 by default. Reports cache state and skips unreachable Connections. |
| `run_query` | `connection_id`, `query`, optional `database`, `max_rows`, `timeout_s` | Runs one statement or native command, family-aware, and returns a tagged Result with a page, `truncated`, `query_id` and status. |
| `explain_query` | `connection_id`, `query`, optional `database`, `analyze` | Runs Explain on the Agent Session and returns execution and planning time, cost, estimated and actual rows, the plain-language warnings, the operator mix and the raw plan up to 256 KiB. |
| `get_query_result` | `query_id`, optional `offset`, `limit` | Pages an existing Result, its own or an editor tab's, fetching more from the server when the page passes the loaded rows. Expired or unknown ids return `not_found`. |
| `cancel_query` | `query_id` | Requests cancellation through the engine. Repeated calls are safe. |
| `close_result` | `query_id` | Releases one of the session's Results and its memory. Repeated calls are safe and report whether the id was still present. A tab's Result answers `invalid`. |
| `search_history` | optional `query`, `connection_id`, `limit` | History entries of exposed Connections, newest first, matching the text as the History panel does: SQL, Connection id and name, database, start time, duration and outcome. At most 200, 50 by default. |
| `list_query_tabs` | none | Open SQL Editor tabs only: id, title, Connection, database, dirty flag, revision and busy flag. Object editors, DDL viewer, ER diagram, administration, document and Redis tabs are excluded. |
| `get_query_tab` | `tab_id` | Text, revision, dirty and busy flags, Connection, database, caret and selection as character offsets; for an exposed Connection also `last_run_query_ids`, `transaction_open` and `grid_selection`. |
| `open_query_tab` | `connection_id`, optional `database`, `text`, optional `title` | Opens a new unsaved SQL Editor tab beside the active one and makes it active. Returns `tab_id` and `revision`. |
| `edit_query_tab` | `tab_id`, `expected_revision`, `edit` | Replaces the whole text or applies a list of range edits. A revision mismatch returns `conflict` with the current revision and changes nothing. |
| `run_query_tab` | `tab_id`, `target`: `script`, `selection` or `{statement: index}`; optional `max_rows` | Runs the tab's current buffer in the tab's Session and database, through the same UI execution flow, puts Results in the tab's grid and returns `{tab_id, status, query_ids}`. |
| `show_in_app` | `connection_id`, `view` and its arguments | Shows something to the person: `explorer`, `ddl`, `table_data`, `er_diagram` or `explain`. Returns `tab_id` when it opens a tab. |
| `list_snippets` | none | Snippet metadata: id, name, folder, Connection scope, updated time. |
| `get_snippet` | `id` | The full Snippet, including its SQL. |
| `write_snippet` | optional `id`, `name`, `folder`, optional `conn_id`, `sql` | Creates or updates a Snippet and returns its id. Without an id, an existing Snippet with the same name is replaced. |
| `delete_snippet` | `id` | Deletes after an Approval that shows the name and folder. |

Tool results that succeed return structured content. A tool failure sets the error flag and returns both readable text and a structured error.

#### Query contract

`run_query` runs exactly one unit: one SQL statement, one document shell statement, one Elasticsearch console request or one Redis command line.

For SQL, the Dialect splits the input and exactly one non-empty statement is accepted. More than one returns `invalid` with the count and a hint to use an Editor tab for scripts. The statement is classified, a `Read` exposure or a read-only profile rejects modification with `read_only` before approval, and the profile confirmations decide whether an Approval is needed.

MongoDB and Elasticsearch use the engine's document execution path. Redis rejects `MULTI`, `EXEC`, `DISCARD`, `MONITOR`, `SUBSCRIBE`, `PSUBSCRIBE` and commands whose first word starts with `BL` with `unsupported`, rather than hanging.

Limits:

- the call waits 30 seconds by default; `timeout_s` accepts 1 to 120 seconds;
- a page holds at most `max_rows` rows or documents, 200 by default and 1000 at most, and at most 256 KiB of encoded data, including the first item;
- reaching either limit sets `truncated` and leaves the `query_id` pageable;
- a SQL or document query still running at the deadline returns `status: "running"` with the rows fetched so far and a `query_id`;
- a Redis reply is available immediately and has no pages; a timed-out Redis command returns `running` without an id, and the skills tell the Agent to leave it rather than resubmit it;
- an Agent reads, refreshes, cancels and closes retained Results owned by its MCP session; another session receives the same response as for an unknown Result;
- Results stay available for five minutes after the last access, a background sweep closes expired ones, and `close_result` or the end of the MCP session closes them immediately.

The result envelope is a tagged union:

```json
{
  "kind": "tabular | document | reply",
  "status": "ready | running | cancelled | failed",
  "query_id": "opaque string",
  "next_query_id": "opaque string, only when the statement returned another result",
  "elapsed_ms": 0,
  "truncated": false,
  "error": {"code": "string", "message": "string"},
  "tabular": {
    "columns": [{"name": "string", "type_name": "string", "kind": "string", "hint": "string"}],
    "rows": [[null, true, 1, 1.5, "text", "base64"]],
    "affected": null,
    "messages": [{"level": "info | notice | warning | error", "text": "string"}]
  },
  "document": {"documents": []},
  "reply": {"value": null}
}
```

Only the member matching `kind` is present. Values map as follows:

- `NULL` stays JSON `null`; the text `"NULL"` is a different value.
- Booleans and integers are JSON booleans and numbers.
- Finite floats are JSON numbers; `NaN`, `Infinity` and `-Infinity` are strings so the JSON stays valid.
- Exact decimals, temporal values, intervals, UUIDs, XML, geometry and arrays are strings exactly as the grid displays them, preserving precision.
- Binary values are base64 strings and the column hint marks the column as binary.
- JSON columns are parsed into JSON values when valid and returned as strings otherwise.
- Document results are JSON documents; a tabular document query uses the tabular shape.
- Redis replies are JSON representations of RESP values: nil, string, integer, array, map, double, boolean, error and verbatim.

#### Editor contract

The editor tools operate on SQL Editor tabs. They read the text of any open tab; running a tab, reading its Results, its transaction state and its grid selection, and opening a tab require an exposed Connection.

`get_query_tab` returns character offsets, with an exclusive end, for the caret and selection. For a tab on an exposed Connection it also returns:

- `last_run_query_ids`: the Result ids of the tab's most recent run, whoever started it, one per executed statement;
- `transaction_open`: whether the tab's Session holds an open transaction;
- `grid_selection`: the selected cells of the tab's result grid as `{column, row, value}`, with values in the Result value mapping, up to 1000 cells and 256 KiB.

`edit_query_tab` accepts `replace` with the full text or `edits` with a list of `{start, end, text}` ranges applied as one change set, and both require `expected_revision`. A mismatch returns `conflict` with the current revision and applies nothing, so an Agent can re-read and retry. An edit is a single undo group, marks the tab dirty, scrolls to and briefly highlights the first changed range, and the person's undo reverts the whole edit in one step.

`open_query_tab` opens a new SQL Editor tab beside the active one, bound to the Connection and database, with the given text and title, and makes it active. The tab is unsaved and dirty, so closing it asks the person as usual. A toast names it. The tool runs nothing and returns `tab_id` and `revision`. Closing and saving tabs belong to the person.

`run_query_tab` runs the tab's current buffer, not a stale saved version:

- `script` runs the whole buffer as a script;
- `statement` with a zero-based index runs one split statement;
- `selection` runs the current selection and returns `invalid` when there is none.

It uses the tab's Session and database, applies the same read-only rules as the person's run, records History, and places Results in the tab's normal result area. `script` and `statement` use the whole buffer even when the person has a selection. When the profile asks for confirmation, the call waits on an Approval like `run_query` does. The run starts once, after the person allows it. The tool waits up to 30 seconds and answers `{tab_id, status, query_ids}` with an id for every statement executed so far; a run still going at that point answers `status: "running"`. A tab that is already running returns `busy` and the run is not interrupted. A tab whose Connection is not exposed returns `not_exposed`; a tab without a Connection returns `invalid`.

A tab's Results are paged with `get_query_result` and use the same envelope as `run_query`, so an Agent polls the same tool until the status leaves `running`. The tab owns them:

- `close_result` and `cancel_query` on a tab Result answer `invalid`: closing the Result and stopping the run stay with the person;
- they have no TTL and live as long as the tab shows them;
- running the tab again or closing it turns the previous ids into `not_found`;
- paging reads the rows the grid has loaded and asks for more as scrolling would, within the 1000-row and 256 KiB page caps.

One MCP session opens at most five tabs, counted across `open_query_tab` and the `show_in_app` views that open a tab. Only a new tab counts: a view that focuses a tab already open, and Explain in an existing tab, use no slot. A call takes its slot before it opens the tab, in one step with the check, so concurrent calls of one session stay within five; a call that ends without opening a tab gives its slot back. Once five tabs are open, a call that would open a new tab returns `busy` with a message to reuse the open tabs, and the calls that focus or reuse an open tab keep working.

#### Show-in-app contract

`show_in_app` brings a view to the front for the person and shows a toast naming it. Every view needs an exposed Connection and only reads:

| `view` | Arguments | Effect |
| --- | --- | --- |
| `explorer` | `path` from `browse` | Expands the Explorer to the Node and selects it. |
| `ddl` | `path` | Opens the Node's DDL viewer, or focuses it when already open. |
| `table_data` | `path` | Opens the object's data tab, as a double-click in the Explorer does, with its first page. |
| `er_diagram` | optional `database`, `schema`; `tables` | Opens an ER diagram of the named tables. |
| `explain` | `tab_id`, optional `statement`, `analyze`; or `query`, optional `analyze` | Runs Explain in an existing tab's Plan pane, on the indexed statement or the statement at the caret, or opens a new tab with the query and runs Explain there. |

The views that open a tab return its `tab_id`.

#### Explain contract

`explain_query` and the `explain` view follow the person's Explain rules:

- one statement only, on a Driver that declares Explain support, otherwise `unsupported`;
- `analyze` executes the statement. On a `Read` exposure it is accepted for reads and answers `read_only` for a modifying statement;
- `analyze` on a modifying statement waits on an Approval and runs inside a transaction that is always rolled back, so the plan is real and the writes are discarded;
- a Session with an open transaction answers `busy`. The statement is checked first: a query with several statements, a Driver without Explain or a refused `analyze` gets that answer even while a transaction is open.

`explain_query` runs on the Agent Session; the `explain` view runs on the tab's Session.

#### Snippet contract

`list_snippets` returns metadata only. `get_snippet` returns the SQL. `write_snippet` creates when no id is given, updates otherwise, and also updates a same-name Snippet when the id is omitted; name, folder and Connection scope are patchable, folders are `/`-separated strings created implicitly, and a leading or trailing `/` is trimmed. `delete_snippet` requires an Approval naming the Snippet and its folder. Snippets are global or scoped to one Connection.

#### History contract

`search_history` searches the History of exposed Connections only, before the limit is applied, so entries of other Connections are neither returned nor counted. Matching is the History panel's case-insensitive substring match. The SQL is the stored History text, which already excludes statements that may hold a secret.

#### Initialize instructions

The initialize response carries short instructions generated in code:

- what sqlr is, and that the server runs only while the app runs;
- that Agents see exposed Connections only, and the person decides exposure;
- Approvals, and that Safety flags only tighten;
- that Connection values and secrets are write-only;
- that the sqlr skills hold the workflows, that `npx skills add mceck/sqlr` installs them, and that the Integrated terminal's workspace already has them.

The instructions carry descriptions only: secrets, Connection values and environment-specific data stay out.

### sqlr skills

The sqlr skills are agent skills in the open Agent Skills format: one folder per skill with a `SKILL.md` and optional `references/`. They describe workflows and rules; argument details stay in the tool schemas.

| Skill | Used for |
| --- | --- |
| `sqlr-configure` | Settings and how to pick their level, a map from common requests to setting keys, when changes apply, profiles, keymap, folders and moving Connections, and what stays with the person. |
| `sqlr-create-connection` | Reading the driver manifest, asking for values, creating the Connection in the right folder and profile, writing secrets, `test_connection`, and handing exposure back to the person. |
| `sqlr-edit-user-query` | Working in the person's tabs: revisions and conflicts, busy tabs, run targets, the last run's Results, open transactions, the grid selection, opening tabs, `show_in_app`, History and Snippets. |
| `sqlr-query-database` | Exploring the schema, running and paging queries, closing Results, limits, modifications under the profile and Approvals, transactions, DDL and Explain, with one reference per family. |
| `sqlr-connect-agent` | Diagnosing a missing or failing connection to sqlr, reading the Discovery file, and the next step for each error. |

The skills live in the repository's `skills/` folder, where `npx skills add mceck/sqlr` installs all of them or one by name. The app embeds the same files and writes them into the Terminal workspace. Each `SKILL.md` carries the sqlr version in its metadata, so an Agent can tell a downloaded copy from the running app's.

Every registered tool is named in at least one skill, and every tool and setting key a skill names exists; a test holds both directions.

### Approvals

Approvals reuse the safety mechanism the person already sees for their own statements.

A statement is classified per family: SQL through the Dialect's statement and script classifiers, MongoDB through the document shell classifier, Elasticsearch through the document request classifier, and Redis through the key-value command classifier. A read-only session rejects modification before any Approval is requested.

A profile in Manual or Smart commit mode also requires an Approval, whatever its confirmation flags, for a statement (or a script's run) that ends the transaction on its own: `COMMIT`, `ROLLBACK`, or DDL on a server that commits before it. So does a statement the server cannot run inside a transaction (PostgreSQL's `CREATE DATABASE` or `VACUUM`, SQL Server's `BACKUP`; see [Query execution](query-execution.md)), which takes effect at once. The agent cannot take the commit decision away from the person.

When the profile requests confirmation for writes or for destructive statements, the tool call blocks and the app shows a modal dialog. This applies to `run_query`, `run_query_tab`, and Explain with `analyze` on a modifying statement. It contains:

- the client name and version and the MCP session identifier;
- the Connection name, profile, database and exposure level;
- a risk label: Write, Destructive, Configuration delete or Snippet delete;
- the exact statement or command in a scrollable monospace area;
- for a configuration delete, the target summary and consequences, including the number of contained Connections and subfolders for a folder;
- a countdown to the timeout.

Approvals time out after 60 seconds and return `denied` with reason `timeout`; a notice naming the client and the Connection then stays in the window until it is dismissed. Denying returns `denied`. A client disconnect, an application quit or a server stop denies the request immediately. The dialog opens with Deny focused, Enter keeps the safe denial, and Escape or the close action denies; allowing takes a deliberate click. Each request is decided on its own.

A request that arrives while the main window is not focused brings sqlr to the front, restoring a minimized window and, on macOS, an app hidden with ⌘H. The Dock icon bounces, or the taskbar entry asks for attention, as well, because the system may refuse to hand over the focus. On macOS the window still goes above the others when that happens. The signal stops when no request is left. Each request does this once, on arrival, so the person can leave with the request open. For one second after the window comes forward, what is typed is ignored: the keys were meant for another app, and Enter, Space or Escape would deny the request unseen.

A script run that needs confirmation shows the statement or the full script being authorised. Multiple requests are queued and shown one at a time, each with its own timeout. Configuration deletes and Snippet deletes always require an Approval, independently of query confirmations. Secret writes proceed without one, and secret writes and removals are logged by field name only.

### Errors

A tool failure sets the MCP error flag and returns text plus `{"error":{"code","message"}}`. Messages carry the error alone: no stack trace, secret or Connection value reaches the Agent.

The codes are:

- `invalid`: malformed arguments, a multi-statement query, a missing selection, an unknown target, a rejected relaxation, or `close_result` on a tab's Result;
- `not_exposed`: the Connection or tab Connection is not exposed, or a configuration write names a Connection that is neither exposed nor created by the session;
- `read_only`: the exposure or profile forbids the statement;
- `secret_required`: named secret fields are missing;
- `denied` and `timeout`: an Approval was refused or expired;
- `not_found`: an unknown or expired id;
- `conflict`: a tab revision mismatch;
- `busy`: the tab is already running, its Result holds edits the person has not applied, the session has opened its five tabs, or Explain met an open transaction;
- `unsupported`: the family does not support the operation, or a Redis command is unavailable;
- `permission`: the server refused the statement;
- `connection`: the Connection failed to open;
- `catalog`: the catalog read failed;
- `error`: another driver failure;
- `internal`: an inconsistency in the app.

Engine error kinds such as auth, syntax, timeout, cancelled, permission and protocol appear inside a Result's `error` code, so a successful tool call can still carry a failed statement.

Free-form driver error text is sanitized before it reaches the Agent: URL user information and values following `password=`, `passwd=`, `token=` and `secret=` are redacted.

### Agent installations

Settings → Agents lists the supported agents and installs sqlr's server entry into their user-level configuration, so an Agent reaches sqlr from any folder it works in:

| Agent | Configuration file | Entry |
| --- | --- | --- |
| Claude Code | `~/.claude.json` | `mcpServers.sqlr` with `type: "http"`, `url` and an `Authorization` header |
| Codex CLI | `~/.codex/config.toml` | `[mcp_servers.sqlr]` with `url` and `http_headers` |
| Gemini CLI | `~/.gemini/settings.json` | `mcpServers.sqlr` with `httpUrl` and `headers` |
| Cursor | `~/.cursor/mcp.json` | `mcpServers.sqlr` with `url` and `headers` |
| VS Code | `mcp.json` in the Code user directory | `servers.sqlr` with `type: "http"`, `url` and `headers` |
| OpenCode | `~/.config/opencode/opencode.json` | `mcp.sqlr` with `type: "remote"`, `url` and `headers` |

Discovery looks for each agent's configuration directory and its known installation paths. It runs no process and reads no `PATH`, because an app started from the desktop has a minimal `PATH`. An agent found either way is a Detected agent.

Each agent has one state:

- **Not detected**: neither its configuration nor its installation is present;
- **Not installed**: detected, with no `sqlr` entry;
- **Installed**: the `sqlr` entry matches the running server's URL and token;
- **Outdated**: a `sqlr` entry exists and differs from the running server;
- **Manual setup**: the file exists and sqlr cannot read its format, with the reason.

The actions are Install for Not installed, Remove for Installed, Update for Outdated, and Copy config, in that agent's format, for Manual setup. Install, Update and Copy config need a running server, because they write its current token. While the server is off, the token is not read from the vault, so an entry counts as Installed when its URL matches the configured port. A write to an agent file that has no recorded installation asks for confirmation first, naming the file and saying it will hold the sqlr token. After Install or Update a toast says "Restart <agent> to load sqlr".

Writes keep the file as the person had it. sqlr changes only its own entry, and within it only the URL and the authorization header, so keys the person added to the entry stay. A configuration file that is a symbolic link stays a link, and its target is written. Comments, order, formatting and every other key stay, in JSON, JSONC and TOML alike. The write goes through a temporary file in the same directory and a rename and keeps the file's permissions; a file sqlr creates is owner-only on Unix. Before the first change to a file, sqlr saves a copy beside it as `<file>.sqlr-backup`, once. Remove deletes the `sqlr` entry and leaves the surrounding map in place.

An installation registry in the data directory records each Agent installation by agent and file, without the token. Whenever the running server's URL or token differs from the one the installations were last written with, after a token rotation, a port change, or a port changed while the server was off, sqlr rewrites every recorded installation whose entry differs. An installation that cannot be rewritten turns Outdated, or Manual setup when its file no longer parses, and the log records a warning with the agent id and the error. Remove drops the record. Turning the server off keeps the installations, so turning it on again reconnects them.

States are computed on a background worker when Settings → Agents opens and after every action. An agent may rewrite its own file while it runs. A recorded entry that is no longer in the file reads Not installed, its record is dropped, and sqlr does not add it back on its own.

**Copy MCP config** gives any other MCP client a ready-to-paste configuration with the token, from the "Other agent…" link under the list.

### The integrated terminal

The Integrated terminal is a real PTY, not a command runner. It sits at the bottom of the workspace, directly above the status bar, and history sits above it when both are open. The panel has a default height of 340 px, a minimum of 120 px and the standard splitter. Preparing the Terminal workspace keeps the panel at its chosen height.

It starts hidden. First opening the panel creates its first tab and starts the shell at the canvas cell size once the layout has settled, so the child's first size query is already correct. Each tab owns an independent PTY, shell, screen, scrollback and selection. Panel resizes update the active PTY size; selecting another tab resizes its PTY to the current canvas. Hiding the panel keeps every shell running, so a long Agent task continues. Reopening restores the selected tab and its screen. Terminal tabs, selection, visibility and height are session-only.

The toggle is available in the toolbar next to the value-panel and history toggles, in the View menu, the command palette, the shortcuts dialog and the keymap. Its default is `Ctrl+Backtick` on every platform, and it is remappable like every action. Toggling the panel focuses the terminal.

The panel header shows a terminal icon, the title and a horizontally scrollable strip of tabs. Each tab uses the launched executable's name, such as `claude`, `codex` or `zsh`, captured at launch and kept while that session runs. Tabs with the same executable share the same label and remain separate sessions. The strip reserves 4 px of padding on both ends so selected tab backgrounds fit inside its clip area. The selected tab is highlighted and scrolls into view on creation or selection; clicking another tab selects it and focuses its shell. Each tab has a × action that closes it and ends its process. When a command runs in the foreground of that shell (it holds the terminal in a process group of its own; not detected on Windows), closing the tab, closing the tabs beside it, Restart and quitting the app ask first, and the question names what ends. Closing an inactive tab keeps the selected tab; closing the selected tab selects its neighbour to the right, or the preceding tab when it was the last in the strip. Closing the final tab hides the panel; opening it again creates a fresh tab.

Right-clicking a tab opens Close, Close tabs to the left and Close tabs to the right. The clicked tab is the reference even when another tab is selected. Closing a side keeps the reference tab and every tab on the opposite side. A selected surviving tab stays selected; when the selected tab belongs to the closed side, the reference tab becomes selected. A side with zero tabs has its menu action disabled. Each closed tab ends its own process through the same background cleanup as its × action.

The header's right side holds, from left to right, +, an additional + with a terminal icon when a coding agent is selected, Restart and a downward chevron. The chevron hides the panel while every shell keeps running. The first + creates and selects a new tab using the current terminal launch preferences. The additional + opens a plain platform login shell with the same working directory and scrollback preferences. That tab keeps its plain shell choice on Restart even while an agent remains selected in Settings. Restart replaces only the selected tab's session with the current settings and kills its previous process. A shell that exits keeps its final screen and shows the exit code with a Restart action; a shell that fails to start shows the reason with Retry and a link to Terminal settings. On Unix the child is signalled and its process group is killed with `SIGKILL` after a 150 ms grace period. On application quit every terminal process group is killed.

#### Terminal launch preferences

Settings → Terminal offers five directly selectable Open with options, in order: Claude Code, Codex CLI, OpenCode, Gemini CLI and Custom. All five remain visible regardless of discovery results. A new configuration selects Custom with an empty command, which uses the default login shell. An existing shell command opens as Custom with its text preserved.

Discovery runs on the background agent worker when the Terminal section or its launch settings appear, and when the person clicks Detect again. It searches the known installation directories for an executable file, following symbolic links and checking execution permissions on Unix. The search includes local, system, npm, Bun, Volta and Cargo bin directories, followed by nvm and fnm Node installations in descending version order. Configuration files alone qualify an agent for MCP setup; terminal discovery requires an executable. Selecting an agent fills its executable from discovery, falling back to its command name when discovery finds none. Browse lets the person select an executable in another location. A saved agent remains selected when discovery no longer finds it, with its saved executable available for correction.

Selecting an agent shows its executable, free-form shell arguments, and Return to shell when the agent exits, enabled initially. The executable is quoted for the platform shell; arguments keep their shell syntax. The generated command is available in a collapsed preview. On Unix, returning to the shell starts the login shell after the agent exits, including an unsuccessful exit. On Windows it opens the available PowerShell, falling back to the command prompt. Turning the option off leaves the terminal's normal exited state when the agent ends.

Custom clears the agent launch override and exposes the existing shell command editor, preserving the person's custom command. An empty custom command uses the default login shell. Agent launches store the selected agent, executable, arguments and return option separately from the custom shell command, so reopening preferences restores the controls. Launch configuration is human-only and omitted from Agent settings values and diagnostics, like the custom shell command.

Apply and Save persist the launch configuration; Cancel restores the configuration from the last save. Changes take effect on the next terminal start or Restart. Selecting a preset keeps an already running terminal session intact.

#### Shell and workspace

Shell resolution:

- On Unix the default is the person's `$SHELL` with login behaviour (`-l`), falling back to `/bin/sh`. A configured `terminal.shell` runs through that shell as `-lc` with the command string, so arguments and quoting work.
- On Windows the default is `pwsh.exe` when present, then `powershell.exe`, then `cmd.exe`. A configured command runs through `cmd.exe /C`.

The working directory defaults to a `terminal` folder inside the app's configuration directory. This folder is stable across launches and prepared on a background worker before the shell starts. An explicit `terminal.cwd` is used as given and receives no generated files.

This automatic folder is the Terminal workspace. It holds:

- `AGENTS.md`, whose section between the `sqlr:begin` and `sqlr:end` markers sqlr keeps current: a missing file gets the template, a file without the section gets it on top, and the text outside the markers is the person's and is never touched. The section says what the folder is, that sqlr is reached through MCP once the agent is installed from Settings → Agents, and that the `sqlr-*` skills hold the workflows;
- `CLAUDE.md`, created as a symlink to `AGENTS.md` when no such entry exists, so Claude Code reads the same guide; on Windows the file contains `@AGENTS.md`. An existing `CLAUDE.md` stays as it is;
- the sqlr skills, each in `.agents/skills/<name>/`, with a relative symlink `.claude/skills/<name>` pointing at it; on Windows the second entry is a copy. This is the layout `npx skills` uses, so skills the person adds sit beside sqlr's.

The `sqlr-*` names belong to sqlr. Each time the folder is prepared, a `sqlr-*` skill whose content differs from the embedded one is rewritten, and a `sqlr-*` folder or link that is no longer part of the set is removed. Every other entry stays as the person left it.

The terminal reaches sqlr through the Agent installation, like any other folder. A generated `.mcp.json` in the folder, one that holds only a `sqlr` entry or an empty server map, is removed; a `.mcp.json` with any other content stays.

On Unix the folder is created with mode `0700`. The files and any scratch files the person creates persist when sqlr closes. A write failure is reported in the panel and recovers on the next preparation.

The shell inherits the application environment with `TERM=xterm-256color` and `COLORTERM=truecolor` added. The MCP token and Agent-specific variables stay out of it, and the person starts an Agent explicitly.

#### Settings

The terminal settings are global:

| Key | Type | Default | Notes |
| --- | --- | --- | --- |
| `terminal.launcher` | text | empty | Structured agent launch configuration; human-only, unreadable and unwritable by Agents, omitted from diagnostics |
| `terminal.shell` | text | empty | Empty uses the login shell; human-only, unreadable and unwritable by Agents, never logged |
| `terminal.cwd` | text | empty | Empty uses the `terminal` folder in the configuration directory; readable and writable by Agents |
| `terminal.font_size` | float, 10 to 24 | 12 | Applied immediately |
| `terminal.scrollback` | int, 100 to 10000 | 2000 | Lines kept above the screen; applied on Restart |

Changes to shell, directory and scrollback apply on the next Restart; the running session is not killed implicitly, and Settings says so. The font size applies immediately. The shell command stays outside the Agent surface, logs, bundles and error messages, and Settings warns against embedding credentials in it.

#### Rendering and interaction

The terminal uses the app theme's background, foreground, cursor and selection colours, and a 16-colour ANSI palette derived from the theme, plus the 256-colour and truecolour spaces. It uses the app's monospace font at the configured size and honours the UI scale.

It renders bold, dim, italic, underline, reverse video, the cursor in block, underline and bar shapes, wide characters, combining characters, the alternate screen, scrollback and resizing. The cursor stays on its own line, so it leaves the screen while the history is shown. Only the visible grid is painted.

Interaction:

- clicking focuses the terminal; drag selects, double-click selects a word, and copying uses the selection;
- copy uses `Cmd+C` on macOS and `Ctrl+Shift+C` elsewhere; paste uses `Cmd+V` or `Ctrl+Shift+V`;
- `Ctrl+C` is always the interrupt while the terminal has focus;
- pasted text is bracketed when the shell requested bracketed paste, and line endings are normalised;
- the mouse wheel moves through scrollback; while an application has mouse reporting on, wheel and pointer events go to the application, and holding Shift keeps them for selection and scrollback; on the alternate screen without mouse reporting the wheel sends arrow keys;
- the visual bell draws a brief border, and a BEL that merely terminates a window-title string does not ring it;
- applications that request mouse tracking receive press, release, motion and wheel reports in the protocol and encoding they chose;
- applications that request the kitty keyboard protocol receive disambiguated key events, including modified functional keys and Cmd chords on macOS.

While the terminal has focus, editor and global query shortcuts are suppressed so keystrokes reach the shell. The terminal toggle, Settings, Quit, Shortcuts, Commands and the Operations panel remain global. The terminal also holds egui's focus against Tab, arrow and Escape navigation.

A process that panics inside the terminal reader or monitor thread ends the terminal as failed and kills the child.

#### The terminal is human-only

The MCP surface excludes the terminal entirely: no tool reads, writes, starts or stops it, and Agent-facing lists leave it out. The Agent launched inside it is an ordinary external MCP client, subject to the same exposure, Approvals and logging as any other client. Logs record lifecycle metadata only (started, exited with a code, killed); terminal output, scrollback and the shell command stay out, as do the command and the working directory.

### Interface surfaces

**Settings → Agents**

- An enable switch explaining that enabling creates a local endpoint for Agents, exposes no Connection yet and requires a token.
- A port field with validation and a note that changing it restarts the server.
- A status pill with the endpoint and active session count when running, and the last error inline.
- A copy button for the endpoint, and a Rotate token action that warns that active Agents are disconnected and that Agent installations receive the new token. The rotation runs on a background worker while the window stays responsive; Rotate token is disabled until it finishes, then a toast reports the outcome and the Agent installations are rewritten.
- The agent list: one row per supported agent with its name, configuration file, state and action, as described in [Agent installations](#agent-installations). Below it, "Other agent…" offers Copy MCP config and warns that the copy contains the token.
- A connection access list of every saved Connection, grouped by folder, with search, All, Exposed and Hidden filters, an "N of M exposed" count and a None, Read, Write segmented control on each row. Changes apply immediately without Save and work while the server is off.
- A short explanation of exposure and a link to the sqlr skills in the repository.

**Settings → Terminal**

- Shell command, working directory with a folder picker, font size and scrollback.
- A note that shell, directory and scrollback apply on Restart while the font size applies immediately, and that the shell command is hidden from Agents and never logged.
- An Open terminal button that focuses the panel.

**Connection dialog and Explorer**

- An Agent access segmented control shown directly in the dialog, below Profile, with an explanation of each level and a warning that Write still follows profile confirmations.
- The Explorer context menu offers an Agent access submenu with the three levels, using the same store path.
- The Connection menu shows its Agent access level as a checked entry.

**Approval dialog**

- Centered and modal, titled "Agent request", with the client and the start of its MCP session id, the target Connection, profile, database and exposure, the risk label and the exact statement in a scrollable monospace block. Configuration deletes replace the statement with the target and consequences.
- Deny is focused when the request appears, also when it follows another; Escape and close deny; Allow is visually primary but not preselected, and can be clicked 0.7 s after the request appeared, so that the click meant for the request before it (or for the window) does not answer it. The footer says how many more requests wait, and the countdown keeps the layout steady.
- A request that arrives in the background brings the window to the front and signals in the Dock or taskbar.
- No remember option is offered.

**Status bar**

- The MCP segment remains visible while the server is enabled or disabled. It shows a dot, "MCP" and the active session count. Clicking the dot enables or disables the server; clicking the text opens Settings → Agents. The dot is green while the server runs and grey while disabled, and its own hit area reserves space between the text and the adjacent terminal toggle. The text tooltip gives the server status, session count and endpoint when available.
- The Terminal toggle shows or hides the terminal panel and restores the selected tab when reopening it.

**Terminal panel**

- Bottom panel above the status bar, resizable, with the header described above and the canvas in the theme colours.
- The empty and running states show the shell; the exit and failure states show the exit code or the error with Restart, Retry or a link to Terminal settings.

**Feedback**

Agent configuration and Snippet writes produce short toasts naming the target, for example "Agent updated connection Analytics". Toasts carry the target alone: secret values, shell commands and Result rows stay out. Errors use the existing error presentation and carry no stack trace.

## Architecture

Two components carry the feature, and the application wires them.

The MCP component owns the listener, authentication, discovery, MCP sessions, tool routing, policy, Approvals requests, the initialize instructions and the embedded sqlr skills. It tracks, per MCP session, the Connections that session created and the tabs it opened. It talks to the engine for queries, catalog reads, DDL, Explain, History and Snippets, and to the application through a host interface for everything that needs the UI thread: configuration stores, editor tabs and their Results, transaction state and grid selection, opening tabs and views, Approvals, Connection metadata and toasts. It depends on the engine, the store and the core model, and not on the UI or the application.

The terminal component owns the PTY session, the terminal parser, input encoding, the screen snapshot and the terminal widget. It depends only on egui and the PTY library. The application gives it the theme, the font size, the UI scale and the current settings; the terminal returns input events and lifecycle actions.

The application implements the host interface, owns the server lifecycle and Settings, mounts the terminal panel, adds the toolbar, menu, palette and keymap actions, and shows Approvals. It also owns the agent installation component, which discovers agents, reads and writes their configuration files and keeps the installation registry on a background worker, and the Terminal workspace preparation, which writes the guidance and the embedded skills on a background worker.

The host bridge is asynchronous. A request that needs the UI thread is enqueued, the UI is woken with a repaint request and the request is processed at the start of the next frame, and a one-shot reply resolves the MCP call. The UI thread works through the request queue while I/O and database work stay off it. Queries, catalog reads and Snippet operations run against the engine on its runtime. The MCP server runs on its own runtime with two worker threads; the app holds its handle and reads its status each frame.

```mermaid
sequenceDiagram
  actor P as Person
  participant A as Agent
  participant M as MCP server
  participant E as Engine
  participant U as Application UI

  A->>M: tools/call run_query
  M->>E: execute on Agent Session
  E-->>M: Result page
  M-->>A: tagged Result and query_id
  A->>M: tools/call edit_query_tab
  M->>U: host request, one-shot reply
  U->>U: apply edit as one undo step
  U-->>M: new revision
  M-->>A: tab revision
  Note over P,U: A destructive statement waits in the Approval dialog
  M->>U: approve(request)
  U-->>M: allow, denied or timeout
```

Each terminal tab owns a terminal panel and session. Its session owns the PTY master, the child process, a reader thread that feeds the parser and answers terminal queries, and a monitor thread that waits for the exit. The UI reads the selected tab’s screen snapshot and sends input, resize and control messages; the PTY work stays on its threads. Closing a tab reaps its session on a background worker.

## Data model

- A **Connection** carries its Agent access level with a default of `None`.
- The **Credential vault** holds the MCP bearer token under a namespace separate from Connection credentials.
- `mcp.json` is a runtime artifact, not user configuration, and exists only while the server runs.
- `AGENTS.md`, `CLAUDE.md` and the sqlr skills are files in the Terminal workspace and persist across launches.
- The installation registry lists each Agent installation by agent and configuration file, and carries no token. Each Agent installation holds the URL and token inside the agent's own file.
- Results are held in memory for the server and keyed by an opaque id that belongs to one MCP session.
- Terminal settings are ordinary global settings; terminal tabs, the selected tab, visibility and height are session state.
- Agent queries are ordinary History entries, and the rotating application log is the audit record.

## Non-functional requirements

- A disabled MCP server and an unopened terminal start no process, listener or shell, so cold start and idle memory stay within the product budgets.
- Each terminal tab keeps at most the configured scrollback in memory; the default is 2000 lines within a 100 to 10000 range.
- At most eight MCP sessions run at once; results expire after five minutes of inactivity; a page is capped at 1000 rows and 256 KiB.
- The token has 256 bits of entropy and is compared in constant time. The discovery file is owner-only, the Terminal workspace is owner-only on Unix, and an agent configuration file sqlr creates is owner-only on Unix while an existing one keeps its permissions.
- The listener works with no network beyond loopback.
- Agent tool calls are logged with the client name and version, MCP session id, tool name, Connection, outcome, duration and numeric result metadata. Log lines carry metadata only; SQL text, native commands, Result rows, secrets, Connection values, the shell command and terminal output stay out. The MCP protocol library's own logs stay at warn level so request bodies stay out too.
- Errors returned to Agents are structured and sanitized.

## Decisions

- **Each terminal tab owns its complete panel state and PTY.** Switching tabs preserves the shell, scrollback, selection and terminal protocol state. Only the selected canvas is rendered and receives keyboard input. Closing a tab reaps its PTY on a background worker so process shutdown keeps the UI responsive.

- **Agent launches keep structured preferences beside the custom command.** The executable, arguments and return option restore directly when preferences reopen. Existing commands retain their exact text, and the terminal launch configuration shares their human-only visibility.
- **Terminal discovery requires an executable.** An agent configuration can survive an uninstall, so the terminal offers presets only for launchable CLI installations and keeps Browse available for other locations.

- **Loopback Streamable HTTP with a bearer token instead of an OS socket or no authentication.** Local clients of every kind, including browser-based tooling, already speak HTTP; a Unix socket would not work on Windows and an unauthenticated loopback port would be reachable by any page or process. Loopback binding, a token, and Host and Origin validation together keep the endpoint to local tools the person configured. TLS on loopback adds certificate management with no threat it addresses.
- **The token lives in the shared Credential vault.** One keychain-protected vault means at most one keychain authorization per App session shared with Connection credentials, and rotation is a single explicit action. A separate keychain item would prompt separately and could drift from the vault's key.
- **A token-free discovery file.** Local tooling needs to find the URL and protocol without being handed the secret; the file carries process metadata only and is readable by its owner. The client configuration, which does contain the token, is copied or installed into an agent's file only on an explicit action of the person.
- **Exposure is consent on the Connection.** Nothing is reachable until the person marks a Connection `Read` or `Write`; the default is `None`, duplicates reset to `None`, imports never grant access, and an Agent cannot change the level. This makes the boundary explicit and keeps a copied or imported Connection from silently widening access.
- **`Read` is enforced twice: a read-only engine Session and a family classifier.** A server-side read-only session catches anything the classifier misses, while the classifier gives a clear error before execution and works across SQL, document and key-value families.
- **One Agent Session per MCP session and Connection.** Agents work concurrently with the person and with each other without sharing transactions; closing the MCP session rolls back what the Agent left open and never touches the person's Sessions.
- **Lazy connections with no connect or disconnect tool.** The app connects on the Agent's behalf so the Explorer shows the Connection, and it never lets an Agent tear down a Connection the person is using.
- **Connection values and secrets are write-only.** Agents can complete a Connection but never read what they wrote or what was already there, which keeps hosts, users, options and passwords out of the model's context while still allowing setup automation.
- **Safety flags are tighten-only, including profile moves, setting resets and transport-security driver fields.** An Agent must not be able to remove its own guardrails through an indirect route such as assigning a looser profile or resetting a stricter value.
- **Approvals reuse the person's confirmation rules.** The profile already decides when a statement needs confirmation; routing an Agent request through the same dialog keeps one safety model and leaves no bypass. The dialog denies by default and times out because an Agent can wait indefinitely.
- **An Approval takes the focus instead of sending a system notification.** The person works in the Agent's window when the request arrives and has 60 seconds to answer, so a request that stays behind other windows is lost. Raising the window needs no notification permission and shows the statement at once. Allow takes a click and early typing is ignored, so taking the focus cannot approve anything by accident.
- **A small flat tool surface generated from one registry.** Flat names are unambiguous because the server is dedicated to sqlr. The catalogue comes from the registry, and the skills are tested against it, so a new tool fails the build until a skill covers it.
- **Skills instead of a guide tool.** A guide reachable only through the server teaches nothing before the Agent is connected, and a reference listing arguments repeats the tool schemas. Hand-written skills teach workflows, travel with any agent through `npx skills`, and are embedded from the same files so the app and the repository agree. The initialize instructions keep the essential rules for an Agent without skills.
- **Agent installations at user level, written by sqlr.** Installing into each agent's user configuration makes sqlr reachable from every folder, the Integrated terminal included, with one entry per agent. A project `.mcp.json` in the terminal would duplicate it and ask for a project trust prompt. sqlr rewrites the files on rotation and port change, because both happen inside the app.
- **Direct, format-preserving file edits instead of agent command lines.** Agent command lines need the binary on a `PATH` the desktop app lacks, exist only for some agents, and differ in header support. Editing the file keeps one mechanism for every agent, preserves comments and unrelated keys, and is testable against fixtures. A backup before the first change keeps the edit recoverable.
- **The token stays in the agent's file rather than behind a stdio bridge.** A bridge would keep agent files stable, but it would need the token from the vault on every agent launch, which means a keychain prompt each time, or from a plaintext file, which undoes the vault. Writing the token on an explicit Install, the same consent as Copy MCP config, avoids both.
- **sqlr owns the `sqlr-*` skill names in the Terminal workspace.** Skills describe the current tool surface, so a stale copy misleads an Agent. Rewriting them on change keeps them current, and the per-skill links leave every other skill to the person. `AGENTS.md` carries one marked section that sqlr refreshes, because a stale copy pointed an Agent at a removed tool; the rest of the file is the person's place for local instructions.
- **Configuration writes follow exposure.** A write reaches only exposed Connections and those the session created. Otherwise an Agent could repoint a non-exposed Connection that has a saved password at a host it controls, and receive that password on the person's next connect.
- **Tab Results belong to the tab.** An Agent reads the person's Results through the same envelope as its own, but releasing them stays with the tab, so an Agent never clears the person's grid.
- **A cap on tabs an Agent opens.** Opening tabs lets an Agent propose queries and show objects. Five tabs per MCP session is enough for that and bounds the workspace an Agent can fill. Only the app knows whether a DDL viewer or ER diagram is already open, so at the cap the MCP layer asks it to show the view without opening a tab, and the app answers `busy` only for a view that needs a new one. A check made before the call would race with the person closing the tab.
- **The terminal is a PTY and is human-only.** A command runner would not run TUIs or login shells. Keeping the terminal off the MCP surface, and the terminal launch settings unreadable, means a writable shell command could not be turned into arbitrary code execution chosen by an Agent. `terminal.cwd`, font size and scrollback remain ordinary settings.
- **The shell process group dies with the app.** An Agent running in the terminal must not outlive sqlr; the process group is killed on quit and on Restart after a short grace period.

## Related specs

- [Architecture](architecture.md): component layering, threading and failure containment.
- [Connections](connections.md): the Connection model, profiles, the Credential vault and Agent access stored on a Connection.
- [Query execution](query-execution.md): Sessions, transactions, read-only mode, profiles, Operations and History.
- [Query editor](query-editor.md): the Editor tab, undo and revisions, the Sessions the editor tools reach.
- [Results and editing](results-and-editing.md): the Result grid and value display that the Agent result mapping mirrors.
- [Drivers](drivers.md): Driver manifests, families, Dialects and statement classification.
- [Explorer and objects](explorer-and-objects.md): the Explorer row that carries Agent access.
- [Settings and workspace](settings-and-workspace.md): Setting levels, the toolbar, the status bar and toasts.
- [Diagnostics](diagnostics.md): logging, Incidents and the diagnostics setting that excludes SQL everywhere.
