//! The SQL Server / Azure SQL driver: `tiberius-ng` (TDS) on a tokio current-thread runtime that this driver owns.
//!
//! The rest of the program is synchronous. Every call into the driver is a `block_on` on the driver's own runtime, so
//! no async spreads (DEC-030). A batch runs as one request; its result sets stream into the [`Sink`] one after the
//! other, with a page of rows at a time and one row of look-ahead, so the sink always knows whether a page is the
//! last of its result set. Cancel is a TDS attention: the canceller wakes the driver's `select!`, the stream is
//! dropped and `Client::cancel_query` sends the attention and drains the answer, leaving the connection reusable
//! (DEC-034).

mod auth;
mod catalog;
mod edit;
mod entra;
mod messages;
mod types;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::{FutureExt, StreamExt};
use tiberius::error::Error as TdsError;
use tiberius::{Client, Config, EncryptionLevel, QueryItem, SqlBrowser};
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio::sync::Notify;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

pub use auth::uses_password;

use super::{
	Canceller, ColumnMeta, Completed, DbError, Driver, Edited, ErrorInfo, ErrorKind, ExportDone, Follow, Message, Page,
	Progress, Request, Shape, Sink, SourceTable, Target,
};
use crate::catalog::{Catalog, DatabaseList, SchemaName, Scope};
use crate::config::{Connection, Encrypt};
use crate::dialect::Dialect;
use crate::edit::{RowData, TableInfo};
use crate::value::Value;

type Tds = Client<Compat<TcpStream>>;

/// How long the TCP connection and the login may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Cancel, shared between the driver and its [`Canceller`]s.
struct CancelState {
	asked: AtomicBool,
	wake: Notify,
}

impl CancelState {
	/// A new statement starts: an earlier cancel that arrived while nothing ran must not cancel it.
	fn reset(&self) {
		self.asked.store(false, Ordering::SeqCst);
		while self.wake.notified().now_or_never().is_some() {}
	}
}

struct MssqlCanceller(Arc<CancelState>);

impl Canceller for MssqlCanceller {
	fn cancel(&self) -> Result<(), DbError> {
		self.0.asked.store(true, Ordering::SeqCst);
		self.0.wake.notify_one();
		Ok(())
	}
}

/// What it takes to log in again: to another database, or after the connection broke.
#[derive(Clone)]
struct Spec {
	conn: Connection,
	host: String,
	port: u16,
	/// Dialled through a tunnel: the certificate is for the real host, not for 127.0.0.1.
	tunnelled: bool,
	password: Option<String>,
}

/// An open SQL Server connection.
pub struct MssqlDriver {
	rt: Runtime,
	client: Tds,
	spec: Spec,
	version: String,
	/// Whose Entra token logged in: "Signed in as … via …".
	identity: Option<String>,
	/// The database the connection works in now.
	database: String,
	cancel: Arc<CancelState>,
	capture: messages::Capture,
	dispatch: tracing::Dispatch,
}

/// Connects to `target`. `password` is for a SQL login or a Windows login with a user name.
pub fn connect(target: &Target, password: Option<&str>) -> Result<MssqlDriver, DbError> {
	let (host, port) = target.dial();
	let spec = Spec {
		conn: target.connection.clone(),
		host: host.to_owned(),
		port,
		tunnelled: target.via.is_some(),
		password: password.map(str::to_owned),
	};
	let rt = tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.build()
		.map_err(|e| DbError::client(format!("cannot start the SQL Server runtime: {e}")))?;
	let database = target.database().to_owned();
	let (mut client, identity) = rt.block_on(open(&spec, &database))?;
	let (version, database) = rt
		.block_on(async {
			let info = scalar_row(
				&mut client,
				"SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(50)), \
			 CAST(SERVERPROPERTY('EngineEdition') AS int), CAST(SERVERPROPERTY('Edition') AS nvarchar(100)), \
			 DB_NAME()",
			)
			.await?;
			Ok::<_, DbError>(info)
		})
		.map(|row| {
			let text = |i: usize| row.get(i).map(Value::display).unwrap_or_default();
			let version = match text(1).as_str() {
				"5" => format!("Azure SQL Database {}", text(0)),
				"8" => format!("Azure SQL Managed Instance {}", text(0)),
				_ => format!("SQL Server {} ({})", text(0), text(2).trim_end_matches(" (64-bit)")),
			};
			(version, text(3))
		})?;
	let capture = messages::Capture::default();
	let dispatch = capture.dispatch();
	Ok(MssqlDriver {
		rt,
		client,
		spec,
		version,
		identity,
		database,
		cancel: Arc::new(CancelState { asked: AtomicBool::new(false), wake: Notify::new() }),
		capture,
		dispatch,
	})
}

