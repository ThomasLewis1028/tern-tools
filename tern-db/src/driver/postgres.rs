//! The PostgreSQL driver: the sync `postgres` crate over rustls. A connection is one database's: another database is
//! another login (see [`super::Sessions`]).
//!
//! Every statement runs in its own transaction (READ ONLY on a read-only connection) so that its portal
//! stays open between pages; the transaction commits when the portal is exhausted or when the person moves
//! on without loading the rest (a statement that returns rows has already done its work by then).

use std::error::Error as StdError;
use std::sync::Arc;
use std::time::Duration;

use postgres::error::ErrorPosition;
use postgres::fallible_iterator::FallibleIterator;
use postgres::types::{FromSql, Kind, Type};
use postgres::{CancelToken, Client, Config, NoTls, Transaction};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio_postgres_rustls::MakeRustlsConnect;

use super::{
	Canceller, ColumnKind, ColumnMeta, Completed, DbError, Driver, Edited, ErrorInfo, ErrorKind, ExportDone, Follow,
	Page, Progress, Request, Shape, Sink, SourceTable, Target,
};
use crate::catalog::{
	Catalog, Column, DatabaseList, DatabaseName, Index, RelKind, Relation, Schema, SchemaName, Scope,
};
use crate::config::SslMode;
use crate::dialect::Dialect;
use crate::edit::{RowData, TableInfo};
use crate::value::{Value, decode};

mod edit;

/// An open PostgreSQL connection.
pub struct PgDriver {
	client: Client,
	version: String,
	/// `current_database()`: the one this session is logged in to.
	database: String,
	tls: Option<MakeRustlsConnect>,
}

/// Accepts any server certificate, like libpq's `sslmode=prefer` and `require`: the link is encrypted,
/// the server is not authenticated. Identity checking (`verify-full`) is not offered yet.
#[derive(Debug)]
struct NoVerify(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for NoVerify {
	fn verify_server_cert(
		&self,
		_end_entity: &CertificateDer<'_>,
		_intermediates: &[CertificateDer<'_>],
		_server_name: &ServerName<'_>,
		_ocsp_response: &[u8],
		_now: UnixTime,
	) -> Result<ServerCertVerified, rustls::Error> {
		Ok(ServerCertVerified::assertion())
	}

	fn verify_tls12_signature(
		&self,
		message: &[u8],
		cert: &CertificateDer<'_>,
		dss: &DigitallySignedStruct,
	) -> Result<HandshakeSignatureValid, rustls::Error> {
		rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0)
	}

	fn verify_tls13_signature(
		&self,
		message: &[u8],
		cert: &CertificateDer<'_>,
		dss: &DigitallySignedStruct,
	) -> Result<HandshakeSignatureValid, rustls::Error> {
		rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0)
	}

	fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
		self.0.supported_schemes()
	}
}

#[allow(deprecated, reason = "ring has no post-quantum key exchange; this is a database link, not a browser")]
fn tls_connector() -> MakeRustlsConnect {
	let provider: Arc<CryptoProvider> = Arc::new(rustls::crypto::ring::default_provider());
	let verifier = Arc::new(NoVerify(provider.signature_verification_algorithms));
	let config = ClientConfig::builder_with_provider(provider)
		.with_safe_default_protocol_versions()
		.expect("ring supports the default protocol versions")
		.dangerous()
		.with_custom_certificate_verifier(verifier)
		.with_no_client_auth();
	MakeRustlsConnect::new(config)
}

