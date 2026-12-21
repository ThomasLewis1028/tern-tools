//! The SQLite driver: `rusqlite` with the SQLite library built in, so the binary needs nothing installed.
//!
//! A SQLite database is a file, so there is no server, login, tunnel or password; a connection is one handle on the
//! file and several handles (the console, the catalog thread, the editing thread, an export) can be open at once.
//! SQLite has no READ ONLY transaction, but it has `PRAGMA query_only`, which the engine enforces: it is set before
//! every statement from the request, so a read-only connection cannot write whatever the statement says, and it is
//! lifted for the session by the same "Allow writes" that lifts it elsewhere.
//!
//! A statement's rows are read to a page and a little more, so the read lock the open statement holds is not kept while
//! the person looks at the result (the worker asks for the whole display cap in one page).
//!
//! The one database of a connection is shown under the file's name, with one schema, `main`. `ATTACH`ed files work in
//! the console's own session; the catalog and editing connections are separate handles and do not see them.
//!
//! A table is identified across handles by its row in `sqlite_schema` (`rowid`), which stands in for PostgreSQL's OID.
//! A row is matched by its key and by a token made of `quote()` of every column, which stands in for `xmin`: the row
//! must still be what it was when it was read (DEC-050).

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use rusqlite::types::{Value as Sql, ValueRef};
use rusqlite::{Connection as Db, ErrorCode, InterruptHandle, OpenFlags, OptionalExtension, Row};

use super::{
	Canceller, ColumnKind, ColumnMeta, Completed, DbError, Driver, Edited, ErrorInfo, ErrorKind, ExportDone, Follow,
	Page, Progress, Request, Shape, Sink, SourceTable, Target,
};
use crate::catalog::{
	Catalog, Column, DatabaseList, DatabaseName, Index, RelKind, Relation, Schema, SchemaName, Scope,
};
use crate::dialect::Dialect;
use crate::edit::{FieldKind, Generated, KeyKind, RowCheck, RowData, TableColumn, TableInfo};
use crate::value::{Value, csv_field};

const D: Dialect = Dialect::Sqlite;

/// How long a statement waits for another program's lock before it fails with "database is locked".
const BUSY: Duration = Duration::from_secs(5);

/// The only schema of a connection's catalog.
const MAIN: &str = "main";

/// An open SQLite file.
pub struct SqliteDriver {
	db: Db,
	version: String,
	/// The file's name: what the sidebar calls the database.
	label: String,
}

/// Opens the file of `target`'s connection. `password` is never used.
pub fn connect(target: &Target, _password: Option<&str>) -> Result<SqliteDriver, DbError> {
	let conn = &target.connection;
	let path = conn.file_path().ok_or_else(|| DbError::client("this connection has no file"))?;
	if path.is_dir() {
		return Err(DbError::connection(format!("{} is a folder, not a database file", path.display())));
	}
	if !path.exists() {
		if !conn.create {
			return Err(DbError::connection(format!(
				"{} does not exist. Set create = true (and read_only = false) to make a new database there.",
				path.display()
			)));
		}
		if !path.parent().is_some_and(Path::is_dir) {
			return Err(DbError::connection(format!("the folder of {} does not exist", path.display())));
		}
	}
	let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
	if conn.create {
		flags |= OpenFlags::SQLITE_OPEN_CREATE;
	}
	// A file the person cannot write (or on read-only media) is still worth reading.
	let db = match Db::open_with_flags(&path, flags) {
		Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::CannotOpen && path.exists() => {
			Db::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
		}
		other => other,
	}
	.map_err(|e| open_error(&e, &path))?;
	db.busy_timeout(BUSY).map_err(|e| open_error(&e, &path))?;
	// The first read of the file: it is what tells a database from any other file.
	db.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(())).map_err(|e| open_error(&e, &path))?;
	let version = format!("SQLite {}", rusqlite::version());
	let label = path.file_name().map_or_else(|| MAIN.to_owned(), |n| n.to_string_lossy().into_owned());
	Ok(SqliteDriver { db, version, label })
}

/// A failure to open the file, worded for the person: it is a connection error, whatever SQLite called it.
fn open_error(e: &rusqlite::Error, path: &Path) -> DbError {
	match e {
		rusqlite::Error::SqliteFailure(f, _) if f.code == ErrorCode::NotADatabase => {
			DbError::connection(format!("{} is not a SQLite database (or is encrypted)", path.display()))
		}
		rusqlite::Error::SqliteFailure(f, _) if f.code == ErrorCode::CannotOpen => {
			DbError::connection(format!("cannot open {}: no permission, or the folder is missing", path.display()))
		}
		other => {
			let mut e = db_error(other, None);
			e.info_mut().kind = ErrorKind::Connection;
			e
		}
	}
}