/// One TCP connection and login to `database` (empty: the login's default).
async fn open(spec: &Spec, database: &str) -> Result<(Tds, Option<String>), DbError> {
	// tiberius takes the process-wide rustls provider (no aws-lc here): the ring one the Postgres driver uses too.
	#[allow(deprecated, reason = "ring has no post-quantum key exchange; this is a database link, not a browser")]
	fn provider() -> rustls::crypto::CryptoProvider {
		rustls::crypto::ring::default_provider()
	}
	static PROVIDER: std::sync::Once = std::sync::Once::new();
	PROVIDER.call_once(|| {
		let _ = provider().install_default();
	});
	let conn = &spec.conn;
	let mut config = Config::new();
	config.host(&spec.host);
	config.port(spec.port);
	if !database.is_empty() {
		config.database(database);
	}
	config.application_name("tern-db");
	config.encryption(match conn.encrypt.unwrap_or(Encrypt::Required) {
		Encrypt::Required => EncryptionLevel::Required,
		Encrypt::On => EncryptionLevel::On,
		Encrypt::Off => EncryptionLevel::Off,
	});
	if conn.trust_server_certificate == Some(true) {
		config.trust_cert();
	} else if spec.tunnelled {
		config.hostname_in_certificate(&conn.host);
	}
	if let Some(instance) = &conn.instance {
		config.instance_name(instance);
	}
	let auth::Resolved { method, identity } = auth::resolve(conn, spec.password.as_deref())?;
	config.authentication(method);
	let connecting = async {
		let tcp = if conn.instance.is_some() {
			TcpStream::connect_named(&config).await.map_err(db_error)?
		} else {
			TcpStream::connect(config.get_addr())
				.await
				.map_err(|e| DbError::connection(format!("cannot reach {}:{}: {e}", spec.host, spec.port)))?
		};
		tcp.set_nodelay(true).ok();
		let client = Client::connect(config, tcp.compat_write()).await.map_err(|e| {
			let err = db_error(e);
			// A token the server refused may have been revoked: ask for a fresh one next time.
			if conn.auth == Some(crate::config::Auth::Entra) {
				auth::forget_tokens();
			}
			err
		})?;
		Ok::<_, DbError>(client)
	};
	let client = tokio::time::timeout(CONNECT_TIMEOUT, connecting).await.map_err(|_| {
		DbError::connection(format!(
			"no answer from {}:{} within {} s",
			spec.host,
			spec.port,
			CONNECT_TIMEOUT.as_secs()
		))
	})??;
	Ok((client, identity))
}

/// The first row of a query as values.
async fn scalar_row(client: &mut Tds, sql: &str) -> Result<Vec<Value>, DbError> {
	let rows = client.simple_query(sql).await.map_err(db_error)?.into_first_result().await.map_err(db_error)?;
	Ok(rows.into_iter().next().map(|r| r.into_iter().map(types::value).collect()).unwrap_or_default())
}

/// All rows of a query as values.
async fn all_rows(client: &mut Tds, sql: &str) -> Result<Vec<Vec<Value>>, DbError> {
	let rows = client.simple_query(sql).await.map_err(db_error)?.into_first_result().await.map_err(db_error)?;
	Ok(rows.into_iter().map(|r| r.into_iter().map(types::value).collect()).collect())
}

