//! Row editing on SQL Server: describing a table, one-row `SELECT`/`UPDATE`/`INSERT`/`DELETE`, and the CSV export.
//!
//! A row is matched by its key **and** by its version (DEC-036). A table with a `rowversion` column matches
//! `WHERE <key> AND [rv] = @old`. A table without one matches on a SHA-256 of every comparable column's value, computed
//! by the server from the row as it is now and compared with the hash taken when the row was read: that is "every
//! comparable original column compared NULL-safely", without shipping the values back and forth. Columns that cannot be
//! compared are named in the card. Values are bound as typed parameters (integers, floats and bits as such, the rest
//! as `nvarchar` and converted in SQL); `OUTPUT inserted.*` returns the row as stored.

use std::io::Write;

use futures_util::StreamExt;
use tiberius::{QueryItem, ToSql};

use super::{CancelState, DbError, Tds, db_error, messages, types};
use crate::catalog::RelKind;
use crate::dialect::Dialect;
use crate::driver::{Edited, ExportDone, Progress, Request};
use crate::edit::{FieldKind, Generated, KeyKind, RowCheck, RowData, TableColumn, TableInfo};
use crate::value::Value;

const D: Dialect = Dialect::TSql;

/// The refusal of an edit on a read-only session.
pub fn read_only_refusal() -> DbError {
	DbError::client("This connection is read-only. Allow writes for this session to edit rows.")
}

/// `[schema].[table]`.
fn table_ref(t: &TableInfo) -> String {
	D.qualified(&t.schema, &t.name)
}

fn q(name: &str) -> String {
	D.quote_ident(name)
}

// ---- types ----------------------------------------------------------------------------------------------------

/// A base type with its length, precision and scale as SQL writes it: `nvarchar(50)`, `decimal(10,2)`, `datetime2(7)`.
pub fn sql_type(base: &str, max_length: i32, precision: i32, scale: i32) -> String {
	let len = |n: i32| if n < 0 { "max".to_owned() } else { n.to_string() };
	match base {
		"char" | "varchar" | "binary" | "varbinary" => format!("{base}({})", len(max_length)),
		"nchar" | "nvarchar" => {
			format!("{base}({})", if max_length < 0 { "max".to_owned() } else { (max_length / 2).to_string() })
		}
		"decimal" | "numeric" => format!("{base}({precision},{scale})"),
		"datetime2" | "datetimeoffset" | "time" => format!("{base}({scale})"),
		_ => base.to_owned(),
	}
}

/// What edits a column of this base type.
pub fn field_kind(base: &str) -> FieldKind {
	match base {
		"bit" => FieldKind::Bool,
		"tinyint" | "smallint" => FieldKind::Integer(16),
		"int" => FieldKind::Integer(32),
		"bigint" => FieldKind::Integer(64),
		"decimal" | "numeric" | "money" | "smallmoney" => FieldKind::Numeric,
		"float" | "real" => FieldKind::Float,
		"date" => FieldKind::Date,
		"time" => FieldKind::Time,
		"datetime" | "datetime2" | "smalldatetime" | "datetimeoffset" => FieldKind::Timestamp,
		"uniqueidentifier" => FieldKind::Uuid,
		_ => FieldKind::Text,
	}
}

/// Types that cannot be compared (`=` is not defined on them) or turned into text: edited never, and left out of the
/// value comparison.
fn comparable(base: &str) -> bool {
	!matches!(base, "text" | "ntext" | "image" | "xml" | "geography" | "geometry" | "sql_variant" | "hierarchyid")
}

/// Types the card cannot edit.
fn editable(base: &str) -> bool {
	!matches!(base, "image" | "geography" | "geometry" | "hierarchyid" | "sql_variant" | "timestamp")
}

fn is_binary(type_name: &str) -> bool {
	type_name.starts_with("binary") || type_name.starts_with("varbinary")
}

/// The column as a typed value for the grid.
fn typed(prefix: &str, c: &TableColumn) -> String {
	let col = format!("{prefix}{}", q(&c.name));
	if matches!(base_of(c), "geography" | "geometry" | "hierarchyid") {
		format!("{col}.ToString()")
	} else if base_of(c) == "sql_variant" {
		format!("CAST({col} AS nvarchar(4000))")
	} else {
		col
	}
}

/// The base type name of a column's SQL type.
fn base_of(c: &TableColumn) -> &str {
	c.type_name.split('(').next().unwrap_or(&c.type_name)
}