/// The SQLite name of a result code, for the error's code field.
fn code_name(e: &rusqlite::ffi::Error) -> String {
	// Extended codes worth telling apart: what a constraint failed on.
	let extended = match e.extended_code.get() {
		275 => Some("SQLITE_CONSTRAINT_CHECK"),
		787 => Some("SQLITE_CONSTRAINT_FOREIGNKEY"),
		1299 => Some("SQLITE_CONSTRAINT_NOTNULL"),
		1555 => Some("SQLITE_CONSTRAINT_PRIMARYKEY"),
		2067 => Some("SQLITE_CONSTRAINT_UNIQUE"),
		_ => None,
	};
	if let Some(name) = extended {
		return name.to_owned();
	}
	match e.code {
		ErrorCode::InternalMalfunction => "SQLITE_INTERNAL",
		ErrorCode::PermissionDenied => "SQLITE_PERM",
		ErrorCode::OperationAborted => "SQLITE_ABORT",
		ErrorCode::DatabaseBusy => "SQLITE_BUSY",
		ErrorCode::DatabaseLocked => "SQLITE_LOCKED",
		ErrorCode::OutOfMemory => "SQLITE_NOMEM",
		ErrorCode::ReadOnly => "SQLITE_READONLY",
		ErrorCode::OperationInterrupted => "SQLITE_INTERRUPT",
		ErrorCode::SystemIoFailure => "SQLITE_IOERR",
		ErrorCode::DatabaseCorrupt => "SQLITE_CORRUPT",
		ErrorCode::NotFound => "SQLITE_NOTFOUND",
		ErrorCode::DiskFull => "SQLITE_FULL",
		ErrorCode::CannotOpen => "SQLITE_CANTOPEN",
		ErrorCode::FileLockingProtocolFailed => "SQLITE_PROTOCOL",
		ErrorCode::SchemaChanged => "SQLITE_SCHEMA",
		ErrorCode::TooBig => "SQLITE_TOOBIG",
		ErrorCode::ConstraintViolation => "SQLITE_CONSTRAINT",
		ErrorCode::TypeMismatch => "SQLITE_MISMATCH",
		ErrorCode::ApiMisuse => "SQLITE_MISUSE",
		ErrorCode::NoLargeFileSupport => "SQLITE_NOLFS",
		ErrorCode::AuthorizationForStatementDenied => "SQLITE_AUTH",
		ErrorCode::ParameterOutOfRange => "SQLITE_RANGE",
		ErrorCode::NotADatabase => "SQLITE_NOTADB",
		ErrorCode::Unknown => "SQLITE_ERROR",
		_ => "SQLITE_ERROR",
	}
	.to_owned()
}

/// A SQLite failure as the app shows it. `sql` is the statement, to turn a byte offset into a character position.
fn db_error(e: &rusqlite::Error, sql: Option<&str>) -> DbError {
	let (failure, message, offset) = match e {
		rusqlite::Error::SqliteFailure(f, m) => (Some(*f), m.clone().unwrap_or_else(|| e.to_string()), None),
		rusqlite::Error::SqlInputError { error, msg, offset, .. } => (Some(*error), msg.clone(), Some(*offset)),
		other => return DbError::client(other.to_string()),
	};
	let Some(f) = failure else { return DbError::client(message) };
	let hint = match f.code {
		ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => {
			Some("Another program has the file locked for writing. Try again when it is done.")
		}
		ErrorCode::ReadOnly => Some(
			"This connection is read-only: \"Allow writes this session\" lifts it, or the file may not be writable.",
		),
		_ => None,
	};
	let position = match (offset, sql) {
		(Some(at), Some(sql)) if at >= 0 => Some(sql.char_indices().take_while(|(i, _)| *i < at as usize).count() + 1),
		_ => None,
	};
	DbError::new(ErrorInfo {
		kind: if f.code == ErrorCode::OperationInterrupted { ErrorKind::Cancelled } else { ErrorKind::Server },
		code: code_name(&f),
		severity: "ERROR".to_owned(),
		message,
		detail: None,
		hint: hint.map(str::to_owned),
		position,
		context: None,
		state: None,
		procedure: None,
		line: None,
	})
}

fn err(e: &rusqlite::Error) -> DbError {
	db_error(e, None)
}

/// Cancels by interrupting the handle's running statement.
struct SqliteCanceller(InterruptHandle);

impl Canceller for SqliteCanceller {
	fn cancel(&self) -> Result<(), DbError> {
		self.0.interrupt();
		Ok(())
	}
}

// ---- declared types ---------------------------------------------------------------------------------------------

/// What a declared column type means here: SQLite's own affinity rules, with the names people give dates, flags and
/// JSON told apart because they decide how a column is drawn and edited. The declared type never limits what a column
/// holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
	Integer,
	Text,
	Blob,
	Real,
	Numeric,
	Bool,
	Date,
	Time,
	Timestamp,
	Json,
	/// No declared type, as an expression's column.
	None,
}

fn class_of(decl: &str) -> Class {
	let u = decl.to_ascii_uppercase();
	let has = |s: &str| u.contains(s);
	if u.trim().is_empty() {
		Class::None
	} else if has("BOOL") {
		Class::Bool
	} else if has("DATETIME") || has("TIMESTAMP") {
		Class::Timestamp
	} else if has("DATE") {
		Class::Date
	} else if has("TIME") {
		Class::Time
	} else if has("JSON") {
		Class::Json
	} else if has("INT") {
		Class::Integer
	} else if has("CHAR") || has("CLOB") || has("TEXT") {
		Class::Text
	} else if has("BLOB") {
		Class::Blob
	} else if has("REAL") || has("FLOA") || has("DOUB") {
		Class::Real
	} else {
		Class::Numeric
	}
}

fn column_kind(c: Class) -> ColumnKind {
	match c {
		Class::Integer | Class::Real | Class::Numeric | Class::Bool => ColumnKind::Number,
		Class::Date | Class::Time | Class::Timestamp => ColumnKind::Temporal,
		Class::Json => ColumnKind::Json,
		Class::Blob => ColumnKind::Binary,
		Class::Text | Class::None => ColumnKind::Text,
	}
}

fn field_kind(c: Class) -> FieldKind {
	match c {
		Class::Integer => FieldKind::Integer(64),
		Class::Real => FieldKind::Float,
		Class::Numeric => FieldKind::Numeric,
		Class::Bool => FieldKind::Bool,
		Class::Date => FieldKind::Date,
		Class::Time => FieldKind::Time,
		Class::Timestamp => FieldKind::Timestamp,
		Class::Json => FieldKind::Json,
		Class::Text | Class::Blob | Class::None => FieldKind::Text,
	}
}

