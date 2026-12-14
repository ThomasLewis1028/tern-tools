//! The schema sidebar's rows: the catalogs flattened to what is visible, given what is expanded.
//!
//! Drawn as a `list` of `item`s rather than Tern's `tree` kind: a `tree` reports only chevron toggles, so a
//! click on a table or a double click could not reach the program.
//!
//! A connection to a server has several databases: its rows start at the databases, and a database that is open shows
//! its schemas, tables and views, columns and indexes one level further in (DEC-031; PostgreSQL's too, DEC-042). Only
//! a catalog without a database list (a connection whose engine reports none) starts at the schemas.

use std::collections::{HashMap, HashSet};

use crate::catalog::{Catalog, RelKind};
use crate::dialect::Dialect;

/// What a row stands for. The first string of each is the database (empty for an engine with one per connection).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
	/// A database.
	Database(String),
	/// A schema.
	Schema(String, String),
	/// A table, view, materialized view or foreign table.
	Relation(String, String, String, RelKind),
	/// A column of a relation.
	Column(String, String, String, String),
	/// An index of a relation.
	Index(String, String, String, String),
	/// A note (nothing here).
	Note,
}

impl Target {
	/// The database the row is in; `None` for a note.
	pub fn database(&self) -> Option<&str> {
		match self {
			Self::Database(d)
			| Self::Schema(d, _)
			| Self::Relation(d, ..)
			| Self::Column(d, ..)
			| Self::Index(d, ..) => Some(d),
			Self::Note => None,
		}
	}
}

/// One visible row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
	/// Stable across rebuilds: `schema`, `schema\u{1f}relation`, and so on. The expansion state is kept by it.
	pub id: String,
	/// 0 for the top level.
	pub depth: usize,
	/// What it is.
	pub target: Target,
	/// The name.
	pub label: String,
	/// Muted text after it.
	pub detail: String,
	/// Right-aligned marker (`PK`, `unique`).
	pub value: String,
	/// Whether it has children to show.
	pub expandable: bool,
	/// Whether they are shown.
	pub open: bool,
	/// A database the person chose not to show, listed only because a console is bound to it. Nothing under it is read
	/// and it does not open.
	pub hidden: bool,
}

/// A database of the connection as the rows list it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
	/// Its name.
	pub name: String,
	/// Hidden by the person, and here only for a console that works in it (DEC-044).
	pub hidden: bool,
}

impl Listed {
	/// A database the sidebar shows.
	pub fn shown(name: impl Into<String>) -> Self {
		Self { name: name.into(), hidden: false }
	}

	/// A hidden database that a console is bound to.
	pub fn hidden(name: impl Into<String>) -> Self {
		Self { name: name.into(), hidden: true }
	}
}

const SEP: char = '\u{1f}';

/// What the rows are made from.
pub struct Tree<'a> {
	/// The databases of a server that has several, in order; empty for an engine with one per connection.
	pub databases: &'a [Listed],
	/// The catalogs read so far, by database (`""` for an engine with one).
	pub catalogs: &'a HashMap<String, Catalog>,
	/// Databases whose catalog is being read.
	pub loading: &'a HashSet<String>,
}

/// The id of a database row.
pub fn database_id(database: &str) -> String {
	format!("d{SEP}{database}")
}

