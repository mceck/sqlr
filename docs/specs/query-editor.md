# Query editor

The Query editor is where a user writes the statements they run. It covers the Editor tab and its binding to a Connection and database, the editor widget with its text buffer, highlighting, statement structure, multi-cursor, undo, find and replace, editing aids, soft wrap, line numbers and autocomplete, the shortcuts that run a statement, a selection or a script, the Query language a tab uses, and the History and Snippets library. Running a statement and the Result it produces belong to [Query execution](query-execution.md) and [Results and editing](results-and-editing.md).

## Concepts

- An **Editor tab** is a tab holding a query editor bound to one Connection and, optionally, one server database. It is separate from an Object editor, a DDL viewer, a document tab and a Redis tab, which share the tab strip but show their own content.
- A **statement** is the text a Query language splits at its top-level separators. In SQL the separators are `;` and a blank line, and for SQL Server and Oracle the batch line (`GO`, `/`); in the Mongo shell it is `;` and a line break outside brackets; in the Elasticsearch console it is a request line; in Redis it is a line; a JSON value is one statement.
- A **Query language** is the lexing and splitting rule a tab uses: SQL for relational Connections, the Mongo shell for MongoDB, the Elasticsearch console for Elasticsearch, Redis commands for the Redis console, and JSON for a value edited on its own.
- The **Catalog** and **Catalog cache** provide the tables, views, schemas, columns and types that autocomplete offers; their scope is described in [Explorer and objects](explorer-and-objects.md).
- **History** is the stored record of every executed statement with its Connection, database, time, duration and outcome.
- A **Snippet** is a named query kept in a folder, global or scoped to one Connection.
- A **Statement scope** is the set of relations with their aliases and the CTE names that the statement around the caret reads or writes, parsed from the text for autocomplete.

## Behaviour

### The Editor tab

A new tab is bound to the Connection and database it was opened from: the explorer's new query, a table's data, a snippet, a History entry or the Palette. A blank one (`⌘T`, or + on the tab bar) and a global snippet's take the Connection selected in the explorer, else the previous tab's, else the only one connected or saved. On a document Connection it is a tab of its requests or shell statements, on the database of the tab in front; on Redis the console of the browser. Otherwise it opens without a Connection, and running it asks to choose one first. A blank tab that has none takes one by the same rule when it runs; a tab whose Connection was deleted never does, because its text was written for another database: running it asks to choose.

