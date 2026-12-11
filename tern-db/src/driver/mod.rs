//! The database driver seam: what the app needs from an engine.
//!
//! PostgreSQL and SQL Server are the engines; each is an implementation of [`Driver`]. A statement runs through
//! [`Driver::execute`], which keeps the statement's cursor open between pages: the driver hands each page to a
//! [`Sink`] and the sink says whether to fetch the next one, so "Load more" continues the same portal (or the same
//! TDS stream) instead of re-running the query. A SQL Server batch can produce several result sets: the sink is
//! told of each in turn.

pub mod mssql;
pub mod postgres;

use crate::catalog::Catalog;
use crate::config::{Connection, SslMode};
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
	/// Run read-only: in a READ ONLY transaction (PostgreSQL), or in `BEGIN TRAN … ROLLBACK` (SQL Server).
	pub read_only: bool,
	/// The database to run in, for an engine whose connection can change database (SQL Server); `None` is the
	/// connection's own.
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

	/// A handle that cancels this connection's statements.
	fn canceller(&self) -> Box<dyn Canceller>;

	/// Runs one statement, feeding its rows to `sink`.
	fn execute(&mut self, request: &Request, sink: &mut dyn Sink) -> Result<Completed, DbError>;

	/// Reads the schema catalog of `database` (SQL Server; PostgreSQL has one per connection and ignores it; `None`
	/// is the connection's own). With `include_system`, the engine's own schemas too.
	fn load_catalog(&mut self, database: Option<&str>, include_system: bool) -> Result<Catalog, DbError>;

	/// Makes `database` the one this connection works in. A no-op for an engine without that notion, and when it
	/// already is.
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
	/// SQL Server: log in to this database instead of the configured one.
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

	/// The same remote, logging in to `database` (SQL Server; a no-op for PostgreSQL, which has one per connection).
	#[must_use]
	pub fn in_database(&self, database: Option<&str>) -> Self {
		let mut r = self.clone();
		if self.target.connection.kind == crate::config::Kind::Mssql {
			r.target.database = database.map(str::to_owned);
		}
		r
	}
}

/// Opens a connection for `target` with `password`.
pub fn connect(target: &Target, password: Option<&str>) -> Result<Box<dyn Driver>, DbError> {
	match target.connection.kind {
		crate::config::Kind::Postgres => postgres::connect(target, password).map(|d| Box::new(d) as Box<dyn Driver>),
		crate::config::Kind::Mssql => mssql::connect(target, password).map(|d| Box::new(d) as Box<dyn Driver>),
	}
}
