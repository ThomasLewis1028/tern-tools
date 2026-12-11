//! How many server sessions a connection holds: the catalog thread lets its session go when it is idle (DEC-041).
//! Ignored by default; needs the same servers as `tests/postgres.rs` and `tests/mssql.rs` (see their headers). The
//! idle time is shortened to 2 s here; the window's own is 30 s (`meta::IDLE`).

use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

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

fn next_catalog(rx: &Receiver<Event>) {
	loop {
		if let Event::Catalog(_, result) = rx.recv_timeout(Duration::from_secs(30)).expect("the catalog answers") {
			result.expect("a catalog");
			return;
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
	commands.send(MetaCommand::Refresh { system: false, database: None }).unwrap();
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
