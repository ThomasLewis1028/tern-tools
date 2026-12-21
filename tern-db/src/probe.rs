//! "Test connection": the whole way in, as a real connect does it (container address, ssh tunnel, login), then
//! `select version()`, `current_user` and the database list, and out again. Nothing is kept.

use crate::config::Connection;
use crate::discover::{self, Exec};
use crate::driver::{self, Follow, Page, Request, Shape, Sink, Target};
use crate::secrets;
use crate::tunnel::{READY_TIMEOUT, Tunnel};

/// What a successful test found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
	/// `select version()`.
	pub version: String,
	/// `current_user`.
	pub user: String,
	/// `current_database()`.
	pub database: String,
	/// The databases the role can see, without templates.
	pub databases: Vec<String>,
	/// Whose Entra token logged in: "Signed in as tlewis2@company.com via Windows Azure CLI".
	pub identity: Option<String>,
	/// How it got there: "through ssh ds1 to 172.18.0.4:5432 (container wiki-js-db-1)".
	pub route: String,
	/// Whether the login can write in the database it landed in (SQL Server only: a PostgreSQL connection is
	/// read-only by its own transaction mode, so the question is about the role there and is not asked).
	pub can_write: Option<bool>,
}

/// Why a test did not finish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
	/// The server wants a password (or refused the one tried).
	NeedPassword {
		/// A password was tried and refused.
		rejected: bool,
	},
	/// Anything else, worded for a person.
	Other(String),
}

/// Runs the test. `password` is what the person typed; without one the pgpass file and the keyring are tried.
/// `step` hears what is happening ("Opening the ssh tunnel…"). Returns the report and the password that worked.
pub fn test(
	conn: &Connection,
	password: Option<&str>,
	step: &mut dyn FnMut(&str),
) -> Result<(Report, Option<String>), Failure> {
	if conn.kind.is_file() {
		return file_report(conn, step);
	}
	let mut host = conn.host.clone();
	let mut route: String;
	if let Some(container) = &conn.container {
		step(&format!("Looking up the address of container {container}…"));
		let ip = discover::container_ip(&Exec::new(conn.ssh.clone()), container).map_err(Failure::Other)?;
		host = ip.to_string();
	}
	// Held until the queries are done: dropping it closes the tunnel.
	let mut _tunnel = None;
	let via = match &conn.ssh {
		Some(alias) => {
			step(&format!("Opening the ssh tunnel through {alias}…"));
			let tunnel = Tunnel::start(alias, &host, conn.port).map_err(|e| Failure::Other(e.to_string()))?;
			tunnel
				.watch()
				.wait_ready(READY_TIMEOUT)
				.map_err(|e| Failure::Other(format!("The ssh tunnel did not come up. {e}")))?;
			let port = tunnel.port;
			_tunnel = Some(tunnel);
			route = format!("through ssh {alias} to {host}:{}", conn.port);
			Some(("127.0.0.1".to_owned(), port))
		}
		None if conn.container.is_some() => {
			route = format!("to {host}:{}", conn.port);
			Some((host.clone(), conn.port))
		}
		None => {
			route = format!("to {}:{}", conn.host, conn.port);
			None
		}
	};
	if let Some(c) = &conn.container {
		route.push_str(&format!(" (container {c})"));
	}
	let mut pw: Option<String> = password.map(str::to_owned);
	let from_store = pw.is_none();
	let mut stored = false;
	if from_store && secrets::needs_password(conn) {
		let found = secrets::find_password(conn).password;
		stored = found.as_ref().is_some_and(|(_, source)| *source == secrets::Source::Keyring);
		pw = found.map(|(p, _)| p);
	}
	step("Logging in…");
	let target = Target::new(conn.clone(), via);
	let mut driver = match driver::connect(&target, pw.as_deref()) {
		Ok(d) => d,
		Err(e) if e.is_auth() && secrets::needs_password(conn) => {
			// A stored password the server refused is stale: it is not offered again.
			if from_store && pw.is_some() && stored {
				secrets::keyring_forget(conn);
			}
			return Err(Failure::NeedPassword { rejected: pw.is_some() });
		}
		Err(e) => return Err(Failure::Other(e.to_string())),
	};
	step("Asking the server…");
	if conn.kind == crate::config::Kind::Mssql {
		return mssql_report(driver.as_mut(), route, pw);
	}
	let first = rows(driver.as_mut(), "select version(), current_user, current_database()")?;
	let row = first.first().cloned().unwrap_or_default();
	let cell = |i: usize| row.get(i).cloned().unwrap_or_default();
	let dbs =
		rows(driver.as_mut(), "select datname from pg_database where not datistemplate and datallowconn order by 1")?;
	let report = Report {
		version: cell(0),
		user: cell(1),
		database: cell(2),
		databases: dbs.into_iter().filter_map(|r| r.into_iter().next()).collect(),
		identity: None,
		route,
		can_write: None,
	};
	Ok((report, pw))
}