/// The column as text, for the card's field.
fn text_of(prefix: &str, c: &TableColumn) -> String {
	let col = format!("{prefix}{}", q(&c.name));
	if c.type_label == "rowversion" {
		// A timestamp converts to text only through binary.
		return format!("CONVERT(nvarchar(max), CONVERT(varbinary(8), {col}), 1)");
	}
	match base_of(c) {
		"float" | "real" => format!("CONVERT(nvarchar(40), {col}, 3)"),
		"date" => format!("CONVERT(nvarchar(10), {col}, 23)"),
		"datetime" | "datetime2" | "smalldatetime" => format!("CONVERT(nvarchar(40), {col}, 126)"),
		"datetimeoffset" => format!("CONVERT(nvarchar(40), {col}, 127)"),
		"binary" | "varbinary" => format!("CONVERT(nvarchar(max), {col}, 1)"),
		"geography" | "geometry" | "hierarchyid" => format!("{col}.ToString()"),
		"time" => format!("CAST({col} AS nvarchar(20))"),
		_ => format!("CAST({col} AS nvarchar(max))"),
	}
}

/// The version token of a row, as SQL over the table aliased `prefix`: the `rowversion` in hex, or the hash.
fn token_expr(t: &TableInfo, prefix: &str) -> Option<String> {
	match &t.check {
		RowCheck::Xmin => None,
		RowCheck::Rowversion(col) => {
			Some(format!("'r:' + CONVERT(varchar(32), CONVERT(varbinary(8), {prefix}{}), 2)", q(col)))
		}
		RowCheck::Values { .. } => {
			let cols: Vec<String> = t
				.columns
				.iter()
				.filter(|c| comparable(base_of(c)) && editable_or_plain(c))
				.map(|c| format!("{prefix}{}", q(&c.name)))
				.collect();
			let xml = if cols.is_empty() {
				"N''".to_owned()
			} else {
				format!("(SELECT {} FOR XML RAW, BINARY BASE64)", cols.join(", "))
			};
			Some(format!("'h:' + CONVERT(varchar(64), HASHBYTES('SHA2_256', CONVERT(varbinary(max), {xml})), 2)"))
		}
	}
}

/// Every column that has a value to compare: the `rowversion` and the types that are never compared are not among them.
fn editable_or_plain(c: &TableColumn) -> bool {
	base_of(c) != "timestamp"
}

/// The condition that the row is as it was read, with the token as parameter `n`.
fn check_cond(t: &TableInfo, n: usize) -> Option<String> {
	match &t.check {
		RowCheck::Xmin => None,
		RowCheck::Rowversion(col) => Some(format!("t.{} = CONVERT(binary(8), CAST(@P{n} AS varchar(32)), 2)", q(col))),
		RowCheck::Values { .. } => Some(format!("{} = @P{n}", token_expr(t, "t.").expect("values have a token"))),
	}
}

/// A token as the parameter its condition compares with: the part after `r:` or `h:`.
fn token_param(token: &str) -> String {
	token.split_once(':').map_or(token, |(_, rest)| rest).to_owned()
}

/// A token compared as text: `h:` hashes compare as strings of the same expression, `r:` as binary.
fn token_text_param(t: &TableInfo, token: &str) -> String {
	match t.check {
		RowCheck::Values { .. } => token.to_owned(),
		_ => token_param(token),
	}
}

// ---- parameters -----------------------------------------------------------------------------------------------

/// A bound value, typed.
enum Param {
	Text(Option<String>),
	Int(Option<i64>),
	Float(Option<f64>),
	Bool(Option<bool>),
}

impl Param {
	fn to_sql(&self) -> &dyn ToSql {
		match self {
			Self::Text(v) => v,
			Self::Int(v) => v,
			Self::Float(v) => v,
			Self::Bool(v) => v,
		}
	}
}

/// The parameter for `value` in column `c`: integers, floats and bits typed, the rest `nvarchar`.
fn param(c: &TableColumn, value: Option<&str>) -> Result<Param, DbError> {
	let Some(v) = value else {
		return Ok(match c.kind {
			FieldKind::Integer(_) => Param::Int(None),
			FieldKind::Float => Param::Float(None),
			FieldKind::Bool => Param::Bool(None),
			_ => Param::Text(None),
		});
	};
	let bad = |what: &str| DbError::client(format!("{} is not {what}: {v:?}", c.name));
	Ok(match &c.kind {
		FieldKind::Integer(_) => Param::Int(Some(v.trim().parse().map_err(|_| bad("a whole number"))?)),
		FieldKind::Float => Param::Float(Some(v.trim().parse().map_err(|_| bad("a number"))?)),
		FieldKind::Bool => Param::Bool(Some(match v.trim().to_ascii_lowercase().as_str() {
			"t" | "true" | "yes" | "on" | "1" => true,
			"f" | "false" | "no" | "off" | "0" => false,
			_ => return Err(bad("true or false")),
		})),
		FieldKind::Timestamp | FieldKind::Date => {
			// ISO with a `T`, which `CONVERT(…, 126)` reads whatever the session's language and date order.
			Param::Text(Some(v.trim().replacen(' ', "T", 1)))
		}
		_ => Param::Text(Some(v.to_owned())),
	})
}