/// What the server (or the wire) said, as an error the cards can show: number, severity, state, procedure, line.
fn db_error(e: TdsError) -> DbError {
	match e {
		TdsError::Server(t) => DbError::new(ErrorInfo {
			kind: ErrorKind::Server,
			code: t.code().to_string(),
			severity: t.class().to_string(),
			message: t.message().to_owned(),
			detail: None,
			hint: None,
			position: None,
			context: None,
			state: Some(t.state().to_string()),
			procedure: Some(t.procedure().to_owned()).filter(|p| !p.is_empty()),
			line: Some(t.line() as usize).filter(|l| *l > 0),
		}),
		TdsError::Io { message, .. } => DbError::connection(message),
		TdsError::Tls(message) => DbError::connection(format!("TLS: {message}")),
		TdsError::Routing { host, port } => {
			DbError::connection(format!("the server asked for a connection to {host}:{port} (an Azure SQL redirect)"))
		}
		other => DbError::connection(other.to_string()),
	}
}

fn cancelled() -> DbError {
	DbError::new(ErrorInfo {
		kind: ErrorKind::Cancelled,
		code: "3980".to_owned(),
		severity: "ERROR".to_owned(),
		message: "cancelled".to_owned(),
		detail: None,
		hint: None,
		position: None,
		context: None,
		state: None,
		procedure: None,
		line: None,
	})
}

/// The batch as sent. Read-only: inside `BEGIN TRAN … ROLLBACK`, so that whatever got past the client's classifier is
/// undone by the server (DEC-032). The prefix is on the batch's first line so that the line of an error is the
/// line of the person's text.
pub fn wrap_read_only(sql: &str) -> String {
	format!("SET XACT_ABORT ON; BEGIN TRAN; {sql}\n;\nROLLBACK TRAN; SET XACT_ABORT OFF;")
}

/// The error code of a connection whose attention was not acknowledged: the driver logs in again (DEC-034).
const ATTENTION_LOST: &str = "attention-lost";

/// What to run after a read-only batch that did not finish (an error, a cancel, a page the person did not want):
/// nothing may be left open or changed on the session.
const CLEAN_UP: &str = "IF @@TRANCOUNT > 0 ROLLBACK TRAN; SET XACT_ABORT OFF;";

/// The command tag of a batch from its first words and the rows it reported.
pub fn command_tag(sql: &str, rows: u64, returns_rows: bool) -> String {
	let words = crate::sqlsplit::leading_words(Dialect::TSql, sql, 3);
	let first = words.first().map_or("", String::as_str);
	match first {
		"SELECT" | "WITH" if returns_rows => format!("SELECT {rows}"),
		"INSERT" | "UPDATE" | "DELETE" | "MERGE" => format!("{first} {rows}"),
		"CREATE" | "ALTER" | "DROP" => match words.get(1) {
			Some(obj) => format!("{first} {obj}"),
			None => first.to_owned(),
		},
		"" => "EMPTY".to_owned(),
		_ if returns_rows => format!("SELECT {rows}"),
		_ => first.to_owned(),
	}
}

/// A result set being read: its rows so far, and whether its shape has been sent.
struct Open {
	rows: Vec<Vec<Value>>,
	total: u64,
}

/// What stopped the loop that reads a batch.
enum Stop {
	/// The stream ended.
	End,
	/// The person cancelled.
	Cancelled,
	/// The sink said no more (the display cap, or a new statement).
	Sink,
	/// The server or the wire failed.
	Failed(DbError),
}

/// What reading a batch's stream came to.
struct Read {
	stop: Stop,
	/// Result sets begun.
	sets: usize,
	/// Rows of the last result set that was begun.
	last_total: u64,
	/// The last row count the server reported.
	affected: u64,
}

