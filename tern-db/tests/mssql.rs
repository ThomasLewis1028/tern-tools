//! SQL Server integration tests, against a throwaway server:
//!
//! ```sh
//! podman run -d --rm --name tdb-mssql -e ACCEPT_EULA=Y -e "MSSQL_SA_PASSWORD=$PW" -p 127.0.0.1::1433 \
//!     mcr.microsoft.com/mssql/server:2022-latest
//! TERN_DB_MSSQL_PORT=$(podman port tdb-mssql 1433/tcp | cut -d: -f2) TERN_DB_MSSQL_PASSWORD=$PW \
//!     cargo test --test mssql -- --ignored
//! ```
//!
//! The password is only ever in the environment. Every test works in its own tables of the database `TdbTest`.

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use tern_db::catalog::Scope;
use tern_db::config::{Auth, Connection, Encrypt, Kind, SslMode};
use tern_db::dialect::Dialect;
use tern_db::driver::{
	self, Completed, DbError, Driver, ErrorKind, Follow, Message, Page, Request, Shape, Sink, SourceTable, Target,
};
use tern_db::edit::RowCheck;
use tern_db::sqlsplit;
use tern_db::worker::{self, Command, Event};

fn env(name: &str) -> String {
	std::env::var(name).unwrap_or_else(|_| panic!("set {name} (see the module docs)"))
}

fn conn(read_only: bool) -> Connection {
	Connection {
		name: "mssql-test".to_owned(),
		kind: Kind::Mssql,
		ssh: None,
		host: "127.0.0.1".to_owned(),
		port: env("TERN_DB_MSSQL_PORT").parse().expect("a port"),
		database: String::new(),
		user: "sa".to_owned(),
		read_only,
		sslmode: SslMode::Prefer,
		container: None,
		instance: None,
		auth: Some(Auth::Sql),
		encrypt: Some(Encrypt::Required),
		trust_server_certificate: Some(true),
		token_command: None,
		create: false,
		visibility: tern_db::config::Visibility::default(),
	}
}

fn connect_to(c: Connection, database: Option<&str>) -> Result<Box<dyn Driver>, DbError> {
	let mut t = Target::new(c, None);
	t.database = database.map(str::to_owned);
	driver::connect(&t, Some(&env("TERN_DB_MSSQL_PASSWORD")))
}

#[derive(Default)]
struct Got {
	shapes: Vec<Shape>,
	pages: Vec<Page>,
	messages: Vec<Message>,
}

impl Sink for Got {
	fn shape(&mut self, s: &Shape) {
		self.shapes.push(s.clone());
	}

	fn page(&mut self, p: Page) -> Follow {
		let more = !p.done;
		self.pages.push(p);
		if more { Follow::More } else { Follow::Stop }
	}

	fn message(&mut self, m: Message) {
		self.messages.push(m);
	}
}

fn run(d: &mut dyn Driver, sql: &str, read_only: bool, database: &str) -> Result<(Got, Completed), DbError> {
	let mut got = Got::default();
	let done = d.execute(
		&Request { sql: sql.to_owned(), page_size: 500, read_only, database: Some(database.to_owned()) },
		&mut got,
	)?;
	Ok((got, done))
}

/// The login's driver in the test database, read-write.
fn rw() -> Box<dyn Driver> {
	setup();
	connect_to(conn(false), Some("TdbTest")).expect("connect")
}

fn exec(d: &mut dyn Driver, sql: &str) -> Got {
	run(d, sql, false, "TdbTest").unwrap_or_else(|e| panic!("{sql}: {e}")).0
}

fn count(d: &mut dyn Driver, table: &str) -> i64 {
	let g = exec(d, &format!("SELECT COUNT(*) FROM {table}"));
	{
		let t = g.pages[0].rows[0][0].display();
		t.parse().unwrap_or_else(|_| panic!("count of {table} is {t:?}; pages {:?}", g.pages.len()))
	}
}

static SETUP: Once = Once::new();