/// The SQL that turns parameter `n` into a value of column `c`'s type.
fn cast(n: usize, c: &TableColumn) -> String {
	let ty = &c.type_name;
	match &c.kind {
		FieldKind::Bool => format!("CAST(@P{n} AS bit)"),
		FieldKind::Date => format!("CONVERT({ty}, @P{n}, 23)"),
		FieldKind::Timestamp if base_of(c) == "datetimeoffset" => format!("CONVERT({ty}, @P{n}, 127)"),
		FieldKind::Timestamp => format!("CONVERT({ty}, @P{n}, 126)"),
		FieldKind::Text if is_binary(ty) => format!("CONVERT({ty}, @P{n}, 1)"),
		_ => format!("CAST(@P{n} AS {ty})"),
	}
}

fn key_where(t: &TableInfo, first: usize) -> String {
	t.key
		.iter()
		.enumerate()
		.map(|(i, &c)| format!("t.{} = {}", q(&t.columns[c].name), cast(first + i, &t.columns[c])))
		.collect::<Vec<_>>()
		.join(" AND ")
}

fn key_params(t: &TableInfo, key: &[String]) -> Result<Vec<Param>, DbError> {
	t.key.iter().zip(key).map(|(&c, v)| param(&t.columns[c], Some(v))).collect()
}

/// What a read returns: the typed values, the same as text, then the token (when the table has one) and, after an
/// insert into a table without a `rowversion`, the key as text.
fn select_list(t: &TableInfo, cols: &[usize], prefix: &str, with_token: bool) -> String {
	let mut out: Vec<String> = cols.iter().map(|&c| typed(prefix, &t.columns[c])).collect();
	out.extend(cols.iter().map(|&c| text_of(prefix, &t.columns[c])));
	if with_token && let Some(tok) = token_expr(t, prefix) {
		out.push(tok);
	}
	out.join(", ")
}

/// `SELECT … FROM [s].[t] AS t WHERE <key>`.
pub fn read_sql(t: &TableInfo, cols: &[usize]) -> String {
	format!("SELECT {} FROM {} AS t WHERE {}", select_list(t, cols, "t.", true), table_ref(t), key_where(t, 1))
}

/// `UPDATE t SET … OUTPUT inserted.… FROM [s].[t] AS t WHERE <key> AND <version>`.
pub fn update_sql(t: &TableInfo, cols: &[usize], changes: &[(usize, Option<String>)]) -> String {
	let set = changes
		.iter()
		.enumerate()
		.map(|(i, (c, _))| format!("{} = {}", q(&t.columns[*c].name), cast(i + 1, &t.columns[*c])))
		.collect::<Vec<_>>()
		.join(", ");
	let first_key = changes.len() + 1;
	let mut cond = key_where(t, first_key);
	if let Some(c) = check_cond(t, first_key + t.key.len()) {
		cond.push_str(" AND ");
		cond.push_str(&c);
	}
	format!(
		"UPDATE t SET {set} OUTPUT {} FROM {} AS t WHERE {cond}",
		select_list(t, cols, "inserted.", matches!(t.check, RowCheck::Rowversion(_))),
		table_ref(t)
	)
}

/// `INSERT INTO [s].[t] (…) OUTPUT inserted.… VALUES (…)`, or `DEFAULT VALUES`.
pub fn insert_sql(t: &TableInfo, cols: &[usize], values: &[(usize, Option<String>)]) -> String {
	let out = select_list(t, cols, "inserted.", matches!(t.check, RowCheck::Rowversion(_)));
	if values.is_empty() {
		return format!("INSERT INTO {} OUTPUT {out} DEFAULT VALUES", table_ref(t));
	}
	let names = values.iter().map(|(c, _)| q(&t.columns[*c].name)).collect::<Vec<_>>().join(", ");
	let params =
		values.iter().enumerate().map(|(i, (c, _))| cast(i + 1, &t.columns[*c])).collect::<Vec<_>>().join(", ");
	format!("INSERT INTO {} ({names}) OUTPUT {out} VALUES ({params})", table_ref(t))
}

/// `DELETE t FROM [s].[t] AS t WHERE <key> AND <version>`.
pub fn delete_sql(t: &TableInfo) -> String {
	let mut cond = key_where(t, 1);
	if let Some(c) = check_cond(t, t.key.len() + 1) {
		cond.push_str(" AND ");
		cond.push_str(&c);
	}
	format!("DELETE t FROM {} AS t WHERE {cond}", table_ref(t))
}

// ---- reading rows ---------------------------------------------------------------------------------------------

