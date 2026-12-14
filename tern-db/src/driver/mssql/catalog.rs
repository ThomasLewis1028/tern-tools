//! The SQL Server catalog of one database: schemas, tables and views, columns and indexes, from the `sys.*` views.

use std::collections::HashMap;

use super::{DbError, Tds, all_rows};
use crate::catalog::{Catalog, Column, Index, RelKind, Relation, Schema};
use crate::dialect::Dialect;
use crate::value::Value;

fn text(v: &Value) -> String {
	match v {
		Value::Null => String::new(),
		other => other.display(),
	}
}

fn int(v: &Value) -> i64 {
	match v {
		Value::Int(n) => *n,
		_ => 0,
	}
}

fn flag(v: &Value) -> bool {
	matches!(v, Value::Bool(true)) || int(v) != 0
}

/// The databases the login can use, the schemas of the current database with their tables, views, columns and
/// indexes, and the login's default schema.
pub async fn load(client: &mut Tds, database: &str, include_system: bool) -> Result<Catalog, DbError> {
	let sys = u8::from(include_system);
	// The user databases (and the system ones on request) the login can enter. Azure SQL Database answers NULL for
	// the access of every database but the current one, so there the whole list comes from a connection to `master`
	// (see `databases_sql`); from a user database it holds that database and `master`.
	let databases = all_rows(client, &super::databases_sql(include_system, true))
		.await?
		.iter()
		.map(|r| text(&r[0]))
		.collect::<Vec<_>>();
	let mut schemas: Vec<Schema> = all_rows(
		client,
		&format!(
			"SELECT CAST(name AS nvarchar(128)) FROM sys.schemas \
			 WHERE {sys} = 1 OR (name NOT IN ('sys', 'INFORMATION_SCHEMA', 'guest') AND name NOT LIKE 'db[_]%') \
			 ORDER BY name"
		),
	)
	.await?
	.iter()
	.map(|r| {
		let name = text(&r[0]);
		Schema { system: matches!(name.as_str(), "sys" | "INFORMATION_SCHEMA" | "guest"), name, relations: Vec::new() }
	})
	.collect();
	let rels = all_rows(
		client,
		&format!(
			"SELECT CAST(o.object_id AS int), CAST(s.name AS nvarchar(128)), CAST(o.name AS nvarchar(128)), \
			   CAST(o.type AS varchar(2)) \
			 FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id \
			 WHERE o.type IN ('U', 'V') AND ({sys} = 1 OR o.is_ms_shipped = 0) ORDER BY s.name, o.name"
		),
	)
	.await?;
	let mut by_id: HashMap<i64, (usize, usize)> = HashMap::new();
	for r in &rels {
		let (id, schema, name, ty) = (int(&r[0]), text(&r[1]), text(&r[2]), text(&r[3]));
		let Some(si) = schemas.iter().position(|s| s.name == schema) else { continue };
		let kind = if ty.trim() == "V" { RelKind::View } else { RelKind::Table };
		schemas[si].relations.push(Relation { name, kind, columns: Vec::new(), indexes: Vec::new() });
		by_id.insert(id, (si, schemas[si].relations.len() - 1));
	}
	let cols = all_rows(
		client,
		"SELECT CAST(c.object_id AS int), CAST(c.name AS nvarchar(128)), \
		   CAST(CASE \
		     WHEN t.name IN ('varchar', 'char', 'varbinary', 'binary') \
		       THEN t.name + '(' + CASE WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length AS varchar(10)) END + ')' \
		     WHEN t.name IN ('nvarchar', 'nchar') \
		       THEN t.name + '(' + CASE WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length / 2 AS varchar(10)) END + ')' \
		     WHEN t.name IN ('decimal', 'numeric') \
		       THEN t.name + '(' + CAST(c.precision AS varchar(10)) + ',' + CAST(c.scale AS varchar(10)) + ')' \
		     WHEN t.name IN ('datetime2', 'datetimeoffset', 'time') \
		       THEN t.name + '(' + CAST(c.scale AS varchar(10)) + ')' \
		     ELSE t.name END AS nvarchar(200)), \
		   c.is_nullable, CAST(dc.definition AS nvarchar(max)), \
		   CAST(CASE WHEN EXISTS (SELECT 1 FROM sys.index_columns ic \
		     JOIN sys.indexes i ON i.object_id = ic.object_id AND i.index_id = ic.index_id \
		     WHERE i.is_primary_key = 1 AND ic.object_id = c.object_id AND ic.column_id = c.column_id) \
		     THEN 1 ELSE 0 END AS bit), c.is_identity \
		 FROM sys.columns c \
		 JOIN sys.types t ON t.user_type_id = c.user_type_id \
		 JOIN sys.objects o ON o.object_id = c.object_id \
		 LEFT JOIN sys.default_constraints dc ON dc.object_id = c.default_object_id \
		 WHERE o.type IN ('U', 'V') ORDER BY c.object_id, c.column_id",
	)
	.await?;
	for r in &cols {
		if let Some(&(si, ri)) = by_id.get(&int(&r[0])) {
			let default = match &r[4] {
				Value::Null => flag(&r[6]).then(|| "identity".to_owned()),
				d => Some(text(d)),
			};
			schemas[si].relations[ri].columns.push(Column {
				name: text(&r[1]),
				type_name: text(&r[2]),
				not_null: !flag(&r[3]),
				default,
				pk: flag(&r[5]),
			});
		}
	}
	let idx = all_rows(
		client,
		"SELECT CAST(i.object_id AS int), CAST(i.name AS nvarchar(128)), i.is_unique, i.is_primary_key, \
		   CAST(LOWER(i.type_desc) AS nvarchar(60)), \
		   CAST(STUFF((SELECT ', ' + c.name FROM sys.index_columns ic \
		     JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
		     WHERE ic.object_id = i.object_id AND ic.index_id = i.index_id AND ic.is_included_column = 0 \
		     ORDER BY ic.key_ordinal FOR XML PATH('')), 1, 2, '') AS nvarchar(max)) \
		 FROM sys.indexes i JOIN sys.objects o ON o.object_id = i.object_id \
		 WHERE o.type IN ('U', 'V') AND i.index_id > 0 AND i.is_hypothetical = 0 AND i.name IS NOT NULL \
		 ORDER BY i.object_id, i.index_id",
	)
	.await?;
	for r in &idx {
		if let Some(&(si, ri)) = by_id.get(&int(&r[0])) {
			schemas[si].relations[ri].indexes.push(Index {
				name: text(&r[1]),
				unique: flag(&r[2]),
				primary: flag(&r[3]),
				def: format!("{} ({})", text(&r[4]), text(&r[5])),
			});
		}
	}
	let default_schema = all_rows(client, "SELECT CAST(SCHEMA_NAME() AS nvarchar(128))").await?;
	let search_path = default_schema.first().map(|r| text(&r[0])).into_iter().collect();
	Ok(Catalog { dialect: Dialect::TSql, database: Some(database.to_owned()), databases, schemas, search_path })
}