/// Reads the stream of a batch into `sink` and drops it.
async fn read(
	mut stream: tiberius::QueryStream<'_>,
	cancel: &CancelState,
	capture: &messages::Capture,
	request: &Request,
	described: Option<&Described>,
	sink: &mut dyn Sink,
) -> Read {
	let mut sets = 0usize;
	let mut open: Option<Open> = None;
	let mut affected = 0u64;
	let mut last_total = 0u64;
	let page_size = request.page_size.max(1);
	let stop = loop {
		let next = tokio::select! {
			biased;
			() = cancel.wake.notified() => break Stop::Cancelled,
			item = stream.next() => item,
		};
		for m in capture.drain() {
			if let Message::Rows(n) = &m {
				affected += *n;
			}
			sink.message(m);
		}
		match next {
			None => {
				if let Some(o) = open.take() {
					last_total = o.total;
					let command = format!("SELECT {}", o.total);
					sink.page(Page { rows: o.rows, done: true, command });
				}
				break Stop::End;
			}
			Some(Err(e)) => break Stop::Failed(db_error(e)),
			Some(Ok(QueryItem::Metadata(meta))) => {
				if let Some(o) = open.take() {
					let command = format!("SELECT {}", o.total);
					sink.page(Page { rows: o.rows, done: true, command });
				}
				let mut columns: Vec<ColumnMeta> = meta.columns().iter().map(types::column_meta).collect();
				let mut source = None;
				if sets == 0
					&& let Some(d) = described
					&& d.columns.len() == columns.len()
				{
					for (c, dc) in columns.iter_mut().zip(&d.columns) {
						if let Some(t) = &dc.type_name {
							c.type_name.clone_from(t);
						}
						c.table_oid = Some(d.source.oid);
						c.column_id = dc.column_id;
					}
					source = Some(d.source.clone());
				}
				sets += 1;
				sink.shape(&Shape { columns, source });
				open = Some(Open { rows: Vec::new(), total: 0 });
			}
			Some(Ok(QueryItem::Row(row))) => {
				let Some(o) = open.as_mut() else { continue };
				if o.rows.len() >= page_size {
					// One more row exists: this page is not the last.
					let rows = std::mem::replace(&mut o.rows, Vec::with_capacity(page_size));
					let command = format!("SELECT {}", o.total);
					if sink.page(Page { rows, done: false, command }) == Follow::Stop {
						last_total = o.total;
						break Stop::Sink;
					}
					if cancel.asked.load(Ordering::SeqCst) {
						break Stop::Cancelled;
					}
				}
				o.rows.push(row.into_iter().map(types::value).collect());
				o.total += 1;
				last_total = o.total;
			}
		}
	};
	Read { stop, sets, last_total, affected }
}
#[allow(clippy::large_enum_variant, reason = "one lives at a time, on the stack, for the length of a batch")]
enum Started<'a> {
	/// The response, positioned at its first result set (or its end).
	Stream(tiberius::QueryStream<'a>),
	/// The server answered with an error before any result set.
	Failed(DbError),
	/// The person cancelled before the response was read.
	Cancelled,
}

/// Sends the request and reads the response up to its first result set: a batch with none (a `WAITFOR`, an `UPDATE`)
/// spends all its time here, so the cancel has to be listened for here too.
async fn start<'a>(client: &'a mut Tds, cancel: &CancelState, text: String) -> Started<'a> {
	let started = client.simple_query(text);
	tokio::pin!(started);
	tokio::select! {
		biased;
		() = cancel.wake.notified() => Started::Cancelled,
		s = &mut started => match s {
			Ok(stream) => Started::Stream(stream),
			Err(e) => Started::Failed(db_error(e)),
		},
	}
}

impl MssqlDriver {
	/// Sends the attention for a batch whose stream was dropped, and waits for the server to acknowledge it.
	async fn attention(client: &mut Tds) -> Result<(), DbError> {
		client.cancel_query().await.map_err(|e| {
			let mut err = db_error(e);
			err.info_mut().code = ATTENTION_LOST.to_owned();
			err.info_mut().kind = ErrorKind::Connection;
			err
		})
	}

