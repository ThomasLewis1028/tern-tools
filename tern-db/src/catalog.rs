//! The schema catalog: what the sidebar shows and what completion suggests from.
//!
//! Engine-neutral. A driver fills it in ([`crate::driver::Driver::load_catalog`]) on its own connection, so
//! loading works while a statement's cursor is paused.

use crate::dialect::Dialect;
/// What kind of relation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelKind {
	/// An ordinary or partitioned table.
	Table,
	/// A view.
	View,
	/// A materialized view.
	Matview,
	/// A foreign table.
	Foreign,
}

impl RelKind {
	/// The word for it.
	pub const fn label(self) -> &'static str {
		match self {
			Self::Table => "table",
			Self::View => "view",
			Self::Matview => "materialized view",
			Self::Foreign => "foreign table",
		}
	}
}

/// A column of a relation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
	/// Its name.
	pub name: String,
	/// Its type as the server prints it (`character varying(40)`).
	pub type_name: String,
	/// Whether it is declared NOT NULL.
	pub not_null: bool,
	/// Its default expression.
	pub default: Option<String>,
	/// Whether it is part of the primary key.
	pub pk: bool,
}

/// An index of a relation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Index {
	/// Its name.
	pub name: String,
	/// Whether it enforces uniqueness.
	pub unique: bool,
	/// Whether it is the primary key's index.
	pub primary: bool,
	/// Method and columns: `btree (a, b)`.
	pub def: String,
}

/// A table, view, materialized view or foreign table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relation {
	/// Its name.
	pub name: String,
	/// What it is.
	pub kind: RelKind,
	/// Its columns, in order.
	pub columns: Vec<Column>,
	/// Its indexes.
	pub indexes: Vec<Index>,
}

/// A schema and what is in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
	/// Its name.
	pub name: String,
	/// `pg_catalog`, `information_schema`: hidden unless asked for.
	pub system: bool,
	/// Its relations, by name.
	pub relations: Vec<Relation>,
}

/// Every schema the connection can see (in one database, for an engine that has several).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Catalog {
	/// The SQL the names are written in.
	pub dialect: Dialect,
	/// The database these schemas belong to; `None` for an engine whose connection is one database.
	pub database: Option<String>,
	/// The databases on the server that the login can see, when the engine has several (SQL Server); in the
	/// catalog of any of them.
	pub databases: Vec<String>,
	/// The schemas, by name.
	pub schemas: Vec<Schema>,
	/// The schemas an unqualified name is looked up in, in order (the session's search path, or the login's default
	/// schema).
	pub search_path: Vec<String>,
}

impl Catalog {
	/// Whether an unqualified name is looked up in `schema`.
	pub fn on_path(&self, schema: &str) -> bool {
		self.search_path.iter().any(|s| s == schema)
	}

	/// A relation's name as it should be written in SQL: quoted only if it must be, and qualified with its schema
	/// only when the schema is not on the search path.
	pub fn name_for_sql(&self, schema: &str, name: &str) -> String {
		let d = self.dialect;
		if self.on_path(schema) {
			d.render_ident(name)
		} else {
			format!("{}.{}", d.render_ident(schema), d.render_ident(name))
		}
	}

	/// Whether two names are the same name: exactly in PostgreSQL, ignoring case in SQL Server (its names follow the
	/// database's collation, case-insensitive by default).
	pub fn same(&self, a: &str, b: &str) -> bool {
		match self.dialect {
			Dialect::Postgres => a == b,
			Dialect::TSql => a.to_lowercase() == b.to_lowercase(),
		}
	}

	/// Finds a relation. Without a schema, the search path in order, then any other schema that has the name.
	pub fn find(&self, schema: Option<&str>, name: &str) -> Option<(&Schema, &Relation)> {
		let named = |n: &str| self.schemas.iter().find(|s| self.same(&s.name, n));
		match schema {
			Some(sch) => named(sch).and_then(|s| self.in_schema(s, name)),
			None => self
				.search_path
				.iter()
				.filter_map(|p| named(p))
				.find_map(|s| self.in_schema(s, name))
				.or_else(|| self.schemas.iter().filter(|s| !s.system).find_map(|s| self.in_schema(s, name)))
				.or_else(|| self.schemas.iter().find_map(|s| self.in_schema(s, name))),
		}
	}

	fn in_schema<'a>(&self, s: &'a Schema, name: &str) -> Option<(&'a Schema, &'a Relation)> {
		s.relations.iter().find(|r| self.same(&r.name, name)).map(|r| (s, r))
	}

	/// The relation count, for the sidebar's header.
	pub fn relation_count(&self) -> usize {
		self.schemas.iter().map(|s| s.relations.len()).sum()
	}
}