fn setup() {
	SETUP.call_once(|| {
		let mut d = connect_to(conn(false), Some("master")).expect("connect to master");
		for sql in [
			"IF DB_ID('TdbTest') IS NOT NULL BEGIN ALTER DATABASE TdbTest SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE TdbTest; END",
			"CREATE DATABASE TdbTest",
		] {
			run(d.as_mut(), sql, false, "master").unwrap_or_else(|e| panic!("{sql}: {e}"));
		}
		let ddl = [
			"CREATE TABLE dbo.Sets (SetNum nvarchar(20) NOT NULL PRIMARY KEY, Name nvarchar(100) NULL, Year int NULL)",
			"INSERT INTO dbo.Sets VALUES (N'75192-1', N'Millennium Falcon', 2017), (N'10294-1', N'Titanic', 2021)",
			"CREATE TABLE dbo.Rv (Id int NOT NULL PRIMARY KEY, Name nvarchar(50) NULL, RowVer rowversion)",
			"INSERT INTO dbo.Rv (Id, Name) VALUES (1, N'one'), (2, N'two')",
			"CREATE TABLE dbo.NoRv (Id int NOT NULL IDENTITY PRIMARY KEY, Name nvarchar(50) NULL, Note ntext NULL, N int NULL)",
			"INSERT INTO dbo.NoRv (Name, N) VALUES (N'a', 1), (N'b', NULL)",
			"CREATE TABLE dbo.Guarded (Id int NOT NULL PRIMARY KEY)",
			"INSERT INTO dbo.Guarded VALUES (1), (2), (3)",
			"CREATE TABLE dbo.Exp (Id int NOT NULL PRIMARY KEY, Txt nvarchar(50) NULL)",
			"INSERT INTO dbo.Exp VALUES (1, N'plain'), (2, N'a,b'), (3, N'say \"hi\"'), (4, NULL), (5, N'')",
			"CREATE PROCEDURE dbo.TwoSets AS BEGIN PRINT 'hello from the proc'; SELECT 1 AS a, N'x' AS b; SELECT 2 AS c; END",
		];
		for sql in ddl {
			run(d.as_mut(), sql, false, "TdbTest").unwrap_or_else(|e| panic!("{sql}: {e}"));
		}
	});
}

fn spawn_worker(c: Connection) -> (std::sync::mpsc::Sender<Command>, Receiver<Event>) {
	let (cmd_tx, cmd_rx) = channel();
	let (ev_tx, ev_rx) = channel();
	std::mem::forget(worker::spawn(c, cmd_rx, ev_tx, None));
	(cmd_tx, ev_rx)
}

/// Events until the statement ends: everything the worker said, with the login done by the test.
fn worker_run(c: Connection, sql: &str, database: &str) -> Vec<Event> {
	setup();
	let (tx, rx) = spawn_worker(c);
	let mut out = Vec::new();
	loop {
		match rx.recv_timeout(Duration::from_secs(60)).expect("the worker answers") {
			Event::NeedPassword { .. } => {
				tx.send(Command::Password { password: env("TERN_DB_MSSQL_PASSWORD"), remember: false }).unwrap()
			}
			Event::Connected { .. } => {
				tx.send(Command::Run { sql: sql.to_owned(), database: Some(database.to_owned()) }).unwrap();
			}
			e @ (Event::Finished(_) | Event::Failed { .. }) => {
				out.push(e);
				break;
			}
			Event::Page { page, took, capped } => {
				let done = page.done;
				out.push(Event::Page { page, took, capped });
				if !done && !capped {
					tx.send(Command::More).unwrap();
				}
			}
			Event::ConnectFailed(e) => panic!("connect failed: {e}"),
			e => out.push(e),
		}
	}
	let _ = tx.send(Command::Quit);
	out
}