- **Connection binding.** The tab's statements run on that Connection's Editor session, and its icon takes the Connection's color. A tab can be pointed at another Connection; its database binding is dropped, its editor switches to the new Connection's syntax, and a tab whose Session has an open transaction refuses the switch until the transaction ends. A tab that shows a Redis browser or a document result stays on the Connection it was opened on. A SQL tab pointed at a document or key-value Connection is refused with a notice ("`<name>` does not run SQL: open it from the explorer").
- **Database binding.** A tab can target a server database other than the Connection's own. The breadcrumb's database segment lists the databases the Connection's root exposes and opens a menu; choosing one rebinds the tab. Changing the database is blocked while the tab's query is running or a transaction is open on its Session ("Finish the query or transaction before changing database."). The same database that the Connection's session already uses counts as no binding.
- **What the tab shows.** The tab button carries a stripe in the Connection profile's color, a database icon in the Connection's color (or its profile's), and the title, underlined by the accent when active. With the work area split, only the tab the toolbar and the menus act on has the accent; the tabs in front of the other groups have a grey line. Above the editor a breadcrumb reads `connection › database › title`, with the run shortcut on the right ("`⌘↵` to run"); clicking the connection segment reveals and selects the Connection in the explorer, or, without one, opens the list to choose it from. A right-click in the editor offers Run statement and Run script with their shortcuts, then Cut, Copy (when text is selected), Paste and Select all. The editor sits above the run's results in a vertical split that starts in favor of the results and can be dragged.
- **Dirty state.** The tab records that its text changed since it opened, including edits made through the MCP server, and exposes that state to Agent tools.
- **Closing** a tab closes its Editor session, asking first when a changed JSON document or a Changeset would be lost; see [Query execution](query-execution.md) for transactions and session close rules.

### Text buffer and layout

- The text lives in a rope. Lines break at `\n`; a `\r\n` terminator is hidden from every position, so a caret never lands between its two bytes.
- Only the visible lines plus two of overscan are laid out and painted. A line longer than 4,096 bytes is laid out over its visible window plus 256 characters on each side, at windows aligned to 128 characters so small scrolls reuse the cache. Positions on such a window assume a monospace advance; proportional glyphs such as CJK or emoji drift there, which is documented and not corrected.
- Laid-out lines are cached, keyed by the line text, its starting lexer state, the window start, the token spans, the font and the editor colors. The cache keeps up to 4,096 entries and about 32,768 characters of text; when it overflows it drops the entries the previous frame did not use, so a retyped long line does not accumulate galleys.
- A rebuilt font atlas (a font loaded on first use, another pixel density, a full atlas) moves every glyph, so it empties the cache: the visible lines are laid out again in that frame.
- An edit is applied to the rope and to the syntax layer only around the affected lines; the rest of the layout cache stays valid. The editor is built to stay responsive on 10 MB files.

### Highlighting

- A resumable lexer produces tokens and a state, chosen by the tab's Query language and, for SQL, by the Connection's Dialect. The state covers being inside a block comment (with nesting depth where the dialect nests comments), a single-quoted string (with backslash escapes where the dialect allows them), a double-quoted string (MySQL), a quoted identifier, and a dollar-quoted string (PostgreSQL).
- The editor stores the lexer state each line starts in and lexes a line without its terminator, so a backslash that escapes a newline behaves as in a full-text lex. Lexing runs toward the lines the user looks at under a 4 ms per-frame budget, always completing at least one line. After an edit it re-lexes from the change and stops as soon as a line ends in the state the following line was already lexed from.
- A long line keeps checkpoints at token starts at or after every 4,096 bytes, with the state there and the position of the next top-level `;`. A window of, or an edit in, a multi-megabyte line lexes a few kilobytes, and the lexer peeks at most three bytes past the text it is given.
- The lexer recognizes keywords, functions, identifiers, quoted identifiers, strings, numbers, comments, operators, punctuation, semicolons and parameters. Keywords and functions come from the Dialect and are case-insensitive; a word followed by `(` is a function; parameters include `?`, `:name` and, for PostgreSQL, `$1`.
- SQL dialects set their own identifier quotes (ANSI double quotes, MySQL backticks, SQLite double quotes, brackets and backticks), their line comment (`--`, MySQL's `-- ` with a required space and `#`), whether `"…"` is a string, backslash escapes, dollar quotes, nested comments and `E'…'` escape strings.
- The Mongo shell and JSON lexer colors `db`, `new`, `true` and similar keywords, a word before `(` as a function, keys as identifiers, quoted keys as quoted identifiers, and `/re/i` as a string; an open string resumes on the next line. The Elasticsearch console colors the method (or `ESQL`/`SQL`) as a keyword, the path as an identifier and bodies as JSON, accepts `"""…"""` strings that span lines and `#` and `//` comments. Redis colors the first word of a line as the command keyword and the rest as arguments.
- Each token kind maps to a theme color; plain text uses the painter's fallback color, so a theme switch recolors and a syntax layer that has not reached a line paints it plain.
- **Toggle comment** (⌘/) uses the language's line comment: `--` for SQL, `//` for the Mongo shell, `#` for the Elasticsearch console. Redis has no comment, so toggle comment does nothing there. It comments every non-blank touched line at its minimum indent (adding a space after the token) or uncomments them, keeping a selection.

### Statement structure and run targets

- Statement boundaries come from the lexer: a SQL script splits at top-level `;` and at a blank line, ignoring semicolons in strings, comments and dollar-quoted bodies and blank lines inside parentheses; the `BEGIN … END` body of a `CREATE`d procedure, function, trigger or event stays whole, with its semicolons and blank lines; a `DELIMITER //` line sets what ends the statements below it until the next such line, as in the MySQL client, and is not sent to the server. So two queries separated by an empty line run separately even without a `;`; the Mongo shell also splits at a line break outside brackets and not before a chained `.method()`, after a comma, a dot or an operator; the Elasticsearch console splits at request lines (a method and path, or `ESQL`/`SQL`) and blank lines; Redis takes each non-blank line; JSON takes the trimmed value.
- **Batch lines.** On SQL Server a line with only `GO` ends a batch and `GO 5` runs it five times (up to 9,999); on Oracle a line with only `/` ends a PL/SQL program. Neither is sent to the server. With these Dialects a program is one statement whatever `;` and blank lines it holds: a `BEGIN … END` block, a T-SQL routine or trigger (to the end of its batch when its body does not start with `BEGIN`), an Oracle anonymous block, routine, trigger, package or type body (with a program declared inside it, up to the `/`). An `ELSE` goes with the statement before it. A T-SQL variable lives as long as its batch, so a `DECLARE` runs together with everything up to the last statement that uses its variables. The statement at the caret is found by splitting the whole batch around it, within the same size limit. Such a unit is classed as destructive when any statement in it is.
- The statement around the caret is found by copying the whole lines between `;` lines around the caret and splitting them (blank lines included), then picking the statement containing the caret, else the nearest one ending before it, else the first one after it. A copy-and-split region that would exceed the configured limit is reported by byte range so the caller can fall back.
- **tree-sitter** parses only the statement around the caret to build its Statement scope, freshly, with a placeholder inserted at the caret so an incomplete name parses as one. The scope query yields the relations read or written with their schema, name, alias and whether the name was quoted, plus the CTE names; a relation named like a CTE is a CTE. A statement of at most 64 KiB is parsed on the UI thread; a longer statement, or a caret on a line over 64 KiB, goes to a background worker that receives a window of 32 KiB on each side of the caret (cut at a lexer resume point) and splits and parses the caret's statement there. The previous scope stays in use until the worker answers, and a newer request supersedes an older queued one. The grammar is fixed to the SQL grammar; another grammar yields an empty scope.
- **Run target.** The primary selection, trimmed, is the target when it is not empty; otherwise the target is the statement at the primary caret. **Script targets** are the statements in the primary selection, else in the whole text. Without a statement to run, both commands say "Nothing to run: write a statement first".

### Running from the editor

⌘↵ runs the statement at the caret or the selection; ⇧⌘↵ runs the script. Both are remappable actions, and the breadcrumb and the empty result pane show the current binding. The editor itself leaves these keys to the app, which applies the Connection profile's confirmations, connects when needed and starts the run; that flow is described in [Query execution](query-execution.md).

### Named parameters

- **What counts.** `:name` in a statement is a Parameter, whatever the SQL Dialect, except in a `CREATE` or `ALTER` (a trigger's `:new.id`) and where the colon belongs to what is before it: `a[1:n]`, `doc:field`, `'key':value`, `x::text`. `?` and `$1` are only highlighted.
- **The question.** Running a statement or a script, Explain and Explain Analyze first ask for the values of its Parameters in one dialog: each name once, whatever its case, in the order it is met, and once for a whole script. The first value has the keyboard, Tab goes from value to value and then to their kinds, Enter runs, Escape or Cancel runs nothing. **Run as written** sends the text with its colons.
- **Kinds.** *Text* is a string literal of the Dialect, *Number* is checked, *NULL* takes no value and *SQL* is written as typed (a list for `IN`, a date literal, a function). Until one is chosen the kind is Number for what can only be a number (`12`, `-0.5`, not `007`) and Text for the rest. The primary action is disabled while a value does not fit its kind.
- **What runs** is the statement with the literals in place of the names. The confirmations of the Connection profile, the transaction rules, sorting, filtering, Refresh, export and History work on that text. An error position is brought back to the text in the editor, and one inside a value to its Parameter.
- **Memory.** The last value and kind of each name are offered again, in any tab, until the App session ends. They are not written to disk, but History keeps the statement that ran, values included. Failure logs and copied error details hold the statement as written, without the values.
- An Agent's run of a tab does not ask: the statements run as they are in the editor.

### Multi-cursor

- ⌥-click adds a caret; ⌥⌘↑ and ⌥⌘↓ add one above or below at the primary caret's column; ⇧⌥I replaces the carets with one at the end of every line the selections touch. Esc closes the completion popup first, then the find bar, then collapses the extra carets, then clears the selection. Clicking elsewhere with no modifier places one caret.
- Carets stay sorted, non-overlapping and at least one; overlapping ones merge. One caret is primary and drives the completion popup, the statement tint and the error reveal: the one a click places, the one added below, or the occurrence a next or all occurrences command lands on; ⌥-click and add cursor above keep the current primary. Edits and moves keep the primary on the same caret.
- Typing, deleting, pasting, indentation and newline edits apply once per caret as one command. Vertical moves keep a per-caret goal column, so moving through blank or short lines and back returns the caret to its column; any other motion, edit or caret placement resets the goal.
- Copying several non-empty selections joins their text with line breaks.
- **Add selection to next occurrence** (⌘D). With an empty primary selection, the first press selects the word around the primary caret; that word is then matched as a whole word with the same case. With a non-empty primary selection, its text is matched with the find bar's Match case and Whole word options. Each press searches after the most recently added selection, wraps around the text, skips ranges already selected, and adds the match as the new primary selection, scrolled into view. When every occurrence is selected the press changes nothing. A selection that spans a line break has no next occurrence, as find never matches across lines.
- **Select all occurrences** (⇧⌘L) applies the same matching rules and selects every match, up to 10,000 carets. The match that holds the previous primary caret stays primary.
- **Undo last cursor operation** (⌘U) restores the carets from before the latest caret-adding command: a caret added by ⌥-click, above or below, at line ends, or by a next or all occurrences command. Up to 100 caret sets are kept; a text edit, undo or redo, a plain click or Esc collapsing the carets starts the history again, while arrow moves keep it. It changes no text and leaves the undo stack alone.

### Undo and redo

- Undo and redo (⌘Z, ⇧⌘Z and also ⌘Y) work in whole groups. Typing and backspacing merge into one group while they continue in the same place, within one second, with the same kind of command, and across a word boundary but not into an earlier non-whitespace character. Moving the caret, placing carets or another kind of edit closes the group.
- A paste, an indent, a comment toggle, a format, a line command and a replace-all each undo as one group. A new edit clears the redo groups. The stack keeps up to 10,000 groups and drops the oldest. Undo and redo restore the carets from before or after their group, with the last one primary.

### Find and replace

- ⌘F opens the find bar above the text, so that it never covers a match; ⌥⌘F opens it with the replace row. A one-line selection prefills the needle, and the needle of the last time is selected, so that typing replaces it.
- The bar offers Match case and Whole word, Previous and Next, how many matches there are, which one is selected ("1 of 2") or "No results", Replace and Replace all, and a close button. Buffers over 2 MB are not counted. While the needle is typed the selection follows to the first match at or after it, scrolled into view. ↵ goes to the next match, ⇧↵ to the previous; in the replacement ↵ replaces the match and goes to the next. A button leaves the keyboard in the bar, except Replace all, after which the editor has it (⌘Z takes the replacement back). The buttons are off when nothing matches. Esc closes the bar.
- Find scans line by line from the caret's position, wraps around the document and never matches across a line break. Replacement and replace-all are one undo group; replace all reports the number of matches ("5 replaced").
- Matches are highlighted in the editor while the bar is open.

### Editing aids

- **Auto-indent.** A newline keeps the current line's leading spaces or tabs and adds one indent unit after an opening `(`; pressing Enter on a line that ends with `)` puts the closing parenthesis on its own line at the original indent.
- **Bracket and quote pairing.** Typing `(`, `[`, `'` or `"` inserts the closing character and leaves the caret inside, unless the next character is a word character or a matching quote. Typing a closing character that already follows the caret moves over it instead of inserting. Typing an opening character over a selection wraps the selection. Backspace between an empty pair removes both characters.
- **Indent.** Tab inserts spaces to the next indent stop (four spaces by default, or a tab when so configured); Shift+Tab outdents. With a multi-line selection both shift every touched line.
- **Line commands** work on every line touched by a selection; a selection that ends at the start of a line leaves that line out. Each press is one undo group across all carets.
  - **Move line up and down** (⌥↑, ⌥↓) move the lines by one and keep the selections on them; at the first or last line the press changes nothing.
  - **Copy line down** (⇧⌥↓) inserts a copy below and moves the selections onto it; **copy line up** (⇧⌥↑) inserts the copy above and keeps the selections on the upper copy.
  - **Delete line** (⇧⌘K) removes the lines with their line breaks; each caret lands on the following line at its column, clamped to the line's length.
  - **Select line** (⌘L) selects from the line start to the start of the next line; pressed again on whole-line selections, it extends them by one line.
  - **Indent and outdent line** (⌘], ⌘[) shift the lines as Tab and Shift+Tab do on a multi-line selection, whatever the selection.
  - Copied and moved lines keep the document's line break style.
- **Format SQL** (⌥⌘L) formats the selection, or the whole text, with the editor's format options as one undo group; it is a SQL formatting aid and leaves the Query language unchanged. Only the case of keywords and the space between tokens change: a clause starts a line (in parentheses only when they hold a query), the words of one join stay together, a comment stays on its own line or after what it follows, and a keyword that is a name there (`b.name`, `SET type =`) keeps its case, because some servers tell it apart. Statements stay apart: an empty line that ends a statement without a `;` is kept whatever the options say, `GO`, `/` and `DELIMITER` lines stay lines of their own, and what a `DELIMITER` other than `;` ends is left as it is. A list is broken at the comma before the item that would pass the maximum line length. The caret stays at its place in the statement and a selection on what it held. A text with an unclosed quote or comment is left alone, with a notice.
- Word motions use ⌥ on macOS and Ctrl elsewhere; ⌘← and ⌘→ go to the line start and end, and Home and End follow the platform's conventions. The same modifiers with ⌫ and ⌦ delete a word or, on macOS, to the line's start or end; at the start ⌘⌫ joins the line with the one above.

### Soft wrap and line numbers

The editor has two independent view toggles. **Line numbers** are on by default and draw a gutter sized to the row count. **Soft wrap** is off by default; when on, a logical line breaks into visual rows at the viewport width, between words: a row ends after the last space that fits, next to an ideograph, and inside a word only when the word alone is longer than the row (then after a dash or another punctuation mark, if there is one). A row index counts the rows of every line the way the layout breaks it, with the same glyph advances and the same rounding, so it agrees with what is drawn also for the lines off screen; it maps an absolute visual row back to its line and row within it, and an edit recomputes only the lines it touched. Cursor movement, selection and hit testing work on visual rows: a click past the end of a row puts the caret after its last word, and ↑ and ↓ keep their column through a shorter row. A line longer than 4 KiB is not wrapped and scrolls sideways. Both toggles are settings and commands, described in [Settings and workspace](settings-and-workspace.md).

### Statement tint

A subtle background marks the statement holding the primary caret. The tint never starts a copy-and-split of more than 64 KiB around the caret: a larger statement stays untinted, and the tint waits until highlighting has reached the caret's line. A text holding a single statement is left untinted, since it would color the whole editor. The tint can be turned off.

### Error underlines

A syntax error with a position becomes a marker: the token at that buffer position is underlined and hovering shows the message. A marker moves with its line and disappears as soon as that line's text changes, because what it said may no longer hold. An error in a script marks the statement that failed, using the line and column the server reported. An edit applied by an Agent is marked the same way.

### Autocomplete

- The popup opens on typing a prefix, on a `.` after a qualifier, and on Ctrl+Space, which also survives an empty prefix and toggles the popup off. An implicit popup opens after one character in a relation context or after a member dot, after two characters in a general context, and never after a dot that follows a number or an operator. It closes when the prefix is gone, on a caret move or on any character that leaves the context, and when it has nothing to offer.
- The context is computed from at most 4,096 bytes before the caret, lexed from a known state, and is one of: off (inside a string, quoted identifier or comment), relation (after `FROM`, `JOIN`, `UPDATE`, `INTO` or `TABLE`, or after a `,` that continues a `FROM` list at paren depth zero), member (after `qualifier.`), or general.
- **Relation context** offers the statement's CTEs, the tables and views of the default schemas (on MySQL and MariaDB, of the Connection's database), and the schema names. Once a name is being typed, the tables and views of the other schemas follow, written as `schema.table`; the server's own schemas are left out, and a schema whose tables were not read yet is read only when nothing else has the name. **Member context** resolves the qualifier as an alias first then as a relation name and offers its columns with their types; a qualifier that names no relation is treated as a schema and offers its tables, views, functions and procedures. **Procedure context**, after `CALL` or `EXECUTE`, offers the procedures of the default schemas and the schema names. **General context** offers the columns of the statement's relations (each shown with its relation and type), the functions of the default schemas, the Dialect's functions (inserted with `()` and the caret inside) and the Dialect's keywords (inserted in upper case). CTE columns are not completed.
- Items are filtered case-insensitively: prefix matches first, then substring matches, ordered by kind (column, CTE, table, view, schema, function, keyword), then by label length and label. With nothing typed, columns come in the order of their table and the rest by name. At most 200 items are offered.
- Identifiers that need quoting are inserted quoted with the Dialect's quote pair; a plain lowercase unreserved name is inserted as it is.
- Accepting a table or view after `FROM`, `JOIN` or a comma in a `FROM` list inserts a short alias with `AS`, including schema-qualified names. For example, `mia_tabella` becomes `mia_tabella AS mt`. The alias uses lowercase initials of segments separated by punctuation or spaces, and of capitals following lowercase letters in camel-case names. At most five initials are used. A name with one segment uses its first letter; a name with no usable initials uses `t`. A collision with a relation name, alias, CTE name or reserved word adds the first available suffix starting at 2, comparing names case-insensitively. The popup detail previews the alias. A following explicit or implicit alias is preserved. Other relation contexts insert the relation name alone.
- The popup lists up to ten rows at a time with a kind badge and a detail line, and scrolls to the selection. It is as wide as its longest row, between 280 and 520 points; a longer row is cut. ↵, Tab or a click accepts the selected item; the arrows move the selection. ↵ is a line break when the word is already typed in full and the list was neither asked for nor moved in. A missing schema or schema list is requested once per popup session, and the popup shows "Loading…" while only such a request would produce items. With no live Connection the popup offers keywords and functions only and requests nothing.
- The popup is drawn by the editor widget and costs one candidate computation per frame for an unchanged (text revision, primary caret); its statement scope is refreshed only when either changes.

### Query language per tab

The Query language follows the tab, not the Connection text. A SQL tab lexes and splits with the Connection's Dialect and completes from the Catalog. A document tab lexes with the Mongo shell or the Elasticsearch console and turns completion off, because there are no SQL names to offer. The Redis console lexes each line as a command. A JSON value editor, in the value panel or the document JSON view, uses the JSON language with completion off. Pointing a SQL tab at another SQL Connection keeps the tab's text and switches its highlighting rules to the new Dialect.

### History

- Every statement whose result leaves the Running state is recorded once: its SQL, Connection, server database when the tab was bound to one, start time, duration and outcome (rows, rows affected, failed with the message, or cancelled). A statement that runs as part of a script is recorded statement by statement.
- A statement whose text may hold a secret is not recorded: text containing `pwd`, `password`, `api_key` or `identified by`, case-insensitively, never enters the plaintext history. The same rule guards Snippets.
- The stored SQL is cut at 1 MiB on a character boundary. The store keeps the newest 100,000 history rows: the engine trims older rows as its first background job at startup, and the trim also removes rows written by earlier versions with password-bearing SQL.
- History lives in the local database ([Architecture](architecture.md)). When that database cannot be opened, History and Snippets live in memory for the session and the status bar carries a warning that they will not be saved.
- The History panel shows, newest first, each entry's local timestamp (`YYYY-MM-DD HH:MM:SS`), Connection name, duration (`850 ms`, `1.2 s`, `2 m 05 s`), an outcome icon with `N rows`, `N affected`, `failed` (its message on hover) or `cancelled`, in columns, and the statement on one line without its comments (its first 200 characters), with the full SQL on hover. The search field has the keyboard when the panel opens; ↓ goes from it to the list; there the arrows, Home, End and the Page keys move the selection and ↵ opens it. A search without a match says so.
- **Search** is a case-insensitive substring match over the stored SQL, `%` and `_` matched literally. **Filter** narrows to one Connection or shows all. A search returns at most 200 entries. The panel and the command palette each keep their own search and results.
- **Reopen** (double-click or "Open in new tab") opens a new tab with the entry's SQL, on its original Connection and, for a SQL tab, its original server database, without running it. When the Connection is no longer saved the tab opens unbound with a notice. A document or key-value Connection opens the matching tab kind.
- **Insert** puts the SQL at the active editor's carets, with a blank line between it and the text around it so that it stays a statement of its own (a caret inside a statement puts it after that statement, which stays whole), or in a new tab when the active tab has no editor; **Copy SQL** puts it on the clipboard. **Clear history** asks first and deletes the entries of the filtered Connection, or of every Connection when no filter is set; Snippets are kept. History outlives the Connection it names; after a Connection is deleted its entries show the stored connection id in place of a name.
- **Save as snippet…** in an entry's context menu opens the snippet dialog with its full stored SQL and a suggested name, even with every Editor tab closed. Scope starts at the entry's Connection when it is still saved, or Global otherwise. The user can edit the draft and save or cancel it.
- A newly stored entry refreshes every open search, so a run appears in the panel immediately.

### Snippets

- A Snippet has a name, a `/`-separated folder path (empty at the top level), an optional Connection scope (global when absent) and its SQL. The store keeps them sorted by folder, then name.
- The Snippets panel lists global Snippets plus those of the active tab's Connection, in folders that can be expanded and collapsed; a filter narrows by name and expands every folder holding a match. A Snippet's SQL shows on hover.
- **Insert** (double-click or the menu) puts the SQL at the active editor's carets; **Open in new tab** opens it on its Connection's tab without running it; **Edit** reopens the dialog; **Delete** asks for confirmation first.
- The snippet dialog edits name, folder, scope (Global or a Connection) and SQL. Save stays disabled while the name is empty. Folder segments are trimmed and empty ones dropped; saving trims the name and gives a new Snippet an id and a saved time, and opens its folder in the panel.
- **Save as snippet** (⌘⇧S) opens the dialog on the active editor's selection, or its whole text, and suggests as a name its first statement on one line, without comments, clipped at 48 characters. With no editor focused it opens an empty dialog. A snippet that may hold a secret cannot be saved: the dialog says why while the text can still be changed ([Secrets](connections.md)).
- Snippets are saved in memory at once and written to the local database behind, with a notice if the write fails.

## Architecture

The UI owns the editor widget, which holds the text buffer, the syntax layer, the layout cache, the completion popup, the find bar and its workers, and returns the text changes and requests it makes. It calls no engine and no store.

Core provides the Dialect-aware lexer, the Query language lexers and splitters, the statement splitter, the identifier quoting and unquoting, the Catalog types and the snippet and history records. The statement scope parser and its background worker live in the UI, as does the per-line syntax layer.

The app owns the Editor tabs, their Connection and database binding, the run shortcuts, the History and Snippets panels, their dialogs, and the wiring that turns panel actions into engine and store calls. The engine owns the in-memory History views and the Snippet list, records History when a statement settles, and persists both through the store's ordered write queue to the local database. The store owns the History and Snippet tables.

```mermaid
flowchart LR
  Editor[Editor widget] -->|changes, needs| App
  App -->|run, search, save| Engine
  Engine -->|queue| Store[(local database)]
  Store -->|entries, snippets| Engine
  Engine -->|snapshots| App
  Catalog[Catalog cache] -->|schemas, tables, columns| Editor
```

## Data model

- **Editor tab**: key, title, Connection, optional server database, editor state (text, carets, language, markers, view toggles), last run, dirty flag.
- **History entry**: id, Connection, optional database, SQL (at most 1 MiB), start time, duration, outcome (`rows`, `affected`, `failed` with message, `cancelled`).
- **History search**: text, optional Connection filter, limit (0 means 200).
- **Snippet**: id, name, `/`-separated folder, optional Connection, SQL, updated time.

## Non-functional requirements

- The editor stays interactive on 10 MB files: only visible lines are laid out, only a few milliseconds of lexing run per frame, and an edit re-lexes and re-lays out only the lines it touched.
- A keystroke costs the same on a 1 MB line as on a short line.
- An unchanged line is never laid out twice, and scrolling small distances reuses the long-line windows.
- The autocomplete popup is perceived as immediate (under 50 ms) and never parses more than the statement around the caret; a statement over 64 KiB is parsed off the UI thread.
- A statement scope parse and a completion request never block the UI thread for a long statement.
- History searches and persistence run on the store worker; the UI only reads their snapshots.

## Decisions

- **A dedicated editor widget instead of the framework's text field.** The framework's text field re-lays out the whole text on every frame and has no multi-cursor, completion popup or serious undo, so it cannot handle large files. A purpose-built widget keeps the work proportional to what is visible and edited.
- **VS Code's editor chords in the default preset.** Most people writing SQL today also use VS Code, and the editor already supports several carets; adopting ⌘D, ⇧⌘L, ⌥↑/↓ and the other line chords spares them relearning. Duplicate line moves to ⇧⌥↓ (VS Code's copy line down) so ⌘D can select occurrences.
- **A caret history separate from the undo stack.** Undoing one ⌘D too many should not undo text, and undoing text should not drop carets the user just built, so caret operations keep their own short history.
- **A resumable per-line lexer instead of parsing the document.** Highlighting must stay smooth while typing in a large file. A lexer that carries its state line to line, with checkpoints inside long lines, re-lexes only from an edit until the state converges, and avoids a full parse per keystroke.
- **tree-sitter only around the caret, off the UI thread above 64 KiB.** Structure is needed for autocomplete context, not for highlighting. Parsing the statement around the caret keeps the work small; pushing a large statement to a worker with a window around the caret keeps a frame from stalling, at the cost that a window may miss relations outside it, which only narrows the candidates.
- **A rope with a per-line layout cache.** Edits in the middle of a large text stay cheap and unchanged lines are never re-laid out. A char-addressable buffer with hidden `\r\n` terminators keeps positions simple and multibyte text safe.
- **Statement boundaries from the lexer, scope from tree-sitter.** The lexer already distinguishes strings, comments and dollar-quoted bodies, so splitting at top-level separators is exact and cheap; the grammar is only needed for names and aliases.
- **A blank line ends a statement too.** People paste several queries separated by an empty line rather than a `;`, and running with the caret in the second one must run only that one. The cost is that a statement kept on several lines cannot hold a blank line outside parentheses; the tint on the statement at the caret shows the boundary as soon as it is typed.
- **Grouped undo with time and locality.** Character-by-character undo would make correcting a word tedious; grouping a run of typing or backspacing while it stays in place and in time matches what users expect, and restoring carets makes undo of multi-caret edits predictable.
- **Find within a line.** Scanning line by line without building the whole text keeps memory bounded, and a needle that never spans lines mirrors how SQL and shell commands are read; the cost is that a needle with a line break finds nothing.
- **History recorded from settled Results, in the store.** Recording when a statement first leaves Running captures the real outcome and duration once, and writing through the store worker keeps the UI thread free. Secret-bearing SQL is excluded before it reaches the plaintext store.
- **History and Snippets in the local database, with an in-memory fallback.** The local database already exists for the Catalog cache and layouts; using it keeps one storage mechanism. When it cannot be opened the session still works and says clearly that nothing will be saved, rather than failing to start.
- **Snippets are global or Connection-scoped.** A snippet tied to one Connection should not clutter another's list, while shared SQL should be available everywhere; folders keep a growing list navigable.
- **A tab's Query language follows the tab kind, not the text.** The same tab strip holds SQL, document, Redis and JSON editing, and each has its own lexer and splitting rules; keeping the language on the tab means the editor never guesses from the text.
- **Parameter values are written in the statement as literals, not bound.** A bound value needs a type, which each server infers its own way, and every feature that wraps or repeats a statement (sort, filter, export, Explain, History) would need to carry the values beside it. A literal works in all of them, and can be a list or an expression.

## Related specs

- [Architecture](architecture.md): the UI and engine threads, the store and the local database.
- [Query execution](query-execution.md): what a run does, Sessions, confirmations and Results.
- [Results and editing](results-and-editing.md): the Result grid and the document and value views a run produces.
- [Explorer and objects](explorer-and-objects.md): the Catalog and Catalog cache that feed autocomplete.
- [Drivers](drivers.md): the Dialects and their lexing, splitting and identifier rules.
- [Connections](connections.md): Connections, the Credential vault and the secrets rule.
- [Settings and workspace](settings-and-workspace.md): the keymap, soft wrap, line numbers, font and History panel docking.
- [Agents and terminal](agents-and-terminal.md): editor tabs edited and run through the MCP server.
