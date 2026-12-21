# Decision log

Append-only. A changed decision is a new entry; the old one only gets its status flipped and a pointer forward.

## DEC-001 - A standalone TSP program, not a Luau block or psql parsing

**Date:** 2026-12-10
**Status:** Decided

`tern-db` is a separate program that runs in a Tern pane and draws through the Tern Surface Protocol (the
`tern-sdk` Rust crate). A thin Luau window plugin (`plugin/`) only adds the "Open database…" palette command.

**Why:** A Tern block is a Luau program under a 50 ms handler budget in the window and a 2 s budget in the host,
with no database driver: it could only shell out. A standalone program owns a real driver, a real connection and
its own threads, so a statement can run for minutes, stream rows through an open cursor and be cancelled with the
server's cancel protocol. It still gets Tern's native table, editor, stats and cards, because the protocol is
the same one blocks speak.

**Alternatives considered:**
- A Luau block that runs `psql` and parses its output - rejected: no cursor to continue ("Load more" would re-run
  the query), no cancel except killing the process, no typed values (NULL and the empty string look alike in
  `psql` text output), and every error would be scraped from stderr.
- A plugin host half with its own process - rejected: same driver problem, and a 2 s host-call budget.
- A TUI that paints cells - rejected: the point of TSP is that Tern lays out, draws and animates.

**Consequences:** `tern-db open` only works inside Tern (outside it prints that and exits 2). The program has to
implement its own text editing for the SQL field: Tern draws the field, the program owns the text.

## DEC-002 - Rust, not Go or Python

**Date:** 2026-12-10
**Status:** Decided

Written in Rust against `tern-sdk`, the postgres crates and rustls.

**Why:** Thomas's machine has `cargo` and no Go toolchain. The result is one self-contained binary (TLS is
rustls, not the system OpenSSL) that can be copied to a server, where the program next to the database needs no
runtime. The Rust SDK is synchronous with a `Waker`, which fits a UI thread plus one worker thread without an async
runtime in the program.

**Alternatives considered:**
- Go (`tern-sdk/go`) - rejected: not installed here, and installing a toolchain for one program was not worth it.
- Python (`tern-sdk` for Python, psycopg) - rejected: needs a runtime and packages on every machine the program
  runs on, and the interpreter's startup and memory cost for a tool that sits open all day.
- TypeScript - rejected for the same runtime reason.

**Consequences:** `cargo install --path .` is the install. The MariaDB driver will be a second `Driver`
implementation in Rust. Clippy and rustfmt are not installed on this machine (only `rustc` and `cargo` from
Fedora), so they run in the `rust` container; see the README.

## DEC-003 - Secrets from ~/.pgpass, then the keyring, then a prompt

**Date:** 2026-12-10
**Status:** Decided

The password is looked up in `~/.pgpass`, then the Secret Service keyring, then asked for in the UI with an opt-in
"Remember in keyring". It is never written to `connections.toml`, never logged, and a refused password is asked for
again instead of retried.

**Why:** `~/.pgpass` is what `psql` already reads, so a connection that works in a terminal works here and the
secret lives in one file with the right mode (a file with group or world access is ignored, as libpq does). The
keyring covers the person who does not want a plaintext file. The prompt covers everyone else without making the
config file a place to put a password. The pgpass lookup matches on the configured host, port, database and user,
not on `127.0.0.1:<tunnel port>`, because the tunnel's port changes every run and the configured host is the one the
person wrote in the file.

**Alternatives considered:**
- A `password` field in `connections.toml` - rejected: a secret in a file that gets copied, committed and pasted.
- A `password_cmd` (run a command that prints it) - deferred: useful with `pass` or a vault, but it runs arbitrary
  commands from a config file. Revisit when someone needs a password manager that has no Secret Service.
- Keyring only - rejected: servers and containers have none.

**Consequences:** The password travels once over the TSP link when typed at the prompt (drawn as dots by Tern's
`secret` input); `TERN_TSP_RECORD` would record it, so do not record a session that prompts. The keyring entry is
keyed by user, host, port and database, not by connection name, so renaming a connection keeps its password.

## DEC-004 - Row editing in a card beside the table, not in the grid

**Date:** 2026-12-10
**Status:** Decided

Phase 3 edits data in a row-edit card next to the results table (Tern's design-guide master/detail layout), saved
with an optimistic `UPDATE … WHERE pk = $pk AND col = $old`. Phase 1 only lays the ground: typed values that keep
NULL apart from `''`, and result sets that know their source table and primary key.

**Why:** Tern's `table` is a read-only picture; its cells draw text, badges, buttons, sparklines and meters, and
have no editable cell. A card of real `input` and `editor` fields gets native editing, a NULL toggle per field and
validation per type, and one Save for the row, so a half-edited row is never written. The optimistic `WHERE`
turns a concurrent change into a visible conflict instead of a lost update.

**Alternatives considered:**
- In-grid editing (a cell becomes an input) - rejected: not possible with the `table` kind, and rebuilding a grid
  from `el` rows loses selection, sizing, priority-hiding and copy that the kind gives for free.
- Editing by typing `UPDATE` in the editor - already possible on a read-write connection; it is not row editing.
- Writing back on every keystroke - rejected: partial values reach the server.

**Consequences:** Editing needs a result that is one table with its primary key among the columns. The driver
reports `source` (table OID, schema, name, primary key) from the column metadata. That is a hint, not a proof: the
metadata cannot tell a self-join from a plain `SELECT`, so phase 3 must check the statement before offering Edit.

## DEC-005 - A statement's cursor is an open portal; the driver owns it

**Date:** 2026-12-10
**Status:** Decided

Each statement runs in its own transaction (READ ONLY on a read-only connection). The driver prepares it, binds an
unnamed portal and fetches 500 rows at a time, handing each page to a `Sink` and asking it whether to fetch more.
The transaction commits when the portal is exhausted and also when the person moves on without loading the rest:
a statement that returns rows has already done its work by then, and a plain `SELECT` has nothing to keep.

**Why:** "Load more" must continue the same query, not run it again: re-running can return different rows or run a
side effect twice. A portal is the protocol's own cursor, works for `INSERT … RETURNING` as well as `SELECT`, and
needs no change to the person's SQL. `Driver::execute` keeps the transaction on the stack for the whole life of
the portal, which is what the `postgres` crate's borrowing wants, and the callback keeps the engine out of the UI.

**Alternatives considered:**
- `DECLARE … CURSOR` / `FETCH 500` - rejected: only for `SELECT`, needs the SQL rewritten, and a cursor outside a
  transaction needs `WITH HOLD`.
- `LIMIT 500 OFFSET n` per page - rejected: re-runs the query, different pages can overlap or skip, and it
  rewrites the person's SQL.
- Fetch everything and page in memory - rejected: the point is not loading a table of millions into memory.

**Consequences:** On a read-write connection a statement that leaves a portal open (more than 500 `RETURNING`
rows, say) holds its transaction open until the rest is loaded or the next statement starts. One statement per run
(Postgres refuses several in a prepared statement) and no `$1` parameters. The command tag is derived from the SQL
and the row count, because the driver reports only a count.

## DEC-006 - The schema and CSV exports use connections of their own

**Date:** 2026-12-10
**Status:** Decided

A session holds up to three kinds of connection: the **worker's** (the person's statements), a **catalog**
connection (one thread, started on login, reads the schema) and one short-lived **export** connection per CSV
export. The login hands the UI a `Remote` (the target, tunnel port included, and the password the login used,
in memory only); the UI opens the other two from it. A Postgres connection is a backend process of a few MB; a
tunnel is shared, so none of this opens another ssh.

**Why:** the worker's connection is busy for as long as a statement runs or a cursor is open, and on a
read-write connection an open portal holds a transaction. Reading the catalog on it would wait behind a 30 s
query, or be blocked by the cursor the person has not finished; and `COPY … TO STDOUT` of 50k rows takes the
connection for its whole duration. The catalog thread coalesces refreshes and reconnects once on a connection
error; an export is `READ ONLY` whatever the session allows, so re-running the statement can never write.

**Alternatives considered:**
- One connection, serialised - rejected: the sidebar and a long query would block each other.
- A pool - rejected: nothing needs more than these three, and a pool makes "which connection holds my
  transaction" a question.
- Export from the rows already loaded - rejected: the display is capped (DEC-007); the file must hold every row.

**Consequences:** three connections per session in `pg_stat_activity`, two of them `idle` most of the time.
Cancelling an export sends the server a cancel request (the protocol's cancel key) instead of dropping the
reader: dropping `CopyOutReader` reads the rest of the result first, which for a table of millions takes as
long as the export itself (found in the headless run: a 30M-row cancel took 16 s). The catalog is Postgres
specific SQL behind `Driver::load_catalog`; MariaDB brings its own.

## DEC-007 - The table shows at most 2,000 rows; export is for the rest

**Date:** 2026-12-10
**Status:** Decided

The results table holds at most `DISPLAY_CAP = 2000` rows. At the cap the worker closes the cursor, marks the page
`capped`, and the stats strip and toolbar say so and point at "Export CSV…".

**Why:** the Tern SDK sends a `table` node's rows as one prop and re-sends the whole prop on every render, so
every keystroke or page after N rows costs O(N) on the wire and in the diff. At 500 rows per page that is free; at
50,000 it is a stall on every Load more. The first fix considered was windowing (send only the visible slice and
scroll through the rest): the `table` kind has no virtual window or scroll events, so the program cannot know
which rows are visible and would have to paginate with its own controls. That is a paging UI the person did not
ask for, built on a seam the SDK does not offer.

**Alternatives considered:**
- Window with Prev/Next - rejected for the reason above; revisit if the `table` kind gains scroll or `window`
  events.
- A higher cap - the cap is where one render costs a few ms; 2,000 is four pages of Load more. Raising it is a
  one-constant change (`worker::DISPLAY_CAP`).
- Keep growing, rely on `virtualize` - rejected: `virtualize` is a client-side draw optimisation; the rows still
  cross the wire on every render.

**Consequences:** a result past 2,000 rows can't be read in the table; export it. `Rows` shows "capped · export for
all". Because the cursor is closed at the cap, a later "Load more" does not exist for that result (the statement
would have to run again). Phase 3 row editing works on the loaded rows only.

## DEC-008 - History: one JSONL file per connection under `$XDG_STATE_HOME`

**Date:** 2026-12-10
**Status:** Decided

