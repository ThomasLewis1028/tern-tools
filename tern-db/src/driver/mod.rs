//! The database driver seam: what the app needs from an engine.
//!
//! PostgreSQL, SQL Server and SQLite are the engines; each is an implementation of [`Driver`]. A statement runs through
//! [`Driver::execute`], which keeps the statement's cursor open between pages: the driver hands each page to a
//! [`Sink`] and the sink says whether to fetch the next one, so "Load more" continues the same portal (or the same
//! TDS stream) instead of re-running the query. A SQL Server batch can produce several result sets: the sink is
//! told of each in turn.
//!
//! A connection reaches every database of its server, and the engines differ in how. A SQL Server connection
//! changes database with `USE` (or, on Azure SQL Database, logs in again). A PostgreSQL connection cannot: a
//! database is a login of its own, so [`Sessions`] keeps one open session per database, each with its own
//! transaction and session state, and logs in to another with the first login's password (DEC-042). A SQLite
//! connection is a file: it has one session, whatever database is asked for.

pub mod mssql;
pub mod postgres;
pub mod sqlite;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::catalog::{Catalog, DatabaseList, SchemaName, Scope};
use crate::config::{Connection, Kind, SslMode};
use crate::edit::{RowData, TableInfo};
use crate::value::Value;

/// The kind of a column, for alignment and styling before any row is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnKind {
	/// Integers, floats, numeric, money: right-aligned.
	Number,
	/// Dates, times, intervals.
	Temporal,
	/// `json` and `jsonb`.
	Json,
	/// `bytea`.
	Binary,
	/// `uuid`, `inet`, `cidr`, `macaddr`, bit strings.
	Ident,
	/// Everything else.
	Text,
}

/// One column of a result set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnMeta {
	/// The column's name.
	pub name: String,
	/// The type's name (`int4`, `timestamptz`, `_text`).
	pub type_name: String,
	/// What the table needs to know about it.
	pub kind: ColumnKind,
	/// The table it comes straight from, when it is a plain table column.
	pub table_oid: Option<u32>,
	/// Its attribute number in that table.
	pub column_id: Option<i16>,
}

/// The one table a result set was read from, and how its rows are identified.
///
/// Row editing needs this: an optimistic `UPDATE … WHERE pk = $pk AND col = $old` only makes sense
/// when every result column is a column of one table and its primary key is among them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceTable {
	/// The relation's OID.
	pub oid: u32,
	/// Its schema.
	pub schema: String,
	/// Its name.
	pub name: String,
	/// Primary key column names, in key order; empty when the table has none.
	pub primary_key: Vec<String>,
}

/// What a statement's result looks like, known before its first row.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Shape {
	/// The columns; empty for a statement that returns no rows.
	pub columns: Vec<ColumnMeta>,
	/// Set when every column comes from one table.
	pub source: Option<SourceTable>,
}

/// One page of rows.
#[derive(Clone, Debug)]
pub struct Page {
	/// The rows of this page.
	pub rows: Vec<Vec<Value>>,
	/// Whether the cursor is exhausted: there is nothing more to load.
	pub done: bool,
	/// The command tag as of this page: provisional until `done`.
	pub command: String,
}

/// What the sink wants after a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
	/// Fetch another page from the same cursor.
	More,
	/// Close the cursor.
	Stop,
}

/// Receives a statement's result as it is read.
pub trait Sink {
	/// The shape, before the first page.
	fn shape(&mut self, shape: &Shape);
	/// A page of rows. Called again with the next page after it returns [`Follow::More`]; may block until the
	/// person decides. Not called for statements without rows.
	fn page(&mut self, page: Page) -> Follow;
	/// A message the server sent while the statement ran: `PRINT`, `RAISERROR` of low severity, a row count.
	fn message(&mut self, _message: Message) {}
}