/// A cell as a [`Value`]. The class only adds flavour (a flag, a date, JSON) to a value that is already text or a whole
/// number: what the file holds is what is shown.
fn value_of(v: ValueRef<'_>, class: Class) -> Value {
	match v {
		ValueRef::Null => Value::Null,
		ValueRef::Integer(n) if class == Class::Bool && (n == 0 || n == 1) => Value::Bool(n == 1),
		ValueRef::Integer(n) => Value::Int(n),
		ValueRef::Real(f) => Value::Float(f),
		ValueRef::Text(t) => {
			let s = String::from_utf8_lossy(t).into_owned();
			match class {
				Class::Date | Class::Time | Class::Timestamp => Value::Temporal(s),
				Class::Json => Value::Json(s),
				_ => Value::Text(s),
			}
		}
		ValueRef::Blob(b) => Value::Bytes(b.to_vec()),
	}
}

// ---- running statements -----------------------------------------------------------------------------------------

/// The command tag of a statement: `SELECT 3`, `INSERT 1`, `CREATE TABLE`.
fn command_tag(sql: &str, rows: u64, returns_rows: bool) -> String {
	let words = crate::sqlsplit::leading_words(D, sql, 3);
	let first = words.first().map_or("", String::as_str);
	match first {
		"" => "EMPTY".to_owned(),
		"INSERT" | "UPDATE" | "DELETE" | "REPLACE" => format!("{first} {rows}"),
		"SELECT" | "VALUES" | "WITH" | "PRAGMA" | "EXPLAIN" => format!("SELECT {rows}"),
		"CREATE" | "DROP" | "ALTER" => {
			let rest: Vec<&str> = words[1..]
				.iter()
				.map(String::as_str)
				.skip_while(|w| matches!(*w, "UNIQUE" | "TEMP" | "TEMPORARY" | "VIRTUAL"))
				.collect();
			rest.first().map_or_else(|| first.to_owned(), |obj| format!("{first} {obj}"))
		}
		_ if returns_rows => format!("{first} {rows}"),
		_ => first.to_owned(),
	}
}

/// A table's columns by attribute number and name, and the names of its primary key.
type Columns = (Vec<(i16, String)>, Vec<String>);

/// A result column's table id and attribute number, as [`ColumnMeta`] holds them.
type Ids = (Option<u32>, Option<i16>);

/// Where a result column comes from: the table of the database it was read from, and the column in it.
struct Origin {
	database: String,
	table: String,
	column: String,
}

impl SqliteDriver {
	/// Makes the engine refuse writes (`on`) or allow them.
	fn query_only(&self, on: bool) -> Result<(), DbError> {
		self.db
			.execute_batch(if on { "PRAGMA query_only = ON" } else { "PRAGMA query_only = OFF" })
			.map_err(|e| err(&e))
	}