	/// Describes the first result set of `sql` when it is a single-table `SELECT`: the table it comes from, each
	/// column's table column and its declared type. `None` when it is not describable.
	async fn describe_first(client: &mut Tds, sql: &str, database: &str) -> Option<Described> {
		let rows = client
			.query(
				"EXEC sys.sp_describe_first_result_set @tsql = @P1, @params = NULL, @browse_information_mode = 1",
				&[&sql],
			)
			.await
			.ok()?
			.into_first_result()
			.await
			.ok()?;
		let get = |r: &tiberius::Row, name: &str| r.try_get::<&str, _>(name).ok().flatten().map(str::to_owned);
		let (mut db, mut schema, mut table) = (None::<String>, None::<String>, None::<String>);
		let mut columns = Vec::new();
		for r in &rows {
			if r.try_get::<bool, _>("is_hidden").ok().flatten() == Some(true) {
				continue;
			}
			let here = (get(r, "source_database"), get(r, "source_schema"), get(r, "source_table"));
			let (Some(d), Some(s), Some(t)) = here else { return None };
			if db.get_or_insert_with(|| d.clone()) != &d
				|| schema.get_or_insert_with(|| s.clone()) != &s
				|| table.get_or_insert_with(|| t.clone()) != &t
			{
				return None;
			}
			columns.push((get(r, "name").unwrap_or_default(), get(r, "source_column"), get(r, "system_type_name")));
		}
		let (db, schema, table) = (db?, schema?, table?);
		if !db.eq_ignore_ascii_case(database) || columns.is_empty() {
			return None;
		}
		let qualified = Dialect::TSql.qualified(&schema, &table);
		let info = client
			.query(
				"SELECT CAST(OBJECT_ID(@P1) AS int), c.name, CAST(c.column_id AS int) \
				 FROM sys.columns c WHERE c.object_id = OBJECT_ID(@P1)",
				&[&qualified.as_str()],
			)
			.await
			.ok()?
			.into_first_result()
			.await
			.ok()?;
		let oid = info.first()?.try_get::<i32, _>(0).ok().flatten()?;
		let ids: Vec<(String, i16)> = info
			.iter()
			.filter_map(|r| {
				Some((r.try_get::<&str, _>(1).ok()??.to_owned(), i16::try_from(r.try_get::<i32, _>(2).ok()??).ok()?))
			})
			.collect();
		let pk = client
			.query(
				"SELECT c.name FROM sys.indexes i \
				 JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
				 JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
				 WHERE i.object_id = OBJECT_ID(@P1) AND i.is_primary_key = 1 ORDER BY ic.key_ordinal",
				&[&qualified.as_str()],
			)
			.await
			.ok()?
			.into_first_result()
			.await
			.ok()?;
		let primary_key = pk.iter().filter_map(|r| r.try_get::<&str, _>(0).ok().flatten().map(str::to_owned)).collect();
		let columns = columns
			.into_iter()
			.map(|(_, source, ty)| DescribedColumn {
				type_name: ty,
				column_id: source.and_then(|s| ids.iter().find(|(n, _)| n.eq_ignore_ascii_case(&s)).map(|(_, id)| *id)),
			})
			.collect();
		Some(Described {
			source: SourceTable { oid: u32::try_from(oid).ok()?, schema, name: table, primary_key },
			columns,
		})
	}

	/// Runs a batch, streaming its result sets into `sink`.
	async fn run_batch(
		client: &mut Tds,
		cancel: &CancelState,
		capture: &messages::Capture,
		database: &str,
		request: &Request,
		sink: &mut dyn Sink,
	) -> Result<Completed, DbError> {
		cancel.reset();
		let described = if crate::edit::statement_problem(Dialect::TSql, &request.sql).is_none() {
			Self::describe_first(client, &request.sql, database).await
		} else {
			None
		};
		// What the describe call said is not the person's: only the batch's own messages are kept.
		capture.drain();
		let text = if request.read_only { wrap_read_only(&request.sql) } else { request.sql.clone() };
		let flush_messages = |sink: &mut dyn Sink| {
			for m in capture.drain() {
				sink.message(m);
			}
		};
		// The request goes out and the response is read up to its first result set: a batch with none (a `WAITFOR`, an
		// `UPDATE`) spends all its time here, so the cancel has to be listened for here too. The stream is consumed by
		// `read`, so the client is free again when this statement ends.
		let read = match start(client, cancel, text).await {
			Started::Stream(s) => {
				// What came while the response was read up to its first result set (a `PRINT`, an earlier count).
				let mut before = 0;
				for m in capture.drain() {
					if let Message::Rows(n) = &m {
						before += *n;
					}
					sink.message(m);
				}
				let mut r = read(s, cancel, capture, request, described.as_ref(), sink).await;
				r.affected += before;
				Ok(r)
			}
			Started::Failed(failure) => Err(Some(failure)),
			Started::Cancelled => Err(None),
		};
		let read = match read {
			Ok(r) => r,
			Err(Some(failure)) => {
				flush_messages(sink);
				Self::clean_up(client, request).await;
				return Err(failure);
			}
			Err(None) => {
				// The request was dropped before its response was read: it is still on the wire.
				flush_messages(sink);
				Self::attention(client).await?;
				Self::clean_up(client, request).await;
				return Err(cancelled());
			}
		};
		match read.stop {
			Stop::End => {
				let rows = if read.sets > 0 { read.last_total } else { read.affected };
				Ok(Completed { command: command_tag(&request.sql, rows, read.sets > 0), rows, database: None })
			}
			Stop::Failed(e) => {
				Self::clean_up(client, request).await;
				Err(e)
			}
			Stop::Cancelled | Stop::Sink => {
				// The stream is gone (the borrow of the client with it): send the attention, the server stops the batch,
				// the answer is drained, and the connection is clean again.
				Self::attention(client).await?;
				Self::clean_up(client, request).await;
				if matches!(read.stop, Stop::Cancelled) {
					return Err(cancelled());
				}
				Ok(Completed {
					command: command_tag(&request.sql, read.last_total, true),
					rows: read.last_total,
					database: None,
				})
			}
		}
	}