/// A request to run one statement.
#[derive(Clone, Debug)]
pub struct Request {
	/// The SQL text.
	pub sql: String,
	/// Rows per page.
	pub page_size: usize,
	/// Run read-only: in a READ ONLY transaction (PostgreSQL), in `BEGIN TRAN … ROLLBACK` (SQL Server), or with
	/// `PRAGMA query_only` on (SQLite).
	pub read_only: bool,
	/// The database to run in, for an engine whose connection can change database (SQL Server); `None` is the
	/// connection's own. A PostgreSQL session is already in its database: [`Sessions`] picks the session, and the
	/// driver ignores this.
	pub database: Option<String>,
}

/// A message from the server that is not a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
	/// Text: `PRINT`, `RAISERROR` below severity 11, an `INFO` of the server.
	Info(String),
	/// `(n rows affected)`.
	Rows(u64),
}

/// How a statement ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completed {
	/// The command tag: `SELECT 500`, `INSERT 0 1`, `CREATE TABLE`.
	pub command: String,
	/// Rows read through the sink (or affected, for a statement without rows).
	pub rows: u64,
	/// SQL Server: the database the connection is in after a batch that changed it (`USE`).
	pub database: Option<String>,
}

/// What kind of failure an error is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
	/// The server rejected the statement or the login.
	Server,
	/// The person cancelled it.
	Cancelled,
	/// The connection broke or could not be made.
	Connection,
	/// Something on this side (a type it cannot read, a statement it cannot run).
	Client,
}

/// What the server (or this client) said about a failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorInfo {
	/// What kind.
	pub kind: ErrorKind,
	/// The SQLSTATE (`42601`); empty for client and connection errors.
	pub code: String,
	/// The server's severity (`ERROR`, `FATAL`).
	pub severity: String,
	/// The primary message.
	pub message: String,
	/// The detail line.
	pub detail: Option<String>,
	/// The hint line.
	pub hint: Option<String>,
	/// 1-based character position in the statement the error points at.
	pub position: Option<usize>,
	/// The call context (`PL/pgSQL function …`).
	pub context: Option<String>,
	/// SQL Server: the error's state.
	pub state: Option<String>,
	/// SQL Server: the stored procedure, trigger or function the error is in.
	pub procedure: Option<String>,
	/// SQL Server: the 1-based line in the batch (or in the procedure) the error is on.
	pub line: Option<usize>,
}

/// A failure, with everything the server said about it. Boxed: errors are rare and the info is large.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbError(Box<ErrorInfo>);

impl std::ops::Deref for DbError {
	type Target = ErrorInfo;

	fn deref(&self) -> &ErrorInfo {
		&self.0
	}
}

impl DbError {
	/// An error from its parts.
	pub fn new(info: ErrorInfo) -> Self {
		Self(Box::new(info))
	}

	/// A client-side error.
	pub fn client(message: impl Into<String>) -> Self {
		Self::new(ErrorInfo {
			kind: ErrorKind::Client,
			code: String::new(),
			severity: "ERROR".to_owned(),
			message: message.into(),
			detail: None,
			hint: None,
			position: None,
			context: None,
			state: None,
			procedure: None,
			line: None,
		})
	}

	/// A connection error.
	pub fn connection(message: impl Into<String>) -> Self {
		let mut e = Self::client(message);
		e.0.kind = ErrorKind::Connection;
		e
	}

	/// The error's details, to add what only the caller knows (a hint).
	pub fn info_mut(&mut self) -> &mut ErrorInfo {
		&mut self.0
	}

	/// Whether this is a login failure the person can fix with another password.
	pub fn is_auth(&self) -> bool {
		matches!(self.code.as_str(), "28P01" | "28000" | "18456") || self.message.contains("password missing")
	}
}

impl std::fmt::Display for DbError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		if self.code.is_empty() { write!(f, "{}", self.message) } else { write!(f, "{} ({})", self.message, self.code) }
	}
}

/// Cancels the running statement of a connection from any thread.
pub trait Canceller: Send + Sync {
	/// Asks the server to stop whatever the connection is running. Blocks for one round trip.
	fn cancel(&self) -> Result<(), DbError>;
}

/// An open connection to a database.
pub trait Driver: Send {
	/// `PostgreSQL 17.2`.
	fn server_version(&self) -> &str;