History is `$XDG_STATE_HOME/tern-db/history/<slug>-<hash>.jsonl` (default `~/.local/state/tern-db/history/`), one
file per connection name, one JSON object per line: `sql`, `at` (Unix ms), `ms`, `rows`, `ok`, `error`. The newest
1,000 entries are kept; going over rewrites the file atomically. The directory is mode 0700, the files 0600.

**Why:** history is state, not configuration, so it does not belong beside `connections.toml` (which people
commit to dotfiles); XDG says state goes under `$XDG_STATE_HOME`. JSONL appends cheaply, survives a crash mid-line
(a damaged line is skipped on read) and is readable with `jq`. The file name carries a readable slug and an FNV
hash of the exact name so `"a b"` and `"a-b"` never share a file.

**Privacy:** statements can contain data. Before saving, tern-db replaces the password of `ALTER/CREATE ROLE|USER
… PASSWORD '…'` with `'***'`. It never records bound values: phase 3's `UPDATE … WHERE pk = $1` entries are
stored with their placeholders. The files are private to the user, but they are plaintext: do not point
`XDG_STATE_HOME` at a shared directory.

**Alternatives considered:**
- SQLite - rejected: a dependency and a lock for 1,000 lines.
- One file for all connections - rejected: the list would mix databases, and trimming is per connection.
- History in `~/.config/tern-db` - rejected: config and state are different life cycles.

**Consequences:** deleting history is deleting a file. History records the statement text only, not its
result; "Run" runs it again.

## DEC-009 - The sidebar is a `list`, not Tern's `tree`

**Date:** 2026-12-10
**Status:** Decided (revisit with the SDK)

**Why:** the `tree` kind reports only chevron `toggle` events. A click or double-click on a table row never
reaches the program, so "open this table" cannot be built on it. A `list` of `item`s sends `select` and
`activate` (double-click, Enter) with the item id, and the program draws depth with indentation and a chevron icon.

**Consequences:** the sidebar re-sends its whole item list when anything folds, and the program owns the keyboard
(Alt+B moves it between sidebar and editor). If `tree` gains `select`/`activate`, swap it in: `sidebar::rows`
already yields a flat list with ids and depths.

## DEC-010 - Completion replaces the word and quotes identifiers itself

**Date:** 2026-12-10
**Status:** Decided

The catalog has PascalCase names (`"Sets"`, `"SetNum"`), which Postgres only finds when quoted. Completion
matches the typed word case-insensitively and ignores a leading `"`, so `sets`, `Sets` and `"se` all offer
`"Sets"`; accepting **replaces** the typed word with the name rendered by the quoting rules (quote when it has
an upper-case letter, a character outside `[a-z0-9_$]`, a leading digit, or is a reserved word) and qualifies
with the schema only when the schema is not on the search path. A ghost is shown only when the suggestion is a
pure suffix of what was typed, because a ghost cannot rewrite text.

**Why:** a ghost-only completion could offer `Sets` after `se`, but accepting it would type `Sets` unquoted,
which Postgres folds to `sets` and fails with `relation "sets" does not exist`: the completion would produce the
exact error it should prevent. A caret-anchored overlay list can show the quoted spelling and the column type, and
accepting it can rewrite the word.

**Consequences:** the context rules are lexical (the last keyword before the word, aliases from the statement's
`FROM`/`JOIN` list), not a parse; where they can't tell, nothing is offered rather than something wrong.

## DEC-011 - Row edits match by key and `xmin`, not by the old values

**Date:** 2026-12-10
**Status:** Decided

An `UPDATE` or `DELETE` of one row is `WHERE <key columns> = … AND xmin = $n::text::xid`. When the card opens, the row is
read again and `xmin::text` is kept as the row's version; a save that matches zero rows is a conflict: nothing is
written, the card says so, and the person chooses Reload row (keeps their edits, shows the new values beside them) or
Discard.

**Why:** the design in DEC-004 was `AND col = $old` for each column. `xmin` is the transaction that wrote the row
version, so any change by anybody (even one that writes the same value, even a column the card doesn't show, even a
trigger) is noticed with one comparison, and the statement carries one extra parameter instead of one per column. A
per-column check would miss a changed column that isn't in the result, and would compare floats, JSON and arrays
through text round trips that don't always match. It also tells "deleted" (the re-read finds nothing) from "changed".

**Alternatives considered:**
- `AND col = $old` for every changed column - rejected for the reasons above; DEC-004 is superseded on this point.
- `SELECT … FOR UPDATE` while the card is open - rejected: it holds a transaction open for as long as a person
  thinks, and blocks other writers.
- A `updated_at` column - rejected: tables don't have one.

**Consequences:** the 32-bit `xmin` is compared as text, so it works on every table without a version column. A
second `UPDATE` by anybody always writes a new row version and so a new `xmin`; a row merely locked with
`SELECT … FOR UPDATE` is not a conflict until it changes.

## DEC-012 - Values are bound as text and cast in SQL

**Date:** 2026-12-10
**Status:** Decided

Every value the card writes is a `text` parameter cast to the column's type: `SET "Year" = $2::text::integer`. A NULL
binds as SQL NULL. The cast uses the column's type name without its length (`numeric`, `character varying`), so the
column's own length and scale are enforced on assignment, not truncated by an explicit cast. Results are read back as
text too (`"col"::text`) for the fields, next to the typed value the grid shows.