/// The row at `row`: `n` typed values, `n` texts, and a token if there is one.
fn row_data(row: tiberius::Row, n: usize, token: bool) -> Result<RowData, DbError> {
	let mut cells = row.into_iter();
	let values: Vec<Value> = cells.by_ref().take(n).map(types::value).collect();
	let texts: Vec<Option<String>> = cells
		.by_ref()
		.take(n)
		.map(|d| match types::value(d) {
			Value::Null => None,
			v => Some(v.display()),
		})
		.collect();
	let xmin =
		if token { cells.next().map(types::value).map(|v| v.display()).unwrap_or_default() } else { String::new() };
	Ok(RowData { values, texts, xmin })
}

/// Runs a parameterised query and returns its rows.
async fn rows(client: &mut Tds, sql: &str, params: &[Param]) -> Result<Vec<tiberius::Row>, DbError> {
	let refs: Vec<&dyn ToSql> = params.iter().map(Param::to_sql).collect();
	client.query(sql, &refs).await.map_err(db_error)?.into_first_result().await.map_err(db_error)
}

async fn run(client: &mut Tds, sql: &str) -> Result<(), DbError> {
	client.simple_query(sql).await.map_err(db_error)?.into_results().await.map_err(db_error)?;
	Ok(())
}

/// The hash token of a table without a `rowversion`, or the version column's, read after a write (an `OUTPUT` clause
/// cannot hold the subquery the hash needs).
async fn token_of(client: &mut Tds, t: &TableInfo, key: &[String]) -> Result<String, DbError> {
	let Some(tok) = token_expr(t, "t.") else { return Ok(String::new()) };
	let sql = format!("SELECT {tok} FROM {} AS t WHERE {}", table_ref(t), key_where(t, 1));
	let r = rows(client, &sql, &key_params(t, key)?).await?;
	Ok(r.into_iter()
		.next()
		.and_then(|row| row.into_iter().next())
		.map(types::value)
		.map(|v| v.display())
		.unwrap_or_default())
}

pub async fn read_one(client: &mut Tds, t: &TableInfo, cols: &[usize], key: &[String]) -> Edited<Option<RowData>> {
	let sql = read_sql(t, cols);
	let result = async {
		let r = rows(client, &sql, &key_params(t, key)?).await?;
		r.into_iter().next().map(|row| row_data(row, cols.len(), token_expr(t, "t.").is_some())).transpose()
	}
	.await;
	Edited { sql, result }
}

/// Starts the transaction a write runs in.
async fn begin(client: &mut Tds) -> Result<(), DbError> {
	run(client, "SET XACT_ABORT ON; BEGIN TRAN;").await
}

async fn finish(client: &mut Tds, ok: bool) {
	let _ = run(
		client,
		if ok { "COMMIT TRAN; SET XACT_ABORT OFF;" } else { "IF @@TRANCOUNT > 0 ROLLBACK TRAN; SET XACT_ABORT OFF;" },
	)
	.await;
}

pub async fn update_one(
	client: &mut Tds,
	t: &TableInfo,
	cols: &[usize],
	key: &[String],
	version: &str,
	changes: &[(usize, Option<String>)],
) -> Edited<Option<RowData>> {
	let sql = update_sql(t, cols, changes);
	let result = async {
		let mut params: Vec<Param> =
			changes.iter().map(|(c, v)| param(&t.columns[*c], v.as_deref())).collect::<Result<_, _>>()?;
		params.extend(key_params(t, key)?);
		if !matches!(t.check, RowCheck::Xmin) {
			params.push(Param::Text(Some(token_text_param(t, version))));
		}
		begin(client).await?;
		let outcome = async {
			let r = rows(client, &sql, &params).await;
			let r = match r {
				// A table with a trigger cannot use OUTPUT without INTO (334): do the update, then read the row.
				Err(e) if e.code == "334" => return update_then_read(client, t, cols, key, version, changes).await,
				other => other?,
			};
			let Some(row) = r.into_iter().next() else { return Ok(None) };
			let with_token = matches!(t.check, RowCheck::Rowversion(_));
			let mut data = row_data(row, cols.len(), with_token)?;
			if matches!(t.check, RowCheck::Values { .. }) {
				data.xmin = token_of(client, t, key).await?;
			}
			Ok(Some(data))
		}
		.await;
		finish(client, outcome.is_ok()).await;
		outcome
	}
	.await;
	Edited { sql, result }
}