	/// The `sqlite_schema` row of a table or view of `main`: its id, and whether it is a view.
	fn relation(&self, name: &str) -> Option<(u32, bool)> {
		self.db
			.query_row(
				"SELECT rowid, type = 'view' FROM main.sqlite_schema \
				 WHERE type IN ('table', 'view') AND name = ?1 COLLATE NOCASE",
				[name],
				|r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)),
			)
			.optional()
			.ok()
			.flatten()
			.and_then(|(id, view)| u32::try_from(id).ok().map(|id| (id, view)))
	}

	/// The columns of a relation of `main` by attribute number (`cid + 1`) and name, with the primary key's column names.
	fn columns_of(&self, table: &str) -> Result<Columns, DbError> {
		let mut stmt = self
			.db
			.prepare("SELECT cid, name, pk FROM pragma_table_xinfo(?1, 'main') ORDER BY cid")
			.map_err(|e| err(&e))?;
		let rows = stmt
			.query_map([table], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))
			.map_err(|e| err(&e))?;
		let (mut cols, mut pk) = (Vec::new(), Vec::new());
		for row in rows {
			let (cid, name, k) = row.map_err(|e| err(&e))?;
			cols.push((i16::try_from(cid + 1).unwrap_or(i16::MAX), name.clone()));
			if k > 0 {
				pk.push((k, name));
			}
		}
		pk.sort();
		Ok((cols, pk.into_iter().map(|(_, n)| n).collect()))
	}

	/// The one table a result is read from, when it is. A column that comes from a view is the view's, and a view
	/// is never editable: SQLite reports the table behind it, so the statement's own `FROM` decides.
	fn resolve(&self, sql: &str, origins: &[Option<Origin>]) -> (Vec<Ids>, Option<SourceTable>) {
		let none = vec![(None, None); origins.len()];
		let Some(Some(first)) = origins.first() else { return (none, None) };
		let same = |o: &Option<Origin>| {
			o.as_ref().is_some_and(|o| o.database == MAIN && o.table.eq_ignore_ascii_case(&first.table))
		};
		if first.database != MAIN || !origins.iter().all(same) {
			return (none, None);
		}
		let from = from_relation(sql);
		if let Some(name) = from.filter(|n| !n.eq_ignore_ascii_case(&first.table))
			&& let Some((oid, true)) = self.relation(&name)
		{
			let source = SourceTable { oid, schema: MAIN.to_owned(), name, primary_key: Vec::new() };
			return (vec![(Some(oid), None); origins.len()], Some(source));
		}
		let Some((oid, _)) = self.relation(&first.table) else { return (none, None) };
		let Ok((cols, pk)) = self.columns_of(&first.table) else { return (none, None) };
		let alias = rowid_alias(cols.iter().map(|(_, n)| n.as_str()));
		let ids = origins
			.iter()
			.map(|o| {
				let name = o.as_ref().map_or("", |o| o.column.as_str());
				// A table with a column called `rowid` has its row id under another name, but SQLite reports the
				// origin of both as `rowid`: the real column wins, and the row id is then not found in the result.
				let id = cols.iter().find(|(_, c)| c.eq_ignore_ascii_case(name)).map(|(i, _)| *i);
				let id = id.or_else(|| alias.filter(|a| a.eq_ignore_ascii_case(name)).map(|_| ROWID_ATTNUM));
				(Some(oid), id)
			})
			.collect();
		(ids, Some(SourceTable { oid, schema: MAIN.to_owned(), name: first.table.clone(), primary_key: pk }))
	}

	fn run(&mut self, req: &Request, sink: &mut dyn Sink) -> Result<Completed, DbError> {
		self.query_only(req.read_only)?;
		let mut stmt = match self.db.prepare(&req.sql) {
			Ok(s) => s,
			Err(rusqlite::Error::Empty) => {
				return Ok(Completed { command: "EMPTY".to_owned(), rows: 0, database: None });
			}
			Err(rusqlite::Error::MultipleStatement) => {
				return Err(DbError::client("one statement at a time: end it with a `;` and run the next separately"));
			}
			Err(e) => return Err(db_error(&e, Some(&req.sql))),
		};
		if stmt.parameter_count() > 0 {
			return Err(DbError::client(format!(
				"the statement takes {} parameter(s) (?, :name…); bind parameters are not supported",
				stmt.parameter_count()
			)));
		}
		let count = stmt.column_count();
		let before = self.db.total_changes();
		if count == 0 {
			stmt.execute([]).map_err(|e| db_error(&e, Some(&req.sql)))?;
			let changed = self.db.total_changes().saturating_sub(before);
			return Ok(Completed { command: command_tag(&req.sql, changed, false), rows: changed, database: None });
		}
		let classes: Vec<Class> = stmt.columns().map(|c| c.decl_type().map_or(Class::None, class_of)).collect();
		let origins: Vec<Option<Origin>> = stmt
			.columns_with_metadata()
			.map(|m| match (m.database_name(), m.table_name(), m.origin_name()) {
				(Some(d), Some(t), Some(c)) => {
					Some(Origin { database: d.to_owned(), table: t.to_owned(), column: c.to_owned() })
				}
				_ => None,
			})
			.collect();
		let (ids, source) = self.resolve(&req.sql, &origins);
		let columns: Vec<ColumnMeta> = stmt
			.columns()
			.zip(&classes)
			.zip(ids)
			.map(|((c, class), (table_oid, column_id))| ColumnMeta {
				name: c.name().to_owned(),
				type_name: c.decl_type().unwrap_or_default().to_owned(),
				kind: column_kind(*class),
				table_oid,
				column_id,
			})
			.collect();
		sink.shape(&Shape { columns, source });
		let mut rows = stmt.query([]).map_err(|e| db_error(&e, Some(&req.sql)))?;
		let read = |row: &Row<'_>| -> Result<Vec<Value>, DbError> {
			classes
				.iter()
				.enumerate()
				.map(|(i, class)| row.get_ref(i).map(|v| value_of(v, *class)).map_err(|e| err(&e)))
				.collect()
		};
		let mut pending: Option<Vec<Value>> = None;
		let mut total = 0u64;
		loop {
			let mut page: Vec<Vec<Value>> = Vec::with_capacity(req.page_size.min(4096));
			page.extend(pending.take());
			let mut done = false;
			while page.len() < req.page_size {
				match rows.next().map_err(|e| db_error(&e, Some(&req.sql)))? {
					Some(row) => page.push(read(row)?),
					None => {
						done = true;
						break;
					}
				}
			}
			if !done {
				// One more row tells whether the cursor is exhausted; it is the first of the next page.
				match rows.next().map_err(|e| db_error(&e, Some(&req.sql)))? {
					Some(row) => pending = Some(read(row)?),
					None => done = true,
				}
			}
			total += page.len() as u64;
			let command = command_tag(&req.sql, total, true);
			let follow = sink.page(Page { rows: page, done, command: command.clone() });
			if done || follow == Follow::Stop {
				return Ok(Completed { command, rows: total, database: None });
			}
		}
	}
}

/// The relation a statement reads from: the name after its first `FROM`, schema qualifier dropped. A result that is not
/// one table's is refused by the editing rules before this matters.
fn from_relation(sql: &str) -> Option<String> {
	use crate::sqlsplit::{Kind, lex};
	let chars: Vec<char> = sql.chars().collect();
	let tokens: Vec<_> = lex(D, &chars).into_iter().filter(crate::sqlsplit::Token::significant).collect();
	let from = tokens.iter().position(|t| t.kind == Kind::Word && text_of(&chars, t).eq_ignore_ascii_case("from"))?;
	let name = |i: usize| -> Option<String> {
		let t = tokens.get(i)?;
		match t.kind {
			Kind::Word => Some(text_of(&chars, t)),
			Kind::QuotedIdent if t.closed => {
				let inner: String = chars[t.start + 1..t.end - 1].iter().collect();
				Some(match chars[t.start] {
					'"' => inner.replace("\"\"", "\""),
					_ => inner,
				})
			}
			_ => None,
		}
	};
	let dot = |i: usize| tokens.get(i).is_some_and(|t| t.kind == Kind::Punct && chars[t.start] == '.');
	if dot(from + 2) { name(from + 3) } else { name(from + 1) }
}

fn text_of(chars: &[char], t: &crate::sqlsplit::Token) -> String {
	chars[t.start..t.end].iter().collect()
}

/// The attribute number the hidden row id has: negative, like PostgreSQL's system columns.
const ROWID_ATTNUM: i16 = -1;

/// What a table's row id is called: `rowid`, unless a column has taken the name (then `oid`, then `_rowid_`); `None`
/// when all three are taken.
fn rowid_alias<'a>(columns: impl Iterator<Item = &'a str> + Clone) -> Option<&'static str> {
	["rowid", "oid", "_rowid_"].into_iter().find(|a| !columns.clone().any(|c| c.eq_ignore_ascii_case(a)))
}