	/// Undoes what a read-only batch left on the session when it did not reach its own `ROLLBACK`.
	async fn clean_up(client: &mut Tds, request: &Request) {
		if request.read_only {
			let _ = async { client.simple_query(CLEAN_UP).await?.into_results().await }.await;
		}
	}

	/// Logs in again to `database`, replacing the connection.
	fn reconnect(&mut self, database: &str) -> Result<(), DbError> {
		let (client, identity) = self.rt.block_on(open(&self.spec, database))?;
		self.identity = identity;
		self.client = client;
		database.clone_into(&mut self.database);
		Ok(())
	}
}

/// What `sp_describe_first_result_set` said about a `SELECT`.
struct Described {
	source: SourceTable,
	columns: Vec<DescribedColumn>,
}

struct DescribedColumn {
	type_name: Option<String>,
	column_id: Option<i16>,
}

impl Driver for MssqlDriver {
	fn server_version(&self) -> &str {
		&self.version
	}

	fn identity(&self) -> Option<&str> {
		self.identity.as_deref()
	}

	fn canceller(&self) -> Box<dyn Canceller> {
		Box::new(MssqlCanceller(Arc::clone(&self.cancel)))
	}

	fn execute(&mut self, request: &Request, sink: &mut dyn Sink) -> Result<Completed, DbError> {
		if let Some(db) = request.database.as_deref().filter(|d| !d.is_empty()) {
			self.use_database(db)?;
		}
		let uses_database = crate::writeguard::changes_database(Dialect::TSql, &request.sql);
		let Self { rt, client, cancel, capture, dispatch, database, .. } = self;
		let db = database.clone();
		let ran = tracing::dispatcher::with_default(dispatch, || {
			rt.block_on(Self::run_batch(client, cancel, capture, &db, request, sink))
		});
		let mut done = match ran {
			Err(e) if e.code == ATTENTION_LOST => {
				// The server did not acknowledge the attention: close the connection and log in again. What was asked
				// for (a cancel, or a stop at the display cap) has happened: the batch died with its connection.
				self.reconnect(&db)?;
				let cancelled_by_person = self.cancel.asked.load(Ordering::SeqCst);
				if cancelled_by_person {
					return Err(cancelled());
				}
				Completed { command: command_tag(&request.sql, 0, true), rows: 0, database: None }
			}
			other => other?,
		};
		let Self { rt, client, database, .. } = self;
		if uses_database {
			// `USE` ran inside the batch: the connection is in another database now.
			if let Ok(row) = rt.block_on(scalar_row(client, "SELECT DB_NAME()"))
				&& let Some(Value::Text(name)) = row.first()
			{
				name.clone_into(database);
				done.database = Some(name.clone());
			}
		}
		Ok(done)
	}