/// Connects to `target`, to its [`Target::database`]. `password` is tried as given; `None` connects without one.
pub fn connect(target: &Target, password: Option<&str>) -> Result<PgDriver, DbError> {
	let conn = &target.connection;
	let (host, port) = target.dial();
	let mut cfg = Config::new();
	cfg.host(host)
		.port(port)
		.user(&conn.user)
		.dbname(target.database())
		.application_name("tern-db")
		.connect_timeout(Duration::from_secs(10));
	if let Some(pw) = password {
		cfg.password(pw);
	}
	if conn.read_only {
		// The session default: a second line of defence behind the per-statement READ ONLY transaction.
		cfg.options("-c default_transaction_read_only=on");
	}
	let (client, tls) = match target.sslmode() {
		SslMode::Disable => (cfg.ssl_mode(postgres::config::SslMode::Disable).connect(NoTls), None),
		mode => {
			cfg.ssl_mode(if mode == SslMode::Require {
				postgres::config::SslMode::Require
			} else {
				postgres::config::SslMode::Prefer
			});
			let tls = tls_connector();
			(cfg.connect(tls.clone()), Some(tls))
		}
	};
	let mut client = client.map_err(|e| db_error(&e))?;
	let first = client
		.query_one("SELECT current_setting('server_version'), current_database()::text", &[])
		.map_err(|e| db_error(&e))?;
	let (version, database) = (first.get::<_, String>(0), first.get::<_, String>(1));
	let version = format!("PostgreSQL {}", version.split_whitespace().next().unwrap_or(&version));
	Ok(PgDriver { client, version, database, tls })
}

/// Flattens an error and its sources: `error connecting to server: Connection refused (os error 111)`.
fn chain(e: &(dyn StdError + 'static)) -> String {
	let mut out = e.to_string();
	let mut source = e.source();
	while let Some(s) = source {
		let text = s.to_string();
		if !out.contains(&text) {
			out.push_str(": ");
			out.push_str(&text);
		}
		source = s.source();
	}
	out
}

fn db_error(e: &postgres::Error) -> DbError {
	let Some(db) = e.as_db_error() else {
		let message = if e.is_closed() { "the connection was closed".to_owned() } else { chain(e) };
		return DbError::connection(message);
	};
	let code = db.code().code().to_owned();
	DbError::new(ErrorInfo {
		kind: if code == "57014" { ErrorKind::Cancelled } else { ErrorKind::Server },
		severity: db.severity().to_owned(),
		message: db.message().to_owned(),
		detail: db.detail().map(str::to_owned),
		hint: db.hint().map(str::to_owned),
		position: match db.position() {
			Some(ErrorPosition::Original(p)) => Some(*p as usize),
			_ => None,
		},
		context: db.where_().map(str::to_owned),
		state: None,
		procedure: None,
		line: None,
		code,
	})
}

/// One cell's bytes, borrowed from the row.
struct Raw<'a>(&'a [u8]);

impl<'a> FromSql<'a> for Raw<'a> {
	fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn StdError + Sync + Send>> {
		Ok(Self(raw))
	}

	fn accepts(_: &Type) -> bool {
		true
	}
}

fn column_kind(ty: &Type) -> ColumnKind {
	match ty.kind() {
		Kind::Domain(base) => return column_kind(base),
		Kind::Simple => {}
		_ => return ColumnKind::Text,
	}
	match *ty {
		Type::INT2
		| Type::INT4
		| Type::INT8
		| Type::OID
		| Type::FLOAT4
		| Type::FLOAT8
		| Type::NUMERIC
		| Type::MONEY => ColumnKind::Number,
		Type::DATE | Type::TIME | Type::TIMETZ | Type::TIMESTAMP | Type::TIMESTAMPTZ | Type::INTERVAL => {
			ColumnKind::Temporal
		}
		Type::JSON | Type::JSONB => ColumnKind::Json,
		Type::BYTEA => ColumnKind::Binary,
		Type::UUID | Type::INET | Type::CIDR | Type::MACADDR | Type::MACADDR8 | Type::BIT | Type::VARBIT => {
			ColumnKind::Ident
		}
		_ => ColumnKind::Text,
	}
}

fn type_name(ty: &Type) -> String {
	match ty.kind() {
		Kind::Array(elem) => format!("{}[]", elem.name()),
		_ => ty.name().to_owned(),
	}
}

fn decode_row(row: &postgres::Row) -> Vec<Value> {
	decode_range(row, 0..row.len())
}