impl Driver for SqliteDriver {
	fn server_version(&self) -> &str {
		&self.version
	}

	fn canceller(&self) -> Box<dyn Canceller> {
		Box::new(SqliteCanceller(self.db.get_interrupt_handle()))
	}

	fn execute(&mut self, request: &Request, sink: &mut dyn Sink) -> Result<Completed, DbError> {
		self.run(request, sink)
	}

	fn load_catalog(&mut self, _database: Option<&str>, scope: &Scope) -> Result<Catalog, DbError> {
		let mut schemas = Vec::new();
		let wanted = scope.schemas.as_ref().is_none_or(|s| s.iter().any(|n| n.eq_ignore_ascii_case(MAIN)));
		if wanted {
			schemas.push(self.read_main(scope.system || scope.schemas.is_some())?);
		}
		Ok(Catalog { dialect: D, database: Some(self.label.clone()), schemas, search_path: vec![MAIN.to_owned()] })
	}

	fn list_databases(&mut self) -> Result<DatabaseList, DbError> {
		Ok(DatabaseList {
			current: self.label.clone(),
			databases: vec![DatabaseName { name: self.label.clone(), system: false }],
		})
	}

	fn list_schemas(&mut self, _database: Option<&str>) -> Result<Vec<SchemaName>, DbError> {
		Ok(vec![SchemaName { name: MAIN.to_owned(), system: false }])
	}

	fn export_csv(
		&mut self,
		sql: &str,
		out: &mut dyn Write,
		progress: &mut dyn FnMut(Progress) -> bool,
	) -> Result<ExportDone, DbError> {
		// Whatever the connection allows, re-running the person's statement must never write.
		self.query_only(true)?;
		let mut stmt = self.db.prepare(sql).map_err(|e| db_error(&e, Some(sql)))?;
		let width = stmt.column_count();
		let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
		for (i, name) in stmt.column_names().enumerate() {
			if i > 0 {
				buf.push(b',');
			}
			csv_field(&Value::Text(name.to_owned()), &mut buf);
		}
		buf.push(b'\n');
		let mut rows = stmt.query([]).map_err(|e| db_error(&e, Some(sql)))?;
		let (mut bytes, mut count, mut cancelled) = (0u64, 0u64, false);
		let write = |out: &mut dyn Write, buf: &mut Vec<u8>, bytes: &mut u64| -> Result<(), DbError> {
			out.write_all(buf).map_err(|e| DbError::client(format!("cannot write the file: {e}")))?;
			*bytes += buf.len() as u64;
			buf.clear();
			Ok(())
		};
		while let Some(row) = rows.next().map_err(|e| db_error(&e, Some(sql)))? {
			for i in 0..width {
				if i > 0 {
					buf.push(b',');
				}
				csv_field(&value_of(row.get_ref(i).map_err(|e| err(&e))?, Class::None), &mut buf);
			}
			buf.push(b'\n');
			count += 1;
			if buf.len() >= 64 * 1024 || count % 200 == 0 {
				write(out, &mut buf, &mut bytes)?;
				if !progress(Progress { bytes, rows: count }) {
					cancelled = true;
					break;
				}
			}
		}
		if !cancelled {
			write(out, &mut buf, &mut bytes)?;
			out.flush().map_err(|e| DbError::client(format!("cannot write the file: {e}")))?;
			let _ = progress(Progress { bytes, rows: count });
		}
		Ok(ExportDone { bytes, rows: count, cancelled })
	}

	fn describe_table(&mut self, oid: u32) -> Result<TableInfo, DbError> {
		self.describe(oid)
	}

	fn read_row(&mut self, table: &TableInfo, cols: &[usize], key: &[String]) -> Edited<Option<RowData>> {
		let sql = read_sql(table, cols);
		let result = self.query_only(true).and_then(|()| {
			let params = key_params(table, key)?;
			self.db
				.query_row(&sql, rusqlite::params_from_iter(params), |r| Ok(row_data(table, cols, r)))
				.optional()
				.map_err(|e| err(&e))?
				.transpose()
		});
		Edited { sql, result }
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
		let sql = update_sql(table, cols, changes);
		let result = self.writable(write).and_then(|()| {
			let mut params: Vec<Sql> =
				changes.iter().map(|(c, v)| param(&table.columns[*c], v.as_deref())).collect::<Result<_, _>>()?;
			params.extend(key_params(table, key)?);
			params.push(Sql::Text(xmin.to_owned()));
			self.db
				.query_row(&sql, rusqlite::params_from_iter(params), |r| Ok(row_data(table, cols, r)))
				.optional()
				.map_err(|e| err(&e))?
				.transpose()
		});
		Edited { sql, result }
	}

	fn insert_row(
		&mut self,
		table: &TableInfo,
		cols: &[usize],
		values: &[(usize, Option<String>)],
		write: bool,
	) -> Edited<RowData> {
		let sql = insert_sql(table, cols, values);
		let result = self.writable(write).and_then(|()| {
			let params: Vec<Sql> =
				values.iter().map(|(c, v)| param(&table.columns[*c], v.as_deref())).collect::<Result<_, _>>()?;
			self.db
				.query_row(&sql, rusqlite::params_from_iter(params), |r| Ok(row_data(table, cols, r)))
				.map_err(|e| err(&e))?
		});
		Edited { sql, result }
	}

	fn delete_row(&mut self, table: &TableInfo, key: &[String], xmin: &str, write: bool) -> Edited<bool> {
		let sql = delete_sql(table);
		let result = self.writable(write).and_then(|()| {
			let mut params = key_params(table, key)?;
			params.push(Sql::Text(xmin.to_owned()));
			self.db.execute(&sql, rusqlite::params_from_iter(params)).map(|n| n > 0).map_err(|e| err(&e))
		});
		Edited { sql, result }
	}
}