	fn load_catalog(&mut self, database: Option<&str>, scope: &Scope) -> Result<Catalog, DbError> {
		if let Some(db) = database.filter(|d| !d.is_empty()) {
			self.use_database(db)?;
		}
		let Self { rt, client, database, .. } = self;
		rt.block_on(catalog::load(client, database, scope))
	}

	fn list_databases(&mut self) -> Result<DatabaseList, DbError> {
		let Self { rt, client, database, .. } = self;
		rt.block_on(catalog::list_databases(client, database))
	}

	fn list_schemas(&mut self, database: Option<&str>) -> Result<Vec<SchemaName>, DbError> {
		if let Some(db) = database.filter(|d| !d.is_empty()) {
			self.use_database(db)?;
		}
		let Self { rt, client, .. } = self;
		rt.block_on(catalog::list_schemas(client))
	}

	fn use_database(&mut self, database: &str) -> Result<(), DbError> {
		if database.is_empty() || database.eq_ignore_ascii_case(&self.database) {
			return Ok(());
		}
		// `USE` is refused on Azure SQL Database (40508): there a database is a connection of its own.
		let sql = format!("USE {}", Dialect::TSql.quote_ident(database));
		let Self { rt, client, .. } = self;
		match rt.block_on(async { client.simple_query(sql).await?.into_results().await }) {
			Ok(_) => {
				database.clone_into(&mut self.database);
				Ok(())
			}
			Err(TdsError::Server(t)) if t.code() == 40508 => self.reconnect(database),
			Err(e) => Err(db_error(e)),
		}
	}

	fn export_csv(
		&mut self,
		sql: &str,
		out: &mut dyn std::io::Write,
		progress: &mut dyn FnMut(Progress) -> bool,
	) -> Result<ExportDone, DbError> {
		let Self { rt, client, cancel, capture, dispatch, .. } = self;
		let request = Request { sql: sql.to_owned(), page_size: 1, read_only: true, database: None };
		tracing::dispatcher::with_default(dispatch, || {
			rt.block_on(edit::export(client, cancel, capture, &request, out, progress))
		})
	}

	fn describe_table(&mut self, oid: u32) -> Result<TableInfo, DbError> {
		let Self { rt, client, database, .. } = self;
		rt.block_on(edit::describe(client, database, oid))
	}

	fn read_row(&mut self, table: &TableInfo, cols: &[usize], key: &[String]) -> Edited<Option<RowData>> {
		if let Err(e) = self.enter(table) {
			return Edited { sql: String::new(), result: Err(e) };
		}
		let Self { rt, client, dispatch, .. } = self;
		tracing::dispatcher::with_default(dispatch, || rt.block_on(edit::read_one(client, table, cols, key)))
	}

	fn update_row(
		&mut self,
		table: &TableInfo,
		cols: &[usize],
		key: &[String],
		xmin: &str,
		changes: &[(usize, Option<String>)],
		write: bool,
	) -> Edited<Option<RowData>> {
		if !write {
			return Edited { sql: edit::update_sql(table, cols, changes), result: Err(edit::read_only_refusal()) };
		}
		if let Err(e) = self.enter(table) {
			return Edited { sql: String::new(), result: Err(e) };
		}
		let Self { rt, client, dispatch, .. } = self;
		tracing::dispatcher::with_default(dispatch, || {
			rt.block_on(edit::update_one(client, table, cols, key, xmin, changes))
		})
	}

	fn insert_row(
		&mut self,
		table: &TableInfo,
		cols: &[usize],
		values: &[(usize, Option<String>)],
		write: bool,
	) -> Edited<RowData> {
		if !write {
			return Edited { sql: edit::insert_sql(table, cols, values), result: Err(edit::read_only_refusal()) };
		}
		if let Err(e) = self.enter(table) {
			return Edited { sql: String::new(), result: Err(e) };
		}
		let Self { rt, client, dispatch, .. } = self;
		tracing::dispatcher::with_default(dispatch, || rt.block_on(edit::insert_one(client, table, cols, values)))
	}