/// Decodes the columns `range` of a row.
fn decode_range(row: &postgres::Row, range: std::ops::Range<usize>) -> Vec<Value> {
	range
		.map(|i| match row.try_get::<_, Option<Raw<'_>>>(i) {
			Ok(Some(Raw(bytes))) => {
				let ty = row.columns()[i].type_();
				decode(ty, bytes).unwrap_or_else(|_| Value::Unknown(ty.name().to_owned(), bytes.to_vec()))
			}
			Ok(None) => Value::Null,
			Err(_) => Value::Unknown("?".to_owned(), Vec::new()),
		})
		.collect()
}

/// The table every column comes from, with its primary key, when there is exactly one.
fn resolve_source(txn: &mut Transaction<'_>, columns: &[ColumnMeta]) -> Option<SourceTable> {
	let oid = columns.first()?.table_oid?;
	if oid == 0 || columns.iter().any(|c| c.table_oid != Some(oid)) {
		return None;
	}
	let row = txn
		.query_opt(
			"SELECT n.nspname::text, c.relname::text, \
			   COALESCE(ARRAY(SELECT a.attname::text \
			     FROM unnest(i.indkey::int2[]) WITH ORDINALITY AS k(attnum, ord) \
			     JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum \
			     ORDER BY k.ord), ARRAY[]::text[]) \
			 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
			 LEFT JOIN pg_index i ON i.indrelid = c.oid AND i.indisprimary \
			 WHERE c.oid = $1",
			&[&oid],
		)
		.ok()??;
	Some(SourceTable { oid, schema: row.get(0), name: row.get(1), primary_key: row.get(2) })
}

/// The command tag, worked out from the statement text: tokio-postgres reports only a row count.
pub fn command_tag(sql: &str, rows: u64, returns_rows: bool) -> String {
	let words = first_words(sql);
	let first = words.first().map_or("", String::as_str);
	match first {
		"INSERT" => format!("INSERT 0 {rows}"),
		"UPDATE" | "DELETE" | "MERGE" | "COPY" | "FETCH" | "MOVE" => format!("{first} {rows}"),
		"SELECT" | "TABLE" | "VALUES" => format!("SELECT {rows}"),
		"WITH" if returns_rows => format!("SELECT {rows}"),
		"CREATE" | "ALTER" | "DROP" => {
			let rest: Vec<&str> = words[1..]
				.iter()
				.map(String::as_str)
				.skip_while(|w| {
					matches!(
						*w,
						"OR" | "REPLACE"
							| "UNIQUE"
							| "TEMP"
							| "TEMPORARY"
							| "UNLOGGED"
							| "GLOBAL"
							| "LOCAL"
							| "RECURSIVE"
					)
				})
				.collect();
			match rest.first() {
				Some(&"MATERIALIZED") if rest.get(1) == Some(&"VIEW") => format!("{first} MATERIALIZED VIEW"),
				Some(&"FOREIGN") if rest.len() > 1 => format!("{first} FOREIGN {}", rest[1]),
				Some(obj) => format!("{first} {obj}"),
				None => first.to_owned(),
			}
		}
		"" => "EMPTY".to_owned(),
		_ if returns_rows => format!("{first} {rows}"),
		_ => first.to_owned(),
	}
}

/// The leading words of `sql`, uppercased, with comments, parentheses and `;` skipped.
fn first_words(sql: &str) -> Vec<String> {
	let mut s = sql;
	loop {
		s = s.trim_start_matches(|c: char| c.is_whitespace() || c == '(');
		if let Some(rest) = s.strip_prefix("--") {
			s = rest.split_once('\n').map_or("", |(_, r)| r);
		} else if let Some(rest) = s.strip_prefix("/*") {
			s = rest.split_once("*/").map_or("", |(_, r)| r);
		} else {
			break;
		}
	}
	s.split(|c: char| !c.is_alphanumeric() && c != '_')
		.filter(|w| !w.is_empty())
		.take(6)
		.map(str::to_uppercase)
		.collect()
}