// ---- the catalog -----------------------------------------------------------------------------------------------

impl SqliteDriver {
	/// The relations of `main`: tables and views with their columns and indexes, in three queries. SQLite's own tables
	/// (`sqlite_sequence`, `sqlite_stat1`…) are left out unless `system`.
	fn read_main(&self, system: bool) -> Result<Schema, DbError> {
		let hide = if system { "" } else { " AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'" };
		let mut relations: Vec<Relation> = Vec::new();
		let mut at: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
		let mut stmt = self
			.db
			.prepare(&format!(
				"SELECT m.name, m.type FROM main.sqlite_schema m WHERE m.type IN ('table', 'view'){hide} ORDER BY m.name"
			))
			.map_err(|e| err(&e))?;
		let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(|e| err(&e))?;
		for row in rows {
			let (name, kind) = row.map_err(|e| err(&e))?;
			at.insert(name.clone(), relations.len());
			let kind = if kind == "view" { RelKind::View } else { RelKind::Table };
			relations.push(Relation { name, kind, columns: Vec::new(), indexes: Vec::new() });
		}
		let mut stmt = self
			.db
			.prepare(&format!(
				"SELECT m.name, c.name, c.type, c.\"notnull\", c.dflt_value, c.pk \
				 FROM main.sqlite_schema m, pragma_table_info(m.name, 'main') c \
				 WHERE m.type IN ('table', 'view'){hide} ORDER BY m.name, c.cid"
			))
			.map_err(|e| err(&e))?;
		let rows = stmt
			.query_map([], |r| {
				Ok((
					r.get::<_, String>(0)?,
					Column {
						name: r.get(1)?,
						type_name: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
						not_null: r.get::<_, i64>(3)? != 0,
						default: r.get(4)?,
						pk: r.get::<_, i64>(5)? > 0,
					},
				))
			})
			.map_err(|e| err(&e))?;
		for row in rows {
			let (table, column) = row.map_err(|e| err(&e))?;
			if let Some(&i) = at.get(&table) {
				relations[i].columns.push(column);
			}
		}
		let mut stmt = self
			.db
			.prepare(&format!(
				"SELECT m.name, il.name, il.\"unique\", il.origin = 'pk', \
				   (SELECT group_concat(COALESCE(ii.name, '<expression>'), ', ') \
				    FROM (SELECT name FROM pragma_index_info(il.name, 'main') ORDER BY seqno) ii) \
				 FROM main.sqlite_schema m, pragma_index_list(m.name, 'main') il \
				 WHERE m.type = 'table'{hide} ORDER BY m.name, il.seq"
			))
			.map_err(|e| err(&e))?;
		let rows = stmt
			.query_map([], |r| {
				Ok((
					r.get::<_, String>(0)?,
					Index {
						name: r.get(1)?,
						unique: r.get::<_, i64>(2)? != 0,
						primary: r.get::<_, i64>(3)? != 0,
						def: format!("({})", r.get::<_, Option<String>>(4)?.unwrap_or_default()),
					},
				))
			})
			.map_err(|e| err(&e))?;
		for row in rows {
			let (table, index) = row.map_err(|e| err(&e))?;
			if let Some(&i) = at.get(&table) {
				relations[i].indexes.push(index);
			}
		}
		Ok(Schema { name: MAIN.to_owned(), system: false, relations })
	}
}

// ---- row editing -----------------------------------------------------------------------------------------------

/// The refusal of an edit on a read-only session.
fn read_only_refusal() -> DbError {
	DbError::client("This connection is read-only. Allow writes for this session to edit rows.")
}

impl SqliteDriver {
	/// Lets a write through, or refuses it before it is sent.
	fn writable(&self, write: bool) -> Result<(), DbError> {
		if !write {
			return Err(read_only_refusal());
		}
		self.query_only(false)
	}

