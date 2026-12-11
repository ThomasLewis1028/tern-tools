//! Row editing on PostgreSQL: describing a table, and one-row `SELECT`/`UPDATE`/`INSERT`/`DELETE`.
//!
//! Every value is bound as `text` and cast in SQL to the column's type (`$1::text::numeric`), so a custom type,
//! an enum or an array needs no encoder here, and a NULL binds as SQL NULL. The row is matched by its key and by
//! `xmin::text`: if anyone changed the row since it was read, nothing matches and the caller gets a conflict
//! instead of a lost update. Each call is a transaction of its own.

use postgres::types::ToSql;

use super::{PgDriver, db_error, decode_range};
use crate::catalog::RelKind;
use crate::dialect::Dialect;
use crate::driver::{DbError, Edited};
use crate::edit::{FieldKind, Generated, KeyKind, RowCheck, RowData, TableColumn, TableInfo};

fn quote_ident(name: &str) -> String {
	Dialect::Postgres.quote_ident(name)
}

type Param = Option<String>;

/// `"schema"."table"`, always quoted.
fn table_ref(t: &TableInfo) -> String {
	format!("{}.{}", quote_ident(&t.schema), quote_ident(&t.name))
}

/// `t."a", t."b", t."a"::text, t."b"::text, t.xmin::text`: the typed values, the same as text, and the row version.
fn column_list(t: &TableInfo, cols: &[usize]) -> String {
	let mut out: Vec<String> = cols.iter().map(|&c| format!("t.{}", quote_ident(&t.columns[c].name))).collect();
	out.extend(cols.iter().map(|&c| format!("t.{}::text", quote_ident(&t.columns[c].name))));
	out.push("t.xmin::text".to_owned());
	out.join(", ")
}

/// `$n::text::type`.
fn cast(n: usize, c: &TableColumn) -> String {
	format!("${n}::text::{}", c.type_name)
}

/// `t."k" = $1::text::type AND …`, numbering parameters from `first`.
fn key_where(t: &TableInfo, first: usize) -> String {
	t.key
		.iter()
		.enumerate()
		.map(|(i, &c)| format!("t.{} = {}", quote_ident(&t.columns[c].name), cast(first + i, &t.columns[c])))
		.collect::<Vec<_>>()
		.join(" AND ")
}

/// `SELECT t."a", … FROM "s"."t" AS t WHERE t."k" = $1::text::T`.
pub fn read_sql(t: &TableInfo, cols: &[usize]) -> String {
	format!("SELECT {} FROM {} AS t WHERE {}", column_list(t, cols), table_ref(t), key_where(t, 1))
}

/// `UPDATE "s"."t" AS t SET "a" = $1::text::T, … WHERE t."k" = $2::text::K AND t.xmin = $3::text::xid RETURNING …`.
pub fn update_sql(t: &TableInfo, cols: &[usize], changes: &[(usize, Option<String>)]) -> String {
	let set = changes
		.iter()
		.enumerate()
		.map(|(i, (c, _))| format!("{} = {}", quote_ident(&t.columns[*c].name), cast(i + 1, &t.columns[*c])))
		.collect::<Vec<_>>()
		.join(", ");
	let first_key = changes.len() + 1;
	format!(
		"UPDATE {} AS t SET {set} WHERE {} AND t.xmin = ${}::text::xid RETURNING {}",
		table_ref(t),
		key_where(t, first_key),
		first_key + t.key.len(),
		column_list(t, cols)
	)
}

/// `INSERT INTO "s"."t" AS t ("a", …) VALUES ($1::text::T, …) RETURNING …`, or `DEFAULT VALUES`.
pub fn insert_sql(t: &TableInfo, cols: &[usize], values: &[(usize, Option<String>)]) -> String {
	let ret = column_list(t, cols);
	if values.is_empty() {
		return format!("INSERT INTO {} AS t DEFAULT VALUES RETURNING {ret}", table_ref(t));
	}
	let names = values.iter().map(|(c, _)| quote_ident(&t.columns[*c].name)).collect::<Vec<_>>().join(", ");
	let params =
		values.iter().enumerate().map(|(i, (c, _))| cast(i + 1, &t.columns[*c])).collect::<Vec<_>>().join(", ");
	format!("INSERT INTO {} AS t ({names}) VALUES ({params}) RETURNING {ret}", table_ref(t))
}