/// Words that cannot be a bare PostgreSQL table or column name.
pub(crate) fn is_reserved_pg(word: &str) -> bool {
	matches!(
		word,
		"all"
			| "analyse"
			| "analyze"
			| "and"
			| "any"
			| "array"
			| "as"
			| "asc"
			| "both"
			| "case"
			| "cast"
			| "check"
			| "collate"
			| "column"
			| "constraint"
			| "create"
			| "current_date"
			| "current_time"
			| "current_timestamp"
			| "current_user"
			| "default"
			| "deferrable"
			| "desc"
			| "distinct"
			| "do"
			| "else"
			| "end"
			| "except"
			| "false"
			| "fetch"
			| "for"
			| "foreign"
			| "from"
			| "grant"
			| "group"
			| "having"
			| "in"
			| "initially"
			| "intersect"
			| "into"
			| "lateral"
			| "leading"
			| "limit"
			| "localtime"
			| "localtimestamp"
			| "not"
			| "null"
			| "offset"
			| "on"
			| "only"
			| "or"
			| "order"
			| "placing"
			| "primary"
			| "references"
			| "returning"
			| "select"
			| "session_user"
			| "some"
			| "symmetric"
			| "table"
			| "then"
			| "to"
			| "trailing"
			| "true"
			| "union"
			| "unique"
			| "user"
			| "using"
			| "variadic"
			| "when"
			| "where"
			| "window"
			| "with"
	)
}

#[cfg(test)]
pub mod fixture {
	use super::*;

	fn col(name: &str, ty: &str, pk: bool) -> Column {
		Column { name: name.into(), type_name: ty.into(), not_null: pk, default: None, pk }
	}

	fn rel(name: &str, kind: RelKind, cols: &[(&str, &str, bool)]) -> Relation {
		Relation {
			name: name.into(),
			kind,
			columns: cols.iter().map(|(n, t, pk)| col(n, t, *pk)).collect(),
			indexes: Vec::new(),
		}
	}

	/// public.users(id pk, name, email), public.orders(id pk, user_id, total), public."Mixed Case"(Id), public."Sets"(SetNum pk, Name),
	/// sales.invoices(id pk, amount), sales.users_v (view), pg_catalog.pg_class.
	pub fn catalog() -> Catalog {
		Catalog {
			dialect: Dialect::Postgres,
			database: None,
			databases: Vec::new(),
			schemas: vec![
				Schema {
					name: "pg_catalog".into(),
					system: true,
					relations: vec![rel(
						"pg_class",
						RelKind::Table,
						&[("oid", "oid", false), ("relname", "name", false)],
					)],
				},
				Schema {
					name: "public".into(),
					system: false,
					relations: vec![
						rel("Mixed Case", RelKind::Table, &[("Id", "int4", true)]),
						rel("Sets", RelKind::Table, &[("SetNum", "int4", true), ("Name", "text", false)]),
						rel(
							"orders",
							RelKind::Table,
							&[("id", "int4", true), ("user_id", "int4", false), ("total", "numeric", false)],
						),
						rel(
							"users",
							RelKind::Table,
							&[("id", "int4", true), ("name", "text", false), ("email", "text", false)],
						),
					],
				},
				Schema {
					name: "sales".into(),
					system: false,
					relations: vec![
						rel("invoices", RelKind::Table, &[("id", "int4", true), ("amount", "numeric", false)]),
						rel("users_v", RelKind::View, &[("id", "int4", false), ("name", "text", false)]),
					],
				},
			],
			search_path: vec!["public".into()],
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn names_for_sql_quote_only_when_needed_and_qualify_only_off_the_path() {
		let c = fixture::catalog();
		assert_eq!(c.name_for_sql("public", "Sets"), "\"Sets\"");
		assert_eq!(c.name_for_sql("public", "orders"), "orders");
		assert_eq!(c.name_for_sql("sales", "invoices"), "sales.invoices");
	}

	#[test]
	fn find_prefers_public_for_a_bare_name() {
		let c = fixture::catalog();
		assert_eq!(c.find(None, "users").unwrap().0.name, "public");
		assert_eq!(c.find(None, "invoices").unwrap().0.name, "sales");
		assert_eq!(c.find(Some("sales"), "users_v").unwrap().1.kind, RelKind::View);
		assert!(c.find(Some("sales"), "users").is_none());
		assert!(c.find(None, "nope").is_none());
	}

	#[test]
	fn identifiers_are_quoted_when_they_must_be() {
		let pg = Dialect::Postgres;
		assert_eq!(pg.quote_ident(r#"a"b"#), r#""a""b""#);
		assert_eq!(pg.qualified("public", "My Table"), r#""public"."My Table""#);
		assert_eq!(pg.render_ident("users"), "users");
		assert_eq!(pg.render_ident("Users"), r#""Users""#);
		assert_eq!(pg.render_ident("my table"), r#""my table""#);
		assert_eq!(pg.render_ident("order"), r#""order""#);
		assert_eq!(pg.render_ident("1abc"), r#""1abc""#);
	}
}