**Why:** Postgres parses `'2026-12-10 13:45:00+02'::timestamptz`, `'{1,NULL}'::int[]`, `'happy'::mood` and a custom domain
the same way a person would type them in `psql`, so there is no encoder to write or get subtly wrong for each type, and
a type added by an extension works. The error for a bad value is the server's own (`22P02 invalid input syntax for
type integer`). A client-side check (`edit::validate`) only exists to say what is wrong before the round trip.

**Alternatives considered:**
- Typed binds (`i32`, `chrono` types, …) - rejected: a binder per type, and none for enums, arrays of enums, ranges or
  extension types.
- Writing the values into the SQL text with quoting - rejected: quoting bugs are injection bugs, and the history would
  then hold the values. Placeholders keep the statement and its history clean.

**Consequences:** the history holds `UPDATE … SET "Name" = $1::text::text …` and never a value. The statement can't be
re-run from the history ("Run" fails with "bind parameters are not supported"), which is the point. `timestamptz`
text comes in the session's TimeZone; a value typed without a zone is read in it.

## DEC-013 - Each row save is its own transaction

**Date:** 2026-12-10
**Status:** Decided

Update, insert and delete each run in a transaction of their own on the editing connection and commit at once, like
DataGrip's auto-commit mode. There is no pending-changes list and no "commit" button.

**Why:** the card edits one row; the conflict check (DEC-011) is per row; and an open transaction would hold locks
for as long as the person leaves the card open. A failure leaves the card as it was with the server's message.

**Alternatives considered:**
- A manual-commit mode with a changes list - deferred: it needs a place to show pending changes, and every other
  row's conflict check would have to wait for the commit. Worth building if multi-row edits are wanted.

**Consequences:** the editing connection is READ ONLY-or-READ WRITE per transaction (`BEGIN READ WRITE` only when the
session allows writes), so it never holds a write transaction open. A lost connection during a write is reported as
"reload the row": nobody knows whether it was applied, and the write is not retried.

## DEC-014 - "Allow writes" lasts for the session and is never saved

**Date:** 2026-12-10
**Status:** Decided

A read-only connection's cards are locked. "Allow writes this session" asks first (naming the connection and the
database); on yes the UI marks the session writable, the worker runs later statements in `READ WRITE` transactions and
the editing connection starts writing. Nothing is written to `connections.toml`, and the head badge reads
`read-write (session)`. A new tern-db session starts read-only again.

**Why:** `read_only = true` is a promise to the person who set it; a one-click permanent change would break it, and a
file edit is available for anyone who means it (`read_only = false`, which works as before). Doing it per
transaction (`BEGIN READ WRITE` overrides `default_transaction_read_only` for that transaction) means no reconnect, no
second login and no lost cursor.

**Alternatives considered:**
- Reconnect without the read-only default - rejected: it asks for the password again if it came from the prompt, and
  drops an open cursor.
- Unlock only the card's writes, not the editor - rejected: the badge would lie; the unlock is one state for the
  whole session.

**Consequences:** while unlocked, a statement typed in the editor can write too. The strip says so ("lifts READ ONLY for
this tern-db session"). The catalog and export connections stay read-only whatever the session allows.

## DEC-015 - Load more across result tabs: only the last statement keeps its cursor

**Date:** 2026-12-11
**Status:** Decided

A run of several statements gives each one a result tab (DEC-018). The connection can hold one open portal (cursor)
at a time, because the next statement runs on the same session. So every statement of a run except the last is read
to the 2,000-row display cap (DEC-007) and its transaction ended before the next starts; the last (or only)
statement keeps its cursor open and its tab offers Load more as before. The worker pages the earlier statements
without waiting for a click. A pinned tab whose cursor a later run closes keeps the rows it has, is marked "no more rows
load", and offers no Load more; run its statement again for more.

**Why:** it is the only choice that keeps every tab complete up to the cap without ever re-running a statement and
without a second connection per tab.

**Alternatives considered:**
- Re-run the statement with `OFFSET`/`LIMIT` for Load more on an old tab - rejected: it repeats side effects of
  `INSERT … RETURNING` and `UPDATE … RETURNING`, and gives different rows when the data or the sort changed meanwhile.
- One portal or connection per tab (keep all cursors open) - rejected: it needs a connection per statement of
  the script, and on a writable session each open portal holds its write transaction open; a 30-statement script
  would hold 30 of them.
- Stop after 500 rows for earlier tabs, no Load more for them - rejected: a tab that ends at 500 with no way on
  looks like the whole result, and the cap already exists.

**Consequences:** earlier statements read up to 2,000 rows each even when you only look at the last tab (cost is
bounded and happens once). On a writable session a statement that writes (`… RETURNING`) commits before the next
starts, as in the one-statement-at-a-time Run all that existed before; there is never a write transaction left open
behind an earlier tab. Row editing works on any tab whose result is editable (DEC-010 rules), including the capped
ones, on the rows it shows. The cap note says rows past it cannot be edited.

## DEC-016 - The SQL editor owns its selection; the mouse cannot select for the program

**Date:** 2026-12-11
**Status:** Decided

Tern draws its own selection in an editor with native editing and sends the program nothing about it: a drag,
`shift`+arrows and `ctrl+a` produce no event, and `ctrl+enter` arrives as a plain key (`protocol/input`, "Native
editing"; confirmed by recording a session with `TERN_TSP_RECORD`: the drag and `shift+right` were followed only by
acks). The program hears an `edit` only when typing, delete or cut replaces the selection, and one zero-width `edit`
at the new caret after a click. Programs cannot read the clipboard (`guide/terminal`). So the SQL editor sets a
`mode` label (which turns native editing off) and draws its selection from `anchor` and `cursor`, moved by the
program on `shift`+arrow, `home`, `end`, `pgup`, `pgdn`, their `ctrl` versions and `ctrl+a`. `ctrl+enter` runs
exactly that selection, split into statements; with no selection it runs the statement at the caret.

With native editing off a click only focuses the editor (no caret placement), and a mouse drag still highlights text
(Tern draws it) that the program cannot see. `alt+m` turns native editing back on: clicks place the caret and drags
select, with `ctrl+enter` running the statement at the caret. Copy and cut (`ctrl+c`, `ctrl+x`) write OSC 52 through
`session.write_raw`.

**Why:** running the selection needs the selection; the keyboard is the only input that reaches the program.

**Alternatives considered:**
- Keep native editing and run the statement at the caret only (the previous behaviour) - rejected: it cannot run a
  selected fragment or a few chosen statements, the point of this phase.
- Detect a mouse selection when the user cuts or deletes it (the `edit` event carries `from`/`to`) - rejected as the
  way to run it: it destroys the text first, so it would be an "undo it" hack on delete, and it still cannot run
  without changing the text.

**Consequences:** the mouse cannot place the caret in the default mode; `alt+m` is the escape hatch, and the
choice is per session. Whether the terminal honours OSC 52 is up to it (not testable headless). A mouse drag in
the default mode highlights text that `ctrl+enter` ignores: the legend shows "run selection" only for a
program-owned selection.

## DEC-017 - The editor fills its area; a Tern `split` divides it from the results; the ratio is kept per connection

**Date:** 2026-12-11
**Status:** Decided

Before anything has run the editor has the whole area; after a run a vertical `split` (Tern's, with a draggable handle)
divides it from the results, 45%/55% by default. The editor is a freeform field: it takes its pane's height and scrolls
inside itself, keeping the caret in view. The ratio the handle reports on release (the `change` event) is
saved per connection in `$XDG_STATE_HOME/tern-db/layout/<connection file stem>.json` and clamped to 12%…88%. A
stylesheet (`session.stylesheet`) makes the editor's scroller as tall as its pane, because `maxLines` alone caps at a
line count and an uncapped editor grows past the pane.

**Why:** the vocabulary has a `split`, so no fixed ratio and maximize key are needed. The layout file is
separate from `connections.toml` (which holds nothing the program writes) and from the history.

**Alternatives considered:**
- A fixed 45/55 split with a maximize key - not needed, `split` exists.
- Keeping the ratio in `connections.toml` - rejected: the program must not rewrite the user's config.

**Consequences:** the stylesheet targets Tern's `.sf-editor.capped` and `.sf-ed-scroll`, which the docs mark "inner, may
change"; a Tern update that renames them makes the editor grow with its text again (and the pane scroll), not break.

## DEC-018 - One result tab per statement, pinned tabs, and where the tab's data lives

**Date:** 2026-12-11
**Status:** Decided

Every run starts its statements one at a time, each in a tab of its own (labels `1 · Users`; the SQL is shown beside the
strip, full text as tooltip). A statement that fails makes an error tab and the run stops. A new run drops the previous run's
tabs except pinned ones, whose in-flight exports are left running unless the tab is closed. History records each
statement. Each tab holds its own results, table, error, export state and edit card: the active tab's data stays in
the fields the rest of the code already uses and the others are parked in their tab (`park`/`unpark`/`with_tab`),
so one mechanism serves every tab and events for a tab that is not showing (an export finishing, a row save) are applied
to it without switching.

**Why:** the card and grid code works on one result; parking keeps it unchanged and means row editing on a tab
follows the rules for any result.

**Alternatives considered:**
- Per-tab state everywhere (`self.tab().results`) - rejected: it touches every line of the card, table and export code
  for no gain.
- Tern's `tabs` kind for the strip: used, but it has only an id and a label span per tab: no tooltip, tone, pin or close.
  The error tone is the label's `error` span style, the pin is a ● prefix, and the pin and close buttons sit in the
  toolbar beside the strip.

**Consequences:** the tab strip is hidden for one unpinned tab. A statement's rows arrive only in the tab that
started it, even when you have switched away; the run follows its own tabs until you pick one.

## DEC-019 - Native editing is the default; the caret is tracked and Ctrl+Enter refuses when it is uncertain

**Date:** 2026-12-11
**Status:** Decided (changes the default of DEC-016, which stays in force for the select-to-run mode)

Thomas wants to click into the text and fix a typo mid-word, so the SQL editor uses Tern's native editing by default
and Alt+M switches to the program-owned select-to-run mode of DEC-016. The choice is remembered per user in
`$XDG_STATE_HOME/tern-db/prefs.json`, not per connection.

In native mode the program has to know where the visible caret is. Measured with `TERN_TSP_RECORD` and written down as
unit tests: a click sends a zero-width `edit` (only when the caret moved) and then the editor's click action; `↑` `↓`
`home` `end` send an `edit`; `←` `→`, `ctrl+←` `ctrl+→`, `ctrl+home` `ctrl+end`, `pgup` `pgdn` and typing arrive as keys
the program applies itself; undo is an `undo` event; a plain arrow over a selection collapses it and sends an `edit`.
So the program is told the caret by every key listed in the brief. The editor's wrapper has a click action; a click
action that does not follow an `edit` (the caret did not move, so it may have been a double click or a drag) marks the
caret *uncertain*. While it is, Ctrl+Enter runs nothing and says why; an `edit`, an arrow key, typing or undo makes it
known again. An `edit` the program could not apply (keys in flight, stale `len`) also makes it uncertain. The key legend
names the mode and what Ctrl+Enter will run ("run statement at caret", "run selection", "needs a caret: click or arrow").

**What cannot be tracked:** Tern sends nothing for a selection made by a drag, a double or triple click, `shift`+arrows,
`ctrl+a` or `ctrl+shift`+arrows (a drag does not reliably send even a click action). Ctrl+Enter pressed straight after
one of those runs the statement at the last caret the program knew, which may not be the one at the end of the visible
selection. The protocol has no query for the selection, and the docs say Tern draws its own instead of `cursor`/`anchor` until the
text changes. Mitigations: the statement that ran pulses in the editor, and Alt+M's select-to-run
mode has no such gap. Typing and deletes over a hidden selection are not a problem: Tern turns them into an `edit`
carrying the range, never into keys.

**Why not refuse after every mouse gesture:** a click that moves the caret is the normal case and sends an `edit`; refusing
there would make the default mode unusable. Refusing only where the protocol shows doubt costs one extra arrow key.

**Alternatives considered:**
- Keep program-owned selection as the default (round 4) - rejected by Thomas: no mouse caret.
- Detect a hidden selection by turning `mode` on for one frame, or sending `cursor` - rejected: neither tells the program
  what Tern held, and `mode` drops the native state.

**Consequences:** a hidden selection followed by Ctrl+Enter is the one way to run a different statement than the visible
caret's; it is reported in the README. The tracking lives in `App` (`caret_sure`, `after_edit`) and is covered by tests.

## DEC-020 - Several connections in one window: what the next step needs (design only)

**Date:** 2026-12-11
**Status:** Decided (structure now, UI later)

Thomas will probably want a data-source list on the left: connections, their schemas and tables, several connections live
in one window. This round only makes that an addition. In place now:

- `registry::ConnId` (the connection's file-name slug, e.g. `test-rw-1cda0620`) and `registry::Registry`, a list of
  connections with lookup by id and name. `run()` builds a one-connection registry and starts its link from it.
- `app::link::Link`: everything that belongs to one connection and not to the window: the worker's command channel
  (`Link::spawn` is the only place a worker, and with it the ssh tunnel and the login, is started, so a connection costs
  nothing until it is spawned), phase, version, tunnel state, canceller, remote, "allow writes" flag, the editing and
  catalog threads, the table cache and the whole sidebar (catalog, expanded rows, selection, system toggle). `App` holds
  one `link`.
- Consoles are bound to a connection id: their directory (`consoles/<id>/`) and their workspace file
  (`workspace/<id>.json`) are keyed by it, and so are the history and layout files (the same slug).

What the multi-connection step still needs, in order:
1. `App.links: Vec<Link>` (or a map by `ConnId`) and an active link; `self.link` becomes `self.link()`. Sidebar drawing
   loops over links, one section per connection, collapsed until used; `Link::spawn` is called when a connection is first
   expanded or opened (lazy workers and tunnels).
2. Events must say whose they are. `worker::Event`, `meta`, `rowedit` and `export` events get a `ConnId` (a `Tagged`
   wrapper made where each thread is spawned, so the worker code does not change), and `on_event` dispatches to the link
   by id, the way `route_run_event` already dispatches by console.
3. Each console records its connection id (the console file stays plain SQL, so the id lives in the workspace file, or the
   console's directory is the id as now) and the window keeps one `Consoles` per link, or one list filtered by id.
   `run_console` and `cursor_console` become `(ConnId, console id)`.
4. `busy`, `cancelling`, `cur` and the "one statement at a time" rule become per link: today they are global because
   there is one connection. Row editing, the table cache and the "allow writes" session flag are already per link.
5. History and layout open per link (their files are already per connection); the head badge, the legend and the stats
   follow the active console's link.
6. Closing a window stops every link's worker, tunnel and export (the quit path loops over links as it does over
   consoles now).

**Why:** none of this needs a rewrite of the row editing, tabs or console code, which only touch `self.link` fields and the
active console. Extracting `Link` now was a mechanical rename (`self.phase` → `self.link.phase`) that the compiler
checked; doing it with several connections in the code would have been a much larger change.

**Consequences:** `Link::id` and the `Registry` are used by one connection today; tests cover the id and lookup rules.
The brief's "worker per connection" is the `Link::spawn` seam, not yet exercised twice.

## DEC-021 - Opening a table adds a result tab and leaves the editor alone

**Date:** 2026-12-11
**Status:** Decided

Enter or a double click on a table or view in the schema sidebar runs `SELECT * FROM <quoted name> LIMIT 500` into a new
result tab named for the table (`Sets`, `audit.Logs` outside `public`). It does not touch the editor's text or caret, does
not close the unpinned tabs of the last run (it is not a run in the DEC-018 sense: no `begin_run`), and goes to the History
like any statement. The next ordinary run replaces it like any unpinned tab; pin it to keep it. "Insert SELECT at caret"
(a button under the sidebar's name field, and `i` in the sidebar) is the old behaviour minus the run: the statement goes
into the script at the caret. A peek while a statement runs is refused with a notice.

**Why:** the previous behaviour replaced whatever was in the editor, which loses a script someone is writing. A peek is a
look, not part of the script.

**Consequences:** peek tabs accumulate until the next run or until closed; each is its own result with its own cursor
(DEC-015 applies: a peek is the last statement of its own "run" of one, so it keeps its cursor and Load more until another
statement starts).

## DEC-022 - Scratch consoles are plain files, with per-console state swapped in and out of the app

**Date:** 2026-12-11
**Status:** Decided

A connection has any number of consoles. Each is a file `$XDG_DATA_HOME/tern-db/consoles/<id>/<name>.sql` so Tern's file
editor opens it too. Which consoles are open, their order and the active one are kept per connection in
`$XDG_STATE_HOME/tern-db/workspace/<id>.json` (state, not data: it describes a window). Saves are autosaved 0.8 s after the
last edit, on switching and on quit, written atomically (temporary file in the directory, `fsync`, `rename`; new files
`0600`, an existing file keeps its mode). Once a second the open files are `stat`ed; a changed stamp is read and compared
with what we last saw; changed content shows a card with a line diff: **Reload** without local edits, **Load theirs** /
**Keep mine** with them. While a notice waits, autosave does not write over the file, and at quit the unsaved edits are
saved to `<name> (unsaved edits).sql` instead of being lost.

The editor, result tabs (with their pins, cards and exports), run state, caret certainty, completion state and history
position of the active console live in `App`'s own fields, as the live result tab's data already did (DEC-018); the other
consoles' are parked in their `Console` and swapped in by `switch_console`. A statement keeps reporting into the console
that ran it after a switch (`run_console`, `with_console`); exports and row-edit answers carry the console and tab that
asked.

**Why:** it reuses the swapping that tabs already use, so none of the card, table, export and completion code changed, and a
console is by construction independent of the others.

**Alternatives considered:**
- Consoles as rows in a database or one JSON file - rejected: they must open in the file editor and survive tern-db.
- Per-console state read through `self.console().x` everywhere - rejected for the same reason as DEC-018's per-tab state.
- Polling file contents instead of stamps - rejected: a `stat` per file per second is free, a read is not.

**Consequences:** one connection means one running statement, so switching consoles while one runs shows the other console's
own results (no spinner there); the finished statement appears when you switch back. Deleting a console whose statement is
running cancels it. File names are what the person typed, cleaned of path separators, controls and leading dots.

## DEC-023 - A statement that may write asks first on a writable session

**Date:** 2026-12-11
**Status:** Decided

DEC-019 admits that in native mode a selection made by drag, double click or `shift`+arrows leaves the program with a stale
caret, so Ctrl+Enter can run a statement the person is not looking at. On a read-only connection the server refuses writes,
so that is harmless there; on a writable session (`read_only = false`, or unlocked for the session, DEC-014) it could run a
`DELETE`. So on a writable session any run that is not certainly read-only waits on a strip in the dock: verb and first line
of the statement, Enter runs, Esc cancels; Run all asks once with the number of writes and their verbs. This sits in
`start_run`, so Ctrl+Enter, Run all, F5 and History's Run are all covered; sidebar peeks (generated `SELECT`s) and row-card
saves (their own explicit Save, DEC-010) are not. `prefs.json` has `confirm_writes` (default true).

The classifier (`writeguard`) works on the tokenizer's tokens, so words in strings, quoted names and comments do not
count. Read-only is `SELECT`, `TABLE`, `VALUES`, `SHOW`, `EXPLAIN` without `ANALYZE`, and `WITH` whose main statement is
a `SELECT`/`TABLE`/`VALUES` and which contains no `INSERT`/`UPDATE`/`DELETE`/`MERGE`/`INTO`. Everything else, including
what it does not know, is a write; `SELECT … INTO`, `FOR UPDATE`/`SHARE` and any mention of `ANALYZE` in an `EXPLAIN` are
writes too.

**Why:** it closes the one way the native default can run a different statement than the caret's, at the cost of one Enter
per write. It also catches a plain slip.

**Alternatives considered:**
- Ask on every statement - rejected: reads are the common case and would make the guard noise.
- Ask only when the caret is uncertain - rejected: the point is that the uncertainty cannot be detected (DEC-019).
- Parse SQL properly - rejected: a token classifier that errs towards "write" is enough and cannot be wrong dangerously.

**Consequences:** `SELECT some_function()` that writes is called a read (the tokenizer cannot see inside functions), and
`EXPLAIN (ANALYZE false)` asks needlessly. A pending question is dropped when the console changes.

## DEC-024 - Discovery filters a container's environment on the remote host, so no secret is ever transferred

**Date:** 2026-12-11
**Status:** Decided

`tern-db add` looks for PostgreSQL on an ssh host with one read-only script (`discover::discovery_script`). The environment of
a container holds `POSTGRES_PASSWORD`, and the usual way to read it (`inspect`, then filter here) would put the password on
the wire, in ssh's output buffers and in any error message. Instead the script asks the engine for a `--format` Go template
(`ENV_TEMPLATE`) that runs on the host: it splits each entry on `=`, prints only the value of `POSTGRES_DB` and
`POSTGRES_USER`, and a bare `pg;` marker when any key starts with `POSTGRES_` (or is `PGDATA`). The word `PASSWORD` does not
appear in the script, and a unit test asserts that. The parser (`discover::parse`) is a second line of defence: it drops any
line containing `PASSWORD`, case-insensitively, and a fixture with a password in every position proves it cannot show one.
The test that builds the script also pins the exact command string.

The script tries `docker`, and when its `ps` fails (no daemon, no permission) reports the engine's own error as `ERR\t…` and
tries `podman`; with neither it prints `NORT`. Errors reach the form verbatim. `ss -ltnp | grep -i postgres` adds the plain
listeners.

**Why:** the guarantee is structural. Nothing downstream has to remember to hide the password because it never arrives.

**Alternatives considered:**
- Fetch the whole environment and drop the password locally - rejected: the secret has already crossed the network.
- `docker inspect` with a `jq` filter on the host - rejected: `jq` is not installed everywhere; the Go template ships with
  the engine.
- Ask only `ps` (no environment) - rejected: the database and user prefill is the point of discovery.

**Consequences:** the same template must work under Docker and Podman; it was run against Podman 5 and Docker 29. A server
whose user or database comes from `POSTGRES_*_FILE` or an image's own default is prefilled with `postgres`.

## DEC-025 - A container with no published port is a `container` field, resolved at every connect

**Date:** 2026-12-11
**Status:** Decided

Many databases run in a container with no published port (the usual compose setup). The tunnel can still reach them if it
ends at the container's address on its network, but that address changes when the container is recreated, so writing it into
the file would rot. The connection gets an optional `container = "<name>"`. At every connect (and every retry) the worker
asks the ssh host `docker|podman inspect --format '{{…IPAddress…}}' -- name`, drops any cached tunnel and tunnels to
`<ip>:<port>`; without `ssh` it dials the address directly. If the lookup fails the card says "Cannot reach container …"
with the engine's message and waits for a retry. The head row says "via container network".

Validation: the name must look like a container name (alphanumeric start, then letters, digits, `_`, `.`, `-`, at most 128
characters); an explicit `host` other than `localhost` conflicts with it and is refused, naming both fields.

**Why:** the stable fact is the name. Resolving late keeps the file correct across recreates and compose restarts.

**Alternatives considered:**
- Store the IP - rejected: stale after the next `up`.
- `ssh -L` to the container name via the engine's DNS - rejected: the host's resolver does not know container names.
- Require the user to publish a port - rejected: it changes the server's exposure for the sake of the client.

**Consequences:** a rootless Podman's container addresses are not routable from the host, so the container path does not
work there; it works for rootful Docker and Podman. The integration test therefore covers the lookup for real (it returns
the container's `10.89.x` address) and the connection through a stand-in that answers `127.0.0.1`.

## DEC-026 - `connections.toml` is edited with `toml_edit`, validated first, written atomically

**Date:** 2026-12-11
**Status:** Decided

Add, Edit, Duplicate and Delete have to change a file the user also edits by hand and annotates. Parsing it with serde and
writing it back would drop every comment. `connedit` uses `toml_edit`: Add appends a `[[connection]]` block, Edit changes
the keys of the one block in place (an unset field removes its key), Duplicate clones the block (so it sits next to the
original) under a free `… copy` name, Delete removes the block and keeps a file header that was attached to it. The
resulting text is parsed and validated with the same rules as loading before anything is written; a duplicate name or an
invalid field is refused with the field named and the file untouched. The write is a temporary file in the same directory,
then `rename`; a new file is mode 0600, an existing mode is kept.

**Why:** the file stays the user's: comments, blank lines and order survive a round trip through the form.

**Alternatives considered:**
- Rewrite the file from the typed config - rejected: comments lost.
- A second, tool-owned file for added connections - rejected: two places to look, two places to conflict.

**Consequences:** `toml_edit` is a new dependency (pure Rust). Hand-made layouts that `toml_edit` cannot place (inline
arrays of tables) are refused with an error rather than rewritten.

## DEC-027 - One window holds every connection: a link per connection, consoles bound to one

**Date:** 2026-12-11
**Status:** Decided (carries out DEC-020)

`tern-db` opens one window with every configured connection in a sidebar (connection → schema → table/view →
column/index). Each connection is an `app::link::Link`: worker, tunnel, login prompt, catalog and editing threads, "allow
writes" flag, history, divider share, the sidebar section, **and the statement in flight** (`busy_since`, `cancelling`,
`cur`, `run_console`, `cursor_console`). A link is created `Disconnected` for every connection and costs nothing: it has no
worker, no tunnel and no thread until it is started, which happens when its section is expanded, when a console of it is
chosen, when `tern-db open NAME` names it, or when the window state says it was expanded.

`App::link` is the link of the **active console**; the others are in `App::others`. `use_link` swaps them and `with_link`
looks at another one for a moment, exactly as `with_tab` and `with_console` already swap tabs and consoles, so none of the
code that works on "the connection" (running, completion, row editing, export, the write guard, history) changed shape.
`swap_to` (switching consoles) swaps the link with the console, and `with_console` puts back whichever link was current,
not the console's, so a `with_console` inside a `with_link` is safe. Events travel on a channel per link (a new one at
every start, so a stopped worker's late events go nowhere) and `on_event(id, …)` runs them in their own link; a statement's
rows still go to the console that ran it (`Link::run_console`).

Consoles are one list across connections, each with its `ConnId`, labelled `<console> · <connection>` and tinted: the colour
is a slot (`registry::hue`, 24 of them, from the connection's id), the tab id starts with `h<slot>_` and the stylesheet
colours `[data-tab^='h7_']` and the sidebar card `[data-role='h7']`. "New console" (Alt+T) goes to the connection selected in
the sidebar while the sidebar has the keys, else to the active console's. A table peek goes to the active console when it
belongs to the table's connection, else to the console of that connection that had the keys last (a new one when it has none)
and switches to it.

Each connection runs one statement at a time (`busy_since` is per link); a long query on A does not stop B from running.
Disconnect stops the worker (cancelling a running statement first), joins it on a thread of its own, resets the link and
lets go of what its consoles were waiting for; Reconnect is Disconnect then start.

**Alternatives considered:** a `Vec<Link>` with an index and `self.link()` accessors (about 110 edits and borrow problems);
one process per connection (no shared window, no peek routing); parking the whole `App` per connection (the editor and
results already swap per console).

**Consequences:** an event of a non-active link is handled with the active console's fields untouched; the handlers that
touch them go through `route_run_event` and `with_console`. SQL Server will add a `Kind` and a `Driver`; nothing here names
Postgres except the sidebar's schema model (`Catalog`).

## DEC-028 - The window state is one file per user; the per-connection workspaces are only read

**Date:** 2026-12-11
**Status:** Decided (replaces the workspace files of DEC-022)

`$XDG_STATE_HOME/tern-db/window.json` holds the expanded connections, the open consoles across connections in strip order
(`{conn, name}`), the active console, the console each connection had last and the sidebar's share of the width. It holds no
SQL and no secrets and is written atomically at every change of those things and at quit. Connections are named by their
configured name. At start the consoles in it that still exist open; the expanded connections start connecting; nothing else
connects. `tern-db open NAME` additionally expands and starts NAME and makes its last console active; a connection with no
open console gets one from its old `workspace/<id>.json` if there is one (read once, never written), else a fresh `console`.
Console files stay where DEC-022 put them, per connection. A connection removed from the file loses its open consoles (the
files stay); one whose settings changed is disconnected.

## DEC-029 - Add and Manage are shown by the window, not by a second process

**Date:** 2026-12-11
**Status:** Decided

The sidebar header has + and a manage button. They show the `connui` screen in place of the window (`App::conn_ui`), which
needed its nodes to carry the window's message type: `connui::Msg` is wrapped in `app::Msg::Conn`, `connui::Ui` owns its
threads' channel and is driven by `update`, `on_key`, `drain`, `view` and `take_focus`. When it is done the window reads
`connections.toml` again (`reload_registry`): new connections appear without a restart, **Open now** expands and focuses the
connection. `tern-db add`, `connections` and `edit` still run the same screen as the whole program, and with no connection
configured `tern-db` starts it, so the first save opens the window.

## DEC-030 - SQL Server through `tiberius-ng`, one tokio runtime per driver, ring for TLS

**Date:** 2026-12-11
**Status:** Decided

The SQL Server driver (`driver/mssql`) uses `tiberius-ng` 0.13.2 (pinned with `=`), a maintained fork of `tiberius`, with
`default-features = false` and `tds73`, `rustls-no-provider`, `sql-browser-tokio` (and `winauth` on Windows only). The
`Driver` trait is synchronous, so every SQL Server driver owns a current-thread tokio runtime and `block_on`s its calls;
nothing async leaks out. TLS is rustls with the **ring** provider the PostgreSQL driver already uses, installed once as the
process default at the first login.

**Why:** both crates have attention (`cancel_query`), Entra tokens and SSPI. The fork has the `rustls-no-provider` feature,
which avoids a second crypto stack (`aws-lc-rs`, which needs a C toolchain that the mingw cross-build does not have), and
says it is stable with no further releases planned, which suits a pin. Upstream `tiberius` 0.13.0 was not tried.

**Alternatives considered:**
- Upstream `tiberius` - not tried (see above); the fork's API is the same.
- ODBC (`odbc-api`) - rejected: needs the Microsoft driver installed on every machine and cannot be linked into a single binary.
- An async `Driver` trait - rejected: it would turn every PostgreSQL call site async for one engine.
- Kerberos/NTLM on Linux through `sspi-rs` - **not possible**: it requires `hmac =0.13.0-rc.3`, which conflicts with the
  `digest` the Tern SDK pins. `auth = "windows"` is therefore an error on Linux that says so; Kerberos would need the system
  GSSAPI. It works on Windows through SSPI.

**Consequences:** `PRINT` output and row counts are not delivered by the library's `QueryStream` (it drops the info and
done tokens), so `driver/mssql/messages.rs` reads them from the library's `tracing` events, keyed to the source lines
`tds/stream/token.rs` logs from. That is tied to the exact pinned version and fragile by design; `tests/mssql.rs` fails
when it drifts (the proc with `PRINT` and two result sets, and `UPDATE … ; RAISERROR`).

## DEC-031 - A dialect layer; the sidebar and consoles gain a database level

**Date:** 2026-12-11
**Status:** Decided

What differs between engines lives in `Dialect { Postgres, TSql }`: identifier quoting (`"x"` / `[x]` with `]]`), when a
name needs quoting (PostgreSQL: not all lower case; T-SQL: not a plain identifier or a reserved word), the lexer
(`N'…'`, brackets, nested `/* */`, `@variables`, `#temp`), statement splitting (`;`, plus **`GO [n]` on a line of its own**
for T-SQL, which makes a *batch*: `statements` and `batches` are two views of one lexer), the peek statement (`LIMIT` /
`TOP`), the write classifier, and whether the read-only guard is client-side. `Catalog` gains `dialect`, `database` and the
list of databases; the sidebar is databases → schemas → relations → columns/indexes for SQL Server. A console is bound to
`(connection, database)`; `USE` is tracked from the statement and the next request carries the database, which the driver
switches with `USE` (on Azure SQL Database, error 40508, it logs in to that database instead).