/// The rows of `tree`. `expanded` holds the ids of open databases, schemas and relations.
pub fn rows(tree: &Tree<'_>, expanded: &HashSet<String>) -> Vec<Row> {
	let mut out = Vec::new();
	if tree.databases.is_empty() {
		if let Some(c) = tree.catalogs.get("") {
			schema_rows(&mut out, c, expanded, "", 0);
		}
		return out;
	}
	for Listed { name: db, hidden } in tree.databases {
		let id = database_id(db);
		if *hidden {
			out.push(Row {
				id,
				depth: 0,
				target: Target::Database(db.clone()),
				label: db.clone(),
				detail: "a console is open in it".to_owned(),
				value: "hidden".to_owned(),
				expandable: false,
				open: false,
				hidden: true,
			});
			continue;
		}
		let open = expanded.contains(&id);
		let catalog = tree.catalogs.get(db);
		let detail = match catalog {
			Some(c) => {
				let n = c.schemas.len();
				format!("{n} schema{}", if n == 1 { "" } else { "s" })
			}
			None if tree.loading.contains(db) => "loading…".to_owned(),
			None => String::new(),
		};
		out.push(Row {
			id,
			depth: 0,
			target: Target::Database(db.clone()),
			label: db.clone(),
			detail,
			value: String::new(),
			expandable: true,
			open,
			hidden: false,
		});
		if open && let Some(c) = catalog {
			schema_rows(&mut out, c, expanded, db, 1);
		}
	}
	out
}

fn schema_rows(out: &mut Vec<Row>, catalog: &Catalog, expanded: &HashSet<String>, db: &str, depth: usize) {
	let prefix = if db.is_empty() { String::new() } else { format!("{db}{SEP}") };
	for s in &catalog.schemas {
		let sid = format!("{prefix}{}", s.name);
		let open = expanded.contains(&sid);
		let n = s.relations.len();
		out.push(Row {
			id: sid.clone(),
			depth,
			target: Target::Schema(db.to_owned(), s.name.clone()),
			label: s.name.clone(),
			detail: format!("{n} relation{}", if n == 1 { "" } else { "s" }),
			value: String::new(),
			expandable: n > 0,
			open: open && n > 0,
			hidden: false,
		});
		if !(open && n > 0) {
			continue;
		}
		for r in &s.relations {
			let id = format!("{sid}{SEP}{}", r.name);
			let open = expanded.contains(&id);
			let expandable = !r.columns.is_empty() || !r.indexes.is_empty();
			out.push(Row {
				id: id.clone(),
				depth: depth + 1,
				target: Target::Relation(db.to_owned(), s.name.clone(), r.name.clone(), r.kind),
				label: r.name.clone(),
				detail: r.kind.label().to_owned(),
				value: String::new(),
				expandable,
				open: open && expandable,
				hidden: false,
			});
			if !(open && expandable) {
				continue;
			}
			for c in &r.columns {
				let mut detail = c.type_name.clone();
				if c.not_null && !c.pk {
					detail.push_str(" · not null");
				}
				if let Some(d) = &c.default {
					detail.push_str(&format!(" · default {d}"));
				}
				out.push(Row {
					id: format!("{id}{SEP}c{SEP}{}", c.name),
					depth: depth + 2,
					target: Target::Column(db.to_owned(), s.name.clone(), r.name.clone(), c.name.clone()),
					label: c.name.clone(),
					detail,
					value: if c.pk { "PK".to_owned() } else { String::new() },
					expandable: false,
					open: false,
					hidden: false,
				});
			}
			for i in &r.indexes {
				out.push(Row {
					id: format!("{id}{SEP}i{SEP}{}", i.name),
					depth: depth + 2,
					target: Target::Index(db.to_owned(), s.name.clone(), r.name.clone(), i.name.clone()),
					label: i.name.clone(),
					detail: i.def.clone(),
					value: if i.primary {
						"primary".to_owned()
					} else if i.unique {
						"unique".to_owned()
					} else {
						String::new()
					},
					expandable: false,
					open: false,
					hidden: false,
				});
			}
		}
	}
}

