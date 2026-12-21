//! Integration tests against a real PostgreSQL. They are ignored by default.
//!
//! ```sh
//! podman run -d --rm --name tdb-pg -e POSTGRES_PASSWORD=secret -e POSTGRES_USER=test -e POSTGRES_DB=test \
//!     -p 127.0.0.1::5432 docker.io/library/postgres:17
//! TERN_DB_TEST_PORT=$(podman port tdb-pg 5432/tcp | cut -d: -f2) TERN_DB_TEST_PASSWORD=secret \
//!     TERN_DB_TEST_USER=test TERN_DB_TEST_DB=test cargo test --test postgres -- --ignored
//! ```

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use tern_db::config::{Connection, Kind, SslMode};
use tern_db::driver::{self, Completed, DbError, ErrorKind, Follow, Page, Request, Shape, Sink, Target};
use tern_db::value::Value;

fn env(name: &str, default: &str) -> String {
	std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

fn target(read_only: bool) -> Target {
	Target {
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
	}
}

fn open(read_only: bool) -> Box<dyn driver::Driver> {
	driver::connect(&target(read_only), Some(&env("TERN_DB_TEST_PASSWORD", "secret"))).expect("connect")
}

/// Collects pages and asks for `more` extra pages after the first.
struct Collect {
	more: usize,
	shape: Option<Shape>,
	pages: Vec<Page>,
}

impl Collect {
	fn new(more: usize) -> Self {
		Self { more, shape: None, pages: Vec::new() }
	}

	fn rows(&self) -> usize {
		self.pages.iter().map(|p| p.rows.len()).sum()
	}
}

impl Sink for Collect {
	fn shape(&mut self, shape: &Shape) {
		self.shape = Some(shape.clone());
	}

	fn page(&mut self, page: Page) -> Follow {
		self.pages.push(page);
		if self.more > 0 {
			self.more -= 1;
			Follow::More
		} else {
			Follow::Stop
		}
	}
}

fn run(d: &mut dyn driver::Driver, sql: &str, read_only: bool, more: usize) -> (Result<Completed, DbError>, Collect) {
	let mut sink = Collect::new(more);
	let r = d.execute(&Request { sql: sql.to_owned(), page_size: 500, read_only, database: None }, &mut sink);
	(r, sink)
}

fn ok(d: &mut dyn driver::Driver, sql: &str, read_only: bool) -> Collect {
	let (r, sink) = run(d, sql, read_only, 0);
	r.unwrap_or_else(|e| panic!("{sql}: {e}"));
	sink
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn ten_thousand_rows_load_500_then_1000_from_one_cursor() {
	let mut d = open(true);
	let (r, sink) = run(d.as_mut(), "SELECT g AS n FROM generate_series(1, 10000) g", true, 1);
	let done = r.unwrap();
	assert_eq!(sink.pages.len(), 2);
	assert_eq!(sink.pages[0].rows.len(), 500);
	assert!(!sink.pages[0].done, "more rows are waiting");
	assert_eq!(sink.pages[1].rows.len(), 500);
	assert!(!sink.pages[1].done);
	assert_eq!(sink.rows(), 1000);
	// The second page continues the first: the same portal, not a re-run.
	assert_eq!(sink.pages[0].rows[0][0], Value::Int(1));
	assert_eq!(sink.pages[0].rows[499][0], Value::Int(500));
	assert_eq!(sink.pages[1].rows[0][0], Value::Int(501));
	assert_eq!(sink.pages[1].rows[499][0], Value::Int(1000));
	assert_eq!(done.rows, 1000);
	// The connection is usable afterwards.
	assert_eq!(ok(d.as_mut(), "SELECT 1", true).pages[0].rows[0][0], Value::Int(1));
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn a_cursor_runs_to_the_end_and_reports_the_tag() {
	let mut d = open(true);
	let (r, sink) = run(d.as_mut(), "SELECT g FROM generate_series(1, 1200) g", true, 5);
	let done = r.unwrap();
	assert_eq!(sink.rows(), 1200);
	assert_eq!(sink.pages.len(), 3);
	assert!(sink.pages[2].done);
	assert_eq!(done.command, "SELECT 1200");
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn read_only_connections_reject_writes_server_side() {
	let mut w = open(false);
	ok(w.as_mut(), "DROP TABLE IF EXISTS ro_probe", false);
	ok(w.as_mut(), "CREATE TABLE ro_probe (id int primary key, note text)", false);
	let mut ro = open(true);
	let (r, _) = run(ro.as_mut(), "INSERT INTO ro_probe VALUES (1, 'x')", true, 0);
	let e = r.unwrap_err();
	assert_eq!(e.kind, ErrorKind::Server);
	assert_eq!(e.code, "25006", "{e:?}");
	assert!(e.message.contains("read-only"), "{}", e.message);
	// DDL too.
	let (r, _) = run(ro.as_mut(), "CREATE TABLE ro_nope (a int)", true, 0);
	assert_eq!(r.unwrap_err().code, "25006");
	// The failed statement left no transaction behind: the next one runs.
	assert_eq!(ok(ro.as_mut(), "SELECT count(*) FROM ro_probe", true).pages[0].rows[0][0], Value::Int(0));
	// A read-write connection writes, and says so in the tag.
	let (r, _) = run(w.as_mut(), "INSERT INTO ro_probe VALUES (1, 'x')", false, 0);
	assert_eq!(r.unwrap().command, "INSERT 0 1");
	assert_eq!(ok(ro.as_mut(), "SELECT count(*) FROM ro_probe", true).pages[0].rows[0][0], Value::Int(1));
	ok(w.as_mut(), "DROP TABLE ro_probe", false);
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn cancel_stops_pg_sleep_within_a_second() {
	let mut d = open(true);
	let canceller = d.canceller();
	let (tx, rx) = channel();
	let started = Instant::now();
	let worker = std::thread::spawn(move || {
		let (r, _) = run(d.as_mut(), "SELECT pg_sleep(30)", true, 0);
		tx.send((r, Instant::now())).unwrap();
		d
	});
	std::thread::sleep(Duration::from_millis(500));
	let asked = Instant::now();
	canceller.cancel().expect("cancel request");
	let (r, finished) = rx.recv_timeout(Duration::from_secs(5)).expect("the statement ended");
	let e = r.unwrap_err();
	assert_eq!(e.kind, ErrorKind::Cancelled, "{e:?}");
	assert_eq!(e.code, "57014");
	assert!(finished - asked < Duration::from_secs(1), "took {:?} after the cancel", finished - asked);
	assert!(started.elapsed() < Duration::from_secs(5));
	// The connection survives a cancel.
	let mut d = worker.join().unwrap();
	assert_eq!(ok(d.as_mut(), "SELECT 2", true).pages[0].rows[0][0], Value::Int(2));
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn syntax_errors_carry_sqlstate_and_position() {
	let mut d = open(true);
	let (r, _) = run(d.as_mut(), "selec 1", true, 0);
	let e = r.unwrap_err();
	assert_eq!((e.kind, e.code.as_str(), e.position), (ErrorKind::Server, "42601", Some(1)), "{e:?}");
	let (r, _) = run(d.as_mut(), "select * frm t", true, 0);
	let e = r.unwrap_err();
	assert_eq!((e.code.as_str(), e.position), ("42601", Some(10)), "{e:?}");
	// The position counts characters, not bytes.
	let (r, _) = run(d.as_mut(), "select 'é', * frm t", true, 0);
	assert_eq!(r.unwrap_err().position, Some(15));
	// A missing relation has a position, a hint-less message and its own state.
	let (r, _) = run(d.as_mut(), "select * from nope_not_here", true, 0);
	let e = r.unwrap_err();
	assert_eq!((e.code.as_str(), e.position), ("42P01", Some(15)));
	assert!(e.message.contains("nope_not_here"));
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn values_arrive_typed() {
	let mut d = open(true);
	let sink = ok(
		d.as_mut(),
		"SELECT NULL::int AS n, ''::text AS e, 1.50::numeric(5,2) AS num, timestamptz '2026-12-10 14:03:22.5+00' AS ts, \
		 '{\"a\": 1,  \"b\": [1, 2]}'::jsonb AS j, '\\xdeadbeef'::bytea AS b, ARRAY[1,NULL,3] AS a, '{a,\"b c\"}'::text[] AS t, \
		 '12345678-9abc-def0-1122-334455667788'::uuid AS u, interval '1 year 2 mons 3 days 04:05:06' AS iv, \
		 1.5::float4 AS f4, '10.0.0.1/24'::inet AS ip, date '2025-01-01' AS d, true AS flag, 'x'::\"char\" AS ch, 42::bigint AS big",
		true,
	);
	let row = &sink.pages[0].rows[0];
	let shape = sink.shape.unwrap();
	assert_eq!(shape.columns.len(), 16);
	let show: Vec<String> = row.iter().map(Value::display).collect();
	assert_eq!(
		show,
		[
			"NULL",
			"",
			"1.50",
			"2026-12-10T14:03:22.5Z",
			r#"{"a":1,"b":[1,2]}"#,
			"\\xdeadbeef",
			"{1,NULL,3}",
			r#"{a,"b c"}"#,
			"12345678-9abc-def0-1122-334455667788",
			"1 year 2 mons 3 days 04:05:06",
			"1.5",
			"10.0.0.1/24",
			"2025-01-01",
			"true",
			"x",
			"42"
		]
	);
	assert!(matches!(row[0], Value::Null) && matches!(row[1], Value::Text(_)));
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn results_know_their_source_table_and_primary_key() {
	let mut w = open(false);
	ok(w.as_mut(), "DROP TABLE IF EXISTS src_probe", false);
	ok(w.as_mut(), "CREATE TABLE src_probe (a int, b int, c text, PRIMARY KEY (b, a))", false);
	ok(w.as_mut(), "INSERT INTO src_probe VALUES (1, 2, 'x')", false);
	let s = ok(w.as_mut(), "SELECT a, b, c FROM src_probe", false).shape.unwrap();
	let src = s.source.expect("one source table");
	assert_eq!((src.schema.as_str(), src.name.as_str()), ("public", "src_probe"));
	assert_eq!(src.primary_key, ["b", "a"]);
	assert_eq!(s.columns[2].table_oid, Some(src.oid));
	// A computed column breaks the link.
	assert!(ok(w.as_mut(), "SELECT a + 1 AS x FROM src_probe", false).shape.unwrap().source.is_none());
	// So does a join with another table.
	let j = ok(w.as_mut(), "SELECT x.a, y.relname FROM src_probe x JOIN pg_class y ON true", false).shape.unwrap();
	assert!(j.source.is_none());
	ok(w.as_mut(), "DROP TABLE src_probe", false);
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn statements_without_rows_report_a_tag() {
	let mut w = open(false);
	ok(w.as_mut(), "DROP TABLE IF EXISTS tag_probe", false);
	let (r, sink) = run(w.as_mut(), "CREATE TABLE tag_probe (a int)", false, 0);
	assert_eq!(r.unwrap().command, "CREATE TABLE");
	assert!(sink.pages.is_empty());
	let (r, _) = run(w.as_mut(), "INSERT INTO tag_probe SELECT generate_series(1, 7)", false, 0);
	let done = r.unwrap();
	assert_eq!((done.command.as_str(), done.rows), ("INSERT 0 7", 7));
	let (r, _) = run(w.as_mut(), "DELETE FROM tag_probe WHERE a > 5", false, 0);
	assert_eq!(r.unwrap().command, "DELETE 2");
	ok(w.as_mut(), "DROP TABLE tag_probe", false);
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn a_wrong_password_is_an_auth_error_and_bind_parameters_are_refused() {
	let e = driver::connect(&target(true), Some("definitely-wrong")).err().expect("login refused");
	assert!(e.is_auth(), "{e:?}");
	assert_eq!(e.code, "28P01");
	let mut d = open(true);
	let (r, _) = run(d.as_mut(), "SELECT $1::int", true, 0);
	let e = r.unwrap_err();
	assert_eq!(e.kind, ErrorKind::Client);
	assert!(e.message.contains("parameter"), "{}", e.message);
	// Several statements in one text are the server's call: it rejects them from a prepared statement.
	let (r, _) = run(d.as_mut(), "SELECT 1; SELECT 2", true, 0);
	assert_eq!(r.unwrap_err().code, "42601");
}

/// Needs a second server with `ssl = on` on `TERN_DB_TEST_TLS_PORT` (same credentials).
#[test]
#[ignore = "needs a PostgreSQL with ssl=on: TERN_DB_TEST_TLS_PORT"]
fn tls_is_negotiated_for_prefer_and_require_and_refused_for_disable() {
	let port: u16 = env("TERN_DB_TEST_TLS_PORT", "").parse().expect("TERN_DB_TEST_TLS_PORT");
	let encrypted = |mode: SslMode| {
		let mut t = target(true);
		t.connection.port = port;
		t.connection.sslmode = mode;
		let mut d = driver::connect(&t, Some(&env("TERN_DB_TEST_PASSWORD", "secret"))).expect("connect");
		ok(d.as_mut(), "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()", true).pages[0].rows[0][0].clone()
	};
	assert_eq!(encrypted(SslMode::Require), Value::Bool(true));
	assert_eq!(encrypted(SslMode::Prefer), Value::Bool(true));
	assert_eq!(encrypted(SslMode::Disable), Value::Bool(false));
	// A statement can be cancelled over TLS too.
	let mut t = target(true);
	t.connection.port = port;
	t.connection.sslmode = SslMode::Require;
	let mut d = driver::connect(&t, Some(&env("TERN_DB_TEST_PASSWORD", "secret"))).expect("connect");
	let canceller = d.canceller();
	let worker = std::thread::spawn(move || run(d.as_mut(), "SELECT pg_sleep(30)", true, 0).0);
	std::thread::sleep(Duration::from_millis(400));
	canceller.cancel().expect("cancel over TLS");
	assert_eq!(worker.join().unwrap().unwrap_err().code, "57014");
}

// ---- phase 2: the catalog, CSV export and the display cap ---------------------------------------------------

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tern_db::catalog::{RelKind, Scope};
use tern_db::driver::Remote;
use tern_db::export::{self, ExportEvent};
use tern_db::worker::{self, Command, DISPLAY_CAP, Event};

fn remote() -> Remote {
	Remote { target: target(false), password: Some(env("TERN_DB_TEST_PASSWORD", "secret")) }
}

/// Two schemas, a view, a materialized view, an index, a table without a primary key, a PascalCase table and a
/// 50,000-row table. `suffix` keeps parallel runs apart.
fn fixture(d: &mut dyn driver::Driver, s: &str) {
	for sql in [
		format!("DROP SCHEMA IF EXISTS {s}_a CASCADE"),
		format!("DROP SCHEMA IF EXISTS {s}_b CASCADE"),
		format!("CREATE SCHEMA {s}_a"),
		format!("CREATE SCHEMA {s}_b"),
		format!(
			"CREATE TABLE {s}_a.\"Sets\" (\"SetNum\" text PRIMARY KEY, \"Name\" text NOT NULL, year int DEFAULT 2000)"
		),
		format!("CREATE INDEX sets_name_idx ON {s}_a.\"Sets\" (\"Name\")"),
		format!("CREATE VIEW {s}_a.named_sets AS SELECT \"SetNum\", \"Name\" FROM {s}_a.\"Sets\""),
		format!(
			"CREATE MATERIALIZED VIEW {s}_a.set_years AS SELECT year, count(*) n FROM {s}_a.\"Sets\" GROUP BY year"
		),
		format!("CREATE TABLE {s}_b.loose (a int, b text)"),
		format!("CREATE TABLE {s}_b.big (id int PRIMARY KEY, label text, note text)"),
		format!(
			"INSERT INTO {s}_b.big SELECT i, 'row ' || i, CASE WHEN i % 7 = 0 THEN 'has, a comma and a \"quote\"' \
			 WHEN i % 11 = 0 THEN E'two\\nlines' END FROM generate_series(1, 50000) i"
		),
	] {
		ok(d, &sql, false);
	}
}

fn drop_fixture(d: &mut dyn driver::Driver, s: &str) {
	ok(d, &format!("DROP SCHEMA {s}_a CASCADE"), false);
	ok(d, &format!("DROP SCHEMA {s}_b CASCADE"), false);
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn the_catalog_lists_schemas_relations_columns_and_indexes() {
	let mut d = open(false);
	fixture(d.as_mut(), "tdbc");
	let cat = d.load_catalog(None, &Scope::user()).expect("catalog");
	assert!(cat.schemas.iter().all(|s| !s.system), "system schemas are hidden by default");
	assert_eq!(cat.search_path, ["public"], "the search path is what the server resolves names with");
	let a = cat.schemas.iter().find(|s| s.name == "tdbc_a").expect("schema a");
	let kinds: Vec<_> = a.relations.iter().map(|r| (r.name.as_str(), r.kind)).collect();
	assert_eq!(
		kinds,
		[("Sets", RelKind::Table), ("named_sets", RelKind::View), ("set_years", RelKind::Matview)],
		"tables, views and materialized views, PascalCase kept"
	);
	let sets = &a.relations[0];
	let cols: Vec<_> = sets.columns.iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.not_null, c.pk)).collect();
	assert_eq!(
		cols,
		[("SetNum", "text", true, true), ("Name", "text", true, false), ("year", "integer", false, false)]
	);
	assert_eq!(sets.columns[2].default.as_deref(), Some("2000"));
	let idx: Vec<_> = sets.indexes.iter().map(|i| (i.name.as_str(), i.unique, i.primary)).collect();
	assert!(idx.contains(&("sets_name_idx", false, false)), "{idx:?}");
	assert!(idx.contains(&("Sets_pkey", true, true)), "{idx:?}");
	let b = cat.schemas.iter().find(|s| s.name == "tdbc_b").expect("schema b");
	let loose = b.relations.iter().find(|r| r.name == "loose").unwrap();
	assert!(loose.columns.iter().all(|c| !c.pk) && loose.indexes.is_empty(), "no primary key");
	let big = b.relations.iter().find(|r| r.name == "big").unwrap();
	assert_eq!(big.columns.iter().filter(|c| c.pk).map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id"]);
	let with_system = d.load_catalog(None, &Scope::system()).expect("catalog with system");
	assert!(with_system.schemas.iter().any(|s| s.name == "pg_catalog" && s.system));
	assert!(with_system.schemas.iter().any(|s| s.name == "information_schema" && s.system));
	drop_fixture(d.as_mut(), "tdbc");
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn a_scoped_read_covers_only_the_schemas_named_and_the_listing_marks_the_engines_own() {
	let mut d = open(false);
	fixture(d.as_mut(), "tdbs");
	let listed = d.list_schemas(None).expect("the schemas");
	let find = |n: &str| listed.iter().find(|s| s.name == n).map(|s| s.system);
	assert_eq!(find("tdbs_a"), Some(false));
	assert_eq!(find("tdbs_b"), Some(false));
	assert_eq!(find("pg_catalog"), Some(true));
	assert_eq!(find("information_schema"), Some(true));
	assert_eq!(find("pg_toast"), None, "toast and temporary schemas are never listed");
	let cat = d.load_catalog(None, &Scope::only(vec!["tdbs_b".to_owned()])).expect("a scoped catalog");
	let names: Vec<&str> = cat.schemas.iter().map(|s| s.name.as_str()).collect();
	assert_eq!(names, ["tdbs_b"], "the schemas outside the scope are not read");
	let b = &cat.schemas[0];
	assert!(b.relations.iter().any(|r| r.name == "big" && !r.columns.is_empty()), "what is in scope is read whole");
	// A scope can name the engine's own schemas.
	let sys = d.load_catalog(None, &Scope::only(vec!["pg_catalog".to_owned()])).expect("a system schema");
	assert_eq!(sys.schemas.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["pg_catalog"]);
	assert!(sys.schemas[0].relations.iter().any(|r| r.name == "pg_class"));
	// A name with a quote in it is a name, not SQL.
	let odd = d.load_catalog(None, &Scope::only(vec!["x'; drop table y; --".to_owned()])).expect("an odd name");
	assert!(odd.schemas.is_empty());
	drop_fixture(d.as_mut(), "tdbs");
}

/// Counts the records of a CSV text (a newline inside quotes does not end one).
fn csv_records(text: &str) -> usize {
	let (mut n, mut quoted) = (0, false);
	for c in text.chars() {
		match c {
			'"' => quoted = !quoted,
			'\n' if !quoted => n += 1,
			_ => {}
		}
	}
	n
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn a_csv_export_has_every_row_and_the_header() {
	let mut d = open(false);
	fixture(d.as_mut(), "tdbe");
	let count = match &ok(d.as_mut(), "SELECT count(*) FROM tdbe_b.big", true).pages[0].rows[0][0] {
		Value::Int(n) => *n,
		other => panic!("{other:?}"),
	};
	assert_eq!(count, 50_000);
	let mut out = Vec::new();
	let mut ticks = 0;
	let done = d
		.export_csv("SELECT * FROM tdbe_b.big ORDER BY id", &mut out, &mut |_| {
			ticks += 1;
			true
		})
		.expect("export");
	let text = String::from_utf8(out).unwrap();
	assert!(text.starts_with("id,label,note\n1,row 1,\n"), "{}", &text[..40]);
	assert_eq!(done.rows, 50_000, "the counter agrees with count(*)");
	assert_eq!(csv_records(&text) - 1, 50_000, "records in the file, header excluded, quotes and newlines respected");
	assert_eq!(done.bytes as usize, text.len());
	assert!(!done.cancelled && ticks > 1);
	assert!(text.contains("\"has, a comma and a \"\"quote\"\"\""), "csv quoting");
	assert!(text.contains("\"two\nlines\""), "embedded newline stays inside its record");
	// Stopping from the progress callback ends it early.
	let mut out = Vec::new();
	let stopped = d.export_csv("SELECT * FROM tdbe_b.big", &mut out, &mut |_| false).expect("cancelled export");
	assert!(stopped.cancelled && stopped.rows < 50_000);
	drop_fixture(d.as_mut(), "tdbe");
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn an_export_thread_writes_a_private_file_and_a_cancel_removes_it() {
	let mut d = open(false);
	fixture(d.as_mut(), "tdbx");
	let dir = std::env::temp_dir().join(format!("tdb-export-{}", std::process::id()));
	std::fs::create_dir_all(&dir).unwrap();
	let finish = |sql: &str, name: &str, cancel: bool| {
		let (tx, rx) = channel();
		let flag = Arc::new(AtomicBool::new(cancel));
		export::spawn(remote(), sql.to_owned(), dir.join(name), tx, None, flag, 0);
		loop {
			match rx.recv_timeout(Duration::from_secs(60)).expect("export event") {
				Event::Export(_, ExportEvent::Progress(_)) => {}
				Event::Export(_, e) => return e,
				_ => panic!("unexpected event"),
			}
		}
	};
	let done = finish("SELECT * FROM tdbx_b.big", "all.csv", false);
	let ExportEvent::Done { rows, cancelled, bytes, .. } = done else { panic!("{done:?}") };
	assert_eq!((rows, cancelled), (50_000, false));
	let meta = std::fs::metadata(dir.join("all.csv")).unwrap();
	assert_eq!(meta.len(), bytes);
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		assert_eq!(meta.permissions().mode() & 0o777, 0o600);
	}
	// A file that exists is never overwritten.
	assert!(matches!(finish("SELECT 1", "all.csv", false), ExportEvent::Failed(_)));
	assert_eq!(std::fs::metadata(dir.join("all.csv")).unwrap().len(), bytes);
	// A cancel leaves no partial file.
	let cancelled = finish("SELECT * FROM tdbx_b.big", "cancelled.csv", true);
	assert!(matches!(cancelled, ExportEvent::Done { cancelled: true, .. }), "{cancelled:?}");
	assert!(!dir.join("cancelled.csv").exists());
	// Export is read-only even on a read-write connection: a DELETE .. RETURNING is refused by the server.
	let refused = finish("DELETE FROM tdbx_b.big RETURNING *", "delete.csv", false);
	assert!(matches!(refused, ExportEvent::Failed(_)), "{refused:?}");
	assert!(!dir.join("delete.csv").exists());
	let n = ok(d.as_mut(), "SELECT count(*) FROM tdbx_b.big", true).pages[0].rows[0][0].clone();
	assert_eq!(n, Value::Int(50_000));
	std::fs::remove_dir_all(&dir).unwrap();
	drop_fixture(d.as_mut(), "tdbx");
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn the_worker_stops_at_the_display_cap_and_a_next_statement_still_runs() {
	let (cmd_tx, cmd_rx) = channel();
	let (ev_tx, events) = channel();
	let mut conn = target(false).connection;
	conn.name = format!("tdb-itest-{}", std::process::id());
	let handle = worker::spawn(conn, cmd_rx, ev_tx, None);
	let next = |events: &std::sync::mpsc::Receiver<Event>| events.recv_timeout(Duration::from_secs(60)).expect("event");
	loop {
		match next(&events) {
			Event::NeedPassword { .. } => cmd_tx
				.send(Command::Password { password: env("TERN_DB_TEST_PASSWORD", "secret"), remember: false })
				.unwrap(),
			Event::Connected { .. } => break,
			Event::Tunnel(_) | Event::TunnelWatch(_) | Event::Notice(_) | Event::KeyringFailed(_) => {}
			_ => panic!("unexpected event"),
		}
	}
	cmd_tx.send(Command::Run { sql: "SELECT i FROM generate_series(1, 5000) i".into(), database: None }).unwrap();
	let (mut rows, mut capped_pages, mut finished) = (0, 0, false);
	while !finished {
		match next(&events) {
			Event::Page { page, capped, .. } => {
				rows += page.rows.len();
				capped_pages += usize::from(capped);
				if !page.done && !capped {
					cmd_tx.send(Command::More).unwrap();
				}
			}
			Event::Finished(_) => finished = true,
			Event::Started | Event::Shape(_) => {}
			_ => panic!("unexpected event"),
		}
	}
	assert_eq!((rows, capped_pages), (DISPLAY_CAP, 1), "no rows past the cap, and the cursor reports it");
	// The connection is free for the next statement.
	cmd_tx.send(Command::Run { sql: "SELECT 1".into(), database: None }).unwrap();
	loop {
		match next(&events) {
			Event::Finished(_) => break,
			Event::Page { page, .. } => assert_eq!(page.rows.len(), 1),
			Event::Started | Event::Shape(_) => {}
			_ => panic!("unexpected event"),
		}
	}
	cmd_tx.send(Command::Quit).unwrap();
	handle.join().unwrap();
}

#[test]
#[ignore = "needs a PostgreSQL: see the module docs"]
fn cancelling_a_huge_export_stops_at_once_instead_of_reading_the_rest() {
	let path = std::env::temp_dir().join(format!("tdb-huge-{}.csv", std::process::id()));
	let (tx, rx) = channel();
	let flag = Arc::new(AtomicBool::new(false));
	let sql = "SELECT i, md5(i::text) AS h, repeat('x', 100) AS pad FROM generate_series(1, 40000000) i";
	export::spawn(remote(), sql.to_owned(), path.clone(), tx, None, Arc::clone(&flag), 0);
	let mut cancelled_at = None;
	let end = loop {
		match rx.recv_timeout(Duration::from_secs(120)).expect("export event") {
			Event::Export(_, ExportEvent::Progress(p)) => {
				if p.rows > 100_000 && cancelled_at.is_none() {
					flag.store(true, std::sync::atomic::Ordering::Relaxed);
					cancelled_at = Some(Instant::now());
				}
			}
			Event::Export(_, e) => break e,
			_ => {}
		}
	};
	let took = cancelled_at.expect("progress arrived").elapsed();
	assert!(matches!(end, ExportEvent::Done { cancelled: true, .. }), "{end:?}");
	assert!(took < Duration::from_secs(4), "cancel took {took:?}; the rest of the result must not be read");
	assert!(!path.exists(), "the partial file is removed");
}