impl PgDriver {
	fn run(&mut self, req: &Request, sink: &mut dyn Sink) -> Result<Completed, DbError> {
		let mut txn = self.client.build_transaction().read_only(req.read_only).start().map_err(|e| db_error(&e))?;
		let stmt = txn.prepare(&req.sql).map_err(|e| db_error(&e))?;
		if !stmt.params().is_empty() {
			return Err(DbError::client(format!(
				"the statement takes {} parameter(s) ($1…); bind parameters are not supported",
				stmt.params().len()
			)));
		}
		let columns: Vec<ColumnMeta> = stmt
			.columns()
			.iter()
			.map(|c| ColumnMeta {
				name: c.name().to_owned(),
				type_name: type_name(c.type_()),
				kind: column_kind(c.type_()),
				table_oid: c.table_oid(),
				column_id: c.column_id(),
			})
			.collect();
		let returns_rows = !columns.is_empty();
		let source = if returns_rows { resolve_source(&mut txn, &columns) } else { None };
		sink.shape(&Shape { columns, source });
		if !returns_rows {
			let affected = txn.execute(&stmt, &[]).map_err(|e| db_error(&e))?;
			txn.commit().map_err(|e| db_error(&e))?;
			return Ok(Completed { command: command_tag(&req.sql, affected, false), rows: affected, database: None });
		}
		let portal = txn.bind(&stmt, &[]).map_err(|e| db_error(&e))?;
		let max = i32::try_from(req.page_size).unwrap_or(i32::MAX);
		let mut total = 0u64;
		loop {
			let mut rows = Vec::with_capacity(req.page_size.min(4096));
			let mut it = txn.query_portal_raw(&portal, max).map_err(|e| db_error(&e))?;
			while let Some(row) = it.next().map_err(|e| db_error(&e))? {
				rows.push(decode_row(&row));
			}
			// A completed portal reports its row count; a suspended one (more rows to come) does not.
			let done = it.rows_affected().is_some();
			drop(it);
			total += rows.len() as u64;
			let command = command_tag(&req.sql, total, true);
			let follow = sink.page(Page { rows, done, command: command.clone() });
			if done || follow == Follow::Stop {
				txn.commit().map_err(|e| db_error(&e))?;
				return Ok(Completed { command, rows: total, database: None });
			}
		}
	}
}

impl Driver for PgDriver {
	fn server_version(&self) -> &str {
		&self.version
	}

	fn canceller(&self) -> Box<dyn Canceller> {
		Box::new(PgCanceller { token: self.client.cancel_token(), tls: self.tls.clone() })
	}

	fn execute(&mut self, request: &Request, sink: &mut dyn Sink) -> Result<Completed, DbError> {
		self.run(request, sink)
	}

	fn load_catalog(&mut self, _database: Option<&str>, scope: &Scope) -> Result<Catalog, DbError> {
		load_catalog(&mut self.client, scope)
	}

	fn list_databases(&mut self) -> Result<DatabaseList, DbError> {
		list_databases(&mut self.client)
	}

	fn list_schemas(&mut self, _database: Option<&str>) -> Result<Vec<SchemaName>, DbError> {
		list_schemas(&mut self.client)
	}

	fn describe_table(&mut self, oid: u32) -> Result<TableInfo, DbError> {
		self.describe(oid)
	}

	fn read_row(&mut self, table: &TableInfo, cols: &[usize], key: &[String]) -> Edited<Option<RowData>> {
		self.read_one(table, cols, key)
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
		self.update_one(table, cols, key, xmin, changes, write)
	}

	fn insert_row(
		&mut self,
		table: &TableInfo,
		cols: &[usize],
		values: &[(usize, Option<String>)],
		write: bool,
	) -> Edited<RowData> {
		self.insert_one(table, cols, values, write)
	}

	fn delete_row(&mut self, table: &TableInfo, key: &[String], xmin: &str, write: bool) -> Edited<bool> {
		self.delete_one(table, key, xmin, write)
	}