**Why:** the shared code (completion, tabs labels, the splitter, history, export) assumed PostgreSQL quoting and
`;`-terminated statements; a `match` on the engine in each of them would have scattered the rule.

**Alternatives considered:**
- A trait object per engine for all of this - rejected: the cases are small pure functions on text.
- Treating `GO` as a client command outside the lexer - rejected: it must not fire inside strings, comments or brackets.

**Consequences:** `quote_ident`/`qualified` moved from `catalog` to `dialect`; T-SQL names compare case-insensitively
(the default collation); completion inserts brackets only when needed; a peek runs against the fully qualified
`[db].[schema].[table]` so it means the same whatever database the session is in.

## DEC-032 - Read-only on SQL Server is a classifier plus a rollback wrapper, and says it is a guard

**Date:** 2026-12-11
**Status:** Decided

PostgreSQL enforces read-only on the server; SQL Server cannot. With `read_only = true` (the default) two layers apply:
(a) the worker classifies every statement before sending it and **refuses writes and anything it does not recognise**
(`writeguard::classify_tsql`: a conservative word scan outside strings, comments and brackets, plus a list of statements that
start a read), including `EXEC` of anything, `SELECT … INTO`, `NEXT VALUE FOR` and transaction control; **Allow writes this
session** lifts it as on PostgreSQL. (b) What passes runs as `SET XACT_ABORT ON; BEGIN TRAN; <sql>\n;\nROLLBACK TRAN; SET
XACT_ABORT OFF;`, on the first line so error line numbers stay those of the person's text; after an error or a cancel a
cleanup rolls back anything open. In read-write mode the write-confirm strip uses the same classifier.