	fn delete_row(&mut self, table: &TableInfo, key: &[String], xmin: &str, write: bool) -> Edited<bool> {
		if !write {
			return Edited { sql: edit::delete_sql(table), result: Err(edit::read_only_refusal()) };
		}
		if let Err(e) = self.enter(table) {
			return Edited { sql: String::new(), result: Err(e) };
		}
		let Self { rt, client, dispatch, .. } = self;
		tracing::dispatcher::with_default(dispatch, || rt.block_on(edit::delete_one(client, table, key, xmin)))
	}
}

impl MssqlDriver {
	/// Makes the table's database the connection's before a row edit.
	fn enter(&mut self, table: &TableInfo) -> Result<(), DbError> {
		match table.database.as_deref() {
			Some(db) => self.use_database(db),
			None => Ok(()),
		}
	}
}

/// The statement that lists the databases a login can use, in the connection's database (`master` for the whole
/// server): their names, and whether each is one of the engine's own. `include_system` adds `master`, `tempdb`,
/// `model` and `msdb`; `require_online` keeps only `state = 0`.
///
/// On Azure SQL Database (`EngineEdition` 5) `HAS_DBACCESS` answers NULL, neither 1 nor 0, for every other database
/// when asked from `master`, so a plain `= 1` hides them all. There NULL means unknown and the row stays: a login that
/// cannot enter one gets the login error when it is expanded. A serverless database that is paused need not report
/// `state = 0`, so the state is not required there either; expanding it resumes it.
pub(crate) fn databases_sql(include_system: bool, require_online: bool) -> String {
	let azure = "CAST(SERVERPROPERTY('EngineEdition') AS int) = 5";
	let online = if require_online { format!("(state = 0 OR {azure}) AND ") } else { String::new() };
	let sys = u8::from(include_system);
	format!(
		"SELECT CAST(name AS nvarchar(128)), CAST(CASE WHEN database_id <= 4 THEN 1 ELSE 0 END AS int) \
		 FROM sys.databases \
		 WHERE {online}(HAS_DBACCESS(name) = 1 OR (HAS_DBACCESS(name) IS NULL AND {azure})) \
		 AND ({sys} = 1 OR database_id > 4) ORDER BY name"
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_read_only_batch_is_wrapped_on_its_first_line_so_error_lines_stay_put() {
		let w = wrap_read_only("select 1\n-- end");
		assert!(w.starts_with("SET XACT_ABORT ON; BEGIN TRAN; select 1\n"), "{w}");
		assert!(w.ends_with("ROLLBACK TRAN; SET XACT_ABORT OFF;"), "{w}");
		// The comment that ends the person's text cannot swallow the rollback.
		assert!(w.contains("-- end\n;\nROLLBACK"), "{w}");
	}

	#[test]
	fn command_tags_follow_the_verb_and_the_rows() {
		assert_eq!(command_tag("select 1", 5, true), "SELECT 5");
		assert_eq!(command_tag("INSERT INTO t VALUES (1)", 1, false), "INSERT 1");
		assert_eq!(command_tag("create table t(a int)", 0, false), "CREATE table".to_uppercase());
		assert_eq!(command_tag("DROP VIEW v", 0, false), "DROP VIEW");
		assert_eq!(command_tag("waitfor delay '00:00:01'", 0, false), "WAITFOR");
		assert_eq!(command_tag("  ", 0, false), "EMPTY");
	}

	#[test]
	fn the_database_list_keeps_unknown_access_and_state_only_on_azure_sql_database() {
		let sql = databases_sql(false, true);
		// On-prem: a database must be online and the login must be known to enter it.
		assert!(sql.contains("(state = 0 OR CAST(SERVERPROPERTY('EngineEdition') AS int) = 5) AND"), "{sql}");
		assert!(
			sql.contains(
				"(HAS_DBACCESS(name) = 1 OR (HAS_DBACCESS(name) IS NULL AND CAST(SERVERPROPERTY('EngineEdition') AS int) = 5))"
			),
			"{sql}"
		);
		assert!(sql.contains("(0 = 1 OR database_id > 4)"), "{sql}");
		// The connection test never asked for the state.
		assert!(!databases_sql(false, false).contains("state = 0"));
		assert!(databases_sql(true, true).contains("(1 = 1 OR database_id > 4)"));
	}
}