/// The fully qualified, always-quoted name of a row, for copying: `"schema"."name"`, `[db].[schema].[name]`.
pub fn qualified_name(dialect: Dialect, target: &Target) -> Option<String> {
	let q = |s: &str| dialect.quote_ident(s);
	let rel = |db: &str, s: &str, r: &str| {
		if db.is_empty() { format!("{}.{}", q(s), q(r)) } else { format!("{}.{}.{}", q(db), q(s), q(r)) }
	};
	Some(match target {
		Target::Database(d) => q(d),
		Target::Schema(d, s) => {
			if d.is_empty() {
				q(s)
			} else {
				format!("{}.{}", q(d), q(s))
			}
		}
		Target::Relation(d, s, r, _) => rel(d, s, r),
		Target::Index(d, s, _, name) => rel(d, s, name),
		Target::Column(d, s, r, c) => format!("{}.{}", rel(d, s, r), q(c)),
		Target::Note => return None,
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::catalog::fixture::catalog;

	fn open(ids: &[&str]) -> HashSet<String> {
		ids.iter().map(|s| (*s).to_owned()).collect()
	}

	fn tree(c: Catalog) -> (Vec<Listed>, HashMap<String, Catalog>) {
		(Vec::new(), HashMap::from([(String::new(), c)]))
	}

	fn pg_rows(c: Catalog, expanded: &HashSet<String>) -> Vec<Row> {
		let (dbs, cats) = tree(c);
		rows(&Tree { databases: &dbs, catalogs: &cats, loading: &HashSet::new() }, expanded)
	}

	#[test]
	fn everything_starts_collapsed_to_the_schemas() {
		let r = pg_rows(catalog(), &HashSet::new());
		let labels: Vec<&str> = r.iter().map(|r| r.label.as_str()).collect();
		assert_eq!(labels, ["pg_catalog", "public", "sales"]);
		assert_eq!(r[1].detail, "4 relations");
		assert!(r.iter().all(|r| r.depth == 0 && !r.open));
	}

	#[test]
	fn an_open_schema_shows_its_relations_and_an_open_relation_its_columns() {
		let r = pg_rows(catalog(), &open(&["public", &format!("public{SEP}users")]));
		let labels: Vec<(usize, &str)> = r.iter().map(|r| (r.depth, r.label.as_str())).collect();
		assert_eq!(
			labels,
			[
				(0, "pg_catalog"),
				(0, "public"),
				(1, "Mixed Case"),
				(1, "Sets"),
				(1, "orders"),
				(1, "users"),
				(2, "id"),
				(2, "name"),
				(2, "email"),
				(0, "sales"),
			]
		);
		let users = r.iter().find(|r| r.label == "users").unwrap();
		assert!(users.open && users.expandable);
		assert_eq!(users.detail, "table");
		let id = r.iter().find(|r| r.label == "id").unwrap();
		assert_eq!(id.value, "PK");
		assert_eq!(id.detail, "int4");
	}

	#[test]
	fn columns_carry_not_null_and_default_and_relations_their_indexes() {
		let mut c = catalog();
		let users = &mut c.schemas[1].relations[3];
		users.columns[1].not_null = true;
		users.columns[2].default = Some("'n/a'::text".into());
		users.indexes.push(crate::catalog::Index {
			name: "users_email_key".into(),
			unique: true,
			primary: false,
			def: "btree (email)".into(),
		});
		let r = pg_rows(c, &open(&["public", &format!("public{SEP}users")]));
		let name = r.iter().find(|r| r.label == "name").unwrap();
		assert_eq!(name.detail, "text · not null");
		let email = r.iter().find(|r| r.label == "email").unwrap();
		assert_eq!(email.detail, "text · default 'n/a'::text");
		let idx = r.iter().find(|r| r.label == "users_email_key").unwrap();
		assert_eq!((idx.detail.as_str(), idx.value.as_str()), ("btree (email)", "unique"));
		assert!(matches!(idx.target, Target::Index(..)));
	}

	#[test]
	fn a_relation_open_inside_a_closed_schema_stays_hidden() {
		let r = pg_rows(catalog(), &open(&[&format!("public{SEP}users")]));
		assert!(r.iter().all(|r| r.depth == 0));
	}

	#[test]
	fn copied_names_are_fully_qualified_and_quoted() {
		let pg = Dialect::Postgres;
		let e = String::new;
		assert_eq!(qualified_name(pg, &Target::Schema(e(), "public".into())).as_deref(), Some("\"public\""));
		assert_eq!(
			qualified_name(pg, &Target::Relation(e(), "public".into(), "Sets".into(), RelKind::Table)).as_deref(),
			Some("\"public\".\"Sets\"")
		);
		assert_eq!(
			qualified_name(pg, &Target::Column(e(), "public".into(), "Sets".into(), "SetNum".into())).as_deref(),
			Some("\"public\".\"Sets\".\"SetNum\"")
		);
		assert_eq!(
			qualified_name(pg, &Target::Index(e(), "public".into(), "Sets".into(), "Sets_pkey".into())).as_deref(),
			Some("\"public\".\"Sets_pkey\"")
		);
		assert_eq!(qualified_name(pg, &Target::Note), None);
		assert_eq!(
			qualified_name(
				Dialect::TSql,
				&Target::Relation("Lego".into(), "dbo".into(), "Sets".into(), RelKind::Table)
			)
			.as_deref(),
			Some("[Lego].[dbo].[Sets]")
		);
	}

	#[test]
	fn a_sql_server_connection_starts_at_its_databases_and_loads_one_when_it_opens() {
		let dbs = vec![Listed::shown("Lego"), Listed::shown("Other")];
		let mut cat = catalog();
		cat.database = Some("Lego".into());
		let cats = HashMap::from([("Lego".to_owned(), cat)]);
		let loading = HashSet::from(["Other".to_owned()]);
		let t = Tree { databases: &dbs, catalogs: &cats, loading: &loading };
		let closed = rows(&t, &HashSet::new());
		assert_eq!(closed.iter().map(|r| (r.depth, r.label.as_str())).collect::<Vec<_>>(), [(0, "Lego"), (0, "Other")]);
		assert_eq!(closed[0].detail, "3 schemas");
		assert_eq!(closed[1].detail, "loading…", "a database whose catalog is on its way says so");
		let both = rows(&t, &open(&[&database_id("Lego"), &database_id("Other"), &format!("Lego{SEP}public")]));
		let labels: Vec<(usize, &str)> = both.iter().map(|r| (r.depth, r.label.as_str())).collect();
		assert_eq!(
			&labels[..8],
			[
				(0, "Lego"),
				(1, "pg_catalog"),
				(1, "public"),
				(2, "Mixed Case"),
				(2, "Sets"),
				(2, "orders"),
				(2, "users"),
				(1, "sales")
			]
		);
		assert_eq!(labels.last(), Some(&(0, "Other")), "an open database without a catalog shows nothing under it yet");
		let sets = both.iter().find(|r| r.label == "Sets").unwrap();
		assert_eq!(sets.target, Target::Relation("Lego".into(), "public".into(), "Sets".into(), RelKind::Table));
	}

	#[test]
	fn a_hidden_database_a_console_works_in_is_listed_greyed_and_never_opens() {
		let dbs = vec![Listed::shown("Lego"), Listed::hidden("Other")];
		let mut cat = catalog();
		cat.database = Some("Lego".into());
		let cats = HashMap::from([("Lego".to_owned(), cat)]);
		// Even a stale "open" for it (from before it was hidden) shows nothing under it and asks for no catalog.
		let t = Tree { databases: &dbs, catalogs: &cats, loading: &HashSet::new() };
		let r = rows(&t, &open(&[&database_id("Other")]));
		assert_eq!(r.iter().map(|r| (r.depth, r.label.as_str())).collect::<Vec<_>>(), [(0, "Lego"), (0, "Other")]);
		let other = &r[1];
		assert_eq!((other.value.as_str(), other.hidden, other.expandable, other.open), ("hidden", true, false, false));
		assert!(!r[0].hidden);
	}
}