**Why:** (a) alone fails open on a statement the classifier mis-reads; (b) alone does nothing about side effects. Together a
mistake in one is caught by the other.

**What (b) cannot undo** (and the README says so): identity/sequence increments, non-transactional statements (they fail
rather than run), and side effects outside the database - mail, linked servers, `xp_*`, anything a procedure does. A
refused statement's card says "a guard, not a boundary" and advises a read-only login. The test connection reports
whether the login can write (`HAS_PERMS_BY_NAME`/sysadmin) so that a "read-only account" can be checked.

**Alternatives considered:**
- Only the classifier - rejected (fails open). Only the wrapper - rejected (side effects run).
- `ApplicationIntent=ReadOnly` - rejected: it routes to a replica and enforces nothing.
- An allow-list of statements for `EXEC` (`sp_help…`) - rejected: a procedure's body is not knowable from its name.

**Consequences:** a read-only session cannot `EXEC sp_who`; the person unlocks the session or uses a read-write connection.
`tests/mssql.rs` bypasses the classifier by calling the driver with `read_only = true` to show the rollback.

## DEC-033 - Result metadata comes from `sp_describe_first_result_set`

**Date:** 2026-12-11
**Status:** Decided

The library gives column names and wire types, not the source table, column ids or declared type names that row editing and
the grid headers need (`nvarchar(50)`, `decimal(10,2)`). For a single `SELECT` the driver first calls
`sys.sp_describe_first_result_set @browse_information_mode = 1` and builds the shape from it: a single source table with a
primary key makes the result editable, exactly as `pg_class`/`attnum` do on PostgreSQL. Statements that cannot be
described (`EXEC`, anything that is not a plain `SELECT`, a describe that errors) simply have no source and are read-only
grids. Values are mapped from the library's `ColumnData` to the shared `Value` with the date arithmetic done by hand
(no date crate): `datetime`, `smalldatetime`, `datetime2`, `datetimeoffset`, `date`, `time` print as the server prints them.

**Why:** one extra metadata round trip is cheaper and more exact than parsing the SQL for its table.

**Consequences:** the describe call's own messages (row counts) are discarded so they do not appear in the Messages tab; a
`SELECT` over a view or a join has no source.

## DEC-034 - Cancel sends an attention, and the connection is then logged in again