/// Opens a SQLite file and reads its schema: what the form's test shows for a connection that has no server. The route is
/// the file's path, and `can_write` is whether the file can be written on disk (not whether the connection may).
fn file_report(conn: &Connection, step: &mut dyn FnMut(&str)) -> Result<(Report, Option<String>), Failure> {
	let path = conn.file_path().unwrap_or_default();
	step("Opening the file…");
	let mut driver =
		driver::connect(&Target::new(conn.clone(), None), None).map_err(|e| Failure::Other(e.to_string()))?;
	step("Reading the schema…");
	let list = driver.list_databases().map_err(|e| Failure::Other(e.to_string()))?;
	let tables = driver
		.load_catalog(None, &crate::catalog::Scope::user())
		.map_err(|e| Failure::Other(e.to_string()))?
		.relation_count();
	let writable = std::fs::metadata(&path).is_ok_and(|m| !m.permissions().readonly());
	let report = Report {
		version: format!("{} · {tables} tables and views", driver.server_version()),
		user: String::new(),
		database: list.current,
		databases: list.databases.into_iter().map(|d| d.name).collect(),
		identity: None,
		route: path.display().to_string(),
		can_write: Some(writable),
	};
	Ok((report, None))
}

/// What a SQL Server login is, can see and can write: the version, `SUSER_SNAME()`, the current database, the
/// databases the login can open, and whether it holds a write permission in the current one (`HAS_PERMS_BY_NAME`,
/// or sysadmin). Read-only statements all.
fn mssql_report(
	driver: &mut dyn driver::Driver,
	route: String,
	pw: Option<String>,
) -> Result<(Report, Option<String>), Failure> {
	let first = rows(
		driver,
		"SELECT CAST(@@VERSION AS nvarchar(300)), COALESCE(SUSER_SNAME(), ORIGINAL_LOGIN()), DB_NAME(), \
		 CASE WHEN IS_SRVROLEMEMBER('sysadmin') = 1 \
		   OR HAS_PERMS_BY_NAME(DB_NAME(), 'DATABASE', 'INSERT') = 1 \
		   OR HAS_PERMS_BY_NAME(DB_NAME(), 'DATABASE', 'UPDATE') = 1 \
		   OR HAS_PERMS_BY_NAME(DB_NAME(), 'DATABASE', 'DELETE') = 1 \
		   OR HAS_PERMS_BY_NAME(DB_NAME(), 'DATABASE', 'CREATE TABLE') = 1 \
		   OR HAS_PERMS_BY_NAME(DB_NAME(), 'DATABASE', 'ALTER') = 1 THEN 1 ELSE 0 END",
	)?;
	let row = first.first().cloned().unwrap_or_default();
	let cell = |i: usize| row.get(i).cloned().unwrap_or_default();
	let dbs = rows(driver, &driver::mssql::databases_sql(false, false))?;
	let report = Report {
		version: cell(0),
		user: cell(1),
		database: cell(2),
		databases: dbs.into_iter().filter_map(|r| r.into_iter().next()).collect(),
		identity: driver.identity().map(str::to_owned),
		route,
		can_write: Some(cell(3) == "1"),
	};
	Ok((report, pw))
}

/// Runs a read-only statement and returns its rows as text.
fn rows(driver: &mut dyn driver::Driver, sql: &str) -> Result<Vec<Vec<String>>, Failure> {
	struct Collect(Vec<Vec<String>>);
	impl Sink for Collect {
		fn shape(&mut self, _: &Shape) {}
		fn page(&mut self, page: Page) -> Follow {
			self.0.extend(page.rows.iter().map(|r| r.iter().map(|v| v.display()).collect()));
			Follow::Stop
		}
	}
	let mut sink = Collect(Vec::new());
	let request = Request { sql: sql.to_owned(), page_size: 500, read_only: true, database: None };
	driver.execute(&request, &mut sink).map_err(|e| Failure::Other(e.to_string()))?;
	Ok(sink.0)
}

/// `PostgreSQL 17.2 (Debian …) on x86_64…` → `PostgreSQL 17.2`; `Microsoft SQL Server 2022 (RTM-CU21…) … - 16.0.4236.2 (X64)`
/// → `SQL Server 2022 (16.0.4236.2)`.
pub fn short_version(version: &str) -> String {
	if let Some(rest) =
		version.strip_prefix("Microsoft SQL Server ").or_else(|| version.strip_prefix("Microsoft SQL Azure "))
	{
		let head = if version.starts_with("Microsoft SQL Azure") { "Azure SQL" } else { "SQL Server" };
		let year = rest.split_whitespace().next().unwrap_or("");
		let number = version
			.lines()
			.next()
			.and_then(|l| l.rsplit(" - ").next())
			.and_then(|l| l.split_whitespace().next())
			.unwrap_or("");
		return if number.is_empty() { format!("{head} {year}") } else { format!("{head} {year} ({number})") };
	}
	let mut words = version.split_whitespace();
	match (words.next(), words.next()) {
		(Some(a), Some(b)) => format!("{a} {b}"),
		_ => version.to_owned(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_long_version_string_is_shortened() {
		assert_eq!(
			short_version("PostgreSQL 17.2 (Debian 17.2-1.pgdg120+1) on x86_64-pc-linux-gnu"),
			"PostgreSQL 17.2"
		);
		assert_eq!(short_version("odd"), "odd");
		assert_eq!(
			short_version(
				"Microsoft SQL Server 2022 (RTM-CU21) (KB5065865) - 16.0.4236.2 (X64) \n\tOct 2026 Developer Edition"
			),
			"SQL Server 2022 (16.0.4236.2)"
		);
	}
}
