//! Every database of a PostgreSQL server under one connection (DEC-042): the catalog lists them, each database has a
//! session of its own that keeps its state, a cancel reaches the session that runs the statement, read-only holds
//! in all of them, and rows are edited where the table is. Ignored by default; start a server as `tests/postgres.rs`
//! says. These tests make and drop databases of their own, and live in a file of their own: dropping a database
//! stalls the server long enough to widen the race between the catalog reads and the DDL of `tests/postgres.rs`'s
//! fixtures, which run beside them in one binary.
//!
//! ```sh
//! TERN_DB_TEST_PORT=... TERN_DB_TEST_PASSWORD=secret TERN_DB_TEST_USER=test TERN_DB_TEST_DB=test \
//!     cargo test --test databases -- --ignored
//! ```

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tern_db::catalog::Scope;
use tern_db::config::{Connection, Kind, SslMode};
use tern_db::driver::{self, DbError, Driver, Follow, Page, Remote, Request, Sessions, Shape, Sink, Target};
use tern_db::rowedit::{self, EditCommand, EditOutput};
use tern_db::value::Value;
use tern_db::worker::{self, Command, Event};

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

/// The first cell of a statement's result, as text.
fn first_cell(d: &mut dyn Driver, sql: &str) -> String {
	struct First(Option<String>);
	impl Sink for First {
		fn shape(&mut self, _: &Shape) {}
		fn page(&mut self, p: Page) -> Follow {
			self.0 = p.rows.first().map(|r| r[0].display());
			Follow::Stop
		}
	}
	let mut first = First(None);
	d.execute(&Request { sql: sql.to_owned(), page_size: 10, read_only: true, database: None }, &mut first)
		.unwrap_or_else(|e| panic!("{sql}: {e}"));
	first.0.expect("a row")
}

/// Two databases of the server made for one test and dropped with it, so no other test's DDL runs in them. The
/// connection's own is `home`; `marker` is a table of `name` only and `home_marker` one of `home` only.
struct Alt {
	home: String,
	name: String,
	marker: String,
	home_marker: String,
}

/// A throwaway admin connection to `database`: `CREATE DATABASE` cannot run in the driver's per-statement transaction.
fn admin(database: &str) -> postgres::Client {
	postgres::Config::new()
		.host("127.0.0.1")
		.port(env("TERN_DB_TEST_PORT", "5432").parse().expect("TERN_DB_TEST_PORT"))
		.user(&env("TERN_DB_TEST_USER", "test"))
		.password(env("TERN_DB_TEST_PASSWORD", "secret"))
		.dbname(database)
		.ssl_mode(postgres::config::SslMode::Disable)
		.connect(postgres::NoTls)
		.expect("admin connection")
}

impl Alt {
	/// `tag` keeps the tests that run side by side apart.
	fn new(tag: &str) -> Self {
		let pid = std::process::id();
		let (home, name) = (format!("tdb_{tag}_home_{pid}"), format!("tdb_{tag}_other_{pid}"));
		let (marker, home_marker) = (format!("only_in_{tag}"), format!("only_at_home_{tag}"));
		let mut server = admin("postgres");
		for db in [&home, &name] {
			server.batch_execute(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)")).expect("drop leftovers");
			server.batch_execute(&format!("CREATE DATABASE {db}")).expect("create a database");
		}
		admin(&home).batch_execute(&format!("CREATE TABLE {home_marker} (id int)")).expect("home table");
		admin(&name)
			.batch_execute(&format!(
				"CREATE TABLE {marker} (id int PRIMARY KEY, note text); INSERT INTO {marker} VALUES (1, 'second')"
			))
			.expect("second database's table");
		Self { home, name, marker, home_marker }
	}

	/// The connection whose own database is `home`.
	fn remote(&self, read_only: bool) -> Remote {
		let mut r = Remote { target: target(read_only), password: Some(env("TERN_DB_TEST_PASSWORD", "secret")) };
		r.target.connection.database.clone_from(&self.home);
		r
	}
}