**Date:** 2026-12-11
**Status:** Decided

`cancel` wakes the running call, the response stream is dropped and `Client::cancel_query` sends a TDS attention. With
`tiberius-ng` 0.13.2 against SQL Server 2022 the library then fails with `Protocol error: Never got a DONE token
acknowledging the Attention signal` (measured with `WAITFOR DELAY '00:00:30'`: the statement stops at once, but the
connection is unusable and the session id changes). So the driver treats a failed acknowledgement as a lost connection: it
closes it, logs in again, returns `Cancelled` (or, for a stop at the display cap, finishes normally) and the next statement
runs on the fresh session. A cancel that arrives while nothing runs does nothing. `tests/mssql.rs` records the session id
before and after.

**Why:** the alternative, waiting for an acknowledgement that the library cannot read, hangs; the person asked to stop.

**Alternatives considered:** killing the session from a second connection (`KILL spid`) - rejected: needs a permission
the login may not have and leaves the same broken stream.

**Consequences:** session state (`SET` options, temporary tables, an open transaction) is lost after a cancel; the README
says so. If a later `tiberius-ng` reads the acknowledgement, the same code keeps the connection (the reconnect only
happens when the attention fails) and the test still passes. An export has a connection of its own that is dropped after
it, so it never reuses a cancelled one.

## DEC-035 - Windows: `dirs` paths, no file modes, `ssh.exe`, a job object, Credential Manager

**Date:** 2026-12-11
**Status:** Decided

On Windows the configuration is `%APPDATA%\tern-db\connections.toml` and state and data are `%LOCALAPPDATA%\tern-db`
(`dirs`); the `XDG_*` variables still win when set, because the tests and the headless harness use them. `paths::home()`
is `$HOME` on Unix and the profile folder on Windows and replaces the direct `HOME` reads. Unix file modes (0600 files, 0700
directories, the 0644-stays-0644 rule) exist only under `cfg(unix)`; on Windows the user profile's ACL is what keeps other
users out, and the README says so. The atomic write (`paths::replace_file`) is shared by the connections file and the
consoles. Tunnels run `ssh.exe` and are put in a **job object with `KILL_ON_JOB_CLOSE`**, which does for any exit what
`PR_SET_PDEATHSIG` does on Linux (`Drop` still kills it on a normal exit). `exec` for "Open now" becomes a child process
that the parent waits for and exits with its code. Passwords go to Windows Credential Manager through the `keyring`
crate's platform store; pgpass is `%APPDATA%\postgresql\pgpass.conf`. `token_command` runs through `cmd /S /C` with the line
passed unescaped (`raw_arg`), and `az.cmd` is the default Azure CLI. Discovery of PostgreSQL "on this machine" needs a POSIX
shell and says it is unavailable on Windows. The plugin finds `tern-db.exe` (`PATH`, then `%CARGO_HOME%\bin` /
`%USERPROFILE%\.cargo\bin`, then `target\release`) and writes the tab's command line for PowerShell (`& 'path' args`).

**Why:** Windows has its own homes for config and local state and its own process model; following them keeps the program
where an installer, backup or roaming profile expects it. TSP over ConPTY needs nothing from the program: the SDK reads both
framings (OSC 877 on Windows).

**Alternatives considered:** `%APPDATA%` for state too - rejected: it roams, and history and consoles must not. Setting NTFS
ACLs by hand - rejected: the profile folder already restricts them, and a hand-written ACL is easy to get wrong.