/// The update for a table that has a trigger: `UPDATE` without `OUTPUT`, then the row by key.
async fn update_then_read(
	client: &mut Tds,
	t: &TableInfo,
	cols: &[usize],
	key: &[String],
	version: &str,
	changes: &[(usize, Option<String>)],
) -> Result<Option<RowData>, DbError> {
	let set = changes
		.iter()
		.enumerate()
		.map(|(i, (c, _))| format!("{} = {}", q(&t.columns[*c].name), cast(i + 1, &t.columns[*c])))
		.collect::<Vec<_>>()
		.join(", ");
	let first_key = changes.len() + 1;
	let mut cond = key_where(t, first_key);
	if let Some(c) = check_cond(t, first_key + t.key.len()) {
		cond.push_str(" AND ");
		cond.push_str(&c);
	}
	let sql = format!("UPDATE t SET {set} FROM {} AS t WHERE {cond}", table_ref(t));
	let mut params: Vec<Param> =
		changes.iter().map(|(c, v)| param(&t.columns[*c], v.as_deref())).collect::<Result<_, _>>()?;
	params.extend(key_params(t, key)?);
	if !matches!(t.check, RowCheck::Xmin) {
		params.push(Param::Text(Some(token_text_param(t, version))));
	}
	let refs: Vec<&dyn ToSql> = params.iter().map(Param::to_sql).collect();
	let done = client.execute(&sql, &refs).await.map_err(db_error)?;
	if done.total() == 0 {
		return Ok(None);
	}
	read_one(client, t, cols, key).await.result
}

pub async fn insert_one(
	client: &mut Tds,
	t: &TableInfo,
	cols: &[usize],
	values: &[(usize, Option<String>)],
) -> Edited<RowData> {
	let sql = insert_sql(t, cols, values);
	let result = async {
		let params: Vec<Param> =
			values.iter().map(|(c, v)| param(&t.columns[*c], v.as_deref())).collect::<Result<_, _>>()?;
		begin(client).await?;
		let outcome = async {
			let r = rows(client, &sql, &params).await?;
			let row =
				r.into_iter().next().ok_or_else(|| DbError::client("the server returned no row for the insert"))?;
			let mut data = row_data(row, cols.len(), matches!(t.check, RowCheck::Rowversion(_)))?;
			if matches!(t.check, RowCheck::Values { .. }) {
				// The key as stored (an identity key is the server's), to read the token by.
				let key_cols: Vec<usize> = t.key.clone();
				let key_texts = key_texts_of(client, t, &sql, &params, &key_cols, &data, cols).await?;
				data.xmin = token_of(client, t, &key_texts).await?;
			}
			Ok(data)
		}
		.await;
		finish(client, outcome.is_ok()).await;
		outcome
	}
	.await;
	Edited { sql, result }
}

/// The key of a row just inserted, as text. It is in the row when the key columns were asked for; otherwise it is read
/// back with `@@IDENTITY` semantics (`SCOPE_IDENTITY()`), which is what an identity key is.
async fn key_texts_of(
	client: &mut Tds,
	t: &TableInfo,
	_sql: &str,
	_params: &[Param],
	key_cols: &[usize],
	data: &RowData,
	cols: &[usize],
) -> Result<Vec<String>, DbError> {
	let mut out = Vec::new();
	for &k in key_cols {
		if let Some(i) = cols.iter().position(|&c| c == k) {
			out.push(data.texts[i].clone().unwrap_or_default());
		} else if t.columns[k].generated == Generated::IdentityAlways {
			let r = rows(client, "SELECT CAST(SCOPE_IDENTITY() AS nvarchar(40))", &[]).await?;
			let v = r
				.into_iter()
				.next()
				.and_then(|row| row.into_iter().next())
				.map(types::value)
				.map(|v| v.display())
				.unwrap_or_default();
			out.push(v);
		} else {
			return Err(DbError::client("the key of the new row is not in the result, so its version cannot be read"));
		}
	}
	Ok(out)
}

pub async fn delete_one(client: &mut Tds, t: &TableInfo, key: &[String], version: &str) -> Edited<bool> {
	let sql = delete_sql(t);
	let result = async {
		let mut params = key_params(t, key)?;
		if !matches!(t.check, RowCheck::Xmin) {
			params.push(Param::Text(Some(token_text_param(t, version))));
		}
		let refs: Vec<&dyn ToSql> = params.iter().map(Param::to_sql).collect();
		begin(client).await?;
		let outcome = client.execute(&sql, &refs).await.map_err(db_error).map(|r| r.total() > 0);
		finish(client, outcome.is_ok()).await;
		outcome
	}
	.await;
	Edited { sql, result }
}

// ---- describing -----------------------------------------------------------------------------------------------