	/// Whose login this is when it is not a user and password the person gave: "Signed in as tlewis2@company.com via
	/// Windows Azure CLI" for an Entra token. `None` for the rest.
	fn identity(&self) -> Option<&str> {
		None
	}

	/// A handle that cancels this connection's statements.
	fn canceller(&self) -> Box<dyn Canceller>;

	/// Runs one statement, feeding its rows to `sink`.
	fn execute(&mut self, request: &Request, sink: &mut dyn Sink) -> Result<Completed, DbError>;

	/// Reads the schema catalog of `database` (SQL Server; a PostgreSQL session is in one database and reads that
	/// one, so the caller picks the session; `None` is the connection's own), covering what `scope` names and nothing
	/// else: the schemas outside it are not queried.
	fn load_catalog(&mut self, database: Option<&str>, scope: &Scope) -> Result<Catalog, DbError>;

	/// The databases the login can open and the one this session is in, without reading any catalog.
	fn list_databases(&mut self) -> Result<DatabaseList, DbError>;

	/// The schemas of `database` (same rule as [`Driver::load_catalog`]), without reading what is in them.
	fn list_schemas(&mut self, database: Option<&str>) -> Result<Vec<SchemaName>, DbError>;

	/// Makes `database` the one this connection works in. A no-op for an engine without that notion (PostgreSQL),
	/// and when it already is.
	fn use_database(&mut self, _database: &str) -> Result<(), DbError> {
		Ok(())
	}

	/// Streams the full result of a row-producing statement to `out` as CSV with a header line, in a READ ONLY
	/// transaction. `progress` is called after each chunk and returns false to stop (the export is then
	/// `cancelled`).
	fn export_csv(
		&mut self,
		sql: &str,
		out: &mut dyn std::io::Write,
		progress: &mut dyn FnMut(Progress) -> bool,
	) -> Result<ExportDone, DbError>;

	/// Describes a table by OID: columns, types, defaults, and the key that identifies a row.
	fn describe_table(&mut self, oid: u32) -> Result<TableInfo, DbError>;

	/// Reads one row by key (`key` is the key columns as text, in `table.key` order): `cols` (indexes into
	/// `table.columns`) as typed values and as text, plus its `xmin` token. `None`: no such row.
	fn read_row(&mut self, table: &TableInfo, cols: &[usize], key: &[String]) -> Edited<Option<RowData>>;

	/// Updates one row in a transaction of its own: `changes` are `(column, value as text)`; `None` is NULL. The row
	/// is matched by key and `xmin`; `None` back means nothing matched (someone else changed or deleted it).
	/// Without `write` the transaction is READ ONLY, so the server refuses.
	fn update_row(
		&mut self,
		table: &TableInfo,
		cols: &[usize],
		key: &[String],
		xmin: &str,
		changes: &[(usize, Option<String>)],
		write: bool,
	) -> Edited<Option<RowData>>;

	/// Inserts one row: columns not in `values` take their defaults. Returns the row as stored.
	fn insert_row(
		&mut self,
		table: &TableInfo,
		cols: &[usize],
		values: &[(usize, Option<String>)],
		write: bool,
	) -> Edited<RowData>;

	/// Deletes one row matched by key and `xmin`. `false`: nothing matched.
	fn delete_row(&mut self, table: &TableInfo, key: &[String], xmin: &str, write: bool) -> Edited<bool>;
}

/// The outcome of a row edit with the statement that ran it, as written with `$n` placeholders: the history
/// records the statement, never the values bound to it.
#[derive(Debug)]
pub struct Edited<T> {
	/// The SQL, placeholders unbound.
	pub sql: String,
	/// What it did.
	pub result: Result<T, DbError>,
}

/// How far an export has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
	/// Bytes written.
	pub bytes: u64,
	/// Data rows written (the header is not counted).
	pub rows: u64,
}

/// How an export ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportDone {
	/// Bytes written.
	pub bytes: u64,
	/// Data rows written.
	pub rows: u64,
	/// `progress` asked to stop.
	pub cancelled: bool,
}