/// The connection test lists the user databases the login can enter (DEC-043); on-prem the statement is unchanged.
#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn the_connection_test_lists_the_user_databases() {
	let _fixture = rw();
	let (report, _) =
		tern_db::probe::test(&conn(true), Some(&env("TERN_DB_MSSQL_PASSWORD")), &mut |_| {}).expect("the test");
	assert!(report.databases.contains(&"TdbTest".to_owned()), "{:?}", report.databases);
	assert!(!report.databases.contains(&"master".to_owned()), "{:?}", report.databases);
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn sql_auth_connects_and_the_server_lists_its_databases() {
	let mut d = rw();
	assert!(d.server_version().starts_with("SQL Server 16."), "{}", d.server_version());
	let cat = d.load_catalog(Some("TdbTest"), &Scope::user()).expect("catalog");
	assert_eq!(cat.dialect, Dialect::TSql);
	assert_eq!(cat.database.as_deref(), Some("TdbTest"));
	assert_eq!(cat.search_path, ["dbo"]);
	let (_, sets) = cat.find(Some("dbo"), "sets").expect("names are case-insensitive");
	assert_eq!(sets.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["SetNum", "Name", "Year"]);
	assert!(sets.columns[0].pk && sets.columns[0].not_null);
	assert!(sets.indexes.iter().any(|i| i.primary), "{:?}", sets.indexes);
	assert_eq!(
		cat.name_for_sql("dbo", "Sets"),
		"Sets",
		"PascalCase on the default schema needs neither brackets nor schema"
	);
	let with_system = d.load_catalog(Some("TdbTest"), &Scope::system()).expect("catalog with system");
	assert!(with_system.schemas.iter().any(|s| s.name == "sys" && s.system));
	// The databases are listed on their own, with the engine's own marked, and no catalog is read for it.
	let list = d.list_databases().expect("the listing");
	let find = |n: &str| list.databases.iter().find(|d| d.name == n).map(|d| d.system);
	assert_eq!(find("TdbTest"), Some(false), "{list:?}");
	assert_eq!(find("master"), Some(true), "{list:?}");
	assert_eq!(find("tempdb"), Some(true));
	assert_eq!(list.current, "TdbTest", "the database the session is in");
	// Another database through the same connection.
	let master = d.load_catalog(Some("master"), &Scope::user()).expect("master catalog");
	assert_eq!(master.database.as_deref(), Some("master"));
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn a_scoped_read_covers_only_the_schemas_named_and_the_listing_marks_the_engines_own() {
	let mut d = rw();
	for sql in [
		"IF SCHEMA_ID('tdbs_a') IS NULL EXEC('CREATE SCHEMA tdbs_a')",
		"IF SCHEMA_ID('tdbs_b') IS NULL EXEC('CREATE SCHEMA tdbs_b')",
		"IF OBJECT_ID('tdbs_a.One') IS NULL CREATE TABLE tdbs_a.One (Id int NOT NULL PRIMARY KEY, Note nvarchar(20))",
		"IF OBJECT_ID('tdbs_b.Two') IS NULL CREATE TABLE tdbs_b.Two (Id int NOT NULL PRIMARY KEY)",
	] {
		exec(d.as_mut(), sql);
	}
	let listed = d.list_schemas(Some("TdbTest")).expect("the schemas");
	let find = |n: &str| listed.iter().find(|s| s.name == n).map(|s| s.system);
	assert_eq!(
		(find("tdbs_a"), find("dbo"), find("sys"), find("INFORMATION_SCHEMA")),
		(Some(false), Some(false), Some(true), Some(true))
	);
	assert_eq!(find("db_owner"), None, "the fixed database roles are not schemas to choose");
	let cat = d.load_catalog(Some("TdbTest"), &Scope::only(vec!["tdbs_b".to_owned()])).expect("scoped");
	assert_eq!(cat.schemas.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["tdbs_b"]);
	assert_eq!(cat.schemas[0].relations.len(), 1);
	assert!(cat.schemas[0].relations[0].columns.iter().any(|c| c.name == "Id" && c.pk));
	let two = d
		.load_catalog(Some("TdbTest"), &Scope::only(vec!["tdbs_a".to_owned(), "dbo".to_owned()]))
		.expect("scoped to two");
	let names: Vec<&str> = two.schemas.iter().map(|s| s.name.as_str()).collect();
	assert_eq!(names, ["dbo", "tdbs_a"]);
	assert!(two.schemas.iter().all(|s| !s.relations.iter().any(|r| r.name == "Two")), "tdbs_b was not read");
	let odd = d.load_catalog(Some("TdbTest"), &Scope::only(vec!["x'; drop table y; --".to_owned()])).expect("odd");
	assert!(odd.schemas.is_empty());
	let sys = d.load_catalog(Some("TdbTest"), &Scope::only(vec!["sys".to_owned()])).expect("a system schema");
	assert_eq!(sys.schemas.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["sys"]);
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn go_batches_run_one_after_the_other_and_variables_stay_inside_a_batch() {
	let mut d = rw();
	let script = "DECLARE @x int = 5;\nSELECT @x AS x\nGO\nSELECT 'second' AS s\nGO 2\n";
	let chars: Vec<char> = script.chars().collect();
	let batches = sqlsplit::batches(Dialect::TSql, &chars);
	assert_eq!(batches.iter().map(|b| b.repeat).collect::<Vec<_>>(), [1, 2]);
	let mut seen = Vec::new();
	for b in &batches {
		let text: String = chars[b.span.start..b.span.end].iter().collect();
		for _ in 0..b.repeat {
			let (got, done) = run(d.as_mut(), &text, false, "TdbTest").unwrap();
			seen.push((got.pages[0].rows[0][0].display(), done.command));
		}
	}
	assert_eq!(
		seen,
		[
			("5".to_owned(), "SELECT 1".to_owned()),
			("second".to_owned(), "SELECT 1".to_owned()),
			("second".to_owned(), "SELECT 1".to_owned())
		]
	);
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn a_procedure_with_two_result_sets_and_a_print_arrives_as_next_result_and_messages() {
	let events = worker_run(conn(false), "EXEC dbo.TwoSets", "TdbTest");
	let kinds: Vec<&str> = events
		.iter()
		.map(|e| match e {
			Event::Started => "started",
			Event::Shape(_) => "shape",
			Event::NextResult(_) => "next",
			Event::Message(Message::Info(_)) => "info",
			Event::Message(Message::Rows(_)) => "rows",
			Event::Page { .. } => "page",
			Event::Finished(_) => "finished",
			_ => "other",
		})
		.collect();
	let pos = |k: &str| kinds.iter().position(|x| *x == k).unwrap_or_else(|| panic!("no {k} in {kinds:?}"));
	assert!(pos("info") < pos("shape"), "the PRINT comes before the first result set: {kinds:?}");
	assert!(pos("shape") < pos("next") && pos("next") < pos("finished"), "{kinds:?}");
	assert_eq!(kinds.iter().filter(|k| **k == "page").count(), 2, "one page per result set: {kinds:?}");
	let text: Vec<&String> =
		events.iter().filter_map(|e| if let Event::Message(Message::Info(t)) = e { Some(t) } else { None }).collect();
	assert_eq!(text, ["hello from the proc"]);
	let Event::Shape(first) = &events[pos("shape")] else { unreachable!() };
	assert_eq!(first.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
	let Event::NextResult(second) = &events[pos("next")] else { unreachable!() };
	assert_eq!(second.columns[0].name, "c");
	let Some(Event::Finished(done)) = events.last() else { panic!("{kinds:?}") };
	assert_eq!(done.rows, 1);
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn dml_reports_row_counts_as_messages_and_low_severity_raiserror_is_a_message() {
	let mut d = rw();
	let (got, done) = run(
		d.as_mut(),
		"UPDATE dbo.Exp SET Txt = Txt WHERE Id <= 3; RAISERROR('just so you know', 5, 1)",
		false,
		"TdbTest",
	)
	.unwrap();
	assert!(got.messages.contains(&Message::Rows(3)), "{:?}", got.messages);
	assert!(got.messages.contains(&Message::Info("just so you know".into())), "{:?}", got.messages);
	assert_eq!((done.command.as_str(), done.rows), ("UPDATE 3", 3));
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn an_error_carries_number_severity_state_and_the_line() {
	let mut d = rw();
	let e = run(d.as_mut(), "SELECT 1\n\nSELECT * FROM dbo.NoSuchTable", false, "TdbTest").map(|_| ()).unwrap_err();
	assert_eq!(e.kind, ErrorKind::Server);
	assert_eq!((e.code.as_str(), e.severity.as_str()), ("208", "16"), "{e:?}");
	assert_eq!(e.line, Some(3), "the line is the line of the person's text: {e:?}");
	assert!(e.state.is_some() && e.message.contains("NoSuchTable"), "{e:?}");
	// The connection is still good.
	assert_eq!(run(d.as_mut(), "SELECT 7", false, "TdbTest").unwrap().0.pages[0].rows[0][0].display(), "7");
	let e =
		run(d.as_mut(), "CREATE PROCEDURE dbo.Boom AS\nBEGIN\nRAISERROR('in the proc', 16, 1)\nEND", false, "TdbTest");
	assert!(e.is_ok());
	let e = run(d.as_mut(), "EXEC dbo.Boom", false, "TdbTest").map(|_| ()).unwrap_err();
	assert_eq!(e.procedure.as_deref(), Some("dbo.Boom"), "{e:?}");
	assert_eq!(e.line, Some(3), "{e:?}");
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn waitfor_is_cancelled_with_an_attention_and_the_connection_stays_usable() {
	let mut d = rw();
	let before_spid = run(d.as_mut(), "SELECT @@SPID", false, "TdbTest").unwrap().0.pages[0].rows[0][0].display();
	let canceller = d.canceller();
	let t = Instant::now();
	let handle = std::thread::spawn(move || {
		std::thread::sleep(Duration::from_millis(800));
		canceller.cancel().unwrap();
	});
	let e = run(d.as_mut(), "WAITFOR DELAY '00:00:30'", false, "TdbTest").map(|_| ()).unwrap_err();
	handle.join().unwrap();
	assert_eq!(e.kind, ErrorKind::Cancelled, "{e:?}");
	assert!(t.elapsed() < Duration::from_secs(5), "cancelled in {:?}", t.elapsed());
	// The same driver answers the next statement (after an attention, or after the driver logged in again).
	let spid = |d: &mut dyn Driver| run(d, "SELECT @@SPID", false, "TdbTest").unwrap().0.pages[0].rows[0][0].display();
	eprintln!("spid after cancel: {} (before: {before_spid})", spid(d.as_mut()));
	assert_eq!(run(d.as_mut(), "SELECT 42", false, "TdbTest").unwrap().0.pages[0].rows[0][0].display(), "42");
	// A cancel that arrives while nothing runs does not cancel the next statement.
	d.canceller().cancel().unwrap();
	assert!(run(d.as_mut(), "SELECT 1", false, "TdbTest").is_ok());
	// And a cancel while rows stream (a long result) stops it too.
	let canceller = d.canceller();
	let handle = std::thread::spawn(move || {
		std::thread::sleep(Duration::from_millis(500));
		canceller.cancel().unwrap();
	});
	let t = Instant::now();
	let r = run(
		d.as_mut(),
		"SELECT a.object_id FROM sys.all_objects a CROSS JOIN sys.all_objects b CROSS JOIN sys.all_objects c WHERE a.object_id % 7 = 0 ORDER BY a.name + b.name + c.name",
		false,
		"TdbTest",
	);
	handle.join().unwrap();
	assert!(r.is_err() && t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
	assert_eq!(run(d.as_mut(), "SELECT 43", false, "TdbTest").unwrap().0.pages[0].rows[0][0].display(), "43");
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn a_read_only_connection_refuses_a_write_before_it_is_sent() {
	let events = worker_run(conn(true), "INSERT INTO dbo.Guarded VALUES (99)", "TdbTest");
	let Some(Event::Failed { error, .. }) = events.last() else { panic!("expected a refusal") };
	assert!(error.message.starts_with("Refused: this connection is read-only"), "{error:?}");
	assert!(error.hint.as_deref().is_some_and(|h| h.contains("guard, not a boundary")));
	let mut d = rw();
	assert_eq!(count(d.as_mut(), "dbo.Guarded"), 3, "nothing was sent");
	// Reads and USE pass.
	let events = worker_run(conn(true), "SELECT COUNT(*) FROM dbo.Guarded", "TdbTest");
	assert!(matches!(events.last(), Some(Event::Finished(_))), "{}", events.len());
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn the_rollback_wrapper_undoes_what_gets_past_the_classifier() {
	// The classifier lives in the worker; going straight to the driver is the test-only way round it.
	let mut d = rw();
	let before = count(d.as_mut(), "dbo.Guarded");
	let (got, _) = run(
		d.as_mut(),
		"INSERT INTO dbo.Guarded VALUES (100); SELECT COUNT(*) AS inside FROM dbo.Guarded",
		true,
		"TdbTest",
	)
	.unwrap();
	assert_eq!(
		got.pages[0].rows[0][0].display(),
		(before + 1).to_string(),
		"the insert is visible inside its own transaction"
	);
	assert_eq!(count(d.as_mut(), "dbo.Guarded"), before, "…and rolled back");
	// DDL too.
	run(d.as_mut(), "CREATE TABLE dbo.Ghost (a int)", true, "TdbTest").unwrap();
	let (got, _) = run(d.as_mut(), "SELECT COUNT(*) FROM sys.tables WHERE name = 'Ghost'", true, "TdbTest").unwrap();
	assert_eq!(got.pages[0].rows[0][0].display(), "0");
	// An error inside leaves nothing open and nothing changed: XACT_ABORT is off again.
	assert!(run(d.as_mut(), "INSERT INTO dbo.Guarded VALUES (1)", true, "TdbTest").is_err());
	let (got, _) = run(
		d.as_mut(),
		"SELECT @@TRANCOUNT, CASE WHEN (@@OPTIONS & 16384) = 16384 THEN 1 ELSE 0 END",
		false,
		"TdbTest",
	)
	.unwrap();
	assert_eq!((got.pages[0].rows[0][0].display().as_str(), got.pages[0].rows[0][1].display().as_str()), ("0", "0"));
	assert_eq!(count(d.as_mut(), "dbo.Guarded"), before);
}

fn source_of(d: &mut dyn Driver, table: &str) -> SourceTable {
	let (got, _) = run(d, &format!("SELECT * FROM {table}"), false, "TdbTest").unwrap();
	got.shapes[0].source.clone().unwrap_or_else(|| panic!("{table} is a single-table SELECT"))
}

fn describe(d: &mut dyn Driver, table: &str) -> (Arc<tern_db::edit::TableInfo>, Vec<usize>) {
	let src = source_of(d, table);
	let t = d.describe_table(src.oid).expect("describe");
	let cols = (0..t.columns.len()).collect();
	(Arc::new(t), cols)
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn a_rowversion_table_edits_by_version_and_a_stale_version_is_a_conflict() {
	let mut d = rw();
	let (t, cols) = describe(d.as_mut(), "dbo.Rv");
	assert!(matches!(&t.check, RowCheck::Rowversion(c) if c == "RowVer"), "{:?}", t.check);
	assert_eq!(t.key, [0]);
	assert_eq!(t.columns[2].generated, tern_db::edit::Generated::Stored, "a rowversion is read-only");
	let opened = d.read_row(&t, &cols, &["1".to_owned()]).result.unwrap().expect("row 1");
	assert_eq!(opened.texts[1].as_deref(), Some("one"));
	assert!(opened.xmin.starts_with("r:"), "{}", opened.xmin);
	// Someone else changes it.
	exec(d.as_mut(), "UPDATE dbo.Rv SET Name = N'theirs' WHERE Id = 1");
	let conflict = d.update_row(&t, &cols, &["1".to_owned()], &opened.xmin, &[(1, Some("mine".into()))], true);
	assert!(conflict.result.unwrap().is_none(), "the old version matches nothing");
	let now = d.read_row(&t, &cols, &["1".to_owned()]).result.unwrap().unwrap();
	assert_eq!(now.texts[1].as_deref(), Some("theirs"), "nothing was written");
	assert_ne!(now.xmin, opened.xmin);
	let ok = d.update_row(&t, &cols, &["1".to_owned()], &now.xmin, &[(1, Some("mine".into()))], true);
	assert!(ok.sql.contains("OUTPUT inserted."), "{}", ok.sql);
	let after = ok.result.unwrap().expect("updated");
	assert_eq!(after.texts[1].as_deref(), Some("mine"));
	assert_ne!(after.xmin, now.xmin, "a new row version");
	// Delete is guarded the same way.
	let stale = d.delete_row(&t, &["2".to_owned()], &opened.xmin, true);
	assert!(!stale.result.unwrap(), "a version of another row matches nothing");
	let row2 = d.read_row(&t, &cols, &["2".to_owned()]).result.unwrap().unwrap();
	assert!(d.delete_row(&t, &["2".to_owned()], &row2.xmin, true).result.unwrap());
	// Read-only sessions refuse.
	let e =
		d.update_row(&t, &cols, &["1".to_owned()], &after.xmin, &[(1, Some("x".into()))], false).result.unwrap_err();
	assert!(e.message.contains("read-only"));
	exec(d.as_mut(), "INSERT INTO dbo.Rv (Id, Name) VALUES (2, N'two')");
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn a_table_without_rowversion_compares_its_values_and_names_what_it_cannot_compare() {
	let mut d = rw();
	let (t, _) = describe(d.as_mut(), "dbo.NoRv");
	let RowCheck::Values { unchecked } = &t.check else { panic!("{:?}", t.check) };
	assert_eq!(unchecked, &["Note".to_owned()], "an ntext column cannot be compared");
	assert_eq!(t.columns[0].generated, tern_db::edit::Generated::IdentityAlways);
	let cols = vec![0, 1, 3];
	let opened = d.read_row(&t, &cols, &["1".to_owned()]).result.unwrap().expect("row");
	assert!(opened.xmin.starts_with("h:"), "{}", opened.xmin);
	// A change to a compared column in between is a conflict; nothing is written.
	exec(d.as_mut(), "UPDATE dbo.NoRv SET N = 5 WHERE Id = 1");
	let conflict = d.update_row(&t, &cols, &["1".to_owned()], &opened.xmin, &[(1, Some("mine".into()))], true);
	assert!(conflict.result.unwrap().is_none());
	assert_eq!(exec(d.as_mut(), "SELECT Name FROM dbo.NoRv WHERE Id = 1").pages[0].rows[0][0].display(), "a");
	// The same value written back does not look like a change, NULLs compare NULL-safely, and an edit goes through.
	let fresh = d.read_row(&t, &cols, &["2".to_owned()]).result.unwrap().unwrap();
	assert_eq!(fresh.texts[2], None, "N is NULL on row 2");
	let ok = d.update_row(
		&t,
		&cols,
		&["2".to_owned()],
		&fresh.xmin,
		&[(1, Some("bee".into())), (3, Some("7".into()))],
		true,
	);
	let after = ok.result.unwrap().expect("updated");
	assert_eq!((after.texts[1].as_deref(), after.texts[2].as_deref()), (Some("bee"), Some("7")));
	assert_ne!(after.xmin, fresh.xmin);
	// A change to the uncompared ntext column is not noticed (said in the card).
	let before = d.read_row(&t, &cols, &["2".to_owned()]).result.unwrap().unwrap();
	exec(d.as_mut(), "UPDATE dbo.NoRv SET Note = N'sneaky' WHERE Id = 2");
	let r = d.update_row(&t, &cols, &["2".to_owned()], &before.xmin, &[(1, Some("again".into()))], true);
	assert!(r.result.unwrap().is_some());
	// Insert: the identity is the server's, defaults are not sent, and the new row comes back with a token.
	let ins = d.insert_row(&t, &cols, &[(1, Some("new".into()))], true).result.unwrap();
	assert_eq!(ins.texts[1].as_deref(), Some("new"));
	let id = ins.texts[0].clone().unwrap();
	assert!(ins.xmin.starts_with("h:"));
	assert!(d.delete_row(&t, &[id], &ins.xmin, true).result.unwrap());
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn an_export_streams_every_row_as_csv_client_side() {
	let mut d = rw();
	let mut out = Vec::new();
	let mut last = 0;
	let done = d
		.export_csv("SELECT Id, Txt FROM dbo.Exp ORDER BY Id;", &mut out, &mut |p| {
			last = p.rows;
			true
		})
		.expect("export");
	assert_eq!(done.rows, 5);
	assert!(!done.cancelled);
	assert_eq!(String::from_utf8(out).unwrap(), "Id,Txt\n1,plain\n2,\"a,b\"\n3,\"say \"\"hi\"\"\"\n4,\n5,\"\"\n");
	assert_eq!(last, 5);
	// A cancel from the progress callback stops it early and leaves the connection usable.
	let mut sink = Vec::new();
	let done = d
		.export_csv("SELECT a.object_id FROM sys.all_objects a CROSS JOIN sys.all_objects b", &mut sink, &mut |_| false)
		.expect("cancelled export");
	assert!(done.cancelled);
	// An export has a connection of its own, which is dropped after it (the app never reuses it).
	assert_eq!(count(rw().as_mut(), "dbo.Guarded"), 3);
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn the_editing_thread_describes_a_table_in_its_own_database_from_a_session_that_logged_in_elsewhere() {
	use tern_db::driver::{Remote, Sessions};
	use tern_db::rowedit::{self, EditCommand, EditOutput};
	let oid = source_of(rw().as_mut(), "dbo.Sets").oid;
	// The editing thread's one SQL Server session logs in to the login's default database (master), not TdbTest.
	let remote = Remote { target: Target::new(conn(false), None), password: Some(env("TERN_DB_MSSQL_PASSWORD")) };
	let mut sessions = Sessions::new(remote);
	let describe = |s: &mut Sessions, database: Option<&str>| {
		rowedit::run(s, EditCommand::Describe { id: 1, database: database.map(str::to_owned), oid }).result
	};
	match describe(&mut sessions, Some("TdbTest")) {
		Ok(EditOutput::Described(t)) => assert_eq!((t.schema.as_str(), t.name.as_str()), ("dbo", "Sets")),
		Ok(_) => panic!("Describe answered with something else"),
		Err(e) => panic!("describe in TdbTest: {e}"),
	}
	// The same OID read from master is not that table: naming the database is what makes it right.
	let mut fresh =
		Sessions::new(Remote { target: Target::new(conn(false), None), password: Some(env("TERN_DB_MSSQL_PASSWORD")) });
	assert!(
		!matches!(describe(&mut fresh, None), Ok(EditOutput::Described(t)) if t.name == "Sets"),
		"without the database the OID must not resolve to TdbTest's table"
	);
}

#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn use_is_tracked_and_a_console_can_work_in_another_database() {
	let mut d = rw();
	let (_, done) = run(d.as_mut(), "USE master", false, "TdbTest").unwrap();
	assert_eq!(done.database.as_deref(), Some("master"));
	let (got, _) = run(d.as_mut(), "SELECT DB_NAME()", false, "TdbTest").unwrap();
	assert_eq!(got.pages[0].rows[0][0].display(), "TdbTest", "a request names its database and gets it");
}

#[cfg(unix)]
#[test]
#[ignore = "needs a SQL Server: see the module docs"]
fn an_entra_token_command_feeds_the_login_and_its_failures_show_verbatim() {
	setup();
	let dir = std::env::temp_dir().join(format!("tern-db-entra-{}", std::process::id()));
	std::fs::create_dir_all(&dir).unwrap();
	let marker = dir.join("ran");
	let mut c = conn(false);
	c.auth = Some(Auth::Entra);
	c.user = String::new();
	c.token_command = Some(format!("echo ran > {}; echo stub.token.value", marker.display()));
	let e = match driver::connect(&Target::new(c.clone(), None), None) {
		Ok(_) => panic!("an on-prem server has no Entra to accept a stub token"),
		Err(e) => e,
	};
	assert!(marker.exists(), "the token command ran");
	assert!(!e.message.contains("stub.token.value"), "the token never appears in an error: {e}");
	assert!(!e.message.contains("token command"), "the failure is the server's, so the token reached the login: {e}");
	// A failing command: its stderr, verbatim, and what to do.
	c.token_command = Some("echo 'ERROR: Please run az login to setup account.' >&2; exit 1".to_owned());
	let e = driver::connect(&Target::new(c, None), None).map(|_| ()).unwrap_err();
	assert!(e.message.contains("ERROR: Please run az login to setup account."), "{e}");
	assert!(e.message.contains("Run `az login`"), "{e}");
	let _ = std::fs::remove_dir_all(&dir);
}