	fn export_csv(
		&mut self,
		sql: &str,
		out: &mut dyn std::io::Write,
		progress: &mut dyn FnMut(Progress) -> bool,
	) -> Result<ExportDone, DbError> {
		use std::io::Read;
		let canceller = self.canceller();
		// Always READ ONLY: re-running the person's statement must never write, whatever the connection allows.
		let mut txn = self.client.build_transaction().read_only(true).start().map_err(|e| db_error(&e))?;
		let mut reader =
			txn.copy_out(&format!("COPY ({sql}) TO STDOUT WITH (FORMAT csv, HEADER)")).map_err(|e| db_error(&e))?;
		let mut buf = vec![0u8; 64 * 1024];
		let mut counter = CsvRows::default();
		let (mut bytes, mut cancelled) = (0u64, false);
		loop {
			let n = reader.read(&mut buf).map_err(|e| DbError::connection(e.to_string()))?;
			if n == 0 {
				break;
			}
			out.write_all(&buf[..n]).map_err(|e| DbError::client(format!("cannot write the file: {e}")))?;
			bytes += n as u64;
			counter.feed(&buf[..n]);
			if !progress(Progress { bytes, rows: counter.data_rows() }) {
				cancelled = true;
				// Dropping the reader would read the rest of the result first, which for a big table is as long as
				// the export itself; the server is told to stop instead.
				let _ = canceller.cancel();
				break;
			}
		}
		drop(reader);
		if cancelled {
			// Dropping the transaction abandons the COPY; the connection is not used again.
			return Ok(ExportDone { bytes, rows: counter.data_rows(), cancelled });
		}
		txn.commit().map_err(|e| db_error(&e))?;
		out.flush().map_err(|e| DbError::client(format!("cannot write the file: {e}")))?;
		Ok(ExportDone { bytes, rows: counter.data_rows(), cancelled })
	}
}

/// Counts CSV records: a newline ends one unless it is inside quotes. (A doubled quote inside a quoted field
/// toggles twice, so it leaves the state alone.)
#[derive(Default)]
pub struct CsvRows {
	in_quotes: bool,
	lines: u64,
}

impl CsvRows {
	/// Reads the next chunk of the stream.
	pub fn feed(&mut self, chunk: &[u8]) {
		for &b in chunk {
			match b {
				b'"' => self.in_quotes = !self.in_quotes,
				b'\n' if !self.in_quotes => self.lines += 1,
				_ => {}
			}
		}
	}

	/// Records seen so far without the header line.
	pub const fn data_rows(&self) -> u64 {
		self.lines.saturating_sub(1)
	}
}

fn relkind(c: &str) -> Option<RelKind> {
	match c {
		"r" | "p" => Some(RelKind::Table),
		"v" => Some(RelKind::View),
		"m" => Some(RelKind::Matview),
		"f" => Some(RelKind::Foreign),
		_ => None,
	}
}

/// Which schemas a statement over `pg_namespace n` covers: the ones `scope` names, else every one that is not
/// PostgreSQL's own (`pg_catalog`, `information_schema`), or with `system` every one but toast and temporary schemas.
fn namespace_filter(scope: &Scope) -> String {
	if let Some(list) = scope.sql_list(false) {
		format!("n.nspname IN ({list})")
	} else if scope.system {
		"n.nspname NOT LIKE 'pg\\_toast%' AND n.nspname NOT LIKE 'pg\\_temp%'".to_owned()
	} else {
		"n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'".to_owned()
	}
}

fn is_system_schema(name: &str) -> bool {
	name == "information_schema" || name.starts_with("pg_")
}