	/// A table by its id: columns with types and defaults, the key that identifies a row, and how a changed row is
	/// noticed.
	fn describe(&self, oid: u32) -> Result<TableInfo, DbError> {
		let found: Option<(String, String)> = self
			.db
			.query_row(
				"SELECT name, type FROM main.sqlite_schema WHERE rowid = ?1 AND type IN ('table', 'view')",
				[i64::from(oid)],
				|r| Ok((r.get(0)?, r.get(1)?)),
			)
			.optional()
			.map_err(|e| err(&e))?;
		let Some((name, kind)) = found else { return Err(DbError::client("the table no longer exists")) };
		let view = kind == "view";
		// `wr`: a WITHOUT ROWID table has no row id to fall back on.
		let without_rowid: bool = self
			.db
			.query_row("SELECT wr FROM pragma_table_list(?1) WHERE schema = 'main'", [&name], |r| r.get(0))
			.optional()
			.map_err(|e| err(&e))?
			.unwrap_or(false);
		let mut stmt = self
			.db
			.prepare(
				"SELECT cid, name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo(?1, 'main') ORDER BY cid",
			)
			.map_err(|e| err(&e))?;
		struct Raw {
			cid: i64,
			name: String,
			decl: String,
			not_null: bool,
			default: Option<String>,
			pk: i64,
			hidden: i64,
		}
		let raw: Vec<Raw> = stmt
			.query_map([&name], |r| {
				Ok(Raw {
					cid: r.get(0)?,
					name: r.get(1)?,
					decl: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
					not_null: r.get::<_, i64>(3)? != 0,
					default: r.get(4)?,
					pk: r.get(5)?,
					hidden: r.get(6)?,
				})
			})
			.map_err(|e| err(&e))?
			.collect::<Result<_, _>>()
			.map_err(|e| err(&e))?;
		drop(stmt);
		let pk_count = raw.iter().filter(|c| c.pk > 0).count();
		let mut columns: Vec<TableColumn> = raw
			.iter()
			.map(|c| {
				let class = class_of(&c.decl);
				// `INTEGER PRIMARY KEY` is the row id: it takes the next number when none is given.
				let is_alias =
					!without_rowid && pk_count == 1 && c.pk > 0 && c.decl.trim().eq_ignore_ascii_case("integer");
				let generated = if c.hidden >= 2 || c.hidden == 1 || class == Class::Blob {
					Generated::Stored
				} else if is_alias {
					Generated::IdentityDefault
				} else {
					Generated::No
				};
				TableColumn {
					attnum: i16::try_from(c.cid + 1).unwrap_or(i16::MAX),
					name: c.name.clone(),
					type_name: c.decl.clone(),
					type_label: if c.decl.trim().is_empty() { "any".to_owned() } else { c.decl.clone() },
					kind: field_kind(class),
					nullable: !c.not_null && !(without_rowid && c.pk > 0),
					default: c.default.clone(),
					generated,
				}
			})
			.collect();
		let mut key: Vec<usize> = Vec::new();
		let mut key_kind = KeyKind::None;
		if !view {
			let mut pk: Vec<(i64, usize)> =
				raw.iter().enumerate().filter(|(_, c)| c.pk > 0).map(|(i, c)| (c.pk, i)).collect();
			pk.sort_unstable();
			if !pk.is_empty() {
				key = pk.into_iter().map(|(_, i)| i).collect();
				key_kind = KeyKind::Primary;
			} else if let Some(unique) = self.unique_key(&name, &columns)? {
				key = unique;
				key_kind = KeyKind::Unique;
			} else if !without_rowid && let Some(alias) = rowid_alias(columns.iter().map(|c| c.name.as_str())) {
				// Every other table is addressed by its row id, which a result has to ask for: `SELECT rowid, *`.
				columns.push(TableColumn {
					attnum: ROWID_ATTNUM,
					name: alias.to_owned(),
					type_name: "integer".to_owned(),
					type_label: "integer".to_owned(),
					kind: FieldKind::Integer(64),
					nullable: false,
					default: None,
					generated: Generated::Stored,
				});
				key = vec![columns.len() - 1];
				key_kind = KeyKind::Unique;
			}
		}
		Ok(TableInfo {
			oid,
			database: Some(self.label.clone()),
			schema: MAIN.to_owned(),
			name,
			kind: if view { RelKind::View } else { RelKind::Table },
			columns,
			key,
			key_kind,
			check: RowCheck::Values { unchecked: Vec::new() },
		})
	}

	/// The smallest unique index without a `WHERE` whose columns are all NOT NULL columns, as indexes into `columns`.
	fn unique_key(&self, table: &str, columns: &[TableColumn]) -> Result<Option<Vec<usize>>, DbError> {
		let mut stmt = self
			.db
			.prepare("SELECT name FROM pragma_index_list(?1, 'main') WHERE \"unique\" = 1 AND partial = 0 ORDER BY seq")
			.map_err(|e| err(&e))?;
		let indexes: Vec<String> = stmt
			.query_map([table], |r| r.get(0))
			.map_err(|e| err(&e))?
			.collect::<Result<_, _>>()
			.map_err(|e| err(&e))?;
		let mut best: Option<Vec<usize>> = None;
		for index in indexes {
			let mut stmt = self
				.db
				.prepare("SELECT name FROM pragma_index_info(?1, 'main') ORDER BY seqno")
				.map_err(|e| err(&e))?;
			let names: Vec<Option<String>> = stmt
				.query_map([&index], |r| r.get(0))
				.map_err(|e| err(&e))?
				.collect::<Result<_, _>>()
				.map_err(|e| err(&e))?;
			let cols: Option<Vec<usize>> = names
				.iter()
				.map(|n| {
					let n = n.as_deref()?;
					columns.iter().position(|c| c.name.eq_ignore_ascii_case(n) && !c.nullable)
				})
				.collect();
			if let Some(cols) = cols.filter(|c| !c.is_empty())
				&& best.as_ref().is_none_or(|b| cols.len() < b.len())
			{
				best = Some(cols);
			}
		}
		Ok(best)
	}
}

fn q(name: &str) -> String {
	D.quote_ident(name)
}

fn table_ref(t: &TableInfo) -> String {
	D.qualified(MAIN, &t.name)
}

/// A column's reference in a statement: quoted, but the row id by its keyword-free alias.
fn col_ref(c: &TableColumn) -> String {
	q(&c.name)
}

/// The token of a row: `quote()` of every real column, which is the SQL literal of its value, so two rows have the same
/// token only if every column has the same type and value. It stands in for `xmin`.
fn token_expr(t: &TableInfo) -> String {
	let parts: Vec<String> =
		t.columns.iter().filter(|c| c.attnum != ROWID_ATTNUM).map(|c| format!("quote({})", col_ref(c))).collect();
	if parts.is_empty() { "''".to_owned() } else { parts.join(" || ',' || ") }
}

/// What a read returns: the columns, then the token.
fn select_list(t: &TableInfo, cols: &[usize]) -> String {
	let mut out: Vec<String> = cols.iter().map(|&c| col_ref(&t.columns[c])).collect();
	out.push(token_expr(t));
	out.join(", ")
}

/// `"k1" = ?n AND "k2" = ?n+1`, the parameters starting at `first`.
fn key_where(t: &TableInfo, first: usize) -> String {
	t.key
		.iter()
		.enumerate()
		.map(|(i, &c)| format!("{} = ?{}", col_ref(&t.columns[c]), first + i))
		.collect::<Vec<_>>()
		.join(" AND ")
}

