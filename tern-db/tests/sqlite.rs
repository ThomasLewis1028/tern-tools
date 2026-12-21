//! The SQLite driver against real files in the temp folder. No server is needed, so these run everywhere, CI included.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use tern_db::catalog::{RelKind, Scope};
use tern_db::config::{Connection, Kind};
use tern_db::driver::{
	self, Completed, DbError, Driver, ErrorKind, Follow, Message, Page, Remote, Request, Shape, Sink, Target,
};
use tern_db::edit::{self, KeyKind};
use tern_db::rowedit::{self, EditCommand, EditOutput};
use tern_db::value::Value;
use tern_db::worker::{self, Command, DISPLAY_CAP, Event};

/// A folder that goes away with the test.
struct Dir(PathBuf);

impl Dir {
	fn new(tag: &str) -> Self {
		let p = std::env::temp_dir().join(format!("tern-db-sqlite-{}-{tag}", std::process::id()));
		let _ = std::fs::remove_dir_all(&p);
		std::fs::create_dir_all(&p).unwrap();
		Self(p)
	}

	fn db(&self) -> PathBuf {
		self.0.join("data.db")
	}
}

impl Drop for Dir {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

fn conn(path: &Path, read_only: bool, create: bool) -> Connection {
	Connection::file("t", path.to_string_lossy().into_owned(), read_only, create)
}

fn open(path: &Path, read_only: bool) -> Result<Box<dyn Driver>, DbError> {
	driver::connect(&Target::new(conn(path, read_only, false), None), None)
}

/// A file with a few tables, written through the driver itself.
fn seeded(dir: &Dir) -> Box<dyn Driver> {
	let mut d = driver::connect(&Target::new(conn(&dir.db(), false, true), None), None).unwrap();
	for sql in [
		"CREATE TABLE sets (num TEXT PRIMARY KEY, name TEXT NOT NULL, year INTEGER, rating REAL, active BOOLEAN, img BLOB)",
		"INSERT INTO sets VALUES ('a-1', 'Castle', 2020, 4.5, 1, x'00ff'), ('b-2', 'Ship', 2021, NULL, 0, NULL), \
		 ('c-3', 'Tower', NULL, 3.25, NULL, NULL)",
		"CREATE TABLE notes (body TEXT, at DATETIME)",
		"INSERT INTO notes VALUES ('first', '2026-01-02 03:04:05'), ('second', NULL)",
		"CREATE TABLE pairs (a INTEGER, b TEXT, v TEXT, PRIMARY KEY (a, b)) WITHOUT ROWID",
		"INSERT INTO pairs VALUES (1, 'x', 'one'), (2, 'y', 'two')",
		"CREATE TABLE ids (id INTEGER PRIMARY KEY, label TEXT)",
		"INSERT INTO ids (label) VALUES ('p'), ('q')",
		"CREATE VIEW recent AS SELECT * FROM sets WHERE year >= 2021",
		"CREATE INDEX sets_year ON sets (year)",
		"CREATE UNIQUE INDEX sets_name ON sets (name)",
	] {
		run(d.as_mut(), sql, false).unwrap();
	}
	d
}

/// One statement's outcome as a test reads it.
#[derive(Default)]
struct Grab {
	shape: Option<Shape>,
	pages: Vec<Page>,
	messages: Vec<Message>,
	/// Pages to read before stopping; `None`: all.
	pages_wanted: Option<usize>,
}

impl Sink for Grab {
	fn shape(&mut self, shape: &Shape) {
		self.shape = Some(shape.clone());
	}

	fn page(&mut self, page: Page) -> Follow {
		self.pages.push(page);
		if self.pages_wanted.is_some_and(|n| self.pages.len() >= n) { Follow::Stop } else { Follow::More }
	}

