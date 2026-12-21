//! How many server sessions a connection holds: the catalog thread lets its session go when it is idle (DEC-041), and
//! on PostgreSQL each database it has read has a session of its own that goes idle on its own clock (DEC-042).
//! Ignored by default; needs the same servers as `tests/postgres.rs` and `tests/mssql.rs` (see their headers). The
//! idle time is shortened to 2 s here; the window's own is 30 s (`meta::IDLE`).

use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use tern_db::catalog::Scope;
use tern_db::config::{Auth, Connection, Encrypt, Kind, SslMode};
use tern_db::driver::{Driver, Follow, Page, Remote, Request, Shape, Sink, Target};
use tern_db::meta::{self, MetaCommand};
use tern_db::worker::Event;

const IDLE: Duration = Duration::from_secs(2);

fn env(name: &str, default: &str) -> String {
	std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

fn postgres() -> Remote {
	let connection = Connection {
		name: "sessions".into(),
		kind: Kind::Postgres,
		ssh: None,
		host: "127.0.0.1".into(),
		port: env("TERN_DB_TEST_PORT", "5432").parse().expect("TERN_DB_TEST_PORT"),
		database: env("TERN_DB_TEST_DB", "test"),
		user: env("TERN_DB_TEST_USER", "test"),
		read_only: true,
		sslmode: SslMode::Prefer,
		container: None,
		instance: None,
		auth: None,
		encrypt: None,
		trust_server_certificate: None,
		token_command: None,
		create: false,
		visibility: tern_db::config::Visibility::default(),
	};
	Remote { target: Target::new(connection, None), password: Some(env("TERN_DB_TEST_PASSWORD", "secret")) }
}

fn mssql() -> Remote {
	let connection = Connection {
		name: "sessions".into(),
		kind: Kind::Mssql,
		ssh: None,
		host: "127.0.0.1".into(),
		port: std::env::var("TERN_DB_MSSQL_PORT").expect("TERN_DB_MSSQL_PORT").parse().expect("a port"),
		database: String::new(),
		user: "sa".into(),
		read_only: true,
		sslmode: SslMode::Prefer,
		container: None,
		instance: None,
		auth: Some(Auth::Sql),
		encrypt: Some(Encrypt::Required),
		trust_server_certificate: Some(true),
		token_command: None,
		create: false,
		visibility: tern_db::config::Visibility::default(),
	};
	Remote {
		target: Target::new(connection, None),
		password: Some(std::env::var("TERN_DB_MSSQL_PASSWORD").expect("TERN_DB_MSSQL_PASSWORD")),
	}
}

fn scalar(d: &mut dyn Driver, sql: &str) -> i64 {
	struct One(i64);
	impl Sink for One {
		fn shape(&mut self, _: &Shape) {}
		fn page(&mut self, p: Page) -> Follow {
			self.0 = p.rows[0][0].display().parse().expect("a number");
			Follow::Stop
		}
	}
	let mut one = One(-1);
	d.execute(&Request { sql: sql.to_owned(), page_size: 10, read_only: true, database: None }, &mut one)
		.expect("count");
	one.0
}

/// Waits for the catalog thread's next answer: the listing of databases (what it does at start) or a catalog.
fn next_catalog(rx: &Receiver<Event>) {
	loop {
		match rx.recv_timeout(Duration::from_secs(30)).expect("the catalog answers") {
			Event::Catalog(_, result) => {
				result.expect("a catalog");
				return;
			}
			Event::Databases(result) => {
				result.expect("a listing");
				return;
			}
			_ => {}
		}
	}
}

/// The connection's own sessions: one for the "worker" the test holds, plus the catalog's while it has one.
fn run(remote: Remote, count_sql: &str) {
	let mut observer = remote.connect().expect("observer");
	let mut worker = remote.connect().expect("worker");
	let _ = &mut worker;
	assert_eq!(scalar(observer.as_mut(), count_sql), 1, "the worker's session alone");
	let (tx, rx) = channel();
	let commands = meta::spawn_with(remote, tx, None, IDLE);
	next_catalog(&rx);
	assert_eq!(scalar(observer.as_mut(), count_sql), 2, "the worker's and the catalog's, right after a load");
	std::thread::sleep(IDLE + Duration::from_secs(2));
	assert_eq!(scalar(observer.as_mut(), count_sql), 1, "the catalog let its session go when it was idle");
	// A refresh connects again and reports as before, then lets go again.
	commands.send(MetaCommand::Refresh { scope: Scope::user(), database: None }).unwrap();
	next_catalog(&rx);
	assert_eq!(scalar(observer.as_mut(), count_sql), 2, "during a refresh");
	std::thread::sleep(IDLE + Duration::from_secs(2));
	assert_eq!(scalar(observer.as_mut(), count_sql), 1);
	// Closing the window ends the thread too.
	drop(commands);
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn postgres_catalog_session_is_closed_when_idle() {
	run(
		postgres(),
		"SELECT count(*) FROM pg_stat_activity WHERE usename = current_user AND datname = current_database() AND pid <> pg_backend_pid()",
	);
}

#[test]
#[ignore = "needs a SQL Server: see tests/mssql.rs"]
fn sql_server_catalog_session_is_closed_when_idle() {
	run(
		mssql(),
		"SELECT COUNT(*) FROM sys.dm_exec_sessions WHERE is_user_process = 1 AND login_name = SUSER_SNAME() AND session_id <> @@SPID",
	);
}

/// How many sessions `database` has open for the test's role, counted by a connection to the default database.
fn sessions_in(observer: &mut dyn Driver, database: &str) -> i64 {
	scalar(
		observer,
		&format!(
			"SELECT count(*) FROM pg_stat_activity WHERE usename = current_user AND datname = '{database}' AND pid <> pg_backend_pid()"
		),
	)
}

#[test]
#[ignore = "needs a PostgreSQL: see tests/postgres.rs"]
fn postgres_catalog_sessions_go_idle_one_database_at_a_time() {
	let mut remote = postgres();
	let (a, b) = (format!("tdb_idle_a_{}", std::process::id()), format!("tdb_idle_b_{}", std::process::id()));
	// Both look from the `postgres` database: the other test counts the sessions in the configured one.
	let mut observer = remote.in_database(Some("postgres")).connect().expect("observer");
	let mut admin = postgres::Config::new()
		.host("127.0.0.1")
		.port(remote.target.connection.port)
		.user(&remote.target.connection.user)
		.password(remote.password.clone().unwrap())
		.dbname("postgres")
		.ssl_mode(postgres::config::SslMode::Disable)
		.connect(postgres::NoTls)
		.expect("admin");
	for db in [&a, &b] {
		admin.batch_execute(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)")).unwrap();
		admin.batch_execute(&format!("CREATE DATABASE {db}")).unwrap();
	}
	// The connection's own database is `a`.
	remote.target.connection.database = a.clone();
	let (tx, rx) = channel();
	let commands = meta::spawn_with(remote, tx, None, IDLE);
	next_catalog(&rx);
	commands.send(MetaCommand::Refresh { scope: Scope::user(), database: Some(b.clone()) }).unwrap();
	next_catalog(&rx);
	assert_eq!(
		(sessions_in(observer.as_mut(), &a), sessions_in(observer.as_mut(), &b)),
		(1, 1),
		"one per database read"
	);
	// `a` is read again (by name this time: it is the same session as the connection's own) while `b` is left alone:
	// only `b` goes idle.
	std::thread::sleep(Duration::from_millis(1200));
	commands.send(MetaCommand::Refresh { scope: Scope::user(), database: Some(a.clone()) }).unwrap();
	next_catalog(&rx);
	std::thread::sleep(Duration::from_millis(1300));
	assert_eq!(sessions_in(observer.as_mut(), &b), 0, "the database nobody asked for again lets its session go");
	assert_eq!(sessions_in(observer.as_mut(), &a), 1, "the one that was read again keeps its session");
	std::thread::sleep(IDLE);
	assert_eq!(sessions_in(observer.as_mut(), &a), 0, "and then goes idle too");
	drop(commands);
	for db in [&a, &b] {
		let _ = admin.batch_execute(&format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"));
	}
}
