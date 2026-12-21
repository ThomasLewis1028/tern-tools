//! Row editing against a real PostgreSQL: describing tables, and updating, inserting and deleting rows through
//! the editing connection's command layer. Ignored by default; see `tests/postgres.rs` for how to start one.

use std::sync::Arc;

use tern_db::config::{Connection, Kind, SslMode};
use tern_db::driver::{self, Completed, DbError, Driver, Follow, Page, Remote, Request, Sessions, Shape, Sink, Target};
use tern_db::edit::{self, FieldKind, Form, Generated, KeyKind, Plan, RowData, TableInfo};
use tern_db::rowedit::{self, EditCommand, EditDone, EditOutput};
use tern_db::value::Value;

fn env(name: &str, default: &str) -> String {
	std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

fn remote(read_only: bool) -> Remote {
	Remote {
		target: Target {
			connection: Connection {
				name: "test".into(),
				kind: Kind::Postgres,
				ssh: None,
				host: "127.0.0.1".into(),
				port: env("TERN_DB_TEST_PORT", "5432").parse().expect("TERN_DB_TEST_PORT"),
				database: env("TERN_DB_TEST_DB", "test"),
				user: env("TERN_DB_TEST_USER", "test"),
				read_only,
				sslmode: SslMode::Prefer,
				container: None,
				instance: None,
				auth: None,
				encrypt: None,
				trust_server_certificate: None,
				token_command: None,
				create: false,
				visibility: tern_db::config::Visibility::default(),
			},
			via: None,
			database: None,
		},
		password: Some(env("TERN_DB_TEST_PASSWORD", "secret")),
	}
}

/// A statement's result: its shape and rows, read straight from a driver.
struct Grab {
	shape: Option<Shape>,
	rows: Vec<Vec<Value>>,
}

impl Sink for Grab {
	fn shape(&mut self, shape: &Shape) {
		self.shape = Some(shape.clone());
	}

	fn page(&mut self, page: Page) -> Follow {
		self.rows.extend(page.rows);
		Follow::Stop
	}
}

fn grab(d: &mut dyn Driver, sql: &str) -> Grab {
	let mut g = Grab { shape: None, rows: Vec::new() };
	let r: Result<Completed, DbError> =
		d.execute(&Request { sql: sql.to_owned(), page_size: 500, read_only: false, database: None }, &mut g);
	r.unwrap_or_else(|e| panic!("{sql}: {e}"));
	g
}

/// The editing connection's command layer, with an admin connection beside it for set-up and for "someone else".
struct Rig {
	edit: Sessions,
	admin: Box<dyn Driver>,
	next: u64,
	schema: String,
}

impl Rig {
	fn new(schema: &str, read_only: bool) -> Self {
		let mut admin = remote(false).connect().expect("connect");
		grab(admin.as_mut(), &format!("DROP SCHEMA IF EXISTS {schema} CASCADE"));
		grab(admin.as_mut(), &format!("CREATE SCHEMA {schema}"));
		Self { edit: Sessions::new(remote(read_only)), admin, next: 0, schema: schema.to_owned() }
	}

	fn sql(&mut self, sql: &str) {
		let sql = sql.replace("S.", &format!("{}.", self.schema));
		grab(self.admin.as_mut(), &sql);
	}

	fn cmd(&mut self, c: impl FnOnce(u64) -> EditCommand) -> EditDone {
		self.next += 1;
		rowedit::run(&mut self.edit, c(self.next))
	}

	fn table(&mut self, name: &str) -> Arc<TableInfo> {
		let oid = match &grab(self.admin.as_mut(), &format!("SELECT '{}.\"{name}\"'::regclass::oid", self.schema)).rows
			[0][0]
		{
			Value::Int(n) => u32::try_from(*n).unwrap(),
			other => panic!("{other:?}"),
		};
		match self.cmd(|id| EditCommand::Describe { id, database: None, oid }).result.expect("describe") {
			EditOutput::Described(t) => t,
			other => panic!("{other:?}"),
		}
	}

	/// The plan for `SELECT * FROM table`.
	fn plan(&mut self, name: &str) -> Plan {
		let t = self.table(name);
		let g = grab(self.admin.as_mut(), &format!("SELECT * FROM {}.\"{name}\"", self.schema));
		edit::plan(&g.shape.unwrap(), t).expect("editable")
	}

	fn read(&mut self, plan: &Plan, key: &[&str]) -> Option<RowData> {
		let key = key.iter().map(|s| (*s).to_owned()).collect();
		let (table, cols) = (Arc::clone(&plan.table), plan.cols.clone());
		match self.cmd(|id| EditCommand::Read { id, table, cols, key }).result.expect("read") {
			EditOutput::Row(r) => r,
			other => panic!("{other:?}"),
		}
	}

	fn update(
		&mut self,
		plan: &Plan,
		key: &[&str],
		xmin: &str,
		changes: &[(&str, Option<&str>)],
		write: bool,
	) -> EditDone {
		let key = key.iter().map(|s| (*s).to_owned()).collect();
		let changes = changes
			.iter()
			.map(|(c, v)| (plan.table.columns.iter().position(|x| x.name == *c).expect(c), v.map(str::to_owned)))
			.collect();
		let (table, cols, xmin) = (Arc::clone(&plan.table), plan.cols.clone(), xmin.to_owned());
		self.cmd(|id| EditCommand::Update { id, table, cols, key, xmin, changes, write })
	}

	fn col(plan: &Plan, name: &str) -> usize {
		plan.cols.iter().position(|&c| plan.table.columns[c].name == name).expect(name)
	}
}

fn updated(d: EditDone) -> Option<RowData> {
	match d.result.expect("update ran") {
		EditOutput::Updated(r) => r,
		other => panic!("{other:?}"),
	}
}

fn text(r: &RowData, plan: &Plan, col: &str) -> Option<String> {
	r.texts[Rig::col(plan, col)].clone()
}

const EVERYTHING: &str = "CREATE TABLE S.everything (\
	id serial PRIMARY KEY, t text, i int, n numeric(10,2), b bool, m S.mood, j jsonb, ts timestamp, tstz timestamptz, \
	d date, u uuid, ia int[], v varchar(5), gen int GENERATED ALWAYS AS (i * 2) STORED, \
	ident int GENERATED ALWAYS AS IDENTITY, made timestamptz DEFAULT now())";

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn a_table_is_described_with_types_keys_defaults_and_generated_columns() {
	let mut rig = Rig::new("tdbr_desc", false);
	rig.sql("CREATE TYPE S.mood AS ENUM ('happy','ok','sad')");
	rig.sql(EVERYTHING);
	rig.sql("CREATE TABLE S.nopk (a int, b text)");
	rig.sql("CREATE TABLE S.uniq (k int NOT NULL UNIQUE, v text)");
	rig.sql("CREATE TABLE S.nullable_unique (k int UNIQUE, v text)");
	rig.sql("CREATE TABLE S.pair (a int, b text, v text, PRIMARY KEY (a, b))");
	rig.sql("CREATE VIEW S.everyview AS SELECT id FROM S.everything");
	rig.sql("CREATE TABLE S.\"Sets\" (\"SetNum\" text PRIMARY KEY, \"Name\" text NOT NULL, \"Year\" int)");
	let t = rig.table("everything");
	let kinds: Vec<_> = t.columns.iter().map(|c| (c.name.as_str(), c.kind.clone())).collect();
	let expected: Vec<(&str, FieldKind)> = vec![
		("id", FieldKind::Integer(32)),
		("t", FieldKind::Text),
		("i", FieldKind::Integer(32)),
		("n", FieldKind::Numeric),
		("b", FieldKind::Bool),
		("m", FieldKind::Enum(vec!["happy".into(), "ok".into(), "sad".into()])),
		("j", FieldKind::Json),
		("ts", FieldKind::Timestamp),
		("tstz", FieldKind::Timestamp),
		("d", FieldKind::Date),
		("u", FieldKind::Uuid),
		("ia", FieldKind::Array),
		("v", FieldKind::Text),
		("gen", FieldKind::Integer(32)),
		("ident", FieldKind::Integer(32)),
		("made", FieldKind::Timestamp),
	];
	assert_eq!(kinds, expected);
	let by = |n: &str| t.columns.iter().find(|c| c.name == n).unwrap();
	assert_eq!(by("n").type_label, "numeric(10,2)");
	assert_eq!(by("n").type_name, "numeric", "casts carry no length: the column enforces it");
	assert_eq!(by("v").type_name, "character varying");
	assert_eq!(by("ia").type_name, "integer[]");
	assert!(by("m").type_name.ends_with(".mood"), "{}", by("m").type_name);
	assert_eq!(by("gen").generated, Generated::Stored);
	assert_eq!(by("ident").generated, Generated::IdentityAlways);
	assert!(by("made").default.as_deref().is_some_and(|d| d.contains("now()")));
	assert!(by("id").default.as_deref().is_some_and(|d| d.contains("nextval")));
	assert!(!by("id").nullable && by("t").nullable);
	assert_eq!((t.key.clone(), t.key_kind), (vec![0], KeyKind::Primary));
	assert_eq!(rig.table("nopk").key_kind, KeyKind::None);
	let u = rig.table("uniq");
	assert_eq!((u.key.clone(), u.key_kind), (vec![0], KeyKind::Unique), "a NOT NULL unique key identifies rows");
	assert_eq!(rig.table("nullable_unique").key_kind, KeyKind::None, "a nullable unique key does not");
	let p = rig.table("pair");
	assert_eq!(p.key, [0, 1], "a compound key, in key order");
	let v = rig.table("everyview");
	assert!(matches!(v.kind, tern_db::catalog::RelKind::View));
	let s = rig.table("Sets");
	assert_eq!((s.columns[0].name.as_str(), s.name.as_str()), ("SetNum", "Sets"));
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn every_type_updates_through_a_text_cast() {
	let mut rig = Rig::new("tdbr_types", false);
	rig.sql("CREATE TYPE S.mood AS ENUM ('happy','ok','sad')");
	rig.sql(EVERYTHING);
	rig.sql("INSERT INTO S.everything (t, i, n, b, m, j, ts, d, u, ia, v) VALUES ('a', 1, 1.50, false, 'ok', '{\"a\":1}', '2026-01-01 10:00:00', '2026-01-01', '123e4567-e89b-12d3-a456-426614174000', '{1,2}', 'abc')");
	let plan = rig.plan("everything");
	// `gen` and `ident` are in the result, but never written.
	let row = rig.read(&plan, &["1"]).expect("row 1");
	let changes: &[(&str, Option<&str>)] = &[
		("t", Some("héllo 'quoted' \"double\" \\ back\nnewline")),
		("i", Some("-42")),
		("n", Some("12345678.99")),
		("b", Some("true")),
		("m", Some("sad")),
		("j", Some("{\"k\": [1, 2, {\"z\": null}], \"s\": \"x\"}")),
		("ts", Some("2026-12-10 13:45:00.5")),
		("tstz", Some("2026-12-10 13:45:00+02")),
		("d", Some("2024-02-29")),
		("u", Some("{AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE}")),
		("ia", Some("{3,NULL,5}")),
		("v", Some("12345")),
	];
	let after = updated(rig.update(&plan, &["1"], &row.xmin, changes, true)).expect("updated");
	assert_ne!(after.xmin, row.xmin, "a new row version");
	let get = |c: &str| text(&after, &plan, c);
	assert_eq!(get("t").as_deref(), Some("héllo 'quoted' \"double\" \\ back\nnewline"));
	assert_eq!(get("i").as_deref(), Some("-42"));
	assert_eq!(get("n").as_deref(), Some("12345678.99"));
	assert_eq!(get("b").as_deref(), Some("true"));
	assert_eq!(get("m").as_deref(), Some("sad"));
	assert_eq!(get("j").as_deref(), Some("{\"k\": [1, 2, {\"z\": null}], \"s\": \"x\"}"));
	assert_eq!(get("ts").as_deref(), Some("2026-12-10 13:45:00.5"));
	assert_eq!(get("d").as_deref(), Some("2024-02-29"));
	assert_eq!(get("u").as_deref(), Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
	assert_eq!(get("ia").as_deref(), Some("{3,NULL,5}"));
	assert_eq!(get("v").as_deref(), Some("12345"));
	assert_eq!(get("gen").as_deref(), Some("-84"), "the generated column followed `i`");
	assert_eq!(after.values[Rig::col(&plan, "i")], Value::Int(-42));
	assert_eq!(after.values[Rig::col(&plan, "b")], Value::Bool(true));
	// What was read back is what a fresh read says.
	assert_eq!(rig.read(&plan, &["1"]), Some(after));
	// Values the column cannot hold are errors from the server, not silent truncation.
	for (col, bad) in [("v", "toolong"), ("i", "x"), ("m", "angry"), ("u", "nope"), ("j", "{"), ("d", "2026-02-30")] {
		let cur = rig.read(&plan, &["1"]).unwrap();
		let d = rig.update(&plan, &["1"], &cur.xmin, &[(col, Some(bad))], true);
		let e = d.result.expect_err(col);
		assert_eq!(e.kind, driver::ErrorKind::Server, "{col}: {e}");
		assert_eq!(rig.read(&plan, &["1"]).unwrap().xmin, cur.xmin, "{col}: nothing was written");
	}
	// An update that changes an unchanged-looking value in a generated column is refused by the server too.
	let cur = rig.read(&plan, &["1"]).unwrap();
	let e = rig.update(&plan, &["1"], &cur.xmin, &[("gen", Some("1"))], true).result.expect_err("generated");
	assert_eq!(e.code, "428C9");
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn null_and_the_empty_string_stay_apart() {
	let mut rig = Rig::new("tdbr_null", false);
	rig.sql("CREATE TABLE S.t (id int PRIMARY KEY, a text, b int)");
	rig.sql("INSERT INTO S.t VALUES (1, 'x', 5)");
	let plan = rig.plan("t");
	let r = rig.read(&plan, &["1"]).unwrap();
	let r = updated(rig.update(&plan, &["1"], &r.xmin, &[("a", Some("")), ("b", None)], true)).unwrap();
	assert_eq!((text(&r, &plan, "a"), text(&r, &plan, "b")), (Some(String::new()), None));
	assert_eq!((&r.values[1], &r.values[2]), (&Value::Text(String::new()), &Value::Null));
	let r = updated(rig.update(&plan, &["1"], &r.xmin, &[("a", None), ("b", Some("0"))], true)).unwrap();
	assert_eq!((text(&r, &plan, "a"), text(&r, &plan, "b")), (None, Some("0".to_owned())));
	// The literal text NULL is a string, not NULL.
	let r = updated(rig.update(&plan, &["1"], &r.xmin, &[("a", Some("NULL"))], true)).unwrap();
	assert_eq!(r.values[1], Value::Text("NULL".into()));
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn a_change_made_in_between_is_a_conflict_and_nothing_is_written() {
	let mut rig = Rig::new("tdbr_conflict", false);
	rig.sql("CREATE TABLE S.t (id int PRIMARY KEY, a text)");
	rig.sql("INSERT INTO S.t VALUES (1, 'orig')");
	let plan = rig.plan("t");
	let opened = rig.read(&plan, &["1"]).unwrap();
	// Someone else saves the same value even: the row version still changes.
	rig.sql("UPDATE S.t SET a = 'theirs' WHERE id = 1");
	let d = rig.update(&plan, &["1"], &opened.xmin, &[("a", Some("mine"))], true);
	assert!(updated(d).is_none(), "zero rows: a conflict");
	let now = rig.read(&plan, &["1"]).unwrap();
	assert_eq!(text(&now, &plan, "a").as_deref(), Some("theirs"), "their value stands");
	// The conflict card's Reload: read again, then save against the new version.
	let d = rig.update(&plan, &["1"], &now.xmin, &[("a", Some("mine"))], true);
	assert_eq!(text(&updated(d).unwrap(), &plan, "a").as_deref(), Some("mine"));
	// Deleted underneath: the update matches nothing, and a read says the row is gone.
	let cur = rig.read(&plan, &["1"]).unwrap();
	rig.sql("DELETE FROM S.t WHERE id = 1");
	assert!(updated(rig.update(&plan, &["1"], &cur.xmin, &[("a", Some("x"))], true)).is_none());
	assert!(rig.read(&plan, &["1"]).is_none());
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn insert_uses_defaults_for_what_is_not_given() {
	let mut rig = Rig::new("tdbr_insert", false);
	rig.sql("CREATE TYPE S.mood AS ENUM ('happy','ok','sad')");
	rig.sql(EVERYTHING);
	rig.sql("ALTER TABLE S.everything ALTER COLUMN t SET DEFAULT 'dflt'");
	rig.sql("INSERT INTO S.everything (t) VALUES ('seed')");
	let plan = rig.plan("everything");
	let t = |p: &Plan, values: Vec<(usize, Option<String>)>| {
		let (table, cols) = (Arc::clone(&p.table), p.cols.clone());
		(table, cols, values)
	};
	let col = |n: &str| plan.table.columns.iter().position(|c| c.name == n).unwrap();
	// Only `i` given: id, t, made, ident come from their defaults.
	let (table, cols, values) = t(&plan, vec![(col("i"), Some("7".into()))]);
	let done = rig.cmd(|id| EditCommand::Insert { id, table, cols, values, write: true });
	assert!(done.sql.as_deref().unwrap().starts_with("INSERT INTO "), "{:?}", done.sql);
	let EditOutput::Inserted(row) = done.result.expect("insert") else { panic!() };
	assert_eq!(text(&row, &plan, "i").as_deref(), Some("7"));
	assert_eq!(text(&row, &plan, "t").as_deref(), Some("dflt"));
	assert_eq!(text(&row, &plan, "id").as_deref(), Some("2"), "the serial");
	assert_eq!(text(&row, &plan, "gen").as_deref(), Some("14"));
	assert!(text(&row, &plan, "made").is_some());
	assert_eq!(text(&row, &plan, "m"), None, "no default is NULL");
	// An explicit NULL beats the default.
	let (table, cols, values) = t(&plan, vec![(col("t"), None)]);
	let done = rig.cmd(|id| EditCommand::Insert { id, table, cols, values, write: true });
	let EditOutput::Inserted(row) = done.result.expect("insert") else { panic!() };
	assert_eq!(text(&row, &plan, "t"), None);
	// Nothing given at all: DEFAULT VALUES.
	let (table, cols, values) = t(&plan, vec![]);
	let done = rig.cmd(|id| EditCommand::Insert { id, table, cols, values, write: true });
	assert!(done.sql.as_deref().unwrap().contains("DEFAULT VALUES"));
	let EditOutput::Inserted(row) = done.result.expect("insert") else { panic!() };
	assert_eq!(text(&row, &plan, "t").as_deref(), Some("dflt"));
	// The form builds the same insert: untouched fields are not sent.
	let mut form = Form::blank(&plan);
	let i = Rig::col(&plan, "i");
	form.fields[i].buf.set_text("9");
	form.fields[i].touched = true;
	let changes = form.changes(&plan.table);
	assert_eq!(changes.len(), 1);
	let (table, cols) = (Arc::clone(&plan.table), plan.cols.clone());
	let done = rig.cmd(|id| EditCommand::Insert { id, table, cols, values: changes, write: true });
	assert!(matches!(done.result, Ok(EditOutput::Inserted(_))));
	// A constraint failure reaches the person as the server's error, and nothing is inserted.
	rig.sql("CREATE TABLE S.strict (id int PRIMARY KEY, a text NOT NULL)");
	let p = rig.plan("strict");
	let (table, cols) = (Arc::clone(&p.table), p.cols.clone());
	let done = rig.cmd(|id| EditCommand::Insert { id, table, cols, values: vec![(0, Some("1".into()))], write: true });
	assert_eq!(done.result.expect_err("not null").code, "23502");
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn delete_removes_one_row_and_a_stale_version_is_a_conflict() {
	let mut rig = Rig::new("tdbr_delete", false);
	rig.sql("CREATE TABLE S.pair (a int, b text, v text, PRIMARY KEY (a, b))");
	rig.sql("INSERT INTO S.pair VALUES (1, 'x', 'one'), (1, 'y', 'two'), (2, 'x', 'three')");
	let plan = rig.plan("pair");
	let del = |rig: &mut Rig, key: &[&str], xmin: &str| {
		let (table, key, xmin) =
			(Arc::clone(&plan.table), key.iter().map(|s| (*s).to_owned()).collect(), xmin.to_owned());
		rig.cmd(|id| EditCommand::Delete { id, table, key, xmin, write: true })
	};
	// A compound key matches one row.
	let r = rig.read(&plan, &["1", "y"]).unwrap();
	let d = del(&mut rig, &["1", "y"], &r.xmin);
	assert!(d.sql.as_deref().unwrap().contains("DELETE FROM"));
	assert!(matches!(d.result, Ok(EditOutput::Deleted(true))));
	assert!(rig.read(&plan, &["1", "y"]).is_none());
	assert!(rig.read(&plan, &["1", "x"]).is_some() && rig.read(&plan, &["2", "x"]).is_some());
	// Someone changed the row after it was read: the delete matches nothing.
	let r = rig.read(&plan, &["2", "x"]).unwrap();
	rig.sql("UPDATE S.pair SET v = 'changed' WHERE a = 2");
	let d = del(&mut rig, &["2", "x"], &r.xmin);
	assert!(matches!(d.result, Ok(EditOutput::Deleted(false))), "a conflict, not an error");
	assert!(rig.read(&plan, &["2", "x"]).is_some(), "the row is still there");
	// With the fresh version it goes.
	let r = rig.read(&plan, &["2", "x"]).unwrap();
	assert!(matches!(del(&mut rig, &["2", "x"], &r.xmin).result, Ok(EditOutput::Deleted(true))));
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn results_that_cannot_be_edited_say_why() {
	let mut rig = Rig::new("tdbr_refuse", false);
	rig.sql("CREATE TABLE S.nopk (a int, b text)");
	rig.sql("CREATE TABLE S.a (id int PRIMARY KEY, x text)");
	rig.sql("CREATE TABLE S.b (id int PRIMARY KEY, y text)");
	rig.sql("CREATE VIEW S.av AS SELECT id, x FROM S.a");
	rig.sql("INSERT INTO S.nopk VALUES (1, 'x')");
	let schema = rig.schema.clone();
	let why = |rig: &mut Rig, sql: &str| -> String {
		if let Some(p) = edit::statement_problem(tern_db::dialect::Dialect::Postgres, sql) {
			return p.to_owned();
		}
		let g = grab(rig.admin.as_mut(), sql);
		let shape = g.shape.unwrap();
		let Some(src) = shape.source.clone() else { return "no single source table".to_owned() };
		let t = match rig.cmd(|id| EditCommand::Describe { id, database: None, oid: src.oid }).result.expect("describe")
		{
			EditOutput::Described(t) => t,
			other => panic!("{other:?}"),
		};
		edit::plan(&shape, t).err().unwrap_or_default()
	};
	assert!(why(&mut rig, &format!("SELECT * FROM {schema}.nopk")).contains("no primary key"));
	assert!(why(&mut rig, &format!("SELECT * FROM {schema}.a JOIN {schema}.b USING (id)")).contains("joins"));
	assert!(why(&mut rig, &format!("SELECT * FROM {schema}.a, {schema}.b")).contains("joins"));
	assert!(why(&mut rig, &format!("SELECT x FROM {schema}.a")).contains("key column id isn't in the result"));
	assert!(why(&mut rig, &format!("SELECT id, upper(x) FROM {schema}.a")).contains("no single source table"));
	assert!(why(&mut rig, &format!("SELECT * FROM {schema}.av")).contains("views"));
	assert!(why(&mut rig, &format!("SELECT x, count(*) FROM {schema}.a GROUP BY x")).contains("GROUP BY"));
	assert_eq!(why(&mut rig, &format!("SELECT id, x FROM {schema}.a WHERE id IN (SELECT id FROM {schema}.b)")), "");
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn a_read_only_connection_refuses_writes_until_they_are_allowed() {
	let mut rig = Rig::new("tdbr_ro", true);
	rig.sql("CREATE TABLE S.t (id int PRIMARY KEY, a text)");
	rig.sql("INSERT INTO S.t VALUES (1, 'x')");
	let plan = rig.plan("t");
	// Reading works on the read-only connection.
	let r = rig.read(&plan, &["1"]).unwrap();
	// Not allowed: the server's own READ ONLY transaction refuses.
	let e = rig.update(&plan, &["1"], &r.xmin, &[("a", Some("y"))], false).result.expect_err("read-only");
	assert_eq!(e.code, "25006", "{e}");
	let (table, cols) = (Arc::clone(&plan.table), plan.cols.clone());
	let e = rig
		.cmd(|id| EditCommand::Insert { id, table, cols, values: vec![(0, Some("2".into()))], write: false })
		.result
		.expect_err("ro");
	assert_eq!(e.code, "25006");
	let (table, key, xmin) = (Arc::clone(&plan.table), vec!["1".to_owned()], r.xmin.clone());
	let e = rig.cmd(|id| EditCommand::Delete { id, table, key, xmin, write: false }).result.expect_err("ro");
	assert_eq!(e.code, "25006");
	assert_eq!(rig.read(&plan, &["1"]).unwrap().xmin, r.xmin, "nothing changed");
	// "Allow writes this session": the same connection, now with READ WRITE transactions, though its session
	// default is still read-only.
	let after = updated(rig.update(&plan, &["1"], &r.xmin, &[("a", Some("y"))], true)).expect("allowed");
	assert_eq!(text(&after, &plan, "a").as_deref(), Some("y"));
	// And a read afterwards is READ ONLY again: it never writes.
	assert!(rig.read(&plan, &["1"]).is_some());
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn pascal_case_names_work_in_every_statement() {
	let mut rig = Rig::new("tdbr_pascal", false);
	rig.sql("CREATE TABLE S.\"Sets\" (\"SetNum\" text PRIMARY KEY, \"Name\" text NOT NULL, \"Year\" int, \"NumParts\" int DEFAULT 0)");
	rig.sql("INSERT INTO S.\"Sets\" VALUES ('75192-1', 'Millennium Falcon', 2017, 7541)");
	let plan = rig.plan("Sets");
	let r = rig.read(&plan, &["75192-1"]).expect("read");
	let d = rig.update(&plan, &["75192-1"], &r.xmin, &[("Name", Some("UCS Falcon")), ("Year", None)], true);
	let sql = d.sql.clone().unwrap();
	assert!(sql.contains("\"Sets\" AS t SET \"Name\" = $1::text::text, \"Year\" = $2::text::integer"), "{sql}");
	assert!(!sql.contains("UCS"), "values are bound, never written into the statement");
	let r = updated(d).unwrap();
	assert_eq!((text(&r, &plan, "Name").as_deref(), text(&r, &plan, "Year")), (Some("UCS Falcon"), None));
	let (table, cols) = (Arc::clone(&plan.table), plan.cols.clone());
	let values = vec![(0, Some("10333-1".into())), (1, Some("Rivendell".into()))];
	let done = rig.cmd(|id| EditCommand::Insert { id, table, cols, values, write: true });
	assert!(done.sql.as_deref().unwrap().contains("(\"SetNum\", \"Name\") VALUES"));
	let EditOutput::Inserted(row) = done.result.unwrap() else { panic!() };
	assert_eq!(text(&row, &plan, "NumParts").as_deref(), Some("0"), "default");
	let (table, key, xmin) = (Arc::clone(&plan.table), vec!["10333-1".to_owned()], row.xmin);
	let done = rig.cmd(|id| EditCommand::Delete { id, table, key, xmin, write: true });
	assert!(
		done.sql
			.as_deref()
			.unwrap()
			.contains("DELETE FROM \"tdbr_pascal\".\"Sets\" AS t WHERE t.\"SetNum\" = $1::text::text")
	);
	assert!(matches!(done.result, Ok(EditOutput::Deleted(true))));
}