fn read_sql(t: &TableInfo, cols: &[usize]) -> String {
	format!("SELECT {} FROM {} WHERE {}", select_list(t, cols), table_ref(t), key_where(t, 1))
}

fn update_sql(t: &TableInfo, cols: &[usize], changes: &[(usize, Option<String>)]) -> String {
	let set = changes
		.iter()
		.enumerate()
		.map(|(i, (c, _))| format!("{} = ?{}", col_ref(&t.columns[*c]), i + 1))
		.collect::<Vec<_>>()
		.join(", ");
	let first_key = changes.len() + 1;
	format!(
		"UPDATE {} SET {set} WHERE {} AND ({}) = ?{} RETURNING {}",
		table_ref(t),
		key_where(t, first_key),
		token_expr(t),
		first_key + t.key.len(),
		select_list(t, cols)
	)
}

fn insert_sql(t: &TableInfo, cols: &[usize], values: &[(usize, Option<String>)]) -> String {
	let out = select_list(t, cols);
	if values.is_empty() {
		return format!("INSERT INTO {} DEFAULT VALUES RETURNING {out}", table_ref(t));
	}
	let names = values.iter().map(|(c, _)| col_ref(&t.columns[*c])).collect::<Vec<_>>().join(", ");
	let params = (1..=values.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(", ");
	format!("INSERT INTO {} ({names}) VALUES ({params}) RETURNING {out}", table_ref(t))
}

fn delete_sql(t: &TableInfo) -> String {
	format!("DELETE FROM {} WHERE {} AND ({}) = ?{}", table_ref(t), key_where(t, 1), token_expr(t), t.key.len() + 1)
}

/// The value to bind for the text of a field: typed for whole numbers, floats and flags, the rest as text for the
/// column's affinity to settle.
fn param(c: &TableColumn, value: Option<&str>) -> Result<Sql, DbError> {
	let Some(v) = value else { return Ok(Sql::Null) };
	let bad = |what: &str| DbError::client(format!("{} is not {what}: {v:?}", c.name));
	Ok(match &c.kind {
		FieldKind::Integer(_) => Sql::Integer(v.trim().parse().map_err(|_| bad("a whole number"))?),
		FieldKind::Float => Sql::Real(v.trim().parse().map_err(|_| bad("a number"))?),
		FieldKind::Bool => Sql::Integer(match v.trim().to_ascii_lowercase().as_str() {
			"t" | "true" | "yes" | "on" | "1" => 1,
			"f" | "false" | "no" | "off" | "0" => 0,
			_ => return Err(bad("true or false")),
		}),
		_ => Sql::Text(v.to_owned()),
	})
}

fn key_params(t: &TableInfo, key: &[String]) -> Result<Vec<Sql>, DbError> {
	t.key.iter().zip(key).map(|(&c, v)| param(&t.columns[c], Some(v))).collect()
}

/// The row a read, update or insert returned: the asked columns as typed values and as text, then the token.
fn row_data(t: &TableInfo, cols: &[usize], row: &Row<'_>) -> Result<RowData, DbError> {
	let mut values = Vec::with_capacity(cols.len());
	for (i, &c) in cols.iter().enumerate() {
		let class = class_of(&t.columns[c].type_name);
		values.push(value_of(row.get_ref(i).map_err(|e| err(&e))?, class));
	}
	let texts = values.iter().map(|v| if *v == Value::Null { None } else { Some(v.display()) }).collect();
	let xmin = row.get::<_, String>(cols.len()).map_err(|e| err(&e))?;
	Ok(RowData { values, texts, xmin })
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_declared_type_is_read_by_sqlites_affinity_rules_with_the_names_people_use_first() {
		assert_eq!(class_of("INTEGER"), Class::Integer);
		assert_eq!(class_of("BIGINT"), Class::Integer);
		assert_eq!(class_of("VARCHAR(40)"), Class::Text);
		assert_eq!(class_of("BLOB"), Class::Blob);
		assert_eq!(class_of("DOUBLE PRECISION"), Class::Real);
		assert_eq!(class_of("DECIMAL(10,2)"), Class::Numeric);
		assert_eq!(class_of("BOOLEAN"), Class::Bool);
		assert_eq!(class_of("DATETIME"), Class::Timestamp);
		assert_eq!(class_of("timestamp"), Class::Timestamp);
		assert_eq!(class_of("DATE"), Class::Date);
		assert_eq!(class_of(""), Class::None);
	}

	#[test]
	fn the_command_tag_names_what_ran() {
		assert_eq!(command_tag("insert into t values (1)", 1, false), "INSERT 1");
		assert_eq!(command_tag("select 1", 4, true), "SELECT 4");
		assert_eq!(command_tag("CREATE UNIQUE INDEX i ON t(a)", 0, false), "CREATE INDEX");
		assert_eq!(command_tag("-- c\nDROP TABLE t", 0, false), "DROP TABLE");
		assert_eq!(command_tag("insert into t values (1) returning a", 1, true), "INSERT 1");
	}

	#[test]
	fn the_from_relation_is_the_name_after_from_without_its_schema() {
		assert_eq!(from_relation("SELECT * FROM v LIMIT 5").as_deref(), Some("v"));
		assert_eq!(from_relation("select a from main.\"My View\" where a = 1").as_deref(), Some("My View"));
		assert_eq!(from_relation("SELECT 1"), None);
	}

	#[test]
	fn the_row_id_takes_a_name_a_column_has_not_taken() {
		assert_eq!(rowid_alias(["a", "b"].into_iter()), Some("rowid"));
		assert_eq!(rowid_alias(["a", "RowId"].into_iter()), Some("oid"));
		assert_eq!(rowid_alias(["rowid", "oid", "_rowid_"].into_iter()), None);
	}
}