/// `DELETE FROM "s"."t" AS t WHERE t."k" = $1::text::K AND t.xmin = $2::text::xid`.
pub fn delete_sql(t: &TableInfo) -> String {
	format!("DELETE FROM {} AS t WHERE {} AND t.xmin = ${}::text::xid", table_ref(t), key_where(t, 1), t.key.len() + 1)
}

fn row_data(row: &postgres::Row, n: usize) -> Result<RowData, DbError> {
	Ok(RowData {
		values: decode_range(row, 0..n),
		texts: (n..2 * n)
			.map(|i| row.try_get::<_, Option<String>>(i))
			.collect::<Result<_, _>>()
			.map_err(|e| db_error(&e))?,
		xmin: row.try_get::<_, String>(2 * n).map_err(|e| db_error(&e))?,
	})
}

fn field_kind(oid: u32, typtype: &str, category: &str, labels: Vec<String>) -> FieldKind {
	if typtype == "e" {
		return FieldKind::Enum(labels);
	}
	if category == "A" {
		return FieldKind::Array;
	}
	match oid {
		16 => FieldKind::Bool,
		21 => FieldKind::Integer(16),
		23 => FieldKind::Integer(32),
		20 => FieldKind::Integer(64),
		1700 => FieldKind::Numeric,
		700 | 701 => FieldKind::Float,
		1082 => FieldKind::Date,
		1083 | 1266 => FieldKind::Time,
		1114 | 1184 => FieldKind::Timestamp,
		114 | 3802 => FieldKind::Json,
		2950 => FieldKind::Uuid,
		_ => FieldKind::Text,
	}
}

impl PgDriver {
	pub(super) fn describe(&mut self, oid: u32) -> Result<TableInfo, DbError> {
		let c = &mut self.client;
		let rel = c
			.query_opt(
				"SELECT n.nspname::text, c.relname::text, c.relkind::text FROM pg_class c \
				 JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.oid = $1",
				&[&oid],
			)
			.map_err(|e| db_error(&e))?
			.ok_or_else(|| DbError::client("the table no longer exists"))?;
		let kind = match rel.get::<_, String>(2).as_str() {
			"r" | "p" => RelKind::Table,
			"v" => RelKind::View,
			"m" => RelKind::Matview,
			_ => RelKind::Foreign,
		};
		let rows = c
			.query(
				"SELECT a.attnum, a.attname::text, format_type(a.atttypid, NULL), format_type(a.atttypid, a.atttypmod), \
				   NOT a.attnotnull, pg_get_expr(d.adbin, d.adrelid), a.attgenerated::text, a.attidentity::text, \
				   bt.oid, bt.typtype::text, bt.typcategory::text, \
				   ARRAY(SELECT e.enumlabel::text FROM pg_enum e WHERE e.enumtypid = bt.oid ORDER BY e.enumsortorder) \
				 FROM pg_attribute a \
				 JOIN pg_type t ON t.oid = a.atttypid \
				 JOIN pg_type bt ON bt.oid = CASE WHEN t.typtype = 'd' THEN t.typbasetype ELSE t.oid END \
				 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
				 WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
				&[&oid],
			)
			.map_err(|e| db_error(&e))?;
		let columns: Vec<TableColumn> = rows
			.iter()
			.map(|r| {
				let generated = match (r.get::<_, String>(6).as_str(), r.get::<_, String>(7).as_str()) {
					("s", _) => Generated::Stored,
					(_, "a") => Generated::IdentityAlways,
					(_, "d") => Generated::IdentityDefault,
					_ => Generated::No,
				};
				TableColumn {
					attnum: r.get(0),
					name: r.get(1),
					type_name: r.get(2),
					type_label: r.get(3),
					nullable: r.get(4),
					default: r.get(5),
					generated,
					kind: field_kind(r.get(8), &r.get::<_, String>(9), &r.get::<_, String>(10), r.get(11)),
				}
			})
			.collect();
		let key = c
			.query_opt(
				"SELECT i.indisprimary, \
				   ARRAY(SELECT k.attnum::int2 FROM unnest(i.indkey::int2[]) WITH ORDINALITY AS k(attnum, ord) ORDER BY k.ord) \
				 FROM pg_index i \
				 WHERE i.indrelid = $1 AND i.indisunique AND i.indisvalid AND i.indpred IS NULL AND i.indexprs IS NULL \
				   AND NOT EXISTS (SELECT 1 FROM unnest(i.indkey::int2[]) AS k(attnum) \
				     JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum WHERE NOT a.attnotnull) \
				 ORDER BY i.indisprimary DESC, i.indnatts, i.indexrelid LIMIT 1",
				&[&oid],
			)
			.map_err(|e| db_error(&e))?;
		let (key, key_kind) = match key {
			Some(r) => {
				let attnums: Vec<i16> = r.get(1);
				let idx = attnums.iter().filter_map(|a| columns.iter().position(|c| c.attnum == *a)).collect();
				(idx, if r.get::<_, bool>(0) { KeyKind::Primary } else { KeyKind::Unique })
			}
			None => (Vec::new(), KeyKind::None),
		};
		Ok(TableInfo {
			oid,
			database: Some(self.database.clone()),
			schema: rel.get(0),
			name: rel.get(1),
			kind,
			columns,
			key,
			key_kind,
			check: RowCheck::Xmin,
		})
	}