/// Every database the role can connect to, which is what it can open from the sidebar: templates are never listed, and
/// one that refuses connections or this role could not log in to would only fail when opened. The one this session is
/// in is always there. The privilege is asked by OID: by name it raises an error for a database dropped after the
/// query began, by OID it answers NULL. PostgreSQL has no databases of its own to set apart.
fn list_databases(client: &mut Client) -> Result<DatabaseList, DbError> {
	let e = |e: postgres::Error| db_error(&e);
	let current: String = client.query_one("SELECT current_database()::text", &[]).map_err(e)?.get(0);
	let databases = client
		.query(
			"SELECT datname::text FROM pg_database \
			 WHERE (NOT datistemplate AND datallowconn AND has_database_privilege(oid, 'CONNECT')) \
			   OR datname = current_database() ORDER BY 1",
			&[],
		)
		.map_err(e)?
		.iter()
		.map(|r| DatabaseName { name: r.get(0), system: false })
		.collect();
	Ok(DatabaseList { current, databases })
}

/// The schemas of this session's database, toast and temporary ones left out, the engine's own marked.
fn list_schemas(client: &mut Client) -> Result<Vec<SchemaName>, DbError> {
	Ok(client
		.query(
			"SELECT nspname::text FROM pg_namespace WHERE nspname NOT LIKE 'pg\\_toast%' AND nspname NOT LIKE 'pg\\_temp%' ORDER BY 1",
			&[],
		)
		.map_err(|e| db_error(&e))?
		.iter()
		.map(|r| {
			let name: String = r.get(0);
			SchemaName { system: is_system_schema(&name), name }
		})
		.collect())
}

/// Reads the schemas `scope` covers, with their relations, columns and indexes, in four catalog queries.
fn load_catalog(client: &mut Client, scope: &Scope) -> Result<Catalog, DbError> {
	let e = |e: postgres::Error| db_error(&e);
	let hide = namespace_filter(scope);
	let mut schemas: Vec<Schema> = client
		.query(&format!("SELECT n.nspname::text FROM pg_namespace n WHERE {hide} ORDER BY 1"), &[])
		.map_err(e)?
		.iter()
		.map(|r| {
			let name: String = r.get(0);
			Schema { system: is_system_schema(&name), name, relations: Vec::new() }
		})
		.collect();
	let rel_rows = client
		.query(
			&format!(
				"SELECT c.oid::bigint, n.nspname::text, c.relname::text, c.relkind::text \
				 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
				 WHERE c.relkind IN ('r','p','v','m','f') AND {hide} ORDER BY 2, 3"
			),
			&[],
		)
		.map_err(e)?;
	let mut by_oid: std::collections::HashMap<i64, (usize, usize)> = std::collections::HashMap::new();
	for r in &rel_rows {
		let (oid, schema, name, kind): (i64, String, String, String) = (r.get(0), r.get(1), r.get(2), r.get(3));
		let (Some(kind), Some(si)) = (relkind(&kind), schemas.iter().position(|s| s.name == schema)) else { continue };
		schemas[si].relations.push(Relation { name, kind, columns: Vec::new(), indexes: Vec::new() });
		by_oid.insert(oid, (si, schemas[si].relations.len() - 1));
	}
	let col_rows = client
		.query(
			&format!(
				"SELECT a.attrelid::bigint, a.attname::text, format_type(a.atttypid, a.atttypmod), a.attnotnull, \
				   pg_get_expr(d.adbin, d.adrelid), COALESCE(a.attnum = ANY(pk.indkey::int2[]), false) \
				 FROM pg_attribute a \
				 JOIN pg_class c ON c.oid = a.attrelid \
				 JOIN pg_namespace n ON n.oid = c.relnamespace \
				 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
				 LEFT JOIN pg_index pk ON pk.indrelid = a.attrelid AND pk.indisprimary \
				 WHERE a.attnum > 0 AND NOT a.attisdropped AND c.relkind IN ('r','p','v','m','f') AND {hide} \
				 ORDER BY a.attrelid, a.attnum"
			),
			&[],
		)
		.map_err(e)?;
	for r in &col_rows {
		let oid: i64 = r.get(0);
		if let Some(&(si, ri)) = by_oid.get(&oid) {
			schemas[si].relations[ri].columns.push(Column {
				name: r.get(1),
				type_name: r.get(2),
				not_null: r.get(3),
				default: r.get(4),
				pk: r.get(5),
			});
		}
	}
	let idx_rows = client
		.query(
			&format!(
				"SELECT i.indrelid::bigint, ic.relname::text, i.indisunique, i.indisprimary, \
				   pg_get_indexdef(i.indexrelid) \
				 FROM pg_index i \
				 JOIN pg_class ic ON ic.oid = i.indexrelid \
				 JOIN pg_class c ON c.oid = i.indrelid \
				 JOIN pg_namespace n ON n.oid = c.relnamespace \
				 WHERE c.relkind IN ('r','p','m') AND {hide} ORDER BY 1, 2"
			),
			&[],
		)
		.map_err(e)?;
	for r in &idx_rows {
		let oid: i64 = r.get(0);
		// NULL: the index was dropped after the query began (`pg_get_indexdef` looks it up afresh).
		let Some(def) = r.get::<_, Option<String>>(4) else { continue };
		if let Some(&(si, ri)) = by_oid.get(&oid) {
			schemas[si].relations[ri].indexes.push(Index {
				name: r.get(1),
				unique: r.get(2),
				primary: r.get(3),
				def: def.split_once(" USING ").map_or(def.clone(), |(_, rest)| rest.to_owned()),
			});
		}
	}
	let here = client.query_one("SELECT current_database()::text, current_schemas(false)::text[]", &[]).map_err(e)?;
	Ok(Catalog { dialect: Dialect::Postgres, database: Some(here.get(0)), schemas, search_path: here.get(1) })
}