	fn message(&mut self, message: Message) {
		self.messages.push(message);
	}
}

fn request(sql: &str, read_only: bool, page_size: usize) -> Request {
	Request { sql: sql.to_owned(), page_size, read_only, database: None }
}

fn run(d: &mut dyn Driver, sql: &str, read_only: bool) -> Result<(Completed, Grab), DbError> {
	run_pages(d, sql, read_only, 500, None)
}

fn run_pages(
	d: &mut dyn Driver,
	sql: &str,
	read_only: bool,
	page_size: usize,
	pages_wanted: Option<usize>,
) -> Result<(Completed, Grab), DbError> {
	let mut g = Grab { pages_wanted, ..Grab::default() };
	let done = d.execute(&request(sql, read_only, page_size), &mut g)?;
	Ok((done, g))
}

fn rows(g: &Grab) -> Vec<Vec<Value>> {
	g.pages.iter().flat_map(|p| p.rows.clone()).collect()
}

fn text(s: &str) -> Value {
	Value::Text(s.to_owned())
}

#[test]
fn a_missing_file_is_an_error_unless_it_may_be_made() {
	let dir = Dir::new("missing");
	let e = open(&dir.db(), false).err().expect("no such file");
	assert_eq!(e.kind, ErrorKind::Connection);
	assert!(e.message.contains("does not exist"), "{}", e.message);
	assert!(!dir.db().exists(), "a typo must not make a database");
	let made = driver::connect(&Target::new(conn(&dir.db(), false, true), None), None).unwrap();
	assert!(made.server_version().starts_with("SQLite 3."), "{}", made.server_version());
	assert!(dir.db().exists());
	let e = open(&dir.0, false).err().expect("a folder");
	assert!(e.message.contains("folder"), "{}", e.message);
}

#[test]
fn a_file_that_is_not_a_database_is_refused_when_it_is_opened() {
	let dir = Dir::new("notdb");
	std::fs::write(dir.db(), "this is not a database, it is just text, and long enough to fill a header....").unwrap();
	let e = open(&dir.db(), true).err().expect("not a database");
	assert_eq!(e.kind, ErrorKind::Connection);
	assert!(e.message.contains("not a SQLite database"), "{}", e.message);
}

#[test]
fn values_keep_their_types_and_big_integers_are_exact() {
	let dir = Dir::new("types");
	let mut d = seeded(&dir);
	run(d.as_mut(), "CREATE TABLE big (n INTEGER, f REAL, t TEXT, b BLOB, x)", false).unwrap();
	run(d.as_mut(), "INSERT INTO big VALUES (9007199254740993, 1.5, 'é', x'dead', 'mixed')", false).unwrap();
	run(d.as_mut(), "INSERT INTO big VALUES (-9223372036854775808, NULL, '', zeroblob(0), 7)", false).unwrap();
	let (_, g) = run(d.as_mut(), "SELECT n, f, t, b, x FROM big", true).unwrap();
	let cols = &g.shape.as_ref().unwrap().columns;
	assert_eq!(cols.iter().map(|c| c.type_name.as_str()).collect::<Vec<_>>(), ["INTEGER", "REAL", "TEXT", "BLOB", ""]);
	let all = rows(&g);
	assert_eq!(
		all[0],
		vec![
			Value::Int(9_007_199_254_740_993),
			Value::Float(1.5),
			text("é"),
			Value::Bytes(vec![0xde, 0xad]),
			text("mixed")
		]
	);
	assert_eq!(all[1][0], Value::Int(i64::MIN));
	assert_eq!(all[1][1], Value::Null);
	assert_eq!(all[1][4], Value::Int(7), "an untyped column holds what it is given");
	assert_eq!(all[0][0].display(), "9007199254740993", "no float rounding on the way to the screen");
}

#[test]
fn a_declared_flag_or_date_is_drawn_as_one_but_holds_what_the_file_holds() {
	let dir = Dir::new("hints");
	let mut d = seeded(&dir);
	let (_, g) = run(d.as_mut(), "SELECT active FROM sets ORDER BY num", true).unwrap();
	assert_eq!(rows(&g), vec![vec![Value::Bool(true)], vec![Value::Bool(false)], vec![Value::Null]]);
	let (_, g) = run(d.as_mut(), "SELECT at FROM notes ORDER BY body", true).unwrap();
	assert_eq!(rows(&g)[0], vec![Value::Temporal("2026-01-02 03:04:05".to_owned())]);
}

#[test]
fn a_read_only_connection_cannot_write_and_a_writable_one_can() {
	let dir = Dir::new("readonly");
	let mut d = seeded(&dir);
	let e = run(d.as_mut(), "INSERT INTO notes VALUES ('x', NULL)", true).err().expect("refused");
	assert_eq!(e.code, "SQLITE_READONLY");
	assert!(e.hint.as_deref().is_some_and(|h| h.contains("Allow writes")), "{:?}", e.hint);
	// Turning the guard off from inside a read-only statement does not carry over: the next statement sets it again.
	run(d.as_mut(), "PRAGMA query_only = OFF", true).unwrap();
	assert!(run(d.as_mut(), "DELETE FROM notes", true).is_err());
	let (done, _) = run(d.as_mut(), "INSERT INTO notes VALUES ('x', NULL)", false).unwrap();
	assert_eq!((done.command.as_str(), done.rows), ("INSERT 1", 1));
	let (done, _) = run(d.as_mut(), "UPDATE notes SET at = NULL", false).unwrap();
	assert_eq!(done.command, "UPDATE 3");
	let (done, _) = run(d.as_mut(), "CREATE TABLE more (a)", false).unwrap();
	assert_eq!((done.command.as_str(), done.rows), ("CREATE TABLE", 0));
}

#[test]
fn a_result_is_paged_and_the_cursor_can_be_left_early() {
	let dir = Dir::new("pages");
	let mut d = seeded(&dir);
	let (done, g) = run_pages(
		d.as_mut(),
		"WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5) SELECT i FROM n",
		true,
		2,
		None,
	)
	.unwrap();
	assert_eq!(g.pages.iter().map(|p| (p.rows.len(), p.done)).collect::<Vec<_>>(), [(2, false), (2, false), (1, true)]);
	assert_eq!((done.command.as_str(), done.rows), ("SELECT 5", 5));
	// Exactly a page's worth of rows: done is known without another page.
	let (_, g) = run_pages(d.as_mut(), "SELECT * FROM pairs", true, 2, None).unwrap();
	assert_eq!(g.pages.iter().map(|p| (p.rows.len(), p.done)).collect::<Vec<_>>(), [(2, true)]);
	// Stopping after the first page leaves the rest unread, and the connection is fine for the next statement.
	let (done, _) = run_pages(d.as_mut(), "SELECT * FROM sets", true, 1, Some(1)).unwrap();
	assert_eq!(done.rows, 1);
	assert_eq!(rows(&run(d.as_mut(), "SELECT count(*) FROM sets", true).unwrap().1), vec![vec![Value::Int(3)]]);
}

#[test]
fn an_error_points_at_the_character_it_is_about() {
	let dir = Dir::new("errors");
	let mut d = seeded(&dir);
	let e = run(d.as_mut(), "SELECT é FRM sets", true).err().expect("syntax error");
	assert_eq!(e.kind, ErrorKind::Server);
	// `sets` is the 14th character and, after the two-byte `é`, the 15th byte.
	assert_eq!(e.position, Some(14), "a character position, not a byte offset: {e:?}");
	let e = run(d.as_mut(), "SELECT * FROM nope", true).err().expect("no table");
	assert!(e.message.contains("no such table"), "{}", e.message);
	let e = run(d.as_mut(), "INSERT INTO sets (num, name) VALUES ('a-1', 'Dup')", false).err().expect("unique");
	assert_eq!(e.code, "SQLITE_CONSTRAINT_PRIMARYKEY");
	let e = run(d.as_mut(), "SELECT 1; SELECT 2", true).err().expect("one at a time");
	assert!(e.message.contains("one statement at a time"), "{}", e.message);
	let (done, g) = run(d.as_mut(), "-- nothing here", true).unwrap();
	assert_eq!(done.command, "EMPTY");
	assert!(g.shape.is_none());
}

#[test]
fn a_running_statement_can_be_cancelled_from_another_thread() {
	let dir = Dir::new("cancel");
	let mut d = seeded(&dir);
	let canceller = d.canceller();
	let t = std::thread::spawn(move || {
		std::thread::sleep(std::time::Duration::from_millis(200));
		canceller.cancel().unwrap();
	});
	let slow =
		"WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000000000) SELECT max(i) FROM n";
	let e = run(d.as_mut(), slow, true).err().expect("cancelled");
	t.join().unwrap();
	assert_eq!(e.kind, ErrorKind::Cancelled, "{e:?}");
	assert_eq!(rows(&run(d.as_mut(), "SELECT 1", true).unwrap().1), vec![vec![Value::Int(1)]], "usable afterwards");
}

#[test]
fn the_catalog_lists_tables_views_columns_and_indexes_of_main() {
	let dir = Dir::new("catalog");
	let mut d = seeded(&dir);
	let list = d.list_databases().unwrap();
	assert_eq!((list.current.as_str(), list.databases.len()), ("data.db", 1));
	assert_eq!(d.list_schemas(None).unwrap().iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["main"]);
	let c = d.load_catalog(None, &Scope::user()).unwrap();
	assert_eq!((c.database.as_deref(), c.search_path.as_slice()), (Some("data.db"), ["main".to_owned()].as_slice()));
	let main = &c.schemas[0];
	assert_eq!(
		main.relations.iter().map(|r| (r.name.as_str(), r.kind)).collect::<Vec<_>>(),
		[
			("ids", RelKind::Table),
			("notes", RelKind::Table),
			("pairs", RelKind::Table),
			("recent", RelKind::View),
			("sets", RelKind::Table),
		]
	);
	let sets = main.relations.iter().find(|r| r.name == "sets").unwrap();
	let num = &sets.columns[0];
	assert_eq!((num.name.as_str(), num.type_name.as_str(), num.pk), ("num", "TEXT", true));
	assert!(sets.columns[1].not_null && !sets.columns[2].not_null);
	let idx: Vec<(&str, bool, bool, &str)> =
		sets.indexes.iter().map(|i| (i.name.as_str(), i.unique, i.primary, i.def.as_str())).collect();
	assert!(idx.contains(&("sets_year", false, false, "(year)")), "{idx:?}");
	assert!(idx.contains(&("sets_name", true, false, "(name)")), "{idx:?}");
	assert!(idx.iter().any(|i| i.2 && i.3 == "(num)"), "the primary key's own index: {idx:?}");
	let pairs = main.relations.iter().find(|r| r.name == "pairs").unwrap();
	assert_eq!(pairs.columns.iter().map(|c| c.pk).collect::<Vec<_>>(), [true, true, false]);
	assert_eq!(d.load_catalog(None, &Scope::only(vec!["other".into()])).unwrap().schemas.len(), 0);
}

#[test]
fn sqlites_own_tables_show_only_with_the_system_toggle() {
	let dir = Dir::new("system");
	let mut d = seeded(&dir);
	run(d.as_mut(), "CREATE TABLE auto (id INTEGER PRIMARY KEY AUTOINCREMENT)", false).unwrap();
	run(d.as_mut(), "INSERT INTO auto DEFAULT VALUES", false).unwrap();
	let names =
		|c: tern_db::catalog::Catalog| c.schemas[0].relations.iter().map(|r| r.name.clone()).collect::<Vec<_>>();
	assert!(!names(d.load_catalog(None, &Scope::user()).unwrap()).contains(&"sqlite_sequence".to_owned()));
	assert!(names(d.load_catalog(None, &Scope::system()).unwrap()).contains(&"sqlite_sequence".to_owned()));
}

/// The plan for editing the rows of `sql`'s result, as the app builds it: the shape, then the table by its id.
fn plan(d: &mut dyn Driver, sql: &str) -> Result<edit::Plan, String> {
	let (_, g) = run(d, sql, true).map_err(|e| e.message.clone())?;
	let shape = g.shape.unwrap();
	let source = shape.source.clone().ok_or("this result isn't one table's columns")?;
	let table = d.describe_table(source.oid).map_err(|e| e.message.clone())?;
	edit::plan(&shape, Arc::new(table))
}

#[test]
fn a_table_with_a_primary_key_is_edited_by_key_and_by_what_the_row_held() {
	let dir = Dir::new("edit-pk");
	let mut d = seeded(&dir);
	let p = plan(d.as_mut(), "SELECT num, name, year FROM sets").unwrap();
	assert_eq!((p.table.name.as_str(), p.table.key_kind), ("sets", KeyKind::Primary));
	let key = vec!["a-1".to_owned()];
	let t = &p.table;
	let read = d.read_row(t, &p.cols, &key).result.unwrap().unwrap();
	assert_eq!(read.values, vec![text("a-1"), text("Castle"), Value::Int(2020)]);
	assert_eq!(read.texts, vec![Some("a-1".into()), Some("Castle".into()), Some("2020".into())]);
	// A write is refused before it is sent on a connection that has not been allowed to.
	let denied = d.update_row(t, &p.cols, &key, &read.xmin, &[(1, Some("Keep".into()))], false);
	assert!(denied.result.expect_err("refused").message.contains("read-only"));
	let changes = [(1usize, Some("Fortress".to_owned())), (2, Some("2022".to_owned()))];
	let done = d.update_row(t, &p.cols, &key, &read.xmin, &changes, true);
	assert!(
		done.sql.starts_with("UPDATE \"main\".\"sets\" SET \"name\" = ?1, \"year\" = ?2 WHERE \"num\" = ?3"),
		"{}",
		done.sql
	);
	let after = done.result.unwrap().expect("matched");
	assert_eq!(after.values, vec![text("a-1"), text("Fortress"), Value::Int(2022)]);
	assert_ne!(after.xmin, read.xmin, "the token moved with the row");
	// Someone else got there first: the old token matches nothing.
	let stale = d.update_row(t, &p.cols, &key, &read.xmin, &[(1, Some("Late".into()))], true);
	assert!(stale.result.unwrap().is_none());
	let gone = d.delete_row(t, &key, &read.xmin, true);
	assert!(!gone.result.unwrap(), "a stale delete deletes nothing");
	assert!(d.delete_row(t, &key, &after.xmin, true).result.unwrap());
	assert!(d.read_row(t, &p.cols, &key).result.unwrap().is_none());
	// NULL goes in and out; a number that is not one is refused before it reaches the file.
	let key = vec!["b-2".to_owned()];
	let row = d.read_row(t, &p.cols, &key).result.unwrap().unwrap();
	let set_null = d.update_row(t, &p.cols, &key, &row.xmin, &[(2, None)], true).result.unwrap().unwrap();
	assert_eq!(set_null.values[2], Value::Null);
	let bad = d.update_row(t, &p.cols, &key, &set_null.xmin, &[(2, Some("abc".into()))], true);
	assert!(bad.result.expect_err("refused").message.contains("whole number"));
}

#[test]
fn rows_are_inserted_with_their_defaults_and_come_back_as_stored() {
	let dir = Dir::new("insert");
	let mut d = seeded(&dir);
	let p = plan(d.as_mut(), "SELECT id, label FROM ids").unwrap();
	let t = &p.table;
	assert_eq!(t.columns[0].generated, edit::Generated::IdentityDefault, "INTEGER PRIMARY KEY takes the next number");
	let made = d.insert_row(t, &p.cols, &[(1, Some("r".into()))], true).result.unwrap();
	assert_eq!(made.values, vec![Value::Int(3), text("r")]);
	let blank = d.insert_row(t, &p.cols, &[], true).result.unwrap();
	assert_eq!(blank.values, vec![Value::Int(4), Value::Null]);
	assert!(d.insert_row(t, &p.cols, &[], false).result.is_err());
}

#[test]
fn a_table_without_a_key_is_edited_by_its_row_id_when_the_result_has_it() {
	let dir = Dir::new("edit-rowid");
	let mut d = seeded(&dir);
	// `SELECT *` has no key column to find the row by, and says how to fix that.
	let why = plan(d.as_mut(), "SELECT * FROM notes").expect_err("no key in the result");
	assert!(why.contains("rowid"), "{why}");
	let p = plan(d.as_mut(), "SELECT rowid, body, at FROM notes").unwrap();
	assert_eq!(p.table.key_kind, KeyKind::Unique);
	assert_eq!(p.table.columns[p.table.key[0]].name, "rowid");
	let key = vec!["2".to_owned()];
	let row = d.read_row(&p.table, &p.cols, &key).result.unwrap().unwrap();
	assert_eq!(row.values[1], text("second"));
	let after =
		d.update_row(&p.table, &p.cols, &key, &row.xmin, &[(0, Some("2nd".into()))], true).result.unwrap().unwrap();
	assert_eq!((after.values[0].clone(), after.values[1].clone()), (Value::Int(2), text("2nd")));
	assert!(d.delete_row(&p.table, &key, &after.xmin, true).result.unwrap());
	let (_, g) = run(d.as_mut(), "SELECT count(*) FROM notes", true).unwrap();
	assert_eq!(rows(&g), vec![vec![Value::Int(1)]]);
}

#[test]
fn a_column_named_rowid_leaves_the_row_id_another_name() {
	let dir = Dir::new("rowid-name");
	let mut d = seeded(&dir);
	run(d.as_mut(), "CREATE TABLE odd (rowid TEXT, v TEXT)", false).unwrap();
	run(d.as_mut(), "INSERT INTO odd VALUES ('mine', 'x')", false).unwrap();
	// The real column is the one `rowid` names, so the row id is `oid` and the result has to ask for it by that name.
	let why = plan(d.as_mut(), "SELECT rowid, v FROM odd").expect_err("no key in the result");
	assert!(why.contains("add oid to the SELECT"), "{why}");
}

#[test]
fn a_without_rowid_table_is_edited_by_its_whole_composite_key() {
	let dir = Dir::new("edit-without");
	let mut d = seeded(&dir);
	let p = plan(d.as_mut(), "SELECT a, b, v FROM pairs").unwrap();
	assert_eq!((p.table.key.len(), p.table.key_kind), (2, KeyKind::Primary));
	assert!(p.table.columns.iter().all(|c| c.name != "rowid"), "there is no row id to offer");
	let key = vec!["2".to_owned(), "y".to_owned()];
	let row = d.read_row(&p.table, &p.cols, &key).result.unwrap().unwrap();
	assert_eq!(row.values, vec![Value::Int(2), text("y"), text("two")]);
	let after =
		d.update_row(&p.table, &p.cols, &key, &row.xmin, &[(2, Some("deux".into()))], true).result.unwrap().unwrap();
	assert_eq!(after.values[2], text("deux"));
	// A key that is not the whole key finds nothing: (2, 'z') is not a row.
	assert!(d.read_row(&p.table, &p.cols, &["2".to_owned(), "z".to_owned()]).result.unwrap().is_none());
	// And an unkeyed WITHOUT ROWID result is not offered a row id; a table with a unique NOT NULL index uses it.
	run(d.as_mut(), "CREATE TABLE u (k TEXT NOT NULL, v TEXT)", false).unwrap();
	run(d.as_mut(), "CREATE UNIQUE INDEX u_k ON u (k)", false).unwrap();
	run(d.as_mut(), "INSERT INTO u VALUES ('k1', 'v1')", false).unwrap();
	let p = plan(d.as_mut(), "SELECT k, v FROM u").unwrap();
	assert_eq!((p.table.key_kind, p.table.columns[p.table.key[0]].name.as_str()), (KeyKind::Unique, "k"));
}

#[test]
fn a_view_is_never_editable_even_though_sqlite_names_the_table_behind_it() {
	let dir = Dir::new("view");
	let mut d = seeded(&dir);
	let (_, g) = run(d.as_mut(), "SELECT * FROM recent", true).unwrap();
	let source = g.shape.unwrap().source.expect("one relation");
	assert_eq!(source.name, "recent", "the view, not its table");
	assert_eq!(plan(d.as_mut(), "SELECT * FROM recent").err().as_deref(), Some("views aren't editable"));
	// The same columns read straight from the table are editable.
	assert!(plan(d.as_mut(), "SELECT * FROM sets").is_ok());
	// A join, an expression and a result of another table's columns have no single source.
	let (_, g) = run(d.as_mut(), "SELECT s.num, n.body FROM sets s, notes n", true).unwrap();
	assert!(g.shape.unwrap().source.is_none());
	let (_, g) = run(d.as_mut(), "SELECT num, year + 1 FROM sets", true).unwrap();
	assert!(g.shape.unwrap().source.is_none());
}

#[test]
fn a_table_has_the_same_id_on_every_connection_to_the_file() {
	let dir = Dir::new("ids");
	let mut a = seeded(&dir);
	let (_, g) = run(a.as_mut(), "SELECT num FROM sets", true).unwrap();
	let oid = g.shape.unwrap().source.unwrap().oid;
	let mut b = open(&dir.db(), false).unwrap();
	assert_eq!(b.describe_table(oid).unwrap().name, "sets");
	run(a.as_mut(), "DROP TABLE notes", false).unwrap();
	assert!(b.describe_table(u32::MAX).expect_err("no such table").message.contains("no longer exists"));
}

#[test]
fn an_export_writes_every_row_with_a_header_and_never_writes_to_the_file() {
	let dir = Dir::new("export");
	let mut d = seeded(&dir);
	let mut out = Vec::new();
	let mut last = None;
	let done = d
		.export_csv("SELECT num, name, rating, img FROM sets ORDER BY num", &mut out, &mut |p| {
			last = Some(p);
			true
		})
		.unwrap();
	assert_eq!(done.rows, 3);
	assert!(!done.cancelled);
	assert_eq!(last.map(|p| p.rows), Some(3));
	assert_eq!(
		String::from_utf8(out).unwrap(),
		"num,name,rating,img\na-1,Castle,4.5,0x00FF\nb-2,Ship,,\nc-3,Tower,3.25,\n"
	);
	// Even a connection that may write is read-only for an export: the statement runs again, and must not change anything.
	let mut sink = Vec::new();
	let e = d.export_csv("DELETE FROM sets", &mut sink, &mut |_| true).expect_err("refused");
	assert_eq!(e.code, "SQLITE_READONLY");
	assert_eq!(rows(&run(d.as_mut(), "SELECT count(*) FROM sets", true).unwrap().1), vec![vec![Value::Int(3)]]);
	// The person can stop it.
	let mut stopped = Vec::new();
	run(
		d.as_mut(),
		"CREATE TABLE many AS WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000) SELECT i FROM n",
		false,
	)
	.unwrap();
	let done = d.export_csv("SELECT i FROM many", &mut stopped, &mut |_| false).unwrap();
	assert!(done.cancelled && done.rows < 1000, "{done:?}");
}

#[test]
fn the_session_database_of_a_file_is_one_whatever_is_asked_for() {
	let dir = Dir::new("sessions");
	let _seed = seeded(&dir);
	let remote = Remote { target: Target::new(conn(&dir.db(), true, false), None), password: None };
	let mut sessions = driver::Sessions::new(remote);
	assert!(sessions.is_first(Some("data.db")));
	let first = sessions.session(Some("data.db")).unwrap().server_version().to_owned();
	assert!(first.starts_with("SQLite"));
	// The same session answers for the console, the catalog and the sidebar's database.
	assert!(sessions.session(None).is_ok());
	assert_eq!(Kind::Sqlite.key(), "sqlite");
}

fn next(events: &Receiver<Event>) -> Event {
	events.recv_timeout(Duration::from_secs(30)).expect("an event")
}

#[test]
fn the_worker_connects_without_a_password_and_stops_at_the_display_cap() {
	let dir = Dir::new("worker");
	drop(seeded(&dir));
	let (cmd_tx, cmd_rx) = channel();
	let (ev_tx, events) = channel();
	let handle = worker::spawn(conn(&dir.db(), true, false), cmd_rx, ev_tx, None);
	loop {
		match next(&events) {
			Event::Connected { version, identity, .. } => {
				assert!(version.starts_with("SQLite 3."), "{version}");
				assert!(identity.is_none());
				break;
			}
			Event::Notice(_) => {}
			Event::NeedPassword { .. } | Event::Tunnel(_) | Event::TunnelWatch(_) => {
				panic!("a file has no login or tunnel")
			}
			other => panic!("unexpected event {:?}", std::mem::discriminant(&other)),
		}
	}
	let sql = format!(
		"WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {}) SELECT i FROM n",
		DISPLAY_CAP * 3
	);
	cmd_tx.send(Command::Run { sql, database: None }).unwrap();
	let (mut got, mut capped, mut finished) = (0, 0, false);
	while !finished {
		match next(&events) {
			Event::Page { page, capped: c, .. } => {
				got += page.rows.len();
				capped += usize::from(c);
				assert!(!page.done || !c);
			}
			Event::Finished(_) => finished = true,
			Event::Started | Event::Shape(_) => {}
			Event::Failed { error, .. } => panic!("{error}"),
			other => panic!("unexpected event {:?}", std::mem::discriminant(&other)),
		}
	}
	assert_eq!(
		(got, capped),
		(DISPLAY_CAP, 1),
		"one page to the cap, then the cursor is let go (and with it the file's read lock)"
	);
	// A read-only connection refuses a write and then carries on; lifting it lets the same statement through.
	for (allow, ok) in [(false, false), (true, true)] {
		if allow {
			cmd_tx.send(Command::AllowWrites).unwrap();
		}
		cmd_tx.send(Command::Run { sql: "INSERT INTO ids (label) VALUES ('w')".into(), database: None }).unwrap();
		loop {
			match next(&events) {
				Event::Finished(done) => {
					assert!(ok, "the write went through a read-only connection");
					assert_eq!(done.command, "INSERT 1");
					break;
				}
				Event::Failed { error, .. } => {
					assert!(!ok, "{error}");
					assert_eq!(error.code, "SQLITE_READONLY");
					break;
				}
				Event::Started => {}
				other => panic!("unexpected event {:?}", std::mem::discriminant(&other)),
			}
		}
	}
	cmd_tx.send(Command::Quit).unwrap();
	handle.join().unwrap();
}

#[test]
fn the_editing_connection_describes_reads_updates_and_deletes_through_its_commands() {
	let dir = Dir::new("rowedit");
	let mut console = seeded(&dir);
	let (_, g) = run(console.as_mut(), "SELECT id, label FROM ids", true).unwrap();
	let oid = g.shape.unwrap().source.unwrap().oid;
	let remote = Remote { target: Target::new(conn(&dir.db(), false, false), None), password: None };
	let mut sessions = driver::Sessions::new(remote);
	let ask = |sessions: &mut driver::Sessions, command| rowedit::run(sessions, command).result.expect("answered");
	let EditOutput::Described(table) =
		ask(&mut sessions, EditCommand::Describe { id: 1, database: Some("data.db".into()), oid })
	else {
		panic!("a description")
	};
	assert_eq!((table.name.as_str(), table.database.as_deref()), ("ids", Some("data.db")));
	let (cols, key) = (vec![0, 1], vec!["2".to_owned()]);
	let EditOutput::Row(Some(row)) = ask(
		&mut sessions,
		EditCommand::Read { id: 2, table: Arc::clone(&table), cols: cols.clone(), key: key.clone() },
	) else {
		panic!("a row")
	};
	assert_eq!(row.values, vec![Value::Int(2), text("q")]);
	let update = |write| EditCommand::Update {
		id: 3,
		table: Arc::clone(&table),
		cols: cols.clone(),
		key: key.clone(),
		xmin: row.xmin.clone(),
		changes: vec![(1, Some("Q".into()))],
		write,
	};
	assert!(rowedit::run(&mut sessions, update(false)).result.is_err(), "not allowed to write yet");
	let done = rowedit::run(&mut sessions, update(true));
	assert!(
		done.sql.as_deref().is_some_and(|s| s.contains("?1") && !s.contains('Q')),
		"the history records the statement, never the values"
	);
	let EditOutput::Updated(Some(after)) = done.result.unwrap() else { panic!("updated") };
	assert_eq!(after.values[1], text("Q"));
	let delete = EditCommand::Delete { id: 4, table: Arc::clone(&table), key, xmin: after.xmin, write: true };
	assert!(matches!(ask(&mut sessions, delete), EditOutput::Deleted(true)));
	assert_eq!(rows(&run(console.as_mut(), "SELECT count(*) FROM ids", true).unwrap().1), vec![vec![Value::Int(1)]]);
}