impl Drop for Alt {
	fn drop(&mut self) {
		let mut server = admin("postgres");
		for db in [&self.home, &self.name] {
			let _ = server.batch_execute(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"));
		}
	}
}

fn relation_names(cat: &tern_db::catalog::Catalog) -> Vec<&str> {
	cat.schemas.iter().flat_map(|s| s.relations.iter().map(|r| r.name.as_str())).collect()
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn the_listing_names_every_database_and_says_which_it_is_in() {
	let alt = Alt::new("list");
	let mut sessions = Sessions::new(alt.remote(true));
	let list = sessions.session(None).expect("log in").list_databases().expect("the listing");
	assert_eq!(list.current, alt.home, "the database the session is logged in to");
	let names: Vec<&str> = list.databases.iter().map(|d| d.name.as_str()).collect();
	assert!(names.contains(&alt.home.as_str()), "{names:?}");
	assert!(names.contains(&alt.name.as_str()), "{names:?}");
	assert!(!names.iter().any(|n| *n == "template0" || *n == "template1"), "templates are never listed: {names:?}");
	// Each database's own session lists the same databases and says which it is in. (Other tests make and drop
	// databases beside this one, so the lists are compared for these two only.)
	let there = sessions.session(Some(&alt.name)).expect("log in").list_databases().expect("the listing");
	assert_eq!(there.current, alt.name);
	let names: Vec<&str> = there.databases.iter().map(|d| d.name.as_str()).collect();
	assert!(names.contains(&alt.home.as_str()) && names.contains(&alt.name.as_str()), "{names:?}");
	// A catalog is of one database.
	let cat = sessions.session(None).expect("log in").load_catalog(None, &Scope::user()).expect("catalog");
	assert_eq!(cat.database.as_deref(), Some(alt.home.as_str()));
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn another_databases_catalog_holds_its_tables_and_not_the_first_ones() {
	let alt = Alt::new("cat");
	let mut sessions = Sessions::new(alt.remote(true));
	let first = sessions.session(None).expect("first").load_catalog(None, &Scope::user()).expect("catalog");
	let second = sessions
		.session(Some(&alt.name))
		.expect("second")
		.load_catalog(Some(&alt.name), &Scope::user())
		.expect("catalog");
	assert_eq!(relation_names(&first), [alt.home_marker.as_str()], "the first database's tables, and only those");
	assert_eq!(relation_names(&second), [alt.marker.as_str()], "the second database's tables, and only those");
	let cols: Vec<_> = second.schemas[0].relations[0].columns.iter().map(|c| (c.name.as_str(), c.pk)).collect();
	assert_eq!(cols, [("id", true), ("note", false)]);
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn a_login_to_another_database_reuses_the_first_logins_password() {
	let alt = Alt::new("pw");
	let mut sessions = Sessions::new(alt.remote(true));
	let here =
		first_cell(sessions.session(Some(&alt.name)).expect("the same password logs in"), "SELECT current_database()");
	assert_eq!(here, alt.name);
	// The configured database is still the default, and is a login of its own, not a changed session.
	let there = first_cell(sessions.session(None).unwrap(), "SELECT current_database()");
	assert_eq!(there, alt.home);
	// What differs between the two logins is the database: the in-memory password is carried over, nothing is asked.
	let r = alt.remote(true).in_database(Some(&alt.name));
	assert_eq!((r.target.database(), r.password.as_deref()), (alt.name.as_str(), Some("secret")));
}

/// The worker on a connection, driven the way the window drives it.
struct Live {
	commands: Sender<Command>,
	events: Receiver<Event>,
	canceller: Arc<dyn driver::Canceller>,
	handle: Option<JoinHandle<()>>,
}

impl Live {
	fn start(alt: &Alt, read_only: bool) -> Self {
		let (commands, cmd_rx) = channel();
		let (ev_tx, events) = channel();
		let mut conn = alt.remote(read_only).target.connection;
		conn.name = format!("tdb-alldb-{}", alt.home);
		let handle = worker::spawn(conn, cmd_rx, ev_tx, None);
		let canceller = loop {
			match events.recv_timeout(Duration::from_secs(60)).expect("event") {
				Event::NeedPassword { .. } => commands
					.send(Command::Password { password: env("TERN_DB_TEST_PASSWORD", "secret"), remember: false })
					.unwrap(),
				Event::Connected { canceller, .. } => break canceller,
				Event::Tunnel(_) | Event::TunnelWatch(_) | Event::Notice(_) | Event::KeyringFailed(_) => {}
				_ => panic!("unexpected event"),
			}
		};
		Self { commands, events, canceller, handle: Some(handle) }
	}

	/// Sends a statement to `database` and waits for how it ended, with the rows it returned. A password prompt after
	/// the first login is a failure: every other database logs in with the password the first one used.
	fn run(&self, sql: &str, database: Option<&str>) -> Result<Vec<Vec<Value>>, DbError> {
		self.commands.send(Command::Run { sql: sql.to_owned(), database: database.map(str::to_owned) }).unwrap();
		let mut rows = Vec::new();
		loop {
			match self.events.recv_timeout(Duration::from_secs(60)).expect("event") {
				Event::Page { page, .. } => rows.extend(page.rows),
				Event::Finished(_) => return Ok(rows),
				Event::Failed { error, .. } => return Err(error),
				Event::NeedPassword { .. } => panic!("the second database asked for a password"),
				_ => {}
			}
		}
	}

	fn text(&self, sql: &str, database: Option<&str>) -> String {
		self.run(sql, database).unwrap_or_else(|e| panic!("{sql}: {e}"))[0][0].display()
	}
}

impl Drop for Live {
	fn drop(&mut self) {
		let _ = self.commands.send(Command::Quit);
		if let Some(h) = self.handle.take() {
			let _ = h.join();
		}
	}
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn a_statement_runs_in_the_database_it_names_and_each_database_keeps_its_session_state() {
	let alt = Alt::new("run");
	let live = Live::start(&alt, false);
	assert_eq!(live.text("SELECT current_database()", None), alt.home, "no database: the connection's own");
	assert_eq!(live.text("SELECT current_database()", Some(&alt.home)), alt.home);
	assert_eq!(live.text("SELECT current_database()", Some(&alt.name)), alt.name);
	// Session state set in the first database ...
	live.run("SET application_name = 'state-at-home'", None).unwrap();
	live.run("CREATE TEMP TABLE scratch (n int)", None).unwrap();
	live.run("INSERT INTO scratch VALUES (7)", None).unwrap();
	// ... is not in the second database's session, which has its own ...
	assert_eq!(live.text("SHOW application_name", Some(&alt.name)), "tern-db");
	live.run("SET application_name = 'state-in-second'", Some(&alt.name)).unwrap();
	let missing = live.run("SELECT n FROM scratch", Some(&alt.name)).unwrap_err();
	assert_eq!(missing.code, "42P01", "a temp table belongs to its session: {missing}");
	// ... and is still there after running in the second one and coming back.
	assert_eq!(live.text("SHOW application_name", None), "state-at-home");
	assert_eq!(live.text("SELECT n FROM scratch", None), "7");
	assert_eq!(live.text("SHOW application_name", Some(&alt.name)), "state-in-second");
	// A table of the second database is read there, and is not found in the first.
	assert_eq!(live.text(&format!("SELECT note FROM {}", alt.marker), Some(&alt.name)), "second");
	let e = live.run(&format!("SELECT note FROM {}", alt.marker), None).unwrap_err();
	assert_eq!(e.code, "42P01", "{e}");
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn cancel_stops_the_statement_on_the_session_it_runs_on() {
	let alt = Alt::new("cancel");
	let live = Live::start(&alt, false);
	// Open the first login's session and leave the statement running in the second database's.
	assert_eq!(live.text("SELECT 1", None), "1");
	live.commands
		.send(Command::Run { sql: "SELECT pg_sleep(60)".to_owned(), database: Some(alt.name.clone()) })
		.unwrap();
	let mut server = admin("postgres");
	let mut sleeping = || {
		server
			.query_one(
				"SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND query LIKE 'SELECT pg_sleep%' AND state = 'active'",
				&[&alt.name],
			)
			.expect("activity")
			.get::<_, i64>(0)
	};
	let started = Instant::now();
	while sleeping() == 0 {
		assert!(started.elapsed() < Duration::from_secs(20), "the statement never started");
		std::thread::sleep(Duration::from_millis(100));
	}
	live.canceller.cancel().expect("cancel");
	let error = loop {
		match live.events.recv_timeout(Duration::from_secs(20)).expect("the cancel ends the statement") {
			Event::Failed { error, .. } => break error,
			Event::Finished(_) => panic!("the statement ran to the end"),
			_ => {}
		}
	};
	assert_eq!(error.code, "57014", "{error}");
	assert!(started.elapsed() < Duration::from_secs(30), "stopped at once, not after the sleep");
	// Both sessions are usable afterwards.
	assert_eq!(live.text("SELECT current_database()", Some(&alt.name)), alt.name);
	assert_eq!(live.text("SELECT current_database()", None), alt.home);
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn read_only_applies_to_every_databases_session() {
	let alt = Alt::new("ro");
	let live = Live::start(&alt, true);
	assert_eq!(live.text(&format!("SELECT note FROM {}", alt.marker), Some(&alt.name)), "second");
	let e = live.run(&format!("INSERT INTO {} VALUES (2, 'x')", alt.marker), Some(&alt.name)).unwrap_err();
	assert_eq!(e.code, "25006", "{e}");
	// The session-wide default is on too: a statement that does not set its own transaction mode cannot write either.
	assert_eq!(live.text("SHOW default_transaction_read_only", Some(&alt.name)), "on");
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn rows_are_edited_in_the_database_the_table_is_in() {
	let alt = Alt::new("edit");
	let mut sessions = Sessions::new(alt.remote(false));
	let oid: i64 = admin(&alt.name)
		.query_one(&format!("SELECT '{}'::regclass::oid::bigint", alt.marker), &[])
		.expect("oid")
		.get(0);
	let oid = u32::try_from(oid).unwrap();
	let run = |sessions: &mut Sessions, command| rowedit::run(sessions, command).result;
	// An OID means something in its database only: the first database does not have it.
	let there = run(&mut sessions, EditCommand::Describe { id: 1, database: None, oid });
	assert!(there.expect_err("not in the first database").message.contains("no longer exists"));
	let described = run(&mut sessions, EditCommand::Describe { id: 2, database: Some(alt.name.clone()), oid });
	let Ok(EditOutput::Described(table)) = described else {
		panic!("the table is in the second database: {described:?}")
	};
	assert_eq!((table.database.as_deref(), table.name.as_str()), (Some(alt.name.as_str()), alt.marker.as_str()));
	// Read and write go to the table's own database, whatever the connection's.
	let cols: Vec<usize> = (0..table.columns.len()).collect();
	let read = run(
		&mut sessions,
		EditCommand::Read { id: 3, table: Arc::clone(&table), cols: cols.clone(), key: vec!["1".into()] },
	);
	let Ok(EditOutput::Row(Some(row))) = read else { panic!("{read:?}") };
	let changes = vec![(1, Some("edited".to_owned()))];
	let update = run(
		&mut sessions,
		EditCommand::Update {
			id: 4,
			table: Arc::clone(&table),
			cols,
			key: vec!["1".into()],
			xmin: row.xmin,
			changes,
			write: true,
		},
	);
	assert!(matches!(update, Ok(EditOutput::Updated(Some(_)))), "{update:?}");
	let note: String =
		admin(&alt.name).query_one(&format!("SELECT note FROM {} WHERE id = 1", alt.marker), &[]).unwrap().get(0);
	assert_eq!(note, "edited");
}