/// A table by `object_id`: its columns with types and defaults, its key, and how a changed row is noticed.
pub async fn describe(client: &mut Tds, database: &str, oid: u32) -> Result<TableInfo, DbError> {
	let id = i32::try_from(oid).map_err(|_| DbError::client("object id out of range"))?;
	let obj = rows(
		client,
		"SELECT CAST(SCHEMA_NAME(o.schema_id) AS nvarchar(128)), CAST(o.name AS nvarchar(128)), CAST(o.type AS varchar(2)) \
		 FROM sys.objects o WHERE o.object_id = @P1",
		&[Param::Int(Some(i64::from(id)))],
	)
	.await?;
	let obj = obj.first().ok_or_else(|| DbError::client("the table no longer exists"))?;
	let schema = obj.try_get::<&str, _>(0).map_err(db_error)?.unwrap_or_default().to_owned();
	let name = obj.try_get::<&str, _>(1).map_err(db_error)?.unwrap_or_default().to_owned();
	let kind = if obj.try_get::<&str, _>(2).map_err(db_error)?.unwrap_or_default().trim() == "V" {
		RelKind::View
	} else {
		RelKind::Table
	};
	let cols = rows(
		client,
		"SELECT CAST(c.column_id AS int), CAST(c.name AS nvarchar(128)), CAST(COALESCE(bt.name, t.name) AS nvarchar(128)), \
		   CAST(c.max_length AS int), CAST(c.precision AS int), CAST(c.scale AS int), c.is_nullable, \
		   CAST(dc.definition AS nvarchar(max)), c.is_identity, c.is_computed \
		 FROM sys.columns c \
		 JOIN sys.types t ON t.user_type_id = c.user_type_id \
		 LEFT JOIN sys.types bt ON bt.user_type_id = t.system_type_id AND bt.user_type_id <> 240 \
		 LEFT JOIN sys.default_constraints dc ON dc.object_id = c.default_object_id \
		 WHERE c.object_id = @P1 ORDER BY c.column_id",
		&[Param::Int(Some(i64::from(id)))],
	)
	.await?;
	let mut columns = Vec::new();
	let mut rowversion = None;
	let mut unchecked = Vec::new();
	for r in &cols {
		let s = |i: usize| r.try_get::<&str, _>(i).ok().flatten().unwrap_or_default().to_owned();
		let n = |i: usize| r.try_get::<i32, _>(i).ok().flatten().unwrap_or_default();
		let b = |i: usize| r.try_get::<bool, _>(i).ok().flatten().unwrap_or_default();
		let base = s(2);
		let ty = sql_type(&base, n(3), n(4), n(5));
		let col_name = s(1);
		let generated = if b(8) {
			Generated::IdentityAlways
		} else if b(9) || !editable(&base) {
			Generated::Stored
		} else {
			Generated::No
		};
		if base == "timestamp" {
			rowversion = Some(col_name.clone());
		} else if !comparable(&base) {
			unchecked.push(col_name.clone());
		}
		columns.push(TableColumn {
			attnum: i16::try_from(n(0)).unwrap_or_default(),
			name: col_name,
			type_name: if base == "timestamp" { "binary(8)".to_owned() } else { ty.clone() },
			type_label: if base == "timestamp" { "rowversion".to_owned() } else { ty },
			kind: field_kind(&base),
			nullable: b(6),
			default: r.try_get::<&str, _>(7).ok().flatten().map(str::to_owned),
			generated,
		});
	}
	// The key: the primary key, else the smallest unique index without a filter whose columns are all NOT NULL.
	let keys = rows(
		client,
		"SELECT CAST(i.index_id AS int), i.is_primary_key, CAST(c.column_id AS int) \
		 FROM sys.indexes i \
		 JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id AND ic.is_included_column = 0 \
		 JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
		 WHERE i.object_id = @P1 AND i.is_unique = 1 AND i.is_disabled = 0 AND i.has_filter = 0 AND i.type IN (1, 2) \
		   AND NOT EXISTS (SELECT 1 FROM sys.index_columns ic2 \
		     JOIN sys.columns c2 ON c2.object_id = ic2.object_id AND c2.column_id = ic2.column_id \
		     WHERE ic2.object_id = i.object_id AND ic2.index_id = i.index_id AND ic2.is_included_column = 0 AND c2.is_nullable = 1) \
		 ORDER BY i.is_primary_key DESC, (SELECT COUNT(*) FROM sys.index_columns ic3 WHERE ic3.object_id = i.object_id \
		   AND ic3.index_id = i.index_id AND ic3.is_included_column = 0), i.index_id, ic.key_ordinal",
		&[Param::Int(Some(i64::from(id)))],
	)
	.await?;
	let mut key = Vec::new();
	let mut key_kind = KeyKind::None;
	let mut first_index = None;
	for r in &keys {
		let index = r.try_get::<i32, _>(0).ok().flatten().unwrap_or_default();
		if *first_index.get_or_insert(index) != index {
			break;
		}
		if key.is_empty() {
			key_kind = if r.try_get::<bool, _>(1).ok().flatten().unwrap_or_default() {
				KeyKind::Primary
			} else {
				KeyKind::Unique
			};
		}
		let col = i16::try_from(r.try_get::<i32, _>(2).ok().flatten().unwrap_or_default()).unwrap_or_default();
		if let Some(i) = columns.iter().position(|c| c.attnum == col) {
			key.push(i);
		}
	}
	let check = match rowversion {
		Some(col) => RowCheck::Rowversion(col),
		None => RowCheck::Values { unchecked },
	};
	Ok(TableInfo { oid, database: Some(database.to_owned()), schema, name, kind, columns, key, key_kind, check })
}