struct PgCanceller {
	token: CancelToken,
	tls: Option<MakeRustlsConnect>,
}

impl Canceller for PgCanceller {
	fn cancel(&self) -> Result<(), DbError> {
		match &self.tls {
			Some(tls) => self.token.cancel_query(tls.clone()),
			None => self.token.cancel_query(NoTls),
		}
		.map_err(|e| db_error(&e))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn command_tags_follow_the_server_for_the_common_statements() {
		assert_eq!(command_tag("select 1", 1, true), "SELECT 1");
		assert_eq!(command_tag("  -- hi\n (select 2)", 5, true), "SELECT 5");
		assert_eq!(command_tag("INSERT INTO t VALUES (1)", 1, false), "INSERT 0 1");
		assert_eq!(command_tag("update t set a=1", 3, false), "UPDATE 3");
		assert_eq!(command_tag("/* c */ delete from t", 0, false), "DELETE 0");
		assert_eq!(command_tag("create table t(a int)", 0, false), "CREATE TABLE");
		assert_eq!(command_tag("CREATE OR REPLACE FUNCTION f() ...", 0, false), "CREATE FUNCTION");
		assert_eq!(command_tag("create unique index i on t(a)", 0, false), "CREATE INDEX");
		assert_eq!(command_tag("create materialized view v as select 1", 0, false), "CREATE MATERIALIZED VIEW");
		assert_eq!(command_tag("drop table t", 0, false), "DROP TABLE");
		assert_eq!(command_tag("with x as (select 1) select * from x", 1, true), "SELECT 1");
		assert_eq!(command_tag("set search_path = a", 0, false), "SET");
		assert_eq!(command_tag("   ", 0, false), "EMPTY");
	}

	#[test]
	fn column_kinds_drive_alignment() {
		assert_eq!(column_kind(&Type::INT8), ColumnKind::Number);
		assert_eq!(column_kind(&Type::NUMERIC), ColumnKind::Number);
		assert_eq!(column_kind(&Type::TIMESTAMPTZ), ColumnKind::Temporal);
		assert_eq!(column_kind(&Type::JSONB), ColumnKind::Json);
		assert_eq!(column_kind(&Type::TEXT), ColumnKind::Text);
		assert_eq!(column_kind(&Type::INT4_ARRAY), ColumnKind::Text);
		assert_eq!(type_name(&Type::INT4_ARRAY), "int4[]");
	}
}