	fn begin(&mut self, write: bool) -> Result<postgres::Transaction<'_>, DbError> {
		self.client.build_transaction().read_only(!write).start().map_err(|e| db_error(&e))
	}

	pub(super) fn read_one(&mut self, t: &TableInfo, cols: &[usize], key: &[String]) -> Edited<Option<RowData>> {
		let sql = read_sql(t, cols);
		let result = (|| {
			let params: Vec<Param> = key.iter().cloned().map(Some).collect();
			let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
			let mut txn = self.begin(false)?;
			let row = txn.query_opt(&sql, &refs).map_err(|e| db_error(&e))?;
			txn.commit().map_err(|e| db_error(&e))?;
			row.map(|r| row_data(&r, cols.len())).transpose()
		})();
		Edited { sql, result }
	}

	pub(super) fn update_one(
		&mut self,
		t: &TableInfo,
		cols: &[usize],
		key: &[String],
		xmin: &str,
		changes: &[(usize, Option<String>)],
		write: bool,
	) -> Edited<Option<RowData>> {
		let sql = update_sql(t, cols, changes);
		let result = (|| {
			let mut params: Vec<Param> = changes.iter().map(|(_, v)| v.clone()).collect();
			params.extend(key.iter().cloned().map(Some));
			params.push(Some(xmin.to_owned()));
			let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
			let mut txn = self.begin(write)?;
			let row = txn.query_opt(&sql, &refs).map_err(|e| db_error(&e))?;
			txn.commit().map_err(|e| db_error(&e))?;
			row.map(|r| row_data(&r, cols.len())).transpose()
		})();
		Edited { sql, result }
	}

	pub(super) fn insert_one(
		&mut self,
		t: &TableInfo,
		cols: &[usize],
		values: &[(usize, Option<String>)],
		write: bool,
	) -> Edited<RowData> {
		let sql = insert_sql(t, cols, values);
		let result = (|| {
			let params: Vec<Param> = values.iter().map(|(_, v)| v.clone()).collect();
			let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
			let mut txn = self.begin(write)?;
			let row = txn.query_one(&sql, &refs).map_err(|e| db_error(&e))?;
			txn.commit().map_err(|e| db_error(&e))?;
			row_data(&row, cols.len())
		})();
		Edited { sql, result }
	}

	pub(super) fn delete_one(&mut self, t: &TableInfo, key: &[String], xmin: &str, write: bool) -> Edited<bool> {
		let sql = delete_sql(t);
		let result = (|| {
			let mut params: Vec<Param> = key.iter().cloned().map(Some).collect();
			params.push(Some(xmin.to_owned()));
			let refs: Vec<&(dyn ToSql + Sync)> = params.iter().map(|p| p as &(dyn ToSql + Sync)).collect();
			let mut txn = self.begin(write)?;
			let n = txn.execute(&sql, &refs).map_err(|e| db_error(&e))?;
			txn.commit().map_err(|e| db_error(&e))?;
			Ok(n > 0)
		})();
		Edited { sql, result }
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::edit::{FieldKind, Generated, KeyKind};

	fn col(attnum: i16, name: &str, ty: &str) -> TableColumn {
		TableColumn {
			attnum,
			name: name.into(),
			type_name: ty.into(),
			type_label: ty.into(),
			kind: FieldKind::Text,
			nullable: true,
			default: None,
			generated: Generated::No,
		}
	}

	fn sets() -> TableInfo {
		TableInfo {
			oid: 1,
			database: None,
			schema: "public".into(),
			name: "Sets".into(),
			kind: RelKind::Table,
			columns: vec![col(1, "SetNum", "text"), col(2, "Name", "character varying"), col(3, "Year", "integer")],
			key: vec![0],
			key_kind: KeyKind::Primary,
			check: RowCheck::Xmin,
		}
	}

	#[test]
	fn read_selects_typed_values_text_and_xmin_and_quotes_pascal_case() {
		assert_eq!(
			read_sql(&sets(), &[0, 1]),
			"SELECT t.\"SetNum\", t.\"Name\", t.\"SetNum\"::text, t.\"Name\"::text, t.xmin::text \
			 FROM \"public\".\"Sets\" AS t WHERE t.\"SetNum\" = $1::text::text"
		);
	}

	#[test]
	fn update_binds_every_value_as_text_and_matches_by_key_and_xmin() {
		let sql = update_sql(&sets(), &[0, 2], &[(1, Some("x".into())), (2, None)]);
		assert_eq!(
			sql,
			"UPDATE \"public\".\"Sets\" AS t SET \"Name\" = $1::text::character varying, \"Year\" = $2::text::integer \
			 WHERE t.\"SetNum\" = $3::text::text AND t.xmin = $4::text::xid \
			 RETURNING t.\"SetNum\", t.\"Year\", t.\"SetNum\"::text, t.\"Year\"::text, t.xmin::text"
		);
	}

	#[test]
	fn a_compound_key_numbers_its_parameters_after_the_changes() {
		let mut t = sets();
		t.key = vec![0, 2];
		let sql = update_sql(&t, &[0], &[(1, Some("n".into()))]);
		assert!(
			sql.contains(
				"WHERE t.\"SetNum\" = $2::text::text AND t.\"Year\" = $3::text::integer AND t.xmin = $4::text::xid"
			),
			"{sql}"
		);
		assert!(
			delete_sql(&t).ends_with(
				"t.\"SetNum\" = $1::text::text AND t.\"Year\" = $2::text::integer AND t.xmin = $3::text::xid"
			)
		);
	}

	#[test]
	fn insert_names_only_the_given_columns_or_uses_default_values() {
		assert_eq!(
			insert_sql(&sets(), &[0], &[(0, Some("a".into())), (2, None)]),
			"INSERT INTO \"public\".\"Sets\" AS t (\"SetNum\", \"Year\") VALUES ($1::text::text, $2::text::integer) \
			 RETURNING t.\"SetNum\", t.\"SetNum\"::text, t.xmin::text"
		);
		assert!(insert_sql(&sets(), &[0], &[]).contains("DEFAULT VALUES RETURNING"));
	}

	#[test]
	fn names_with_quotes_are_escaped() {
		let mut t = sets();
		t.name = "we\"ird".into();
		t.columns[0].name = "a\"b".into();
		assert!(read_sql(&t, &[0]).contains("\"public\".\"we\"\"ird\" AS t WHERE t.\"a\"\"b\" ="));
	}
}
