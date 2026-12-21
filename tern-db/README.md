# tern-db

A database client that runs in a [Tern](https://tern.so) pane and draws itself through the Tern Surface Protocol:
a SQL editor, results in Tern's native table, errors in cards, native light and dark themes. PostgreSQL, SQL Server / Azure SQL and SQLite files, on Linux, macOS and Windows.

It is one package of [tern-tools](../README.md); its Tern plugin is [`plugins/db`](../plugins/db). See
[docs/decision-log.md](docs/decision-log.md) for why it is built the way it is.

## Install

```sh
cargo install --path tern-db            # from the tern-tools checkout: puts tern-db in ~/.cargo/bin
tern plugin link plugins/db             # adds "Open database…" to Tern's palette
```

Without a checkout, paste `github.com/ThomasLewis1028/tern-tools/plugins/db` into Tern's Preferences › Plugins › Install…
and use **Download tern-db** when the plugin offers it: it fetches the newest
[release](https://github.com/ThomasLewis1028/tern-tools/releases) for your OS (Linux x86-64, Windows x86-64, macOS on
Apple silicon), checks its SHA-256 and unpacks it. The release archives (`tern-db-<version>-<target>.tar.gz`, `.zip` on
Windows, with a `SHA256SUMS` file) also work by hand: unpack, put `tern-db` on your `PATH`. Or build it:
`cargo install --git https://github.com/ThomasLewis1028/tern-tools tern-db`. Rust is only needed to build: the result is
one native binary with no runtime, so a built binary can be copied to another machine of the same OS instead.

The plugin looks for the binary on your login shell's `PATH`, then in `~/.cargo/bin`, then in the copy it downloaded,
then in the checkout's `target/release`, so `cargo build --release` is enough while developing. Without the plugin, run
`tern-db` (all connections) or `tern-db open 'connection name'` in any Tern pane.

Everything the program links is Rust (TLS is rustls) except SQLite, whose C source is compiled into the binary: there is no
library to install, and building needs a C compiler (as `ring` already does). The Linux release is a fully static musl build that runs on any
distribution; a `cargo install` build on Linux needs only glibc.

### Without a console: `--tsp-stdio`

`tern-db --tsp-stdio …` (or `TERN_DB_TSP_STDIO=1`) speaks the Tern Surface Protocol over plain standard input and output
instead of a console. It exists for a Windows `tern-db.exe` started from WSL, whose interop hands it pipes: put the WSL
pty in raw mode first (`stty raw -echo; tern-db.exe --tsp-stdio open NAME; stty sane`). Only Tern's `hello` reply counts as
a handshake (no DA1 probe, and a DA1 answer from a console host is ignored); with no reply within five seconds it says so
and exits 2. The window size arrives as TSP resize events. The `db` plugin does not use it: a Windows executable started from WSL cannot get its output to Tern at all, and the plugin runs the Linux build inside WSL instead (DEC-011). The flag stays because it is harmless.

## The window

`tern-db` (or `tern-db open`) opens one window with **every connection from the configuration** in a sidebar, as a data
source list: connection → databases → schemas → tables and views → columns and indexes. Each connection is a card with a status dot
(disconnected, connecting, connected, error), a read-only or read-write badge and the ssh alias or `container` marker.
**Expanding a card connects it** (tunnel, pgpass, keyring, and the password prompt inline in the card); nothing connects
before. The card's buttons are Reconnect and Disconnect. A click selects a connection (a second click folds it), the chevron
folds it.

`tern-db open NAME` opens the same window with NAME expanded, connected and focused, with its last console active. The
palette has **Open database…** (the picker, focuses that connection) and **Open tern-db** (the whole window); both open a new
tab. The **+** and the manage button in the sidebar header show the add and manage screens (below) and, when you are done,
the sidebar lists what you saved, without a restart.

* **Consoles belong to a connection.** The strip shows every open console, labelled `<console> · <connection>` and tinted by
  a colour derived from the connection's name. `alt+t` makes a console for the connection selected in the sidebar while the
  sidebar has the keys, else for the active console's connection. The head shows the active console's connection, server
  version and read-only state; run, completion, row editing, export and the write guard use that connection.
* **A table peek** (Enter, double click) goes to the active console if it belongs to the table's connection, else to the
  console of that connection that had the keys last (a new one if there is none), and switches to it.
* **Busy is per connection.** A running statement on A does not stop B from running (each connection still runs one at a
  time); A's tab and card say it is running.
* **Window state** (expanded connections, what is open inside them, open consoles across connections, the active one, the
  sidebar's width) is one file, `$XDG_STATE_HOME/tern-db/window.json`, restored at the next start (DEC-028).
* **Starting the window connects nothing** (DEC-040). Connections that were expanded come back as disconnected rows that say
  "was open · click to connect"; their consoles come back with their text and say "not connected". Expanding or clicking a
  row (or Connect) connects it and then opens what was open inside it (databases, schemas, tables). Running a statement in
  such a console connects first (keyring, or the password prompt in the sidebar) and then runs it. `tern-db open NAME`
  still connects NAME. To connect every expanded connection at start, as before, put `{"reconnect_on_launch": true}` in
  `$XDG_STATE_HOME/tern-db/prefs.json`.
* **The catalog's server session is short-lived** (DEC-041). Each connection holds one session for statements and the
  schema is read on a second one, which is closed 30 s after the last load or refresh; the next refresh or database
  expansion opens it again. Completion keeps working from the catalogs in memory, and the ssh tunnel stays up while the
  connection is open. An idle connection is therefore one session on the server, and two for a moment while the schema
  is read. On PostgreSQL that is per database: the statement session of each database a console has run in stays open
  (see "Databases, schemas and names"), and each database whose schema is read has its own short-lived catalog session.
* `alt+b` moves the keys between the editor and the sidebar, where ↑↓ walk connections and their schema rows, →/← open and
  close, Enter opens a table or folds a connection.

## Adding connections

You do not have to write TOML. In a Tern pane (or from the **Open database…** picker, whose last rows are *Add
connection…* and *Manage connections…*, and the palette commands *Add database connection…* and *Manage database
connections*):

```sh
tern-db add            # a form: where, discover, fill, test, save
tern-db connections    # the manage view: Edit, Duplicate, Delete, Test, Open
tern-db edit 'name'    # the form, prefilled
```

**The form** (`tern-db add`) has a *Where* select: the `Host` aliases of your `~/.ssh/config` (wildcard patterns
skipped, `Include` followed; only names are read), *This machine (no ssh)*, and *Direct host…* (a free host field).
`alt+w` opens it from the keyboard.

**Discover** (`alt+d`, "Look for PostgreSQL on this host") runs one read-only shell script on the host over ssh (or
here) and lists what it finds: containers of Docker, else Podman (an engine that does not answer, say for lack of
permission, is reported verbatim and the next is tried) whose image is postgres, postgis or timescale, that have a
`POSTGRES_` environment key, or that expose 5432, with their image and published port or "not published"; and
`postgres` processes in `ss -ltnp`. **Secrets never leave the host:** the container's environment is read with a
`--format` template that prints only the values of `POSTGRES_DB` and `POSTGRES_USER` (and `pg;` when a
`POSTGRES_*` key exists); `POSTGRES_PASSWORD` is not named in it, so it cannot be transferred, logged or shown
(DEC-024). Pick a server (↑↓, enter, or a click) and the form fills in: the published port (or `container` and 5432),
the database (`POSTGRES_DB`, else `POSTGRES_USER`, else `postgres`), the user (`POSTGRES_USER`, else `postgres`) and a
name like `inventory (db1)` (the container name without `-postgres-1`/`-db-1` style suffixes, and the alias up to
its first dot). Every field stays editable; `read_only` starts on.

**Containers with no published port.** `container = "wiki-js-db-1"` (a connection field, also usable by hand) makes
tern-db ask the host for the container's address on its network (`docker inspect`, first network's `IPAddress`) at
**every** connect, because the address changes when the container is recreated, and tunnel to `<address>:port`
(`port` is the port inside the container, 5432 by default). With no `ssh` the address is dialled directly. The head
row says "via container network". `container` needs no host (an explicit `host` other than `localhost` is refused),
and its value must look like a container name (letters, digits, `_`, `.`, `-`).

**Test connection** (`alt+t`) does what a real connect does: looks up the container, opens the tunnel, logs in
(pgpass, then the password store, then a password field with "Remember password"), and shows `select version()`,
`current_user`, the database and the list of databases. Save stays possible after a failed test; the card and the
legend say it failed.

**Save** (`ctrl+s`) edits `connections.toml` with `toml_edit`: a new `[[connection]]` block is appended (or the block of
the connection being edited is changed in place), and your comments, blank lines and the order of everything else stay
(DEC-026). A name that is taken is refused. The write is atomic (a temporary file, then a rename) and the result is
validated first. **Open now** then replaces the form with `tern-db open <name>` in the same pane.

The manage view lists the connections with where they are, the database and user, the mode and the last test. `enter`
edits, `d` duplicates (as `name copy`), `x` deletes after a confirmation (its block goes, the rest of the file stays),
`t` tests (with a stored password; one that needs typing is said so), `o` opens in the same pane.

**The form** asks for the required fields first (marked `*`, per server type and login) and folds everything with a default
under **More options** (`alt+m`): port, container, TLS, instance, encryption, token command (DEC-045). **Save** and **Test** name what is
missing next to the fields. In the window the + button, **Manage** and a connection's **Edit connection…** open the form as an overlay
over the window (Escape closes it, DEC-046); from the palette the plugin floats `tern-db add --popup` / `connections --popup` over the
focused pane and closes it when you are done (DEC-047). Every open window notices a change to `connections.toml` made anywhere
and shows it within a second.

The hand-written file below stays the reference for every field. Plain `tern-db add` and `tern-db connections` work
without a valid configuration (the manage view shows what is wrong); `$TERN_DB_SSH_CONFIG` points them at another ssh
configuration than `~/.ssh/config`.

## Connections

`~/.config/tern-db/connections.toml` (`$XDG_CONFIG_HOME/tern-db/connections.toml`, or `--config FILE`). `tern-db add`
writes it for you (see above); to write it by hand copy [connections.example.toml](connections.example.toml).

```toml
[[connection]]
name = "inventory (db1)"
kind = "postgres"
ssh = "db1"          # optional ssh alias from ~/.ssh/config
host = "localhost"   # as seen from the ssh host
port = 5432
database = "inventory"
user = "inventory"
read_only = true     # default true
sslmode = "prefer"   # optional: "disable", "prefer" (default), "require"
container = "wiki-js-db-1"  # optional: look up this container's address on the host at every connect (no published port)
```

Every error names the connection and the field: `connection #1 ("inventory"): field `port` must be 1-65535, got 70000`.

```sh
tern-db list                # a table
tern-db list --json         # an array; each entry also has "config", the file it came from
tern-db                     # the window with every connection, in a Tern pane
tern-db open 'inventory (db1)'  # the same, with that connection expanded and connected
```

### Choosing which databases and schemas show

Right-click a connection for **Choose databases…** (a checklist of every database on the server, listed without reading any
catalog; All, None, and Show system databases on SQL Server), **Refresh**, **Disconnect**/**Connect** and **Edit connection…**.
Right-click a database for **Choose schemas…** and **Hide this database**, a schema for **Hide this schema**. The choice is stored in the
connection's block (DEC-044), and what is not chosen is never read, so completion offers only what shows:

```toml
databases = ["CRM", "Accounting"]   # absent: every database but master, tempdb, model and msdb

[connection.schemas]
CRM = ["dbo"]                       # no entry: every schema but the engine's own
```

A console bound to a hidden database keeps working; the database stays on the list, greyed and marked "hidden", while one is open.
Limits worth knowing:

- Rows of a very long sidebar list (over 200 rows) are virtual in Tern and have no right-click menu of their own.
- **Choose databases…** needs a live connection (the list comes from the server); before that the entry reads "Connect first".
- The form popups opened from the command palette are floating panes. Tern clamps a float to a share of the frame, so the 60% by
  70% the plugin asks for may come out somewhat different (about 70% by 66% was seen); the pane closes itself when tern-db ends.
- When there is no focused pane to float over (or it is itself a float), the popup opens as a new tab instead, and closes the same way.

### Databases, schemas and names

A connection shows **every database on its server**, as DataGrip does with "All databases": the sidebar goes **databases →
schemas → tables and views → columns and indexes**, and expanding a database reads its catalog. On PostgreSQL the list is
`pg_database` without templates, databases that refuse connections and databases the role may not `CONNECT` to; the
connection's own `database` is the one a new console works in and opens expanded. Nothing else is hidden (the "System"
toggle is for schemas). A console is bound to a connection **and a database**; the strip shows `console › quartermaster`,
and the `alt+t` console of a selected database row works in that database. Opening a table from the sidebar goes to a
console bound to the table's database, never the wrong one: PostgreSQL has no three-part names, so the statement stays
`SELECT * FROM schema.table LIMIT 500` and the session decides which database it means.

PostgreSQL cannot change database on an open session: a database is a login of its own. tern-db therefore keeps **one
session per database**, opened the first time a console bound to it runs something, and keeps it.

* **The same password, no prompt.** Logging in to another database reuses the password of the connection's first login,
  held in memory; it is never asked for again and never looked up again in `~/.pgpass` or the keyring, and the connection's
  ssh tunnel is the same one. A login the server refuses for that database is that statement's error.
* **Each database keeps its own session state.** A `SET`, a temporary table, a `SET ROLE` or a session-level advisory
  lock in one database is still there when you come back to it from another; switching consoles never ends them. (Azure
  SQL Database logs in again on a switch and starts fresh, which would silently drop that state; see DEC-042 for why this
  is not done here.)
* **Cancel** stops the statement on the session it is running on. **Read-only** applies to every database's session alike:
  every statement is a `READ ONLY` transaction and each login sets `default_transaction_read_only = on`.
* **Editing and export** use the session of the console's database, because a table's OID means something in one database
  only; completion uses that database's catalog.
* **A lost connection** is handled as before: the connection logs in again (tunnel, password) and the other databases'
  sessions are reopened by the next statement that runs in them. Losing only one database's session drops that session; the
  next statement there logs in to it again.

### Read-only

With `read_only = true` (the default) the session is set `default_transaction_read_only = on` and every statement
runs in a `READ ONLY` transaction, so writes fail on the server (`25006 cannot execute INSERT in a read-only
transaction`). This stops accidents. It is not a security boundary: a statement that starts with
`SET TRANSACTION READ WRITE` can undo it. For real protection connect as a role that only has `SELECT`.

### ssh tunnels

With `ssh = "alias"` tern-db runs `ssh -N -L 127.0.0.1:<free port>:<host>:<port> alias` itself, using your
`~/.ssh/config` (`BatchMode=yes`, `ExitOnForwardFailure=yes`, no ControlMaster), waits up to 10 s for the port to
accept, and connects to it. If ssh fails, the card shows what ssh said. `ssh` is killed when tern-db exits, on
SIGTERM, SIGINT, SIGHUP and a panic, and on Linux also on SIGKILL (the kernel does it, `PR_SET_PDEATHSIG`). If the
tunnel dies while the connection is open the head row says `tunnel down`; the next statement fails and tern-db logs
in again through a new tunnel. Set `TERN_DB_SSH` to use another program than `ssh` (the tests use it).

### Passwords

In this order, first hit wins:

1. `~/.pgpass` (or `$PGPASSFILE`), the file `psql` reads. A line matches on the **configured** host, port, database
   and user - the `host` in `connections.toml`, not the `127.0.0.1:<port>` of a tunnel. `*` matches anything. A file
   readable by group or others is ignored, as libpq does.
2. The password store, entry `tern-db` / `user@host:port/database`. Which store, first that works (DEC-049):
   1. the **Secret Service** (GNOME Keyring, KWallet), Keychain on macOS, Windows Credential Manager on Windows;
   2. **under WSL, Windows Credential Manager through the Windows `tern-db.exe`** (below);
   3. none: the prompt says so and the switch is not shown. On Linux that is a distro with no D-Bus session bus, or one whose
      bus has no Secret Service (WSLg always has the bus): tern-db asks the bus daemon whether `org.freedesktop.secrets` has an
      owner or can be started (never the Secret Service itself, so there is no unlock prompt). The reason names every store
      that was tried.
3. A prompt in the pane. The field is a Tern `secret` input: dots, never the text. Tick "Remember password" to store it once
   it works; the hint says where ("Stored in the Secret Service" or "Stored in Windows Credential Manager"). A refused
   password is asked for again, and **the stored one it came from is deleted** (it is stale). When a password you asked to
   remember cannot be stored anyway, the connection still opens, and its card in the sidebar says why.

**WSL.** WSL has no Secret Service, and PostgreSQL's `~/.pgpass` does not help SQL Server. The Linux tern-db there therefore
asks the **Windows** `tern-db.exe` to keep the password: `tern-db.exe secret get|set|delete --user KEY`, run through WSL
interop from `/mnt/c` with a 10 s limit. `set` reads `{"password":"…"}` from stdin (never argv); `get` prints one JSON line;
exit code 0 is ok, 3 no entry, 2 a tern-db older than 0.1.9 (reported as "update tern-db.exe"), anything else an error with the
reason on stderr. The entry is the same service and key a native Windows tern-db uses, and both read the same
`connections.toml` through `/mnt/c`, so the key matches and the passwords are shared. The helper is found through
`TERN_DB_WINDOWS_HELPER` (a `/mnt/c/…` path, which the Tern db plugin sets), else `tern-db.exe` on PATH. It is looked for when
a password is first needed, never run at start-up, and a helper that turns out unusable (too old, silent) is not asked again in
that session. Only plain text crosses interop; the Surface Protocol still does not (DEC-011), which is why the window itself
runs the Linux build. A real Credential Manager round trip needs a Windows machine; the tests use a stub helper.

The password is never written to a file or a log. The prompt sends it over the pane's own TSP link once;
`TERN_TSP_RECORD` records that link, so do not record a session that prompts.

## SQL Server and Azure SQL

`kind = "mssql"` connects to SQL Server (on-premises, reached directly or over a VPN) and to Azure SQL Database / Managed
Instance. The window, the editor, result tabs, export and row editing work as they do for PostgreSQL; this section is what
differs.

```toml
[[connection]]
name = "lego (work)"
kind = "mssql"
host = "sql01.corp.example"   # or "shop.database.windows.net"
port = 1433                   # default; leave it when `instance` is set
instance = "SQLEXPRESS"       # optional named instance, found through SQL Browser (UDP 1434)
database = "Lego"             # optional: the login's default database when empty
user = "thomas"               # not used by auth = "entra"
auth = "sql"                  # "sql" (default), "windows" or "entra" (Microsoft Entra Integrated)
encrypt = "required"          # "required" (default), "on" (when offered) or "off"; Azure SQL forbids "off"
trust_server_certificate = false   # true skips checking the certificate (a self-signed server)
# token_command = "…"        # optional, auth = "entra" only: a command that prints the token; replaces the sources below
read_only = true              # default true
```

Fields that belong to the other kind are refused with the field named (`sslmode`, `container` on SQL Server; `instance`,
`auth`, `encrypt`, `trust_server_certificate`, `token_command` on PostgreSQL). `instance` cannot be combined with a `port`
other than 1433, with `ssh` or with `container`. `ssh` tunnels work as for PostgreSQL.

### Logging in

| `auth` | What it does | Where it works |
| --- | --- | --- |
| `sql` | `user` and a password: the keyring entry `tern-db` / `user@host:port/database`, else the prompt in the pane. There is no pgpass for SQL Server. | everywhere |
| `windows` | Integrated login as the current Windows user (SSPI). A `DOMAIN\user` in `user` with a password is also accepted. | **Windows only.** On Linux it is an error that says so: the Rust SSPI/Kerberos crate conflicts with the Tern SDK's crypto crates and Kerberos would need the system GSSAPI. |
| `entra` | **Microsoft Entra Integrated (Azure CLI)**: an access token from the Azure CLI you are signed in with, the way SSMS's "Microsoft Entra Integrated" signs in. See below. | everywhere the Azure CLI is installed |

The form offers `entra` as "Microsoft Entra Integrated (Azure CLI)"; the TOML value stays `entra`. A SQL login (`auth = "sql"`,
user and password) remains available on the same server.

#### Where the Entra token comes from

Without a `token_command`, in this order (DEC-048):

1. **Under WSL, the Windows Azure CLI** through interop (`cmd.exe /c az account get-access-token --resource
   https://database.windows.net/ …`). It signs in through the Windows account broker and hands out tokens silently, so a team
   member who is signed in on Windows needs nothing in WSL. (WSL's own `az` would need its own interactive `az login`.) WSL is
   detected through `WSL_DISTRO_NAME` or `/proc/sys/fs/binfmt_misc/WSLInterop`; `TERN_DB_WSL=1|0` overrides it.
2. **The local `az`** (`az` on Linux and macOS, `az.cmd` on Windows).
3. Otherwise an error that lists what was tried and why each failed, and the fix: run **`az login` once** in PowerShell on Windows
   (or in WSL), and `winget install Microsoft.AzureCLI` if the Windows Azure CLI is missing.

A `token_command` on the connection replaces all of these. It runs through `sh -c` (`cmd /S /C` on Windows); when it fails its
stderr is shown verbatim, followed by "Run `az login`".

**Whose login it is** is read from the token's own claims (`upn`, else `unique_name`, `preferred_username`, `email`), locally,
and shown in the connection's head and in Test connection: "Signed in as tlewis2@company.com via Windows Azure CLI". The token
itself is cached in memory until five minutes before its `exp` claim passes (a token without one is fetched again each time),
asked for again by the next login or reconnect, and is never logged, shown or stored.

### Databases and names on SQL Server

The sidebar and the consoles work as described under "Databases, schemas and names" above (system databases and schemas
behind the "System" toggle); here one session serves every database. A console strip shows `console › Lego`. `USE` is
allowed and tracked; on Azure SQL Database, which cannot switch database, tern-db logs in again to the
other one.

**On Azure SQL Database the full database list comes from a connection to `master`** (`database = ""`, the login's default
database, is `master` for a server admin). `master` lists the logical server's databases; a connection to a user database
sees only that database and `master`, because Azure's `sys.databases` shows no more there. Azure also answers `HAS_DBACCESS`
with NULL for every other database, so tern-db keeps a database whose access is unknown instead of hiding it, and does not
require a paused serverless database to report `state = 0`. A login that cannot enter one gets its login error when the
database is expanded, and expanding a paused one resumes it (the first login can take about a minute). **Test connection**
lists the same databases (DEC-043). Names are written with brackets only when needed (`[Order Details]`, `[Select]`); opening a table from the
sidebar runs `SELECT TOP 500 * FROM [db].[schema].[table]`. Statements are split on `;` and on **`GO` lines** (`GO` alone
on its line, optionally `GO 5`, outside strings, comments and brackets). Ctrl+Enter runs the statement under the caret
(or the batch it is in), a selection runs as one batch per `GO`, Run all runs batch by batch.

### Results, messages and errors

A batch that returns several result sets gets **one result tab per set** (`1.1 · EXEC Report`, `1.2 · …`). `PRINT`,
`RAISERROR` below severity 11 and row counts go to a **Messages** tab, with the time each arrived (UTC). An error card
shows `Msg 208 · Level 16 · State 1 · dbo.Proc · Line 3` and the line is marked in the editor (a line inside a procedure is
not in the editor, so it is only named).

There is **no "Load more" on SQL Server**: a batch's result sets arrive one after the other on one stream, so a set cannot
be paused to read the next. Each set is read up to the 2,000-row display cap, and a set that reaches it is cut there (and so
are the sets after it). Export reads everything: it runs the statement again on a connection of its own and writes CSV as
the rows arrive.

### Read-only, and what it cannot undo

SQL Server has no read-only transaction, so `read_only = true` is two layers, both in tern-db:

1. **The classifier.** Every statement is read before it is sent. Writes are refused, and so is anything unknown:
   `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `TRUNCATE`, `CREATE`/`ALTER`/`DROP`, `EXEC`/`EXECUTE` of anything, `GRANT`/`REVOKE`/
   `DENY`, `SELECT … INTO`, `NEXT VALUE FOR`, `OPENROWSET`/`OPENQUERY`, `BACKUP`/`RESTORE`/`DBCC`, `SET IMPLICIT_TRANSACTIONS`
   and transaction control (`BEGIN TRAN`, `COMMIT`, `ROLLBACK`, `SAVE TRAN`). Reads, `DECLARE`, `SET`, `USE` and `PRINT`
   pass. The card says which verb it stopped and offers **Allow writes this session**.
2. **The rollback wrapper.** What the classifier lets through runs as `SET XACT_ABORT ON; BEGIN TRAN; …; ROLLBACK TRAN`, so a
   write that slipped past it is undone on the server.

The wrapper cannot undo: identity and sequence increments, anything that is not transactional (`CREATE DATABASE`,
`BACKUP`, `DBCC` and similar fail inside a transaction), and **side effects a procedure has outside the database** (mail,
linked servers, `xp_*`). It is a guard against accidents, not a boundary. **For real protection log in as a read-only
user.** The test connection shows whether the login can write.

### Cancel

Cancel sends a TDS attention to the server. The SQL Server library tern-db uses does not read the server's acknowledgement
reliably (`Never got a DONE token acknowledging the Attention signal`), so after a cancel **the connection is closed and
opened again**; the statement is stopped, the next one runs, and session state (`SET` options, temporary tables) starts
fresh. See DEC-034.

### Editing rows

Rows are edited as on PostgreSQL, through the same card. The key is the primary key or a non-null unique key. A concurrent
change is noticed with a **`rowversion` column** when the table has one (`WHERE key AND [rv] = @old`), else by comparing
every comparable column of the original row NULL-safely through a SHA-256 of the row; `text`, `ntext`, `image`, `xml`,
`geography`, `geometry`, `sql_variant` and `hierarchyid` cannot be compared, and the card says
"Not checked for conflicts: …". Identity, computed and `rowversion` columns are read-only. Writes use `OUTPUT inserted.*`
(or a follow-up read on a table with triggers).

### Adding a SQL Server connection

`tern-db add` has a **Server type** select. **Look for Azure SQL and SQL Server instances** lists Azure SQL servers and
databases when `az` is installed and logged in (`az account show`, `az sql server list`, `az sql db list`: read-only), and
the instances the host announces on UDP 1434 (SQL Browser; not through an ssh tunnel). Picking one fills the form.
**Test connection** logs in and shows the version, the login, the databases it can open and **Can write: yes / no**
(sysadmin, or `INSERT`/`UPDATE`/`DELETE`/`CREATE TABLE`/`ALTER` on the current database).

## SQLite

`kind = "sqlite"` opens a SQLite database **file** on this machine. There is no server, login, password, tunnel or TLS, so
none of those fields apply and each is refused with its name. The window, the editor, result tabs, export and row editing work
as they do for the other engines; this section is what differs.

```toml
[[connection]]
name = "app data"
kind = "sqlite"
path = "~/Library/Application Support/App/data.db"   # absolute, or starting with ~/
read_only = true                                      # default true
# create = true                                       # make the file when it is missing; needs read_only = false
```

`path` must be absolute (or start with `~/`): a relative one would depend on where the program happened to start. A missing
file is an error, so a typo cannot make an empty database; `create = true` (the form's **Create the file if it is missing**,
which turns Read-only off) makes one. A file that is not a database is refused when it is opened.

**Open one file without a connection:** `tern-db open-file PATH` (the plugin's **Open SQLite file…**) opens it alone, read-only
unless `--write`, and saves nothing. **Add** it from the form (**Server type: SQLite**) to keep it.

- **Read-only is enforced by SQLite.** Before every statement tern-db sets `PRAGMA query_only`, from the connection's
  read-only state, so writes fail with `SQLITE_READONLY` ("attempt to write a readonly database") whatever the statement says;
  *Allow writes this session* lifts it. A statement that turns the pragma off does not carry over: the next one sets it again.
  Exports always run read-only. Confirming writes (above) classifies statements the same way as for the others: `SELECT`,
  `VALUES`, `EXPLAIN`, a `WITH` that ends in a `SELECT`, and the reporting pragmas (`table_info`, `user_version`…) are reads;
  `PRAGMA user_version = 3`, `ATTACH`, `VACUUM`, `BEGIN` and `COMMIT` are not.
- **One database, one schema.** The sidebar shows the file's name, with the schema `main`: tables, views, columns and
  indexes (SQLite's own `sqlite_*` tables behind **System**). `ATTACH DATABASE` works in the console's session; the sidebar
  and the row editor use handles of their own and do not see attached files. A table is `main.name`, so there is no
  schema to qualify.
- **Types are what the file holds.** A column can hold any type, so a cell shows its stored value: whole numbers are exact
  to 64 bits, `BLOB`s are `\x…`, and `NULL` is `NULL`. The declared type only styles it: `BOOLEAN` shows `true`/`false` for 0 and
  1, `DATE`/`DATETIME`/`TIMESTAMP` are times, `JSON` is JSON, `INT…` and the like are numbers.
- **Cancel** interrupts the statement (`sqlite3_interrupt`); the connection stays usable. A statement waits up to five seconds
  for another program's lock and then fails with `SQLITE_BUSY` ("database is locked"), with a hint.
- **No "Load more".** A result is read to the display cap (2,000 rows) in one go, so the open statement does not hold the
  file's read lock, which in the default journal mode blocks other programs' writes, while you read.
- **Statements run one at a time** (`;` ends one, as in the console), and a bind parameter (`?`, `:name`) is refused.

### Editing rows in SQLite

A result is editable when it is one table's columns and tern-db can tell which row is which. The key is, in order: the primary
key (every column of a composite one, in key order; also on `WITHOUT ROWID` tables), the smallest unique index whose columns are
all `NOT NULL`, or the **row id**. A table that has only the row id does not show it in `SELECT *`, so the card says so: select it
(`SELECT rowid, * FROM t`). `INTEGER PRIMARY KEY` is the row id, and a new row takes the next number when the field is left empty.
A column called `rowid` moves the row id to `oid` (then `_rowid_`).

A view is never editable, even though SQLite reports the table behind its columns: tern-db looks at the statement's `FROM`.

SQLite has no row version, so a row is matched by its key **and** by a token: `quote()` of every column, i.e. the row must still
hold the values it held when the card read it. Someone else's change (another program, another window) is a conflict and nothing
is written, as for the other engines. `BLOB` columns are read-only in the card. Values are bound as parameters: whole numbers,
floats and flags typed, the rest as text for the column's affinity to settle; the history keeps the statement with its `?n`
placeholders and never a value (DEC-050).

## On Windows

tern-db builds and runs on Windows (x86_64) inside Tern's ConPTY, which Tern speaks TSP through (OSC 877 on the way in).

```powershell
winget install Rustlang.Rustup          # or https://rustup.rs
cargo install --path tern-db            # from the tern-tools checkout: tern-db.exe in %USERPROFILE%\.cargo\bin
tern plugin link plugins/db             # "Open database…" in the palette
```

- **The plugin** looks for `tern-db.exe` on `PATH`, then in `%CARGO_HOME%\bin` or `%USERPROFILE%\.cargo\bin`, then in the
  checkout's `target\release`, and starts it in a new tab through PowerShell (Tern's shell on Windows).
- **Files.** `connections.toml` is in `%APPDATA%\tern-db`; history, layout, the window state and consoles are in
  `%LOCALAPPDATA%\tern-db`. `XDG_CONFIG_HOME`, `XDG_STATE_HOME` and `XDG_DATA_HOME` still win when set (the tests use them).
  Files are not given restricted modes: the user profile's ACL is what keeps other users out.
- **Passwords** are stored in Windows Credential Manager (the `keyring` crate), service `tern-db`; the WSL build of tern-db keeps its passwords there too, through this exe's `secret` command. For PostgreSQL the
  password file is `%APPDATA%\postgresql\pgpass.conf` or `%PGPASSFILE%`.
- **ssh tunnels** run `ssh.exe` (Windows' OpenSSH; set `TERN_DB_SSH` for another). The tunnel is in a job object that
  kills it when tern-db ends, however it ends. "Look for PostgreSQL on this machine" needs a POSIX shell and is not
  available; use an ssh host or type the server in.
- **SQL Server login** can be `windows` (SSPI as the current user, no password) as well as `sql` and `entra`.
  `token_command` and discovery call `az.cmd`.
- **Cross-building from Linux** (what the .exe was verified with): see "Development".

## Using it

The Query tab has the schema on the left and, on the right, the editor over its results; the History tab lists
what you ran. Before anything has run the editor takes the whole area, like a console; the first run splits it from
the results (see "The divider").

| Key | Does |
| --- | --- |
| `ctrl+enter` (or `F5`) | Run the **statement at the caret** (native editing, the default) or the **selection** (select-to-run mode); the legend says which |
| `alt+a` (or `ctrl+shift+enter`) | Run all statements, in order; stops at the first error |
| `alt+m` | Switch between native editing (mouse) and select-to-run; remembered for you, not per connection |
| `shift+arrows`, `home`/`end`, `pgup`/`pgdn`, `ctrl+arrows`, `ctrl+a` | Select-to-run mode only: select; `ctrl+c` / `ctrl+x` copy / cut through OSC 52 |
| `alt+t` / `f2` / `alt+shift+w` / `alt+o` | New console / rename it / close it (the file stays) / open a console from disk |
| `i` (schema sidebar) | Insert `SELECT * FROM … LIMIT 500;` for the selected table at the editor's caret |
| `alt+]` / `alt+[` | Next / previous result tab |
| `alt+p` / `alt+w` | Pin / close the active result tab |
| `esc` | Clear the selection, else dismiss completion, else cancel a running statement or export, else close a card |
| `ctrl+l` | Load more rows from the same cursor |
| `alt+e` | Export the result to CSV |
| `alt+b` | Move the keys between the editor and the schema sidebar |
| `alt+r` / `alt+y` | Refresh the schema / show system schemas |
| `alt+g` | Move the keys to the results table (↑↓ choose a row, `enter` goes into its card) |
| `alt+n` / `alt+d` | New row / delete the selected row |
| `ctrl+s` | Save the row in the card |
| `alt+h` | History tab (↑↓ select, `enter` run, `i` insert) |
| `ctrl+z` | Undo |
| `ctrl+q` | Quit (cancels a running statement and an export first) |

### Result tabs

A run makes one tab for each statement it ran, in order, above the grid: `1 · Users` (the table a `SELECT` reads),
`4 · INSERT Users` (other statements; the verb alone when there is no table). The strip shows once there is more
than one tab or any is pinned. Beside it the active statement's SQL (the full text is its tooltip) and the **Pin** and
**close** buttons. Each tab keeps its own stats, grid, Load more state, export card and edit card, and row editing
works on the active tab's result under the same rules. A new run closes the previous run's tabs except the pinned
ones. A statement that fails makes an error tab (red label) and the run stops there; the tabs before it stay. The tab
that is active follows the run until you pick one. History records each statement on its own.

Load more: only the last statement of a run keeps a cursor (DEC-015). The earlier ones are read to the 2,000-row
display cap, so their tabs show the cap note. If a later run closes the cursor of a pinned tab, the tab says so and
offers no Load more.

### The divider

A Tern `split` separates the editor from the results; drag its handle. The share is remembered per connection in
`$XDG_STATE_HOME/tern-db/layout/<connection>-<hash>.json` (`{"split": 0.45}`), clamped to 12%…88% (default 45%). The path is the history file's stem, so a connection
keeps its own layout.

### Statement under the caret

`ctrl+enter` runs the statement the caret is in. Statements are split on `;` outside string literals (`'…'`,
`E'…\'…'`), quoted identifiers (`"…"`), dollar quotes (`$$…$$`, `$tag$…$tag$`), line comments and nested block
comments. A caret on a blank line or in a comment between statements runs the one above it. The span that ran
pulses for a second. A caret right after a `;` still belongs to that statement. Postgres accepts one statement per
run, so "Run all" sends them one at a time and stops at the first that fails; History records each one.

### Selecting

The SQL editor uses Tern's own editing by default: click to place the caret (fix a typo mid-word), drag or `shift`+arrows
to select for copy and paste. `ctrl+enter` runs the **statement at the caret**. The program only learns the caret
from what Tern reports, so it tracks it and **refuses to run when it cannot be sure** where the visible caret is
(DEC-019). What each way of moving the caret reports (measured with `TERN_TSP_RECORD`, and checked by unit tests):

| Caret moved by | The program learns it from |
| --- | --- |
| a click | an `edit` event with `from == to` (only when the caret moved), then the editor's click action |
| typing | the key (it is the program that inserts it) |
| `←` `→` | the key |
| `↑` `↓` `home` `end` | an `edit` event (Tern knows the soft-wrapped lines) |
| `ctrl+←` `ctrl+→` `ctrl+home` `ctrl+end` | the key |
| `pgup` `pgdn` | the key |
| undo (`ctrl+z`) | an `undo` event |
| a plain arrow over a selection | an `edit` event with the collapsed caret |

A click that did not move the caret (no `edit` before its click action) may have been a drag or a double click, so
the caret is marked unknown: `ctrl+enter` runs nothing and says why, and the legend reads "needs a caret". An arrow key,
a click that moves the caret, or typing makes it known again.

**What native editing cannot report, and no workaround exists:** a selection made by dragging, by double or triple
click, by `shift`+arrows, `ctrl+a` or `ctrl+shift`+arrows. Tern draws that selection instead of the program's caret
and sends no event for it; a drag sends not even its click action reliably. If you press `ctrl+enter` right after such a
selection the program runs the statement at the caret it last knew, which can differ from the end of the selection you
see. The statement that ran pulses in the editor, so a wrong one shows; `alt+m` switches to select-to-run, where the
program owns the selection and this cannot happen.

**Select-to-run mode** (`alt+m`) gives the field a `mode` label (the small "Sql" chip), which turns Tern's native editing
off: the program draws the selection from `anchor` and `cursor`, moved by `shift` with the arrows, `home`, `end`, `pgup`
and `pgdn` (`ctrl` for words or the ends of the text), `ctrl+a`. `ctrl+enter` then runs **exactly the selection**, split
into statements, one result tab each; with no selection it runs the statement at the caret. The price is the mouse: a
click only focuses the editor, and a drag highlights text (Tern draws it) that the program cannot see. Programs cannot
read the clipboard (`guide/terminal`); `ctrl+c`/`ctrl+x` write it through OSC 52, which a terminal may ignore.

### Confirming writes

On a writable session (`read_only = false`, or unlocked with "Allow writes this session") a statement that may write
is held back until you say yes: a red strip above the key legend shows the verb and the first line of the statement;
`enter` runs it, `esc` cancels. Run all asks once, with how many of the statements may write and their verbs. Reads
(`SELECT`, `TABLE`, `VALUES`, `SHOW`, `EXPLAIN` without `ANALYZE`, and `WITH … SELECT` with no data-modifying CTE)
run without asking. The classifier works on tokens, so `DELETE` in a string, a quoted name or a comment is not a
write, and it is conservative: anything it does not recognise, `EXPLAIN ANALYZE`, `SELECT … INTO` and `FOR UPDATE`
count as writes. It cannot see inside functions, so `SELECT some_function()` is called a read. Row-card saves are not
asked about (the card has its own Save). Why it exists: DEC-023. Turn it off with `{"confirm_writes": false}` in
`$XDG_STATE_HOME/tern-db/prefs.json`.

### Opening a table

Enter or a double click on a table or view in the schema sidebar runs `SELECT * FROM … LIMIT 500` into a **new result
tab named for the table** (`Sets`). It adds a tab: the editor's text and caret, and the tabs of the last run, stay as they
are; the next ordinary run replaces the peek like any unpinned tab. The tab lands in the active console's results and
the query goes to the History. "Insert SELECT at caret" (the button under the name field, or `i`) puts the statement
in the script instead.

### Consoles

A connection has any number of SQL consoles, shown as tabs above the editor (in the window, the consoles of every connection share one strip). Each is a plain file:
`$XDG_DATA_HOME/tern-db/consoles/<connection>-<hash>/<name>.sql` (default `~/.local/share/...`), so Tern's file editor can
open it too. The first launch of a connection opens one, `console`.

* **Saving.** Autosave runs 0.8 s after you stop typing, when you switch consoles and when you quit. Each save writes a
  temporary file in the same directory, flushes it and renames it over the target, so nobody sees half a file; new
  files are `0600`.
* **Changed on disk.** Once a second the open files are looked at. When one changed behind your back a card shows the
  difference (a line diff). With no unsaved edits you are offered **Reload**; with edits it is a conflict: **Load theirs**
  or **Keep mine** (which overwrites the file). While it waits nothing is written over the file; if you quit with the
  conflict open your edits go to `<name> (unsaved edits).sql`. A deleted file offers **Save it again**.
* **Actions.** New (`alt+t`), Rename (`f2`; the file is renamed), Close (`alt+shift+w`; the file stays, the last console
  cannot be closed), Delete (asks first; removes the file) and Open… (`alt+o`; a picker of the files on disk that are not
  open). Which consoles are open, and their order, are remembered in
  the window state file (see "The window").
* **Results are per console.** Each console keeps its own result tabs, pins, edit card, history position, caret and
  completion state; switching swaps the editor and the results below it together. A statement still running when you
  switch reports into the console that ran it (there is one connection, so one statement runs at a time).

### Schema sidebar

Databases (expanding one reads its schemas; see "Databases, schemas and names"), then schemas, then tables, views and materialized views, then each one's columns (type, `not null`, default, `PK`) and
indexes. Click folds and unfolds; double-click or Enter on a table or view opens it in a new result tab (see "Opening a table"); on a column
it inserts the name. The field under the list holds the selected object's
fully quoted name, with a copy button. `pg_catalog` and `information_schema` are hidden until you press System.
The catalog is read on a connection of its own (so it works while a cursor is open; on PostgreSQL one per database) and again after any
`CREATE`, `ALTER`, `DROP` or `COMMENT` succeeds. Names that need quotes (`"Sets"`, `"SetNum"`) are inserted quoted.
It is a `list`, not Tern's `tree`: the tree reports only chevron toggles, so a double-click never reaches the
program (DEC-009).

### Completion

Typing in a position that wants a table (after `FROM`, `JOIN`, `INTO`, `UPDATE`, `TABLE`, or a comma in a `FROM`
list) offers tables and views; after `alias.` or `table.` it offers that table's columns; in `SELECT`, `WHERE`,
`GROUP BY`, `ORDER BY` and `ON` it offers the columns of the statement's table when `FROM` names exactly one.
Matching is case-insensitive and ignores a leading `"`, so `sets`, `Sets` and `"se` all offer `"Sets"`. Accepting
replaces the typed word with the correctly quoted name; a schema is added only when it is not on the search path.
The list floats at the caret: ↑/↓ choose, `tab` or `enter` accept, `esc` dismisses, a column shows its type. `→` takes
a suggestion that only continues what you typed (the ghost). Nothing is offered inside strings and comments, or
when the context isn't clear.

### History

Every statement you run is appended to `$XDG_STATE_HOME/tern-db/history/<connection>-<hash>.jsonl` (default
`~/.local/state/tern-db/history/`): the SQL, when, how long, how many rows, and whether it failed. The newest 1,000 are
kept. The files are mode 0600 in a 0700 directory but they are **plaintext**, and they hold your SQL. tern-db
masks the password in `CREATE|ALTER ROLE|USER … PASSWORD '…'` and never stores bound values (phase 3's updates are
recorded with their `$n` placeholders). Delete the file to forget. "Insert into editor" appends the statement;
"Run" runs it without touching the editor.

### CSV export

`alt+e` (or "Export CSV…" above the table) asks for a path, defaulting to
`~/Downloads/<connection>-<UTC timestamp>.csv`, then runs `COPY (<statement>) TO STDOUT WITH (FORMAT csv, HEADER)`
on a connection of its own in a `READ ONLY` transaction, so the file holds **every** row, not the 2,000 on screen,
and can never write. Only `SELECT`, `WITH`, `VALUES` and `TABLE` can be exported. The file is created `0600` and
an existing one is never overwritten; cancelling (`esc`) removes the partial file. A card shows rows, size and time
while it runs, then the result.

### Editing rows

Select a row (click, or `alt+g` then ↑↓) and a card opens beside the table with one field per column. A result is
editable when the statement is **one `SELECT` from one base table**: no `JOIN` or comma-joined `FROM`, `GROUP BY`,
`HAVING`, `DISTINCT`, window function, `UNION`/`INTERSECT`/`EXCEPT`, CTE or subquery in `FROM` (found with the same
tokenizer that splits statements, so keywords in strings, comments and parentheses don't count); every result column
must be a column of that table; the table needs a primary key or a `NOT NULL` unique key; and every key column must be in
the result. Otherwise the row still opens, read-only, with the one-line reason (`joins aren't editable`, `loose has no
primary key or non-null unique key`, `views aren't editable`, `key column id isn't in the result`, …). Only loaded
rows can be selected: past the 2,000-row cap, narrow the query with `WHERE`.

Opening the card reads the row again (`SELECT … FROM t WHERE <key>`), so you edit what the database has now. If it
differs from the grid, the card shows the fresh values, says which columns changed, and updates the grid row.

| Column type | Field |
| --- | --- |
| `bool` | a false / true switch |
| enum | a menu of the labels (from `pg_enum`) |
| `smallint`, `integer`, `bigint`, `numeric`, `real`, `double precision` | a text field checked for a number in range |
| `date` | a date field with a calendar |
| `time`, `timestamp`, `timestamptz` | a text field checked for the shape (`2026-12-10 13:45:00+02`) |
| `json`, `jsonb` | a JSON editor; must parse |
| arrays | the array literal (`{1,2,NULL}`), brace-checked |
| `uuid` | a text field checked for 32 hex digits |
| everything else | text; the server checks it |

Each nullable column has a NULL switch, so NULL and the empty string stay different. Primary-key, generated and
`GENERATED ALWAYS AS IDENTITY` columns are read-only. A changed field says `edited` and has an amber ring; an invalid one
shows why. **Save** (`ctrl+s`) writes the row, **Revert** (or `esc`) puts it back. `tab` moves between fields.

**New row** (`alt+n`) opens an empty card. A field you don't touch is left to its `DEFAULT` (its default expression
shows as a hint); touching a field, or its NULL switch, sends it. **Delete** (`alt+d`) asks first, in the dock.

Each save is its own transaction (auto-commit) and looks like

```sql
UPDATE "public"."Sets" AS t SET "Name" = $1::text::text, "Year" = $2::text::integer
WHERE t."SetNum" = $3::text::text AND t.xmin = $4::text::xid RETURNING …
```

Every value is bound as text and cast to the column's type, so custom types, enums and arrays need no per-type code;
a NULL binds as SQL NULL. The row is matched by key **and** `xmin`: if anybody changed it since you opened the card,
zero rows match, nothing is written, and the card says "Changed by someone else since you opened it" with **Reload row**
(keeps your edits and shows what the database has now beside them) and **Discard**. Delete works the same way.
Success patches the grid row from `RETURNING`. History records the statement with its `$n` placeholders, never the
values.

On a read-only connection the card is locked and offers **Allow writes this session**. It asks first, naming the
connection and the database; yes lifts the READ ONLY transaction for this tern-db session only (head badge:
`read-write (session)`), nothing is written to `connections.toml`, and the next session is read-only again. Editing
uses a connection of its own (DEC-006): a session can hold four connections.

### The display cap

The table shows at most 2,000 rows (DEC-007): the SDK re-sends a table's rows on every render, so a table that
only grows costs more per keystroke. At the cap the cursor is closed and the stats say "capped · export for all".

### Everything else

The first 500 rows arrive by streaming from an open cursor (an extended-protocol portal in a transaction); Load more
continues that portal, so it never re-runs the statement. The stats strip shows rows, the time spent fetching and
the command tag. The tag is worked out from the statement and the row count: the driver gets only a count.

Errors show SQLSTATE, message, detail, hint and where, a `LINE n:` excerpt with a caret under the position, and the
position underlined in the editor.

Cells: `NULL` is muted and distinct from the empty string; numbers right-aligned with tabular figures; timestamps
ISO 8601 (`timestamptz` in UTC with `Z`); `json`/`jsonb` compact; `bytea` as `\x…` cut after 24 bytes; arrays as
`{1,NULL,3}`. A cell is cut at 400 characters in the table.

Limits: one statement per run (Postgres refuses several in a prepared statement), no `$1` parameters, and no
certificate verification: `prefer` and `require` encrypt but, like libpq, do not check the server's identity.
On a read-write connection a statement whose portal is still open (more than 500 rows) keeps its transaction open
until the rest is loaded or the next statement runs. A session uses up to four connections (statements, schema, rows being edited, and one per running export; DEC-006).

## Development

```sh
cargo build --release
cargo test                                   # unit tests and the SQLite tests (real files in the temp folder); no server needed
```

The integration tests need a PostgreSQL and are ignored by default:

```sh
podman run -d --rm --name tdb-pg -e POSTGRES_PASSWORD=secret -e POSTGRES_USER=test -e POSTGRES_DB=test \
    -p 127.0.0.1::5432 docker.io/library/postgres:17
TERN_DB_TEST_PORT=$(podman port tdb-pg 5432/tcp | cut -d: -f2) TERN_DB_TEST_PASSWORD=secret \
    TERN_DB_TEST_USER=test TERN_DB_TEST_DB=test cargo test --test postgres --test rowedit --test databases -- --ignored
podman rm -f tdb-pg
```

SQL Server, against a throwaway `mcr.microsoft.com/mssql/server:2022-latest` (the password only in the environment):

```sh
PW="$(head -c 18 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 14)Aa1!"
podman run -d --rm --name tdb-mssql -e ACCEPT_EULA=Y -e "MSSQL_SA_PASSWORD=$PW" -p 127.0.0.1::1433 \
    mcr.microsoft.com/mssql/server:2022-latest
TERN_DB_MSSQL_PORT=$(podman port tdb-mssql 1433/tcp | cut -d: -f2) TERN_DB_MSSQL_PASSWORD="$PW" \
    cargo test --test mssql -- --ignored
podman rm -f tdb-mssql
```

The Windows build is a cross-build in a container (the host has no Windows target), and the .exe can be smoke-tested with
wine:

```sh
cat > Containerfile.w64 <<'END'
FROM docker.io/library/rust:1-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends gcc-mingw-w64-x86-64 g++-mingw-w64-x86-64 \
    && rm -rf /var/lib/apt/lists/*
RUN rustup target add x86_64-pc-windows-gnu && rustup component add clippy rustfmt
END
podman build -t tdb-w64 -f Containerfile.w64 . && rm Containerfile.w64
mkdir -p /tmp/w64-target
podman run --rm -v .:/src -w /src -e CARGO_TARGET_DIR=/target -v /tmp/w64-target:/target tdb-w64 \
    cargo build --release --target x86_64-pc-windows-gnu     # /tmp/w64-target/x86_64-pc-windows-gnu/release/tern-db.exe
podman run --rm -v .:/src -w /src -e CARGO_TARGET_DIR=/target -v /tmp/w64-target:/target tdb-w64 \
    cargo clippy --all-targets --target x86_64-pc-windows-gnu -- -D warnings
xvfb-run -a wine /tmp/w64-target/x86_64-pc-windows-gnu/release/tern-db.exe --config 'Z:\tmp\cfg.toml' list --json
```

The unit tests run under wine the same way (`cargo test --lib --no-run --target x86_64-pc-windows-gnu`, then the test
binary). The tests that need a shell, ssh stand-ins or Unix file modes are `#[cfg(unix)]`.

Discovery and the container lookup have integration tests too (`tests/connections.rs`, see its header): a throwaway `sshd -f` on 127.0.0.1 with its own host and client keys and a `TERN_DB_SSH` wrapper that passes `-F` for a config of its own, in front of rootless podman containers (one published, one on a user network). Rootless podman's container addresses are not reachable from the host, so the connection test of an unpublished container uses a `docker` stand-in on the throwaway host that answers `127.0.0.1` for that one name and a second container that listens there; the address lookup itself is tested for real (it returns the container's 10.89.x address).

One more test (`tls_is_negotiated…`) needs a server started with `ssl=on`; point `TERN_DB_TEST_TLS_PORT` at it. A throwaway one:

```sh
podman run -d --rm --name tdb-pg-tls -e POSTGRES_PASSWORD=secret -e POSTGRES_USER=test -e POSTGRES_DB=test \
    -p 127.0.0.1::5432 docker.io/library/postgres:17 bash -c "openssl req -new -x509 -days 1 -nodes \
    -out /var/lib/postgresql/server.crt -keyout /var/lib/postgresql/server.key -subj '/CN=localhost' \
    && chmod 600 /var/lib/postgresql/server.key && chown postgres:postgres /var/lib/postgresql/server.* \
    && exec docker-entrypoint.sh postgres -c ssl=on -c ssl_cert_file=/var/lib/postgresql/server.crt \
    -c ssl_key_file=/var/lib/postgresql/server.key"
```

Clippy and rustfmt are not installed on the dev machine (Fedora ships only `rustc` and `cargo`); run them in the
`rust` image: `podman run --rm -v .:/src:Z -w /src docker.io/library/rust:1-bookworm sh -c 'rustup component add clippy
rustfmt && cargo fmt && cargo clippy --all-targets -- -D warnings'` (mount a cargo registry and a `CARGO_TARGET_DIR`
to make it fast). `rustfmt.toml` sets tabs, as the SDK uses.

To look at the UI without a window, run a headless Tern (`tern serve --control SOCK`) with its own `TERN_CONFIG_DIR`,
`TERN_DAEMON_SOCKET` and `XDG_STATE_HOME`, then `tern ctl run "tern-db open …"` and `tern ctl shot NAME`. Give tern-db its own
`XDG_STATE_HOME` and `XDG_DATA_HOME` too: its history, layout, preferences and consoles are files there. Note that the
harness delivers Ctrl chords with the `meta` modifier; tern-db accepts either.

### Layout

| Path | What |
| --- | --- |
| `src/config.rs` | `connections.toml`: parsing and validation |
| `src/secrets.rs` | `~/.pgpass` matching, choosing the password store |
| `src/keystore.rs` | the password stores (Secret Service / Keychain / Credential Manager, and the Windows helper for WSL) and `tern-db secret` |
| `src/wsl.rs` | WSL detection and the Windows `tern-db.exe` |
| `src/tunnel.rs` | the ssh tunnel |
| `src/driver/` | the `Driver` seam, the PostgreSQL driver, the SQL Server one (`mssql/`: login, catalog, messages, row editing, types) and the SQLite one (`sqlite.rs`) |
| `src/dialect.rs`, `src/discover_mssql.rs` | quoting, reserved words and per-engine rules; Azure SQL and SQL Browser discovery |
| `src/value.rs` | typed cell values: decoding the binary protocol and drawing them |
| `src/worker.rs` | the thread that owns the tunnel, the login and the statements; the display cap |
| `src/meta.rs`, `src/catalog.rs`, `src/sidebar.rs` | the schema: the catalog thread, its types and quoting, the sidebar rows |
| `src/sqlsplit.rs` | the SQL lexer, the statement splitter, and the statements inside a selection |
| `src/tabs.rs`, `src/layout.rs` | the result tabs (labels, replace/pin) and the remembered divider |
| `src/consoles.rs`, `src/linediff.rs` | console files (names, atomic save, change detection, workspace) and the line diff of the changed-on-disk card |
| `src/registry.rs`, `src/app/link.rs` | connection ids, colour slots and the registry; one connection's runtime in the app (worker, login, statement in flight, history, sidebar section) (DEC-020, DEC-027) |
| `src/app/sidebar_ui.rs`, `src/window.rs` | the sidebar of all connections, its keys, Connect/Disconnect, the add and manage screens inside the window; the window state file (DEC-027..029) |
| `src/sshconfig.rs`, `src/discover.rs` | the ssh `Host` aliases; the discovery script, its parser, name derivation and the container address lookup |
| `src/connedit.rs`, `src/probe.rs` | editing `connections.toml` with `toml_edit`; the connection test |
| `src/connui.rs` | the `add`, `edit` and `connections` screens |
| `src/writeguard.rs` | the read-only classifier behind the write confirmation |
| `src/paths.rs`, `src/prefs.rs` | where state and data live and the connection slug; the per-user preferences |
| `src/app/consoles.rs` | the console strip, switching, saving and the changed-on-disk card |
| `src/completion.rs` | completion candidates and quoting |
| `src/history.rs`, `src/export.rs` | history files; CSV export |
| `src/edit.rs`, `src/rowedit.rs`, `src/driver/postgres/edit.rs` | row editing: the rules, field checks and form; the editing connection; the `UPDATE`/`INSERT`/`DELETE` SQL |
| `src/app/rows.rs`, `src/app/card.rs` | the row card: state and keys; its view |
| `src/app.rs`, `src/app/view.rs`, `src/textbuf.rs` | the TSP screen (state, view) and the text model behind its fields |
| `../plugins/db/` | the Luau window plugin (`db`) |
| `tests/postgres.rs`, `tests/rowedit.rs`, `tests/databases.rs`, `tests/sessions.rs` | integration tests (`databases.rs`: every database of a server, one session each) |

`tern-sdk` is pinned by git revision in `Cargo.toml` (`ee7f1fd`).