**Consequences:** the Windows tab command assumes PowerShell (Tern's shell there); `cmd.exe` would need another quoting.

## DEC-036 - Row editing on SQL Server: a `rowversion`, else a value hash; what is not compared is named

**Date:** 2026-12-11
**Status:** Decided

A write changes a row only if it is still the one that was read. `RowCheck` says how: **`Xmin`** (PostgreSQL),
**`Rowversion(col)`** when the table has a `rowversion`/`timestamp` column (`WHERE key AND [rv] = @old`, the version read
back as hex), and otherwise **`Values { unchecked }`**: a token computed on the server, `SHA2_256` of `FOR XML RAW` over
every comparable column, so NULLs compare as NULLs and no value is formatted on the client. Columns that cannot be compared
(`text`, `ntext`, `image`, `xml`, `geography`, `geometry`, `sql_variant`, `hierarchyid`) are listed in `unchecked` and the
card says "Not checked for conflicts: …". Updates and inserts use `OUTPUT inserted.*` and typed parameters; a table with a
trigger (error 334) does the write and then reads the row by key. Identity, computed and `rowversion` columns are read-only.
Delete is guarded by the same token.

**Why:** comparing the grid's text values on the client mis-handles floating point, collation and time zones; the server's
own comparison of the whole row does not. Saying what is not compared keeps the claim honest.

**Alternatives considered:** `WHERE col = old` for each column - rejected (NULL handling, types); locking the row -
rejected (a card can sit open for minutes).

**Consequences:** a change to an unchecked column alone is not noticed; the integration test shows it. A wide table makes a
long hash expression.

## DEC-037 - No "Load more" on SQL Server

**Date:** 2026-12-11
**Status:** Decided

A batch's result sets arrive one after another on a single stream, and the stream cannot be paused on one to read the next.
A PostgreSQL cursor can wait for "Load more" while later statements wait. So on SQL Server the worker asks the driver for
pages of the whole display cap (2,000 rows): each result set is read to the cap at once, there is no paused cursor and no
"Load more", and a set that reaches the cap is cut there along with any sets after it (the stats strip says "capped · export
for all"). `Event::Page` clears the busy flag only for a paused cursor, so a multi-set batch stays busy until `Finished`.
Export is unaffected: it runs again on its own connection and writes every row.

**Why:** a paused cursor on set 1 would hide set 2 and the Messages tab until the person pressed something.

**Alternatives considered:** a server-side cursor per `SELECT` - rejected: it cannot represent a batch. Buffering the whole
stream - rejected: unbounded memory.

**Consequences:** the README says so. The 500-row first page of PostgreSQL is unchanged.

## DEC-038 - Discovery for SQL Server: `az` read-only, and SQL Browser

**Date:** 2026-12-11
**Status:** Decided

The add form's discovery button on a SQL Server connection runs two searches. (1) If `az` (`az.cmd` on Windows) is installed
and `az account show` succeeds, it lists the Azure SQL servers and their databases (`az sql server list`, `az sql db list`,
no other `az` command is ever run) and prefills `host`, `database` and `auth = "entra"`. (2) For a host reached directly it
sends one UDP datagram to 1434 and reads the SQL Browser answer (every instance with its version and port), prefilling
`instance`. A source that gives nothing leaves a note ("az is not installed", "az is not logged in", "no answer from SQL
Browser…"). Nothing is saved until the person saves the form. **Test connection** shows the version, the login, the
databases it can open and whether it can write.

**Why:** the people who need the form most are the ones who do not know the server's exact name or instance.

**Alternatives considered:** the Azure REST API directly - rejected: needs its own token handling for a convenience; scanning
the network for port 1433 - rejected: noisy and not read-only in spirit.

**Consequences:** an instance found through SQL Browser keeps the port at 1433 and is resolved again at connect time
(SQL Browser is asked at every connect); SQL Browser is not asked through an ssh tunnel, which cannot carry UDP.

## DEC-039 - The Windows build is a cross-build in a container, checked under wine

**Date:** 2026-12-11
**Status:** Decided

The host has no Windows target and no sudo, so `x86_64-pc-windows-gnu` is built in a `rust:1-bookworm` container with
`gcc-mingw-w64-x86-64` and `rustup target add x86_64-pc-windows-gnu`, with the cargo home and target directory on volumes.
`cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` run for both the Linux and the Windows target. The
.exe's `--help` and `list --json` (with a temporary config of a PostgreSQL and a SQL Server connection) and the unit-test
binary run under wine inside `xvfb-run` with a throwaway prefix. The `windows-gnu` target (not `-msvc`) is used because the
MSVC target needs the Windows SDK; it links no C++ runtime beyond what mingw ships.

**Why:** it proves the Windows-only code compiles, lints and runs the pure parts (config, paths, the Windows shell for
`token_command`, the tunnel's spawn and exit report) without a Windows machine.

**What it does not prove:** SSPI, Credential Manager, the job object actually killing `ssh.exe`, PowerShell quoting in the
plugin, and TSP through a real ConPTY. Those are unverified until run on Windows.

**Alternatives considered:** `cargo-xwin` / `x86_64-pc-windows-msvc` - rejected: needs the Windows SDK downloaded; GitHub
Actions on Windows - rejected: not available to this repository.

## DEC-040 - Starting the window connects nothing

**Date:** 2026-12-11
**Status:** Decided (changes the start-up part of DEC-028)

Restoring `window.json` used to start a worker for every expanded connection, so opening the window logged in to every
server it had been left open on, and prompted for each password. Now the saved window only *describes* connections: a link
that was expanded comes back `was_open`, not started, drawn as a disconnected row with a quiet "was open · click to connect"
and its Connect button, and its consoles come back from their files with "not connected" on the strip and the banner.
Expanding or clicking the row, the Connect button, or running a statement in one of its consoles starts it: the keyring or
the password prompt as usual. A statement run that way is **held** (`Link::run_on_connect`, with the console that asked)
and starts when the login is done; it is dropped when the login fails or the connection is closed, and a message says so.
What was open *inside* the connection is saved too (`window.json` `tree`: the sidebar row ids by connection name) and comes
back when the catalog arrives, including the catalogs of databases that were open (SQL Server), which are read then.
`tern-db open NAME` still starts NAME. `prefs.json` `reconnect_on_launch` (default `false`) restores the old behaviour.

**Why:** a window left open for days should not wake up with a dozen server sessions and password prompts; the databases a
person uses today are the ones they click.

**Alternatives considered:** connecting only the active console's connection - rejected: still a login nobody asked for;
running the statement immediately on a not-yet-connected link and failing - rejected: that is what "run again when it is
connected" did.

**Consequences:** `window.json` keeps `expanded` and `tree` for connections that were never connected in this run, so
closing the window does not forget them. A restored link has no `Phase::Ready`, so completion on its consoles has no
catalog until it connects.

## DEC-041 - The catalog thread lets its server session go when it is idle

**Date:** 2026-12-11
**Status:** Decided

Each connection holds a session for statements (the worker) and, for the sidebar and completion, a second one on the
catalog thread (`meta.rs`) so the schema loads while a cursor is paused. The thread now holds its driver only while it has
work: after a load or refresh it waits `meta::IDLE` (30 s) for another command with `recv_timeout`, then drops the driver;
the next refresh or database expansion connects again, and a failure then is reported as any other catalog error is. The
ssh tunnel belongs to the worker and stays up while the connection is open; the catalogs already read stay in memory, so
completion and the sidebar are unaffected. The row-editing thread already connected only when used.

**Why:** a connection that is open but idle now costs the server one session, not two, which matters on servers where
sessions are licensed or limited, and on Azure SQL.

**Observed** (throwaway servers, the window, the login's sessions counted from the server): 0 after start-up with two
connections expanded; 2 right after connecting a connection; 1 after 35 s idle; 2 again right after a refresh. Integration
tests (`tests/sessions.rs`, with a 2 s idle time) check the same on PostgreSQL and SQL Server.

**Alternatives considered:** closing right after each load - rejected: a click on the refresh button or a database would
pay a login every time; a longer idle time - rejected: the point is to be gone when the person is not looking.

**Consequences:** the first refresh after an idle period includes a login (and the Entra token command on Azure, which
caches its token).

## DEC-042 - A PostgreSQL connection shows every database, one session per database

**Date:** 2026-12-11
**Status:** Decided

A PostgreSQL connection now lists every database on its server in the sidebar, as DataGrip does with "All databases":
databases → schemas → tables and views → columns and indexes, the shape SQL Server has had since DEC-031. The catalog reports
`current_database()` and `SELECT datname FROM pg_database WHERE NOT datistemplate AND datallowconn AND
has_database_privilege(oid, 'CONNECT')` (the session's own database always included; the privilege is asked by OID because by name it raises an error for a database dropped mid-query). A console is bound to a database,
as on SQL Server, and a table opened from the sidebar runs in a console bound to its database.

PostgreSQL cannot change database on an open session, so each database a thread works in gets **a session of its own, opened
the first time it is asked for and kept** (`driver::Sessions`, one per thread, keyed by database name): the worker for a
console's statements, the catalog thread for the catalogs it reads (each idle session closes after `meta::IDLE`, DEC-041), and
the editing thread for describing and writing rows (an OID is per database). Every login after the first is
`Remote::in_database`: the first login's password, held in memory, is reused; there is no prompt and no new keyring or
`~/.pgpass` lookup. A cancel reaches the session that is running the statement (the UI holds one handle that the worker points
at the session of each statement). `read_only` applies to every session, since each login sets
`default_transaction_read_only` and each statement is a READ ONLY transaction. SQL Server is unchanged: one session, `USE`.

**Why:** the real use is one server with one database per app, logged in as one role. Today that takes one connection entry
per database, each with its own sidebar, console files and keyring entry. Keeping the sessions (rather than moving one) means
a `SET`, a temporary table, a `SET ROLE` or a session-level advisory lock in one database is still there after a visit to
another.

**Alternatives considered:**
- *Log in again when the console's database changes, as Azure SQL Database does (`mssql::use_database` on error 40508):*
  rejected. It ends the session silently, so session state (`SET`, temporary tables, locks, anything a statement left open)
  vanishes without a word when someone clicks a table in another database. Azure has no choice; PostgreSQL does.
- *One connection entry per database (what has to be done today):* rejected for the reasons above; it stays possible and is
  unchanged.
- *Three-part names (`db.schema.table`) so one session can address every database:* not possible. PostgreSQL accepts
  `db.schema.table` only when `db` is the database the session is in; there are no cross-database queries. The statement the
  sidebar generates therefore stays `schema.table`, and the console's database decides what it means.
- *A password lookup (keyring or `~/.pgpass`) per database:* rejected. The role and password are the connection's; a second
  lookup could only disagree with the login that already worked, or prompt.

**Consequences:** a connection can hold one statement session per database it has run in, plus a catalog session per database
it is reading, so a server with a low `max_connections` sees more sessions than before (they cost nothing until a console
uses the database). Only a role that can `CONNECT` to a database can open it; one the server refuses at login shows that
error for the statement or catalog that asked. When the connection is lost, the first login is remade as before and the other
databases' sessions are reopened by the next statement in them; a session of another database that breaks on its own is
dropped alone. The editing thread's `Describe` now carries the database, and the table cache is keyed by database and OID
(an OID such as the first user table's is the same number in many databases); SQL Server's `Describe` also moves its one
session to the database first, which it did not before.

## DEC-043 - Azure SQL Database lists its databases from `master`, and the keyring asks the bus daemon

**Date:** 2026-12-14
**Status:** Decided

Two bugs from a work machine (Azure SQL Database from a WSL pane).

**1. The database list.** The catalog listed `sys.databases WHERE state = 0 AND HAS_DBACCESS(name) = 1 AND …`; the connection
test listed `WHERE HAS_DBACCESS(name) = 1 AND database_id > 4`. On Azure SQL Database, asked from `master`, `HAS_DBACCESS` of
any other database is **NULL**, not 1 or 0, so every user database was filtered out and `master` went with the system
databases: a server admin connected to `master` saw no databases, and Test connection said the same. Both statements now come
from one function, `mssql::databases_sql`. On `SERVERPROPERTY('EngineEdition') = 5` a NULL access keeps the row, and the
catalog's `state = 0` is not required (a paused serverless database need not report it; expanding one resumes it). Elsewhere
the statements mean what they did. The comment that said Azure "shows only the one it is connected to" was wrong for `master`
and is replaced; the README says the whole list comes from a connection to `master`, and a connection to a user database sees
only itself and `master`.

**Why keep the row:** NULL is "unknown", not "no". A login that cannot enter the database gets the login error when it is
expanded (the existing path), which says more than a missing row.

**Alternatives considered:**
- *Ask `HAS_DBACCESS` per database from inside it:* rejected, it needs a login to each database just to build the list.
- *Test `EngineEdition` in Rust and keep two statements:* rejected; one statement that decides on the server needs no extra
  round trip, and the property is a constant per query.
- *Verify `state` on a paused database before dropping the filter:* the throwaway SQL Server container cannot show it (it is
  EngineEdition 3). Dropping the requirement on Azure only costs showing a database that is in a state nobody can enter,
  which fails with its login error when expanded.

**2. The keyring.** `keyring_unavailable()` only checked that a D-Bus session bus exists. WSLg always provides one, with
nothing serving `org.freedesktop.secrets`, so the prompt offered "Remember in keyring", the store failed, the only trace was a
notice, and the next connect asked again. It now also asks **the bus daemon** (not the Secret Service, so no unlock prompt)
`NameHasOwner` and `ListActivatableNames` for `org.freedesktop.secrets`, through `zbus`, which `keyring`'s Secret Service store
already depends on (the same lock entry and features; no second D-Bus stack, no `dbus-send`). Owned or activatable: the
keyring may work. Neither, or a bus that does not connect or answer within five seconds: unavailable, "there is no Secret
Service on the D-Bus session bus". The answer is cached as before. A store that fails anyway also puts its reason in the
connection's sidebar card until it disconnects, not only in the notice.

**Not done:** the handoff suggested a plugin setting to prefer the Windows `tern-db.exe` under WSL. The repository decision log's DEC-011 (WSL tabs) records that no
Windows program's output reaches Tern from a WSL pane, so the Linux binary stays.

## DEC-044 - Which databases and schemas show is chosen per connection and stored in `connections.toml`

**Date:** 2026-12-14
**Status:** Decided

A server can hold dozens of databases the person never uses. Right-click menus on the sidebar choose what shows, as DataGrip does:
a connection's **Choose databases…**, a database's **Choose schemas…** and **Hide this database**, a schema's **Hide this schema**
(a database that is listed only because a console works in it offers **Show this database**). The choice is stored in the
connection's block: `databases = ["CRM", "Accounting"]` (absent: every database but the engine's own) and a
`[connection.schemas]` table, `CRM = ["dbo"]` (a database without an entry: every schema but the engine's own). It is written with
`toml_edit` (`connedit::set_visibility`), so comments and order survive, and a choice equal to the default is not written at all, so
a database created later still shows up. A mistake in the file is refused with the field named (`databases`, `schemas`).

**Only what is chosen is read.** The catalog thread no longer reads a catalog at start: it lists the server's databases
(`Driver::list_databases`, one cheap query that also says which one the session is in and which are the engine's own) and the
window then reads the catalog of the connection's own database and of each shown database that is open. A catalog is read with a
`Scope` (`Driver::load_catalog`), and the SQL of all three catalog queries is restricted to the schemas named, so a hidden schema is
not queried either. A checklist of schemas comes from `Driver::list_schemas`, which reads names only. Hiding drops the catalog from
memory, so completion offers only what is shown; a changed choice of schemas reads that database again. `Catalog::databases` is gone:
the list is not a property of one database's catalog.

**A console in a hidden database keeps working.** The database stays on the list, greyed and marked "hidden", while a console is
bound to it; it does not open and nothing of it is read.

**Alternatives considered:**
- *Hide in the window state file:* rejected; the choice belongs with the connection, is shared by every window and survives a
  moved state directory.
- *Read everything and filter the view:* rejected; the point is that a hidden database is never queried, which on a server with
  hundreds of databases is also the speed.

**Consequences:** the "System" toggle still shows the engine's own databases and schemas where nothing was chosen; a chosen list names
them explicitly. The checklist's "Show system databases" switch appears only for engines that have such databases (SQL Server).
PostgreSQL has no system databases (templates are never listed). Rows of a list of more than 200 items are virtual in Tern and do not
carry their own right-click menu: the connection menu is not affected, and the keyboard offers no equivalent yet.

## DEC-045 - The connection form asks for what is required first and folds the rest

**Date:** 2026-12-14
**Status:** Decided

The form shows the server type, then the fields a connection of that type needs, marked `*`: PostgreSQL name, where, host,
database and user; SQL Server name, where, host, login method and, for a SQL login, user (Entra and Windows need no user; the database
is optional because a connection to `master` lists every database). Read-only stays in view beside them because it is the choice
that matters. Everything with a default is under **More options** (alt+m): port (empty is the engine's own and the field says so),
container and TLS for PostgreSQL; database, instance, a Windows user, the token command, encryption and certificate trust for SQL
Server. The fold shows what is inside it in one line and opens by itself when a problem is in it, or when an edited connection is not
at its defaults. Save and Test validate the whole form at once and say what is missing next to each field and in one line at the top
(`Can't continue: Name, Database and User are required.`); a mistake the configuration's rules find is put on its field. The page is one
column, so it fits a popup. Hand-written layout work is in `connui.rs` (`form_content`).

## DEC-046 - Add, Edit and Manage are an overlay over the window

**Date:** 2026-12-14
**Status:** Decided

The sidebar's + and manage buttons and the connection menu's **Edit connection…** open the form (or the list) as a modal `overlay`
in the surface's `layer`, over the window (DEC-029 had it replace the window). Escape or Cancel closes it. A save, a copy or a delete
is read back at once, so the sidebar changes behind the overlay; whether the connection settings or only what shows changed decides
if its login is dropped (a changed choice of databases never ends a session). The overlay and the screen of `tern-db add` are the same
code (`connui::Ui::embedded` and `::popup`); node ids start at `layer.conn` instead of `main`.

## DEC-047 - The palette's add and manage open in a floated pane; any window follows `connections.toml`

**Date:** 2026-12-14
**Status:** Decided

**Add database connection…** and **Manage database connections** split a pane off the focused one and float it over it
(`cx.layout:float`, asking for 60% by 70%, top right, focused, and again once it has focus), type `tern-db add --popup` or
`connections --popup` into it followed by the shell's own "exit afterwards" (`; exit`, `& exit` in cmd; `shell.line` `then_exit`), so the
shell ends with tern-db and Tern closes the pane. Polling the shell for its last command was tried and dropped: headless it never fired. `--popup` (tern-db 0.1.7) takes the Open buttons away and puts Save and Cancel in the dock so scrolling the form does not hide
them; an older tern-db is run without it. Tern clamps a float to a share of the frame: in the headless session the popup came out about
0.7 by 0.66 of the window when focused. With no focused pane to float over, or when Tern refuses, a tab opens as before. The Linux
build inside WSL is started the same way (`--config` as before).

Every window looks at the modified time and length of `connections.toml` once a second and reads it again when someone else changed it,
so a connection saved in a popup, another window or an editor appears without a restart. A file with no connection in it is said once
and ignored; a changed choice of databases is applied to the open connection without a new login.

## DEC-048 - Entra Integrated: the Windows Azure CLI first under WSL, and whose token it is

**Date:** 2026-12-14
**Status:** Decided

Thomas's team signs in to Azure SQL with "Microsoft Entra Integrated". tern-db's `auth = "entra"` already logged in with a token from
`az`, but under WSL tern-db is the Linux build, so `az` there needs an interactive `az login` of its own. The Windows Azure CLI
signs in through the Windows account broker (WAM) and gives tokens silently; text output from a Windows program through WSL interop
is fine (only the Surface Protocol cannot cross it).

Without a `token_command` the sources are, in order: the Windows Azure CLI through `cmd.exe /c az account get-access-token … --query
accessToken -o tsv` (WSL only; run from `/mnt/c` so cmd.exe does not warn about a WSL directory, and the last single-word line of the
output is the token, so any wrapper noise and CRLF are dropped), then the local `az` (`az.cmd` on Windows), then an error that lists
each source and why it failed with the fix (`az login` in PowerShell or WSL; `winget install Microsoft.AzureCLI`). An explicit
`token_command` is the only source when set. One query, not two: the account and expiry are read from the token's own claims,
decoded locally (`upn`, else `unique_name`, `preferred_username`, `email`; `exp`), so no second `az` call and no network. The
account is shown as "Signed in as X via Windows Azure CLI" in the connection's head and in Test connection; the token is never
logged, printed or put in an error (`Login`'s `Debug` leaves it out). The cache is per process, keyed by the command (empty for the
default sources) and refreshed five minutes before `exp` (it was two), and a login the server refuses clears it. The `Tools` struct
(`wsl`, `cmd.exe`, `az`, the Windows directory) lets tests put stub scripts in place of the programs; `TERN_DB_WSL=1|0` overrides
the detection. `default_token_command()` is gone (the form's hint says what the sources are). The form's label is "Microsoft
Entra Integrated (Azure CLI)"; the TOML value stays `entra`.

**Not proven here:** the real WAM token from the Windows `az` through interop; that needs Thomas's laptop.

## DEC-049 - Remembered passwords under WSL: Windows Credential Manager through the Windows tern-db.exe

**Date:** 2026-12-14
**Status:** Decided

WSL has no Secret Service and `~/.pgpass` is PostgreSQL's, so a SQL Server password could not be remembered there. The Linux
tern-db now asks the Windows `tern-db.exe` to keep it: `tern-db secret get|set|delete --user KEY` (service `tern-db`, the same key
as the normal path, so entries are shared with a native Windows tern-db; both read the same `connections.toml` through `/mnt/c`).
`set` reads `{"password":"…"}` from stdin, never argv; `get` prints `{"password":"…"}` on one line (JSON survives CRLF and trailing
spaces); exit codes 0 ok, 3 no entry, 1 error (reason on stderr), 2 a command line the program does not know, which a tern-db
before 0.1.9 gives for `secret` and is told as "update tern-db.exe". The command is on every platform (testable on Linux), does no
TSP or terminal setup and never logs the secret. Interop carries plain text; only the Surface Protocol cannot cross it.

`secrets.rs` picks one store: the Secret Service when the bus has one, else (WSL only, `wsl::detect`, which `entra.rs` shares) the
Windows helper, else none, and the reason names each store tried. Read and remember use the same store; a password the server
refuses is deleted from the store that returned it. The helper is `TERN_DB_WINDOWS_HELPER` (a `/mnt/c` path, set by the plugin), else
`tern-db.exe` on PATH; it runs from `/mnt/c` with a 10 s limit, is only located (never run) to decide whether to offer "Remember
password", is first run on the first get or set, and one that proves unusable (too old, silent, cannot start) is cached as
unavailable for the process. The switch reads "Remember password" and its hint names the store.

**Rejected:** gnome-keyring inside WSL (it must be installed, started and unlocked after every WSL restart); a plaintext password
file (never); a PowerShell `CredRead` script (a slow start for each call, and P/Invoke source in a string).

**Not proven here:** a real Credential Manager round trip from WSL; it needs Thomas's laptop. The tests use a stub helper script
and an in-memory store.

## DEC-050 - SQLite: a third engine, a file with no login, enforced read-only, edits matched by key and a `quote()` token

**Date:** 2026-12-20
**Status:** Decided (issue #1)

`kind = "sqlite"` opens a database file. It is a [`Driver`] like the other two (`driver/sqlite.rs`, `rusqlite` with SQLite built in),
and everything above the seam is the existing code with a `Dialect::Sqlite`: quoting (`"x"`, names compared without ASCII case),
the lexer (`'…'`, `"…"`, `` `…` ``, `[…]`, non-nesting `/* */`, `?` `:n` `@n` `$n` parameters), the write classifier and the
completion/sidebar rules. A connection is a file, so the configuration has `path` (stored in `Connection::database`, which keeps every
struct and test that builds a connection) and `create`; the fields of a server are *refused by name*, as the other kinds refuse each
other's. `path` must be absolute or `~/`: a relative one depends on where the program started. `create` is opt-in and needs
`read_only = false`, so a typo is an error and not an empty database.

**Library.** `rusqlite` with `bundled`: the binary stays one file with nothing installed, as the README promises (one native binary, no runtime). The cost is
a C compiler at build time, which `ring` already needs (the release job installs `musl-gcc` for it). System `libsqlite3` rejected: it
breaks "copy the binary to another machine", and the feature set (`RETURNING`, `pragma_*` table functions, `sqlite3_column_table_name`)
needs a recent SQLite. `column_metadata` and `column_decltype` are what tell a result column's table and declared type.
This does not reverse the history decision above ("SQLite - rejected" for the history files): that was about 1,000 lines of
bookkeeping; this is a database a person asks to open.

**Read-only is the engine's, not a guess.** `PRAGMA query_only` is set before *every* statement from the request, so a read-only connection
cannot write whatever the SQL says, "Allow writes" lifts it per session, and `PRAGMA query_only = OFF` inside a read-only statement lasts
only until the next one. The file is opened read-write regardless (falling back to read-only when the file is not writable), because
opening it read-only would make "Allow writes" impossible. Exports always run with it on. No client-side classifier gates the worker
(`guards_client_side` is false); the classifier is only the "confirm writes" prompt's.

**Identity across handles.** The console, catalog, editing and export threads each hold their own handle on the file. A table is identified
by its `rowid` in `sqlite_schema`, which every handle sees alike (a per-handle counter would not survive the worker's
re-login or the editing thread's own session). `ATTACH`ed databases exist only in the console's handle, so the catalog and the editor
cover `main` only; the sidebar's database is the file's name and its schema is `main`.

**Editing.** The key is the primary key (composite, also `WITHOUT ROWID`), else the smallest unique index of `NOT NULL` columns, else the
row id as a hidden column (attribute number −1, so a result has to ask for it: `SELECT rowid, *`, which the card says). SQLite has no
row version, so a row also matches a token, `quote(c1) || ',' || quote(c2) …` over every column: the same literal text only for the same
type and value, computed by SQLite from the row as it is now and compared with what was read, the equivalent of `xmin` and of SQL Server's
hash (DEC-036) without a hash function. Updates, inserts and deletes are single statements with `RETURNING`, so the row comes back as
stored. `BLOB` columns are read-only in the card. SQLite reports the table *behind* a view's columns, which would make a view look
editable: the statement's own first `FROM` relation is looked up, and a view is the source when it names one.

**Reading.** One page to the display cap (not 500 and "Load more"), because an open SQLite statement holds the read lock that blocks every
other program's writes in the default journal mode; the cursor is let go as soon as the page is read. A statement waits five seconds for a
lock, then fails with `SQLITE_BUSY` and a hint. Cancel is `sqlite3_interrupt` on a handle taken from the driver.

**Not done.** A file chooser: the form takes a path (Tern's surface has none), and the plugin's **Open SQLite file…** asks for one the same
way. Attached databases in the sidebar. Encrypted databases (SQLCipher), loadable extensions, bind parameters in the console.

**Proven here:** the driver, the worker, the editing thread, the catalog thread's calls and the window's connect-to-sidebar path against real
files in `tests/sqlite.rs` and `app.rs`, with no server (so CI runs them). Not proven: a Windows or musl build of the bundled SQLite
(the release job will); a file on a network share, where SQLite's locking is unreliable by its own documentation.