/// Where and how to reach the database: the configured connection with the tunnel's port applied.
#[derive(Clone, Debug)]
pub struct Target {
	/// The configured connection.
	pub connection: Connection,
	/// Connect here instead of the configured host and port (the tunnel's local end).
	pub via: Option<(String, u16)>,
	/// Log in to this database instead of the configured one.
	pub database: Option<String>,
}

impl Target {
	/// A target with nothing overridden.
	pub const fn new(connection: Connection, via: Option<(String, u16)>) -> Self {
		Self { connection, via, database: None }
	}

	/// The host and port to dial.
	pub fn dial(&self) -> (&str, u16) {
		self.via.as_ref().map_or((self.connection.host.as_str(), self.connection.port), |(h, p)| (h.as_str(), *p))
	}

	/// The TLS preference.
	pub const fn sslmode(&self) -> SslMode {
		self.connection.sslmode
	}

	/// The database to log in to: the override, else the configured one (empty: the login's default).
	pub fn database(&self) -> &str {
		self.database.as_deref().unwrap_or(&self.connection.database)
	}
}

/// What it takes to open another connection to the same database: the target (tunnel port included) and the
/// password the first login used. Kept in memory only.
#[derive(Clone)]
pub struct Remote {
	/// Where to connect.
	pub target: Target,
	/// The password, if the login needed one.
	pub password: Option<String>,
}

impl std::fmt::Debug for Remote {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Remote")
			.field("target", &self.target)
			.field("password", &self.password.as_ref().map(|_| "***"))
			.finish()
	}
}

impl Remote {
	/// Opens a new connection.
	pub fn connect(&self) -> Result<Box<dyn Driver>, DbError> {
		connect(&self.target, self.password.as_deref())
	}

	/// The same remote, logging in to `database` with the same password (`None`: the configured one). Neither
	/// engine asks the person again or looks the password up for another database.
	#[must_use]
	pub fn in_database(&self, database: Option<&str>) -> Self {
		let mut r = self.clone();
		r.target.database = database.map(str::to_owned);
		r
	}

	/// The database a [`Sessions`] session asked for with `database` works in: PostgreSQL's own (`None` and `""` are
	/// the configured one), because there a session is one database's; for SQL Server `""`, because its one
	/// session changes database with `USE`.
	pub fn session_database<'a>(&'a self, database: Option<&'a str>) -> &'a str {
		match self.target.connection.kind {
			Kind::Postgres => database.filter(|d| !d.is_empty()).unwrap_or_else(|| self.target.database()),
			Kind::Mssql | Kind::Sqlite => "",
		}
	}
}

/// The open connections one thread holds to a server. PostgreSQL logs in to one database per connection, so there
/// is one session per database the thread has worked in, opened the first time it is asked for and kept: each keeps
/// its own open transaction, `SET`s and temporary tables. SQL Server has one session that changes database
/// itself. Every login is [`Remote::in_database`], so none asks for a password.
pub struct Sessions {
	remote: Remote,
	open: HashMap<String, Open>,
}

/// One open session and when it was last asked for.
struct Open {
	driver: Box<dyn Driver>,
	used: Instant,
}

impl Sessions {
	/// A thread that holds no session yet.
	pub fn new(remote: Remote) -> Self {
		Self { remote, open: HashMap::new() }
	}

	/// A thread whose first login, to the configured database, is already made.
	pub fn with_first(remote: Remote, first: Box<dyn Driver>) -> Self {
		let mut open = HashMap::new();
		open.insert(remote.session_database(None).to_owned(), Open { driver: first, used: Instant::now() });
		Self { remote, open }
	}

	/// What the sessions log in with.
	pub const fn remote(&self) -> &Remote {
		&self.remote
	}

	/// Whether no session is open.
	pub fn is_empty(&self) -> bool {
		self.open.is_empty()
	}

	/// Whether `database` is the session of the first login (the configured database).
	pub fn is_first(&self, database: Option<&str>) -> bool {
		self.remote.session_database(database) == self.remote.session_database(None)
	}