// ---- export ---------------------------------------------------------------------------------------------------

/// One CSV field: quoted when it holds a comma, a quote or a line break, and when it is the empty string (so that the
/// empty string and NULL, which is nothing at all, stay different).
fn csv_field(v: &Value, out: &mut Vec<u8>) {
	let text = match v {
		Value::Null => return,
		Value::Bytes(b) => {
			let mut s = String::from("0x");
			for byte in b {
				s.push_str(&format!("{byte:02X}"));
			}
			s
		}
		other => other.display(),
	};
	if text.is_empty() || text.contains([',', '"', '\n', '\r']) {
		out.push(b'"');
		out.extend(text.replace('"', "\"\"").bytes());
		out.push(b'"');
	} else {
		out.extend(text.bytes());
	}
}

/// Streams the first result set of `request.sql` as CSV with a header: every row, client-side, in the read-only
/// wrapper.
pub async fn export(
	client: &mut Tds,
	cancel: &CancelState,
	capture: &messages::Capture,
	request: &Request,
	out: &mut dyn Write,
	progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<ExportDone, DbError> {
	cancel.reset();
	let text = super::wrap_read_only(&request.sql);
	let mut stream = client.simple_query(text).await.map_err(db_error)?;
	let (mut bytes, mut rows, mut set) = (0u64, 0u64, 0usize);
	let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
	let mut stopped = false;
	let mut failed = None;
	while let Some(item) = stream.next().await {
		let _ = capture.drain();
		match item {
			Err(e) => {
				failed = Some(db_error(e));
				break;
			}
			Ok(QueryItem::Metadata(meta)) => {
				set += 1;
				if set > 1 {
					break;
				}
				for (i, c) in meta.columns().iter().enumerate() {
					if i > 0 {
						buf.push(b',');
					}
					csv_field(&Value::Text(c.name().to_owned()), &mut buf);
				}
				buf.push(b'\n');
			}
			Ok(QueryItem::Row(row)) => {
				if set != 1 {
					continue;
				}
				for (i, cell) in row.into_iter().enumerate() {
					if i > 0 {
						buf.push(b',');
					}
					csv_field(&types::value(cell), &mut buf);
				}
				buf.push(b'\n');
				rows += 1;
			}
		}
		if buf.len() >= 64 * 1024 || (rows % 200 == 0 && !buf.is_empty()) {
			out.write_all(&buf).map_err(|e| DbError::client(format!("cannot write the file: {e}")))?;
			bytes += buf.len() as u64;
			buf.clear();
			if !progress(Progress { bytes, rows }) || cancel.asked.load(std::sync::atomic::Ordering::SeqCst) {
				stopped = true;
				break;
			}
		}
	}
	drop(stream);
	if stopped || set > 1 || failed.is_some() {
		// Stop the batch on the server rather than read the rest of a big result.
		let _ = client.cancel_query().await;
		let _ = run(client, "IF @@TRANCOUNT > 0 ROLLBACK TRAN; SET XACT_ABORT OFF;").await;
	}
	if let Some(e) = failed {
		return Err(e);
	}
	if !stopped && !buf.is_empty() {
		out.write_all(&buf).map_err(|e| DbError::client(format!("cannot write the file: {e}")))?;
		bytes += buf.len() as u64;
	}
	out.flush().map_err(|e| DbError::client(format!("cannot write the file: {e}")))?;
	if !stopped {
		let _ = progress(Progress { bytes, rows });
	}
	Ok(ExportDone { bytes, rows, cancelled: stopped })
}

#[cfg(test)]
mod tests {
	use super::*;

	fn col(id: i16, name: &str, ty: &str, kind: FieldKind) -> TableColumn {
		TableColumn {
			attnum: id,
			name: name.into(),
			type_name: ty.into(),
			type_label: ty.into(),
			kind,
			nullable: true,
			default: None,
			generated: Generated::No,
		}
	}

	fn sets(check: RowCheck) -> TableInfo {
		TableInfo {
			oid: 7,
			database: Some("Lego".into()),
			schema: "dbo".into(),
			name: "Sets".into(),
			kind: RelKind::Table,
			columns: vec![
				col(1, "SetNum", "nvarchar(20)", FieldKind::Text),
				col(2, "Name", "nvarchar(100)", FieldKind::Text),
				col(3, "Year", "int", FieldKind::Integer(32)),
			],
			key: vec![0],
			key_kind: KeyKind::Primary,
			check,
		}
	}

	#[test]
	fn types_carry_their_lengths_so_a_cast_never_truncates() {
		assert_eq!(sql_type("nvarchar", 100, 0, 0), "nvarchar(50)");
		assert_eq!(sql_type("nvarchar", -1, 0, 0), "nvarchar(max)");
		assert_eq!(sql_type("varchar", 20, 0, 0), "varchar(20)");
		assert_eq!(sql_type("decimal", 9, 10, 2), "decimal(10,2)");
		assert_eq!(sql_type("datetime2", 8, 27, 7), "datetime2(7)");
		assert_eq!(sql_type("int", 4, 10, 0), "int");
	}

	#[test]
	fn a_rowversion_table_matches_on_the_old_version() {
		let t = sets(RowCheck::Rowversion("RowVer".into()));
		let sql = update_sql(&t, &[0, 1], &[(1, Some("x".into()))]);
		assert!(sql.starts_with("UPDATE t SET [Name] = CAST(@P1 AS nvarchar(100)) OUTPUT "), "{sql}");
		assert!(
			sql.contains(
				"WHERE t.[SetNum] = CAST(@P2 AS nvarchar(20)) AND t.[RowVer] = CONVERT(binary(8), CAST(@P3 AS varchar(32)), 2)"
			),
			"{sql}"
		);
		assert!(sql.contains("'r:' + CONVERT(varchar(32), CONVERT(varbinary(8), inserted.[RowVer]), 2)"), "{sql}");
		let d = delete_sql(&t);
		assert_eq!(
			d,
			"DELETE t FROM [dbo].[Sets] AS t WHERE t.[SetNum] = CAST(@P1 AS nvarchar(20)) AND t.[RowVer] = CONVERT(binary(8), CAST(@P2 AS varchar(32)), 2)"
		);
	}

	#[test]
	fn a_table_without_one_compares_a_hash_of_its_comparable_columns() {
		let t = sets(RowCheck::Values { unchecked: vec![] });
		let sql = update_sql(&t, &[0], &[(1, None)]);
		assert!(sql.contains("HASHBYTES('SHA2_256'") && sql.contains("= @P3"), "{sql}");
		assert!(sql.contains("(SELECT t.[SetNum], t.[Name], t.[Year] FOR XML RAW, BINARY BASE64)"), "{sql}");
		let r = read_sql(&t, &[0, 2]);
		assert!(
			r.starts_with(
				"SELECT t.[SetNum], t.[Year], CAST(t.[SetNum] AS nvarchar(max)), CAST(t.[Year] AS nvarchar(max)), 'h:' + "
			),
			"{r}"
		);
	}

	#[test]
	fn insert_returns_the_row_and_can_take_defaults() {
		let t = sets(RowCheck::Values { unchecked: vec![] });
		let sql = insert_sql(&t, &[0], &[(0, Some("1".into())), (2, Some("2026".into()))]);
		assert_eq!(
			sql,
			"INSERT INTO [dbo].[Sets] ([SetNum], [Year]) OUTPUT inserted.[SetNum], CAST(inserted.[SetNum] AS nvarchar(max)) VALUES (CAST(@P1 AS nvarchar(20)), CAST(@P2 AS int))"
		);
		assert!(insert_sql(&t, &[0], &[]).ends_with("DEFAULT VALUES"));
	}

	#[test]
	fn values_are_bound_typed() {
		let t = sets(RowCheck::Values { unchecked: vec![] });
		assert!(matches!(param(&t.columns[2], Some("2026")), Ok(Param::Int(Some(2026)))));
		assert!(param(&t.columns[2], Some("abc")).is_err());
		assert!(matches!(param(&t.columns[1], None), Ok(Param::Text(None))));
		let mut ts = col(4, "At", "datetime2(7)", FieldKind::Timestamp);
		ts.nullable = true;
		assert!(
			matches!(param(&ts, Some("2026-12-10 13:45:00")), Ok(Param::Text(Some(s))) if s == "2026-12-10T13:45:00")
		);
		assert_eq!(cast(1, &ts), "CONVERT(datetime2(7), @P1, 126)");
	}

	#[test]
	fn csv_fields_quote_only_what_needs_it_and_tell_null_from_empty() {
		let mut b = Vec::new();
		for v in [
			Value::Text("plain".into()),
			Value::Null,
			Value::Text(String::new()),
			Value::Text("a,\"b\"\nc".into()),
			Value::Bytes(vec![1, 255]),
		] {
			csv_field(&v, &mut b);
			b.push(b'|');
		}
		assert_eq!(String::from_utf8(b).unwrap(), "plain||\"\"|\"a,\"\"b\"\"\nc\"|0x01FF|");
	}
}