	/// The session for `database` (`None`: the configured one), logged in now if there is none yet.
	pub fn session(&mut self, database: Option<&str>) -> Result<&mut dyn Driver, DbError> {
		let key = self.remote.session_database(database);
		if !self.open.contains_key(key) {
			let driver = match self.remote.target.connection.kind {
				Kind::Postgres => self.remote.in_database(Some(key)).connect()?,
				Kind::Mssql | Kind::Sqlite => self.remote.connect()?,
			};
			self.open.insert(key.to_owned(), Open { driver, used: Instant::now() });
		}
		let open = self.open.get_mut(key).expect("opened above");
		open.used = Instant::now();
		Ok(open.driver.as_mut())
	}

	/// Lets the session for `database` go (it broke).
	pub fn lose(&mut self, database: Option<&str>) {
		self.open.remove(self.remote.session_database(database));
	}

	/// Lets every session go.
	pub fn clear(&mut self) {
		self.open.clear();
	}

	/// Lets go of every session not asked for in the last `idle`.
	pub fn drop_idle(&mut self, idle: Duration) {
		self.open.retain(|_, o| o.used.elapsed() < idle);
	}

	/// How long until the first session to go idle does; `None` with no session open.
	pub fn next_idle(&self, idle: Duration) -> Option<Duration> {
		self.open.values().map(|o| idle.saturating_sub(o.used.elapsed())).min()
	}
}

/// Opens a connection for `target` with `password`.
pub fn connect(target: &Target, password: Option<&str>) -> Result<Box<dyn Driver>, DbError> {
	match target.connection.kind {
		Kind::Postgres => postgres::connect(target, password).map(|d| Box::new(d) as Box<dyn Driver>),
		Kind::Mssql => mssql::connect(target, password).map(|d| Box::new(d) as Box<dyn Driver>),
		Kind::Sqlite => sqlite::connect(target, password).map(|d| Box::new(d) as Box<dyn Driver>),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn remote(kind: Kind, database: &str) -> Remote {
		let connection = Connection {
			name: "t".into(),
			kind,
			ssh: None,
			host: "h".into(),
			port: 1,
			database: database.into(),
			user: "u".into(),
			read_only: true,
			sslmode: SslMode::Disable,
			container: None,
			instance: None,
			auth: None,
			encrypt: None,
			trust_server_certificate: None,
			token_command: None,
			create: false,
			visibility: crate::config::Visibility::default(),
		};
		Remote { target: Target::new(connection, None), password: Some("pw".into()) }
	}

	#[test]
	fn a_postgres_session_is_the_database_it_is_asked_for_and_the_configured_one_by_default() {
		let r = remote(Kind::Postgres, "postgres");
		assert_eq!(r.session_database(None), "postgres");
		assert_eq!(r.session_database(Some("")), "postgres");
		assert_eq!(r.session_database(Some("klods")), "klods");
		// A login made for another database keeps the password and changes only where it lands.
		let other = r.in_database(Some("klods"));
		assert_eq!((other.target.database(), other.password.as_deref()), ("klods", Some("pw")));
		assert_eq!(r.target.database(), "postgres", "the original is untouched");
	}

	#[test]
	fn the_first_login_is_the_session_of_the_configured_database_only() {
		let r = remote(Kind::Postgres, "postgres");
		let s = Sessions::new(r);
		assert!(s.is_first(None) && s.is_first(Some("postgres")) && s.is_first(Some("")));
		assert!(!s.is_first(Some("klods")));
	}

	#[test]
	fn a_sqlite_connection_has_one_session_whatever_database_is_asked_for() {
		let r = remote(Kind::Sqlite, "/tmp/a.db");
		assert_eq!((r.session_database(None), r.session_database(Some("a.db"))), ("", ""));
		assert!(Sessions::new(r).is_first(Some("a.db")));
	}

	#[test]
	fn a_sql_server_connection_has_one_session_whatever_database_is_asked_for() {
		let r = remote(Kind::Mssql, "Lego");
		assert_eq!((r.session_database(None), r.session_database(Some("Other"))), ("", ""));
		assert!(Sessions::new(r).is_first(Some("Other")));
	}
}
